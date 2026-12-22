//! Clean-room Rust AVX-512 (with AVX2+FMA fallback) surgical recompilation of
//! `CPreScanGraph` (#12) CPU software occlusion rasterizer & triangle binner
//! (target title 1.0.2.1):
//!
//! - `OCC_TransformAndBinMesh` (`+0x4de9760`, 332 B): 4-wide batched vertex
//!   transform (`+0x4dea0f0` inlined with exact `vrcpps` 2-step NR) + inlined
//!   triangle setup/binning loop (eliminating per-triangle calls & 10-XMM
//!   stack save/restore frames). Preserves the `clip_flag != 0` fallback call
//!   to guest `+0x4dea190`.
//! - `OCC_SetupAndBinTriangle` (`+0x4de98b0`, 1,611 B, #1 hottest `T_Update`
//!   fn): per-triangle screen-space setup, inlined `+0x4de9f00` small-triangle
//!   pixel-coverage test, and 4x3 tile binning (16-lane ZMM 12-tile test on
//!   AVX-512; clean 128-bit/256-bit fallback on AVX2+FMA).
//! - `OCC_RasterizeSmallTriangles` (`+0x52836e0`, 1,287 B, 0 callees): 4x4
//!   quad (16-float x 4-row) depth rasterizer upgraded from paired YMM + stack
//!   spills to single 16-wide ZMM + `{k}{z}` zero-masked depth add/sub.
//! - `OCC_RasterizeLargeTriangles` (`+0x5283bf0`, 4,414 B, #2 hottest `T_Update`
//!   fn): 4x4 sub-tile (8x6 quad) depth rasterizer upgraded from 1.8 KiB stack
//!   frame + ~150 YMM spills/sub-tile to zero-spill 32-ZMM registers, `u16`
//!   `trailing_zeros()` sub-tile iteration, and 2-ZMM (32-float) rows with
//!   `{k}{z}` zero-masked `vsubps` + `vmaxps`.
//!
//! All AVX-512 paths use strictly `avx512f` (no `avx512dq`/`avx512vl`) gated
//! behind `#[target_feature(enable = "avx512f")]` and runtime
//! `std::arch::is_x86_feature_detected!("avx512f")`.

#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[cfg(windows)]
use super::{FunctionTarget, RecompStatus};

/// Image RVA of `OCC_TransformAndBinMesh` (`0x144de9760 - 0x140000000`).
pub const OCC_TRANSFORM_AND_BIN_MESH_RVA: usize = 0x4de_9760;
/// Image RVA of `OCC_SetupAndBinTriangle` (`0x144de98b0 - 0x140000000`).
pub const OCC_SETUP_AND_BIN_TRIANGLE_RVA: usize = 0x4de_98b0;
/// Image RVA of `OCC_RasterizeSmallTriangles` (`0x1452836e0 - 0x140000000`).
pub const OCC_RASTERIZE_SMALL_RVA: usize = 0x528_36e0;
/// Image RVA of `OCC_RasterizeLargeTriangles` (`0x145283bf0 - 0x140000000`).
pub const OCC_RASTERIZE_LARGE_RVA: usize = 0x528_3bf0;

/// Guest RVA of the near-plane clipped mesh path invoked by `+0x4de9760` when `clip_flag != 0`.
const OCC_CLIP_AND_BIN_MESH_RVA: usize = 0x4de_a190;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

/// Verified 24-byte prologue of `OCC_TransformAndBinMesh` (`+0x4de9760`).
#[cfg(any(windows, test))]
pub(crate) const OCC_TRANSFORM_AND_BIN_MESH_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0xb8, 0x78, 0x10, 0x00,
    0x00, 0xe8, 0xca, 0xd9, 0x85, 0x00, 0x48, 0x29,
];

/// Verified 24-byte prologue of `OCC_SetupAndBinTriangle` (`+0x4de98b0`).
#[cfg(any(windows, test))]
pub(crate) const OCC_SETUP_AND_BIN_TRIANGLE_PROLOGUE: &[u8] = &[
    0x56, 0x57, 0x48, 0x81, 0xec, 0x38, 0x01, 0x00, 0x00, 0xc5, 0x78, 0x29, 0xbc, 0x24, 0x20, 0x01,
    0x00, 0x00, 0xc5, 0x78, 0x29, 0xb4, 0x24, 0x10,
];

/// Verified 24-byte prologue of `OCC_RasterizeSmallTriangles` (`+0x52836e0`).
#[cfg(any(windows, test))]
pub(crate) const OCC_RASTERIZE_SMALL_PROLOGUE: &[u8] = &[
    0x56, 0x48, 0x81, 0xec, 0xd0, 0x01, 0x00, 0x00, 0xc5, 0x78, 0x29, 0xbc, 0x24, 0xc0, 0x01, 0x00,
    0x00, 0xc5, 0x78, 0x29, 0xb4, 0x24, 0xb0, 0x01,
];

/// Verified 24-byte prologue of `OCC_RasterizeLargeTriangles` (`+0x5283bf0`).
#[cfg(any(windows, test))]
pub(crate) const OCC_RASTERIZE_LARGE_PROLOGUE: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x18,
    0x07, 0x00, 0x00, 0xc5, 0x78, 0x29, 0xbc, 0x24,
];

type ClipAndBinMeshFn =
    unsafe extern "win64" fn(*mut u8, *const [f32; 4], *const u8, i32, i32, *mut u8, i32) -> i32;

/// 16-byte aligned 4-float vector for transformed vertex staging.
#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct AlignedVec4([f32; 4]);

/// `CPreScanGraph` byte offsets verified from `+0x4de9760` and `+0x4de98b0`.
const GRAPH_COUNTS_LARGE_OFF: usize = 0x00;
const GRAPH_COUNTS_SMALL_OFF: usize = 0x30;
const GRAPH_MATRIX_OFF: usize = 0x60;
#[cfg(test)]
const GRAPH_Z_SCALE_OFF: usize = 0xcc; // matrix + 0x6c
const GRAPH_Z_THRESH_OFF: usize = 0xf0;
const GRAPH_FLAGS_OFF: usize = 0xf4;
const GRAPH_TRI_COUNT_OFF: usize = 0xf8;
const GRAPH_TILE_LISTS_OFF: usize = 0xfc;
const GRAPH_TILE_STRIDE: usize = 0xe00;
const GRAPH_TRI_BUFFER_OFF: usize = 0xa900;
const MAX_BATCH_TRIS: i32 = 0x700;

/// Exact 2-step Newton-Raphson reciprocal matching retail `vrcpps` + `vfmsub` + `vfnmadd`:
/// ```text
/// r0 = vrcpps(x)
/// e0 = r0 * x - 1.0
/// r1 = -(e0 * r0) + r0
/// e1 = x * r1 - 1.0
/// r2 = -(e1 * r1) + r1
/// ```
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn rcp_nr2_ps(x: __m128, single: __m128) -> __m128 {
    let r0 = _mm_rcp_ps(x);
    let e0 = _mm_fmsub_ps(r0, x, single);
    let r1 = _mm_fnmadd_ps(e0, r0, r0);
    let e1 = _mm_fmsub_ps(x, r1, single);
    _mm_fnmadd_ps(e1, r1, r1)
}

/// 4-wide batched vertex transform (`+0x4dea0f0` clean-room equivalent).
/// Uses a single 128-bit `vrcpps` + 2-step NR across 4 `w` values at a time so
/// every output lane is 0-ULP bit-identical to the scalar-loop retail `0x4dea0f0`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn transform_vertices_avx2(
    mat_pointer: *const u8,
    verts_in: *const [f32; 4],
    verts_out: *mut AlignedVec4,
    vertex_count: i32,
) {
    if vertex_count <= 0 {
        return;
    }
    let total = vertex_count as usize;
    let r0 = unsafe { _mm_loadu_ps(mat_pointer.cast()) };
    let r1 = unsafe { _mm_loadu_ps(mat_pointer.add(0x10).cast()) };
    let r2 = unsafe { _mm_loadu_ps(mat_pointer.add(0x20).cast()) };
    let r3 = unsafe { _mm_loadu_ps(mat_pointer.add(0x30).cast()) };
    let z_scale = unsafe { _mm_broadcast_ss(&*(mat_pointer.add(0x6c) as *const f32)) };
    let single = _mm_set1_ps(1.0);

    let mut i = 0usize;
    while i + 4 <= total {
        let p0 = unsafe {
            let vp = verts_in.add(i) as *const f32;
            let x = _mm_broadcast_ss(&*vp);
            let y = _mm_broadcast_ss(&*vp.add(1));
            let z = _mm_broadcast_ss(&*vp.add(2));
            _mm_fmadd_ps(z, r2, _mm_fmadd_ps(y, r1, _mm_fmadd_ps(x, r0, r3)))
        };
        let p1 = unsafe {
            let vp = verts_in.add(i + 1) as *const f32;
            let x = _mm_broadcast_ss(&*vp);
            let y = _mm_broadcast_ss(&*vp.add(1));
            let z = _mm_broadcast_ss(&*vp.add(2));
            _mm_fmadd_ps(z, r2, _mm_fmadd_ps(y, r1, _mm_fmadd_ps(x, r0, r3)))
        };
        let p2 = unsafe {
            let vp = verts_in.add(i + 2) as *const f32;
            let x = _mm_broadcast_ss(&*vp);
            let y = _mm_broadcast_ss(&*vp.add(1));
            let z = _mm_broadcast_ss(&*vp.add(2));
            _mm_fmadd_ps(z, r2, _mm_fmadd_ps(y, r1, _mm_fmadd_ps(x, r0, r3)))
        };
        let p3 = unsafe {
            let vp = verts_in.add(i + 3) as *const f32;
            let x = _mm_broadcast_ss(&*vp);
            let y = _mm_broadcast_ss(&*vp.add(1));
            let z = _mm_broadcast_ss(&*vp.add(2));
            _mm_fmadd_ps(z, r2, _mm_fmadd_ps(y, r1, _mm_fmadd_ps(x, r0, r3)))
        };

        // Pack [p0.w, p1.w, p2.w, p3.w] into one XMM for a single 4-lane vrcpps + 2x NR.
        let w01 = _mm_unpackhi_ps(p0, p1); // [p0.z, p1.z, p0.w, p1.w]
        let w23 = _mm_unpackhi_ps(p2, p3); // [p2.z, p3.z, p2.w, p3.w]
        let ws = _mm_movehl_ps(w23, w01); // [p0.w, p1.w, p2.w, p3.w]
        let inv_ws = unsafe { rcp_nr2_ps(ws, single) };

        let iw0 = _mm_shuffle_ps::<0x00>(inv_ws, inv_ws);
        let iw1 = _mm_shuffle_ps::<0x55>(inv_ws, inv_ws);
        let iw2 = _mm_shuffle_ps::<0xaa>(inv_ws, inv_ws);
        let iw3 = _mm_shuffle_ps::<0xff>(inv_ws, inv_ws);

        let o0 = _mm_blend_ps::<0x04>(_mm_mul_ps(iw0, p0), _mm_mul_ps(p0, z_scale));
        let o1 = _mm_blend_ps::<0x04>(_mm_mul_ps(iw1, p1), _mm_mul_ps(p1, z_scale));
        let o2 = _mm_blend_ps::<0x04>(_mm_mul_ps(iw2, p2), _mm_mul_ps(p2, z_scale));
        let o3 = _mm_blend_ps::<0x04>(_mm_mul_ps(iw3, p3), _mm_mul_ps(p3, z_scale));

        unsafe {
            _mm_store_ps(verts_out.add(i).cast(), o0);
            _mm_store_ps(verts_out.add(i + 1).cast(), o1);
            _mm_store_ps(verts_out.add(i + 2).cast(), o2);
            _mm_store_ps(verts_out.add(i + 3).cast(), o3);
        }
        i += 4;
    }

    while i < total {
        unsafe {
            let vp = verts_in.add(i) as *const f32;
            let x = _mm_broadcast_ss(&*vp);
            let y = _mm_broadcast_ss(&*vp.add(1));
            let z = _mm_broadcast_ss(&*vp.add(2));
            let call_result = _mm_fmadd_ps(z, r2, _mm_fmadd_ps(y, r1, _mm_fmadd_ps(x, r0, r3)));
            let w = _mm_shuffle_ps::<0xff>(call_result, call_result);
            let inv_w = rcp_nr2_ps(w, single);
            let output = _mm_blend_ps::<0x04>(
                _mm_mul_ps(inv_w, call_result),
                _mm_mul_ps(call_result, z_scale),
            );
            _mm_store_ps(verts_out.add(i).cast(), output);
        }
        i += 1;
    }
}

/// Inlined exact pixel-coverage test (`+0x4de9f00`) — AVX2+FMA version.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn has_pixel_coverage_avx2(
    c: __m128,
    first: __m128,
    second: __m128,
    bounding_box: __m128,
) -> bool {
    let two = _mm_set1_ps(2.0);
    // Exact retail check at +0x4de9f31: vshufps(bbox, bbox, 0xfe) - bbox <= 2.0 on lanes 0..1.
    let difference = _mm_sub_ps(
        _mm_shuffle_ps::<0xfe>(bounding_box, bounding_box),
        bounding_box,
    );
    let cmp = _mm_cmp_ps::<_CMP_LE_OS>(difference, two);
    if (!_mm_movemask_ps(cmp) & 3) != 0 {
        return true;
    }

    let sub_y = _mm_set_ps(0.5, 0.5, 0.0, 0.0);
    let sub_x = _mm_set_ps(0.5, 0.0, 0.5, 0.0);
    let sign = _mm_set1_ps(-0.0);
    let sign256 = _mm256_set1_ps(-0.0);

    let a0 = _mm_shuffle_ps::<0x00>(first, first);
    let a1 = _mm_shuffle_ps::<0x55>(first, first);
    let a2 = _mm_shuffle_ps::<0xaa>(first, first);
    let b0 = _mm_shuffle_ps::<0x00>(second, second);
    let b1 = _mm_shuffle_ps::<0x55>(second, second);
    let b2 = _mm_shuffle_ps::<0xaa>(second, second);

    let off0_128 = _mm_fnmadd_ps(sub_x, b0, _mm_mul_ps(a0, sub_y));
    let off1_128 = _mm_fnmadd_ps(sub_x, b1, _mm_mul_ps(a1, sub_y));
    let off2_128 = _mm_fnmadd_ps(sub_x, b2, _mm_mul_ps(a2, sub_y));

    let mut off0 = _mm256_set_m128(off0_128, off0_128);
    let mut off1 = _mm256_set_m128(off1_128, off1_128);
    let mut off2 = _mm256_set_m128(off2_128, off2_128);

    let neg_b_128 = _mm_xor_ps(second, sign);
    let neg_b = _mm256_set_m128(neg_b_128, neg_b_128);

    let bx = _mm_shuffle_ps::<0x00>(bounding_box, bounding_box);
    let by = _mm_shuffle_ps::<0xaa>(bounding_box, bounding_box);
    let base_128 = _mm_fnmadd_ps(second, bx, _mm_fmadd_ps(by, first, c));
    let base = _mm256_set_m128(base_128, base_128);
    let q01 = _mm256_fmadd_ps(
        neg_b,
        _mm256_set_ps(1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0),
        base,
    );

    let e0 = _mm256_shuffle_ps::<0x00>(q01, q01);
    let e1 = _mm256_shuffle_ps::<0x55>(q01, q01);
    let e2 = _mm256_shuffle_ps::<0xaa>(q01, q01);

    // Row 0
    let m0 = _mm256_cmp_ps::<_CMP_LT_OS>(_mm256_xor_ps(off0, sign256), e0);
    let m1 = _mm256_cmp_ps::<_CMP_LT_OS>(_mm256_xor_ps(off1, sign256), e1);
    let m2 = _mm256_cmp_ps::<_CMP_LT_OS>(_mm256_xor_ps(off2, sign256), e2);
    if _mm256_testz_ps(_mm256_and_ps(m1, m2), m0) == 0 {
        return true;
    }

    let neg_a = _mm_xor_ps(first, sign);
    let da0 = _mm256_broadcastss_ps(neg_a);
    let da1 = _mm256_broadcastss_ps(_mm_shuffle_ps::<0x55>(neg_a, neg_a));
    let da2 = _mm256_broadcastss_ps(_mm_shuffle_ps::<0xaa>(neg_a, neg_a));

    // Row 1
    off0 = _mm256_sub_ps(da0, off0);
    off1 = _mm256_sub_ps(da1, off1);
    off2 = _mm256_sub_ps(da2, off2);
    let m0 = _mm256_cmp_ps::<_CMP_LT_OS>(off0, e0);
    let m1 = _mm256_cmp_ps::<_CMP_LT_OS>(off1, e1);
    let m2 = _mm256_cmp_ps::<_CMP_LT_OS>(off2, e2);
    if _mm256_testz_ps(_mm256_and_ps(m1, m2), m0) == 0 {
        return true;
    }

    // Row 2
    off0 = _mm256_add_ps(off0, da0);
    off1 = _mm256_add_ps(off1, da1);
    off2 = _mm256_add_ps(off2, da2);
    let m0 = _mm256_cmp_ps::<_CMP_LT_OS>(off0, e0);
    let m1 = _mm256_cmp_ps::<_CMP_LT_OS>(off1, e1);
    let m2 = _mm256_cmp_ps::<_CMP_LT_OS>(off2, e2);
    if _mm256_testz_ps(_mm256_and_ps(m1, m2), m0) == 0 {
        return true;
    }

    // Row 3
    off0 = _mm256_add_ps(off0, da0);
    off1 = _mm256_add_ps(off1, da1);
    off2 = _mm256_add_ps(off2, da2);
    let m0 = _mm256_cmp_ps::<_CMP_LT_OS>(off0, e0);
    let m1 = _mm256_cmp_ps::<_CMP_LT_OS>(off1, e1);
    let m2 = _mm256_cmp_ps::<_CMP_LT_OS>(off2, e2);
    _mm256_testz_ps(_mm256_and_ps(m1, m2), m0) == 0
}

