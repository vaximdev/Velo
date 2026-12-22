//! `VELO_F16_NATIVE=1` (off unset): the console's 16-bit float results narrowed from the f32
//! the lowering computes them in by a shorter sequence that gives the same bits as the
//! emulation (`Lower::f16_emulated`) for every input (GPL-3.0-or-later)
//! (`emit/f16native.rs`, GPL-3.0-or-later), its live mode only.
//!
//! What it saves: the emulation's path for results below the smallest normal half (a variable
//! shift with a sticky bit and a tie test, about twenty operations) becomes one exact scaling
//! (the exponent field moved up by 24), a `Round_ne`/`Round_z` to an integer and an `fptoui`.
//! Only operations whose results D3D fixes exactly are used, so the bits cannot differ by card:
//! the host's own half conversion is not (D3D lets it round toward zero where the console rounds
//! to nearest even). A switch of the translation (`crate::SWITCHES`): its shaders are translated
//! again once when it changes.

use std::env;
use std::sync::OnceLock;
/// Whether the bit-exact short f32->f16 narrowing form is emitted (default ON; `VELO_F16_NATIVE=0` disables).
pub(crate) fn live() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !env::var("VELO_F16_NATIVE").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"))
    })
}

/// Both forms on the bits, as the lowering emits them (for the tests).
#[cfg(test)]
mod model {
    pub fn emulated(x: u32, rtz: bool) -> u32 {
        let sign = (x >> 16) & 0x8000;
        let a = x & 0x7FFF_FFFF;
        let rebased = a.wrapping_sub(0x3800_0000);
        let normal = if rtz {
            rebased >> 13
        } else {
            let lsb = (rebased >> 13) & 1;
            rebased.wrapping_add(0xFFF).wrapping_add(lsb) >> 13
        };
        let (inf, big) = (0x7C00, if rtz { 0x7BFF } else { 0x7C00 });
        let normal = if normal >= inf { big } else { normal };
        let normal = if a == 0x7F80_0000 { inf } else { normal };
        let e = a >> 23;
        let s = 126u32.wrapping_sub(e).min(31);
        let mant = if e == 0 {
            0
        } else {
            (a & 0x7F_FFFF) | 0x80_0000
        };
        let wrapping_shr_result = mant.wrapping_shr(s);
        let den = if rtz {
            wrapping_shr_result
        } else {
            let s1 = s.wrapping_sub(1);
            let half = mant.wrapping_shr(s1) & 1;
            let remainder = u32::from(mant & 1u32.wrapping_shl(s1).wrapping_sub(1) != 0);
            wrapping_shr_result.wrapping_add(half & (remainder | (wrapping_shr_result & 1)))
        };
        let r = if a < 0x3880_0000 { den } else { normal };
        let r = if a > 0x7F80_0000 {
            ((a >> 13) & 0x3FF) | 0x7E00
        } else {
            r
        };
        r | sign
    }

    pub fn short(x: u32, rtz: bool) -> u32 {
        let sign = (x >> 16) & 0x8000;
        let a = x & 0x7FFF_FFFF;
        let rebased = a.wrapping_sub(0x3800_0000);
        let normal = if rtz {
            rebased >> 13
        } else {
            let lsb = (rebased >> 13) & 1;
            rebased.wrapping_add(0xFFF).wrapping_add(lsb) >> 13
        };
        let over = normal >= 0x7C00;
        let normal = if rtz {
            let big = if over { 0x7BFF } else { normal };
            if a == 0x7F80_0000 { 0x7C00 } else { big }
        } else if over {
            0x7C00
        } else {
            normal
        };
        let from_bits_result = f32::from_bits(a.wrapping_add(0x0C00_0000));
        let f = if rtz {
            from_bits_result.trunc()
        } else {
            from_bits_result.round_ties_even()
        };
        let den = f as u32;
        let r = if a < 0x3880_0000 { den } else { normal };
        let r = if a > 0x7F80_0000 {
            ((a >> 13) & 0x3FF) | 0x7E00
        } else {
            r
        };
        r | sign
    }
}

#[cfg(test)]
mod tests {
    use super::model::{emulated, short};

    #[test]
    fn the_short_form_gives_the_emulations_bits() {
        // Every f32 below the smallest normal half and around it (the part that differs), then a
        // spread over all of them, both signs, both roundings.
        let below = (0..0x3900_0000u32).step_by(7919);
        let around = (0x387F_0000..0x3881_0000u32).step_by(3);
        let spread = (0..=u32::MAX).step_by(65_537);
        let specials = [
            0x7F80_0000,
            0x7F80_0001,
            0x7FC0_0000,
            0x477F_E000,
            0x477F_F000,
            0x4780_0000,
            0x3380_0000,
            0x3380_0001,
        ];
        for item in below.chain(around).chain(spread).chain(specials) {
            for item in [item, item | 0x8000_0000] {
                for rtz in [false, true] {
                    assert_eq!(
                        short(item, rtz),
                        emulated(item, rtz),
                        "{item:#010x} rtz={rtz}"
                    );
                }
            }
        }
    }
}
