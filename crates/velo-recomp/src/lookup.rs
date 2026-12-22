//! Clean-room Rust surgical recompilation of hot compact lookup functions
//! (target title 1.0.2.1):
//!
//! - `vic_LookupShaderParamSet` (`+0x1d7580`, 94 B — #18 hottest self across
//!   both render and worker threads): inlines the 2-level call chain
//!   `+0x4f42210` → `+0x4f42240` directly into the entry loop and hoists the
//!   30-bit key mask once per call.
//! - `vic_OpenHashLookupU32` (`+0x47dc0`, 161 B — #29 hottest self): replaces
//!   convoluted pointer-subtraction linear probing with clean `(idx + 1) & mask`
//!   power-of-two probing.

use super::sync;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use super::{FunctionTarget, RecompStatus};

pub const LOOKUP_SHADER_PARAM_RVA: usize = 0x1d_7580;
pub const OPEN_HASH_LOOKUP_U32_RVA: usize = 0x04_7dc0;
pub const FIND_NEXT_PRIME_RVA: usize = 0x00f_6200;
pub const LOOKUP_CHAINED_MAP_U32_RVA: usize = 0x50c_ef40;
pub const LOOKUP_GLOBAL_CHAINED_U64_RVA: usize = 0x165_d660;
pub const FIND_KEY_IN_CHAINED_TABLES_RVA: usize = 0x007_46e0;
pub const MURMUR3_LOOKUP_U16_RVA: usize = 0x08e_8930;
pub const MURMUR3_LOCKED_LOOKUP_PTR_RVA: usize = 0x4f6_1f30;

const MURMUR3_TABLE1_RVA: usize = 0x75c_7268;
const MURMUR3_TABLE2_RVA: usize = 0x75c_72a8;
const GLOBAL_CHAINED_U64_BUCKETS_RVA: usize = 0x800_2878;
const GLOBAL_CHAINED_U64_COUNT_RVA: usize = 0x800_2880;
const MURMUR3_PTR_CAP_RVA: usize = 0x98c_1840;
const MURMUR3_PTR_ENTRIES_RVA: usize = 0x98c_1848;
const MURMUR3_PTR_CS_RVA: usize = 0x98c_1878;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

pub(crate) const LOOKUP_SHADER_PARAM_PROLOGUE: &[u8] = &[
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x66, 0x85, 0xd2, 0x74, 0x44, 0x0f, 0xb7,
    0xda, 0x44, 0x89, 0xc6, 0x48, 0x89, 0xcf, 0x45,
];

pub(crate) const OPEN_HASH_LOOKUP_U32_PROLOGUE: &[u8] = &[
    0x56, 0x83, 0x79, 0x1c, 0x00, 0x74, 0x6a, 0x83, 0xfa, 0xff, 0x0f, 0x84, 0x84, 0x00, 0x00, 0x00,
    0x44, 0x8b, 0x49, 0x18, 0x45, 0x85, 0xc9, 0x74,
];

pub(crate) const FIND_NEXT_PRIME_PROLOGUE: &[u8] = &[
    0x31, 0xd2, 0x4c, 0x8d, 0x05, 0xc7, 0x86, 0x20, 0x06, 0x48, 0x81, 0xfa, 0xf4, 0x00, 0x00, 0x00,
    0x74, 0x0d, 0x42, 0x8b, 0x04, 0x02, 0x48, 0x83,
];

pub(crate) const LOOKUP_CHAINED_MAP_U32_PROLOGUE: &[u8] = &[
    0x85, 0xd2, 0x74, 0x2a, 0x41, 0x89, 0xd2, 0x44, 0x89, 0xc0, 0x31, 0xd2, 0x41, 0xf7, 0xf2, 0x48,
    0x8b, 0x04, 0xd1, 0x48, 0x85, 0xc0, 0x74, 0x16,
];

pub(crate) const MURMUR3_LOOKUP_U16_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x53, 0x44, 0x0f, 0xb6, 0xc2, 0x41, 0xc1, 0xe0, 0x04, 0x85, 0xc9, 0x0f, 0x84, 0xc2,
    0x00, 0x00, 0x00, 0x48, 0x8d, 0x15, 0x1e, 0xe9,
];

pub(crate) const LOOKUP_GLOBAL_CHAINED_U64_PROLOGUE: &[u8] = &[
    0x44, 0x8b, 0x05, 0x19, 0x52, 0x9a, 0x06, 0x4d, 0x85, 0xc0, 0x74, 0x31, 0x48, 0x89, 0xc8, 0x31,
];

pub(crate) const FIND_KEY_IN_CHAINED_TABLES_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38,
];

pub(crate) const MURMUR3_LOCKED_LOOKUP_PTR_PROLOGUE: &[u8] = &[
    0x56, 0x48, 0x83, 0xec, 0x20, 0x85, 0xc9, 0x75, 0x08, 0x31, 0xc0, 0x48, 0x83, 0xc4, 0x20, 0x5e,
];