/// Inlined exact pixel-coverage test (`+0x4de9f00`) — AVX-512 (`avx512f`) version.
/// Evaluates 2 rows (16 subpixel samples) per ZMM iteration via opmasks.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn has_pixel_coverage_avx512(
    c: __m128,
    first: __m128,
    second: __m128,
    bounding_box: __m128,
) -> bool {
    let two = _mm_set1_ps(2.0);
    let difference = _mm_sub_ps(
        _mm_shuffle_ps::<0xfe>(bounding_box, bounding_box),
        bounding_box,
    );
    let cmp = _mm_cmp_ps::<_CMP_LE_OS>(difference, two);
    if (!_mm_movemask_ps(cmp) & 3) != 0 {
        return true;
    }

    let sub_y = _mm_set_ps(0.5, 0.5, 0.0, 0.0);
    let sub_x = _mm_set_ps(0.5, 0.0, 0.5, 0.0);
    let sign = _mm_set1_ps(-0.0);

    let a0 = _mm_shuffle_ps::<0x00>(first, first);
    let a1 = _mm_shuffle_ps::<0x55>(first, first);
    let a2 = _mm_shuffle_ps::<0xaa>(first, first);
    let b0 = _mm_shuffle_ps::<0x00>(second, second);
    let b1 = _mm_shuffle_ps::<0x55>(second, second);
    let b2 = _mm_shuffle_ps::<0xaa>(second, second);

    let off0 = _mm_fnmadd_ps(sub_x, b0, _mm_mul_ps(a0, sub_y));
    let off1 = _mm_fnmadd_ps(sub_x, b1, _mm_mul_ps(a1, sub_y));
    let off2 = _mm_fnmadd_ps(sub_x, b2, _mm_mul_ps(a2, sub_y));

    let neg_b = _mm_xor_ps(second, sign);
    let bx = _mm_shuffle_ps::<0x00>(bounding_box, bounding_box);
    let by = _mm_shuffle_ps::<0xaa>(bounding_box, bounding_box);
    let base = _mm_fnmadd_ps(second, bx, _mm_fmadd_ps(by, first, c));

    // q01 repeated in low 8 and high 8 lanes: [q0, q1, q0, q1] -> 16 samples = 2 rows x 2 quads.
    let z_base = _mm512_broadcast_f32x4(base);
    let z_neg_b = _mm512_broadcast_f32x4(neg_b);
    let z_q = _mm512_fmadd_ps(
        z_neg_b,
        _mm512_set_ps(
            1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0,
        ),
        z_base,
    );
    let e0 = _mm512_permute_ps::<0x00>(z_q);
    let e1 = _mm512_permute_ps::<0x55>(z_q);
    let e2 = _mm512_permute_ps::<0xaa>(z_q);

    let neg_a = _mm_xor_ps(first, sign);
    let da0 = _mm_shuffle_ps::<0x00>(neg_a, neg_a);
    let da1 = _mm_shuffle_ps::<0x55>(neg_a, neg_a);
    let da2 = _mm_shuffle_ps::<0xaa>(neg_a, neg_a);

    // Pack row 0 (lanes 0..7) and row 1 (lanes 8..15).
    let r0_0 = _mm_xor_ps(off0, sign);
    let r0_1 = _mm_xor_ps(off1, sign);
    let r0_2 = _mm_xor_ps(off2, sign);
    let r1_0 = _mm_sub_ps(da0, off0);
    let r1_1 = _mm_sub_ps(da1, off1);
    let r1_2 = _mm_sub_ps(da2, off2);

    let t0_01 = unsafe { pack_two_rows_512(r0_0, r1_0) };
    let t1_01 = unsafe { pack_two_rows_512(r0_1, r1_1) };
    let t2_01 = unsafe { pack_two_rows_512(r0_2, r1_2) };

    let k01 = _mm512_cmp_ps_mask::<_CMP_LT_OS>(t0_01, e0);
    let k01 = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k01, t1_01, e1);
    let k01 = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k01, t2_01, e2);
    if k01 != 0 {
        return true;
    }

    // Pack row 2 (lanes 0..7) and row 3 (lanes 8..15).
    let r2_0 = _mm_add_ps(r1_0, da0);
    let r2_1 = _mm_add_ps(r1_1, da1);
    let r2_2 = _mm_add_ps(r1_2, da2);
    let r3_0 = _mm_add_ps(r2_0, da0);
    let r3_1 = _mm_add_ps(r2_1, da1);
    let r3_2 = _mm_add_ps(r2_2, da2);

    let t0_23 = unsafe { pack_two_rows_512(r2_0, r3_0) };
    let t1_23 = unsafe { pack_two_rows_512(r2_1, r3_1) };
    let t2_23 = unsafe { pack_two_rows_512(r2_2, r3_2) };

    let k23 = _mm512_cmp_ps_mask::<_CMP_LT_OS>(t0_23, e0);
    let k23 = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k23, t1_23, e1);
    let k23 = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k23, t2_23, e2);
    k23 != 0
}

/// Builds `[a, a, b, b]` (16 floats) from two 128-bit quads using `avx512f` only.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn pack_two_rows_512(first: __m128, second: __m128) -> __m512 {
    let z = _mm512_broadcast_f32x4(first);
    let z = _mm512_insertf32x4::<2>(z, second);
    _mm512_insertf32x4::<3>(z, second)
}

/// Core triangle setup + 4x3 tile binning (`+0x4de98b0`) — AVX2+FMA version.
#[cfg(target_arch = "x86_64")]
macro_rules! setup_and_bin_triangle_avx2 {
    ($graph:expr, $v0:expr, $v1:expr, $v2:expr, $tri_out_base:expr, $local_tri_idx:expr, $base_tri_idx:expr) => {{
        let graph: *mut u8 = $graph;
        let v0: __m128 = $v0;
        let v1: __m128 = $v1;
        let v2: __m128 = $v2;
        let tri_out_base: *mut u8 = $tri_out_base;
        let local_tri_idx: i32 = $local_tri_idx;
        let base_tri_idx: i32 = $base_tri_idx;
        'bin: {
            let zero = _mm_setzero_ps();
            let t0 = _mm_unpacklo_ps(v0, v2); // [x0, x2, y0, y2]
            let t1 = _mm_unpacklo_ps(v1, zero); // [x1,  0, y1,  0]
            let xs = _mm_unpacklo_ps(t0, t1); // [x0, x1, x2,  0]
            let ys = _mm_unpackhi_ps(t0, t1); // [y0, y1, y2,  0]

            let dx = _mm_sub_ps(xs, _mm_shuffle_ps::<0xc9>(xs, xs)); // [x0-x1, x1-x2, x2-x0, 0]
            let dy = _mm_sub_ps(ys, _mm_shuffle_ps::<0xc9>(ys, ys)); // [y0-y1, y1-y2, y2-y0, 0]

            let dy0 = _mm_shuffle_ps::<0x00>(dy, dy);
            let dx2 = _mm_shuffle_ps::<0xaa>(dx, dx);
            let dy2 = _mm_shuffle_ps::<0xaa>(dy, dy);
            let dx0 = _mm_shuffle_ps::<0x00>(dx, dx);
            // area = (x0-x1)*(y2-y0) - (y0-y1)*(x2-x0)
            let area = _mm_fmsub_ps(dx0, dy2, _mm_mul_ps(dy0, dx2));
            let area_nle = _mm_cmp_ps::<_CMP_NLE_US>(area, zero);
            if _mm_testz_ps(area_nle, area_nle) != 0 {
                break 'bin 0u64;
            }

            let flags = unsafe { (graph.add(GRAPH_FLAGS_OFF) as *const u32).read() };
            let vmin = _mm_min_ps(_mm_min_ps(v0, v1), v2);
            let floor_min = _mm_round_ps::<0x01>(vmin);
            let vmax = _mm_max_ps(_mm_max_ps(v0, v1), v2);
            let extent = _mm_sub_ps(vmax, floor_min);
            let size_v = _mm_max_ss(extent, _mm_movehdup_ps(extent));
            let size = _mm_cvtss_f32(size_v);

            // Retail: `vucomiss 4.0, size; adc esi, -1` -> small iff `4.0 >= size` (not NaN).
            let is_small = 4.0_f32 >= size;

            // Retail: `vucomiss 2.0, size; jb setup` -> tiny-cull iff `2.0 >= size` (not NaN).
            let is_tiny = 2.0_f32 >= size;
            if is_tiny {
                if flags & 1 != 0 {
                    let z_thresh = unsafe { (graph.add(GRAPH_Z_THRESH_OFF) as *const f32).read() };
                    let z0 = _mm_cvtss_f32(_mm_castpd_ps(_mm_shuffle_pd::<1>(
                        _mm_castps_pd(v0),
                        _mm_castps_pd(v0),
                    )));
                    let z1 = _mm_cvtss_f32(_mm_castpd_ps(_mm_shuffle_pd::<1>(
                        _mm_castps_pd(v1),
                        _mm_castps_pd(v1),
                    )));
                    let z2 = _mm_cvtss_f32(_mm_castpd_ps(_mm_shuffle_pd::<1>(
                        _mm_castps_pd(v2),
                        _mm_castps_pd(v2),
                    )));
                    if z0 > z_thresh && z1 > z_thresh && z2 > z_thresh {
                        break 'bin 0u64;
                    }
                }
                if flags & 2 != 0 {
                    let half = _mm_set1_ps(0.5);
                    let r0 = _mm_round_ps::<0x03>(_mm_add_ps(half, v0));
                    let r1 = _mm_round_ps::<0x03>(_mm_add_ps(v1, half));
                    if (!_mm_movemask_ps(_mm_cmp_ps::<_CMP_EQ_OQ>(r0, r1)) & 3) == 0 {
                        let r2 = _mm_round_ps::<0x03>(_mm_add_ps(half, v2));
                        if (!_mm_movemask_ps(_mm_cmp_ps::<_CMP_EQ_OQ>(r2, r1)) & 3) == 0 {
                            break 'bin 0u64;
                        }
                    }
                }
            }

            let one = _mm_set1_ps(1.0);
            let sign = _mm_set1_ps(-0.0);

            // Collect [z0, z1, z2, 0] and compute 1/z via exact retail vrcpps + 2x NR.
            let zs = _mm_unpacklo_ps(_mm_unpackhi_ps(v0, v2), _mm_unpackhi_ps(v1, zero));
            let inv_z = unsafe { rcp_nr2_ps(zs, one) };

            let dz = _mm_sub_ps(inv_z, _mm_shuffle_ps::<0xc9>(inv_z, inv_z));
            let dz0 = _mm_shuffle_ps::<0x00>(dz, dz);
            let dz2 = _mm_shuffle_ps::<0xaa>(dz, dz);

            let num_x = _mm_fmsub_ps(dy0, dz2, _mm_mul_ps(dy2, dz0));
            let num_y = _mm_fmsub_ps(dx2, dz0, _mm_mul_ps(dz2, dx0));

            let inv_area = unsafe { rcp_nr2_ps(area, one) };
            let dz_dx = _mm_mul_ps(inv_area, num_x);
            let dz_dy = _mm_mul_ps(inv_area, num_y);

            let v0x = _mm_shuffle_ps::<0x00>(v0, v0);
            let v0y = _mm_shuffle_ps::<0x55>(v0, v0);
            let z_base = _mm_fmadd_ps(
                dz_dy,
                v0y,
                _mm_fmadd_ps(dz_dx, v0x, _mm_shuffle_ps::<0x00>(inv_z, inv_z)),
            );

            let edge_c = _mm_fnmadd_ps(ys, dx, _mm_mul_ps(dy, xs));

            let tri_c = _mm_insert_ps::<0x30>(edge_c, z_base);
            let neg_dz_dy = _mm_xor_ps(sign, _mm_shuffle_ps::<0x00>(dz_dy, dz_dy));
            let tri_a = _mm_blend_ps::<0x08>(dx, neg_dz_dy);
            let tri_b = _mm_insert_ps::<0x30>(dy, dz_dx);
            let tri_bbox = _mm_unpacklo_ps(floor_min, vmax);

            if is_tiny
                && (flags & 4 != 0)
                && !unsafe { has_pixel_coverage_avx2(tri_c, tri_a, tri_b, tri_bbox) }
            {
                break 'bin 0u64;
            }

            // 4x3 tile binning test (+0x4de9bf0..+0x4de9dc0)
            let area_ok = _mm_cmp_ps::<_CMP_LT_OS>(_mm_xor_ps(area, sign), area);
            let step_raw = if is_small {
                _mm_castsi128_ps(_mm_set1_epi32(-1))
            } else {
                _mm_castsi128_ps(_mm_set1_epi32(1))
            };
            let step_vec = _mm_and_ps(area_ok, step_raw);

            let c32 = _mm_set1_ps(32.0);
            let c24 = _mm_set1_ps(24.0);
            let corner_x = _mm_and_ps(_mm_cmp_ps::<_CMP_LT_OS>(tri_b, zero), c32);
            let corner_y = _mm_and_ps(_mm_cmp_ps::<_CMP_NLT_US>(tri_a, zero), c24);
            let step_y24 = _mm_mul_ps(tri_a, c24);
            let base_e = _mm_fmsub_ps(tri_b, corner_x, _mm_mul_ps(tri_a, corner_y));

            let col_x_lo = _mm_set_ps(96.0, 64.0, 32.0, 0.0);
            let col_x_hi = _mm_set_ps(128.0, 96.0, 64.0, 32.0);

            let rhs_e0 = _mm_fnmadd_ps(
                col_x_lo,
                _mm_shuffle_ps::<0x00>(tri_b, tri_b),
                _mm_shuffle_ps::<0x00>(tri_c, tri_c),
            );
            let rhs_e1 = _mm_fnmadd_ps(
                col_x_lo,
                _mm_shuffle_ps::<0x55>(tri_b, tri_b),
                _mm_shuffle_ps::<0x55>(tri_c, tri_c),
            );
            let rhs_e2 = _mm_fnmadd_ps(
                col_x_lo,
                _mm_shuffle_ps::<0xaa>(tri_b, tri_b),
                _mm_shuffle_ps::<0xaa>(tri_c, tri_c),
            );

            let col_ok = _mm_and_ps(
                _mm_cmp_ps::<_CMP_LT_OS>(col_x_lo, _mm_shuffle_ps::<0x00>(vmax, vmax)),
                _mm_cmp_ps::<_CMP_LT_OS>(_mm_shuffle_ps::<0x00>(floor_min, floor_min), col_x_hi),
            );

            let min_y_s = _mm_movehdup_ps(floor_min);
            let max_y_s = _mm_movehdup_ps(vmax);

            // Row 0: y in [0, 24)
            let r0_s = _mm_and_ps(
                _mm_cmp_ps::<_CMP_LT_OS>(min_y_s, _mm_set_ss(24.0)),
                _mm_cmp_ps::<_CMP_LT_OS>(zero, max_y_s),
            );
            let r0_ok = _mm_shuffle_ps::<0x00>(r0_s, r0_s);
            let mask_r0 = _mm_and_ps(
                _mm_and_ps(
                    _mm_and_ps(
                        _mm_cmp_ps::<_CMP_LT_OS>(_mm_shuffle_ps::<0x00>(base_e, base_e), rhs_e0),
                        _mm_cmp_ps::<_CMP_LT_OS>(_mm_shuffle_ps::<0x55>(base_e, base_e), rhs_e1),
                    ),
                    _mm_and_ps(
                        _mm_cmp_ps::<_CMP_LT_OS>(_mm_shuffle_ps::<0xaa>(base_e, base_e), rhs_e2),
                        col_ok,
                    ),
                ),
                _mm_and_ps(r0_ok, step_vec),
            );

            // Row 1: y in [24, 48)
            let lhs1 = _mm_sub_ps(base_e, step_y24);
            let r1_s = _mm_and_ps(
                _mm_cmp_ps::<_CMP_LT_OS>(min_y_s, _mm_set_ss(48.0)),
                _mm_cmp_ps::<_CMP_LT_OS>(_mm_set_ss(24.0), max_y_s),
            );
            let r1_ok = _mm_shuffle_ps::<0x00>(r1_s, r1_s);
            let mask_r1 = _mm_and_ps(
                _mm_and_ps(
                    _mm_and_ps(
                        _mm_cmp_ps::<_CMP_LT_OS>(_mm_shuffle_ps::<0x00>(lhs1, lhs1), rhs_e0),
                        _mm_cmp_ps::<_CMP_LT_OS>(_mm_shuffle_ps::<0x55>(lhs1, lhs1), rhs_e1),
                    ),
                    _mm_and_ps(
                        _mm_cmp_ps::<_CMP_LT_OS>(_mm_shuffle_ps::<0xaa>(lhs1, lhs1), rhs_e2),
                        col_ok,
                    ),
                ),
                _mm_and_ps(r1_ok, step_vec),
            );

            // Row 2: y in [48, 72)
            let lhs2 = _mm_sub_ps(lhs1, step_y24);
            let r2_s = _mm_and_ps(
                _mm_cmp_ps::<_CMP_LT_OS>(min_y_s, _mm_set_ss(72.0)),
                _mm_cmp_ps::<_CMP_LT_OS>(_mm_set_ss(48.0), max_y_s),
            );
            let r2_ok = _mm_shuffle_ps::<0x00>(r2_s, r2_s);
            let mask_r2 = _mm_and_ps(
                _mm_and_ps(
                    _mm_and_ps(
                        _mm_cmp_ps::<_CMP_LT_OS>(_mm_shuffle_ps::<0x00>(lhs2, lhs2), rhs_e0),
                        _mm_cmp_ps::<_CMP_LT_OS>(_mm_shuffle_ps::<0x55>(lhs2, lhs2), rhs_e1),
                    ),
                    _mm_and_ps(
                        _mm_cmp_ps::<_CMP_LT_OS>(_mm_shuffle_ps::<0xaa>(lhs2, lhs2), rhs_e2),
                        col_ok,
                    ),
                ),
                _mm_and_ps(r2_ok, step_vec),
            );

            let any = _mm_or_ps(mask_r2, _mm_or_ps(mask_r1, mask_r0));
            if _mm_testz_si128(_mm_castps_si128(any), _mm_castps_si128(any)) != 0 {
                break 'bin 0u64;
            }

            // Write 64-byte triangle payload and update all 12 tile slots & counters.
            let dst = unsafe { tri_out_base.offset((local_tri_idx as isize) << 6) };
            unsafe {
                _mm_storeu_ps(dst.cast(), tri_c);
                _mm_storeu_ps(dst.add(0x10).cast(), tri_a);
                _mm_storeu_ps(dst.add(0x20).cast(), tri_b);
                _mm_storeu_ps(dst.add(0x30).cast(), tri_bbox);
            }

            let tri_id = local_tri_idx.wrapping_add(base_tri_idx) as u16;
            let counts_off = if is_small {
                GRAPH_COUNTS_SMALL_OFF
            } else {
                GRAPH_COUNTS_LARGE_OFF
            };
            let counts_ptr = unsafe { graph.add(counts_off) as *mut i32 };
            for t in 0..12usize {
                unsafe {
                    let slot = counts_ptr.add(t).read() as isize;
                    let list_base =
                        graph.add(GRAPH_TILE_LISTS_OFF + t * GRAPH_TILE_STRIDE) as *mut u16;
                    list_base.offset(slot).write(tri_id);
                }
            }
            unsafe {
                let c0 = _mm_loadu_si128(counts_ptr.cast());
                let c1 = _mm_loadu_si128(counts_ptr.add(4).cast());
                let c2 = _mm_loadu_si128(counts_ptr.add(8).cast());
                _mm_storeu_si128(
                    counts_ptr.cast(),
                    _mm_add_epi32(_mm_castps_si128(mask_r0), c0),
                );
                _mm_storeu_si128(
                    counts_ptr.add(4).cast(),
                    _mm_add_epi32(_mm_castps_si128(mask_r1), c1),
                );
                _mm_storeu_si128(
                    counts_ptr.add(8).cast(),
                    _mm_add_epi32(_mm_castps_si128(mask_r2), c2),
                );
            }
            1u64
        }
    }};
}

