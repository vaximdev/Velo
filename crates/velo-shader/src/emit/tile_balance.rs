//! `CS_ShadowTileBalanceRTCost` (`7b2c3c1db2298f44`) with its tile loop
//! bounded as the console's array bounds it (`VELO_TILE_BALANCE_CLAMP`, on
//! unless `=0`).
//!
//! The program (wave64, 8 x 6 threads, no LDS) first fills a 12-entry
//! register array, `v11..v22`, with slices 1 to 12 of a 3D texture, then reads
//! a range `(lo, hi)` from slice 0 and loops `for i in lo..=hi` reading entry
//! `i` (`v_movrels_b32` at 0x14e4). On the PC some lanes read ranges past 11 and
//! run to the compute loop cap; clamping `hi` to `min(hi, 11)` before the loop
//! entry test keeps every valid range (`hi <= 11`) bit-identical and limits
//! out-of-range lanes to at most 12 iterations:
//!
//! ```text
//! 0x114c  v_cmp_gt_u32 vcc, v28, v29   ->  v_min_u32 v29, 11, v29
//! 0x116c  v_mov_b32 v42, v32           ->  v_cmp_gt_u32 vcc, v28, v29
//! ```
//!
//! At `0x116c`, `v42` already holds `0` from `v32` at `0x112c` and is unmodified
//! between `0x114c` and `0x116c`; `vcc` and `v29` are unused between them and
//! `vcc` is first read by `s_or_b64` at `0x1170`.

use crate::native::{HwStage, NativeProgram};
use std::env;
use std::sync::OnceLock;

/// First 16 hex digits of the container's BLAKE3 hash (`7b2c3c1db2298f44`).
const PROGRAM: &str = "7b2c3c1db2298f44";
/// Console GFX10 code size in bytes.
const CODE_BYTES: usize = 11_648;
/// Loop entry test `v_cmp_gt_u32 vcc, v28, v29` (`lo > hi`).
const ENTRY_TEST: usize = 0x114c;
const ENTRY_TEST_WORD: u32 = 0x7d88_3b1c;
/// `v_mov_b32 v42, v32` (writes the `0` that `v42` already holds).
const SPARE: usize = 0x116c;
const SPARE_WORD: u32 = 0x7e54_0320;
/// `v_min_u32 v29, 11, v29` (VOP2 0x13, inline constant 11 = 128 + 11 as src0).
const CLAMP_WORD: u32 = 0x263a_3a8b;
/// Last valid index of the 12-entry `v11..v22` register array.
pub(crate) const LAST_INDEX: u32 = 11;
const _: () = assert!(CLAMP_WORD & 0x1ff == 128 + LAST_INDEX);

#[cfg(test)]
thread_local! {
    static FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with `VELO_TILE_BALANCE_CLAMP` forced on or off for unit tests.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn with_clamp<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&FORCED, Some(enabled), callback)
}

/// `VELO_TILE_BALANCE_CLAMP`: on unless set to `0`.
fn clamp_on() -> bool {
    #[cfg(test)]
    if let Some(enabled) = FORCED.get() {
        return enabled;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env::var_os("VELO_TILE_BALANCE_CLAMP").is_none_or(|value| value != "0"))
}

fn word(code: &[u8], location: usize) -> u32 {
    u32::from_le_bytes(code[location..location + 4].try_into().unwrap())
}

/// Bounds `CS_ShadowTileBalanceRTCost`'s tile loop when enabled and `container`
/// matches `7b2c3c1db2298f44` with the expected machine-code words.
pub(super) fn apply(container: &[u8], native: &mut NativeProgram) -> bool {
    let located = clamp_on()
        && native.stage == HwStage::Cs
        && native.wave64
        && native.code.len() == CODE_BYTES
        && word(&native.code, ENTRY_TEST) == ENTRY_TEST_WORD
        && word(&native.code, SPARE) == SPARE_WORD
        && blake3::hash(container).to_hex()[..16] == *PROGRAM;
    if located {
        clamp(&mut native.code);
    }
    located
}

/// Applies the two-word clamp rewrite to verified `CS_ShadowTileBalanceRTCost` code.
pub(crate) fn clamp(code: &mut [u8]) {
    code[ENTRY_TEST..ENTRY_TEST + 4].copy_from_slice(&CLAMP_WORD.to_le_bytes());
    code[SPARE..SPARE + 4].copy_from_slice(&ENTRY_TEST_WORD.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx10;
    use crate::native::{ComputeIo, StageIo};

    fn names_at(code: &[u8]) -> (Option<&'static str>, Option<&'static str>) {
        let instructions = gfx10::decode(code).unwrap();
        let location = |displacement| {
            instructions
                .iter()
                .find(|instruction| instruction.offset == displacement)
                .and_then(gfx10::Instruction::name)
        };
        (location(ENTRY_TEST), location(SPARE))
    }

    #[test]
    fn only_the_program_is_bounded() {
        let mut code: Vec<u8> = (0..CODE_BYTES / 4)
            .flat_map(|index| {
                if index == CODE_BYTES / 4 - 1 {
                    0xbf81_0000u32
                } else {
                    0xbf80_0000
                }
                .to_le_bytes()
            })
            .collect();
        code[ENTRY_TEST..ENTRY_TEST + 4].copy_from_slice(&ENTRY_TEST_WORD.to_le_bytes());
        code[SPARE..SPARE + 4].copy_from_slice(&SPARE_WORD.to_le_bytes());
        let mut native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 80,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: 0,
                threads: [8, 6, 1],
            }),
            code: code.clone(),
        };
        assert!(!with_clamp(true, || apply(
            b"another container",
            &mut native
        )));
        assert_eq!(native.code, code);
        clamp(&mut native.code);
        assert_eq!(
            names_at(&native.code),
            (Some("v_min_u32"), Some("v_cmp_gt_u32"))
        );
        assert_eq!(
            native.code[SPARE..SPARE + 4],
            code[ENTRY_TEST..ENTRY_TEST + 4]
        );
    }
}
