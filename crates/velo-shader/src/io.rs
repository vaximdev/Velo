//! I/O raising (decision 0003): what a program's input registers, its
//! interpolation and its exports mean.
//!
//! Pixel shaders get the VGPRs `SPI_PS_INPUT_ADDR` enables, in a fixed
//! order (barycentrics, then position, front face...). `v_interp_p1` and
//! `v_interp_p2` (and their f16 forms) evaluate an attribute from a pair of
//! barycentrics; `v_interp_mov` reads one vertex's value. After the 32-bit
//! export patch ([`NativeProgram::patched_code`]) exports carry plain
//! 32-bit values: `mrt<n>` is render target n, `mrtz` depth, stencil and
//! sample mask, `null` nothing. A lane whose EXEC bit is clear at the
//! export that ends the program (`done`) is discarded: that export's guard
//! after structurisation.
//!
//! Vertex shaders that run as the hardware VS get the vertex id in v0, the
//! primitive id in v2 and the instance id in v3; the fetch shader loads
//! channel k of each attribute into its VGPR + k. `exp pos0` is the
//! position, `exp param<n>` the output with parameter n.
//!
//! Attributes and outputs are named by their row: a register of the
//! container's signature part.
//!
//! Compute programs get the thread id in the group in v0-v2 and the group
//! id in the SGPRs after the user data, as `COMPUTE_PGM_RSRC2` enables them.
//!
//! Mesh programs run as one NGG stage. The program computes its thread
//! index from the wave index (s3 bits 24-27) and the lane (`v_mbcnt`), and
//! its group id from v5 of the first lane (`v_readfirstlane`: the group
//! times the group size). Lane n exports vertex n (`exp pos`, `exp param`)
//! and primitive n (`exp prim`: 10-bit vertex indices at bits 0, 10, 20,
//! bit 31 culls); `param` entries with bit 7 are per-primitive outputs. One
//! lane sends the output counts (`s_sendmsg` GS_ALLOC_REQ, m0 = vertices |
//! primitives << 12).

use crate::ShaderError;
use crate::det::HashMap;
use crate::gfx10::{Fields, Operand};
use crate::ir::{Exit, Inst, Program, Reg, Value, operand_reads};
use crate::native::{HwStage, NativeProgram, PsInput, StageIo, Usage};
use crate::resource::Site;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    VertexId,
    PrimitiveId,
    InstanceId,
    /// A vertex attribute the fetch shader loads.
    Attribute {
        row: u8,
        channel: u8,
    },
    /// `index` 0 is i, 1 is j (2 the pull model's w).
    Barycentric {
        kind: Barycentric,
        index: u8,
    },
    /// Pixel position channel (0-3: x, y, z, w).
    Position(u8),
    FrontFace,
    /// Sample id and other bits.
    Ancillary,
    SampleCoverage,
    FixedPosition,
    LineStipple,
    /// Compute: thread-group id component (an SGPR).
    GroupId(u8),
    /// Compute: thread id within the group, component (a VGPR).
    ThreadIdInGroup(u8),
    /// Compute: the thread-group info SGPR (wave index and count).
    GroupInfo,
    /// Mesh: v5, the group id times the group size (read as uniform).
    MeshGroup,
    /// Mesh: s3, the wave's index in the group in bits 24-27.
    MergedWaveInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Barycentric {
    PerspectiveSample,
    PerspectiveCenter,
    PerspectiveCentroid,
    PerspectivePullModel,
    LinearSample,
    LinearCenter,
    LinearCentroid,
}

/// The pixel input VGPRs in hardware order: one entry per
/// `SPI_PS_INPUT_ADDR` bit.
const PS_VGPRS: [(u8, Option<Barycentric>); 16] = [
    (2, Some(Barycentric::PerspectiveSample)),
    (2, Some(Barycentric::PerspectiveCenter)),
    (2, Some(Barycentric::PerspectiveCentroid)),
    (3, Some(Barycentric::PerspectivePullModel)),
    (2, Some(Barycentric::LinearSample)),
    (2, Some(Barycentric::LinearCenter)),
    (2, Some(Barycentric::LinearCentroid)),
    (1, None), // line stipple
    (1, None), // position x
    (1, None), // y
    (1, None), // z
    (1, None), // w
    (1, None), // front face
    (1, None), // ancillary
    (1, None), // sample coverage
    (1, None), // fixed-point position
];

