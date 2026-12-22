//! Clean-room Rust surgical recompilation of the guest engine's hot LOD scale & multiplier
//! lookup functions (target title 1.0.2.1):
//!
//! - `vic_ComputeLodScale` (`+0x5070530`, 104 B — #15 hottest self across the
//!   entire binary): flattens 4 nested calls (`+0x4ef3620`, `+0x4e67210`,
//!   `+0x4e67250`, `+0x1a7930`) plus 3 `tls::redirect` thunk calls (7 calls
//!   total) and constant-folds category `0x23` into one inline TLS read + 4 FP
//!   instructions.
//! - `vic_GetLodMultipliers` (`+0x1a7930`, 312 B): replaces 3 separate
//!   `tls::redirect` thunk calls with a single inline `gs:[0x58]` TLS read for
//!   all other categories.

use super::sync;
use std::mem;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use super::{FunctionTarget, RecompStatus};

pub const COMPUTE_LOD_SCALE_RVA: usize = 0x507_0530;
pub const GET_LOD_MULTIPLIERS_RVA: usize = 0x01a_7930;

const LOD_TABLE_PTR_RVA: usize = 0x767_65a8;
const LOD_GLOBAL_SCALE_RVA: usize = 0x767_6738;
const LOD_STATE_BASE_RVA: usize = 0xa15_e080;
const LOD_MUL_EXTRA_RVA: usize = 0x68b_d13c;
const LOD_MUL_DIST_RVA: usize = 0x68b_d190;
const TLS_LAZY_INIT_RVA: usize = 0x55d_b994;

pub(crate) const COMPUTE_LOD_SCALE_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x48, 0x83, 0xec, 0x58, 0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x40, 0xc5, 0xf8, 0x29, 0x74,
    0x24, 0x30, 0xc5, 0xf8, 0x28, 0xf1, 0xe8, 0xd5,
];

/// First 15 bytes of `+0x1a7930` (stops right before `mov r9, gs:[0x58]` at
/// `+0x1a793f` so verification passes identically before and after
/// `crate::tls::redirect`).
pub(crate) const GET_LOD_MULTIPLIERS_PROLOGUE: &[u8] = &[
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x8b, 0x05, 0xed, 0x11, 0xc6, 0x06,
];

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

type LazyTlsInitFn = unsafe extern "win64" fn();

/// Exact x86 `VMAXSS dst, src, 1.0` (`if src > 1.0 { src } else { 1.0 }`).
#[inline(always)]
fn vmaxss_one(amount: f32) -> f32 {
    if amount > 1.0 { amount } else { 1.0 }
}

/// Exact x86 `VMINSS dst, src, 1.0` (`if src < 1.0 { src } else { 1.0 }`).
#[inline(always)]
fn vminss_one(amount: f32) -> f32 {
    if amount < 1.0 { amount } else { 1.0 }
}

#[inline(always)]
unsafe fn load_lod_tls_flags(base: usize) -> u32 {
    // SAFETY: `current_title_tls_block()` returns the thread's title TLS block.
    unsafe {
        let tls = sync::current_title_tls_block();
        if tls.add(0x08).read() == 0 {
            let initial: LazyTlsInitFn = mem::transmute(base + TLS_LAZY_INIT_RVA);
            initial();
        }
        (tls.add(0x12d8) as *const u32).read()
    }
}

/// Core logic of `vic_GetLodMultipliers` (`+0x1a7930`), factored for unit tests.
#[inline(always)]
fn get_lod_multipliers_inner(
    cat: u32,
    tls_flags: u32,
    state_80: f32,
    state_100: f32,
    mul_extra: f32,
    mul_distance: f32,
) -> (f32, f32) {
    let mut first = if (tls_flags & 0x26) != 0 {
        state_100
    } else {
        state_80
    };

    // Exact bitmask match to `+0x1a79b4..+0x1a7a31`.
    let clamp_b = if cat <= 0x30 {
        let bit = 1u64 << cat;
        if (0x0001_0000_1fc0_0000u64 & bit) != 0 {
            true
        } else if (0x0000_0800_0004_0000u64 & bit) != 0 {
            first *= mul_extra;
            cat.wrapping_sub(0x16) < 7 || cat == 0x30
        } else {
            false
        }
    } else if cat == 0x55 {
        true
    } else if cat == 0x56 {
        first *= mul_extra;
        false
    } else {
        false
    };

    let second = if clamp_b {
        vminss_one(mul_distance)
    } else {
        mul_distance
    };
    (first, second)
}

pub extern "win64" fn recomp_get_lod_multipliers(cat: u32, out_a: *mut f32, out_b: *mut f32) {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: global addresses verified against `+0x1a7930`.
    unsafe {
        let flag_bits = load_lod_tls_flags(base);
        let state_80 = *((base + LOD_STATE_BASE_RVA + 0x80) as *const f32);
        let state_100 = *((base + LOD_STATE_BASE_RVA + 0x100) as *const f32);
        let mul_extra = *((base + LOD_MUL_EXTRA_RVA) as *const f32);
        let mul_distance = *((base + LOD_MUL_DIST_RVA) as *const f32);
        let (left, right) =
            get_lod_multipliers_inner(cat, flag_bits, state_80, state_100, mul_extra, mul_distance);
        out_a.write(left);
        out_b.write(right);
    }
}

