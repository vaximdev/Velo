//! GFX10 machine code: instruction boundaries, encodings and opcodes.
//!
//! Instructions are found by following control flow from offset 0, not by a
//! linear sweep: compilers place data (constant tables) in the code region
//! after the end of the program. [`Instruction::fields`] decodes the operand
//! fields and [`Instruction::text`] prints them in AMD's SP3 syntax.
//!
//! Encodings by the top bits of the first dword:
//!
//! ```text
//! 0xxxxxxx  VOP2; 0111111 VOP1; 0111110 VOPC
//! 10        SOP2; 1011 SOPK; 101111101 SOP1; 101111110 SOPC; 101111111 SOPP
//! 110010 VINTRP  110011 VOP3P  110101 VOP3  110110 DS  110111 FLAT/GLOBAL/SCRATCH
//! 111000 MUBUF   111010 MTBUF  111100 MIMG  111101 SMEM  111110 EXP
//! ```

mod fields;
mod opcodes;
mod sp3;

pub use fields::{Cache, Dpp, Fields, NULL, Operand, Sdwa, Valu};

use crate::ShaderError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Encoding {
    Sop2,
    Sopk,
    Sop1,
    Sopc,
    Sopp,
    Smem,
    Vop2,
    Vop1,
    Vopc,
    Vop3,
    Vop3p,
    Vintrp,
    Ds,
    Mubuf,
    Mtbuf,
    Mimg,
    Exp,
    Flat,
    Global,
    Scratch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instruction {
    /// Byte offset in the program.
    pub offset: usize,
    pub encoding: Encoding,
    pub opcode: u16,
    /// Every dword of the instruction, including literals and extra dwords.
    pub words: Vec<u32>,
}

impl Instruction {
    /// AMD's name for the opcode, if it is in our table.
    pub fn name(&self) -> Option<&'static str> {
        name(self.encoding, self.opcode)
    }
}

/// Decodes every instruction reachable from offset 0, sorted by offset.
pub fn decode(code: &[u8]) -> Result<Vec<Instruction>, ShaderError> {
    if !code.len().is_multiple_of(4) {
        return Err(isa(code.len(), "code size is not a multiple of 4"));
    }
    let data_words = code.len() / 4;
    // Straight-line decoding never revisits an offset. Only a branch needs
    // the visited index, and unused trailing words need no slots.
    let mut slot = Vec::<u32>::new();
    let mut instructions: Vec<Instruction> = Vec::with_capacity((data_words / 2).min(4096));
    let mut waiting = vec![0usize];
    while let Some(mut displacement) = waiting.pop() {
        while slot
            .get(displacement / 4)
            .is_none_or(|&identifier| identifier == u32::MAX)
        {
            let inst = instruction(code, displacement)?;
            let following = displacement + 4 * inst.words.len();
            let flow = control(&inst, code.len(), |location| {
                if slot.is_empty() {
                    // The first branch can be a compiler-generated far jump.
                    return instructions
                        .iter()
                        .rev()
                        .find(|this_instruction| this_instruction.offset < location);
                }
                let finish = location.div_ceil(4).min(slot.len());
                (0..finish).rev().find_map(|idx| {
                    (slot[idx] != u32::MAX).then(|| &instructions[slot[idx] as usize])
                })
            })?;
            if slot.is_empty() && matches!(flow, Flow::Jump(_) | Flow::Branch(_)) {
                // A back edge can target any instruction in the prefix.
                slot.resize((displacement / 4 + 1).max(1024).min(data_words), u32::MAX);
                for (this_index, item) in instructions.iter().enumerate() {
                    slot[item.offset / 4] = this_index as u32;
                }
            }
            if !slot.is_empty() {
                let index = displacement / 4;
                if index >= slot.len() {
                    slot.resize((slot.len() * 2).max(index + 1).min(data_words), u32::MAX);
                }
                slot[index] = instructions.len() as u32;
            }
            instructions.push(inst);
            match flow {
                Flow::Next => displacement = following,
                Flow::Stop => break,
                Flow::Jump(target) => displacement = target,
                Flow::Branch(target) => {
                    waiting.push(target);
                    displacement = following;
                }
            }
        }
    }
    if slot.is_empty() {
        return Ok(instructions);
    }
    instructions.sort_unstable_by_key(|this_instruction| this_instruction.offset);
    if let Some(w) = instructions
        .windows(2)
        .find(|pair| pair[0].offset + 4 * pair[0].words.len() > pair[1].offset)
    {
        return Err(isa(w[1].offset, "a branch lands inside an instruction"));
    }
    Ok(instructions)
}