fn ps_system(bit: usize) -> Input {
    match bit {
        7 => Input::LineStipple,
        8..=11 => Input::Position(bit as u8 - 8),
        12 => Input::FrontFace,
        13 => Input::Ancillary,
        14 => Input::SampleCoverage,
        _ => Input::FixedPosition,
    }
}

/// An attribute channel of the input signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attribute {
    pub usage: Usage,
    pub row: u8,
    pub channel: u8,
    /// The upper f16 half of the channel (packed fp16 inputs).
    pub high: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Interp {
    /// This site's result (`v_interp_p2*`) is the attribute interpolated
    /// with `barycentric`; `first` are the `v_interp_p1*` halves it
    /// completes (one per path where the compiler shares a first half).
    Interpolated {
        attribute: Attribute,
        barycentric: Barycentric,
        first: Vec<Site>,
    },
    /// One vertex's value (`v_interp_mov_f32`), as encoded: 0 for P10,
    /// 1 for P20, 2 for P0 (the provoking vertex).
    Vertex { attribute: Attribute, vertex: u8 },
    /// A half of an interpolation whose i or j is computed rather than
    /// loaded: each half evaluates as the hardware does, from the
    /// attribute's vertex values (`v_interp_p1*`: P0 + i P10, with P10 =
    /// P1 - P0; `v_interp_p2*`: its old dst + j P20, with P20 = P2 - P0).
    Weighted { attribute: Attribute },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Color(u8),
    /// Depth, stencil, sample mask (channels as `DB_SHADER_CONTROL` enables).
    Depth,
    Null,
    Position(u8),
    Param {
        usage: Usage,
        row: u8,
    },
    /// `param0` of a vertex shader without outputs: the hardware wants one
    /// parameter export regardless.
    Unread,
    /// The primitive export of a merged or mesh stage.
    Primitive,
    /// A mesh program's per-primitive output (a row of `PSG1`).
    PrimitiveParam {
        usage: Usage,
        row: u8,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    pub site: Site,
    pub target: Target,
    /// Per channel, as the instruction enables them.
    pub values: [Option<Value>; 4],
    /// Two f16 values per dword.
    pub compressed: bool,
    /// The program's last export (for pixels: kills the lanes not in EXEC).
    pub done: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Io {
    /// Input values the hardware loads, with their meaning; other VGPRs
    /// read before written hold undefined values.
    pub inputs: Vec<(Value, Input)>,
    pub interps: Vec<(Site, Interp)>,
    pub exports: Vec<Export>,
    /// Compute: how many SGPRs the hardware initializes
    /// ([`ComputeIo::initialized_sgprs`](crate::native::ComputeIo::initialized_sgprs)).
    pub initialized_sgprs: Option<u8>,
}

/// Raises the I/O of `p`, built from `native`'s patched code. Fails for
/// stages whose stage data is not read and on constructs not covered yet.
pub fn raise(program: &Program, native: &NativeProgram) -> Result<Io, ShaderError> {
    let _zone = velo_tracy::zone!("shader: I/O");
    let unsupported = |displacement, subject| ShaderError::Unsupported {
        offset: displacement,
        what: subject,
    };
    let (loaded, ps_inputs, parameters) = match (&native.io, native.stage) {
        (
            StageIo::Ps {
                inputs,
                input_addr: input_address,
                ..
            },
            HwStage::Ps,
        ) => {
            // A pixel shader exports no parameters; `[]` never reaches `Unread`.
            let loaded = ps_vgprs(*input_address)
                .into_iter()
                .map(|(r, i)| (Reg::V(r), i))
                .collect();
            (loaded, &inputs[..], &[][..])
        }
        (StageIo::Vs { inputs, outputs }, HwStage::Vs) => {
            let mut loaded = vec![
                (Reg::V(0), Input::VertexId),
                (Reg::V(2), Input::PrimitiveId),
                (Reg::V(3), Input::InstanceId),
            ];
            for this_input in inputs {
                for channel in (0..4).filter(|this_index| this_input.mask >> this_index & 1 != 0) {
                    let input = Input::Attribute {
                        row: this_input.row,
                        channel,
                    };
                    loaded.push((Reg::V(this_input.vgpr + channel), input));
                }
            }
            (loaded, &[][..], &outputs[..])
        }
        // Compute: thread ids in v0-v2, group ids and the group info in the
        // SGPRs after the user data.
        (StageIo::Cs(cs), HwStage::Cs) => {
            let (ids, details) = cs.system_sgprs();
            let mut loaded: Vec<(Reg, Input)> = (0..cs.thread_id_vgprs())
                .map(|this_index| (Reg::V(this_index), Input::ThreadIdInGroup(this_index)))
                .collect();
            for (this_index, s) in ids.into_iter().enumerate() {
                if let Some(s) = s {
                    loaded.push((Reg::S(s), Input::GroupId(this_index as u8)));
                }
            }
            loaded.extend(details.map(|detail| (Reg::S(detail), Input::GroupInfo)));
            (loaded, &[][..], &[][..])
        }
        (StageIo::Ms(millis), HwStage::Ms) => {
            // The group input, and the phis that may carry it past a join.
            let mut group: Vec<Value> = program
                .inputs
                .iter()
                .filter(|this_input| this_input.0 == Reg::V(5))
                .map(|this_input| this_input.1)
                .collect();
            // No lane is active over the EXEC-zero edge of s_cbranch_execz or
            // _execnz, the same case as a partial-EXEC write below.
            let no_lanes = |number: usize, this_number: usize| match (
                program.blocks[number].insts.last().map(Inst::name),
                program.blocks[number].exit,
            ) {
                (
                    Some("s_cbranch_execz"),
                    Exit::Branch {
                        taken: claimed,
                        not_taken,
                    },
                ) => claimed == this_number && not_taken != this_number,
                (
                    Some("s_cbranch_execnz"),
                    Exit::Branch {
                        taken: claimed,
                        not_taken,
                    },
                ) => not_taken == this_number && claimed != this_number,
                _ => false,
            };
            while let Some(this_map) = program
                .blocks
                .iter()
                .enumerate()
                .flat_map(|(this_index, this_block)| {
                    this_block
                        .phis
                        .iter()
                        .map(move |this_phis| (this_index, this_phis))
                })
                .find_map(|(second, f)| {
                    let mut arguments = f.args.iter().zip(&program.blocks[second].preds);
                    let carried =
                        arguments.any(|(first, &q)| group.contains(first) && !no_lanes(q, second));
                    (carried && !group.contains(&f.value)).then_some(f.value)
                })
            {
                group.push(this_map);
            }
            // The group input holds the same value in every lane only as the
            // first lane reads it. A write to v5 reads its old value too, which
            // only lanes outside EXEC keep.
            // shortcut: writes that may keep the old v5 in active lanes
            // (v_fmac_f32's accumulator, a 16-bit half or d16 load,
            // v_writelane_b32, v_movreld_b32, DPP that skips lanes) and
            // partial-EXEC writes pass; check those too if a mesh program
            // writes v5 that way.
            let per_lane = program
                .blocks
                .iter()
                .flat_map(|this_block| &this_block.insts)
                .find(|item| {
                    item.read(Reg::V(5))
                        .is_some_and(|this_value| group.contains(&this_value))
                        && item.name() != "v_readfirstlane_b32"
                        && (item.write(Reg::V(5)).is_none()
                            || operand_reads(program, item).contains(&Reg::V(5)))
                });
            if let Some(this_per_lane) = per_lane {
                return Err(unsupported(
                    this_per_lane.machine.offset,
                    "the mesh group input read per lane",
                ));
            }
            let loaded = vec![
                (Reg::V(5), Input::MeshGroup),
                (Reg::S(3), Input::MergedWaveInfo),
            ];
            (loaded, &[][..], &millis.outputs[..])
        }
        _ => return Err(unsupported(0, "I/O of this stage")),
    };
    let inputs: Vec<(Value, Input)> = program
        .inputs
        .iter()
        .filter_map(|&(register, item)| {
            loaded
                .iter()
                .find(|this_loaded| this_loaded.0 == register)
                .map(|this_loaded| (item, this_loaded.1))
        })
        .collect();
    let input_of = |this_value: Value| {
        inputs
            .iter()
            .find(|this_input| this_input.0 == this_value)
            .map(|this_input| this_input.1)
    };
    let attribute = |instruction: &Inst, attr: &Operand| match *attr {
        Operand::Attr { index, chan, high } => ps_inputs
            .iter()
            .find(|ps_input: &&PsInput| ps_input.attr == index)
            .map(|ps_input| Attribute {
                usage: ps_input.usage,
                row: ps_input.row,
                channel: chan,
                high,
            })
            .ok_or(unsupported(
                instruction.machine.offset,
                "an interpolated attribute the stage data does not list",
            )),
        _ => Err(unsupported(
            instruction.machine.offset,
            "an interpolation operand",
        )),
    };
    // A VGPR value's barycentric kind and index, if it is one as loaded.
    let barycentric = |this_value: Option<Value>| match this_value.and_then(input_of) {
        Some(Input::Barycentric {
            kind: category,
            index,
        }) => Some((category, index)),
        _ => None,
    };

    let mut io = Io {
        inputs: inputs.clone(),
        initialized_sgprs: match &native.io {
            StageIo::Cs(cs) => Some(cs.initialized_sgprs()),
            _ => None,
        },
        ..Io::default()
    };
    let definitions: HashMap<Value, Site> = program
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(this_index, block)| {
            block
                .insts
                .iter()
                .enumerate()
                .flat_map(move |(i, instruction)| {
                    instruction
                        .writes
                        .iter()
                        .map(move |this_write| (this_write.1, (this_index, i)))
                })
        })
        .collect();
    let phis: HashMap<Value, (usize, usize)> = program
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(this_index, block)| {
            block
                .phis
                .iter()
                .enumerate()
                .map(move |(i, phi)| (phi.value, (this_index, i)))
        })
        .collect();
    let halves = Halves {
        p: program,
        defs: &definitions,
        phis: &phis,
    };
    for (this_index, block) in program.blocks.iter().enumerate() {
        for (i, instruction) in block.insts.iter().enumerate() {
            let site = (this_index, i);
            let location = instruction.machine.offset;
            let name = instruction.name();
            match &instruction.fields {
                Fields::Vintrp {
                    dst,
                    src: source,
                    attr,
                } => {
                    let attribute = attribute(instruction, attr)?;
                    match (name, *source) {
                        ("v_interp_mov_f32", Operand::Const(vertex)) => {
                            io.interps
                                .push((site, Interp::Vertex { attribute, vertex }));
                        }
                        ("v_interp_p1_f32", _) => {}
                        ("v_interp_p2_f32", Operand::Vector { reg: register, .. }) => {
                            let Operand::Vector {
                                reg: this_register, ..
                            } = *dst
                            else {
                                return Err(unsupported(location, "an interpolation operand"));
                            };
                            // The first half's result is this one's old dst.
                            let interp = halves
                                .pair(
                                    attr,
                                    instruction.read(Reg::V(this_register)),
                                    instruction.read(Reg::V(register)),
                                    &barycentric,
                                )
                                .map_err(|error| unsupported(location, error))?;
                            push_pair(&mut io, site, interp, attribute);
                        }
                        _ => return Err(unsupported(location, "an interpolation form")),
                    }
                }
                Fields::Valu(valu) if name.starts_with("v_interp_") => match name {
                    "v_interp_p1ll_f16" => {}
                    "v_interp_p2_f16" => {
                        let attribute = attribute(instruction, &valu.src[0])?;
                        let read = |number: usize| match valu.src.get(number) {
                            Some(&Operand::Vector { reg: register, .. }) => {
                                instruction.read(Reg::V(register))
                            }
                            _ => None,
                        };
                        let interp = halves
                            .pair(&valu.src[0], read(2), read(1), &barycentric)
                            .map_err(|error| unsupported(location, error))?;
                        push_pair(&mut io, site, interp, attribute);
                    }
                    _ => return Err(unsupported(location, "an interpolation form")),
                },
                Fields::Exp {
                    target,
                    src: source,
                    compr,
                    done: finished,
                    ..
                } => {
                    let target = match *target {
                        this_target @ 0..=7 => Target::Color(this_target),
                        8 => Target::Depth,
                        9 => Target::Null,
                        this_target @ 12..=16 => Target::Position(this_target - 12),
                        20 => Target::Primitive,
                        32 if parameters.is_empty() => Target::Unread,
                        this_target @ 32..=63 => {
                            // Bit 7: a mesh program's per-primitive output.
                            let ok_or_result = parameters
                                .iter()
                                .find(|parameter| parameter.param & 0x7F == this_target - 32)
                                .ok_or(unsupported(
                                    location,
                                    "a parameter export the stage data does not list",
                                ))?;
                            let (usage, table_row) = (ok_or_result.usage, ok_or_result.row);
                            if ok_or_result.param & 0x80 != 0 {
                                Target::PrimitiveParam {
                                    usage,
                                    row: table_row,
                                }
                            } else {
                                Target::Param {
                                    usage,
                                    row: table_row,
                                }
                            }
                        }
                        _ => return Err(unsupported(location, "an export target")),
                    };
                    let values = source.map(|this_source| match this_source {
                        Some(Operand::Vector { reg: register, .. }) => {
                            instruction.read(Reg::V(register))
                        }
                        _ => None,
                    });
                    io.exports.push(Export {
                        site,
                        target,
                        values,
                        compressed: *compr,
                        done: *finished,
                    });
                }
                _ => {}
            }
        }
    }
    Ok(io)
}

