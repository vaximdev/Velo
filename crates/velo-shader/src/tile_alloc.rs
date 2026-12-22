//! Wave32 per-lane tile-list allocation patch for wave64 compute shaders.
//!
//! On 32-lane hosts, the two halves of a 64-lane console wave can reach a
//! shared tile-list allocation on different loop passes. A half without the
//! elected lane then takes slots reserved by another pass or wave, overwriting
//! earlier tiles. When a program matches the exact two-allocation pattern
//! (`buffer_atomic_add` `glc` at byte offsets 0 and 32 on the same buffer),
//! this rewrites both allocations so each active lane adds 1 and uses its own
//! atomic return value as its slot.
//!
//! Wave32 tile-list allocation patch (GPL-3.0-or-later).

use crate::HwStage;
use crate::emit;
use crate::gfx10;
use crate::gfx10::{Fields, Instruction, Operand};
use std::env;

/// Environment switch to disable the patch (`VELO_TILE_ALLOC_PATCH=0`).
const SWITCH: &str = "VELO_TILE_ALLOC_PATCH";

const S_NOP: u32 = 0xBF80_0000;

/// Whether the patch is enabled (on by default on 32-lane hosts).
fn enabled() -> bool {
    env::var(SWITCH).ok().as_deref() != Some("0")
}

/// Applies the tile-list allocation patch when running for a 32-lane host.
pub(crate) fn patch_on(stage: HwStage, wave64: bool, code: &mut [u8]) {
    if enabled() && emit::host_uses_wave32() {
        patch_code(stage, wave64, code);
    }
}

/// One matched allocation site and the instruction indices to rewrite.
struct Match {
    cmpx_idx: usize,
    bcnt_idx: usize,
    count_s: u8,
    res_v: u8,
    lo_idx: usize,
    lo_v: u8,
    rfl_idx: usize,
    base_s: u8,
    hi_idx: usize,
    hi_v: u8,
}

/// Checks `code` for the exact two-allocation wave64 compute pattern and
/// rewrites both allocations in place. Returns `true` if patched.
pub(crate) fn patch_code(stage: HwStage, wave64: bool, code: &mut [u8]) -> bool {
    if stage != HwStage::Cs || !wave64 {
        return false;
    }
    let Ok(instructions) = gfx10::decode(code) else {
        return false;
    };

    let mut atomics = Vec::new();
    for (index, instruction) in instructions.iter().enumerate() {
        if instruction.name() == Some("buffer_atomic_add")
            && let Fields::Buffer {
                data:
                    Some(Operand::Vector {
                        reg: register,
                        dwords: 1,
                    }),
                rsrc,
                offset: displacement,
                cache,
                ..
            } = instruction.fields(wave64)
            && cache.glc
        {
            atomics.push((index, register, rsrc, displacement));
        }
    }

    if atomics.len() != 2 {
        return false;
    }
    let (idx0, res0, rsrc0, off0) = atomics[0];
    let (idx1, res1, rsrc1, off1) = atomics[1];
    if rsrc0 != rsrc1 || !matches!((off0, off1), (0, 32) | (32, 0)) {
        return false;
    }

    let Some(m0) = match_site(&instructions, wave64, idx0, res0) else {
        return false;
    };
    let Some(m1) = match_site(&instructions, wave64, idx1, res1) else {
        return false;
    };

    apply_match(code, &instructions, &m0);
    apply_match(code, &instructions, &m1);
    true
}

fn is_skipped_preamble(instruction: &Instruction) -> bool {
    instruction
        .name()
        .is_some_and(|value| value == "s_nop" || value.starts_with("s_waitcnt"))
}

