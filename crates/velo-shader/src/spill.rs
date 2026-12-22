//! The spilled user-data table of a compute program.
//!
//! A compute program has as many user SGPRs as `COMPUTE_PGM_RSRC2` says. A
//! root signature that needs more dwords than that keeps none of its
//! parameters in registers: user-data dwords 0 and 1 then hold the 40-bit
//! address of a table in memory (`s0`, and `s1 & 0xff` as bits 32-39), and
//! the parameter the layout declares at user-data index N (16 or above) is
//! at byte `4 * (N - 16)` of that table. The code reads it with
//! `s_load_dword*` through that pointer. (Every compute program of the
//! console's ray-tracing structure builder, `XboxBvhBuilder.dll`, is of this
//! kind; measured there: 118 of 118 such loads land on a declared parameter.)
//!
//! [`user_data`] rewrites those loads away: each dword they read becomes the
//! entry value of the SGPR its user-data index names, as if the parameter
//! had arrived in a register. Resource tracking and lowering then treat a
//! spilled parameter like any other (the host binds user data by root slot
//! and dword, not by register).

use crate::ShaderError;
use crate::det::HashMap;
use crate::det::HashSet;
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{self, Program, Reg, Value};
use crate::native::{HwStage, NativeProgram, StageIo};

/// The user-data index of the table's first dword.
const FIRST: u32 = 16;

/// [`ir::build`] of `native`'s code as the hardware runs it, with the loads
/// of a spilled user-data table rewritten ([`user_data`]).
pub fn build(native: &NativeProgram) -> Result<Program, ShaderError> {
    let _zone = velo_tracy::zone!("shader: build IR");
    let mut build_result = ir::build(&native.patched_code(), native.wave64, native.vgprs)?;
    user_data(&mut build_result, native);
    Ok(build_result)
}

/// Whether `native` is a compute program that keeps its root parameters in
/// a spilled user-data table (see the module): the entries no register
/// holds, as (first user-data index, dwords), if the table starts at index
/// 16 and the program has the two registers of its address.
fn spilled(native: &NativeProgram) -> Option<Vec<(u32, u32)>> {
    let StageIo::Cs(cs) = &native.io else {
        return None;
    };
    if native.stage != HwStage::Cs {
        return None;
    }
    let registers = u32::from(cs.user_sgprs());
    let spilled: Vec<(u32, u32)> = native
        .layout
        .iter()
        .filter(|this_layout| {
            this_layout.sgprs > 0 && u32::from(this_layout.user_data) >= registers
        })
        .map(|this_layout| (u32::from(this_layout.user_data), this_layout.sgprs))
        .collect();
    // Only the one arrangement seen: the table starts at index 16.
    (spilled.iter().map(|this_spilled| this_spilled.0).min() == Some(FIRST) && registers >= 2)
        .then_some(spilled)
}

/// Whether `native` reads its root parameters from a spilled user-data
/// table. (In the title exactly the compute programs of the
/// console's ray-tracing structure builder do.)
pub fn is_spilled(native: &NativeProgram) -> bool {
    spilled(native).is_some()
}