/// The pixel input VGPRs that `addr` enables, with their meaning.
fn ps_vgprs(address: u32) -> Vec<(u8, Input)> {
    let mut output = Vec::new();
    let mut following = 0u8;
    for (bit, &(total, category)) in PS_VGPRS.iter().enumerate() {
        if address >> bit & 1 == 0 {
            continue;
        }
        for index in 0..total {
            let input = match category {
                Some(category) => Input::Barycentric {
                    kind: category,
                    index,
                },
                None => ps_system(bit),
            };
            output.push((following + index, input));
        }
        following += total;
    }
    output
}

/// An interpolation before its attribute is known: `barycentric` none
/// when i or j is computed.
struct Pair {
    barycentric: Option<Barycentric>,
    first: Vec<Site>,
}

impl Pair {
    fn with(self, attribute: Attribute) -> Interp {
        match self.barycentric {
            Some(barycentric) => Interp::Interpolated {
                attribute,
                barycentric,
                first: self.first,
            },
            None => Interp::Weighted { attribute },
        }
    }
}

/// Records interpolation `pair` at `site`, and its first halves too when
/// they evaluate on their own (computed barycentrics).
fn push_pair(io: &mut Io, site: Site, pair: Pair, attribute: Attribute) {
    if pair.barycentric.is_none() {
        for &item in &pair.first {
            if !io.interps.iter().any(|(s, _)| *s == item) {
                io.interps.push((item, Interp::Weighted { attribute }));
            }
        }
    }
    io.interps.push((site, pair.with(attribute)));
}