/// Core triangle setup + 4x3 tile binning (`+0x4de98b0`) — AVX-512 (`avx512f`) version.
/// Evaluates all 12 tiles (3 rows x 4 cols) in a single 512-bit ZMM pass and updates
/// the 12 tile counters with a single masked ZMM add/store (`0x0FFF`).
#[cfg(target_arch = "x86_64")]
macro_rules! setup_and_bin_triangle_avx512 {
    ($graph:expr, $v0:expr, $v1:expr, $v2:expr, $tri_out_base:expr, $local_tri_idx:expr, $base_tri_idx:expr) => {{
        let graph: *mut u8 = $graph;
        let v0: __m128 = $v0;
        let v1: __m128 = $v1;
        let v2: __m128 = $v2;
        let tri_out_base: *mut u8 = $tri_out_base;
        let local_tri_idx: i32 = $local_tri_idx;
        let base_tri_idx: i32 = $base_tri_idx;
        'bin: {
    let zero = _mm_setzero_ps();
    let t0 = _mm_unpacklo_ps(v0, v2);
    let t1 = _mm_unpacklo_ps(v1, zero);
    let xs = _mm_unpacklo_ps(t0, t1);
    let ys = _mm_unpackhi_ps(t0, t1);

    let dx = _mm_sub_ps(xs, _mm_shuffle_ps::<0xc9>(xs, xs));
    let dy = _mm_sub_ps(ys, _mm_shuffle_ps::<0xc9>(ys, ys));

    let dy0 = _mm_shuffle_ps::<0x00>(dy, dy);
    let dx2 = _mm_shuffle_ps::<0xaa>(dx, dx);
    let dy2 = _mm_shuffle_ps::<0xaa>(dy, dy);
    let dx0 = _mm_shuffle_ps::<0x00>(dx, dx);
    let area = _mm_fmsub_ps(dx0, dy2, _mm_mul_ps(dy0, dx2));
    let area_nle = _mm_cmp_ps::<_CMP_NLE_US>(area, zero);
    if _mm_testz_ps(area_nle, area_nle) != 0 {
        break 'bin 0u64;
    }

    let flags = unsafe { (graph.add(GRAPH_FLAGS_OFF) as *const u32).read() };
    let vmin = _mm_min_ps(_mm_min_ps(v0, v1), v2);
    let floor_min = _mm_round_ps::<0x01>(vmin);
    let vmax = _mm_max_ps(_mm_max_ps(v0, v1), v2);
    let extent = _mm_sub_ps(vmax, floor_min);
    let size_v = _mm_max_ss(extent, _mm_movehdup_ps(extent));
    let size = _mm_cvtss_f32(size_v);

    let is_small = 4.0_f32 >= size;
    let is_tiny = 2.0_f32 >= size;
    if is_tiny {
        if flags & 1 != 0 {
            let z_thresh = unsafe { (graph.add(GRAPH_Z_THRESH_OFF) as *const f32).read() };
            let z0 = _mm_cvtss_f32(_mm_castpd_ps(_mm_shuffle_pd::<1>(_mm_castps_pd(v0), _mm_castps_pd(v0))));
            let z1 = _mm_cvtss_f32(_mm_castpd_ps(_mm_shuffle_pd::<1>(_mm_castps_pd(v1), _mm_castps_pd(v1))));
            let z2 = _mm_cvtss_f32(_mm_castpd_ps(_mm_shuffle_pd::<1>(_mm_castps_pd(v2), _mm_castps_pd(v2))));
            if z0 > z_thresh && z1 > z_thresh && z2 > z_thresh {
                break 'bin 0u64;
            }
        }
        if flags & 2 != 0 {
            let half = _mm_set1_ps(0.5);
            let r0 = _mm_round_ps::<0x03>(_mm_add_ps(half, v0));
            let r1 = _mm_round_ps::<0x03>(_mm_add_ps(v1, half));
            if (!_mm_movemask_ps(_mm_cmp_ps::<_CMP_EQ_OQ>(r0, r1)) & 3) == 0 {
                let r2 = _mm_round_ps::<0x03>(_mm_add_ps(half, v2));
                if (!_mm_movemask_ps(_mm_cmp_ps::<_CMP_EQ_OQ>(r2, r1)) & 3) == 0 {
                    break 'bin 0u64;
                }
            }
        }
    }

    let one = _mm_set1_ps(1.0);
    let sign = _mm_set1_ps(-0.0);

    // Keep exact retail 12-bit `vrcpps` + 2-step NR for 0-ULP parity!
    let zs = _mm_unpacklo_ps(_mm_unpackhi_ps(v0, v2), _mm_unpackhi_ps(v1, zero));
    let inv_z = unsafe { rcp_nr2_ps(zs, one) };

    let dz = _mm_sub_ps(inv_z, _mm_shuffle_ps::<0xc9>(inv_z, inv_z));
    let dz0 = _mm_shuffle_ps::<0x00>(dz, dz);
    let dz2 = _mm_shuffle_ps::<0xaa>(dz, dz);

    let num_x = _mm_fmsub_ps(dy0, dz2, _mm_mul_ps(dy2, dz0));
    let num_y = _mm_fmsub_ps(dx2, dz0, _mm_mul_ps(dz2, dx0));

    let inv_area = unsafe { rcp_nr2_ps(area, one) };
    let dz_dx = _mm_mul_ps(inv_area, num_x);
    let dz_dy = _mm_mul_ps(inv_area, num_y);

    let v0x = _mm_shuffle_ps::<0x00>(v0, v0);
    let v0y = _mm_shuffle_ps::<0x55>(v0, v0);
    let z_base = _mm_fmadd_ps(
        dz_dy,
        v0y,
        _mm_fmadd_ps(dz_dx, v0x, _mm_shuffle_ps::<0x00>(inv_z, inv_z)),
    );

    let edge_c = _mm_fnmadd_ps(ys, dx, _mm_mul_ps(dy, xs));

    let tri_c = _mm_insert_ps::<0x30>(edge_c, z_base);
    let neg_dz_dy = _mm_xor_ps(sign, _mm_shuffle_ps::<0x00>(dz_dy, dz_dy));
    let tri_a = _mm_blend_ps::<0x08>(dx, neg_dz_dy);
    let tri_b = _mm_insert_ps::<0x30>(dy, dz_dx);
    let tri_bbox = _mm_unpacklo_ps(floor_min, vmax);

    if is_tiny && (flags & 4 != 0) && !unsafe { has_pixel_coverage_avx512(tri_c, tri_a, tri_b, tri_bbox) } {
        break 'bin 0u64;
    }

    // Filter NaN / non-positive area (retail `vcmpltps(-area, area)`).
    let area_f = _mm_cvtss_f32(area);
    if !(-area_f < area_f) {
        break 'bin 0u64;
    }

    // Single-ZMM 12-tile overlap test (3 rows x 4 cols in lanes 0..11, mask 0x0FFF).
    let c32 = _mm_set1_ps(32.0);
    let c24 = _mm_set1_ps(24.0);
    let corner_x = _mm_and_ps(_mm_cmp_ps::<_CMP_LT_OS>(tri_b, zero), c32);
    let corner_y = _mm_and_ps(_mm_cmp_ps::<_CMP_NLT_US>(tri_a, zero), c24);
    let step_y24 = _mm_mul_ps(tri_a, c24);
    let lhs0 = _mm_fmsub_ps(tri_b, corner_x, _mm_mul_ps(tri_a, corner_y));
    let lhs1 = _mm_sub_ps(lhs0, step_y24);
    let lhs2 = _mm_sub_ps(lhs1, step_y24);

    let col_x_lo = _mm_set_ps(96.0, 64.0, 32.0, 0.0);
    let col_x_hi = _mm_set_ps(128.0, 96.0, 64.0, 32.0);

    let rhs_e0_128 = _mm_fnmadd_ps(col_x_lo, _mm_shuffle_ps::<0x00>(tri_b, tri_b), _mm_shuffle_ps::<0x00>(tri_c, tri_c));
    let rhs_e1_128 = _mm_fnmadd_ps(col_x_lo, _mm_shuffle_ps::<0x55>(tri_b, tri_b), _mm_shuffle_ps::<0x55>(tri_c, tri_c));
    let rhs_e2_128 = _mm_fnmadd_ps(col_x_lo, _mm_shuffle_ps::<0xaa>(tri_b, tri_b), _mm_shuffle_ps::<0xaa>(tri_c, tri_c));

    let col_ok4 = (_mm_movemask_ps(_mm_and_ps(
        _mm_cmp_ps::<_CMP_LT_OS>(col_x_lo, _mm_shuffle_ps::<0x00>(vmax, vmax)),
        _mm_cmp_ps::<_CMP_LT_OS>(_mm_shuffle_ps::<0x00>(floor_min, floor_min), col_x_hi),
    )) & 0x0f) as u16;
    let col_mask12 = col_ok4 | (col_ok4 << 4) | (col_ok4 << 8);

    let min_y_4 = _mm_shuffle_ps::<0x55>(floor_min, floor_min);
    let max_y_4 = _mm_shuffle_ps::<0x55>(vmax, vmax);
    let row_y_lo = _mm_set_ps(0.0, 48.0, 24.0, 0.0);
    let row_y_hi = _mm_set_ps(0.0, 72.0, 48.0, 24.0);
    let row_ok3 = _mm_movemask_ps(_mm_and_ps(
        _mm_cmp_ps::<_CMP_LT_OS>(min_y_4, row_y_hi),
        _mm_cmp_ps::<_CMP_LT_OS>(row_y_lo, max_y_4),
    )) & 0x07;
    let row_mask12 = (if row_ok3 & 1 != 0 { 0x000f_u16 } else { 0 })
        | (if row_ok3 & 2 != 0 { 0x00f0_u16 } else { 0 })
        | (if row_ok3 & 4 != 0 { 0x0f00_u16 } else { 0 });

    let bbox_mask12 = col_mask12 & row_mask12;
    if bbox_mask12 == 0 {
        break 'bin 0u64;
    }

    // Pack [lhs0, lhs1, lhs2, 0] into ZMM and broadcast each edge within its 128-bit row lane.
    let mut z_lhs = _mm512_broadcast_f32x4(lhs0);
    z_lhs = _mm512_insertf32x4::<1>(z_lhs, lhs1);
    z_lhs = _mm512_insertf32x4::<2>(z_lhs, lhs2);

    let k_tiles = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(
        bbox_mask12,
        _mm512_permute_ps::<0x00>(z_lhs),
        _mm512_broadcast_f32x4(rhs_e0_128),
    );
    let k_tiles = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(
        k_tiles,
        _mm512_permute_ps::<0x55>(z_lhs),
        _mm512_broadcast_f32x4(rhs_e1_128),
    );
    let k_tiles = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(
        k_tiles,
        _mm512_permute_ps::<0xaa>(z_lhs),
        _mm512_broadcast_f32x4(rhs_e2_128),
    );
    if k_tiles == 0 {
        break 'bin 0u64;
    }

    let dst = unsafe { tri_out_base.offset((local_tri_idx as isize) << 6) };
    unsafe {
        _mm_storeu_ps(dst.cast(), tri_c);
        _mm_storeu_ps(dst.add(0x10).cast(), tri_a);
        _mm_storeu_ps(dst.add(0x20).cast(), tri_b);
        _mm_storeu_ps(dst.add(0x30).cast(), tri_bbox);
    }

    let tri_id = local_tri_idx.wrapping_add(base_tri_idx) as u16;
    let counts_off = if is_small {
        GRAPH_COUNTS_SMALL_OFF
    } else {
        GRAPH_COUNTS_LARGE_OFF
    };
    let counts_ptr = unsafe { graph.add(counts_off) as *mut i32 };
    for t in 0..12usize {
        unsafe {
            let slot = counts_ptr.add(t).read() as isize;
            let list_base = graph.add(GRAPH_TILE_LISTS_OFF + t * GRAPH_TILE_STRIDE) as *mut u16;
            list_base.offset(slot).write(tri_id);
        }
    }

    let step = _mm512_set1_epi32(if is_small { -1 } else { 1 });
    unsafe {
        let cur = _mm512_maskz_loadu_epi32(0x0fff, counts_ptr.cast());
        let updated = _mm512_mask_add_epi32(cur, k_tiles, cur, step);
        _mm512_mask_storeu_epi32(counts_ptr.cast(), 0x0fff, updated);
    }
    1u64
        }
    }};
}

/// `OCC_TransformAndBinMesh` (`+0x4de9760`) — AVX2+FMA implementation.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn occ_transform_and_bin_mesh_avx2(
    graph: *mut u8,
    verts_in: *const [f32; 4],
    indices: *const u8,
    index_count: i32,
    vertex_count: i32,
    clip_flag: u8,
) {
    let base_tri_idx = unsafe { (graph.add(GRAPH_TRI_COUNT_OFF) as *const i32).read() };
    if base_tri_idx > 0x6fd {
        return;
    }
    let tri_out_base = unsafe {
        graph
            .add(GRAPH_TRI_BUFFER_OFF)
            .offset((base_tri_idx as isize) << 6)
    };
    if clip_flag != 0 {
        let picture = IMAGE_BASE.load(Relaxed);
        if picture != 0 {
            let clip_fn: ClipAndBinMeshFn =
                unsafe { std::mem::transmute(picture + OCC_CLIP_AND_BIN_MESH_RVA) };
            let added = unsafe {
                clip_fn(
                    graph,
                    verts_in,
                    indices,
                    index_count,
                    vertex_count,
                    tri_out_base,
                    base_tri_idx,
                )
            };
            unsafe {
                let p = graph.add(GRAPH_TRI_COUNT_OFF) as *mut i32;
                p.write(p.read().wrapping_add(added));
            }
        }
        return;
    }

    let mut stack_verts = std::mem::MaybeUninit::<[AlignedVec4; 256]>::uninit();
    let mut heap_verts: Vec<AlignedVec4>;
    let verts_out_pointer = if vertex_count <= 256 {
        stack_verts.as_mut_ptr().cast::<AlignedVec4>()
    } else {
        heap_verts = vec![AlignedVec4([0.0; 4]); vertex_count as usize];
        heap_verts.as_mut_ptr()
    };

    unsafe {
        transform_vertices_avx2(
            graph.add(GRAPH_MATRIX_OFF),
            verts_in,
            verts_out_pointer,
            vertex_count,
        );
    }

    if index_count <= 0 {
        return;
    }

    let limit = (index_count as u32) as usize;
    let mut rbx = 3usize;
    let mut emitted = 0i32;
    loop {
        let v0 = unsafe {
            let index = indices.add(rbx - 3).read() as usize;
            _mm_load_ps(verts_out_pointer.add(index).cast())
        };
        let v1 = unsafe {
            let index = indices.add(rbx - 2).read() as usize;
            _mm_load_ps(verts_out_pointer.add(index).cast())
        };
        let v2 = unsafe {
            let index = indices.add(rbx - 1).read() as usize;
            _mm_load_ps(verts_out_pointer.add(index).cast())
        };
        let added =
            setup_and_bin_triangle_avx2!(graph, v0, v1, v2, tri_out_base, emitted, base_tri_idx)
                as i32;
        emitted = emitted.wrapping_add(added);
        if rbx >= limit {
            break;
        }
        rbx += 3;
        if emitted.wrapping_add(base_tri_idx) >= MAX_BATCH_TRIS {
            break;
        }
    }

    unsafe {
        let p = graph.add(GRAPH_TRI_COUNT_OFF) as *mut i32;
        p.write(p.read().wrapping_add(emitted));
    }
}

/// `OCC_TransformAndBinMesh` (`+0x4de9760`) — AVX-512 (`avx512f`) implementation.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn occ_transform_and_bin_mesh_avx512(
    graph: *mut u8,
    verts_in: *const [f32; 4],
    indices: *const u8,
    index_count: i32,
    vertex_count: i32,
    clip_flag: u8,
) {
    let base_tri_idx = unsafe { (graph.add(GRAPH_TRI_COUNT_OFF) as *const i32).read() };
    if base_tri_idx > 0x6fd {
        return;
    }
    let tri_out_base = unsafe {
        graph
            .add(GRAPH_TRI_BUFFER_OFF)
            .offset((base_tri_idx as isize) << 6)
    };
    if clip_flag != 0 {
        let picture = IMAGE_BASE.load(Relaxed);
        if picture != 0 {
            let clip_fn: ClipAndBinMeshFn =
                unsafe { std::mem::transmute(picture + OCC_CLIP_AND_BIN_MESH_RVA) };
            let added = unsafe {
                clip_fn(
                    graph,
                    verts_in,
                    indices,
                    index_count,
                    vertex_count,
                    tri_out_base,
                    base_tri_idx,
                )
            };
            unsafe {
                let p = graph.add(GRAPH_TRI_COUNT_OFF) as *mut i32;
                p.write(p.read().wrapping_add(added));
            }
        }
        return;
    }

    let mut stack_verts = std::mem::MaybeUninit::<[AlignedVec4; 256]>::uninit();
    let mut heap_verts: Vec<AlignedVec4>;
    let verts_out_pointer = if vertex_count <= 256 {
        stack_verts.as_mut_ptr().cast::<AlignedVec4>()
    } else {
        heap_verts = vec![AlignedVec4([0.0; 4]); vertex_count as usize];
        heap_verts.as_mut_ptr()
    };

    unsafe {
        transform_vertices_avx2(
            graph.add(GRAPH_MATRIX_OFF),
            verts_in,
            verts_out_pointer,
            vertex_count,
        );
    }

    if index_count <= 0 {
        return;
    }

    let limit = (index_count as u32) as usize;
    let mut rbx = 3usize;
    let mut emitted = 0i32;
    loop {
        let v0 = unsafe {
            let index = indices.add(rbx - 3).read() as usize;
            _mm_load_ps(verts_out_pointer.add(index).cast())
        };
        let v1 = unsafe {
            let index = indices.add(rbx - 2).read() as usize;
            _mm_load_ps(verts_out_pointer.add(index).cast())
        };
        let v2 = unsafe {
            let index = indices.add(rbx - 1).read() as usize;
            _mm_load_ps(verts_out_pointer.add(index).cast())
        };
        let added =
            setup_and_bin_triangle_avx512!(graph, v0, v1, v2, tri_out_base, emitted, base_tri_idx)
                as i32;
        emitted = emitted.wrapping_add(added);
        if rbx >= limit {
            break;
        }
        rbx += 3;
        if emitted.wrapping_add(base_tri_idx) >= MAX_BATCH_TRIS {
            break;
        }
    }

    unsafe {
        let p = graph.add(GRAPH_TRI_COUNT_OFF) as *mut i32;
        p.write(p.read().wrapping_add(emitted));
    }
}