/// Rewrites the loads of `native`'s spilled user-data table in `p`; returns
/// how many loads it replaced. Nothing changes unless the program is a
/// compute program whose layout has entries past its user SGPRs, the first
/// at index 16. A load is left alone (and resource tracking then refuses it
/// as before) when its offset is not a constant on a dword, or when a dword
/// it reads and the program uses is in no layout entry.
pub fn user_data(program: &mut Program, native: &NativeProgram) -> usize {
    let Some(spilled) = spilled(native) else {
        return 0;
    };
    let record = |register: Reg, program: &Program| {
        program
            .inputs
            .iter()
            .find(|input| input.0 == register)
            .map(|input| input.1)
    };
    let (Some(low), Some(high)) = (record(Reg::S(0), program), record(Reg::S(1), program)) else {
        return 0;
    };

    // The pointer's halves: `s0` and its copies, `s1 & 0xff` and its copies.
    let mut lows = vec![low];
    let mut highs: Vec<Value> = Vec::new();
    let mut raw_highs = vec![high];
    // Instructions that only form the pointer: dropped when nothing reads
    // them any more.
    let mut forming: Vec<(usize, usize)> = Vec::new();
    loop {
        let mut modified = false;
        for (this_index, block) in program.blocks.iter().enumerate() {
            for (i, instruction) in block.insts.iter().enumerate() {
                let Fields::Sop {
                    dst: target,
                    src: source,
                    ..
                } = &instruction.fields
                else {
                    continue;
                };
                let Some(Operand::Scalar {
                    code: this_code, ..
                }) = *target
                else {
                    continue;
                };
                let Some(output) = instruction.write(Reg::S(this_code)) else {
                    continue;
                };
                let read = |operand: &Operand| match *operand {
                    Operand::Scalar { code, .. } if code != NULL => instruction.read(Reg::S(code)),
                    _ => None,
                };
                let located = match (instruction.name(), &source[..]) {
                    ("s_mov_b32", [s]) => match read(s) {
                        Some(v) if lows.contains(&v) => Some(&mut lows),
                        Some(v) if highs.contains(&v) => Some(&mut highs),
                        Some(v) if raw_highs.contains(&v) => Some(&mut raw_highs),
                        _ => None,
                    },
                    ("s_and_b32", [x, y]) => {
                        let masked = |operand: &Operand, m: &Operand| {
                            matches!(*m, Operand::Literal(0xff))
                                && read(operand)
                                    .is_some_and(|this_value| raw_highs.contains(&this_value))
                        };
                        (masked(x, y) || masked(y, x)).then_some(&mut highs)
                    }
                    _ => None,
                };
                if let Some(set) = located
                    && !set.contains(&output)
                {
                    set.push(output);
                    forming.push((this_index, i));
                    modified = true;
                }
            }
        }
        if !modified {
            break;
        }
    }
    if highs.is_empty() {
        return 0;
    }

    // Values some instruction or phi reads.
    let mut read_somewhere = HashSet::default();
    for block in &program.blocks {
        read_somewhere.extend(block.phis.iter().flat_map(|phi| phi.args.iter().copied()));
        read_somewhere.extend(
            block
                .insts
                .iter()
                .flat_map(|instruction| instruction.reads.iter().map(|this_read| this_read.1)),
        );
    }
    let mut following = program
        .inputs
        .iter()
        .map(|input| input.1)
        .chain(program.blocks.iter().flat_map(|this_block| {
            this_block.phis.iter().map(|phi| phi.value).chain(
                this_block.insts.iter().flat_map(|instruction| {
                    instruction.writes.iter().map(|this_write| this_write.1)
                }),
            )
        }))
        .map(|item| item.0 + 1)
        .max()
        .unwrap_or(0);

    // Each load through the pointer: its dwords become entry values.
    let mut replaced: HashMap<Value, Value> = Default::default();
    let mut missing: Vec<(usize, usize)> = Vec::new();
    let mut inputs = program.inputs.clone();
    for (this_index, block) in program.blocks.iter().enumerate() {
        'insts: for (i, instruction) in block.insts.iter().enumerate() {
            let Fields::Smem {
                data: Some(Operand::Scalar { code: first, .. }),
                base: Operand::Scalar { code: base, .. },
                offset: displacement,
                soffset,
                ..
            } = instruction.fields
            else {
                continue;
            };
            if !instruction.name().starts_with("s_load_dword")
                || !matches!(
                    soffset,
                    Operand::Scalar { code: NULL, .. } | Operand::Const(128)
                )
                || displacement < 0
                || displacement % 4 != 0
                || !instruction
                    .read(Reg::S(base))
                    .is_some_and(|this_instruction| lows.contains(&this_instruction))
                || !instruction
                    .read(Reg::S(base + 1))
                    .is_some_and(|this_instruction| highs.contains(&this_instruction))
            {
                continue;
            }
            let mut dwords = Vec::new();
            for &(register, item) in &instruction.writes {
                let Reg::S(code) = register else {
                    continue 'insts;
                };
                let Some(k) = code.checked_sub(first) else {
                    continue 'insts;
                };
                let index = FIRST + displacement as u32 / 4 + u32::from(k);
                let declared = spilled.iter().any(|&(location, this_item)| {
                    index >= location && index < location + this_item
                });
                if !declared {
                    if read_somewhere.contains(&item) {
                        continue 'insts;
                    }
                    continue;
                }
                // SGPR codes end at 105; no root signature reaches there.
                let Ok(code) = u8::try_from(index) else {
                    continue 'insts;
                };
                if code > 105 {
                    continue 'insts;
                }
                dwords.push((Reg::S(code), item));
            }
            for (register, v) in dwords {
                let value = match inputs.iter().find(|input| input.0 == register) {
                    Some(this_inputs) => this_inputs.1,
                    None => {
                        let value = Value(following);
                        following += 1;
                        inputs.push((register, value));
                        value
                    }
                };
                replaced.insert(v, value);
            }
            missing.push((this_index, i));
        }
    }
    if missing.is_empty() {
        return 0;
    }
    program.inputs = inputs;
    let renamed = |this_value: &mut Value| {
        if let Some(&destination) = replaced.get(this_value) {
            *this_value = destination;
        }
    };
    for block in &mut program.blocks {
        for phi in &mut block.phis {
            phi.args.iter_mut().for_each(renamed);
        }
        for instruction in &mut block.insts {
            instruction
                .reads
                .iter_mut()
                .for_each(|this_read| renamed(&mut this_read.1));
        }
    }
    // The loads go, then what only formed the pointer (last first, so a
    // copy goes before what it copied).
    let mut drop = missing.clone();
    loop {
        let read_somewhere = {
            let mut consumed = HashSet::default();
            for (this_index, block) in program.blocks.iter().enumerate() {
                consumed.extend(block.phis.iter().flat_map(|phi| phi.args.iter().copied()));
                for (i, instruction) in block.insts.iter().enumerate() {
                    if !drop.contains(&(this_index, i)) {
                        consumed.extend(instruction.reads.iter().map(|this_read| this_read.1));
                    }
                }
            }
            consumed
        };
        let earlier = drop.len();
        for &site in &forming {
            let instruction = &program.blocks[site.0].insts[site.1];
            if !drop.contains(&site)
                && instruction
                    .writes
                    .iter()
                    .all(|this_write| !read_somewhere.contains(&this_write.1))
            {
                drop.push(site);
            }
        }
        if drop.len() == earlier {
            break;
        }
    }
    for (this_index, block) in program.blocks.iter_mut().enumerate() {
        let mut i = 0;
        block.insts.retain(|_| {
            i += 1;
            !drop.contains(&(this_index, i - 1))
        });
    }
    // The pointer's registers are no inputs once nothing reads them.
    let mut read = HashSet::default();
    for block in &program.blocks {
        read.extend(block.phis.iter().flat_map(|phi| phi.args.iter().copied()));
        read.extend(
            block
                .insts
                .iter()
                .flat_map(|instruction| instruction.reads.iter().map(|this_read| this_read.1)),
        );
    }
    program
        .inputs
        .retain(|&(reg, item)| !matches!(reg, Reg::S(0 | 1)) || read.contains(&item));
    missing.len()
}