fn match_site(
    instructions: &[Instruction],
    wave64: bool,
    add_index: usize,
    resource_v: u8,
) -> Option<Match> {
    // Four instructions before the atomic add, skipping s_nop and s_waitcnt*.
    let mut previous = [0usize; 4];
    let mut located = 0;
    let mut scan = add_index;
    while scan > 0 && located < 4 {
        scan -= 1;
        if is_skipped_preamble(&instructions[scan]) {
            continue;
        }
        previous[located] = scan;
        located += 1;
    }
    if located < 4 {
        return None;
    }
    let [mov_index, bcnt_index, branch_index, cmpx_index] = previous;

    // 1. v_mov_b32 v<result>, s<count>
    let count_s = match (
        instructions[mov_index].name(),
        instructions[mov_index].fields(wave64),
    ) {
        (Some("v_mov_b32"), Fields::Valu(v))
            if v.sdwa.is_none()
                && v.dpp.is_none()
                && v.dst
                    == Some(Operand::Vector {
                        reg: resource_v,
                        dwords: 1,
                    })
                && v.src.len() == 1 =>
        {
            match v.src[0] {
                Operand::Scalar { code, dwords: 1 } if code <= 105 => code,
                _ => return None,
            }
        }
        _ => return None,
    };

    // 2. s_bcnt1_i32_b64 s<count>, ...
    match (
        instructions[bcnt_index].name(),
        instructions[bcnt_index].fields(wave64),
    ) {
        (
            Some("s_bcnt1_i32_b64"),
            Fields::Sop {
                dst: Some(Operand::Scalar { code, dwords: 1 }),
                ..
            },
        ) if code == count_s => {}
        _ => return None,
    }

    // 3. s_cbranch_execz
    if instructions[branch_index].name() != Some("s_cbranch_execz") {
        return None;
    }

    // 4. v_cmpx_*
    if !instructions[cmpx_index]
        .name()
        .is_some_and(|value| value.starts_with("v_cmpx_"))
    {
        return None;
    }

    // Within 10 instructions after the add: v_mbcnt_lo, v_readfirstlane_b32,
    // v_mbcnt_hi, v_add_nc_u32 with matching registers.
    let finish = (add_index + 11).min(instructions.len());
    let mut none = None;
    let mut rfl = None;
    let mut high = None;
    let mut add_slot = false;

    for (index, instruction) in instructions
        .iter()
        .enumerate()
        .take(finish)
        .skip(add_index + 1)
    {
        let name = instruction.name().unwrap_or("");
        if none.is_none() {
            if name == "v_mbcnt_lo_u32_b32"
                && let Fields::Valu(valu) = instruction.fields(wave64)
                && let Some(Operand::Vector {
                    reg: register,
                    dwords: 1,
                }) = valu.dst
            {
                none = Some((index, register));
            }
            continue;
        }
        let (_, low_v) = none.expect("checked");
        if rfl.is_none() {
            if name == "v_readfirstlane_b32"
                && let Fields::Valu(valu) = instruction.fields(wave64)
                && let Some(Operand::Scalar { code, dwords: 1 }) = valu.dst
                && code <= 105
                && valu.src.first()
                    == Some(&Operand::Vector {
                        reg: resource_v,
                        dwords: 1,
                    })
            {
                rfl = Some((index, code));
            }
            continue;
        }
        let (_, base_s) = rfl.expect("checked");
        if high.is_none() {
            if name == "v_mbcnt_hi_u32_b32"
                && let Fields::Valu(valu) = instruction.fields(wave64)
                && let Some(Operand::Vector {
                    reg: register,
                    dwords: 1,
                }) = valu.dst
                && valu.src.contains(&Operand::Vector {
                    reg: low_v,
                    dwords: 1,
                })
            {
                high = Some((index, register));
            }
            continue;
        }
        let (_, high_v) = high.expect("checked");
        if name == "v_add_nc_u32"
            && let Fields::Valu(valu) = instruction.fields(wave64)
            && valu.src.contains(&Operand::Scalar {
                code: base_s,
                dwords: 1,
            })
            && valu.src.contains(&Operand::Vector {
                reg: high_v,
                dwords: 1,
            })
        {
            add_slot = true;
            break;
        }
    }

    let (low_index, low_v) = none?;
    let (rfl_index, base_s) = rfl?;
    let (high_index, high_v) = high?;
    if !add_slot {
        return None;
    }

    // Nothing between the atomic add and v_mbcnt_hi writes `res_v`.
    if instructions[add_index + 1..high_index]
        .iter()
        .any(|instruction| writes_vgpr(instruction, wave64, resource_v))
    {
        return None;
    }

    Some(Match {
        cmpx_idx: cmpx_index,
        bcnt_idx: bcnt_index,
        count_s,
        res_v: resource_v,
        lo_idx: low_index,
        lo_v: low_v,
        rfl_idx: rfl_index,
        base_s,
        hi_idx: high_index,
        hi_v: high_v,
    })
}

fn overlaps_vgpr(op: Option<Operand>, target: u8) -> bool {
    matches!(
        op,
        Some(Operand::Vector { reg, dwords })
            if reg <= target && target < reg.saturating_add(dwords)
    )
}