/// Where execution goes after an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    Next,
    /// End of the program, or an indirect jump that is not a far jump.
    Stop,
    Jump(usize),
    /// Conditional: to the target or the next instruction.
    Branch(usize),
}

/// Control flow after `inst`, resolving far jumps. `before(at)` returns the
/// decoded instruction with the highest offset below `at`, if any.
pub(crate) fn control<'a>(
    instruction: &Instruction,
    length: usize,
    earlier: impl Fn(usize) -> Option<&'a Instruction>,
) -> Result<Flow, ShaderError> {
    Ok(
        match flow(
            instruction,
            instruction.offset + 4 * instruction.words.len(),
            length,
        )? {
            Flow::Stop if instruction.name() == Some("s_setpc_b64") => {
                far_jump(earlier, instruction, length)?.map_or(Flow::Stop, Flow::Jump)
            }
            flow => flow,
        },
    )
}

fn flow(instruction: &Instruction, following: usize, length: usize) -> Result<Flow, ShaderError> {
    let target = || {
        let delta = 4 * i64::from(instruction.words[0] as u16 as i16);
        usize::try_from(following as i64 + delta)
            .ok()
            .filter(|&item| item < length)
            .ok_or(isa(instruction.offset, "branch target outside the code"))
    };
    Ok(
        match (instruction.encoding, instruction.name().unwrap_or("")) {
            (
                Encoding::Sopp,
                "s_endpgm" | "s_endpgm_saved" | "s_endpgm_ordered_ps_done" | "s_code_end",
            ) => Flow::Stop,
            (Encoding::Sopp, "s_branch") => Flow::Jump(target()?),
            (Encoding::Sopp, name) if name.starts_with("s_cbranch_") => Flow::Branch(target()?),
            (Encoding::Sopk, "s_call_b64") => Flow::Branch(target()?),
            // Indirect jump; `decode` resolves the compiler's far-jump form.
            (Encoding::Sop1, "s_setpc_b64") => Flow::Stop,
            _ => Flow::Next,
        },
    )
}

/// Resolves the far jump compilers emit beyond the reach of a branch offset:
/// `s_getpc_b64 s[n:n+1]`, `s_add_u32|s_sub_u32 sn, sn, literal`, a carry
/// into s(n+1), `s_setpc_b64 s[n:n+1]`, looking back over the straight-line
/// run just decoded. Any other `s_setpc_b64` (e.g. a handover to the next
/// merged stage through registers) gives `None`.
fn far_jump<'a>(
    earlier: impl Fn(usize) -> Option<&'a Instruction>,
    setpc: &Instruction,
    length: usize,
) -> Result<Option<usize>, ShaderError> {
    let n = setpc.words[0] & 0xFF;
    let mut delta = None;
    let mut location = setpc.offset;
    for _ in 0..4 {
        let Some(previous) = earlier(location) else {
            break;
        };
        if previous.offset + 4 * previous.words.len() != location {
            break;
        }
        let data_word = previous.words[0];
        let (sdst, ssrc0, ssrc1) = (
            (data_word >> 16) & 0x7F,
            data_word & 0xFF,
            (data_word >> 8) & 0xFF,
        );
        match (previous.encoding, previous.name()) {
            (Encoding::Sop2, Some(operation @ ("s_add_u32" | "s_sub_u32")))
                if sdst == n && ssrc0 == n && ssrc1 == 0xFF && delta.is_none() =>
            {
                // The low dword of a signed 64-bit offset: a backward jump
                // adds a negative one (its high dword is -1).
                let literal = i64::from(previous.words[1] as i32);
                delta = Some(if operation == "s_add_u32" {
                    literal
                } else {
                    -literal
                });
            }
            (Encoding::Sop1, Some("s_getpc_b64")) if sdst == n => {
                let Some(delta) = delta else { break };
                // s_getpc_b64 yields the address of the instruction after it.
                return usize::try_from(previous.offset as i64 + 4 + delta)
                    .ok()
                    .filter(|&item| item < length)
                    .map(Some)
                    .ok_or(isa(setpc.offset, "far jump target outside the code"));
            }
            _ => {}
        }
        location = previous.offset;
    }
    Ok(None)
}