/// Exact 61-element prime table at `DAT_1462fe8d0` (target title 1.0.2.1).
const HASH_PRIMES: [u32; 61] = [
    11, 29, 53, 103, 211, 409, 647, 821, 1031, 1291, 1627, 2053, 2591, 3251, 4099, 5167, 6521,
    8209, 10331, 13007, 16411, 20663, 26017, 32771, 41299, 52021, 65537, 82571, 104033, 131101,
    165161, 208067, 262147, 330287, 416147, 524309, 660563, 832291, 1048583, 1321139, 1664543,
    2097169, 2417201, 2818513, 3235093, 3686087, 4137607, 4586297, 5135761, 5536877, 6136327,
    6736417, 7288063, 7938773, 8587351, 9188701, 9788423, 10588511, 11088151, 11740151, 11740151,
];

/// Precomputed Lemire reciprocals `ceil(2^64 / p)` for each entry of [`HASH_PRIMES`].
const HASH_PRIME_RECIPS: [u64; 61] = {
    let mut out = [0u64; 61];
    let mut i = 0;
    while i < 61 {
        let p = HASH_PRIMES[i] as u64;
        out[i] = (u64::MAX / p) + 1;
        i += 1;
    }
    out
};

/// Precomputed floor-reciprocals `floor(2^64 / p)` for Barrett 64-bit modulo.
const HASH_PRIME_FLOOR_RECIPS: [u64; 61] = {
    let mut out = [0u64; 61];
    let mut i = 0;
    while i < 61 {
        let p = HASH_PRIMES[i] as u128;
        out[i] = ((1u128 << 64) / p) as u64;
        i += 1;
    }
    out
};

/// Fast exact `key % d` without hardware `DIV` for power-of-two sizes and all
/// Guest prime table sizes.
#[inline(always)]
pub(crate) fn fast_rem_u32(lookup_key: u32, number: u32) -> u32 {
    if number.is_power_of_two() {
        return lookup_key & number.wrapping_sub(1);
    }
    if let Ok(index) = HASH_PRIMES.binary_search(&number) {
        let lowbits = HASH_PRIME_RECIPS[index].wrapping_mul(u64::from(lookup_key));
        return ((u128::from(lowbits) * u128::from(number)) >> 64) as u32;
    }
    lookup_key % number
}

/// Fast exact `key % (d as u64)` for 64-bit keys using Barrett reduction
/// (zero hardware `DIV` for power-of-two sizes and all guest primes).
#[inline(always)]
pub(crate) fn fast_rem_u64_by_u32(lookup_key: u64, number: u32) -> u32 {
    if number.is_power_of_two() {
        return (lookup_key as u32) & number.wrapping_sub(1);
    }
    if let Ok(index) = HASH_PRIMES.binary_search(&number) {
        let hash_prime_floor_recip = HASH_PRIME_FLOOR_RECIPS[index];
        let q = ((u128::from(lookup_key) * u128::from(hash_prime_floor_recip)) >> 64) as u64;
        let d64 = u64::from(number);
        let mut wrapping_sub_result = lookup_key.wrapping_sub(q.wrapping_mul(d64));
        if wrapping_sub_result >= d64 {
            wrapping_sub_result -= d64;
        }
        return wrapping_sub_result as u32;
    }
    (lookup_key % u64::from(number)) as u32
}

#[inline(always)]
fn murmur3_fmix32(mut number: u32) -> u32 {
    number ^= number >> 16;
    number = number.wrapping_mul(0x85eb_ca6b);
    number ^= number >> 13;
    number = number.wrapping_mul(0xc2b2_ae35);
    number ^ (number >> 16)
}

/// Replaces `FUN_1401d7580` (inlining `FUN_144f42210` and `FUN_144f42240`).
///
/// Scans `count` entries in `array`; for each entry dereferences
/// `table = *(*array[i] + 0xc98) + 8`, searches `table`'s inline key/value
/// pairs `(packed_key, val)` for `(packed_key >> 2) == (key & 0x3fff_ffff)`,
/// and returns `1` as soon as a valid entry (`(packed_key & 3) == 0` and
/// `val != u32::MAX`) is found.
///
/// Uses AVX-512 (8 pairs / 64 B per step, fault-suppressing masked tail) or
/// AVX2 (4 pairs / 32 B per step) with next-entry prefetch.
#[allow(clippy::incompatible_msrv)]
pub extern "win64" fn recomp_lookup_shader_param(
    array: *const *const *const u8,
    total: u16,
    lookup_key: u32,
) -> u8 {
    if total == 0 {
        return 0;
    }
    let needle = lookup_key & 0x3fff_ffff;
    // SAFETY: `array` holds `count` valid double-indirected parameter tables.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx512f") {
                return lookup_shader_param_avx512(array, usize::from(total), needle);
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                return lookup_shader_param_avx2(array, usize::from(total), needle);
            }
        }
        lookup_shader_param_scalar(array, usize::from(total), needle)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[allow(clippy::incompatible_msrv)]