fn writes_vgpr(instruction: &Instruction, wave64: bool, target: u8) -> bool {
    let name = instruction.name().unwrap_or("");
    match instruction.fields(wave64) {
        Fields::Valu(valu) => overlaps_vgpr(valu.dst, target),
        Fields::Vintrp { dst, .. } => overlaps_vgpr(Some(dst), target),
        Fields::Ds { dst, .. } => overlaps_vgpr(dst, target),
        Fields::Flat { dst, .. } => overlaps_vgpr(dst, target),
        Fields::Buffer {
            data: payload,
            cache,
            ..
        } => {
            (name.contains("_load_") || (name.contains("_atomic_") && cache.glc))
                && overlaps_vgpr(payload, target)
        }
        Fields::Image {
            data: payload,
            cache,
            ..
        } => {
            (name.starts_with("image_load")
                || name.starts_with("image_sample")
                || name.starts_with("image_gather")
                || name.starts_with("image_get_")
                || (name.contains("_atomic_") && cache.glc))
                && overlaps_vgpr(Some(payload), target)
        }
        Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } | Fields::Exp { .. } => {
            false
        }
    }
}

fn write_patched(code: &mut [u8], instruction: &Instruction, data_word: u32) {
    let location = instruction.offset;
    code[location..location + 4].copy_from_slice(&data_word.to_le_bytes());
    for index in 1..instruction.words.len() {
        code[location + 4 * index..location + 4 * index + 4].copy_from_slice(&S_NOP.to_le_bytes());
    }
}