fn instruction(code: &[u8], displacement: usize) -> Result<Instruction, ShaderError> {
    let data_word = |number: usize| {
        code.get(displacement + 4 * number..displacement + 4 * number + 4)
            .map(|item| u32::from_le_bytes(item.try_into().expect("4 bytes")))
            .ok_or(isa(
                displacement,
                "instruction runs past the end of the code",
            ))
    };
    let w = data_word(0)?;
    let (encoding, opcode, length) = if w >> 31 == 0 {
        let src0 = w & 0x1FF;
        // Literal constant, SDWA, DPP16, DPP8, DPP8 with fetch-inactive.
        let extra = usize::from(matches!(src0, 0xFF | 0xF9 | 0xFA | 0xE9 | 0xEA));
        match w >> 25 {
            0x3F => {
                let opcode = (w >> 9) & 0xFF;
                // v_nop, v_pipeflush and v_clrexcp ignore SRC0.
                let length = if matches!(opcode, 0x00 | 0x1b | 0x41) {
                    1
                } else {
                    1 + extra
                };
                (Encoding::Vop1, opcode, length)
            }
            0x3E => (Encoding::Vopc, (w >> 17) & 0xFF, 1 + extra),
            operation => {
                let mk_ak = name(Encoding::Vop2, operation as u16).is_some_and(|n| {
                    matches!(
                        n,
                        "v_madmk_f32"
                            | "v_madak_f32"
                            | "v_fmamk_f32"
                            | "v_fmaak_f32"
                            | "v_madmk_f16"
                            | "v_madak_f16"
                            | "v_fmamk_f16"
                            | "v_fmaak_f16"
                    )
                });
                (Encoding::Vop2, operation, 1 + extra.max(usize::from(mk_ak)))
            }
        }
    } else if w >> 30 == 0b10 {
        let literal = |srcs: &[u32]| 1 + usize::from(srcs.contains(&0xFF));
        match w >> 23 {
            0x17D => (Encoding::Sop1, (w >> 8) & 0xFF, literal(&[w & 0xFF])),
            0x17E => (
                Encoding::Sopc,
                (w >> 16) & 0x7F,
                literal(&[w & 0xFF, (w >> 8) & 0xFF]),
            ),
            0x17F => (Encoding::Sopp, (w >> 16) & 0x7F, 1),
            _ if w >> 28 == 0b1011 => {
                let operation = (w >> 23) & 0x1F;
                let imm32 = name(Encoding::Sopk, operation as u16) == Some("s_setreg_imm32_b32");
                (Encoding::Sopk, operation, 1 + usize::from(imm32))
            }
            _ => (
                Encoding::Sop2,
                (w >> 23) & 0x7F,
                literal(&[w & 0xFF, (w >> 8) & 0xFF]),
            ),
        }
    } else {
        let vop3 = |w1: u32| {
            2 + usize::from(
                [w1, w1 >> 9, w1 >> 18]
                    .iter()
                    .any(|item| item & 0x1FF == 0xFF),
            )
        };
        match w >> 26 {
            0x32 => (Encoding::Vintrp, (w >> 16) & 0x3, 1),
            0x33 => (Encoding::Vop3p, (w >> 16) & 0x7F, vop3(data_word(1)?)),
            0x35 => (Encoding::Vop3, (w >> 16) & 0x3FF, vop3(data_word(1)?)),
            0x36 => (Encoding::Ds, (w >> 18) & 0xFF, 2),
            0x37 => {
                let encoding = match (w >> 14) & 3 {
                    0 => Encoding::Flat,
                    1 => Encoding::Scratch,
                    2 => Encoding::Global,
                    _ => return Err(isa(displacement, "reserved FLAT segment")),
                };
                (encoding, (w >> 18) & 0x7F, 2)
            }
            0x38 => (Encoding::Mubuf, (w >> 18) & 0x7F | (w >> 25 & 1) << 7, 2),
            0x3A => (
                Encoding::Mtbuf,
                (w >> 16) & 0x7 | (data_word(1)? >> 21 & 1) << 3,
                2,
            ),
            // Bits 2:1 count extra dwords of non-sequential address registers.
            0x3C => (
                Encoding::Mimg,
                (w >> 18) & 0x7F | (w & 1) << 7,
                2 + (w as usize >> 1 & 3),
            ),
            0x3D => (Encoding::Smem, (w >> 18) & 0xFF, 2),
            0x3E => (Encoding::Exp, 0, 2),
            _ => return Err(isa(displacement, "unknown encoding")),
        }
    };
    Ok(Instruction {
        offset: displacement,
        encoding,
        opcode: opcode as u16,
        words: (0..length).map(data_word).collect::<Result<_, _>>()?,
    })
}