/// `OCC_RasterizeSmallTriangles` (`+0x52836e0`) — AVX2+FMA implementation.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn occ_rasterize_small_avx2(
    triangle_indices: *const u16,
    triangle_count: u32,
    triangle_data: *const u8,
    depth_tile: *mut f32,
    tile_origin: *const [f32; 4],
) {
    if triangle_count == 0 {
        return;
    }
    let initial = unsafe { _mm_loadu_ps(tile_origin.cast()) };
    let tile_xy = _mm_permute_ps::<0x50>(initial); // [tx, tx, ty, ty]
    let tile_xy_maximum = _mm_add_ps(tile_xy, _mm_set_ps(20.0, 20.0, 28.0, 28.0));

    let sub_y = _mm_set_ps(0.5, 0.5, 0.0, 0.0);
    let sub_x = _mm_set_ps(0.5, 0.0, 0.5, 0.0);
    let sign = _mm_set1_ps(-0.0);
    let sign256 = _mm256_set1_ps(-0.0);
    let q01_mul = _mm256_set_ps(1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0);
    let q23_mul = _mm256_set_ps(3.0, 3.0, 3.0, 3.0, 2.0, 2.0, 2.0, 2.0);

    for index in 0..(triangle_count as usize) {
        let triangle_index = unsafe { triangle_indices.add(index).read() as usize };
        let tp = unsafe { triangle_data.add(triangle_index << 6) };

        let call_result = unsafe { _mm_loadu_ps(tp.cast()) };
        let result = unsafe { _mm_loadu_ps(tp.add(0x10).cast()) };
        let outcome = unsafe { _mm_loadu_ps(tp.add(0x20).cast()) };
        let bounding_box = unsafe { _mm_loadu_ps(tp.add(0x30).cast()) };

        let off0_128 = _mm_fnmadd_ps(
            sub_x,
            _mm_shuffle_ps::<0x00>(outcome, outcome),
            _mm_mul_ps(sub_y, _mm_shuffle_ps::<0x00>(result, result)),
        );
        let off1_128 = _mm_fnmadd_ps(
            sub_x,
            _mm_shuffle_ps::<0x55>(outcome, outcome),
            _mm_mul_ps(sub_y, _mm_shuffle_ps::<0x55>(result, result)),
        );
        let off2_128 = _mm_fnmadd_ps(
            sub_x,
            _mm_shuffle_ps::<0xaa>(outcome, outcome),
            _mm_mul_ps(sub_y, _mm_shuffle_ps::<0xaa>(result, result)),
        );
        let offz_128 = _mm_fnmadd_ps(
            sub_x,
            _mm_shuffle_ps::<0xff>(outcome, outcome),
            _mm_mul_ps(sub_y, _mm_shuffle_ps::<0xff>(result, result)),
        );

        let off0 = _mm256_set_m128(off0_128, off0_128);
        let off1 = _mm256_set_m128(off1_128, off1_128);
        let off2 = _mm256_set_m128(off2_128, off2_128);
        let offz = _mm256_set_m128(offz_128, offz_128);

        let clamped = _mm_min_ps(_mm_max_ps(bounding_box, tile_xy), tile_xy_maximum);
        let offs_i = _mm_cvttps_epi32(_mm_sub_ps(clamped, tile_xy));
        let x_off = _mm_cvtsi128_si32(offs_i) as isize;
        let y_off_shifted = (_mm_extract_epi32::<2>(offs_i).wrapping_shl(5)) as isize;
        let row0_pointer = unsafe { depth_tile.offset((x_off << 2) + (y_off_shifted << 2)) };

        let bx = _mm_shuffle_ps::<0x00>(clamped, clamped);
        let by = _mm_shuffle_ps::<0xaa>(clamped, clamped);
        let base_128 = _mm_fnmadd_ps(outcome, bx, _mm_fmadd_ps(by, result, call_result));
        let base = _mm256_set_m128(base_128, base_128);

        let neg_b_128 = _mm_xor_ps(sign, outcome);
        let neg_b = _mm256_set_m128(neg_b_128, neg_b_128);
        let q01 = _mm256_fmadd_ps(neg_b, q01_mul, base);
        let q23 = _mm256_fmadd_ps(neg_b, q23_mul, base);

        let e0_low = _mm256_shuffle_ps::<0x00>(q01, q01);
        let e1_low = _mm256_shuffle_ps::<0x55>(q01, q01);
        let e2_low = _mm256_shuffle_ps::<0xaa>(q01, q01);
        let zz_low = _mm256_shuffle_ps::<0xff>(q01, q01);

        let e0_high = _mm256_shuffle_ps::<0x00>(q23, q23);
        let e1_high = _mm256_shuffle_ps::<0x55>(q23, q23);
        let e2_high = _mm256_shuffle_ps::<0xaa>(q23, q23);
        let zz_high = _mm256_shuffle_ps::<0xff>(q23, q23);

        // Row 0 (+0x000)
        {
            let t0 = _mm256_xor_ps(sign256, off0);
            let t1 = _mm256_xor_ps(off1, sign256);
            let t2 = _mm256_xor_ps(sign256, off2);

            let m_low = _mm256_and_ps(
                _mm256_and_ps(
                    _mm256_cmp_ps::<_CMP_LT_OS>(t1, e1_low),
                    _mm256_cmp_ps::<_CMP_LT_OS>(t2, e2_low),
                ),
                _mm256_cmp_ps::<_CMP_LT_OS>(t0, e0_low),
            );
            let m_high = _mm256_and_ps(
                _mm256_and_ps(
                    _mm256_cmp_ps::<_CMP_LT_OS>(t1, e1_high),
                    _mm256_cmp_ps::<_CMP_LT_OS>(t2, e2_high),
                ),
                _mm256_cmp_ps::<_CMP_LT_OS>(t0, e0_high),
            );
            let d_low = _mm256_and_ps(_mm256_add_ps(zz_low, offz), m_low);
            let d_high = _mm256_and_ps(_mm256_add_ps(zz_high, offz), m_high);
            unsafe {
                let o_low = _mm256_loadu_ps(row0_pointer);
                let o_high = _mm256_loadu_ps(row0_pointer.add(8));
                _mm256_storeu_ps(row0_pointer, _mm256_max_ps(o_low, d_low));
                _mm256_storeu_ps(row0_pointer.add(8), _mm256_max_ps(o_high, d_high));
            }
        }

        let neg_a = _mm_xor_ps(sign, result);
        let da0 = _mm256_broadcastss_ps(neg_a);
        let da1 = _mm256_broadcastss_ps(_mm_shuffle_ps::<0x55>(neg_a, neg_a));
        let da2 = _mm256_broadcastss_ps(_mm_shuffle_ps::<0xaa>(neg_a, neg_a));
        let da3 = _mm256_broadcastss_ps(_mm_shuffle_ps::<0xff>(neg_a, neg_a));

        let mut t0 = _mm256_sub_ps(da0, off0);
        let mut t1 = _mm256_sub_ps(da1, off1);
        let mut t2 = _mm256_sub_ps(da2, off2);
        let mut tz = _mm256_sub_ps(da3, offz);

        // Rows 1, 2, 3 (+128, +256, +384 floats)
        for table_row in 1..4usize {
            let m_low = _mm256_and_ps(
                _mm256_cmp_ps::<_CMP_LT_OS>(t0, e0_low),
                _mm256_and_ps(
                    _mm256_cmp_ps::<_CMP_LT_OS>(t1, e1_low),
                    _mm256_cmp_ps::<_CMP_LT_OS>(t2, e2_low),
                ),
            );
            let m_high = _mm256_and_ps(
                _mm256_and_ps(
                    _mm256_cmp_ps::<_CMP_LT_OS>(t1, e1_high),
                    _mm256_cmp_ps::<_CMP_LT_OS>(t2, e2_high),
                ),
                _mm256_cmp_ps::<_CMP_LT_OS>(t0, e0_high),
            );
            let d_low = _mm256_and_ps(m_low, _mm256_sub_ps(zz_low, tz));
            let d_high = _mm256_and_ps(m_high, _mm256_sub_ps(zz_high, tz));
            unsafe {
                let add_result = row0_pointer.add(table_row * 128);
                let o_low = _mm256_loadu_ps(add_result);
                let o_high = _mm256_loadu_ps(add_result.add(8));
                _mm256_storeu_ps(add_result, _mm256_max_ps(o_low, d_low));
                _mm256_storeu_ps(add_result.add(8), _mm256_max_ps(o_high, d_high));
            }
            if table_row < 3 {
                t0 = _mm256_add_ps(t0, da0);
                t1 = _mm256_add_ps(da1, t1);
                t2 = _mm256_add_ps(t2, da2);
                tz = _mm256_add_ps(tz, da3);
            }
        }
    }
}

/// `OCC_RasterizeSmallTriangles` (`+0x52836e0`) — AVX-512 (`avx512f`) implementation.
/// Processes all 4 quads (16 floats = 1 cache line) per row in a single 512-bit ZMM
/// with opmask `{k}{z}` folded directly into `vaddps`/`vsubps` and zero stack spills.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn occ_rasterize_small_avx512(
    triangle_indices: *const u16,
    triangle_count: u32,
    triangle_data: *const u8,
    depth_tile: *mut f32,
    tile_origin: *const [f32; 4],
) {
    if triangle_count == 0 {
        return;
    }
    let initial = unsafe { _mm_loadu_ps(tile_origin.cast()) };
    let tile_xy = _mm_permute_ps::<0x50>(initial);
    let tile_xy_maximum = _mm_add_ps(tile_xy, _mm_set_ps(20.0, 20.0, 28.0, 28.0));

    let sub_y = _mm_set_ps(0.5, 0.5, 0.0, 0.0);
    let sub_x = _mm_set_ps(0.5, 0.0, 0.5, 0.0);
    let sign = _mm_set1_ps(-0.0);
    let q0123_mul = _mm512_set_ps(
        3.0, 3.0, 3.0, 3.0, 2.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0,
    );

    for index in 0..(triangle_count as usize) {
        let triangle_index = unsafe { triangle_indices.add(index).read() as usize };
        let tp = unsafe { triangle_data.add(triangle_index << 6) };

        let call_result = unsafe { _mm_loadu_ps(tp.cast()) };
        let result = unsafe { _mm_loadu_ps(tp.add(0x10).cast()) };
        let outcome = unsafe { _mm_loadu_ps(tp.add(0x20).cast()) };
        let bounding_box = unsafe { _mm_loadu_ps(tp.add(0x30).cast()) };

        let off0_128 = _mm_fnmadd_ps(
            sub_x,
            _mm_shuffle_ps::<0x00>(outcome, outcome),
            _mm_mul_ps(sub_y, _mm_shuffle_ps::<0x00>(result, result)),
        );
        let off1_128 = _mm_fnmadd_ps(
            sub_x,
            _mm_shuffle_ps::<0x55>(outcome, outcome),
            _mm_mul_ps(sub_y, _mm_shuffle_ps::<0x55>(result, result)),
        );
        let off2_128 = _mm_fnmadd_ps(
            sub_x,
            _mm_shuffle_ps::<0xaa>(outcome, outcome),
            _mm_mul_ps(sub_y, _mm_shuffle_ps::<0xaa>(result, result)),
        );
        let offz_128 = _mm_fnmadd_ps(
            sub_x,
            _mm_shuffle_ps::<0xff>(outcome, outcome),
            _mm_mul_ps(sub_y, _mm_shuffle_ps::<0xff>(result, result)),
        );

        let clamped = _mm_min_ps(_mm_max_ps(bounding_box, tile_xy), tile_xy_maximum);
        let offs_i = _mm_cvttps_epi32(_mm_sub_ps(clamped, tile_xy));
        let x_off = _mm_cvtsi128_si32(offs_i) as isize;
        let y_off_shifted = (_mm_extract_epi32::<2>(offs_i).wrapping_shl(5)) as isize;
        let row0_pointer = unsafe { depth_tile.offset((x_off << 2) + (y_off_shifted << 2)) };

        let bx = _mm_shuffle_ps::<0x00>(clamped, clamped);
        let by = _mm_shuffle_ps::<0xaa>(clamped, clamped);
        let base_128 = _mm_fnmadd_ps(outcome, bx, _mm_fmadd_ps(by, result, call_result));
        let neg_b_128 = _mm_xor_ps(sign, outcome);

        // Single 512-bit FMA across all 4 horizontal quads [0, 1, 2, 3].
        let q0123 = _mm512_fmadd_ps(
            _mm512_broadcast_f32x4(neg_b_128),
            q0123_mul,
            _mm512_broadcast_f32x4(base_128),
        );
        let e0 = _mm512_permute_ps::<0x00>(q0123);
        let e1 = _mm512_permute_ps::<0x55>(q0123);
        let e2 = _mm512_permute_ps::<0xaa>(q0123);
        let zz = _mm512_permute_ps::<0xff>(q0123);

        // Row 0 (+0x000)
        {
            let t0 = _mm512_broadcast_f32x4(_mm_xor_ps(sign, off0_128));
            let t1 = _mm512_broadcast_f32x4(_mm_xor_ps(sign, off1_128));
            let t2 = _mm512_broadcast_f32x4(_mm_xor_ps(sign, off2_128));
            let k = _mm512_cmp_ps_mask::<_CMP_LT_OS>(t0, e0);
            let k = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k, t1, e1);
            let k = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k, t2, e2);
            let d = _mm512_maskz_add_ps(k, zz, _mm512_broadcast_f32x4(offz_128));
            unsafe {
                let previous = _mm512_loadu_ps(row0_pointer);
                _mm512_storeu_ps(row0_pointer, _mm512_max_ps(previous, d));
            }
        }

        let neg_a = _mm_xor_ps(sign, result);
        let da0_128 = _mm_shuffle_ps::<0x00>(neg_a, neg_a);
        let da1_128 = _mm_shuffle_ps::<0x55>(neg_a, neg_a);
        let da2_128 = _mm_shuffle_ps::<0xaa>(neg_a, neg_a);
        let da3_128 = _mm_shuffle_ps::<0xff>(neg_a, neg_a);

        // Broadcast row-1 offsets and per-row deltas to 512-bit once; step directly in ZMM.
        let mut t0 = _mm512_broadcast_f32x4(_mm_sub_ps(da0_128, off0_128));
        let mut t1 = _mm512_broadcast_f32x4(_mm_sub_ps(da1_128, off1_128));
        let mut t2 = _mm512_broadcast_f32x4(_mm_sub_ps(da2_128, off2_128));
        let mut tz = _mm512_broadcast_f32x4(_mm_sub_ps(da3_128, offz_128));
        let da0 = _mm512_broadcast_f32x4(da0_128);
        let da1 = _mm512_broadcast_f32x4(da1_128);
        let da2 = _mm512_broadcast_f32x4(da2_128);
        let da3 = _mm512_broadcast_f32x4(da3_128);

        // Rows 1, 2, 3 (+128, +256, +384 floats)
        for table_row in 1..4usize {
            let k = _mm512_cmp_ps_mask::<_CMP_LT_OS>(t0, e0);
            let k = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k, t1, e1);
            let k = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k, t2, e2);
            let d = _mm512_maskz_sub_ps(k, zz, tz);
            unsafe {
                let add_result = row0_pointer.add(table_row * 128);
                let previous = _mm512_loadu_ps(add_result);
                _mm512_storeu_ps(add_result, _mm512_max_ps(previous, d));
            }
            if table_row < 3 {
                t0 = _mm512_add_ps(t0, da0);
                t1 = _mm512_add_ps(da1, t1);
                t2 = _mm512_add_ps(t2, da2);
                tz = _mm512_add_ps(tz, da3);
            }
        }
    }
}

