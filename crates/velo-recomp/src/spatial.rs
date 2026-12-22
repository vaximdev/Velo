//! Clean-room Rust surgical recompilation of hot spatial culling kernels
//! (target title 1.0.2.1):
//!
//! - `vic_SpatialRadiusCullAvx2` (`+0x54c03e0`, 71 insns — #18 hottest self
//!   across the entire title binary): SoA 3D radius cull emitting indices and
//!   squared distances for entities with `dist_sq <= r_sq[i]` and `i < count`.
//!
//! Improvements over the title's AVX2 loop:
//! 1. Hoists all 4 SoA base pointers (`xs`, `ys`, `zs`, `r_sq`) out of the
//!    inner loop (the title reloads all 4 pointers from `[r9 + 0x08..0x20]` on
//!    every 8-entity iteration).
//! 2. Uses full 512-bit AVX-512 (`avx512f`) on Zen 5 / AVX-512 hosts to process
//!    16 entities per iteration with native hardware `_mm512_mask_compressstoreu_*`
//!    (zero 8 KiB permutation LUT loads, zero `VPERMPS`, zero stores on culled
//!    chunks).
//! 3. On AVX2+FMA hosts (and for an odd trailing chunk), skips output writes
//!    completely when the 8-lane match mask is zero and scatters only active
//!    lanes via `trailing_zeros()`.

use std::mem;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use super::{FunctionTarget, RecompStatus};

/// Image RVA of `vic_SpatialRadiusCullAvx2` (`0x1454c03e0 - 0x140000000`).
pub const SPATIAL_RADIUS_CULL_RVA: usize = 0x54c_03e0;
/// Image RVA of `CULL_AdvanceSpatialGridIterator` (`0x144eaa760 - 0x140000000`).
pub const ADVANCE_SPATIAL_GRID_ITER_RVA: usize = 0x4ea_a760;

const BITSET_VTABLE_FN_A_RVA: usize = 0x5ea_fc40;
const BITSET_VTABLE_FN_B_RVA: usize = 0x23c_73d0;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

/// Verified 24-byte prologue of `vic_SpatialRadiusCullAvx2` (`0x1454c03e0..0x1454c03f8`).
pub(crate) const SPATIAL_RADIUS_CULL_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x48, 0x83, 0xec, 0x48, 0xc5, 0x78, 0x29, 0x4c, 0x24, 0x30, 0xc5, 0x78, 0x29, 0x44,
    0x24, 0x20, 0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x10,
];

pub(crate) const ADVANCE_SPATIAL_GRID_ITER_PROLOGUE: &[u8] = &[
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xc8, 0x48, 0x8d, 0x35, 0xcd,
];