unsafe fn lookup_shader_param_avx512(
    array: *const *const *const u8,
    total: usize,
    needle: u32,
) -> u8 {
    use std::arch::x86_64::{
        __m512i, _MM_HINT_T0, _mm_prefetch, _mm512_loadu_si512, _mm512_mask_cmpeq_epi32_mask,
        _mm512_maskz_loadu_epi32, _mm512_set1_epi32, _mm512_srli_epi32,
    };

    let needle_vec = _mm512_set1_epi32(needle as i32);
    for index in 0..total {
        if index + 1 < total {
            let next_slot = unsafe { *array.add(index + 1) };
            _mm_prefetch(next_slot as *const i8, _MM_HINT_T0);
        }
        let object = unsafe { *(*array.add(index)) };
        let table = unsafe { (object.add(0xc98) as *const *const u8).read().add(8) };
        let n = unsafe { table.add(3).read() } as usize;
        if n == 0 {
            continue;
        }
        let off = unsafe { (table.add(0x0e) as *const u16).read() } as usize;
        let pairs = unsafe { table.add(off) as *const u32 };

        let mut j = 0usize;
        let mut terminated = false;
        while j + 8 <= n {
            let base = unsafe { pairs.add(j * 2) };
            if j + 16 <= n {
                unsafe { _mm_prefetch(base.add(16) as *const i8, _MM_HINT_T0) };
            }
            let call_result = unsafe { _mm512_loadu_si512(base as *const __m512i) };
            let shifted = _mm512_srli_epi32::<2>(call_result);
            let result = _mm512_mask_cmpeq_epi32_mask(0x5555, shifted, needle_vec);
            if result != 0 {
                let lane = result.trailing_zeros() as usize;
                let packed = unsafe { base.add(lane).read() };
                if (packed & 3) == 0 && unsafe { base.add(lane + 1).read() } != u32::MAX {
                    return 1;
                }
                terminated = true;
                break;
            }
            j += 8;
        }

        if !terminated && j < n {
            let rem = n - j;
            let element_mask = ((1u32 << (rem * 2)) - 1) as u16;
            let key_lanes = element_mask & 0x5555;
            let base = unsafe { pairs.add(j * 2) };
            let call_result = unsafe { _mm512_maskz_loadu_epi32(element_mask, base as *const i32) };
            let shifted = _mm512_srli_epi32::<2>(call_result);
            let result = _mm512_mask_cmpeq_epi32_mask(key_lanes, shifted, needle_vec);
            if result != 0 {
                let lane = result.trailing_zeros() as usize;
                let packed = unsafe { base.add(lane).read() };
                if (packed & 3) == 0 && unsafe { base.add(lane + 1).read() } != u32::MAX {
                    return 1;
                }
            }
        }
    }
    0
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn lookup_shader_param_avx2(
    array: *const *const *const u8,
    total: usize,
    needle: u32,
) -> u8 {
    use std::arch::x86_64::{
        __m256i, _MM_HINT_T0, _mm_prefetch, _mm256_castsi256_ps, _mm256_cmpeq_epi32,
        _mm256_loadu_si256, _mm256_movemask_ps, _mm256_set1_epi32, _mm256_srli_epi32,
    };

    let needle_vec = _mm256_set1_epi32(needle as i32);
    for index in 0..total {
        if index + 1 < total {
            let next_slot = unsafe { *array.add(index + 1) };
            _mm_prefetch(next_slot as *const i8, _MM_HINT_T0);
        }
        let object = unsafe { *(*array.add(index)) };
        let table = unsafe { (object.add(0xc98) as *const *const u8).read().add(8) };
        let n = unsafe { table.add(3).read() } as usize;
        if n == 0 {
            continue;
        }
        let off = unsafe { (table.add(0x0e) as *const u16).read() } as usize;
        let pairs = unsafe { table.add(off) as *const u32 };

        let mut j = 0usize;
        let mut terminated = false;
        while j + 4 <= n {
            let base = unsafe { pairs.add(j * 2) };
            let call_result = unsafe { _mm256_loadu_si256(base as *const __m256i) };
            let shifted = _mm256_srli_epi32::<2>(call_result);
            let m =
                (_mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpeq_epi32(shifted, needle_vec)))
                    as u32)
                    & 0x55;
            if m != 0 {
                let lane = m.trailing_zeros() as usize;
                let packed = unsafe { base.add(lane).read() };
                if (packed & 3) == 0 && unsafe { base.add(lane + 1).read() } != u32::MAX {
                    return 1;
                }
                terminated = true;
                break;
            }
            j += 4;
        }

        if !terminated {
            while j < n {
                let packed = unsafe { pairs.add(j * 2).read() };
                if (packed >> 2) == needle {
                    if (packed & 3) == 0 && unsafe { pairs.add(j * 2 + 1).read() } != u32::MAX {
                        return 1;
                    }
                    break;
                }
                j += 1;
            }
        }
    }
    0
}