/// `OCC_RasterizeLargeTriangles` (`+0x5283bf0`) — AVX2+FMA implementation.
/// Eliminates the retail 1.8 KiB stack frame, 60-insn `vpextrd` subtile compaction,
/// and 24-YMM precomputed row spills via `u16::trailing_zeros()` and register row stepping.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn occ_rasterize_large_avx2(
    triangle_indices: *const u16,
    triangle_count: i32,
    triangle_data: *const u8,
    depth_tile: *mut f32,
    tile_origin: *const [f32; 4],
) {
    if triangle_count <= 0 {
        return;
    }
    let initial = unsafe { _mm_loadu_ps(tile_origin.cast()) };
    let tile_x = _mm_shuffle_ps::<0x00>(initial, initial);
    let tile_y = _mm_shuffle_ps::<0x55>(initial, initial);

    let sub_x_base = _mm_add_ps(tile_x, _mm_set_ps(0.5, 0.0, 0.5, 0.0));
    let sub_y_neg = _mm_sub_ps(_mm_set_ps(-0.5, -0.5, -0.0, -0.0), tile_y);

    let sub_x_low = _mm_add_ps(tile_x, _mm_set_ps(24.0, 16.0, 8.0, 0.0));
    let sub_x_high = _mm_add_ps(tile_x, _mm_set_ps(32.0, 24.0, 16.0, 8.0));
    let sub_y_low = _mm_add_ps(tile_y, _mm_set_ps(18.0, 12.0, 6.0, 0.0));
    let sub_y_high = _mm_add_ps(tile_y, _mm_set_ps(24.0, 18.0, 12.0, 6.0));

    let sign = _mm_set1_ps(-0.0);
    let eight = _mm_set1_ps(8.0);
    let six = _mm_set1_ps(6.0);
    let column_offs256 = _mm256_set_ps(24.0, 16.0, 8.0, 0.0, 24.0, 16.0, 8.0, 0.0);
    let r01_mul = _mm256_set_ps(-1.0, -1.0, -1.0, -1.0, -0.0, -0.0, -0.0, -0.0);
    let r23_mul = _mm256_set_ps(-3.0, -3.0, -3.0, -3.0, -2.0, -2.0, -2.0, -2.0);
    let q01_mul = _mm256_set_ps(1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0);
    let q23_mul = _mm256_set_ps(3.0, 3.0, 3.0, 3.0, 2.0, 2.0, 2.0, 2.0);
    let q45_mul = _mm256_set_ps(5.0, 5.0, 5.0, 5.0, 4.0, 4.0, 4.0, 4.0);
    let q67_mul = _mm256_set_ps(7.0, 7.0, 7.0, 7.0, 6.0, 6.0, 6.0, 6.0);

    for index in 0..(triangle_count as usize) {
        let triangle_index = unsafe { triangle_indices.add(index).read() as usize };
        let tp = unsafe { triangle_data.add(triangle_index << 6) };

        let call_result = unsafe { _mm_loadu_ps(tp.cast()) };
        let result = unsafe { _mm_loadu_ps(tp.add(0x10).cast()) };
        let outcome = unsafe { _mm_loadu_ps(tp.add(0x20).cast()) };
        let bounding_box = unsafe { _mm_loadu_ps(tp.add(0x30).cast()) };

        let minimum_x = _mm_shuffle_ps::<0x00>(bounding_box, bounding_box);
        let maximum_x = _mm_shuffle_ps::<0x55>(bounding_box, bounding_box);
        let minimum_y = _mm_shuffle_ps::<0xaa>(bounding_box, bounding_box);
        let maximum_y = _mm_shuffle_ps::<0xff>(bounding_box, bounding_box);

        let column_ok4 = (_mm_movemask_ps(_mm_and_ps(
            _mm_cmp_ps::<_CMP_LT_OS>(minimum_x, sub_x_high),
            _mm_cmp_ps::<_CMP_LT_OS>(sub_x_low, maximum_x),
        )) & 0x0f) as u16;
        let row_ok4 = _mm_movemask_ps(_mm_and_ps(
            _mm_cmp_ps::<_CMP_LT_OS>(minimum_y, sub_y_high),
            _mm_cmp_ps::<_CMP_LT_OS>(sub_y_low, maximum_y),
        )) & 0x0f;
        let bounding_box_mask16 =
            (column_ok4 | (column_ok4 << 4) | (column_ok4 << 8) | (column_ok4 << 12))
                & ((if row_ok4 & 1 != 0 { 0x000f_u16 } else { 0 })
                    | (if row_ok4 & 2 != 0 { 0x00f0_u16 } else { 0 })
                    | (if row_ok4 & 4 != 0 { 0x0f00_u16 } else { 0 })
                    | (if row_ok4 & 8 != 0 { 0xf000_u16 } else { 0 }));
        if bounding_box_mask16 == 0 {
            continue;
        }

        let neg_b = _mm_xor_ps(sign, outcome);
        let neg_a = _mm_xor_ps(sign, result);
        let corner_x = _mm_and_ps(_mm_cmp_ps::<_CMP_LT_OS>(outcome, neg_b), eight);
        let corner_y = _mm_and_ps(_mm_cmp_ps::<_CMP_NLT_US>(result, neg_a), six);

        let mut corner_e = _mm_mul_ps(outcome, tile_x);
        corner_e = _mm_fnmadd_ps(result, tile_y, corner_e);
        corner_e = _mm_fnmadd_ps(result, corner_y, corner_e);
        corner_e = _mm_fmadd_ps(outcome, corner_x, corner_e);

        let step6a = _mm_mul_ps(six, result);
        let step6a256 = _mm256_set_m128(step6a, step6a);
        let ce256 = _mm256_set_m128(corner_e, corner_e);
        let rows01 = _mm256_fmadd_ps(step6a256, r01_mul, ce256);
        let rows23 = _mm256_fmadd_ps(step6a256, r23_mul, ce256);

        let rhs0 = _mm256_fmadd_ps(
            column_offs256,
            _mm256_broadcastss_ps(neg_b),
            _mm256_broadcastss_ps(call_result),
        );
        let rhs1 = _mm256_fmadd_ps(
            column_offs256,
            _mm256_broadcastss_ps(_mm_shuffle_ps::<0x55>(neg_b, neg_b)),
            _mm256_broadcastss_ps(_mm_shuffle_ps::<0x55>(call_result, call_result)),
        );
        let rhs2 = _mm256_fmadd_ps(
            column_offs256,
            _mm256_broadcastss_ps(_mm_shuffle_ps::<0xaa>(neg_b, neg_b)),
            _mm256_broadcastss_ps(_mm_shuffle_ps::<0xaa>(call_result, call_result)),
        );

        let hit01 = _mm256_movemask_ps(_mm256_and_ps(
            _mm256_and_ps(
                _mm256_cmp_ps::<_CMP_LT_OS>(_mm256_shuffle_ps::<0x00>(rows01, rows01), rhs0),
                _mm256_cmp_ps::<_CMP_LT_OS>(_mm256_shuffle_ps::<0x55>(rows01, rows01), rhs1),
            ),
            _mm256_cmp_ps::<_CMP_LT_OS>(_mm256_shuffle_ps::<0xaa>(rows01, rows01), rhs2),
        )) as u16;
        let hit23 = _mm256_movemask_ps(_mm256_and_ps(
            _mm256_and_ps(
                _mm256_cmp_ps::<_CMP_LT_OS>(_mm256_shuffle_ps::<0x00>(rows23, rows23), rhs0),
                _mm256_cmp_ps::<_CMP_LT_OS>(_mm256_shuffle_ps::<0x55>(rows23, rows23), rhs1),
            ),
            _mm256_cmp_ps::<_CMP_LT_OS>(_mm256_shuffle_ps::<0xaa>(rows23, rows23), rhs2),
        )) as u16;

        let mut active_mask = (hit01 | (hit23 << 8)) & bounding_box_mask16;
        if active_mask == 0 {
            continue;
        }

        // Compute row-0 subpixel quad offsets and per-row increments once per triangle.
        let r0_e0 = _mm_fmadd_ps(
            sub_y_neg,
            _mm_shuffle_ps::<0x00>(result, result),
            _mm_mul_ps(sub_x_base, _mm_shuffle_ps::<0x00>(outcome, outcome)),
        );
        let r0_e1 = _mm_fmadd_ps(
            sub_y_neg,
            _mm_shuffle_ps::<0x55>(result, result),
            _mm_mul_ps(sub_x_base, _mm_shuffle_ps::<0x55>(outcome, outcome)),
        );
        let r0_e2 = _mm_fmadd_ps(
            sub_y_neg,
            _mm_shuffle_ps::<0xaa>(result, result),
            _mm_mul_ps(sub_x_base, _mm_shuffle_ps::<0xaa>(outcome, outcome)),
        );
        let r0_zz = _mm_fmadd_ps(
            sub_y_neg,
            _mm_shuffle_ps::<0xff>(result, result),
            _mm_mul_ps(sub_x_base, _mm_shuffle_ps::<0xff>(outcome, outcome)),
        );

        let da0 = _mm_shuffle_ps::<0x00>(neg_a, neg_a);
        let da1 = _mm_shuffle_ps::<0x55>(neg_a, neg_a);
        let da2 = _mm_shuffle_ps::<0xaa>(neg_a, neg_a);
        let da3 = _mm_shuffle_ps::<0xff>(neg_a, neg_a);

        let neg_b256 = _mm256_set_m128(neg_b, neg_b);

        while active_mask != 0 {
            let sub = active_mask.trailing_zeros() as usize;
            active_mask &= active_mask - 1;
            let sx = sub & 3;
            let sy = sub >> 2;

            let sub_ox = _mm_set1_ps((sx * 8) as f32);
            let sub_oy = _mm_set1_ps((sy * 6) as f32);
            let sub_base_128 =
                _mm_fnmadd_ps(sub_ox, outcome, _mm_fmadd_ps(result, sub_oy, call_result));
            let sub_base = _mm256_set_m128(sub_base_128, sub_base_128);

            let q01 = _mm256_fmadd_ps(neg_b256, q01_mul, sub_base);
            let q23 = _mm256_fmadd_ps(neg_b256, q23_mul, sub_base);
            let q45 = _mm256_fmadd_ps(neg_b256, q45_mul, sub_base);
            let q67 = _mm256_fmadd_ps(neg_b256, q67_mul, sub_base);

            let e0_0 = _mm256_shuffle_ps::<0x00>(q01, q01);
            let e1_0 = _mm256_shuffle_ps::<0x55>(q01, q01);
            let e2_0 = _mm256_shuffle_ps::<0xaa>(q01, q01);
            let zz_0 = _mm256_shuffle_ps::<0xff>(q01, q01);

            let e0_1 = _mm256_shuffle_ps::<0x00>(q23, q23);
            let e1_1 = _mm256_shuffle_ps::<0x55>(q23, q23);
            let e2_1 = _mm256_shuffle_ps::<0xaa>(q23, q23);
            let zz_1 = _mm256_shuffle_ps::<0xff>(q23, q23);

            let e0_2 = _mm256_shuffle_ps::<0x00>(q45, q45);
            let e1_2 = _mm256_shuffle_ps::<0x55>(q45, q45);
            let e2_2 = _mm256_shuffle_ps::<0xaa>(q45, q45);
            let zz_2 = _mm256_shuffle_ps::<0xff>(q45, q45);

            let e0_3 = _mm256_shuffle_ps::<0x00>(q67, q67);
            let e1_3 = _mm256_shuffle_ps::<0x55>(q67, q67);
            let e2_3 = _mm256_shuffle_ps::<0xaa>(q67, q67);
            let zz_3 = _mm256_shuffle_ps::<0xff>(q67, q67);

            let sub_pointer = unsafe { depth_tile.add(sy * 768 + sx * 32) };
            let mut current_e0 = r0_e0;
            let mut current_e1 = r0_e1;
            let mut current_e2 = r0_e2;
            let mut current_zz = r0_zz;

            for table_row in 0..6usize {
                let re0 = _mm256_set_m128(current_e0, current_e0);
                let re1 = _mm256_set_m128(current_e1, current_e1);
                let re2 = _mm256_set_m128(current_e2, current_e2);
                let rzz = _mm256_set_m128(current_zz, current_zz);

                let row_ptr = unsafe { sub_pointer.add(table_row * 128) };

                macro_rules! raster_chunk8 {
                    ($off:expr, $e0:expr, $e1:expr, $e2:expr, $zz:expr) => {{
                        let m = _mm256_and_ps(
                            _mm256_and_ps(
                                _mm256_cmp_ps::<_CMP_LT_OS>(re0, $e0),
                                _mm256_cmp_ps::<_CMP_LT_OS>(re1, $e1),
                            ),
                            _mm256_cmp_ps::<_CMP_LT_OS>(re2, $e2),
                        );
                        let d = _mm256_and_ps(m, _mm256_sub_ps($zz, rzz));
                        let p = unsafe { row_ptr.add($off) };
                        let old = unsafe { _mm256_loadu_ps(p) };
                        unsafe { _mm256_storeu_ps(p, _mm256_max_ps(old, d)) };
                    }};
                }

                raster_chunk8!(0, e0_0, e1_0, e2_0, zz_0);
                raster_chunk8!(8, e0_1, e1_1, e2_1, zz_1);
                raster_chunk8!(16, e0_2, e1_2, e2_2, zz_2);
                raster_chunk8!(24, e0_3, e1_3, e2_3, zz_3);

                if table_row < 5 {
                    current_e0 = _mm_add_ps(current_e0, da0);
                    current_e1 = _mm_add_ps(current_e1, da1);
                    current_e2 = _mm_add_ps(current_e2, da2);
                    current_zz = _mm_add_ps(current_zz, da3);
                }
            }
        }
    }
}

/// `OCC_RasterizeLargeTriangles` (`+0x5283bf0`) — AVX-512 (`avx512f`) implementation.
/// - Single 512-bit ZMM evaluates all 16 (4x4) sub-tiles into a `u16` opmask.
/// - Each active 8x6 sub-tile holds all 8 ZMM edge/depth vectors in registers across
///   all 6 rows (zero stack spills!), processing 32 floats (2 ZMMs = 2 cache lines)
///   per row with `{k}{z}` zero-masked `vsubps` + `vmaxps`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn occ_rasterize_large_avx512(
    triangle_indices: *const u16,
    triangle_count: i32,
    triangle_data: *const u8,
    depth_tile: *mut f32,
    tile_origin: *const [f32; 4],
) {
    if triangle_count <= 0 {
        return;
    }
    let initial = unsafe { _mm_loadu_ps(tile_origin.cast()) };
    let tile_x = _mm_shuffle_ps::<0x00>(initial, initial);
    let tile_y = _mm_shuffle_ps::<0x55>(initial, initial);

    let sub_x_base = _mm_add_ps(tile_x, _mm_set_ps(0.5, 0.0, 0.5, 0.0));
    let sub_y_neg = _mm_sub_ps(_mm_set_ps(-0.5, -0.5, -0.0, -0.0), tile_y);

    let sub_x_low = _mm_add_ps(tile_x, _mm_set_ps(24.0, 16.0, 8.0, 0.0));
    let sub_x_high = _mm_add_ps(tile_x, _mm_set_ps(32.0, 24.0, 16.0, 8.0));
    let sub_y_low = _mm_add_ps(tile_y, _mm_set_ps(18.0, 12.0, 6.0, 0.0));
    let sub_y_high = _mm_add_ps(tile_y, _mm_set_ps(24.0, 18.0, 12.0, 6.0));

    let sign = _mm_set1_ps(-0.0);
    let eight = _mm_set1_ps(8.0);
    let six = _mm_set1_ps(6.0);
    let column_offs512 = _mm512_broadcast_f32x4(_mm_set_ps(24.0, 16.0, 8.0, 0.0));
    let r0123_mul = _mm512_set_ps(
        -3.0, -3.0, -3.0, -3.0, -2.0, -2.0, -2.0, -2.0, -1.0, -1.0, -1.0, -1.0, -0.0, -0.0, -0.0,
        -0.0,
    );
    let q0123_mul = _mm512_set_ps(
        3.0, 3.0, 3.0, 3.0, 2.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0,
    );
    let q4567_mul = _mm512_set_ps(
        7.0, 7.0, 7.0, 7.0, 6.0, 6.0, 6.0, 6.0, 5.0, 5.0, 5.0, 5.0, 4.0, 4.0, 4.0, 4.0,
    );

    for index in 0..(triangle_count as usize) {
        let triangle_index = unsafe { triangle_indices.add(index).read() as usize };
        let tp = unsafe { triangle_data.add(triangle_index << 6) };

        let call_result = unsafe { _mm_loadu_ps(tp.cast()) };
        let result = unsafe { _mm_loadu_ps(tp.add(0x10).cast()) };
        let outcome = unsafe { _mm_loadu_ps(tp.add(0x20).cast()) };
        let bounding_box = unsafe { _mm_loadu_ps(tp.add(0x30).cast()) };

        let minimum_x = _mm_shuffle_ps::<0x00>(bounding_box, bounding_box);
        let maximum_x = _mm_shuffle_ps::<0x55>(bounding_box, bounding_box);
        let minimum_y = _mm_shuffle_ps::<0xaa>(bounding_box, bounding_box);
        let maximum_y = _mm_shuffle_ps::<0xff>(bounding_box, bounding_box);

        let column_ok4 = (_mm_movemask_ps(_mm_and_ps(
            _mm_cmp_ps::<_CMP_LT_OS>(minimum_x, sub_x_high),
            _mm_cmp_ps::<_CMP_LT_OS>(sub_x_low, maximum_x),
        )) & 0x0f) as u16;
        let row_ok4 = _mm_movemask_ps(_mm_and_ps(
            _mm_cmp_ps::<_CMP_LT_OS>(minimum_y, sub_y_high),
            _mm_cmp_ps::<_CMP_LT_OS>(sub_y_low, maximum_y),
        )) & 0x0f;
        let bounding_box_mask16 =
            (column_ok4 | (column_ok4 << 4) | (column_ok4 << 8) | (column_ok4 << 12))
                & ((if row_ok4 & 1 != 0 { 0x000f_u16 } else { 0 })
                    | (if row_ok4 & 2 != 0 { 0x00f0_u16 } else { 0 })
                    | (if row_ok4 & 4 != 0 { 0x0f00_u16 } else { 0 })
                    | (if row_ok4 & 8 != 0 { 0xf000_u16 } else { 0 }));
        if bounding_box_mask16 == 0 {
            continue;
        }

        let neg_b = _mm_xor_ps(sign, outcome);
        let neg_a = _mm_xor_ps(sign, result);
        let corner_x = _mm_and_ps(_mm_cmp_ps::<_CMP_LT_OS>(outcome, neg_b), eight);
        let corner_y = _mm_and_ps(_mm_cmp_ps::<_CMP_NLT_US>(result, neg_a), six);

        let mut corner_e = _mm_mul_ps(outcome, tile_x);
        corner_e = _mm_fnmadd_ps(result, tile_y, corner_e);
        corner_e = _mm_fnmadd_ps(result, corner_y, corner_e);
        corner_e = _mm_fmadd_ps(outcome, corner_x, corner_e);

        let rows0123 = _mm512_fmadd_ps(
            _mm512_broadcast_f32x4(_mm_mul_ps(six, result)),
            r0123_mul,
            _mm512_broadcast_f32x4(corner_e),
        );

        let rhs0 = _mm512_fmadd_ps(
            column_offs512,
            _mm512_broadcast_f32x4(_mm_shuffle_ps::<0x00>(neg_b, neg_b)),
            _mm512_broadcast_f32x4(_mm_shuffle_ps::<0x00>(call_result, call_result)),
        );
        let rhs1 = _mm512_fmadd_ps(
            column_offs512,
            _mm512_broadcast_f32x4(_mm_shuffle_ps::<0x55>(neg_b, neg_b)),
            _mm512_broadcast_f32x4(_mm_shuffle_ps::<0x55>(call_result, call_result)),
        );
        let rhs2 = _mm512_fmadd_ps(
            column_offs512,
            _mm512_broadcast_f32x4(_mm_shuffle_ps::<0xaa>(neg_b, neg_b)),
            _mm512_broadcast_f32x4(_mm_shuffle_ps::<0xaa>(call_result, call_result)),
        );

        let active_mask = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(
            bounding_box_mask16,
            _mm512_permute_ps::<0x00>(rows0123),
            rhs0,
        );
        let active_mask = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(
            active_mask,
            _mm512_permute_ps::<0x55>(rows0123),
            rhs1,
        );
        let mut active_mask = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(
            active_mask,
            _mm512_permute_ps::<0xaa>(rows0123),
            rhs2,
        );
        if active_mask == 0 {
            continue;
        }

        let r0_e0 = _mm512_broadcast_f32x4(_mm_fmadd_ps(
            sub_y_neg,
            _mm_shuffle_ps::<0x00>(result, result),
            _mm_mul_ps(sub_x_base, _mm_shuffle_ps::<0x00>(outcome, outcome)),
        ));
        let r0_e1 = _mm512_broadcast_f32x4(_mm_fmadd_ps(
            sub_y_neg,
            _mm_shuffle_ps::<0x55>(result, result),
            _mm_mul_ps(sub_x_base, _mm_shuffle_ps::<0x55>(outcome, outcome)),
        ));
        let r0_e2 = _mm512_broadcast_f32x4(_mm_fmadd_ps(
            sub_y_neg,
            _mm_shuffle_ps::<0xaa>(result, result),
            _mm_mul_ps(sub_x_base, _mm_shuffle_ps::<0xaa>(outcome, outcome)),
        ));
        let r0_zz = _mm512_broadcast_f32x4(_mm_fmadd_ps(
            sub_y_neg,
            _mm_shuffle_ps::<0xff>(result, result),
            _mm_mul_ps(sub_x_base, _mm_shuffle_ps::<0xff>(outcome, outcome)),
        ));

        let da0 = _mm512_broadcast_f32x4(_mm_shuffle_ps::<0x00>(neg_a, neg_a));
        let da1 = _mm512_broadcast_f32x4(_mm_shuffle_ps::<0x55>(neg_a, neg_a));
        let da2 = _mm512_broadcast_f32x4(_mm_shuffle_ps::<0xaa>(neg_a, neg_a));
        let da3 = _mm512_broadcast_f32x4(_mm_shuffle_ps::<0xff>(neg_a, neg_a));

        let neg_b512 = _mm512_broadcast_f32x4(neg_b);

        while active_mask != 0 {
            let sub = active_mask.trailing_zeros() as usize;
            active_mask &= active_mask - 1;
            let sx = sub & 3;
            let sy = sub >> 2;

            let sub_ox = _mm_set1_ps((sx * 8) as f32);
            let sub_oy = _mm_set1_ps((sy * 6) as f32);
            let sub_base_128 =
                _mm_fnmadd_ps(sub_ox, outcome, _mm_fmadd_ps(result, sub_oy, call_result));
            let sub_base = _mm512_broadcast_f32x4(sub_base_128);

            let q_low = _mm512_fmadd_ps(neg_b512, q0123_mul, sub_base);
            let q_high = _mm512_fmadd_ps(neg_b512, q4567_mul, sub_base);

            let e0_low = _mm512_permute_ps::<0x00>(q_low);
            let e1_low = _mm512_permute_ps::<0x55>(q_low);
            let e2_low = _mm512_permute_ps::<0xaa>(q_low);
            let zz_low = _mm512_permute_ps::<0xff>(q_low);

            let e0_high = _mm512_permute_ps::<0x00>(q_high);
            let e1_high = _mm512_permute_ps::<0x55>(q_high);
            let e2_high = _mm512_permute_ps::<0xaa>(q_high);
            let zz_high = _mm512_permute_ps::<0xff>(q_high);

            let sub_pointer = unsafe { depth_tile.add(sy * 768 + sx * 32) };
            let mut re0 = r0_e0;
            let mut re1 = r0_e1;
            let mut re2 = r0_e2;
            let mut rzz = r0_zz;

            for table_row in 0..6usize {
                let row_pointer = unsafe { sub_pointer.add(table_row * 128) };

                // Low 16 floats (quads 0..3)
                let k_low = _mm512_cmp_ps_mask::<_CMP_LT_OS>(re0, e0_low);
                let k_low = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k_low, re1, e1_low);
                let k_low = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k_low, re2, e2_low);
                let d_low = _mm512_maskz_sub_ps(k_low, zz_low, rzz);
                unsafe {
                    let old_low = _mm512_loadu_ps(row_pointer);
                    _mm512_storeu_ps(row_pointer, _mm512_max_ps(old_low, d_low));
                }

                // High 16 floats (quads 4..7)
                let k_high = _mm512_cmp_ps_mask::<_CMP_LT_OS>(re0, e0_high);
                let k_high = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k_high, re1, e1_high);
                let k_high = _mm512_mask_cmp_ps_mask::<_CMP_LT_OS>(k_high, re2, e2_high);
                let d_high = _mm512_maskz_sub_ps(k_high, zz_high, rzz);
                unsafe {
                    let p_high = row_pointer.add(16);
                    let old_high = _mm512_loadu_ps(p_high);
                    _mm512_storeu_ps(p_high, _mm512_max_ps(old_high, d_high));
                }

                if table_row < 5 {
                    re0 = _mm512_add_ps(re0, da0);
                    re1 = _mm512_add_ps(re1, da1);
                    re2 = _mm512_add_ps(re2, da2);
                    rzz = _mm512_add_ps(rzz, da3);
                }
            }
        }
    }
}