/// Title SoA spatial grid descriptor passed in `r9`.
#[repr(C)]
pub struct SpatialGrid {
    pub count: i32,
    pub _pad: u32,
    pub xs: *const f32,
    pub ys: *const f32,
    pub zs: *const f32,
    pub r_sq: *const f32,
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[allow(clippy::incompatible_msrv)]
unsafe fn spatial_radius_cull_avx512(
    out_indices: *mut u32,
    out_distance_sq: *mut f32,
    mut out_position: u32,
    grid: &SpatialGrid,
    start_chunk: u32,
    end_chunk: u32,
    center: [f32; 3],
) -> u32 {
    use std::arch::x86_64::{
        _CMP_LE_OQ, _mm512_add_epi32, _mm512_cmp_ps_mask, _mm512_cmpgt_epi32_mask, _mm512_fmadd_ps,
        _mm512_loadu_ps, _mm512_mask_compressstoreu_epi32, _mm512_mask_compressstoreu_ps,
        _mm512_mul_ps, _mm512_set_epi32, _mm512_set1_epi32, _mm512_set1_ps, _mm512_sub_ps,
    };

    let xs = grid.xs;
    let ys = grid.ys;
    let zs = grid.zs;
    let r_sq_pointer = grid.r_sq;
    let total = grid.count;

    let cx = _mm512_set1_ps(center[0]);
    let cy = _mm512_set1_ps(center[1]);
    let cz = _mm512_set1_ps(center[2]);
    let v_count = _mm512_set1_epi32(total);
    let step16 = _mm512_set1_epi32(16);

    let mut chunk = start_chunk;
    let mut element_off = (start_chunk as usize) << 3;
    let mut v_index = _mm512_add_epi32(
        _mm512_set1_epi32((start_chunk.wrapping_mul(8)) as i32),
        _mm512_set_epi32(15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0),
    );

    // Process 2 chunks (16 entities) per iteration.
    while end_chunk.wrapping_sub(chunk) >= 2 {
        // SAFETY: title guarantees 8-float chunks up to `end_chunk * 8` are readable.
        // Using unaligned loads because title SoA arrays are 32-byte aligned, not necessarily 64-byte.
        let vx = unsafe { _mm512_loadu_ps(xs.add(element_off)) };
        let vy = unsafe { _mm512_loadu_ps(ys.add(element_off)) };
        let vz = unsafe { _mm512_loadu_ps(zs.add(element_off)) };
        let vr = unsafe { _mm512_loadu_ps(r_sq_pointer.add(element_off)) };

        let dx = _mm512_sub_ps(vx, cx);
        let dy = _mm512_sub_ps(vy, cy);
        let dz = _mm512_sub_ps(vz, cz);

        let d2 = _mm512_fmadd_ps(dz, dz, _mm512_fmadd_ps(dy, dy, _mm512_mul_ps(dx, dx)));

        let m_rad = _mm512_cmp_ps_mask::<_CMP_LE_OQ>(d2, vr);
        let m_count = _mm512_cmpgt_epi32_mask(v_count, v_index);
        let bit_mask = m_rad & m_count;

        if bit_mask != 0 {
            unsafe {
                _mm512_mask_compressstoreu_epi32(
                    out_indices.add(out_position as usize).cast(),
                    bit_mask,
                    v_index,
                );
                _mm512_mask_compressstoreu_ps(
                    out_distance_sq.add(out_position as usize),
                    bit_mask,
                    d2,
                );
            }
            out_position = out_position.wrapping_add(bit_mask.count_ones());
        }

        chunk += 2;
        element_off += 16;
        v_index = _mm512_add_epi32(v_index, step16);
    }

    if chunk < end_chunk {
        // Handle the single odd trailing 8-entity chunk with AVX2+FMA.
        // SAFETY: `avx512f` implies `avx2` and `fma` on x86-64.
        out_position = unsafe {
            spatial_radius_cull_avx2(
                out_indices,
                out_distance_sq,
                out_position,
                grid,
                chunk,
                end_chunk,
                center,
            )
        };
    }

    out_position
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn spatial_radius_cull_avx2(
    out_indices: *mut u32,
    out_distance_sq: *mut f32,
    mut out_position: u32,
    grid: &SpatialGrid,
    start_chunk: u32,
    end_chunk: u32,
    center: [f32; 3],
) -> u32 {
    use std::arch::x86_64::{
        _CMP_LE_OQ, _mm256_add_epi32, _mm256_and_ps, _mm256_castsi256_ps, _mm256_cmp_ps,
        _mm256_cmpgt_epi32, _mm256_fmadd_ps, _mm256_loadu_ps, _mm256_movemask_ps, _mm256_mul_ps,
        _mm256_set_epi32, _mm256_set1_epi32, _mm256_set1_ps, _mm256_storeu_ps, _mm256_sub_ps,
    };

    let xs = grid.xs;
    let ys = grid.ys;
    let zs = grid.zs;
    let r_sq_pointer = grid.r_sq;

    let cx = _mm256_set1_ps(center[0]);
    let cy = _mm256_set1_ps(center[1]);
    let cz = _mm256_set1_ps(center[2]);
    let v_count = _mm256_set1_epi32(grid.count);
    let step8 = _mm256_set1_epi32(8);

    let mut element_off = (start_chunk as usize) << 3;
    let mut v_index = _mm256_add_epi32(
        _mm256_set1_epi32((start_chunk.wrapping_mul(8)) as i32),
        _mm256_set_epi32(7, 6, 5, 4, 3, 2, 1, 0),
    );

    let mut rem = end_chunk - start_chunk;
    while rem != 0 {
        let vx = unsafe { _mm256_loadu_ps(xs.add(element_off)) };
        let vy = unsafe { _mm256_loadu_ps(ys.add(element_off)) };
        let vz = unsafe { _mm256_loadu_ps(zs.add(element_off)) };
        let vr = unsafe { _mm256_loadu_ps(r_sq_pointer.add(element_off)) };

        let dx = _mm256_sub_ps(vx, cx);
        let dy = _mm256_sub_ps(vy, cy);
        let dz = _mm256_sub_ps(vz, cz);

        let d2 = _mm256_fmadd_ps(dz, dz, _mm256_fmadd_ps(dy, dy, _mm256_mul_ps(dx, dx)));

        let m_rad = _mm256_cmp_ps::<_CMP_LE_OQ>(d2, vr);
        let m_count = _mm256_castsi256_ps(_mm256_cmpgt_epi32(v_count, v_index));
        let mut bit_mask = _mm256_movemask_ps(_mm256_and_ps(m_count, m_rad)) as u32;

        if bit_mask != 0 {
            let mut d2_arr = [0.0f32; 8];
            unsafe { _mm256_storeu_ps(d2_arr.as_mut_ptr(), d2) };
            let base_index = element_off as u32;
            while bit_mask != 0 {
                let lane = bit_mask.trailing_zeros() as usize;
                bit_mask &= bit_mask - 1;
                unsafe {
                    *out_indices.add(out_position as usize) = base_index.wrapping_add(lane as u32);
                    *out_distance_sq.add(out_position as usize) = *d2_arr.get_unchecked(lane);
                }
                out_position = out_position.wrapping_add(1);
            }
        }

        element_off += 8;
        v_index = _mm256_add_epi32(v_index, step8);
        rem -= 1;
    }

    out_position
}

unsafe fn spatial_radius_cull_scalar(
    out_indices: *mut u32,
    out_distance_sq: *mut f32,
    mut out_position: u32,
    grid: &SpatialGrid,
    start_chunk: u32,
    end_chunk: u32,
    center: [f32; 3],
) -> u32 {
    let begin = (start_chunk as usize) << 3;
    let finish = (end_chunk as usize) << 3;
    for index in begin..finish {
        if grid.count <= index as i32 {
            continue;
        }
        unsafe {
            let dx = *grid.xs.add(index) - center[0];
            let dy = *grid.ys.add(index) - center[1];
            let dz = *grid.zs.add(index) - center[2];
            let d2 = dz.mul_add(dz, dy.mul_add(dy, dx * dx));
            if d2 <= *grid.r_sq.add(index) {
                *out_indices.add(out_position as usize) = index as u32;
                *out_distance_sq.add(out_position as usize) = d2;
                out_position = out_position.wrapping_add(1);
            }
        }
    }
    out_position
}

/// Replacement for `vic_SpatialRadiusCullAvx2` (`+0x54c03e0`).
pub extern "win64" fn recomp_spatial_radius_cull(
    out_indices: *mut u32,
    out_distance_sq: *mut f32,
    target_base_index: u32,
    grid: *const SpatialGrid,
    start_chunk: u32,
    end_chunk: u32,
    center: *const [f32; 3],
) -> u32 {
    if start_chunk >= end_chunk {
        return target_base_index;
    }
    // SAFETY: ABI and pointer validity match `vic_SpatialRadiusCullAvx2` (`+0x54c03e0`).
    unsafe {
        let this_grid = &*grid;
        let this_center = *center;
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx512f") {
                return spatial_radius_cull_avx512(
                    out_indices,
                    out_distance_sq,
                    target_base_index,
                    this_grid,
                    start_chunk,
                    end_chunk,
                    this_center,
                );
            }
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                return spatial_radius_cull_avx2(
                    out_indices,
                    out_distance_sq,
                    target_base_index,
                    this_grid,
                    start_chunk,
                    end_chunk,
                    this_center,
                );
            }
        }
        spatial_radius_cull_scalar(
            out_indices,
            out_distance_sq,
            target_base_index,
            this_grid,
            start_chunk,
            end_chunk,
            this_center,
        )
    }
}