fn apply_match(code: &mut [u8], instructions: &[Instruction], m: &Match) {
    // v_cmpx_* -> s_nop 0
    write_patched(code, &instructions[m.cmpx_idx], S_NOP);
    // s_bcnt1_i32_b64 -> s_mov_b32 s<count>, 1
    write_patched(
        code,
        &instructions[m.bcnt_idx],
        0xBE80_0381 | (u32::from(m.count_s) << 16),
    );
    // v_mbcnt_lo -> v_mov_b32 v<lo>, 0
    write_patched(
        code,
        &instructions[m.lo_idx],
        0x7E00_0280 | (u32::from(m.lo_v) << 17),
    );
    // v_readfirstlane_b32 -> s_mov_b32 s<base>, 0
    write_patched(
        code,
        &instructions[m.rfl_idx],
        0xBE80_0380 | (u32::from(m.base_s) << 16),
    );
    // v_mbcnt_hi -> v_mov_b32 v<hi>, v<result>
    write_patched(
        code,
        &instructions[m.hi_idx],
        0x7E00_0300 | (u32::from(m.hi_v) << 17) | u32::from(m.res_v),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_words(raw_bytes: &mut Vec<u8>, data_words: &[u32]) {
        for &data_word in data_words {
            raw_bytes.extend_from_slice(&data_word.to_le_bytes());
        }
    }

    fn v_cmpx_ne_u32(src0_sgpr: u8, vsrc1: u8) -> u32 {
        // VOPC opcode 0xD5 (v_cmpx_ne_u32)
        (0x3E << 25) | (0xD5 << 17) | (u32::from(vsrc1) << 9) | u32::from(src0_sgpr)
    }

    fn s_cbranch_execz(relative_dwords: i16) -> u32 {
        (0x17F << 23) | (0x008 << 16) | u32::from(relative_dwords as u16)
    }

    fn s_bcnt1_i32_b64_exec(sdst: u8) -> u32 {
        // SOP1 opcode 0x010 (s_bcnt1_i32_b64), src0 = exec_lo (126)
        (0x17D << 23) | (u32::from(sdst) << 16) | (0x010 << 8) | 126
    }

    fn v_mov_b32_sgpr(vdst: u8, sgpr: u8) -> u32 {
        (0x3F << 25) | (u32::from(vdst) << 17) | (0x001 << 9) | u32::from(sgpr)
    }

    fn buffer_atomic_add_glc(
        vdata: u8,
        vaddr: u8,
        rsrc_sgpr_base: u8,
        displacement: u16,
    ) -> [u32; 2] {
        // MUBUF opcode 0x032 (buffer_atomic_add), glc=1 (bit 14), offen=1 (bit 12)
        let w0 =
            (0x38 << 26) | (0x032 << 18) | (1 << 14) | (1 << 12) | u32::from(displacement & 0xFFF);
        // soffset = 0 inline const (128), srsrc = rsrc_sgpr_base / 4
        let w1 = (128 << 24)
            | (u32::from(rsrc_sgpr_base >> 2) << 16)
            | (u32::from(vdata) << 8)
            | u32::from(vaddr);
        [w0, w1]
    }

    fn vop3_2src(opcode: u16, vdst: u8, src0: u16, src1: u16) -> [u32; 2] {
        let w0 = (0x35 << 26) | (u32::from(opcode) << 16) | u32::from(vdst);
        let w1 = (u32::from(src1) << 9) | u32::from(src0);
        [w0, w1]
    }

    fn v_readfirstlane_b32(sdst: u8, vsrc: u8) -> u32 {
        (0x3F << 25) | (u32::from(sdst) << 17) | (0x002 << 9) | (256 + u32::from(vsrc))
    }

    fn v_add_nc_u32_vop2(vdst: u8, ssrc0: u8, vsrc1: u8) -> u32 {
        // VOP2 opcode 0x25 (v_add_nc_u32)
        (0x25 << 25) | (u32::from(vdst) << 17) | (u32::from(vsrc1) << 9) | u32::from(ssrc0)
    }

    const S_WAITCNT_0: u32 = (0x17F << 23) | (0x00C << 16);
    const S_ENDPGM: u32 = (0x17F << 23) | (0x001 << 16);

    struct AllocRegs {
        count_s: u8,
        res_v: u8,
        lo_v: u8,
        base_s: u8,
        hi_v: u8,
        slot_v: u8,
    }

    fn append_alloc_block(
        raw_bytes: &mut Vec<u8>,
        displacement: u16,
        allocation_registers: AllocRegs,
    ) {
        // v_cmpx_ne_u32 s2, v0 -> s_cbranch_execz +11 -> s_bcnt1 -> s_waitcnt -> v_mov -> buffer_atomic_add
        push_words(raw_bytes, &[v_cmpx_ne_u32(2, 0)]);
        push_words(raw_bytes, &[s_cbranch_execz(11)]);
        push_words(
            raw_bytes,
            &[s_bcnt1_i32_b64_exec(allocation_registers.count_s)],
        );
        push_words(raw_bytes, &[S_WAITCNT_0]);
        push_words(
            raw_bytes,
            &[v_mov_b32_sgpr(
                allocation_registers.res_v,
                allocation_registers.count_s,
            )],
        );
        push_words(
            raw_bytes,
            &buffer_atomic_add_glc(allocation_registers.res_v, 1, 8, displacement),
        );
        push_words(raw_bytes, &[S_WAITCNT_0]);
        push_words(
            raw_bytes,
            &vop3_2src(0x365, allocation_registers.lo_v, 126, 128),
        ); // v_mbcnt_lo_u32_b32
        push_words(
            raw_bytes,
            &[v_readfirstlane_b32(
                allocation_registers.base_s,
                allocation_registers.res_v,
            )],
        );
        push_words(
            raw_bytes,
            &vop3_2src(
                0x366,
                allocation_registers.hi_v,
                127,
                256 + u16::from(allocation_registers.lo_v),
            ),
        ); // v_mbcnt_hi_u32_b32
        push_words(
            raw_bytes,
            &[v_add_nc_u32_vop2(
                allocation_registers.slot_v,
                allocation_registers.base_s,
                allocation_registers.hi_v,
            )],
        );
    }

    const SITE_0: AllocRegs = AllocRegs {
        count_s: 10,
        res_v: 4,
        lo_v: 5,
        base_s: 11,
        hi_v: 6,
        slot_v: 7,
    };

    const SITE_1: AllocRegs = AllocRegs {
        count_s: 12,
        res_v: 14,
        lo_v: 15,
        base_s: 13,
        hi_v: 16,
        slot_v: 17,
    };

    fn build_sample_program() -> Vec<u8> {
        let mut code = Vec::new();
        append_alloc_block(&mut code, 0, SITE_0);
        append_alloc_block(&mut code, 32, SITE_1);
        push_words(&mut code, &[S_ENDPGM]);
        code
    }

    #[test]
    fn patches_matching_wave64_compute_program() {
        let mut code = build_sample_program();
        assert!(patch_code(HwStage::Cs, true, &mut code));

        let instructions = crate::gfx10::decode(&code).expect("patched code decodes");
        let names_and_fields: Vec<(&str, Fields)> = instructions
            .iter()
            .map(|instruction| (instruction.name().unwrap_or(""), instruction.fields(true)))
            .collect();

        // Both sequences must have the 5 instructions rewritten identically per site.
        assert!(
            !names_and_fields
                .iter()
                .any(|(n, _)| n.starts_with("v_cmpx_"))
        );
        assert!(
            !names_and_fields
                .iter()
                .any(|(n, _)| *n == "s_bcnt1_i32_b64")
        );
        assert!(
            !names_and_fields
                .iter()
                .any(|(n, _)| *n == "v_mbcnt_lo_u32_b32")
        );
        assert!(
            !names_and_fields
                .iter()
                .any(|(n, _)| *n == "v_readfirstlane_b32")
        );
        assert!(
            !names_and_fields
                .iter()
                .any(|(n, _)| *n == "v_mbcnt_hi_u32_b32")
        );

        // Verify exact rewritten operands for both sites (count s10/s12, lo v5/v15, base s11/s13, hi v6/v16, res v4/v14).
        let has_sop = |dst_s: u8, val: u8| {
            names_and_fields.iter().any(|(n, f)| {
                *n == "s_mov_b32"
                    && matches!(
                        f,
                        Fields::Sop {
                            dst: Some(Operand::Scalar { code, dwords: 1 }),
                            src,
                            ..
                        } if *code == dst_s && src.as_slice() == [Operand::Const(128 + val)]
                    )
            })
        };
        assert!(has_sop(10, 1));
        assert!(has_sop(11, 0));
        assert!(has_sop(12, 1));
        assert!(has_sop(13, 0));

        let has_vmov_zero = |dst_v: u8| {
            names_and_fields.iter().any(|(n, f)| {
                *n == "v_mov_b32"
                    && matches!(
                        f,
                        Fields::Valu(v)
                            if v.dst == Some(Operand::Vector { reg: dst_v, dwords: 1 })
                                && v.src == [Operand::Const(128)]
                    )
            })
        };
        assert!(has_vmov_zero(5));
        assert!(has_vmov_zero(15));

        let has_vmov_register = |dst_v: u8, src_v: u8| {
            names_and_fields.iter().any(|(n, f)| {
                *n == "v_mov_b32"
                    && matches!(
                        f,
                        Fields::Valu(v)
                            if v.dst == Some(Operand::Vector { reg: dst_v, dwords: 1 })
                                && v.src == [Operand::Vector { reg: src_v, dwords: 1 }]
                    )
            })
        };
        assert!(has_vmov_register(6, 4));
        assert!(has_vmov_register(16, 14));
    }

    #[test]
    fn skips_non_matching_programs() {
        let sample_program = build_sample_program();

        // Wrong stage or wave32.
        let mut wrong_stage = sample_program.clone();
        assert!(!patch_code(HwStage::Ps, true, &mut wrong_stage));
        assert_eq!(wrong_stage, sample_program);

        let mut wrong_wave = sample_program.clone();
        assert!(!patch_code(HwStage::Cs, false, &mut wrong_wave));
        assert_eq!(wrong_wave, sample_program);

        // Wrong offset (16 instead of 32).
        let mut wrong_off = Vec::new();
        append_alloc_block(&mut wrong_off, 0, SITE_0);
        append_alloc_block(&mut wrong_off, 16, SITE_1);
        push_words(&mut wrong_off, &[S_ENDPGM]);
        let initial = wrong_off.clone();
        assert!(!patch_code(HwStage::Cs, true, &mut wrong_off));
        assert_eq!(wrong_off, initial);

        // Different rsrc on second allocation.
        let mut difference_rsrc = Vec::new();
        append_alloc_block(&mut difference_rsrc, 0, SITE_0);
        push_words(
            &mut difference_rsrc,
            &[v_cmpx_ne_u32(2, 0), s_cbranch_execz(11)],
        );
        push_words(
            &mut difference_rsrc,
            &[
                s_bcnt1_i32_b64_exec(12),
                S_WAITCNT_0,
                v_mov_b32_sgpr(14, 12),
            ],
        );
        push_words(&mut difference_rsrc, &buffer_atomic_add_glc(14, 1, 12, 32));
        push_words(&mut difference_rsrc, &[S_WAITCNT_0]);
        push_words(&mut difference_rsrc, &vop3_2src(0x365, 15, 126, 128));
        push_words(&mut difference_rsrc, &[v_readfirstlane_b32(13, 14)]);
        push_words(&mut difference_rsrc, &vop3_2src(0x366, 16, 127, 256 + 15));
        push_words(
            &mut difference_rsrc,
            &[v_add_nc_u32_vop2(17, 13, 16), S_ENDPGM],
        );
        let initial = difference_rsrc.clone();
        assert!(!patch_code(HwStage::Cs, true, &mut difference_rsrc));
        assert_eq!(difference_rsrc, initial);

        // Clobbering v<result> between buffer_atomic_add and v_mbcnt_hi (lo_v == res_v).
        let mut clobber = Vec::new();
        append_alloc_block(&mut clobber, 0, AllocRegs { lo_v: 4, ..SITE_0 });
        append_alloc_block(&mut clobber, 32, SITE_1);
        push_words(&mut clobber, &[S_ENDPGM]);
        let initial = clobber.clone();
        assert!(!patch_code(HwStage::Cs, true, &mut clobber));
        assert_eq!(clobber, initial);
    }
}