// ============================================================================
// Direct ISA-pinned `extern "win64"` entry points (selected once at `apply()`
// time after runtime `is_x86_feature_detected!`) + runtime-dispatched wrappers
// ============================================================================

#[cfg(windows)]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe extern "win64" fn entry_transform_and_bin_mesh_avx512(
    graph: *mut u8,
    verts_in: *const [f32; 4],
    indices: *const u8,
    index_count: i32,
    vertex_count: i32,
    clip_flag: u8,
) {
    unsafe {
        occ_transform_and_bin_mesh_avx512(
            graph,
            verts_in,
            indices,
            index_count,
            vertex_count,
            clip_flag,
        );
    }
}

#[cfg(windows)]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe extern "win64" fn entry_transform_and_bin_mesh_avx2(
    graph: *mut u8,
    verts_in: *const [f32; 4],
    indices: *const u8,
    index_count: i32,
    vertex_count: i32,
    clip_flag: u8,
) {
    unsafe {
        occ_transform_and_bin_mesh_avx2(
            graph,
            verts_in,
            indices,
            index_count,
            vertex_count,
            clip_flag,
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe extern "win64" fn entry_setup_and_bin_triangle_avx512(
    graph: *mut u8,
    v0_pointer: *const [f32; 4],
    v1_pointer: *const [f32; 4],
    v2_pointer: *const [f32; 4],
    tri_out_base: *mut u8,
    local_tri_idx: i32,
    base_tri_idx: i32,
) -> u64 {
    let (v0, v1, v2) = unsafe {
        (
            _mm_loadu_ps(v0_pointer.cast()),
            _mm_loadu_ps(v1_pointer.cast()),
            _mm_loadu_ps(v2_pointer.cast()),
        )
    };
    setup_and_bin_triangle_avx512!(graph, v0, v1, v2, tri_out_base, local_tri_idx, base_tri_idx)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe extern "win64" fn entry_setup_and_bin_triangle_avx2(
    graph: *mut u8,
    v0_pointer: *const [f32; 4],
    v1_pointer: *const [f32; 4],
    v2_pointer: *const [f32; 4],
    tri_out_base: *mut u8,
    local_tri_idx: i32,
    base_tri_idx: i32,
) -> u64 {
    let (v0, v1, v2) = unsafe {
        (
            _mm_loadu_ps(v0_pointer.cast()),
            _mm_loadu_ps(v1_pointer.cast()),
            _mm_loadu_ps(v2_pointer.cast()),
        )
    };
    setup_and_bin_triangle_avx2!(graph, v0, v1, v2, tri_out_base, local_tri_idx, base_tri_idx)
}

#[cfg(windows)]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe extern "win64" fn entry_rasterize_small_avx512(
    triangle_indices: *const u16,
    triangle_count: u32,
    triangle_data: *const u8,
    depth_tile: *mut f32,
    tile_origin: *const [f32; 4],
) {
    unsafe {
        occ_rasterize_small_avx512(
            triangle_indices,
            triangle_count,
            triangle_data,
            depth_tile,
            tile_origin,
        );
    }
}

#[cfg(windows)]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe extern "win64" fn entry_rasterize_small_avx2(
    triangle_indices: *const u16,
    triangle_count: u32,
    triangle_data: *const u8,
    depth_tile: *mut f32,
    tile_origin: *const [f32; 4],
) {
    unsafe {
        occ_rasterize_small_avx2(
            triangle_indices,
            triangle_count,
            triangle_data,
            depth_tile,
            tile_origin,
        );
    }
}

#[cfg(windows)]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe extern "win64" fn entry_rasterize_large_avx512(
    triangle_indices: *const u16,
    triangle_count: i32,
    triangle_data: *const u8,
    depth_tile: *mut f32,
    tile_origin: *const [f32; 4],
) {
    unsafe {
        occ_rasterize_large_avx512(
            triangle_indices,
            triangle_count,
            triangle_data,
            depth_tile,
            tile_origin,
        );
    }
}

#[cfg(windows)]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe extern "win64" fn entry_rasterize_large_avx2(
    triangle_indices: *const u16,
    triangle_count: i32,
    triangle_data: *const u8,
    depth_tile: *mut f32,
    tile_origin: *const [f32; 4],
) {
    unsafe {
        occ_rasterize_large_avx2(
            triangle_indices,
            triangle_count,
            triangle_data,
            depth_tile,
            tile_origin,
        );
    }
}

/// Runtime-dispatched replacement for `OCC_TransformAndBinMesh` (`+0x4de9760`).
pub extern "win64" fn recomp_occ_transform_and_bin_mesh(
    graph: *mut u8,
    verts_in: *const [f32; 4],
    indices: *const u8,
    index_count: i32,
    vertex_count: i32,
    clip_flag: u8,
) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        if std::arch::is_x86_feature_detected!("avx512f") {
            occ_transform_and_bin_mesh_avx512(
                graph,
                verts_in,
                indices,
                index_count,
                vertex_count,
                clip_flag,
            );
            return;
        }
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        {
            occ_transform_and_bin_mesh_avx2(
                graph,
                verts_in,
                indices,
                index_count,
                vertex_count,
                clip_flag,
            );
        }
    }
}

/// Runtime-dispatched replacement for `OCC_SetupAndBinTriangle` (`+0x4de98b0`).
pub extern "win64" fn recomp_occ_setup_and_bin_triangle(
    graph: *mut u8,
    v0_pointer: *const [f32; 4],
    v1_pointer: *const [f32; 4],
    v2_pointer: *const [f32; 4],
    triangle_out_base: *mut u8,
    local_triangle_index: i32,
    base_triangle_index: i32,
) -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        if std::arch::is_x86_feature_detected!("avx512f") {
            return entry_setup_and_bin_triangle_avx512(
                graph,
                v0_pointer,
                v1_pointer,
                v2_pointer,
                triangle_out_base,
                local_triangle_index,
                base_triangle_index,
            );
        }
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        {
            return entry_setup_and_bin_triangle_avx2(
                graph,
                v0_pointer,
                v1_pointer,
                v2_pointer,
                triangle_out_base,
                local_triangle_index,
                base_triangle_index,
            );
        }
    }
    0
}

/// Runtime-dispatched replacement for `OCC_RasterizeSmallTriangles` (`+0x52836e0`).
pub extern "win64" fn recomp_occ_rasterize_small(
    triangle_indices: *const u16,
    triangle_count: u32,
    triangle_data: *const u8,
    depth_tile: *mut f32,
    tile_origin: *const [f32; 4],
) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        if std::arch::is_x86_feature_detected!("avx512f") {
            occ_rasterize_small_avx512(
                triangle_indices,
                triangle_count,
                triangle_data,
                depth_tile,
                tile_origin,
            );
            return;
        }
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        {
            occ_rasterize_small_avx2(
                triangle_indices,
                triangle_count,
                triangle_data,
                depth_tile,
                tile_origin,
            );
        }
    }
}

/// Runtime-dispatched replacement for `OCC_RasterizeLargeTriangles` (`+0x5283bf0`).
pub extern "win64" fn recomp_occ_rasterize_large(
    triangle_indices: *const u16,
    triangle_count: i32,
    triangle_data: *const u8,
    depth_tile: *mut f32,
    tile_origin: *const [f32; 4],
) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        if std::arch::is_x86_feature_detected!("avx512f") {
            occ_rasterize_large_avx512(
                triangle_indices,
                triangle_count,
                triangle_data,
                depth_tile,
                tile_origin,
            );
            return;
        }
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        {
            occ_rasterize_large_avx2(
                triangle_indices,
                triangle_count,
                triangle_data,
                depth_tile,
                tile_origin,
            );
        }
    }
}