type SpatialGridCheckFn = unsafe extern "win64" fn(*const u8, u32) -> u8;

/// Fast 64-bit `trailing_zeros()` bitset scan used by `CULL_AdvanceSpatialGridIterator`
/// for the inline occupancy bitset path (`vtable[+0xf0]` is `0x145eafc40` or `0x1423c73d0`).
#[inline]
unsafe fn advance_bitset_scan(bitset: *const u8, mut index: u32, limit: u32) -> Option<u32> {
    while index < limit {
        let masked = index & 0x3f_ffff;
        if masked == 0x3f_ffff {
            index = index.wrapping_add(1);
            continue;
        }
        // Scan up to the end of this 4M-element chunk or `limit`, whichever comes first.
        let chunk_rem = 0x3f_ffff - masked;
        let run_end = index.saturating_add(chunk_rem).min(limit);
        let maximum_masked_exclusive = (run_end - index) + masked;
        let last_valid_byte = ((maximum_masked_exclusive - 1) >> 3) as usize;

        let mut current_bit = masked as usize;
        let end_bit = maximum_masked_exclusive as usize;
        while current_bit < end_bit {
            let byte_index = current_bit >> 3;
            let bit_in_byte = current_bit & 7;
            // Read 8 bytes via `u64` whenever 8 full bytes lie within `[0..=last_valid_byte]`.
            if byte_index + 7 <= last_valid_byte {
                // SAFETY: `byte_idx + 7 <= last_valid_byte` guarantees all 8 bytes are in bounds.
                let data_word = unsafe { (bitset.add(byte_index) as *const u64).read_unaligned() }
                    >> bit_in_byte;
                if data_word != 0 {
                    let found_bit = current_bit + data_word.trailing_zeros() as usize;
                    if found_bit < end_bit {
                        return Some(index + (found_bit as u32 - masked));
                    }
                    return None;
                }
                current_bit += 64 - bit_in_byte;
            } else {
                // SAFETY: `byte_idx <= last_valid_byte`.
                let b = unsafe { bitset.add(byte_index).read() } >> bit_in_byte;
                if b != 0 {
                    let found_bit = current_bit + b.trailing_zeros() as usize;
                    if found_bit < end_bit {
                        return Some(index + (found_bit as u32 - masked));
                    }
                    return None;
                }
                current_bit += 8 - bit_in_byte;
            }
        }
        index = run_end;
    }
    None
}