unsafe fn lookup_shader_param_scalar(
    array: *const *const *const u8,
    total: usize,
    needle: u32,
) -> u8 {
    for index in 0..total {
        let object = unsafe { *(*array.add(index)) };
        let table = unsafe { (object.add(0xc98) as *const *const u8).read().add(8) };
        let n = unsafe { table.add(3).read() } as usize;
        if n == 0 {
            continue;
        }
        let off = unsafe { (table.add(0x0e) as *const u16).read() } as usize;
        let pairs = unsafe { table.add(off) as *const u32 };
        for this_index in 0..n {
            let packed = unsafe { pairs.add(this_index * 2).read() };
            if (packed >> 2) == needle {
                if (packed & 3) == 0 && unsafe { pairs.add(this_index * 2 + 1).read() } != u32::MAX
                {
                    return 1;
                }
                break;
            }
        }
    }
    0
}

/// Replaces `FUN_140047dc0`: open-addressed power-of-two `u32 -> u32` lookup
/// with direct-index / single-element fast paths when `[map + 0x1c] == 0`.
///
/// Uses AVX-512 (8 buckets / 64 B) or AVX2 (4 buckets / 32 B) SIMD probing.
#[allow(clippy::incompatible_msrv)]
pub extern "win64" fn recomp_open_hash_lookup_u32(
    mapping: *const u8,
    lookup_key: u32,
    out_value: *mut u32,
) -> u8 {
    // SAFETY: `map` and `out_val` follow the title's `FUN_140047dc0` contract.
    unsafe {
        if (mapping.add(0x1c) as *const u32).read() != 0 {
            if lookup_key == u32::MAX {
                return 0;
            }
            let limit = (mapping.add(0x18) as *const u32).read();
            if limit == 0 {
                return 0;
            }
            let entries = (mapping.add(0x20) as *const *const u32).read();
            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("avx512f") {
                    return open_hash_probe_avx512(entries, limit, lookup_key, out_value);
                }
                if std::arch::is_x86_feature_detected!("avx2") {
                    return open_hash_probe_avx2(entries, limit, lookup_key, out_value);
                }
            }
            return open_hash_probe_scalar(entries, limit, lookup_key, out_value);
        }

        // Direct-indexed / single-entry mode (`[map + 0x1c] == 0`).
        let total = (mapping.add(0x6c) as *const u16).read() as u32;
        if total == 1 {
            if lookup_key == 0 {
                out_value.write(0);
                return 1;
            }
            let nested = (mapping.add(0x28) as *const *const u8).read();
            if (nested.add(0x1c) as *const u32).read() == lookup_key {
                out_value.write(0);
                return 1;
            }
            return 0;
        }
        if total > lookup_key {
            out_value.write(lookup_key);
            return 1;
        }
        0
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[allow(clippy::incompatible_msrv)]
unsafe fn open_hash_probe_avx512(
    entries: *const u32,
    limit: u32,
    lookup_key: u32,
    out_value: *mut u32,
) -> u8 {
    use std::arch::x86_64::{
        __m512i, _mm512_loadu_si512, _mm512_mask_cmpeq_epi32_mask, _mm512_maskz_loadu_epi32,
        _mm512_set1_epi32,
    };

    let bit_mask = limit.wrapping_sub(1);
    let cap_usize = limit as usize;
    let key_vec = _mm512_set1_epi32(lookup_key as i32);
    let empty_vec = _mm512_set1_epi32(-1);
    let mut index = lookup_key & bit_mask;

    loop {
        let index_usize = index as usize;
        let base = unsafe { entries.add(index_usize * 2) };
        if index_usize + 8 <= cap_usize {
            let call_result = unsafe { _mm512_loadu_si512(base as *const __m512i) };
            let key_mask = _mm512_mask_cmpeq_epi32_mask(0x5555, call_result, key_vec);
            let empty_mask = _mm512_mask_cmpeq_epi32_mask(0x5555, call_result, empty_vec);
            if (key_mask | empty_mask) != 0 {
                if key_mask.trailing_zeros() < empty_mask.trailing_zeros() {
                    let lane = key_mask.trailing_zeros() as usize;
                    unsafe { out_value.write(base.add(lane + 1).read()) };
                    return 1;
                }
                return 0;
            }
            index = index.wrapping_add(8) & bit_mask;
        } else {
            let rem = cap_usize - index_usize;
            let element_mask = ((1u32 << (rem * 2)) - 1) as u16;
            let key_lanes = element_mask & 0x5555;
            let call_result = unsafe { _mm512_maskz_loadu_epi32(element_mask, base as *const i32) };
            let key_mask = _mm512_mask_cmpeq_epi32_mask(key_lanes, call_result, key_vec);
            let empty_mask = _mm512_mask_cmpeq_epi32_mask(key_lanes, call_result, empty_vec);
            if (key_mask | empty_mask) != 0 {
                if key_mask.trailing_zeros() < empty_mask.trailing_zeros() {
                    let lane = key_mask.trailing_zeros() as usize;
                    unsafe { out_value.write(base.add(lane + 1).read()) };
                    return 1;
                }
                return 0;
            }
            index = index.wrapping_add(rem as u32) & bit_mask;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn open_hash_probe_avx2(
    entries: *const u32,
    limit: u32,
    lookup_key: u32,
    out_value: *mut u32,
) -> u8 {
    use std::arch::x86_64::{
        __m256i, _mm256_castsi256_ps, _mm256_cmpeq_epi32, _mm256_loadu_si256, _mm256_movemask_ps,
        _mm256_set1_epi32,
    };

    let bit_mask = limit.wrapping_sub(1);
    let cap_usize = limit as usize;
    let key_vec = _mm256_set1_epi32(lookup_key as i32);
    let empty_vec = _mm256_set1_epi32(-1);
    let mut index = lookup_key & bit_mask;

    loop {
        let index_usize = index as usize;
        let base = unsafe { entries.add(index_usize * 2) };
        if index_usize + 4 <= cap_usize {
            let call_result = unsafe { _mm256_loadu_si256(base as *const __m256i) };
            let key_mask = (_mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpeq_epi32(
                call_result,
                key_vec,
            ))) as u32)
                & 0x55;
            let empty_mask = (_mm256_movemask_ps(_mm256_castsi256_ps(_mm256_cmpeq_epi32(
                call_result,
                empty_vec,
            ))) as u32)
                & 0x55;
            if (key_mask | empty_mask) != 0 {
                if key_mask.trailing_zeros() < empty_mask.trailing_zeros() {
                    let lane = key_mask.trailing_zeros() as usize;
                    unsafe { out_value.write(base.add(lane + 1).read()) };
                    return 1;
                }
                return 0;
            }
            index = index.wrapping_add(4) & bit_mask;
        } else {
            let this_base = unsafe { base.read() };
            if this_base == u32::MAX {
                return 0;
            }
            if this_base == lookup_key {
                unsafe { out_value.write(base.add(1).read()) };
                return 1;
            }
            index = index.wrapping_add(1) & bit_mask;
        }
    }
}

unsafe fn open_hash_probe_scalar(
    entries: *const u32,
    limit: u32,
    lookup_key: u32,
    out_value: *mut u32,
) -> u8 {
    let bit_mask = limit.wrapping_sub(1);
    let mut index = lookup_key & bit_mask;
    loop {
        let add_result = unsafe { entries.add((index as usize) * 2).read() };
        if add_result == u32::MAX {
            return 0;
        }
        if add_result == lookup_key {
            unsafe { out_value.write(entries.add((index as usize) * 2 + 1).read()) };
            return 1;
        }
        index = index.wrapping_add(1) & bit_mask;
    }
}

/// Replacement for `HASH_FindNextPrimeTableSize` (`+0x00f6200`, 840 xrefs).
/// Binary-searches the 61-element prime table instead of scanning linearly.
pub extern "win64" fn recomp_find_next_prime(minimum_size: u32) -> u32 {
    let index = HASH_PRIMES.partition_point(|&p| p <= minimum_size);
    HASH_PRIMES.get(index).copied().unwrap_or(0)
}

/// Replacement for `HASH_LookupChainedMapU32` (`+0x50cef40`, 1,326 xrefs).
/// Eliminates hardware `DIV` via Lemire reciprocal multiplication for guest
/// prime bucket counts and bitmask for power-of-two bucket counts.
pub extern "win64" fn recomp_lookup_chained_map_u32(
    buckets: *const *const u8,
    bucket_count: u32,
    lookup_key: u32,
    default_value: u32,
) -> u32 {
    if bucket_count == 0 {
        return default_value;
    }
    let index = fast_rem_u32(lookup_key, bucket_count) as usize;
    // SAFETY: verified against `+0x50cef40`: node layout `{ key: u32, val: u32, next: *const Node }`.
    unsafe {
        let mut node = buckets.add(index).read();
        while !node.is_null() {
            if (node as *const u32).read() == lookup_key {
                let value = (node.add(4) as *const u32).read();
                return if value == u32::MAX {
                    default_value
                } else {
                    value
                };
            }
            node = (node.add(8) as *const *const u8).read();
        }
    }
    default_value
}

#[inline(always)]
unsafe fn probe_murmur3_u16_table(
    table_descriptor: *const u8,
    lookup_key: u32,
    digest: u32,
) -> Option<u16> {
    // SAFETY: table descriptor layout `{ cap: u32, _pad: u32, entries: *const Entry8 }`.
    unsafe {
        let limit = (table_descriptor as *const u32).read();
        if limit == 0 {
            return None;
        }
        let entries = (table_descriptor.add(8) as *const *const u8).read();
        let bit_mask = limit.wrapping_sub(1);
        let mut index = digest & bit_mask;
        loop {
            let slot = entries.add((index as usize) * 8);
            let k = (slot as *const u32).read();
            if k == lookup_key {
                return Some((slot.add(4) as *const u16).read());
            }
            if k == 0 {
                return None;
            }
            index = index.wrapping_add(1) & bit_mask;
        }
    }
}

/// Replacement for `HASH_Murmur3LookupU16` (`+0x08e8930`, 2,269 xrefs).
/// Computes the Murmur3 finalizer once instead of twice and probes both
/// open-addressed power-of-two tables cleanly via `(idx + 1) & mask`.
pub extern "win64" fn recomp_murmur3_lookup_u16(lookup_key: u32, table_index: u8) -> u16 {
    if lookup_key == 0 {
        return 0;
    }
    let base = IMAGE_BASE.load(Relaxed);
    let off = usize::from(table_index) * 16;
    let digest = murmur3_fmix32(lookup_key);
    // SAFETY: globals at `+0x75c7268` and `+0x75c72a8` verified against `+0x08e8930`.
    unsafe {
        if let Some(value) = probe_murmur3_u16_table(
            (base + MURMUR3_TABLE1_RVA + off) as *const u8,
            lookup_key,
            digest,
        ) {
            return value;
        }
        probe_murmur3_u16_table(
            (base + MURMUR3_TABLE2_RVA + off) as *const u8,
            lookup_key,
            digest,
        )
        .unwrap_or(0)
    }
}

/// Replacement for `HASH_LookupGlobalChainedMapU64` (`+0x165d660`, 376 xrefs):
/// replaces 64-bit hardware `DIV` with Barrett floor-reciprocal reduction.
pub extern "win64" fn recomp_lookup_global_chained_u64(lookup_key: u64) -> usize {
    let base = IMAGE_BASE.load(Relaxed);
    // SAFETY: verified instruction-by-instruction against `+0x165d660`.
    unsafe {
        let n = ((base + GLOBAL_CHAINED_U64_COUNT_RVA) as *const u32).read();
        if n == 0 {
            return 0;
        }
        let buckets = ((base + GLOBAL_CHAINED_U64_BUCKETS_RVA) as *const *const *const u8).read();
        let index = fast_rem_u64_by_u32(lookup_key, n) as usize;
        let mut node = buckets.add(index).read();
        while !node.is_null() {
            if (node as *const u64).read() == lookup_key {
                return (node.add(8) as *const usize).read();
            }
            node = (node.add(0x10) as *const *const u8).read();
        }
        0
    }
}

/// Replacement for `HASH_FindKeyInChainedTables` (`+0x00746e0`, 675 xrefs):
/// walks chained open-addressed sub-tables calling Rust `recomp_open_hash_lookup_u32`
/// directly.
pub extern "win64" fn recomp_find_key_in_chained_tables(
    container: *const u8,
    lookup_key: u32,
    out_index: *mut u32,
) -> u8 {
    // SAFETY: verified instruction-by-instruction against `+0x00746e0`.
    unsafe {
        let total = (container.add(0x14) as *const i32).read();
        if total <= 0 {
            return 0;
        }
        let tables = container.add(0x18) as *const *const u8;
        let mut accumulated = 0u32;
        for index in 0..(total as usize) {
            let tbl = tables.add(index).read();
            let mut local = 0u32;
            if recomp_open_hash_lookup_u32(tbl, lookup_key, &mut local) != 0 {
                out_index.write(accumulated.wrapping_add(local));
                return 1;
            }
            accumulated = accumulated.wrapping_add(u32::from((tbl.add(0x6c) as *const u16).read()));
        }
        0
    }
}

/// Replacement for `HASH_Murmur3LockedLookupPtr` (`+0x4f61f30`, 959 xrefs):
/// uses the title's lock entry and probes the power-of-two
/// Murmur3 table cleanly via `(idx + 1) & mask`.
pub extern "win64" fn recomp_murmur3_locked_lookup_ptr(lookup_key: u32) -> usize {
    if lookup_key == 0 {
        return 0;
    }
    let base = IMAGE_BASE.load(Relaxed);
    let cs = (base + MURMUR3_PTR_CS_RVA) as *mut u8;
    // SAFETY: verified instruction-by-instruction against `+0x4f61f30`.
    unsafe {
        sync::title_critical_section_lock(base, cs);
        let limit = ((base + MURMUR3_PTR_CAP_RVA) as *const u32).read();
        let mut resource = 0usize;
        if limit != 0 {
            let bit_mask = limit.wrapping_sub(1);
            let entries = ((base + MURMUR3_PTR_ENTRIES_RVA) as *const *const u8).read();
            let mut index = (murmur3_fmix32(lookup_key) & bit_mask) as usize;
            loop {
                let record = entries.add(index << 4);
                let k = (record as *const u32).read();
                if k == 0 {
                    break;
                }
                if k == lookup_key {
                    resource = (record.add(8) as *const usize).read();
                    break;
                }
                index = (index + 1) & (bit_mask as usize);
            }
        }
        sync::recomp_critical_section_unlock(cs);
        resource
    }
}

#[cfg(windows)]
pub(crate) unsafe fn apply(base: usize, size: usize, pool: &mut super::DetourPool) -> usize {
    IMAGE_BASE.store(base, Relaxed);
    let targets = [
        FunctionTarget {
            name: "vic_LookupShaderParamSet",
            offset: LOOKUP_SHADER_PARAM_RVA,
            prologue: LOOKUP_SHADER_PARAM_PROLOGUE,
            replacement: recomp_lookup_shader_param as *const () as usize,
        },
        FunctionTarget {
            name: "vic_OpenHashLookupU32",
            offset: OPEN_HASH_LOOKUP_U32_RVA,
            prologue: OPEN_HASH_LOOKUP_U32_PROLOGUE,
            replacement: recomp_open_hash_lookup_u32 as *const () as usize,
        },
        FunctionTarget {
            name: "HASH_FindNextPrimeTableSize",
            offset: FIND_NEXT_PRIME_RVA,
            prologue: FIND_NEXT_PRIME_PROLOGUE,
            replacement: recomp_find_next_prime as *const () as usize,
        },
        FunctionTarget {
            name: "HASH_LookupChainedMapU32",
            offset: LOOKUP_CHAINED_MAP_U32_RVA,
            prologue: LOOKUP_CHAINED_MAP_U32_PROLOGUE,
            replacement: recomp_lookup_chained_map_u32 as *const () as usize,
        },
        FunctionTarget {
            name: "HASH_LookupGlobalChainedMapU64",
            offset: LOOKUP_GLOBAL_CHAINED_U64_RVA,
            prologue: LOOKUP_GLOBAL_CHAINED_U64_PROLOGUE,
            replacement: recomp_lookup_global_chained_u64 as *const () as usize,
        },
        FunctionTarget {
            name: "HASH_FindKeyInChainedTables",
            offset: FIND_KEY_IN_CHAINED_TABLES_RVA,
            prologue: FIND_KEY_IN_CHAINED_TABLES_PROLOGUE,
            replacement: recomp_find_key_in_chained_tables as *const () as usize,
        },
        FunctionTarget {
            name: "HASH_Murmur3LookupU16",
            offset: MURMUR3_LOOKUP_U16_RVA,
            prologue: MURMUR3_LOOKUP_U16_PROLOGUE,
            replacement: recomp_murmur3_lookup_u16 as *const () as usize,
        },
        FunctionTarget {
            name: "HASH_Murmur3LockedLookupPtr",
            offset: MURMUR3_LOCKED_LOOKUP_PTR_RVA,
            prologue: MURMUR3_LOCKED_LOOKUP_PTR_PROLOGUE,
            replacement: recomp_murmur3_locked_lookup_ptr as *const () as usize,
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
                    "surgical recomp [lookup]: replaced"
                );
            }
            RecompStatus::Differs => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    "surgical recomp [lookup]: prologue differs, skipped"
                );
            }
            RecompStatus::Failed(why) => {
                tracing::warn!(
                    func = t.name,
                    offset = format_args!("{:#x}", t.offset),
                    why,
                    "surgical recomp [lookup]: detour install failed"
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
    fn lookup_shader_param_matches_inlined_table_semantics() {
        let mut table_memory = vec![0u8; 64];
        // table starts at +8; header has count at +3 and pairs offset at +0x0e.
        let add_result = unsafe { table_memory.as_mut_ptr().add(8) };
        unsafe {
            add_result.add(3).write(3); // 3 entries
            (add_result.add(0x0e) as *mut u16).write(0x10);
            let pairs = add_result.add(0x10) as *mut u32;
            // Entry 0: key=10, flags=1 (ignored), val=7
            pairs.add(0).write((10 << 2) | 1);
            pairs.add(1).write(7);
            // Entry 1: key=20, flags=0, val=u32::MAX (missing)
            pairs.add(2).write(20 << 2);
            pairs.add(3).write(u32::MAX);
            // Entry 2: key=30, flags=0, val=99 (hit)
            pairs.add(4).write(30 << 2);
            pairs.add(5).write(99);
        }

        let mut object = vec![0u8; 0xd00];
        unsafe {
            (object.as_mut_ptr().add(0xc98) as *mut *mut u8).write(table_memory.as_mut_ptr());
        }
        let obj_pointer: *const u8 = object.as_ptr();
        let entry_pointer: *const *const u8 = &obj_pointer;
        let arr = [entry_pointer];

        assert_eq!(recomp_lookup_shader_param(arr.as_ptr(), 0, 30), 0);
        assert_eq!(recomp_lookup_shader_param(arr.as_ptr(), 1, 10), 0);
        assert_eq!(recomp_lookup_shader_param(arr.as_ptr(), 1, 20), 0);
        assert_eq!(
            recomp_lookup_shader_param(arr.as_ptr(), 1, 30 | 0xc000_0000),
            1
        );
        assert_eq!(recomp_lookup_shader_param(arr.as_ptr(), 1, 40), 0);
    }

    #[test]
    fn open_hash_lookup_covers_hash_probe_wraparound_and_direct_modes() {
        let mut entries = [u32::MAX; 8]; // cap = 4 pairs
        // key=3 hashes to 3, key=7 collides and wraps to 0.
        entries[3 * 2] = 3;
        entries[3 * 2 + 1] = 300;
        entries[0] = 7;
        entries[1] = 700;

        let mut map_words = [0u64; 16];
        let mapping = map_words.as_mut_ptr() as *mut u8;
        unsafe {
            (mapping.add(0x1c) as *mut u32).write(1); // hash mode
            (mapping.add(0x18) as *mut u32).write(4); // cap
            (mapping.add(0x20) as *mut *const u32).write(entries.as_ptr());
        }
        let mut output = 0u32;
        assert_eq!(recomp_open_hash_lookup_u32(mapping, 7, &mut output), 1);
        assert_eq!(output, 700);
        assert_eq!(recomp_open_hash_lookup_u32(mapping, 11, &mut output), 0);
        assert_eq!(
            recomp_open_hash_lookup_u32(mapping, u32::MAX, &mut output),
            0
        );

        // Direct-indexed mode (`[map + 0x1c] == 0`, count = 5).
        unsafe {
            (mapping.add(0x1c) as *mut u32).write(0);
            (mapping.add(0x6c) as *mut u16).write(5);
        }
        assert_eq!(recomp_open_hash_lookup_u32(mapping, 4, &mut output), 1);
        assert_eq!(output, 4);
        assert_eq!(recomp_open_hash_lookup_u32(mapping, 5, &mut output), 0);

        // Single-element mode (count = 1).
        let mut inner_words = [0u64; 4];
        let nested = inner_words.as_mut_ptr() as *mut u8;
        unsafe {
            (nested.add(0x1c) as *mut u32).write(0xabc);
            (mapping.add(0x6c) as *mut u16).write(1);
            (mapping.add(0x28) as *mut *const u8).write(nested);
        }
        output = 999;
        assert_eq!(recomp_open_hash_lookup_u32(mapping, 0, &mut output), 1);
        assert_eq!(output, 0);
        output = 999;
        assert_eq!(recomp_open_hash_lookup_u32(mapping, 0xabc, &mut output), 1);
        assert_eq!(output, 0);
        assert_eq!(recomp_open_hash_lookup_u32(mapping, 0xdef, &mut output), 0);
    }

    #[test]
    fn fast_rem_and_next_prime_match_reference() {
        for &hash_prime in &HASH_PRIMES {
            for &item in &[
                0u32,
                1,
                2,
                hash_prime - 1,
                hash_prime,
                hash_prime + 1,
                0x1234_5678,
                u32::MAX - 1,
                u32::MAX,
            ] {
                assert_eq!(
                    fast_rem_u32(item, hash_prime),
                    item % hash_prime,
                    "fast_rem_u32({item}, {hash_prime})"
                );
            }
            let p64 = u64::from(hash_prime);
            for &item in &[
                0u64,
                1,
                p64 - 1,
                p64,
                p64 + 1,
                u64::from(u32::MAX),
                1u64 << 32,
                0x1234_5678_9abc_def0,
                u64::MAX - 1,
                u64::MAX,
            ] {
                assert_eq!(
                    u64::from(fast_rem_u64_by_u32(item, hash_prime)),
                    item % p64,
                    "fast_rem_u64_by_u32({item}, {hash_prime})"
                );
            }
        }
        assert_eq!(recomp_find_next_prime(0), 11);
        assert_eq!(recomp_find_next_prime(11), 29);
        assert_eq!(recomp_find_next_prime(102), 103);
        assert_eq!(recomp_find_next_prime(11_740_150), 11_740_151);
        assert_eq!(recomp_find_next_prime(11_740_151), 0);
    }

    #[test]
    fn chained_map_u32_handles_collisions_and_sentinel_default() {
        #[repr(C)]
        struct Node {
            key: u32,
            val: u32,
            next: *const Node,
        }
        let node = Node {
            key: 53 + 7,
            val: u32::MAX,
            next: std::ptr::null(),
        };
        let n1 = Node {
            key: 7,
            val: 42,
            next: &node,
        };
        let mut buckets = [std::ptr::null::<u8>(); 53];
        buckets[7] = (&n1 as *const Node).cast::<u8>();

        assert_eq!(
            recomp_lookup_chained_map_u32(buckets.as_ptr(), 53, 7, 99),
            42
        );
        assert_eq!(
            recomp_lookup_chained_map_u32(buckets.as_ptr(), 53, 60, 99),
            99
        );
        assert_eq!(
            recomp_lookup_chained_map_u32(buckets.as_ptr(), 53, 12, 99),
            99
        );
        assert_eq!(
            recomp_lookup_chained_map_u32(buckets.as_ptr(), 0, 7, 99),
            99
        );
    }
}