/// Replacement for `vic_ComputeLodScale` (`+0x5070530`): inlines `+0x4ef3620`,
/// `+0x4e67210`, `+0x4e67250`, and constant-folded `+0x1a7930(0x23)`.
pub extern "win64" fn recomp_compute_lod_scale(index: u32, distance_argument: f32) -> f32 {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: all globals verified against `+0x5070530`, `+0x4ef3620`, `+0x4e67210`, `+0x4e67250`, `+0x1a7930`.
    unsafe {
        let base_scale = if index == u32::MAX {
            -1.0f32
        } else {
            let tbl = *((base + LOD_TABLE_PTR_RVA) as *const *const u8);
            let record = tbl.add((index as usize) * 0xe0);
            let entry_scale = *(record.add(0x58) as *const f32);
            let global_scale = *((base + LOD_GLOBAL_SCALE_RVA) as *const f32);
            global_scale * entry_scale
        };

        let flag_bits = load_lod_tls_flags(base);
        let off = if (flag_bits & 0x26) != 0 { 0x100 } else { 0x80 };
        let mul_a = *((base + LOD_STATE_BASE_RVA + off) as *const f32);
        let mul_b = *((base + LOD_MUL_DIST_RVA) as *const f32);

        let scaled_distance = vmaxss_one(distance_argument * mul_b);
        (base_scale * mul_a) * scaled_distance
    }
}

#[cfg(windows)]
pub(crate) unsafe fn apply(base: usize, size: usize, pool: &mut super::DetourPool) -> usize {
    IMAGE_BASE.store(base, Relaxed);

    let targets = [
        FunctionTarget {
            name: "vic_ComputeLodScale",
            offset: COMPUTE_LOD_SCALE_RVA,
            prologue: COMPUTE_LOD_SCALE_PROLOGUE,
            replacement: recomp_compute_lod_scale as *const () as usize,
        },
        FunctionTarget {
            name: "vic_GetLodMultipliers",
            offset: GET_LOD_MULTIPLIERS_RVA,
            prologue: GET_LOD_MULTIPLIERS_PROLOGUE,
            replacement: recomp_get_lod_multipliers as *const () as usize,
        },
    ];

    let mut replaced = 0usize;
    for t in &targets {
        let status = unsafe { super::install_detour(base, size, pool, t) };
        match status {
            RecompStatus::Done => {
                replaced += 1;
                tracing::info!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    "surgical recomp [lod]: replaced"
                );
            }
            RecompStatus::Differs => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    "surgical recomp [lod]: prologue differs, skipped"
                );
            }
            RecompStatus::Failed(why) => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    why,
                    "surgical recomp [lod]: detour install failed"
                );
            }
        }
    }
    replaced
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_lod_multipliers_matches_category_bitmasks_and_tls_flags() {
        // Category 0x23 (used by vic_ComputeLodScale): no extra mul, no clamp.
        assert_eq!(
            get_lod_multipliers_inner(0x23, 0x00, 2.0, 4.0, 0.5, 3.0),
            (2.0, 3.0)
        );
        assert_eq!(
            get_lod_multipliers_inner(0x23, 0x20, 2.0, 4.0, 0.5, 3.0),
            (4.0, 3.0)
        );
        assert_eq!(
            get_lod_multipliers_inner(0x23, 0x02, 2.0, 4.0, 0.5, 3.0),
            (4.0, 3.0)
        );

        // Category 0x16 (bit 22 in 0x100001fc00000): clamps mul_dist to <= 1.0, no extra mul.
        assert_eq!(
            get_lod_multipliers_inner(0x16, 0x00, 2.0, 4.0, 0.5, 3.0),
            (2.0, 1.0)
        );
        // Category 0x30 (bit 48): clamps mul_dist to <= 1.0.
        assert_eq!(
            get_lod_multipliers_inner(0x30, 0x00, 2.0, 4.0, 0.5, 3.0),
            (2.0, 1.0)
        );
        // Category 0x12 (bit 18 in 0x80000040000): multiplies a by mul_extra, no clamp.
        assert_eq!(
            get_lod_multipliers_inner(0x12, 0x00, 2.0, 4.0, 0.5, 3.0),
            (1.0, 3.0)
        );
        // Category 0x2b (bit 43 in 0x80000040000): multiplies a by mul_extra, no clamp.
        assert_eq!(
            get_lod_multipliers_inner(0x2b, 0x00, 2.0, 4.0, 0.5, 3.0),
            (1.0, 3.0)
        );
        // Category 0x55: clamps mul_dist to <= 1.0.
        assert_eq!(
            get_lod_multipliers_inner(0x55, 0x00, 2.0, 4.0, 0.5, 3.0),
            (2.0, 1.0)
        );
        // Category 0x56: multiplies a by mul_extra, no clamp.
        assert_eq!(
            get_lod_multipliers_inner(0x56, 0x00, 2.0, 4.0, 0.5, 3.0),
            (1.0, 3.0)
        );
    }
}