/// Replacement for `CULL_AdvanceSpatialGridIterator` (`+0x4eaa760`, 68 xrefs):
/// replaces bit-by-bit occupancy scanning with 64-bit `TZCNT` word scanning.
pub extern "win64" fn recomp_advance_spatial_grid_iter(items: *mut u8) {
    let base = IMAGE_BASE.load(Relaxed);
    let fast_a = base + BITSET_VTABLE_FN_A_RVA;
    let fast_b = base + BITSET_VTABLE_FN_B_RVA;
    // SAFETY: verified instruction-by-instruction against `+0x4eaa760`.
    unsafe {
        let grid = (items as *const *const u8).read();
        let limit = (grid.add(0x10) as *const u32).read();
        let next_index = (items.add(0x08) as *const u32).read().wrapping_add(1);
        if next_index >= limit {
            (items as *mut u64).write(0);
            (items.add(0x08) as *mut u64).write(0xffff_ffffu64);
            return;
        }
        let vtable = (grid as *const *const usize).read();
        let check_fn_address = vtable.add(0xf0 / 8).read();
        if check_fn_address == fast_a || check_fn_address == fast_b {
            let bitset = (grid.add(0x60) as *const *const u8).read();
            if let Some(located) = advance_bitset_scan(bitset, next_index, limit) {
                (items.add(0x08) as *mut u32).write(located);
            } else {
                (items as *mut u64).write(0);
                (items.add(0x08) as *mut u64).write(0xffff_ffffu64);
            }
            return;
        }

        let check_fn: SpatialGridCheckFn = mem::transmute(check_fn_address);
        let mut index = next_index;
        loop {
            (items.add(0x08) as *mut u32).write(index);
            let current_grid = (items as *const *const u8).read();
            let current_limit = (current_grid.add(0x10) as *const u32).read();
            if index >= current_limit {
                (items as *mut u64).write(0);
                (items.add(0x08) as *mut u64).write(0xffff_ffffu64);
                return;
            }
            let raw_handle = (((current_grid.add(0x0c) as *const u32).read() & 0x3f) << 22)
                | (index & 0x3f_ffff);
            if check_fn(current_grid, raw_handle) != 0 {
                return;
            }
            index = (items.add(0x08) as *const u32).read().wrapping_add(1);
        }
    }
}