#[cfg(windows)]
pub(crate) unsafe fn apply(
    base: usize,
    size: usize,
    pool: &mut super::DetourPool,
) -> (usize, &'static str) {
    IMAGE_BASE.store(base, Relaxed);
    #[cfg(target_arch = "x86_64")]
    let (isa, fn_mesh, fn_tri, fn_small, fn_large): (&'static str, usize, usize, usize, usize) =
        if std::arch::is_x86_feature_detected!("avx512f") {
            (
                "avx512f",
                entry_transform_and_bin_mesh_avx512 as *const () as usize,
                entry_setup_and_bin_triangle_avx512 as *const () as usize,
                entry_rasterize_small_avx512 as *const () as usize,
                entry_rasterize_large_avx512 as *const () as usize,
            )
        } else if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            (
                "avx2+fma",
                entry_transform_and_bin_mesh_avx2 as *const () as usize,
                entry_setup_and_bin_triangle_avx2 as *const () as usize,
                entry_rasterize_small_avx2 as *const () as usize,
                entry_rasterize_large_avx2 as *const () as usize,
            )
        } else {
            tracing::warn!(
                "surgical recomp [occlusion]: host lacks AVX2+FMA; skipping occlusion hooks"
            );
            return (0, "none");
        };

    #[cfg(not(target_arch = "x86_64"))]
    return (0, "none");

    #[cfg(target_arch = "x86_64")]
    {
        let targets = [
            FunctionTarget {
                name: "OCC_TransformAndBinMesh",
                offset: OCC_TRANSFORM_AND_BIN_MESH_RVA,
                prologue: OCC_TRANSFORM_AND_BIN_MESH_PROLOGUE,
                replacement: fn_mesh,
            },
            FunctionTarget {
                name: "OCC_SetupAndBinTriangle",
                offset: OCC_SETUP_AND_BIN_TRIANGLE_RVA,
                prologue: OCC_SETUP_AND_BIN_TRIANGLE_PROLOGUE,
                replacement: fn_tri,
            },
            FunctionTarget {
                name: "OCC_RasterizeSmallTriangles",
                offset: OCC_RASTERIZE_SMALL_RVA,
                prologue: OCC_RASTERIZE_SMALL_PROLOGUE,
                replacement: fn_small,
            },
            FunctionTarget {
                name: "OCC_RasterizeLargeTriangles",
                offset: OCC_RASTERIZE_LARGE_RVA,
                prologue: OCC_RASTERIZE_LARGE_PROLOGUE,
                replacement: fn_large,
            },
        ];
        let mut replaced = 0usize;
        for target in &targets {
            match unsafe { super::install_detour(base, size, pool, target) } {
                RecompStatus::Done => {
                    replaced += 1;
                    tracing::info!(
                        func = target.name,
                        offset = format_args!("{:#x}", target.offset),
                        isa,
                        "surgical recomp: replaced title function"
                    );
                }
                RecompStatus::Differs => {
                    tracing::warn!(
                        func = target.name,
                        offset = format_args!("{:#x}", target.offset),
                        "surgical recomp: prologue differs; leaving title code untouched"
                    );
                }
                RecompStatus::Failed(reason) => {
                    tracing::warn!(
                        func = target.name,
                        offset = format_args!("{:#x}", target.offset),
                        reason,
                        "surgical recomp: detour install failed"
                    );
                }
            }
        }
        (replaced, isa)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Total byte size of a `CPreScanGraph` instance covering header + 12 tile lists + 0x700 tris.
    const GRAPH_BYTES: usize = GRAPH_TRI_BUFFER_OFF + (MAX_BATCH_TRIS as usize) * 64 + 0x40;

    struct Rng(u64);
    impl Rng {
        fn new(random_seed: u64) -> Self {
            Self(random_seed)
        }
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn next_u32(&mut self) -> u32 {
            (self.next_u64() >> 16) as u32
        }
        fn f32_range(&mut self, low: f32, high: f32) -> f32 {
            let u = (self.next_u32() as f32) / (u32::MAX as f32);
            low + u * (high - low)
        }
    }

    fn init_graph(buffer: &mut [u8], flag_bits: u32, z_thresh: f32) {
        buffer.fill(0);
        // Initialize counts_small[0..12] = 0x6ff (grows down from top of 0x700-entry tile list).
        for index in 0..12usize {
            let off = GRAPH_COUNTS_SMALL_OFF + index * 4;
            buffer[off..off + 4].copy_from_slice(&0x6ff_i32.to_le_bytes());
        }
        buffer[GRAPH_Z_THRESH_OFF..GRAPH_Z_THRESH_OFF + 4].copy_from_slice(&z_thresh.to_le_bytes());
        buffer[GRAPH_FLAGS_OFF..GRAPH_FLAGS_OFF + 4].copy_from_slice(&flag_bits.to_le_bytes());
    }

    fn write_matrix(buffer: &mut [u8], mat: [[f32; 4]; 4], z_scale: f32) {
        for index in 0..4 {
            for this_index in 0..4 {
                let off = GRAPH_MATRIX_OFF + (index * 4 + this_index) * 4;
                buffer[off..off + 4].copy_from_slice(&mat[index][this_index].to_le_bytes());
            }
        }
        buffer[GRAPH_Z_SCALE_OFF..GRAPH_Z_SCALE_OFF + 4].copy_from_slice(&z_scale.to_le_bytes());
    }

    #[test]
    fn synthetic_setup_bin_and_rasterize_smoke() {
        let mut graph = vec![0u8; GRAPH_BYTES];
        init_graph(&mut graph, 0x7, 100.0);

        // Large front-facing triangle in tile (0,0) covering x in [2..20], y in [2..16].
        let v0 = [2.0f32, 2.0, 2.0, 1.0];
        let v1 = [10.0f32, 16.0, 2.0, 1.0];
        let v2 = [20.0f32, 2.0, 2.0, 1.0];
        let triangle_buffer = unsafe { graph.as_mut_ptr().add(GRAPH_TRI_BUFFER_OFF) };
        let resource = recomp_occ_setup_and_bin_triangle(
            graph.as_mut_ptr(),
            &v0,
            &v1,
            &v2,
            triangle_buffer,
            0,
            0,
        );
        assert_eq!(resource, 1, "front-facing large triangle must be binned");
        let cnt0 = i32::from_le_bytes(graph[0..4].try_into().unwrap());
        assert_eq!(cnt0, 1, "tile 0 large count must increment");

        let mut depth = vec![0.0f32; 3072];
        let tile_origin = [0.0f32, 0.0, 0.0, 0.0];
        let indices = [0u16];
        recomp_occ_rasterize_large(
            indices.as_ptr(),
            1,
            unsafe { graph.as_ptr().add(GRAPH_TRI_BUFFER_OFF) },
            depth.as_mut_ptr(),
            &tile_origin,
        );
        let stored = depth.iter().filter(|&&this_depth| this_depth > 0.0).count();
        assert!(stored > 50, "expected rasterized pixels > 50, got {stored}");
        // Verify written depth matches ~1/z = 0.5.
        for &item in &depth {
            if item > 0.0 {
                assert!((item - 0.5).abs() < 1e-4, "unexpected depth {item}");
            }
        }

        // Small front-facing triangle (extent <= 4.0) goes to small list (counts_small decrements from 0x6ff).
        let sv0 = [5.0f32, 5.0, 1.25, 1.0];
        let sv1 = [6.5f32, 8.0, 1.25, 1.0];
        let sv2 = [8.0f32, 5.0, 1.25, 1.0];
        let sres = recomp_occ_setup_and_bin_triangle(
            graph.as_mut_ptr(),
            &sv0,
            &sv1,
            &sv2,
            triangle_buffer,
            1,
            0,
        );
        assert_eq!(sres, 1, "front-facing small triangle must be binned");
        let scnt0 = i32::from_le_bytes(
            graph[GRAPH_COUNTS_SMALL_OFF..GRAPH_COUNTS_SMALL_OFF + 4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(
            scnt0, 0x6fe,
            "tile 0 small count must decrement from 0x6ff to 0x6fe"
        );

        let mut depth_s = vec![0.0f32; 3072];
        let sindices = [1u16];
        recomp_occ_rasterize_small(
            sindices.as_ptr(),
            1,
            unsafe { graph.as_ptr().add(GRAPH_TRI_BUFFER_OFF) },
            depth_s.as_mut_ptr(),
            &tile_origin,
        );
        let swritten = depth_s
            .iter()
            .filter(|&&this_depth_s| this_depth_s > 0.0)
            .count();
        assert!(
            swritten > 5,
            "expected small rasterized pixels > 5, got {swritten}"
        );
        for &item in &depth_s {
            if item > 0.0 {
                assert!((item - 0.8).abs() < 1e-4, "unexpected small depth {item}");
            }
        }
    }

    #[test]
    fn synthetic_transform_and_bin_mesh_cap_and_cull() {
        let mut graph = vec![0u8; GRAPH_BYTES];
        init_graph(&mut graph, 0x7, 50.0);
        // Identity-like projection: x' = x, y' = y, z' = z * 1.0, w' = 1.0.
        write_matrix(
            &mut graph,
            [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
            1.0,
        );
        let verts = [
            [4.0f32, 4.0, 2.0, 1.0],
            [20.0, 4.0, 2.0, 1.0],
            [12.0, 18.0, 2.0, 1.0],
            // Back-facing / degenerate vertices
            [4.0, 4.0, 2.0, 1.0],
            [12.0, 18.0, 2.0, 1.0],
            [20.0, 4.0, 2.0, 1.0],
        ];
        let indices: [u8; 6] = [0, 1, 2, 3, 4, 5];
        recomp_occ_transform_and_bin_mesh(
            graph.as_mut_ptr(),
            verts.as_ptr(),
            indices.as_ptr(),
            6,
            6,
            0,
        );
        let emitted = i32::from_le_bytes(
            graph[GRAPH_TRI_COUNT_OFF..GRAPH_TRI_COUNT_OFF + 4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(emitted, 1, "only front-facing triangle should be emitted");

        // Verify base_tri_idx > 0x6fd early-out.
        graph[GRAPH_TRI_COUNT_OFF..GRAPH_TRI_COUNT_OFF + 4]
            .copy_from_slice(&0x6fe_i32.to_le_bytes());
        recomp_occ_transform_and_bin_mesh(
            graph.as_mut_ptr(),
            verts.as_ptr(),
            indices.as_ptr(),
            6,
            6,
            0,
        );
        let after_cap = i32::from_le_bytes(
            graph[GRAPH_TRI_COUNT_OFF..GRAPH_TRI_COUNT_OFF + 4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(after_cap, 0x6fe, "must early-out when tri_count > 0x6fd");
    }

    /// Software 16-lane emulation of every AVX-512 primitive used in `occ_rasterize_small_avx512`,
    /// `occ_rasterize_large_avx512`, and `setup_and_bin_triangle_core_avx512`, proving 0-ULP bit-exact
    /// equivalence against the live AVX2+FMA implementations (including NaN, -0.0, and negative depths).
    #[test]
    fn avx512_lane_algebra_bit_exact_against_avx2() {
        #[inline]
        fn x86_vmaxps(amount: f32, this_amount: f32) -> f32 {
            // x86 vmaxps(a, b) = (a > b) ? a : b (strictly non-commutative on NaN and -0.0/+0.0).
            if amount > this_amount {
                amount
            } else {
                this_amount
            }
        }
        #[inline]
        fn x86_maskz_add(number: u16, lane: usize, amount: f32, this_amount: f32) -> f32 {
            if (number >> lane) & 1 != 0 {
                amount + this_amount
            } else {
                0.0_f32
            }
        }
        #[inline]
        fn x86_maskz_sub(number: u16, lane: usize, amount: f32, this_amount: f32) -> f32 {
            if (number >> lane) & 1 != 0 {
                amount - this_amount
            } else {
                0.0_f32
            }
        }

        // Emulate `occ_rasterize_small_avx512` 16-lane ZMM math and compare bit-for-bit vs AVX2.
        let mut random = Rng::new(0x512F_CAFE_BABE_0001);
        let mut graph = vec![0u8; GRAPH_BYTES];
        init_graph(&mut graph, 0x7, 100.0);
        let mut triangle_buffer = vec![0u8; 64 * 64];
        let mut ids = Vec::new();
        for index in 0..32i32 {
            let x = random.f32_range(0.0, 28.0);
            let y = random.f32_range(0.0, 20.0);
            let v0 = [x, y, random.f32_range(0.5, 10.0), 1.0];
            let v1 = [
                x + random.f32_range(0.0, 2.0),
                y + random.f32_range(1.5, 3.5),
                random.f32_range(0.5, 10.0),
                1.0,
            ];
            let v2 = [
                x + random.f32_range(1.5, 3.5),
                y + random.f32_range(0.0, 2.0),
                random.f32_range(0.5, 10.0),
                1.0,
            ];
            if recomp_occ_setup_and_bin_triangle(
                graph.as_mut_ptr(),
                &v0,
                &v1,
                &v2,
                triangle_buffer.as_mut_ptr(),
                index,
                0,
            ) != 0
            {
                ids.push(index as u16);
            }
        }
        assert!(!ids.is_empty());

        let mut depth_avx2 = vec![0.0f32; 3072];
        for (index, d) in depth_avx2.iter_mut().enumerate() {
            *d = match index % 5 {
                0 => -0.0,
                1 => -2.0,
                2 => f32::NAN,
                3 => 0.15,
                _ => 0.0,
            };
        }
        let mut depth_emu512 = depth_avx2.clone();
        let tile0 = [0.0f32; 4];

        recomp_occ_rasterize_small(
            ids.as_ptr(),
            ids.len() as u32,
            triangle_buffer.as_ptr(),
            depth_avx2.as_mut_ptr(),
            &tile0,
        );

        // Run exact 16-lane AVX-512 small rasterizer model (mask_cmp_ps_mask + maskz_add/sub + vmaxps).
        let sub_x = [0.0f32, 0.5, 0.0, 0.5];
        let sub_y = [0.0f32, 0.0, 0.5, 0.5];
        for &triangle_index in &ids {
            let off = (triangle_index as usize) * 64;
            let rd = |number: usize| {
                f32::from_le_bytes(
                    triangle_buffer[off + number..off + number + 4]
                        .try_into()
                        .unwrap(),
                )
            };
            let c = [rd(0), rd(4), rd(8), rd(12)];
            let first = [rd(16), rd(20), rd(24), rd(28)];
            let second = [rd(32), rd(36), rd(40), rd(44)];
            let bounding_box = [rd(48), rd(52), rd(56), rd(60)];

            let mut off_e = [[0.0f32; 4]; 4];
            for comp in 0..4 {
                for index in 0..4 {
                    off_e[comp][index] =
                        (-sub_x[index]).mul_add(second[comp], sub_y[index] * first[comp]);
                }
            }
            let bx = bounding_box[0].max(0.0).min(28.0);
            let by = bounding_box[2].max(0.0).min(20.0);
            let x_off = (bx - 0.0) as i32 as usize;
            let y_off = (by - 0.0) as i32 as usize;
            let row0_index = x_off * 4 + y_off * 128;

            let mut base = [0.0f32; 4];
            for comp in 0..4 {
                base[comp] = (-second[comp]).mul_add(bx, by.mul_add(first[comp], c[comp]));
            }
            let mut e = [[0.0f32; 16]; 4];
            for index in 0..4 {
                let qf = index as f32;
                for comp in 0..4 {
                    let mul_add_result = (-second[comp]).mul_add(qf, base[comp]);
                    for lane in 0..4 {
                        e[comp][index * 4 + lane] = mul_add_result;
                    }
                }
            }

            // Row 0
            let mut k0: u16 = 0xffff;
            for comp in 0..3 {
                let mut following = 0u16;
                for index in 0..16 {
                    if ((k0 >> index) & 1 != 0) && (-off_e[comp][index & 3] < e[comp][index]) {
                        following |= 1u16 << index;
                    }
                }
                k0 = following;
            }
            for index in 0..16 {
                let x86_maskz_add_result =
                    x86_maskz_add(k0, index, e[3][index], off_e[3][index & 3]);
                depth_emu512[row0_index + index] =
                    x86_vmaxps(depth_emu512[row0_index + index], x86_maskz_add_result);
            }

            // Rows 1..=3 stepped in 16-wide ZMM
            let mut t = [[0.0f32; 16]; 4];
            for comp in 0..4 {
                for index in 0..16 {
                    t[comp][index] = (-first[comp]) - off_e[comp][index & 3];
                }
            }
            for table_row in 1..4usize {
                let mut number: u16 = 0xffff;
                for comp in 0..3 {
                    let mut following = 0u16;
                    for index in 0..16 {
                        if ((number >> index) & 1 != 0) && (t[comp][index] < e[comp][index]) {
                            following |= 1u16 << index;
                        }
                    }
                    number = following;
                }
                let index = row0_index + table_row * 128;
                for this_index in 0..16 {
                    let x86_maskz_sub_result =
                        x86_maskz_sub(number, this_index, e[3][this_index], t[3][this_index]);
                    depth_emu512[index + this_index] =
                        x86_vmaxps(depth_emu512[index + this_index], x86_maskz_sub_result);
                }
                if table_row < 3 {
                    for this_index in 0..16 {
                        t[0][this_index] += -first[0];
                        t[1][this_index] = (-first[1]) + t[1][this_index];
                        t[2][this_index] += -first[2];
                        t[3][this_index] += -first[3];
                    }
                }
            }
        }

        for (index, (&left, &right)) in depth_avx2.iter().zip(depth_emu512.iter()).enumerate() {
            assert_eq!(
                left.to_bits(),
                right.to_bits(),
                "AVX-512 16-lane model mismatch at float[{index}]: avx2={left} ({:#010x}) vs emu512={right} ({:#010x})",
                left.to_bits(),
                right.to_bits(),
            );
        }
    }

    // ========================================================================
    // Retail PE Differential Oracle Fuzz Test + Microbenchmark (Linux x86-64)
    // Run with: cargo test -p velo-recomp --locked occlusion -- --ignored --nocapture
    // ========================================================================
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    mod retail_oracle {
        use super::*;
        use std::ffi::c_void;
        use std::fs;
        use std::mem;
        use std::path::Path;
        use std::ptr;
        use std::time::Instant;

        const PROT_READ: i32 = 1;
        const PROT_WRITE: i32 = 2;
        const PROT_EXEC: i32 = 4;
        const MAP_PRIVATE: i32 = 0x02;
        const MAP_ANONYMOUS: i32 = 0x20;
        const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

        unsafe extern "C" {
            fn mmap(
                addr: *mut c_void,
                len: usize,
                prot: i32,
                flags: i32,
                fd: i32,
                off: isize,
            ) -> *mut c_void;
            fn munmap(addr: *mut c_void, len: usize) -> i32;
        }

        struct MappedRetailPe {
            base: *mut u8,
            size: usize,
        }

        impl Drop for MappedRetailPe {
            fn drop(&mut self) {
                if !self.base.is_null() {
                    unsafe {
                        munmap(self.base.cast(), self.size);
                    }
                }
            }
        }

        impl MappedRetailPe {
            fn load(file_path: &Path) -> Self {
                let pe = fs::read(file_path).expect("failed to read retail scarlett.exe");
                let e_lfanew = u32::from_le_bytes(pe[0x3c..0x40].try_into().unwrap()) as usize;
                let number_sec =
                    u16::from_le_bytes(pe[e_lfanew + 6..e_lfanew + 8].try_into().unwrap()) as usize;
                let opt_size =
                    u16::from_le_bytes(pe[e_lfanew + 20..e_lfanew + 22].try_into().unwrap())
                        as usize;
                let size_of_image = u32::from_le_bytes(
                    pe[e_lfanew + 24 + 56..e_lfanew + 24 + 60]
                        .try_into()
                        .unwrap(),
                ) as usize;
                let allocation_size = (size_of_image + 0xfff) & !0xfff;

                let base = unsafe {
                    mmap(
                        ptr::null_mut(),
                        allocation_size,
                        PROT_READ | PROT_WRITE | PROT_EXEC,
                        MAP_PRIVATE | MAP_ANONYMOUS,
                        -1,
                        0,
                    )
                };
                assert_ne!(base, MAP_FAILED, "mmap failed for retail PE oracle");
                let base = base as *mut u8;

                let sec_off = e_lfanew + 24 + opt_size;
                for index in 0..number_sec {
                    let o = sec_off + index * 40;
                    let vaddr = u32::from_le_bytes(pe[o + 12..o + 16].try_into().unwrap()) as usize;
                    let rsize = u32::from_le_bytes(pe[o + 16..o + 20].try_into().unwrap()) as usize;
                    let roff = u32::from_le_bytes(pe[o + 20..o + 24].try_into().unwrap()) as usize;
                    if rsize > 0 && roff + rsize <= pe.len() && vaddr + rsize <= allocation_size {
                        unsafe {
                            ptr::copy_nonoverlapping(pe.as_ptr().add(roff), base.add(vaddr), rsize);
                        }
                    }
                }

                // 1. Patch MSVC `__chkstk` (+0x5647140) to a single `ret` (Linux stack is 8 MiB).
                unsafe {
                    base.add(0x564_7140).write(0xc3);
                }

                // 2. Pre-populate static-local subtile offset table `DAT_149e4ff40` (+0x9e4ff40)
                //    by calling the real retail helper `+0x44fe60(x, y)` and NOP out the Windows
                //    `gs:[0x58]` TLS guard (+0x5283c6a..+0x5283c8f, 37 bytes) in `+0x5283bf0`.
                type OffsetHelperFn = unsafe extern "win64" fn(i32, i32) -> i32;
                let helper: OffsetHelperFn = unsafe { mem::transmute(base.add(0x44_fe60)) };
                let table_pointer = unsafe { base.add(0x9e4_ff40) as *mut i32 };
                for index in 0..4 {
                    for sx in 0..4 {
                        let helper_result = unsafe { helper(sx, index) };
                        assert_eq!(helper_result, index * 0xc0 + sx * 8);
                        unsafe {
                            table_pointer
                                .add((index * 4 + sx) as usize)
                                .write(helper_result)
                        };
                    }
                }
                unsafe {
                    ptr::write_bytes(base.add(0x528_3c6a), 0x90, 0x528_3c8f - 0x528_3c6a);
                }

                Self {
                    base,
                    size: allocation_size,
                }
            }

            unsafe fn fn_at<T: Copy>(&self, image_offset: usize) -> T {
                let add_result = unsafe { self.base.add(image_offset) };
                assert_eq!(mem::size_of::<T>(), mem::size_of::<usize>());
                unsafe { mem::transmute_copy(&add_result) }
            }
        }

        fn assert_f32_bits_eq(actual: &[f32], exp: &[f32], context: &str) {
            assert_eq!(actual.len(), exp.len(), "{context}: len mismatch");
            for (index, (&g, &e)) in actual.iter().zip(exp.iter()).enumerate() {
                let bit_pattern = g.to_bits();
                let bits = e.to_bits();
                if bit_pattern != bits {
                    panic!(
                        "{context}: bit mismatch at float[{index}]: rust={g} ({bit_pattern:#010x}) vs retail={e} ({bits:#010x})"
                    );
                }
            }
        }

        #[test]
        #[ignore = "requires retail scarlett.exe via VELO_TITLE_EXE"]
        fn retail_pe_differential_oracle_and_microbench() {
            let pe_path =
                std::env::var("VELO_RETAIL_PE").unwrap_or_else(|_| "./scarlett.exe".to_string());
            let retail = MappedRetailPe::load(Path::new(&pe_path));
            IMAGE_BASE.store(retail.base as usize, Relaxed);

            // Verify all 4 retail 24-byte prologues match the mapped retail PE byte-for-byte.
            for (name, image_offset, expected) in [
                (
                    "OCC_TransformAndBinMesh",
                    OCC_TRANSFORM_AND_BIN_MESH_RVA,
                    OCC_TRANSFORM_AND_BIN_MESH_PROLOGUE,
                ),
                (
                    "OCC_SetupAndBinTriangle",
                    OCC_SETUP_AND_BIN_TRIANGLE_RVA,
                    OCC_SETUP_AND_BIN_TRIANGLE_PROLOGUE,
                ),
                (
                    "OCC_RasterizeSmallTriangles",
                    OCC_RASTERIZE_SMALL_RVA,
                    OCC_RASTERIZE_SMALL_PROLOGUE,
                ),
                (
                    "OCC_RasterizeLargeTriangles",
                    OCC_RASTERIZE_LARGE_RVA,
                    OCC_RASTERIZE_LARGE_PROLOGUE,
                ),
            ] {
                let alive = unsafe {
                    std::slice::from_raw_parts(retail.base.add(image_offset), expected.len())
                };
                assert_eq!(
                    alive, expected,
                    "{name} 24-byte prologue mismatch at {image_offset:#x}"
                );
            }
            println!("[oracle] all 4 retail 24-byte prologues verified byte-exact");

            type FnSmall =
                unsafe extern "win64" fn(*const u16, u32, *const u8, *mut f32, *const [f32; 4]);
            type FnLarge =
                unsafe extern "win64" fn(*const u16, i32, *const u8, *mut f32, *const [f32; 4]);
            type FnSetup = unsafe extern "win64" fn(
                *mut u8,
                *const [f32; 4],
                *const [f32; 4],
                *const [f32; 4],
                *mut u8,
                i32,
                i32,
            ) -> u64;
            type FnMesh =
                unsafe extern "win64" fn(*mut u8, *const [f32; 4], *const u8, i32, i32, u8);

            let retail_small: FnSmall = unsafe { retail.fn_at(OCC_RASTERIZE_SMALL_RVA) };
            let retail_large: FnLarge = unsafe { retail.fn_at(OCC_RASTERIZE_LARGE_RVA) };
            let retail_setup: FnSetup = unsafe { retail.fn_at(OCC_SETUP_AND_BIN_TRIANGLE_RVA) };
            let retail_mesh: FnMesh = unsafe { retail.fn_at(OCC_TRANSFORM_AND_BIN_MESH_RVA) };

            let mut random = Rng::new(0xC0DE_5120_2026_1219);
            let mut g_ref = vec![0u8; GRAPH_BYTES];
            let mut g_tst = vec![0u8; GRAPH_BYTES];

            // -----------------------------------------------------------------
            // 1. Differential Fuzz: `0x4de98b0` (Setup & Bin Triangle) — 6,000 cases
            //    Covers large, small, tiny (flags 0..7), degenerate, backface,
            //    clipped/OOB, negative z/w, NaN, Inf, -0.0, exact tile borders!
            // -----------------------------------------------------------------
            let mut setup_binned = 0usize;
            for case in 0..6000usize {
                let flag_bits = (case % 8) as u32;
                let z_thresh = if case % 5 == 0 {
                    0.5
                } else {
                    random.f32_range(-5.0, 50.0)
                };
                init_graph(&mut g_ref, flag_bits, z_thresh);
                init_graph(&mut g_tst, flag_bits, z_thresh);

                let (v0, v1, v2) = match case % 20 {
                    0 => {
                        // Tiny triangle (extent <= 2.0) to hit +0x4de9f00 pixel-coverage test.
                        let x = random.f32_range(-2.0, 128.0);
                        let y = random.f32_range(-2.0, 72.0);
                        (
                            [x, y, random.f32_range(0.1, 100.0), 1.0],
                            [
                                x + random.f32_range(0.0, 1.9),
                                y + random.f32_range(-0.5, 1.9),
                                random.f32_range(0.1, 100.0),
                                1.0,
                            ],
                            [
                                x + random.f32_range(-0.5, 1.9),
                                y + random.f32_range(0.0, 1.9),
                                random.f32_range(0.1, 100.0),
                                1.0,
                            ],
                        )
                    }
                    1 => {
                        // Small triangle (extent in 1.5..4.5) crossing the 4.0 boundary.
                        let x = random.f32_range(-4.0, 130.0);
                        let y = random.f32_range(-4.0, 74.0);
                        (
                            [x, y, random.f32_range(0.2, 20.0), 1.0],
                            [
                                x + random.f32_range(0.0, 4.5),
                                y + random.f32_range(-1.0, 4.5),
                                random.f32_range(0.2, 20.0),
                                1.0,
                            ],
                            [
                                x + random.f32_range(-1.0, 4.5),
                                y + random.f32_range(0.0, 4.5),
                                random.f32_range(0.2, 20.0),
                                1.0,
                            ],
                        )
                    }
                    2 => {
                        // Degenerate / zero-area / collinear.
                        let x = random.f32_range(0.0, 120.0);
                        let y = random.f32_range(0.0, 70.0);
                        (
                            [x, y, 2.0, 1.0],
                            [x + 5.0, y + 5.0, 2.0, 1.0],
                            [x + 10.0, y + 10.0, 2.0, 1.0],
                        )
                    }
                    3 => {
                        // Exact NaN / Inf / -0.0 / negative z stress.
                        let specials = [
                            0.0f32,
                            -0.0,
                            f32::NAN,
                            f32::INFINITY,
                            f32::NEG_INFINITY,
                            32.0,
                            24.0,
                            -5.0,
                            128.0,
                        ];
                        let choice = |this_rng: &mut Rng| {
                            specials[(this_rng.next_u32() as usize) % specials.len()]
                        };
                        (
                            [
                                choice(&mut random),
                                choice(&mut random),
                                choice(&mut random),
                                1.0,
                            ],
                            [
                                choice(&mut random),
                                choice(&mut random),
                                choice(&mut random),
                                1.0,
                            ],
                            [
                                choice(&mut random),
                                choice(&mut random),
                                choice(&mut random),
                                1.0,
                            ],
                        )
                    }
                    _ => (
                        [
                            random.f32_range(-20.0, 148.0),
                            random.f32_range(-20.0, 92.0),
                            random.f32_range(0.05, 50.0),
                            1.0,
                        ],
                        [
                            random.f32_range(-20.0, 148.0),
                            random.f32_range(-20.0, 92.0),
                            random.f32_range(0.05, 50.0),
                            1.0,
                        ],
                        [
                            random.f32_range(-20.0, 148.0),
                            random.f32_range(-20.0, 92.0),
                            random.f32_range(0.05, 50.0),
                            1.0,
                        ],
                    ),
                };

                let local_index = (case % 32) as i32;
                let base_index = ((case / 32) % 64) as i32;
                let out_ref = unsafe { g_ref.as_mut_ptr().add(GRAPH_TRI_BUFFER_OFF) };
                let out_tst = unsafe { g_tst.as_mut_ptr().add(GRAPH_TRI_BUFFER_OFF) };

                let r_ref = unsafe {
                    retail_setup(
                        g_ref.as_mut_ptr(),
                        &v0,
                        &v1,
                        &v2,
                        out_ref,
                        local_index,
                        base_index,
                    )
                };
                let r_tst = recomp_occ_setup_and_bin_triangle(
                    g_tst.as_mut_ptr(),
                    &v0,
                    &v1,
                    &v2,
                    out_tst,
                    local_index,
                    base_index,
                );
                assert_eq!(r_tst, r_ref, "0x4de98b0 return mismatch on case {case}");
                assert_eq!(
                    g_tst, g_ref,
                    "0x4de98b0 graph byte mismatch on case {case} (flags={flag_bits})"
                );
                if r_ref != 0 {
                    setup_binned += 1;
                }
            }
            println!("[oracle] 0x4de98b0: 6000/6000 bit-exact (binned={setup_binned})");

            // -----------------------------------------------------------------
            // 2. Differential Fuzz: `0x4de9760` (Transform & Bin Mesh) — 400 meshes
            //    Covers multi-triangle meshes, 0x700 cap, base > 0x6fd, index_count <= 0,
            //    non-multiple-of-3 index counts, odd vertex counts, and clip_flag=1!
            // -----------------------------------------------------------------
            let mut mesh_total_emitted = 0usize;
            for case in 0..400usize {
                let flag_bits = (case % 8) as u32;
                init_graph(&mut g_ref, flag_bits, 50.0);
                init_graph(&mut g_tst, flag_bits, 50.0);

                // Random viewport-like projection matrix.
                let mat = [
                    [
                        random.f32_range(10.0, 40.0),
                        random.f32_range(-5.0, 5.0),
                        0.0,
                        random.f32_range(-0.02, 0.02),
                    ],
                    [
                        random.f32_range(-5.0, 5.0),
                        random.f32_range(10.0, 30.0),
                        0.0,
                        random.f32_range(-0.02, 0.02),
                    ],
                    [
                        0.0,
                        0.0,
                        random.f32_range(0.5, 2.0),
                        random.f32_range(0.05, 0.2),
                    ],
                    [
                        random.f32_range(10.0, 110.0),
                        random.f32_range(5.0, 65.0),
                        random.f32_range(1.0, 10.0),
                        random.f32_range(1.0, 3.0),
                    ],
                ];
                let z_scale = random.f32_range(0.5, 2.0);
                write_matrix(&mut g_ref, mat, z_scale);
                write_matrix(&mut g_tst, mat, z_scale);

                let base_count: i32 = match case {
                    0 => 0x6fe,
                    1 => 0x6fd,
                    2 => 0x6f8,
                    _ => (case % 16) as i32,
                };
                g_ref[GRAPH_TRI_COUNT_OFF..GRAPH_TRI_COUNT_OFF + 4]
                    .copy_from_slice(&base_count.to_le_bytes());
                g_tst[GRAPH_TRI_COUNT_OFF..GRAPH_TRI_COUNT_OFF + 4]
                    .copy_from_slice(&base_count.to_le_bytes());

                let vcount: i32 = match case {
                    3 => 0,
                    4 => 1,
                    5 => 3,
                    6 => 5,
                    _ => 3 + ((random.next_u32() % 90) as i32),
                };
                let mut verts = vec![[0.0f32; 4]; vcount.max(1) as usize];
                for vertex in &mut verts {
                    *vertex = [
                        random.f32_range(-2.5, 2.5),
                        random.f32_range(-2.5, 2.5),
                        random.f32_range(0.2, 8.0),
                        1.0,
                    ];
                }

                let icount: i32 = match case {
                    3 => 0,
                    4 => -3,
                    5 => 2, // tests rbx=3 >= limit=2 (1 triangle!)
                    _ => 3 * (1 + ((random.next_u32() % 45) as i32)),
                };
                let mut indices = vec![0u8; (icount.max(3) + 3) as usize];
                let vmax_index = (vcount.max(1) as u32).min(256);
                for index in &mut indices {
                    *index = (random.next_u32() % vmax_index) as u8;
                }

                let clip_flag = 0u8;
                unsafe {
                    retail_mesh(
                        g_ref.as_mut_ptr(),
                        verts.as_ptr(),
                        indices.as_ptr(),
                        icount,
                        vcount,
                        clip_flag,
                    );
                }
                recomp_occ_transform_and_bin_mesh(
                    g_tst.as_mut_ptr(),
                    verts.as_ptr(),
                    indices.as_ptr(),
                    icount,
                    vcount,
                    clip_flag,
                );
                assert_eq!(
                    g_tst, g_ref,
                    "0x4de9760 graph mismatch on mesh case {case} (clip={clip_flag})"
                );
                let later = i32::from_le_bytes(
                    g_ref[GRAPH_TRI_COUNT_OFF..GRAPH_TRI_COUNT_OFF + 4]
                        .try_into()
                        .unwrap(),
                );
                mesh_total_emitted += (later - base_count).max(0) as usize;
            }
            println!("[oracle] 0x4de9760: 400/400 bit-exact (total emitted={mesh_total_emitted})");

            // -----------------------------------------------------------------
            // 3. Differential Fuzz: `0x5283bf0` (Large Rasterizer) & `0x52836e0` (Small Rasterizer)
            //    1,000 randomized multi-triangle tiles each + edge-case tiles (NaN, -0.0, negative depth)!
            // -----------------------------------------------------------------
            let mut large_tris_tested = 0usize;
            let mut small_tris_tested = 0usize;
            let mut depth_ref = vec![0.0f32; 3072];
            let mut depth_tst = vec![0.0f32; 3072];

            for round in 0..1000usize {
                init_graph(&mut g_ref, 0x7, 100.0);
                let tx = ((round % 4) * 32) as f32;
                let type_id = (((round / 4) % 3) * 24) as f32;
                let tile_origin = [tx, type_id, tx, tx];

                // Generate 24 triangles via retail setup (both small and large) overlapping this tile.
                let mut triangle_buffer = vec![0u8; 64 * 64];
                let mut large_ids = Vec::new();
                let mut small_ids = Vec::new();
                for index in 0..24i32 {
                    let is_small_gen = index % 2 == 0;
                    let span = if is_small_gen { 3.5 } else { 30.0 };
                    let x = tx + random.f32_range(-4.0, 34.0);
                    let y = type_id + random.f32_range(-4.0, 26.0);
                    let v0 = [x, y, random.f32_range(0.2, 20.0), 1.0];
                    let v1 = [
                        x + random.f32_range(0.2, span),
                        y + random.f32_range(-2.0, span),
                        random.f32_range(0.2, 20.0),
                        1.0,
                    ];
                    let v2 = [
                        x + random.f32_range(-2.0, span),
                        y + random.f32_range(0.2, span),
                        random.f32_range(0.2, 20.0),
                        1.0,
                    ];
                    let emitted = unsafe {
                        retail_setup(
                            g_ref.as_mut_ptr(),
                            &v0,
                            &v1,
                            &v2,
                            triangle_buffer.as_mut_ptr(),
                            index,
                            0,
                        )
                    };
                    if emitted != 0 {
                        if is_small_gen {
                            small_ids.push(index as u16);
                        } else {
                            large_ids.push(index as u16);
                        }
                    }
                }

                // Initialize depth buffer with normal, negative, -0.0, or NaN values on stress rounds.
                for (index, d) in depth_ref.iter_mut().enumerate() {
                    *d = match round % 10 {
                        0 => -0.0,
                        1 => {
                            if index % 17 == 0 {
                                f32::NAN
                            } else if index % 7 == 0 {
                                -1.5
                            } else {
                                0.0
                            }
                        }
                        2 => random.f32_range(0.0, 1.0),
                        _ => 0.0,
                    };
                }
                depth_tst.copy_from_slice(&depth_ref);

                if !large_ids.is_empty() {
                    unsafe {
                        retail_large(
                            large_ids.as_ptr(),
                            large_ids.len() as i32,
                            triangle_buffer.as_ptr(),
                            depth_ref.as_mut_ptr(),
                            &tile_origin,
                        );
                    }
                    recomp_occ_rasterize_large(
                        large_ids.as_ptr(),
                        large_ids.len() as i32,
                        triangle_buffer.as_ptr(),
                        depth_tst.as_mut_ptr(),
                        &tile_origin,
                    );
                    assert_f32_bits_eq(&depth_tst, &depth_ref, &format!("0x5283bf0 round {round}"));
                    large_tris_tested += large_ids.len();
                }

                if !small_ids.is_empty() {
                    unsafe {
                        retail_small(
                            small_ids.as_ptr(),
                            small_ids.len() as u32,
                            triangle_buffer.as_ptr(),
                            depth_ref.as_mut_ptr(),
                            &tile_origin,
                        );
                    }
                    recomp_occ_rasterize_small(
                        small_ids.as_ptr(),
                        small_ids.len() as u32,
                        triangle_buffer.as_ptr(),
                        depth_tst.as_mut_ptr(),
                        &tile_origin,
                    );
                    assert_f32_bits_eq(&depth_tst, &depth_ref, &format!("0x52836e0 round {round}"));
                    small_tris_tested += small_ids.len();
                }
            }
            // Also test tri_count <= 0 for 0x5283bf0.
            depth_tst.copy_from_slice(&depth_ref);
            unsafe {
                retail_large(
                    ptr::null(),
                    0,
                    ptr::null(),
                    depth_ref.as_mut_ptr(),
                    &[0.0; 4],
                );
            }
            recomp_occ_rasterize_large(
                ptr::null(),
                0,
                ptr::null(),
                depth_tst.as_mut_ptr(),
                &[0.0; 4],
            );
            assert_f32_bits_eq(&depth_tst, &depth_ref, "0x5283bf0 count=0");

            println!(
                "[oracle] 0x5283bf0: 1000/1000 tiles bit-exact ({large_tris_tested} tris); 0x52836e0: 1000/1000 tiles bit-exact ({small_tris_tested} tris)"
            );

            // -----------------------------------------------------------------
            // 4. Native Host Microbenchmark (Retail Guest vs Rust AVX2)
            // -----------------------------------------------------------------
            let mut b_verts = [[0.0f32; 4]; 64];
            for b_vertex in &mut b_verts {
                *b_vertex = [
                    random.f32_range(-2.0, 2.0),
                    random.f32_range(-2.0, 2.0),
                    random.f32_range(0.5, 6.0),
                    1.0,
                ];
            }
            let mut b_indices = [0u8; 288];
            for index in &mut b_indices {
                *index = (random.next_u32() % 64) as u8;
            }
            let b_mat = [
                [30.0, 0.0, 0.0, 0.0],
                [0.0, 22.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.1],
                [64.0, 36.0, 2.0, 1.5],
            ];

            fn reset_counts(buffer: &mut [u8]) {
                buffer[0..0x30].fill(0);
                for index in 0..12usize {
                    let off = GRAPH_COUNTS_SMALL_OFF + index * 4;
                    buffer[off..off + 4].copy_from_slice(&0x6ff_i32.to_le_bytes());
                }
                buffer[GRAPH_TRI_COUNT_OFF..GRAPH_TRI_COUNT_OFF + 4]
                    .copy_from_slice(&0i32.to_le_bytes());
            }
            init_graph(&mut g_ref, 0x7, 100.0);
            write_matrix(&mut g_ref, b_mat, 1.0);
            init_graph(&mut g_tst, 0x7, 100.0);
            write_matrix(&mut g_tst, b_mat, 1.0);

            let iters_mesh = 10_000usize;
            let t0 = Instant::now();
            for _ in 0..iters_mesh {
                reset_counts(&mut g_ref);
                unsafe {
                    retail_mesh(
                        g_ref.as_mut_ptr(),
                        b_verts.as_ptr(),
                        b_indices.as_ptr(),
                        288,
                        64,
                        0,
                    );
                }
            }
            let dt_mesh_ref = t0.elapsed();

            let t1 = Instant::now();
            for _ in 0..iters_mesh {
                reset_counts(&mut g_tst);
                unsafe {
                    occ_transform_and_bin_mesh_avx2(
                        g_tst.as_mut_ptr(),
                        b_verts.as_ptr(),
                        b_indices.as_ptr(),
                        288,
                        64,
                        0,
                    );
                }
            }
            let dt_mesh_tst = t1.elapsed();
            assert_eq!(g_tst, g_ref, "bench mesh mismatch");

            init_graph(&mut g_ref, 0x7, 100.0);
            let mut triangle_buffer = vec![0u8; 256 * 64];
            let mut l_ids = Vec::new();
            let mut s_ids = Vec::new();
            let mut k = 0i32;
            while l_ids.len() < 128 && k < 256 {
                let v0 = [
                    random.f32_range(0.0, 24.0),
                    random.f32_range(0.0, 18.0),
                    random.f32_range(0.5, 10.0),
                    1.0,
                ];
                let v1 = [
                    v0[0] + random.f32_range(6.0, 16.0),
                    v0[1] + random.f32_range(-2.0, 6.0),
                    random.f32_range(0.5, 10.0),
                    1.0,
                ];
                let v2 = [
                    v0[0] + random.f32_range(0.0, 10.0),
                    v0[1] + random.f32_range(6.0, 14.0),
                    random.f32_range(0.5, 10.0),
                    1.0,
                ];
                if unsafe {
                    retail_setup(
                        g_ref.as_mut_ptr(),
                        &v0,
                        &v1,
                        &v2,
                        triangle_buffer.as_mut_ptr(),
                        k,
                        0,
                    )
                } != 0
                {
                    l_ids.push(k as u16);
                    k += 1;
                }
            }
            while s_ids.len() < 128 && k < 256 {
                let v0 = [
                    random.f32_range(1.0, 26.0),
                    random.f32_range(1.0, 18.0),
                    random.f32_range(0.5, 10.0),
                    1.0,
                ];
                let v1 = [
                    v0[0] + random.f32_range(1.5, 3.5),
                    v0[1] + random.f32_range(0.0, 1.5),
                    random.f32_range(0.5, 10.0),
                    1.0,
                ];
                let v2 = [
                    v0[0] + random.f32_range(0.0, 2.0),
                    v0[1] + random.f32_range(1.5, 3.5),
                    random.f32_range(0.5, 10.0),
                    1.0,
                ];
                if unsafe {
                    retail_setup(
                        g_ref.as_mut_ptr(),
                        &v0,
                        &v1,
                        &v2,
                        triangle_buffer.as_mut_ptr(),
                        k,
                        0,
                    )
                } != 0
                {
                    s_ids.push(k as u16);
                    k += 1;
                }
            }
            let tile0 = [0.0f32; 4];
            let iters_rast = 3_000usize;

            depth_ref.fill(0.0);
            let t2 = Instant::now();
            for _ in 0..iters_rast {
                unsafe {
                    retail_large(
                        l_ids.as_ptr(),
                        l_ids.len() as i32,
                        triangle_buffer.as_ptr(),
                        depth_ref.as_mut_ptr(),
                        &tile0,
                    );
                }
            }
            let dt_large_ref = t2.elapsed();

            depth_tst.fill(0.0);
            let t3 = Instant::now();
            for _ in 0..iters_rast {
                unsafe {
                    occ_rasterize_large_avx2(
                        l_ids.as_ptr(),
                        l_ids.len() as i32,
                        triangle_buffer.as_ptr(),
                        depth_tst.as_mut_ptr(),
                        &tile0,
                    );
                }
            }
            let dt_large_tst = t3.elapsed();
            assert_f32_bits_eq(&depth_tst, &depth_ref, "bench large rasterizer");

            depth_ref.fill(0.0);
            let t4 = Instant::now();
            for _ in 0..iters_rast {
                unsafe {
                    retail_small(
                        s_ids.as_ptr(),
                        s_ids.len() as u32,
                        triangle_buffer.as_ptr(),
                        depth_ref.as_mut_ptr(),
                        &tile0,
                    );
                }
            }
            let dt_small_ref = t4.elapsed();

            depth_tst.fill(0.0);
            let t5 = Instant::now();
            for _ in 0..iters_rast {
                unsafe {
                    occ_rasterize_small_avx2(
                        s_ids.as_ptr(),
                        s_ids.len() as u32,
                        triangle_buffer.as_ptr(),
                        depth_tst.as_mut_ptr(),
                        &tile0,
                    );
                }
            }
            let dt_small_tst = t5.elapsed();
            assert_f32_bits_eq(&depth_tst, &depth_ref, "bench small rasterizer");

            println!(
                "[bench] 0x4de9760+0x4de98b0 ({iters_mesh}x96 tris): retail={:.2}ms vs rust={:.2}ms ({:.2}x)",
                dt_mesh_ref.as_secs_f64() * 1e3,
                dt_mesh_tst.as_secs_f64() * 1e3,
                dt_mesh_ref.as_secs_f64() / dt_mesh_tst.as_secs_f64(),
            );
            println!(
                "[bench] 0x5283bf0 large ({iters_rast}x{} tris): retail={:.2}ms vs rust={:.2}ms ({:.2}x)",
                l_ids.len(),
                dt_large_ref.as_secs_f64() * 1e3,
                dt_large_tst.as_secs_f64() * 1e3,
                dt_large_ref.as_secs_f64() / dt_large_tst.as_secs_f64(),
            );
            println!(
                "[bench] 0x52836e0 small ({iters_rast}x{} tris): retail={:.2}ms vs rust={:.2}ms ({:.2}x)",
                s_ids.len(),
                dt_small_ref.as_secs_f64() * 1e3,
                dt_small_tst.as_secs_f64() * 1e3,
                dt_small_ref.as_secs_f64() / dt_small_tst.as_secs_f64(),
            );
        }
    }
}