/// Builds a direct O(1) opcode lookup table at compile time from a sorted
/// `(opcode, name)` slice.
const fn lut<const N: usize>(entries: &[(u16, &'static str)]) -> [Option<&'static str>; N] {
    let mut output = [None; N];
    let mut i = 0;
    while i < entries.len() {
        let (operation, label) = entries[i];
        assert!((operation as usize) < N, "opcode exceeds LUT capacity");
        output[operation as usize] = Some(label);
        i += 1;
    }
    output
}

const SOP2_LUT: [Option<&'static str>; 64] = lut(opcodes::SOP2);
const SOPK_LUT: [Option<&'static str>; 32] = lut(opcodes::SOPK);
const SOP1_LUT: [Option<&'static str>; 80] = lut(opcodes::SOP1);
const SOPC_LUT: [Option<&'static str>; 24] = lut(opcodes::SOPC);
const SOPP_LUT: [Option<&'static str>; 48] = lut(opcodes::SOPP);
const SMEM_LUT: [Option<&'static str>; 176] = lut(opcodes::SMEM);
const VOP2_LUT: [Option<&'static str>; 64] = lut(opcodes::VOP2);
const VOP1_LUT: [Option<&'static str>; 112] = lut(opcodes::VOP1);
const VOPC_LUT: [Option<&'static str>; 256] = lut(opcodes::VOPC);
const VOP3_LUT: [Option<&'static str>; 900] = lut(opcodes::VOP3);
const VOP3P_LUT: [Option<&'static str>; 40] = lut(opcodes::VOP3P);
const VINTRP_LUT: [Option<&'static str>; 4] = lut(opcodes::VINTRP);
const DS_LUT: [Option<&'static str>; 256] = lut(opcodes::DS);
const MUBUF_LUT: [Option<&'static str>; 144] = lut(opcodes::MUBUF);
const MTBUF_LUT: [Option<&'static str>; 16] = lut(opcodes::MTBUF);
const MIMG_LUT: [Option<&'static str>; 240] = lut(opcodes::MIMG);
const FLAT_LUT: [Option<&'static str>; 104] = lut(opcodes::FLAT);
const GLOBAL_LUT: [Option<&'static str>; 104] = lut(opcodes::GLOBAL);
const SCRATCH_LUT: [Option<&'static str>; 40] = lut(opcodes::SCRATCH);

#[inline]
fn name(encoding: Encoding, opcode: u16) -> Option<&'static str> {
    let (table, operation): (&[Option<&'static str>], u16) = match encoding {
        Encoding::Sop2 => (&SOP2_LUT, opcode),
        Encoding::Sopk => (&SOPK_LUT, opcode),
        Encoding::Sop1 => (&SOP1_LUT, opcode),
        Encoding::Sopc => (&SOPC_LUT, opcode),
        Encoding::Sopp => (&SOPP_LUT, opcode),
        Encoding::Smem => (&SMEM_LUT, opcode),
        Encoding::Vop2 => (&VOP2_LUT, opcode),
        Encoding::Vop1 => (&VOP1_LUT, opcode),
        Encoding::Vopc => (&VOPC_LUT, opcode),
        // VOP3 also encodes the VOPC, VOP2 and VOP1 opcodes at fixed bases.
        Encoding::Vop3 => match opcode {
            0x000..0x100 => (&VOPC_LUT, opcode),
            0x100..0x140 => (&VOP2_LUT, opcode - 0x100),
            0x180..0x200 => (&VOP1_LUT, opcode - 0x180),
            _ => (&VOP3_LUT, opcode),
        },
        Encoding::Vop3p => (&VOP3P_LUT, opcode),
        Encoding::Vintrp => (&VINTRP_LUT, opcode),
        Encoding::Ds => (&DS_LUT, opcode),
        Encoding::Mubuf => (&MUBUF_LUT, opcode),
        Encoding::Mtbuf => (&MTBUF_LUT, opcode),
        Encoding::Mimg => (&MIMG_LUT, opcode),
        Encoding::Exp => return Some("exp"),
        Encoding::Flat => (&FLAT_LUT, opcode),
        Encoding::Global => (&GLOBAL_LUT, opcode),
        Encoding::Scratch => (&SCRATCH_LUT, opcode),
    };
    table.get(usize::from(operation)).copied().flatten()
}

/// The instruction kinds in a program's code that admit the translator sources scoped to
/// them (`emit::rules_for`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Features {
    pub bvh: bool,
    pub perm_or_movrel: bool,
}

impl Features {
    pub const ALL: Self = Self {
        bvh: true,
        perm_or_movrel: true,
    };

    fn with(self, name: &str) -> Self {
        Self {
            bvh: self.bvh || name.starts_with("image_bvh"),
            perm_or_movrel: self.perm_or_movrel
                || name == "v_perm_b32"
                || name.starts_with("v_movrel"),
        }
    }
}

/// [`Features`] of every instruction reachable in `code`; [`Features::ALL`] when the code
/// does not decode or holds an opcode without a name.
pub fn scan_features(code: &[u8]) -> Features {
    let Ok(instructions) = decode(code) else {
        return Features::ALL;
    };
    instructions
        .iter()
        .try_fold(Features::default(), |f, i| {
            i.name().map(|item| f.with(item))
        })
        .unwrap_or(Features::ALL)
}

fn isa(displacement: usize, reason: &'static str) -> ShaderError {
    ShaderError::Isa {
        offset: displacement,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_features_finds_gated_kinds_and_opens_everything_on_bad_code() {
        let raw_bytes = |data_words: &[u32]| {
            data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        let finish = 0xBF81_0000;
        assert_eq!(scan_features(&raw_bytes(&[finish])), Features::default());
        assert_eq!(
            scan_features(&raw_bytes(&[0x7E00_8700, finish])),
            Features {
                bvh: false,
                perm_or_movrel: true
            }
        );
        assert_eq!(
            scan_features(&raw_bytes(&[0xD744_0000, 0x0402_0100, finish])),
            Features {
                bvh: false,
                perm_or_movrel: true
            }
        );
        assert_eq!(scan_features(&[0, 0, 0]), Features::ALL);
        assert_eq!(
            scan_features(&raw_bytes(&[0x7E00_8700, 0xBF9C_0000, finish])),
            Features::ALL
        );
    }

    #[test]
    fn opcode_lut_matches_binary_search_for_all_encodings() {
        use opcodes as t;
        let check = |enc: Encoding, table: &[(u16, &'static str)], maximum_operation: u16| {
            for index in 0..=maximum_operation {
                let expected = table
                    .binary_search_by_key(&index, |&(o, _)| o)
                    .ok()
                    .map(|item| table[item].1);
                assert_eq!(
                    name(enc, index),
                    expected,
                    "mismatch for {enc:?} op={index:#x}"
                );
            }
        };
        check(Encoding::Sop2, t::SOP2, 0x40);
        check(Encoding::Sopk, t::SOPK, 0x20);
        check(Encoding::Sop1, t::SOP1, 0x50);
        check(Encoding::Sopc, t::SOPC, 0x18);
        check(Encoding::Sopp, t::SOPP, 0x30);
        check(Encoding::Smem, t::SMEM, 0xb0);
        check(Encoding::Vop2, t::VOP2, 0x40);
        check(Encoding::Vop1, t::VOP1, 0x70);
        check(Encoding::Vopc, t::VOPC, 0x100);
        check(Encoding::Vop3p, t::VOP3P, 0x28);
        check(Encoding::Vintrp, t::VINTRP, 0x04);
        check(Encoding::Ds, t::DS, 0x100);
        check(Encoding::Mubuf, t::MUBUF, 0x90);
        check(Encoding::Mtbuf, t::MTBUF, 0x10);
        check(Encoding::Mimg, t::MIMG, 0xf0);
        check(Encoding::Flat, t::FLAT, 0x68);
        check(Encoding::Global, t::GLOBAL, 0x68);
        check(Encoding::Scratch, t::SCRATCH, 0x28);
        // VOP3 aliases VOPC/VOP2/VOP1 at fixed bases plus its own range up to 0x380.
        for index in 0..=0x390u16 {
            let (tbl, adj) = match index {
                0x000..0x100 => (t::VOPC, index),
                0x100..0x140 => (t::VOP2, index - 0x100),
                0x180..0x200 => (t::VOP1, index - 0x180),
                _ => (t::VOP3, index),
            };
            let expected = tbl
                .binary_search_by_key(&adj, |&(o, _)| o)
                .ok()
                .map(|item| tbl[item].1);
            assert_eq!(
                name(Encoding::Vop3, index),
                expected,
                "Vop3 mismatch at {index:#x}"
            );
        }
        assert_eq!(name(Encoding::Exp, 0), Some("exp"));
    }

    #[test]
    fn valu_dwords_matches_split_for_all_valu_opcodes() {
        for &(operation, label) in opcodes::VOP1
            .iter()
            .chain(opcodes::VOP2)
            .chain(opcodes::VOPC)
            .chain(opcodes::VOP3)
            .chain(opcodes::VOP3P)
        {
            let _ = operation;
            let actual = fields::valu_dwords(label);
            let pieces: Vec<&str> = label.split('_').collect();
            let expected = match label {
                "v_lshlrev_b64" | "v_lshrrev_b64" | "v_ashrrev_i64" => (2, [1, 2, 2]),
                "v_ldexp_f64" | "v_trig_preop_f64" | "v_cmp_class_f64" | "v_cmpx_class_f64" => {
                    (2, [2, 1, 2])
                }
                "v_mad_u64_u32" | "v_mad_i64_i32" => (2, [1, 1, 2]),
                "v_qsad_pk_u16_u8" | "v_mqsad_pk_u16_u8" => (2, [2, 1, 2]),
                "v_mqsad_u32_u8" => (4, [2, 1, 4]),
                "v_frexp_exp_i32_f64" => (1, [2; 3]),
                _ if pieces.len() == 4 && pieces[1] == "cvt" => (
                    fields::type_dwords(pieces[2]),
                    [fields::type_dwords(pieces[3]); 3],
                ),
                _ => {
                    let type_dwords_result =
                        fields::type_dwords(pieces.last().copied().unwrap_or(""));
                    (type_dwords_result, [type_dwords_result; 3])
                }
            };
            assert_eq!(actual, expected, "valu_dwords mismatch for {label}");
        }
    }

    #[test]
    fn decode_handles_branches_and_sorts_by_offset() {
        // Synthetic GFX10 program: s_cbranch_scc1 +2 -> v_add_f32 -> s_endpgm | v_mul_f32 -> s_endpgm
        let data_words: [u32; 5] = [
            0xBF85_0002, // offset 0:  s_cbranch_scc1 +2 (target offset 12)
            0x0600_0200, // offset 4:  v_add_f32 v0, v0, v1 (VOP2 op 3)
            0xBF81_0000, // offset 8:  s_endpgm
            0x0E00_0200, // offset 12: v_mul_f32 v0, v0, v1 (VOP2 op 7)
            0xBF81_0000, // offset 16: s_endpgm
        ];
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        let list = decode(&code).expect("decode synthetic program");
        let offsets: Vec<usize> = list.iter().map(|this_list| this_list.offset).collect();
        assert_eq!(offsets, vec![0, 4, 8, 12, 16]);
        assert_eq!(list[0].name(), Some("s_cbranch_scc1"));
        assert_eq!(list[2].name(), Some("s_endpgm"));
        assert_eq!(list[4].name(), Some("s_endpgm"));
    }

    #[test]
    fn operandless_vop1_always_decodes_as_one_dword() {
        // v_nop (0x00), v_pipeflush (0x1b), v_clrexcp (0x41) ignore SRC0 even
        // when the console compiler puts a shader hash hitting 0xFF/SDWA/DPP.
        for (operation, expected_name) in [
            (0x00u32, "v_nop"),
            (0x1b, "v_pipeflush"),
            (0x41, "v_clrexcp"),
        ] {
            for src0 in [0xFFu32, 0xF9, 0xFA, 0xE9, 0xEA] {
                let w = (0x3F << 25) | (0x5Au32 << 17) | (operation << 9) | src0;
                let data_words = [w, 0xBF81_0000]; // followed directly by s_endpgm
                let code: Vec<u8> = data_words
                    .iter()
                    .flat_map(|data_word| data_word.to_le_bytes())
                    .collect();
                let instructions = decode(&code).unwrap_or_else(|error| {
                    panic!("{expected_name} src0={src0:#x} failed to decode: {error}")
                });
                assert_eq!(instructions.len(), 2, "{expected_name} src0={src0:#x}");
                assert_eq!(instructions[0].name(), Some(expected_name));
                assert_eq!(instructions[0].words, vec![w]);
                assert_eq!(instructions[0].fields(false), Fields::Valu(Valu::default()));
                assert_eq!(instructions[1].offset, 4);
                assert_eq!(instructions[1].name(), Some("s_endpgm"));
            }
        }
        // A regular VOP1 (v_mov_b32 = 0x01) with SRC0 = 0xFF still takes 2 dwords.
        let v_mov_lit: u32 = (0x3F << 25) | (0x01 << 9) | 0xFF;
        let data_words = [v_mov_lit, 0x1234_5678, 0xBF81_0000];
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        let instructions = decode(&code).unwrap();
        assert_eq!(instructions.len(), 2);
        assert_eq!(instructions[0].words, vec![v_mov_lit, 0x1234_5678]);
        assert_eq!(instructions[1].offset, 8);
    }

    #[test]
    fn image_get_lod_drops_array_slice_coordinate() {
        let mimg = |operation: u32, dimension: u32, a16: bool, nsa_dwords: u32| -> Instruction {
            let w0 = (0x3C << 26)
                | ((operation & 0x7F) << 18)
                | (0xF << 8)
                | ((dimension & 7) << 3)
                | ((nsa_dwords & 3) << 1)
                | ((operation >> 7) & 1);
            let w1 = (u32::from(a16) << 30) | (1 << 21) | (4 << 16) | (2 << 8) | 10;
            let mut data_words = vec![w0, w1];
            data_words.extend((0..nsa_dwords).map(|index| 11 + index));
            let code: Vec<u8> = data_words
                .iter()
                .chain(&[0xBF81_0000])
                .flat_map(|item| item.to_le_bytes())
                .collect();
            decode(&code).unwrap().into_iter().next().unwrap()
        };
        let address_count = |instruction: &Instruction| -> usize {
            match instruction.fields(false) {
                Fields::Image { addr: address, .. } => match address.as_slice() {
                    [Operand::Vector { dwords, .. }] => usize::from(*dwords),
                    many => many.len(),
                },
                another => panic!("expected Fields::Image, got {another:?}"),
            }
        };
        // image_get_lod = 0x60: dim 4 (1D_ARRAY) -> 1 coord; dim 5 (2D_ARRAY) -> 2 coords.
        assert_eq!(address_count(&mimg(0x60, 4, false, 0)), 1);
        assert_eq!(address_count(&mimg(0x60, 4, true, 0)), 1);
        assert_eq!(address_count(&mimg(0x60, 5, false, 0)), 2);
        assert_eq!(address_count(&mimg(0x60, 5, true, 0)), 1);
        // NSA with 1 extra dword (2 address registers for 2D_ARRAY image_get_lod, not 3).
        assert_eq!(address_count(&mimg(0x60, 5, false, 1)), 2);
        // image_sample = 0x20 keeps the array slice: dim 5 -> 3 (a16=false) / 2 (a16=true).
        assert_eq!(address_count(&mimg(0x20, 5, false, 0)), 3);
        assert_eq!(address_count(&mimg(0x20, 5, true, 0)), 2);
    }

    #[test]
    fn decode_straight_line_and_far_jump_with_lazy_slot() {
        // Straight-line program with trailing data never allocates visited slots.
        let data_words = [0xBF80_0000u32, 0xBF81_0000, 0xDEAD_BEEF, 0xCAFE_BABE];
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();
        let list = decode(&code).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].offset, 0);
        assert_eq!(list[1].offset, 4);

        // Far jump as the very first control-flow change (slot is empty when far_jump inspects prefix):
        // 0x00: s_getpc_b64 s[4:5]          (SOP1 op 0x1c, sdst=4)
        // 0x04: s_add_u32 s4, s4, lit(12)   (SOP2 op 0x00, sdst=4, src0=4, src1=0xFF) -> target = 0x04 + 12 = 0x10
        // 0x0c: s_setpc_b64 s[4:5]          (SOP1 op 0x1d, src0=4)
        // 0x10: s_endpgm
        let far_words = [
            0xBE80_0000 | (4 << 16) | (0x1c << 8),
            0x8000_0000 | (4 << 16) | (0xFF << 8) | 4,
            12u32,
            0xBE80_0000 | (0x1d << 8) | 4,
            0xBF81_0000,
        ];
        let far_code: Vec<u8> = far_words
            .iter()
            .flat_map(|far_word| far_word.to_le_bytes())
            .collect();
        let far_list = decode(&far_code).unwrap();
        let offsets: Vec<usize> = far_list
            .iter()
            .map(|this_far_list| this_far_list.offset)
            .collect();
        assert_eq!(offsets, vec![0, 4, 12, 16]);
        assert_eq!(far_list[3].name(), Some("s_endpgm"));
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_decode_and_ir_build() {
        use std::time::Instant;
        // 2,000-instruction synthetic GFX10 program (v_add_f32 / v_mul_f32 / v_cvt_f32_u32 + s_endpgm).
        let n = 2_000usize;
        let mut data_words = Vec::with_capacity(n + 1);
        for index in 0..n {
            let target = (index % 32) as u32;
            let src1 = ((index + 1) % 32) as u32;
            let src0 = 256 + ((index + 2) % 32) as u32; // VGPR
            let w = match index % 3 {
                0 => (0x03 << 25) | (target << 17) | (src1 << 9) | src0, // v_add_f32
                1 => (0x07 << 25) | (target << 17) | (src1 << 9) | src0, // v_mul_f32
                _ => (0x3F << 25) | (target << 17) | (0x06 << 9) | src0, // v_cvt_f32_u32 (VOP1)
            };
            data_words.push(w);
        }
        data_words.push(0xBF81_0000); // s_endpgm
        let code: Vec<u8> = data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect();

        let iters = 200usize;
        let t0 = Instant::now();
        let mut total = 0usize;
        for _ in 0..iters {
            let build_result = crate::ir::build(&code, false, 64).expect("ir::build");
            total += build_result.blocks[0].insts.len();
        }
        let dt = t0.elapsed();
        std::hint::black_box(total);
        eprintln!(
            "gfx10::decode + ir::build ({iters} x {n} insts): {:.2} ms ({:.2} us/shader)",
            dt.as_secs_f64() * 1e3,
            dt.as_secs_f64() * 1e6 / iters as f64,
        );
    }
}