/// Finds the first halves of interpolations.
struct Halves<'a> {
    p: &'a Program,
    defs: &'a HashMap<Value, Site>,
    phis: &'a HashMap<Value, (usize, usize)>,
}

impl Halves<'_> {
    /// The interpolation whose second half reads the first half's result
    /// `acc`, the barycentric `j`, and attribute `attr`: every first half
    /// must read the same attribute channel. With j and every first half's
    /// i loaded as one kind's, the pair interpolates with that kind;
    /// otherwise each half evaluates on its own (`Interp::Weighted`).
    fn pair(
        &self,
        attribute: &Operand,
        accumulated: Option<Value>,
        value: Option<Value>,
        barycentric: &impl Fn(Option<Value>) -> Option<(Barycentric, u8)>,
    ) -> Result<Pair, &'static str> {
        let mut first = Vec::new();
        self.sites(
            accumulated.ok_or("an interpolation without its first half")?,
            &mut Vec::new(),
            &mut first,
        )?;
        let mut category = match barycentric(value) {
            Some((category, 1)) => Some(category),
            _ => None,
        };
        for &(item, this_item) in &first {
            let instruction = &self.p.blocks[item].insts[this_item];
            let (a, i) = match &instruction.fields {
                Fields::Vintrp {
                    src: Operand::Vector { reg: register, .. },
                    attr: attribute,
                    ..
                } if instruction.name() == "v_interp_p1_f32" => {
                    (*attribute, instruction.read(Reg::V(*register)))
                }
                Fields::Valu(valu) if instruction.name() == "v_interp_p1ll_f16" => {
                    match valu.src.get(1) {
                        Some(&Operand::Vector { reg: register, .. }) => {
                            (valu.src[0], instruction.read(Reg::V(register)))
                        }
                        _ => return Err("an interpolation without its first half"),
                    }
                }
                _ => return Err("an interpolation without its first half"),
            };
            if a != *attribute {
                return Err("interpolation halves of different attributes");
            }
            if category.is_some_and(|this_kind| barycentric(i) != Some((this_kind, 0))) {
                category = None;
            }
        }
        Ok(Pair {
            barycentric: category,
            first,
        })
    }

    /// The instructions `v` comes from, through phis (`seen`: phis on the
    /// way; a loop back to one adds nothing).
    fn sites(
        &self,
        value: Value,
        visited: &mut Vec<Value>,
        output: &mut Vec<Site>,
    ) -> Result<(), &'static str> {
        if let Some(&site) = self.defs.get(&value) {
            if !output.contains(&site) {
                output.push(site);
            }
            return Ok(());
        }
        let &(ok_or_result, result) = self
            .phis
            .get(&value)
            .ok_or("an interpolation without its first half")?;
        if !visited.contains(&value) {
            visited.push(value);
            for &argument in &self.p.blocks[ok_or_result].phis[result].args {
                self.sites(argument, visited, output)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir;

    const V_INTERP_P1LL_F16: u16 = 0x342;
    const V_INTERP_P2_F16: u16 = 0x35a;
    const V_FMA_MIXLO_F16: u16 = 0x021;
    const V_CVT_F32_F16: u16 = 0x00b;
    const V_MOV_B32: u16 = 0x001;
    const S_ENDPGM: u32 = 0xBF81_0000;

    fn vop3(opcode: u16, vdst: u8, srcs: [u32; 3], operation_sel: u8) -> [u32; 2] {
        [
            0x35 << 26 | u32::from(opcode) << 16 | u32::from(operation_sel) << 11 | u32::from(vdst),
            srcs[0] | srcs[1] << 9 | srcs[2] << 18,
        ]
    }

    fn vop3p(opcode: u16, vdst: u8, srcs: [u32; 3], operation_sel_high: u8) -> [u32; 2] {
        [
            0x33 << 26
                | u32::from(opcode) << 16
                | u32::from((operation_sel_high >> 2) & 1) << 14
                | u32::from(vdst),
            srcs[0] | srcs[1] << 9 | srcs[2] << 18 | u32::from(operation_sel_high & 3) << 27,
        ]
    }

    fn sdwa_dword(operation: u16, vdst: u8, src0: u8) -> [u32; 2] {
        // dst_sel = 6 (DWORD), dst_unused = 2 (UNUSED_PRESERVE), src0_sel = 6 (DWORD)
        [
            vop1(operation, vdst, 0xF9),
            u32::from(src0) | 6 << 8 | 2 << 11 | 6 << 16,
        ]
    }

    fn attr(index: u8, chan: u8, high: bool) -> u32 {
        u32::from(index) | u32::from(chan) << 6 | u32::from(high) << 8
    }

    const fn vgpr(number: u8) -> u32 {
        256 + number as u32
    }

    const fn vop1(operation: u16, vdst: u8, src0: u32) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (operation as u32) << 9 | (src0 & 0x1FF)
    }

    fn raise_ps(data_words: &[u32], fp16: bool) -> (Program, Io) {
        let code: Vec<u8> = data_words
            .iter()
            .chain(&[S_ENDPGM])
            .flat_map(|item| item.to_le_bytes())
            .collect();
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 8,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ps {
                inputs: vec![PsInput {
                    usage: Usage::Generic,
                    row: 0,
                    mask: 0x3,
                    attr: 0,
                    flat: false,
                    fp16,
                    pack2: false,
                    row2: 0,
                }],
                input_addr: 0b1,
                db_shader_control: 0,
                cb_shader_mask: 0xF,
                patches: Vec::new(),
            },
            code,
        };
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let io = raise(&build_result, &native).expect("io::raise");
        (build_result, io)
    }

    fn p1ll(vdst: u8) -> [u32; 2] {
        vop3(V_INTERP_P1LL_F16, vdst, [attr(0, 0, false), vgpr(0), 0], 0)
    }

    fn p2_f16(vdst: u8, first_target: u8) -> [u32; 2] {
        vop3(
            V_INTERP_P2_F16,
            vdst,
            [attr(0, 0, false), vgpr(1), vgpr(first_target)],
            0,
        )
    }

    #[test]
    fn p1ll_p2_f16_followed_by_fma_mixlo_f16_stays_interpolated() {
        // Matches 38bf0814e721a1b3: p1ll writes v2, p2 consumes v2 into v3,
        // v_fma_mixlo_f16 overwrites low 16 bits of v2, then v_cvt_f32_f16 reads low 16 bits.
        let first = p1ll(2);
        let second = p2_f16(3, 2);
        let mixlo = vop3p(V_FMA_MIXLO_F16, 2, [vgpr(4), vgpr(5), 0x80], 1);
        let cvt = vop1(V_CVT_F32_F16, 6, vgpr(2));
        let data_words = [
            first[0], first[1], second[0], second[1], mixlo[0], mixlo[1], cvt,
        ];
        let (p, io) = raise_ps(&data_words, true);
        let names: Vec<&str> = p.blocks[0].insts.iter().map(Inst::name).collect();
        assert_eq!(
            &names[..4],
            &[
                "v_interp_p1ll_f16",
                "v_interp_p2_f16",
                "v_fma_mixlo_f16",
                "v_cvt_f32_f16",
            ]
        );
        assert_eq!(io.interps.len(), 1, "{:?}", io.interps);
        assert!(
            matches!(io.interps[0], ((0, 1), Interp::Interpolated { .. })),
            "expected single Interp::Interpolated, got {:?}",
            io.interps
        );
    }

    #[test]
    fn p1ll_p2_f16_followed_by_sdwa_dword_stays_interpolated() {
        // Matches 823fea5847ec6d4d / ptfx_PS_*: p1ll writes v2, p2 consumes v2 into v3,
        // then sdwa dst_sel:DWORD overwrites v2 and v_mov_b32 reads v2.
        let first = p1ll(2);
        let second = p2_f16(3, 2);
        let overwrite = sdwa_dword(V_CVT_F32_F16, 2, 1);
        let read = vop1(V_MOV_B32, 4, vgpr(2));
        let data_words = [
            first[0],
            first[1],
            second[0],
            second[1],
            overwrite[0],
            overwrite[1],
            read,
        ];
        let (p, io) = raise_ps(&data_words, true);
        let names: Vec<&str> = p.blocks[0].insts.iter().map(Inst::name).collect();
        assert_eq!(
            &names[..4],
            &[
                "v_interp_p1ll_f16",
                "v_interp_p2_f16",
                "v_cvt_f32_f16",
                "v_mov_b32",
            ]
        );
        let Fields::Valu(valu) = &p.blocks[0].insts[2].fields else {
            panic!("expected SDWA VALU instruction");
        };
        assert_eq!(
            valu.sdwa.map(|this_sdwa| this_sdwa.dst_sel),
            Some(6),
            "expected dst_sel:DWORD"
        );
        assert_eq!(io.interps.len(), 1, "{:?}", io.interps);
        assert!(
            matches!(io.interps[0], ((0, 1), Interp::Interpolated { .. })),
            "expected single Interp::Interpolated, got {:?}",
            io.interps
        );
    }
}