#[cfg(windows)]
pub(crate) unsafe fn apply(base: usize, size: usize, pool: &mut super::DetourPool) -> usize {
    IMAGE_BASE.store(base, Relaxed);
    let targets = [
        FunctionTarget {
            name: "vic_SpatialRadiusCullAvx2",
            offset: SPATIAL_RADIUS_CULL_RVA,
            prologue: SPATIAL_RADIUS_CULL_PROLOGUE,
            replacement: recomp_spatial_radius_cull as *const () as usize,
        },
        FunctionTarget {
            name: "CULL_AdvanceSpatialGridIterator",
            offset: ADVANCE_SPATIAL_GRID_ITER_RVA,
            prologue: ADVANCE_SPATIAL_GRID_ITER_PROLOGUE,
            replacement: recomp_advance_spatial_grid_iter as *const () as usize,
        },
    ];
    let mut replaced = 0usize;
    for target in &targets {
        // SAFETY: delegated to caller.
        match unsafe { super::install_detour(base, size, pool, target) } {
            RecompStatus::Done => {
                replaced += 1;
                tracing::info!(
                    func = target.name,
                    offset = format_args!("{:#x}", target.offset),
                    "surgical recomp [spatial]: replaced"
                );
            }
            RecompStatus::Differs => {
                tracing::warn!(
                    func = target.name,
                    offset = format_args!("{:#x}", target.offset),
                    "surgical recomp [spatial]: prologue differs, skipped"
                );
            }
            RecompStatus::Failed(why) => {
                tracing::warn!(
                    func = target.name,
                    offset = format_args!("{:#x}", target.offset),
                    why,
                    "surgical recomp [spatial]: install failed"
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
    fn spatial_cull_matches_scalar_across_edge_cases() {
        // 40 entities (5 chunks: tests even 16-wide AVX-512 pairs + odd 8-wide tail)
        let n_chunks = 5u32;
        let limit = (n_chunks * 8) as usize;
        let mut xs = vec![0.0f32; limit];
        let mut ys = vec![0.0f32; limit];
        let mut zs = vec![0.0f32; limit];
        let mut r_sq = vec![0.0f32; limit];

        for index in 0..limit {
            xs[index] = (index as f32) * 1.5 - 20.0;
            ys[index] = ((index % 7) as f32) * 2.0 - 6.0;
            zs[index] = ((index % 5) as f32) * 3.0 - 6.0;
            r_sq[index] = if index % 4 == 0 {
                500.0
            } else if index % 9 == 0 {
                f32::NAN
            } else {
                120.0
            };
        }
        // Make entity 13 sit exactly on the radius boundary (d2 == r_sq).
        let center = [1.0f32, -2.0, 3.0];
        xs[13] = 4.0;
        ys[13] = 2.0;
        zs[13] = 3.0;
        r_sq[13] = 25.0; // (3)^2 + (4)^2 + 0^2 == 25.0

        // Test partial `count` cutting into the last chunk (count = 37 < 40).
        let grid = SpatialGrid {
            count: 37,
            _pad: 0,
            xs: xs.as_ptr(),
            ys: ys.as_ptr(),
            zs: zs.as_ptr(),
            r_sq: r_sq.as_ptr(),
        };

        for (start_chunk, end_chunk, base_target) in [
            (0, 5, 0),
            (1, 5, 3),
            (0, 1, 0),
            (2, 2, 7),
            (4, 2, 7),
            (0, 4, 2),
        ] {
            let mut ref_index = vec![0xdead_beefu32; limit + 16];
            let mut ref_d2 = vec![-1.0f32; limit + 16];
            let ref_end = if start_chunk >= end_chunk {
                base_target
            } else {
                unsafe {
                    spatial_radius_cull_scalar(
                        ref_index.as_mut_ptr(),
                        ref_d2.as_mut_ptr(),
                        base_target,
                        &grid,
                        start_chunk,
                        end_chunk,
                        center,
                    )
                }
            };

            let mut got_index = vec![0xdead_beefu32; limit + 16];
            let mut got_d2 = vec![-1.0f32; limit + 16];
            let got_end = recomp_spatial_radius_cull(
                got_index.as_mut_ptr(),
                got_d2.as_mut_ptr(),
                base_target,
                &grid,
                start_chunk,
                end_chunk,
                &center,
            );
            assert_eq!(
                got_end, ref_end,
                "count mismatch for {start_chunk}..{end_chunk}"
            );
            assert_eq!(
                &got_index[..got_end as usize],
                &ref_index[..ref_end as usize],
                "indices mismatch for {start_chunk}..{end_chunk}"
            );
            for index in (base_target as usize)..(got_end as usize) {
                assert_eq!(
                    got_d2[index].to_bits(),
                    ref_d2[index].to_bits(),
                    "dist_sq bit mismatch at {index} for {start_chunk}..{end_chunk}"
                );
            }
            // Verify zero out-of-bounds writes past `got_end`!
            assert_eq!(got_index[got_end as usize], 0xdead_beef);

            // Also explicitly test AVX2 path on x86_64 if supported.
            #[cfg(target_arch = "x86_64")]
            if start_chunk < end_chunk
                && std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                let mut avx2_index = vec![0xdead_beefu32; limit + 16];
                let mut avx2_d2 = vec![-1.0f32; limit + 16];
                let avx2_end = unsafe {
                    spatial_radius_cull_avx2(
                        avx2_index.as_mut_ptr(),
                        avx2_d2.as_mut_ptr(),
                        base_target,
                        &grid,
                        start_chunk,
                        end_chunk,
                        center,
                    )
                };
                assert_eq!(avx2_end, ref_end);
                assert_eq!(
                    &avx2_index[..avx2_end as usize],
                    &ref_index[..ref_end as usize]
                );
                for index in (base_target as usize)..(avx2_end as usize) {
                    assert_eq!(avx2_d2[index].to_bits(), ref_d2[index].to_bits());
                }
            }
        }
    }

    #[test]
    fn advance_bitset_scan_matches_bit_by_bit_across_word_and_tail_boundaries() {
        let mut bit_pattern = vec![0u8; 32]; // 256 bits
        let set_positions = [0u32, 1, 7, 8, 63, 64, 65, 130, 199, 250, 255];
        for &set_position in &set_positions {
            bit_pattern[(set_position >> 3) as usize] |= 1u8 << (set_position & 7);
        }
        let mut actual = Vec::new();
        let mut current = 0u32;
        while let Some(following) =
            unsafe { advance_bitset_scan(bit_pattern.as_ptr(), current, 256) }
        {
            actual.push(following);
            current = following + 1;
        }
        assert_eq!(actual, set_positions);

        // Truncated limit excludes bits >= limit.
        assert_eq!(
            unsafe { advance_bitset_scan(bit_pattern.as_ptr(), 131, 200) },
            Some(199)
        );
        assert_eq!(
            unsafe { advance_bitset_scan(bit_pattern.as_ptr(), 200, 250) },
            None
        );
    }
}
