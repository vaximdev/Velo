//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Commands complete when submitted here.
//!
//! Mono 1024-sample convolution streams are computed on the CPU using
//! partitioned frequency-domain convolution with a 2048-point radix-2 FFT.
//! Unsupported stream kinds, channel counts, or block sizes output silence.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::audio::telemetry::DSP_BLOCKED;
use std::array;
use std::cell::UnsafeCell;
use std::env;
use std::f64::consts::PI;
use std::ffi::c_void;
use std::mem;
use std::panic;
use std::panic::AssertUnwindSafe;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicUsize, Ordering, fence};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use super::apu::workers::{Pool, Workers};
use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

const BLOCK_SIZE: usize = 1024;
const FFT_SIZE: usize = 2048;
const HALF_BINS: usize = 1024;
const FFT_LOG2: u32 = 11;
const IR_SENTINEL: u32 = 0xFFFF_ACE1;
// Unscaled 2048-point FFT + full Hermitian-symmetric IFFT sums to FFT_SIZE (not FFT_SIZE/2);
// 2.0 / FFT_SIZE doubled every reverb sample (+6 dB overdrive clipping).
const IFFT_SCALE: f32 = 1.0 / (FFT_SIZE as f32);

struct FftPlan {
    bit_rev: [u16; FFT_SIZE],
    fwd_re: Vec<f32>,
    fwd_im: Vec<f32>,
    inv_re: Vec<f32>,
    inv_im: Vec<f32>,
}

static FFT_PLAN: OnceLock<FftPlan> = OnceLock::new();

fn fft_plan() -> &'static FftPlan {
    FFT_PLAN.get_or_init(|| {
        let mut bit_rev = [0u16; FFT_SIZE];
        let shift = u16::BITS - FFT_LOG2;
        for index in 0..FFT_SIZE {
            bit_rev[index] = (index as u16).reverse_bits() >> shift;
        }
        let mut forward_re = Vec::with_capacity(FFT_SIZE - 1);
        let mut forward_im = Vec::with_capacity(FFT_SIZE - 1);
        let mut inv_re = Vec::with_capacity(FFT_SIZE - 1);
        let mut inv_im = Vec::with_capacity(FFT_SIZE - 1);
        for stage in 0..FFT_LOG2 {
            let half = 1usize << stage;
            let length = (half << 1) as f64;
            for index in 0..half {
                let angle = 2.0 * PI * (index as f64) / length;
                let (sin, cos) = angle.sin_cos();
                let (c, s) = (cos as f32, sin as f32);
                forward_re.push(c);
                forward_im.push(-s);
                inv_re.push(c);
                inv_im.push(s);
            }
        }
        FftPlan {
            bit_rev,
            fwd_re: forward_re,
            fwd_im: forward_im,
            inv_re,
            inv_im,
        }
    })
}

#[cfg(target_arch = "x86_64")]
fn has_avx2_fma() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma"))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn fft_butterfly_block_avx2(
    are: &mut [f32],
    aim: &mut [f32],
    bre: &mut [f32],
    bim: &mut [f32],
    wr: &[f32],
    wi: &[f32],
) {
    use std::arch::x86_64::*;
    let length = are
        .len()
        .min(aim.len())
        .min(bre.len())
        .min(bim.len())
        .min(wr.len())
        .min(wi.len());
    let mut k = 0usize;
    while k + 8 <= length {
        unsafe {
            let ar = _mm256_loadu_ps(are.as_ptr().add(k));
            let ai = _mm256_loadu_ps(aim.as_ptr().add(k));
            let br = _mm256_loadu_ps(bre.as_ptr().add(k));
            let bi = _mm256_loadu_ps(bim.as_ptr().add(k));
            let cr = _mm256_loadu_ps(wr.as_ptr().add(k));
            let ci = _mm256_loadu_ps(wi.as_ptr().add(k));
            // tr = br*cr - bi*ci, ti = br*ci + bi*cr
            let tr = _mm256_fnmadd_ps(bi, ci, _mm256_mul_ps(br, cr));
            let ti = _mm256_fmadd_ps(br, ci, _mm256_mul_ps(bi, cr));
            _mm256_storeu_ps(are.as_mut_ptr().add(k), _mm256_add_ps(ar, tr));
            _mm256_storeu_ps(aim.as_mut_ptr().add(k), _mm256_add_ps(ai, ti));
            _mm256_storeu_ps(bre.as_mut_ptr().add(k), _mm256_sub_ps(ar, tr));
            _mm256_storeu_ps(bim.as_mut_ptr().add(k), _mm256_sub_ps(ai, ti));
        }
        k += 8;
    }
    if k < length {
        fft_butterfly_block(
            &mut are[k..length],
            &mut aim[k..length],
            &mut bre[k..length],
            &mut bim[k..length],
            &wr[k..length],
            &wi[k..length],
        );
    }
}

const TILE_BINS: usize = 32;
const NUM_TILES: usize = HALF_BINS / TILE_BINS;

/// Cacheline-aligned 32-bin frequency tile (`128 B` real + `128 B` imag = `256 B` = 4 cachelines).
///
/// Laying out `ir_tiles` and `ring_tiles` as `[NUM_TILES][num_partitions]` (with `ring_head`
/// decrementing on write so lags `k = 0..num_partitions` map to two ascending linear runs
/// `[head..num_partitions]` and `[0..head]`) converts the inner MAC loop from four `+/-4 KiB`
/// page-strided streams into two contiguous forward streams (`+256 B` = four sequential `64 B`
/// cachelines per lag), eliminating Zen 5 4 KiB L1d set-aliasing and 32x per-block DTLB re-walks
/// while preserving bit-exact FMA accumulation order.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct FreqTile {
    re: [f32; TILE_BINS],
    im: [f32; TILE_BINS],
}

impl FreqTile {
    const ZERO: Self = Self {
        re: [0.0; TILE_BINS],
        im: [0.0; TILE_BINS],
    };
}

#[repr(C, align(64))]
struct AlignedFftBuf([f32; FFT_SIZE]);

const _: () = {
    assert!(HALF_BINS.is_multiple_of(TILE_BINS));
    assert!(TILE_BINS == 32);
    assert!(std::mem::offset_of!(FreqTile, re) == 0);
    assert!(std::mem::offset_of!(FreqTile, im) == TILE_BINS * mem::size_of::<f32>());
    assert!(mem::size_of::<FreqTile>() == 2 * TILE_BINS * mem::size_of::<f32>());
    assert!(mem::align_of::<FreqTile>() == 64);
    assert!(mem::align_of::<AlignedFftBuf>() == 64);
};

/// Cache-blocked AVX2+FMA partitioned complex MAC over 64B-aligned `FreqTile` slabs.
///
/// Snapshots each 32-bin tile of the forward FFT into `ring_tiles[t * P + head]`, streams
/// sequentially through `[head..P]` and `[0..head]` against `ir_tiles[t * P .. (t + 1) * P]`
/// using 8 YMM accumulators plus 3 YMM load registers (`ymm0..ymm10`, zero stack spills, zero EVEX),
/// and stores once in-place.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn convolve_tiles_avx2(
    ring_tiles: &mut [FreqTile],
    ir_tiles: &[FreqTile],
    head: usize,
    number_partitions: usize,
    lags: &[(usize, usize)],
    fft_re: &mut AlignedFftBuf,
    fft_im: &mut AlignedFftBuf,
) {
    use std::arch::x86_64::*;
    let total = NUM_TILES
        .checked_mul(number_partitions)
        .expect("tile count overflow");
    assert!(
        number_partitions > 0
            && head < number_partitions
            && ring_tiles.len() >= total
            && ir_tiles.len() >= total
            && lags
                .iter()
                .all(|&(item, this_item)| item < number_partitions && this_item < number_partitions)
    );

    for index in 0..NUM_TILES {
        let b = index * TILE_BINS;
        let tile_base = index * number_partitions;
        // SAFETY: `assert!` above proves `tile_base + num_partitions <= total <= len`,
        // `head < num_partitions`, and `b + 32 <= HALF_BINS < FFT_SIZE`. When `head == 0`,
        // `first_len == num_partitions` and `second_len == 0`, so `ir_ptr.add(first_len)`
        // forms a valid one-past-the-end pointer within/at the end of `ir_tiles` that is
        // never dereferenced (`k < 0` runs zero iterations). Both `FreqTile` and
        // `AlignedFftBuf` are `align(64)`, so every `8 * f32` (`32 B`) offset is 32-byte
        // aligned for `_mm256_load_ps` / `_mm256_store_ps`.
        unsafe {
            let ring_pointer = ring_tiles.as_mut_ptr().add(tile_base);
            let ir_pointer = ir_tiles.as_ptr().add(tile_base);

            let r_source = fft_re.0.as_ptr().add(b);
            let i_source = fft_im.0.as_ptr().add(b);
            let target = ring_pointer.add(head).cast::<f32>();
            let xr0 = _mm256_load_ps(r_source);
            let xr1 = _mm256_load_ps(r_source.add(8));
            let xr2 = _mm256_load_ps(r_source.add(16));
            let xr3 = _mm256_load_ps(r_source.add(24));
            let xi0 = _mm256_load_ps(i_source);
            let xi1 = _mm256_load_ps(i_source.add(8));
            let xi2 = _mm256_load_ps(i_source.add(16));
            let xi3 = _mm256_load_ps(i_source.add(24));
            _mm256_store_ps(target, xr0);
            _mm256_store_ps(target.add(8), xr1);
            _mm256_store_ps(target.add(16), xr2);
            _mm256_store_ps(target.add(24), xr3);
            _mm256_store_ps(target.add(32), xi0);
            _mm256_store_ps(target.add(40), xi1);
            _mm256_store_ps(target.add(48), xi2);
            _mm256_store_ps(target.add(56), xi3);

            let mut ar0 = _mm256_setzero_ps();
            let mut ai0 = _mm256_setzero_ps();
            let mut ar1 = _mm256_setzero_ps();
            let mut ai1 = _mm256_setzero_ps();
            let mut ar2 = _mm256_setzero_ps();
            let mut ai2 = _mm256_setzero_ps();
            let mut ar3 = _mm256_setzero_ps();
            let mut ai3 = _mm256_setzero_ps();

            let r_const = ring_pointer.cast_const();
            for &(item, this_item) in lags {
                let rf = r_const.add(item).cast::<f32>();
                let hf = ir_pointer.add(this_item).cast::<f32>();
                macro_rules! tile_cmac {
                    ($ar:ident, $ai:ident, $o:expr) => {{
                        let xr = _mm256_load_ps(rf.add($o));
                        let xi = _mm256_load_ps(rf.add(TILE_BINS + $o));
                        let hr = _mm256_load_ps(hf.add($o));
                        let hi = _mm256_load_ps(hf.add(TILE_BINS + $o));
                        $ar = _mm256_fmadd_ps(xr, hr, $ar);
                        $ar = _mm256_fnmadd_ps(xi, hi, $ar);
                        $ai = _mm256_fmadd_ps(xr, hi, $ai);
                        $ai = _mm256_fmadd_ps(xi, hr, $ai);
                    }};
                }
                tile_cmac!(ar0, ai0, 0);
                tile_cmac!(ar1, ai1, 8);
                tile_cmac!(ar2, ai2, 16);
                tile_cmac!(ar3, ai3, 24);
            }

            let r_target = fft_re.0.as_mut_ptr().add(b);
            let i_target = fft_im.0.as_mut_ptr().add(b);
            _mm256_store_ps(r_target, ar0);
            _mm256_store_ps(i_target, ai0);
            _mm256_store_ps(r_target.add(8), ar1);
            _mm256_store_ps(i_target.add(8), ai1);
            _mm256_store_ps(r_target.add(16), ar2);
            _mm256_store_ps(i_target.add(16), ai2);
            _mm256_store_ps(r_target.add(24), ar3);
            _mm256_store_ps(i_target.add(24), ai3);
        }
    }
}

fn convolve_tiles_scalar(
    ring_tiles: &mut [FreqTile],
    ir_tiles: &[FreqTile],
    head: usize,
    number_partitions: usize,
    lags: &[(usize, usize)],
    fft_re: &mut AlignedFftBuf,
    fft_im: &mut AlignedFftBuf,
) {
    let total = NUM_TILES
        .checked_mul(number_partitions)
        .expect("tile count overflow");
    assert!(
        number_partitions > 0
            && head < number_partitions
            && ring_tiles.len() >= total
            && ir_tiles.len() >= total
    );
    for index in 0..NUM_TILES {
        let b = index * TILE_BINS;
        let tile_base = index * number_partitions;
        let ring_slab = &mut ring_tiles[tile_base..tile_base + number_partitions];
        let ir_slab = &ir_tiles[tile_base..tile_base + number_partitions];

        ring_slab[head]
            .re
            .copy_from_slice(&fft_re.0[b..b + TILE_BINS]);
        ring_slab[head]
            .im
            .copy_from_slice(&fft_im.0[b..b + TILE_BINS]);

        let mut acc_re = [0.0f32; TILE_BINS];
        let mut acc_im = [0.0f32; TILE_BINS];
        for &(item, this_item) in lags {
            let (x, h) = (&ring_slab[item], &ir_slab[this_item]);
            for this_index in 0..TILE_BINS {
                let (xr, xi, status_code, high) = (
                    x.re[this_index],
                    x.im[this_index],
                    h.re[this_index],
                    h.im[this_index],
                );
                acc_re[this_index] += xr * status_code - xi * high;
                acc_im[this_index] += xr * high + xi * status_code;
            }
        }

        fft_re.0[b..b + TILE_BINS].copy_from_slice(&acc_re);
        fft_im.0[b..b + TILE_BINS].copy_from_slice(&acc_im);
    }
}

#[inline(always)]
fn fft_butterfly_block(
    are: &mut [f32],
    aim: &mut [f32],
    bre: &mut [f32],
    bim: &mut [f32],
    wr: &[f32],
    wi: &[f32],
) {
    let length = are
        .len()
        .min(aim.len())
        .min(bre.len())
        .min(bim.len())
        .min(wr.len())
        .min(wi.len());
    let are = &mut are[..length];
    let aim = &mut aim[..length];
    let bre = &mut bre[..length];
    let bim = &mut bim[..length];
    let wr = &wr[..length];
    let wi = &wi[..length];
    for index in 0..length {
        let (ar, ai) = (are[index], aim[index]);
        let (br, bi) = (bre[index], bim[index]);
        let (cr, ci) = (wr[index], wi[index]);
        let tr = br * cr - bi * ci;
        let ti = br * ci + bi * cr;
        are[index] = ar + tr;
        aim[index] = ai + ti;
        bre[index] = ar - tr;
        bim[index] = ai - ti;
    }
}

/// In-place radix-2 DIT FFT over split real/imaginary arrays (unnormalized for
/// both forward and inverse) with explicit AVX2+FMA dispatch for wide stages.
fn fft(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE], inverse: bool, folded: bool) {
    let chosen_plan = fft_plan();
    let (tw_re, tw_im) = if inverse {
        (chosen_plan.inv_re.as_slice(), chosen_plan.inv_im.as_slice())
    } else {
        (chosen_plan.fwd_re.as_slice(), chosen_plan.fwd_im.as_slice())
    };
    if folded {
        fft_folded_head(re, im, &chosen_plan.bit_rev, tw_re, tw_im);
    } else {
        fft_head(re, im, &chosen_plan.bit_rev, tw_re, tw_im);
    }
    fft_tail(re, im, tw_re, tw_im);
}

fn fft_head(
    re: &mut [f32; FFT_SIZE],
    im: &mut [f32; FFT_SIZE],
    bit_rev: &[u16; FFT_SIZE],
    tw_re: &[f32],
    tw_im: &[f32],
) {
    for index in 0..FFT_SIZE {
        let j = bit_rev[index] as usize;
        if index < j {
            re.swap(index, j);
            im.swap(index, j);
        }
    }
    // Stage 0 (half = 1): twiddle is (1.0, 0.0).
    for (rc, ic) in re.chunks_exact_mut(2).zip(im.chunks_exact_mut(2)) {
        let (ar, br) = (rc[0], rc[1]);
        let (ai, bi) = (ic[0], ic[1]);
        rc[0] = ar + br;
        rc[1] = ar - br;
        ic[0] = ai + bi;
        ic[1] = ai - bi;
    }
    // Stage 1 (half = 2): two butterflies per 4-element block.
    let (c0r, c0i, c1r, c1i) = (tw_re[1], tw_im[1], tw_re[2], tw_im[2]);
    for (rc, ic) in re.chunks_exact_mut(4).zip(im.chunks_exact_mut(4)) {
        let (t0r, t0i) = (rc[2] * c0r - ic[2] * c0i, rc[2] * c0i + ic[2] * c0r);
        let (t1r, t1i) = (rc[3] * c1r - ic[3] * c1i, rc[3] * c1i + ic[3] * c1r);
        let (a0r, a0i, a1r, a1i) = (rc[0], ic[0], rc[1], ic[1]);
        rc[0] = a0r + t0r;
        ic[0] = a0i + t0i;
        rc[2] = a0r - t0r;
        ic[2] = a0i - t0i;
        rc[1] = a1r + t1r;
        ic[1] = a1i + t1i;
        rc[3] = a1r - t1r;
        ic[3] = a1i - t1i;
    }
}

fn fft_folded_head(
    re: &mut [f32; FFT_SIZE],
    im: &mut [f32; FFT_SIZE],
    bit_rev: &[u16; FFT_SIZE],
    tw_re: &[f32],
    tw_im: &[f32],
) {
    let (xr, xi) = (*re, *im);
    let (c0r, c0i, c1r, c1i) = (tw_re[1], tw_im[1], tw_re[2], tw_im[2]);
    for (index, (rc, ic)) in re
        .chunks_exact_mut(4)
        .zip(im.chunks_exact_mut(4))
        .enumerate()
    {
        let source: [usize; 4] = array::from_fn(|m| bit_rev[4 * index + m] as usize);
        let (s0r, s0i) = (xr[source[0]] + xr[source[1]], xi[source[0]] + xi[source[1]]);
        let (s1r, s1i) = (xr[source[0]] - xr[source[1]], xi[source[0]] - xi[source[1]]);
        let (s2r, s2i) = (xr[source[2]] + xr[source[3]], xi[source[2]] + xi[source[3]]);
        let (s3r, s3i) = (xr[source[2]] - xr[source[3]], xi[source[2]] - xi[source[3]]);
        let (t0r, t0i) = (s2r * c0r - s2i * c0i, s2r * c0i + s2i * c0r);
        let (t1r, t1i) = (s3r * c1r - s3i * c1i, s3r * c1i + s3i * c1r);
        rc[0] = s0r + t0r;
        ic[0] = s0i + t0i;
        rc[2] = s0r - t0r;
        ic[2] = s0i - t0i;
        rc[1] = s1r + t1r;
        ic[1] = s1i + t1i;
        rc[3] = s1r - t1r;
        ic[3] = s1i - t1i;
    }
}

fn fft_tail(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE], tw_re: &[f32], tw_im: &[f32]) {
    #[cfg(target_arch = "x86_64")]
    let avx2 = has_avx2_fma();
    for stage in 2..FFT_LOG2 {
        let half = 1usize << stage;
        let step = half << 1;
        let wr = &tw_re[(half - 1)..(half - 1 + half)];
        let wi = &tw_im[(half - 1)..(half - 1 + half)];
        for (rc, ic) in re.chunks_exact_mut(step).zip(im.chunks_exact_mut(step)) {
            let (are, bre) = rc.split_at_mut(half);
            let (aim, bim) = ic.split_at_mut(half);
            #[cfg(target_arch = "x86_64")]
            if avx2 && half >= 8 {
                // SAFETY: AVX2+FMA verified by `has_avx2_fma()`.
                unsafe { fft_butterfly_block_avx2(are, aim, bre, bim, wr, wi) };
                continue;
            }
            fft_butterfly_block(are, aim, bre, bim, wr, wi);
        }
    }
}

fn gain_ramp_scalar(spectrum: &[f32], output: &mut [f32], begin: f32, step: f32) {
    for (index, (target, &re)) in output[..BLOCK_SIZE]
        .iter_mut()
        .zip(&spectrum[BLOCK_SIZE..FFT_SIZE])
        .enumerate()
    {
        let gain = begin + step * (index as f32);
        *target = re * IFFT_SCALE * gain;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn gain_ramp_avx2(spectrum: &[f32; FFT_SIZE], output: &mut [f32], begin: f32, step: f32) {
    use std::arch::x86_64::*;
    let lanes = _mm256_setr_ps(0., 1., 2., 3., 4., 5., 6., 7.);
    let (begin, step, factor) = (
        _mm256_set1_ps(begin),
        _mm256_set1_ps(step),
        _mm256_set1_ps(IFFT_SCALE),
    );
    let samples = spectrum[BLOCK_SIZE..].as_chunks::<8>().0;
    let outputs = output[..BLOCK_SIZE].as_chunks_mut::<8>().0;
    for (this_index, (source, target)) in samples.iter().zip(outputs).enumerate() {
        let index = _mm256_add_ps(lanes, _mm256_set1_ps((8 * this_index) as f32));
        let gain = _mm256_add_ps(begin, _mm256_mul_ps(step, index));
        unsafe {
            let scaled = _mm256_mul_ps(_mm256_loadu_ps(source.as_ptr()), factor);
            _mm256_storeu_ps(target.as_mut_ptr(), _mm256_mul_ps(scaled, gain));
        }
    }
}

struct ConvolutionState {
    ir_tiles: Box<[FreqTile]>,
    ring_tiles: Box<[FreqTile]>,
    ir_live: Box<[bool]>,
    ir_finite: bool,
    ring_live: Box<[bool]>,
    lags: Vec<(usize, usize)>,
    num_partitions: usize,
    ring_head: usize,
    fft_re: Box<AlignedFftBuf>,
    fft_im: Box<AlignedFftBuf>,
    silent_blocks: usize,
    #[cfg(test)]
    skipped_blocks: usize,
}

impl ConvolutionState {
    /// Parses a partitioned frequency-domain IR for mono 1024-sample convolution.
    fn from_desc(descriptor: &StreamDesc) -> Option<Self> {
        let (category, frames, channels, ir_floats, ir) = (
            descriptor.kind,
            descriptor.frames,
            descriptor.channels,
            descriptor.ir_floats,
            descriptor.ir,
        );
        if category != CONVOLUTION || channels != 1 || frames != BLOCK_SIZE as u32 || ir.is_null() {
            return None;
        }
        let mut number_partitions = (ir_floats as usize) / FFT_SIZE;
        if number_partitions == 0 {
            return None;
        }
        // SAFETY: `ir` is non-null and the title provides at least `ir_floats` f32 values.
        let ir_slice = unsafe { slice::from_raw_parts(ir, number_partitions * FFT_SIZE) };
        if ir_slice[(number_partitions - 1) * FFT_SIZE].to_bits() == IR_SENTINEL {
            number_partitions -= 1;
        }
        if number_partitions == 0 {
            return None;
        }
        let total_tiles = NUM_TILES.checked_mul(number_partitions)?;
        let mut ir_tiles = vec![FreqTile::ZERO; total_tiles].into_boxed_slice();
        let mut ir_live = vec![false; number_partitions].into_boxed_slice();
        let mut ir_finite = true;
        for index in 0..number_partitions {
            let piece = &ir_slice[index * FFT_SIZE..(index + 1) * FFT_SIZE];
            let bins = &piece[..2 * HALF_BINS];
            ir_live[index] = bins.iter().any(|&bin| bin != 0.0);
            ir_finite &= bins.iter().all(|bin| bin.is_finite());
            for this_index in 0..NUM_TILES {
                let tile = &mut ir_tiles[this_index * number_partitions + index];
                let base_bin = this_index * TILE_BINS;
                for item in 0..TILE_BINS {
                    let b = base_bin + item;
                    tile.re[item] = piece[2 * b];
                    tile.im[item] = piece[2 * b + 1];
                }
            }
        }
        Some(Self {
            ir_tiles,
            ring_tiles: vec![FreqTile::ZERO; total_tiles].into_boxed_slice(),
            ir_live,
            ir_finite,
            ring_live: vec![false; number_partitions].into_boxed_slice(),
            lags: Vec::with_capacity(number_partitions),
            num_partitions: number_partitions,
            ring_head: 0,
            fft_re: Box::new(AlignedFftBuf([0.0; FFT_SIZE])),
            fft_im: Box::new(AlignedFftBuf([0.0; FFT_SIZE])),
            silent_blocks: 0,
            #[cfg(test)]
            skipped_blocks: 0,
        })
    }

    fn process(&mut self, input: &[f32], output: &mut [f32], gains: [f32; 2]) {
        self.process_with_simd(input, output, gains, true);
    }

    #[inline(always)]
    fn process_with_simd(
        &mut self,
        input: &[f32],
        output: &mut [f32],
        gains: [f32; 2],
        allow_avx2: bool,
    ) {
        self.process_with_options(
            input,
            output,
            gains,
            allow_avx2,
            dsp_silence_skip_enabled(),
            dsp_fast_enabled(),
        );
    }

    fn collect_lags(&mut self, head: usize, sparse: bool) {
        let first_length = self.num_partitions - head;
        self.lags.clear();
        for index in 0..self.num_partitions {
            let r = if index < first_length {
                head + index
            } else {
                index - first_length
            };
            let dead = !self.ir_live[index] || (self.ir_finite && !self.ring_live[r]);
            if !(sparse && dead) {
                self.lags.push((r, index));
            }
        }
    }

    #[inline(always)]
    fn process_with_options(
        &mut self,
        input: &[f32],
        output: &mut [f32],
        gains: [f32; 2],
        allow_avx2: bool,
        silence_skip: bool,
        fast: bool,
    ) {
        let is_silent = silence_skip
            && input[..BLOCK_SIZE]
                .iter()
                .all(|&item| !item.is_finite() || item == 0.0);

        let head = if self.ring_head == 0 {
            self.num_partitions - 1
        } else {
            self.ring_head - 1
        };

        if is_silent {
            self.ring_head = head;
            self.ring_live[head] = false;
            if self.silent_blocks >= self.num_partitions {
                #[cfg(test)]
                {
                    self.skipped_blocks += 1;
                }
                output[..BLOCK_SIZE].fill(0.0);
                return;
            }
            self.silent_blocks += 1;
            self.fft_re.0[..HALF_BINS].fill(0.0);
            self.fft_im.0[..HALF_BINS].fill(0.0);
        } else {
            self.silent_blocks = 0;
            let mut alive = false;
            // A single NaN or infinity would contaminate every FFT bin and stay
            // in the partition ring for the entire impulse response.
            for (target, &sample) in self.fft_re.0[..BLOCK_SIZE]
                .iter_mut()
                .zip(&input[..BLOCK_SIZE])
            {
                *target = if sample.is_finite() { sample } else { 0.0 };
                alive |= *target != 0.0;
            }
            if fast && !alive {
                self.fft_re.0[..HALF_BINS].fill(0.0);
                self.fft_im.0[..HALF_BINS].fill(0.0);
            } else {
                self.fft_re.0[BLOCK_SIZE..].fill(0.0);
                self.fft_im.0.fill(0.0);
                fft(&mut self.fft_re.0, &mut self.fft_im.0, false, fast);
            }
            self.ring_head = head;
            self.ring_live[head] = alive;
        }
        self.collect_lags(head, fast);

        #[cfg(target_arch = "x86_64")]
        let used_avx2 = if allow_avx2 && has_avx2_fma() {
            // SAFETY: AVX2+FMA verified; `ring_tiles` and `ir_tiles` hold `NUM_TILES * num_partitions` tiles.
            unsafe {
                convolve_tiles_avx2(
                    &mut self.ring_tiles,
                    &self.ir_tiles,
                    head,
                    self.num_partitions,
                    &self.lags,
                    &mut self.fft_re,
                    &mut self.fft_im,
                );
            }
            true
        } else {
            false
        };
        #[cfg(not(target_arch = "x86_64"))]
        let used_avx2 = {
            let _ = allow_avx2;
            false
        };

        if !used_avx2 {
            convolve_tiles_scalar(
                &mut self.ring_tiles,
                &self.ir_tiles,
                head,
                self.num_partitions,
                &self.lags,
                &mut self.fft_re,
                &mut self.fft_im,
            );
        }

        if fast && self.lags.is_empty() {
            self.fft_re.0[BLOCK_SIZE..].fill(0.0);
        } else {
            self.fft_re.0[HALF_BINS] = 0.0;
            self.fft_im.0[HALF_BINS] = 0.0;
            for index in 1..HALF_BINS {
                self.fft_re.0[FFT_SIZE - index] = self.fft_re.0[index];
                self.fft_im.0[FFT_SIZE - index] = -self.fft_im.0[index];
            }
            fft(&mut self.fft_re.0, &mut self.fft_im.0, true, fast);
        }

        let gain_start = gains[0];
        let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
        #[cfg(target_arch = "x86_64")]
        if fast && allow_avx2 && has_avx2_fma() {
            unsafe { gain_ramp_avx2(&self.fft_re.0, output, gain_start, gain_step) };
            return;
        }
        gain_ramp_scalar(&self.fft_re.0, output, gain_start, gain_step);
    }
}

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: u32,
    completed: u32,
    reserved: u32,
    result: HRESULT,
}

fn parse_dsp_toggle(contents: Option<&str>) -> Option<bool> {
    let trim_result = contents?.trim();
    if trim_result.is_empty() {
        return None;
    }
    if trim_result == "1"
        || trim_result.eq_ignore_ascii_case("true")
        || trim_result.eq_ignore_ascii_case("on")
        || trim_result.eq_ignore_ascii_case("yes")
    {
        Some(true)
    } else if trim_result == "0"
        || trim_result.eq_ignore_ascii_case("false")
        || trim_result.eq_ignore_ascii_case("off")
        || trim_result.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

fn dsp_ahead_override() -> Option<bool> {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| parse_dsp_toggle(env::var("VELO_DSP_AHEAD").ok().as_deref()))
}

/// Runtime toggle for offloading mono convolution DSP work onto a dedicated
/// background worker thread (`VELO_DSP_AHEAD=1|0` overrides; otherwise
/// `VELO_ASYNC_DSP=0` runs synchronously).
fn async_dsp_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let ahead = dsp_ahead_override();
        let on = if let Some(this_ahead) = ahead {
            this_ahead
        } else {
            !matches!(
                std::env::var("VELO_ASYNC_DSP")
                    .ok()
                    .map(|v| v.trim().to_ascii_lowercase())
                    .as_deref(),
                Some("0" | "false" | "off" | "no")
            )
        };
        tracing::info!(
            async_dsp = on,
            dsp_ahead = ?ahead,
            "audio DSP: execution mode selected (VELO_DSP_AHEAD / VELO_ASYNC_DSP)"
        );
        on
    })
}

fn default_on_setting(contents: Option<&str>) -> bool {
    parse_dsp_toggle(contents).unwrap_or(true)
}

fn dsp_fast_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = default_on_setting(env::var("VELO_DSP_FAST").ok().as_deref());
        if on {
            tracing::info!(
                dsp_fast = on,
                "audio DSP: sparse convolution fast path enabled (VELO_DSP_FAST)"
            );
        }
        on
    })
}

fn dsp_silence_skip_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = default_on_setting(env::var("VELO_DSP_SILENCE_SKIP").ok().as_deref());
        if on {
            tracing::info!(
                dsp_silence_skip = on,
                "audio DSP: convolution silence-skip enabled (VELO_DSP_SILENCE_SKIP)"
            );
        }
        on
    })
}

struct AsyncConv {
    worker_key: usize,
    conv: Mutex<Option<ConvolutionState>>,
    /// Reusable snapshot buffer of the submitted block's input samples (only
    /// written when `pending == 0`, read by the worker while `pending == 1`).
    input_copy: UnsafeCell<Box<[f32; BLOCK_SIZE]>>,
    pending: Mutex<bool>,
    done: Condvar,
}

// SAFETY: `input_copy` is strictly serialized by `pending` (producer writes
// only while `pending == false`, worker reads only while `pending == true`),
// and `conv` is behind its own `Mutex`.
unsafe impl Send for AsyncConv {}
unsafe impl Sync for AsyncConv {}

impl AsyncConv {
    fn wait_idle(&self) -> Option<Duration> {
        let mut waiting = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !*waiting {
            return None;
        }
        let begin = std::time::Instant::now();
        while *waiting {
            waiting = self
                .done
                .wait(waiting)
                .unwrap_or_else(|error| error.into_inner());
        }
        Some(begin.elapsed())
    }
}

struct DspJob {
    state: Arc<AsyncConv>,
    output: usize,
    gains: [f32; 2],
    status: usize,
    ticket: u32,
}

fn dsp_pool() -> &'static Workers<DspJob> {
    static POOL: OnceLock<Workers<DspJob>> = OnceLock::new();
    POOL.get_or_init(|| Workers::new(Pool::Dsp, run_dsp_job))
}

fn run_convolution_with(
    conv: &mut Option<ConvolutionState>,
    output: &mut [f32],
    run: impl FnOnce(&mut ConvolutionState, &mut [f32]),
) -> HRESULT {
    let Some(this_conv) = conv.as_mut() else {
        output.fill(0.0);
        return S_OK;
    };
    let ran = panic::catch_unwind(AssertUnwindSafe(|| run(this_conv, output)));
    if ran.is_err() {
        tracing::error!(
            "audio DSP: convolution panicked; outputting silence and disabling stream reverb"
        );
        output.fill(0.0);
        *conv = None;
        return E_FAIL;
    }
    S_OK
}

fn run_convolution(
    conv: &mut Option<ConvolutionState>,
    input: &[f32; BLOCK_SIZE],
    output: &mut [f32],
    gains: [f32; 2],
) -> HRESULT {
    run_convolution_with(conv, output, |c, out| c.process(input, out, gains))
}

fn run_dsp_job(task: DspJob) {
    {
        let mut conv = task
            .state
            .conv
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // SAFETY: `pending == true` guarantees exclusive read of `input_copy`;
        // `output` and `status` remain live until `XDspDeactivate` waits for `pending == false`.
        unsafe {
            let input = &*task.state.input_copy.get();
            let output = slice::from_raw_parts_mut(task.output as *mut f32, BLOCK_SIZE);
            let result = run_convolution(&mut conv, input, output, task.gains);
            let status = &mut *(task.status as *mut Status);
            ptr::write_volatile(&mut status.result, result);
            fence(Ordering::Release);
            ptr::write_volatile(&mut status.completed, task.ticket);
        }
    }
    {
        let mut this_pending = task
            .state
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *this_pending = false;
        task.state.done.notify_all();
    }
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<Status>,
    convolution: Option<Arc<AsyncConv>>,
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    output: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if output.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { output.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected
    // once, after its streams.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(descriptor: &StreamDesc) -> bool {
    let (category, options, frames, channels) = (
        descriptor.kind,
        descriptor.options,
        descriptor.frames,
        descriptor.channels,
    );
    let shape = if category == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    descriptor: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || descriptor.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let descriptor = unsafe { &*descriptor };
    if !valid(descriptor) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (
        descriptor.kind,
        descriptor.options,
        descriptor.frames,
        descriptor.channels,
    );
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|error| error.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    let updated = Box::new(Stream {
        dsp,
        frames: descriptor.frames,
        channels: descriptor.channels,
        status: Box::new(Status {
            submitted: 0,
            completed: 0,
            reserved: 0,
            result: S_OK,
        }),
        convolution: ConvolutionState::from_desc(descriptor).map(|item| {
            static NEXT_WORKER_KEY: AtomicUsize = AtomicUsize::new(0);
            Arc::new(AsyncConv {
                worker_key: NEXT_WORKER_KEY.fetch_add(1, Ordering::Relaxed),
                conv: Mutex::new(Some(item)),
                input_copy: UnsafeCell::new(Box::new([0.0f32; BLOCK_SIZE])),
                pending: Mutex::new(false),
                done: Condvar::new(),
            })
        }),
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(&*updated.status);
        stream.write(Box::into_raw(updated));
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    if let Some(conv) = &stream.convolution {
        let _ = conv.wait_idle();
    }
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|error| error.into_inner()) -= 1;
    S_OK
}

/// Processes one block and publishes completion: mono 1024-sample convolution
/// runs asynchronously on a background worker thread (unless `VELO_ASYNC_DSP=0`);
/// unsupported modes write silence synchronously.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (stream, command) = unsafe { (&mut *stream, &*command) };
    // The previous job can still write to the title's PCM and this status
    // block. Wait before borrowing either, even for a blank submission.
    if let Some(conv) = stream.convolution.as_ref()
        && let Some(wait) = conv.wait_idle()
    {
        DSP_BLOCKED.record(wait.as_micros() as u64);
    }
    let status = &mut *stream.status;
    let following = status.submitted.wrapping_add(1);
    let mut result = S_OK;
    if !command.output.is_null()
        && let Some(async_conv) = stream.convolution.as_ref()
        && !command.input.is_null()
    {
        if async_dsp_enabled() {
            // SAFETY: `pending == false` after `wait_idle`; `command.input` holds
            // `BLOCK_SIZE` f32 samples.
            unsafe {
                let source = slice::from_raw_parts(command.input, BLOCK_SIZE);
                (*async_conv.input_copy.get()).copy_from_slice(source);
                ptr::write_volatile(&mut status.submitted, following);
            }
            if !ticket.is_null() {
                // SAFETY: optional out parameter.
                unsafe { ticket.write(following) };
            }
            {
                let mut this_pending = async_conv
                    .pending
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                *this_pending = true;
            }
            let task = DspJob {
                state: Arc::clone(async_conv),
                output: command.output as usize,
                gains: command.gains,
                status: status as *mut Status as usize,
                ticket: following,
            };
            if let Err(task) = dsp_pool().send(async_conv.worker_key, task) {
                run_dsp_job(task);
            }
            return S_OK;
        }
        // The title can convolve in place (`input == output`). Finish reading
        // its input into a private copy before borrowing any output samples.
        // SAFETY: synchronous submission keeps the full input block live.
        let inline = unsafe { command.input.cast::<[f32; BLOCK_SIZE]>().read_unaligned() };
        let mut conv = async_conv
            .conv
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // SAFETY: `command.output` holds one `BLOCK_SIZE` block and `inline` is private.
        let output = unsafe { slice::from_raw_parts_mut(command.output, BLOCK_SIZE) };
        result = run_convolution(&mut conv, &inline, output, command.gains);
    } else if !command.output.is_null() {
        let samples = (stream.frames * stream.channels) as usize;
        // SAFETY: the title's output buffer holds one block of the stream.
        unsafe { ptr::write_bytes(command.output, 0, samples) };
    }
    // SAFETY: the status block is read by title code on other threads; the
    // release fence ensures output samples are visible before `completed`.
    unsafe {
        ptr::write_volatile(&mut status.submitted, following);
        ptr::write_volatile(&mut status.result, result);
        fence(Ordering::Release);
        ptr::write_volatile(&mut status.completed, following);
    }
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(following) };
    }
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;
    use std::slice;

    fn make_desc(category: u32, frames: u32, channels: u32, ir: &[f32]) -> StreamDesc {
        StreamDesc {
            kind: category,
            options: 0,
            frames,
            channels,
            ir_floats: ir.len() as u32,
            ir: if ir.is_empty() {
                ptr::null()
            } else {
                ir.as_ptr()
            },
        }
    }

    #[test]
    fn convolution_bin_scale_and_gain_ramp() {
        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;

        let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&descriptor).expect("mono 1024 convolution");

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        let mut output = vec![0.0f32; BLOCK_SIZE];

        conv.process(&input, &mut output, [0.25, 0.75]);

        for (index, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + index) as f32;
            let gain = 0.25 + 0.5 * (index as f32 / BLOCK_SIZE as f32);
            let expected = 2.0
                * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos()
                * IFFT_SCALE
                * gain;
            assert!(
                (sample - expected).abs() < 1e-5,
                "sample {index}: got {sample}, expected {expected}"
            );
        }
    }

    #[test]
    fn ir_sentinel_skips_final_partition() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[FFT_SIZE] = f32::from_bits(IR_SENTINEL);
        ir[FFT_SIZE + 2 * 4] = 1.0;

        let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&descriptor).expect("1 valid partition remains");
        assert_eq!(conv.num_partitions, 1);

        let mut impulse = vec![0.0f32; BLOCK_SIZE];
        impulse[0] = 1.0;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let mut output = vec![1.0f32; BLOCK_SIZE];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&this_output| this_output.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&this_output| this_output.abs() < 1e-6));

        let mut only_sentinel = vec![0.0f32; FFT_SIZE];
        only_sentinel[0] = f32::from_bits(IR_SENTINEL);
        let empty_descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &only_sentinel);
        assert!(ConvolutionState::from_desc(&empty_descriptor).is_none());
    }

    #[test]
    fn spectrum_ring_delays_by_partition() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[FFT_SIZE + 2 * 4] = 1.0;

        let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&descriptor).expect("2-partition convolution");

        let mut impulse = vec![0.0f32; BLOCK_SIZE];
        impulse[0] = 1.0;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let mut output = vec![0.0f32; BLOCK_SIZE];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&this_output| this_output.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        for (index, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + index) as f32;
            let expected =
                2.0 * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos() * IFFT_SCALE;
            assert!(
                (sample - expected).abs() < 1e-5,
                "delayed sample {index}: got {sample}, expected {expected}"
            );
        }

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&this_output| this_output.abs() < 1e-6));
    }

    #[test]
    fn unsupported_modes_output_silence_and_publish_completion() {
        let mut dsp_memory = vec![0u8; 0x1_0000];
        let mut dsp = ptr::null_mut();
        let status_code = XDspConnectWithMaximumStreamLimit(
            dsp_memory.as_mut_ptr().cast(),
            dsp_memory.len() as u32,
            1,
            4,
            2,
            &mut dsp,
        );
        assert_eq!(status_code, S_OK);
        assert!(!dsp.is_null());

        for (category, channels) in [(CONVOLUTION, 2), (2, 1)] {
            let descriptor = make_desc(category, BLOCK_SIZE as u32, channels, &[]);
            let mut status_pointer = ptr::null();
            let mut stream = ptr::null_mut();
            assert_eq!(
                XDspActivate(dsp, &descriptor, &mut status_pointer, &mut stream),
                S_OK
            );
            assert!(!status_pointer.is_null());
            assert!(!stream.is_null());

            let samples = BLOCK_SIZE * channels as usize;
            let input = vec![1.0f32; samples];
            let mut output = vec![1.0f32; samples];
            let command = Command {
                gains: [1.0, 1.0],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0u32;
            assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
            assert_eq!(ticket, 1);
            assert!(output.iter().all(|&this_output| this_output == 0.0));

            // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
            let status = unsafe { &*status_pointer };
            assert_eq!(status.submitted, 1);
            assert_eq!(status.completed, 1);
            assert_eq!(status.result, S_OK);

            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn fft_roundtrip_and_multi_partition_wrap_match_reference() {
        let mut re = [0.0f32; FFT_SIZE];
        let mut im = [0.0f32; FFT_SIZE];
        let orig_re: [f32; FFT_SIZE] = std::array::from_fn(|i| ((i * 17) as f32 * 0.031).sin());
        let orig_im: [f32; FFT_SIZE] =
            std::array::from_fn(|i| ((i * 11) as f32 * 0.019).cos() * 0.5);
        re.copy_from_slice(&orig_re);
        im.copy_from_slice(&orig_im);

        fft(&mut re, &mut im, false, false);
        fft(&mut re, &mut im, true, false);
        let inv_n = 1.0 / (FFT_SIZE as f32);
        for index in 0..FFT_SIZE {
            let error_re = (re[index] * inv_n - orig_re[index]).abs();
            let error_im = (im[index] * inv_n - orig_im[index]).abs();
            assert!(
                error_re < 1e-4 && error_im < 1e-4,
                "roundtrip mismatch at {index}: {error_re}, {error_im}"
            );
        }

        // 3 partitions: process 5 blocks so ring_head wraps completely twice and exercises split_at.
        let partitions = 3usize;
        let ir: Vec<f32> = (0..partitions * FFT_SIZE)
            .map(|index| ((index % 97) as f32 - 48.0) * 0.002)
            .collect();
        let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&descriptor).expect("3-partition convolution");

        let mut ref_ring_re = vec![0.0f32; partitions * HALF_BINS];
        let mut ref_ring_im = vec![0.0f32; partitions * HALF_BINS];
        for step in 0..5usize {
            let input: Vec<f32> = (0..BLOCK_SIZE)
                .map(|index| (((step * BLOCK_SIZE + index) as f32) * 0.07).sin() * 0.5)
                .collect();
            let mut actual = vec![0.0f32; BLOCK_SIZE];
            conv.process(&input, &mut actual, [0.5, 1.0]);

            let mut x_re = [0.0f32; FFT_SIZE];
            let mut x_im = [0.0f32; FFT_SIZE];
            x_re[..BLOCK_SIZE].copy_from_slice(&input);
            fft(&mut x_re, &mut x_im, false, false);
            let head = step % partitions;
            ref_ring_re[head * HALF_BINS..(head + 1) * HALF_BINS]
                .copy_from_slice(&x_re[..HALF_BINS]);
            ref_ring_im[head * HALF_BINS..(head + 1) * HALF_BINS]
                .copy_from_slice(&x_im[..HALF_BINS]);

            x_re.fill(0.0);
            x_im.fill(0.0);
            for index in 0..partitions {
                let slot = (head + partitions - index) % partitions;
                for this_index in 0..HALF_BINS {
                    let xr = ref_ring_re[slot * HALF_BINS + this_index];
                    let xi = ref_ring_im[slot * HALF_BINS + this_index];
                    let ir_re = ir[index * FFT_SIZE + 2 * this_index];
                    let ir_im = ir[index * FFT_SIZE + 2 * this_index + 1];
                    x_re[this_index] += xr * ir_re - xi * ir_im;
                    x_im[this_index] += xr * ir_im + xi * ir_re;
                }
            }
            for index in 1..HALF_BINS {
                x_re[FFT_SIZE - index] = x_re[index];
                x_im[FFT_SIZE - index] = -x_im[index];
            }
            fft(&mut x_re, &mut x_im, true, false);
            for index in 0..BLOCK_SIZE {
                let gain = 0.5 + 0.5 * (index as f32 / BLOCK_SIZE as f32);
                let expected = x_re[BLOCK_SIZE + index] * IFFT_SCALE * gain;
                assert!(
                    (actual[index] - expected).abs() < 1e-4,
                    "step {step} sample {index}: got {}, expected {expected}",
                    actual[index]
                );
            }
        }
    }

    #[test]
    fn non_finite_samples_are_silenced_without_poisoning_ring_and_panics_disable_reverb() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[0] = 0.75;
        ir[FFT_SIZE] = -0.25;
        let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut reference = ConvolutionState::from_desc(&descriptor).unwrap();
        let mut conv = Some(ConvolutionState::from_desc(&descriptor).unwrap());

        for block in 0..3 {
            let mut clean = [0.0f32; BLOCK_SIZE];
            if block == 0 {
                clean[23] = 1.0;
            }
            let gains = [0.5, 1.0];
            let mut expected = [0.0f32; BLOCK_SIZE];
            reference.process(&clean, &mut expected, gains);

            // In-place buffer with NaN / +Inf / -Inf in block 0.
            let mut buffer = clean;
            if block == 0 {
                buffer[0] = f32::NAN;
                buffer[99] = f32::INFINITY;
                buffer[BLOCK_SIZE - 1] = f32::NEG_INFINITY;
            }
            let mut_pointer = buffer.as_mut_ptr();
            // SAFETY: private copy of `buf` prevents aliasing when input == output.
            let inline = unsafe { mut_pointer.cast::<[f32; BLOCK_SIZE]>().read_unaligned() };
            let out_slice = unsafe { slice::from_raw_parts_mut(mut_pointer, BLOCK_SIZE) };
            let status_code = run_convolution(&mut conv, &inline, out_slice, gains);
            assert_eq!(status_code, S_OK);
            for index in 0..BLOCK_SIZE {
                assert!(
                    buffer[index].is_finite(),
                    "block {block} sample {index} non-finite"
                );
                assert!(
                    (buffer[index] - expected[index]).abs() < 1e-5,
                    "block {block} sample {index}: got {}, expected {}",
                    buffer[index],
                    expected[index]
                );
            }
        }

        // A panic inside convolution must be caught, output silence, return E_FAIL, and disable reverb.
        let mut output = [1.0f32; BLOCK_SIZE];
        let status_code = run_convolution_with(&mut conv, &mut output, |_, _| {
            panic!("synthetic dsp failure")
        });
        assert_eq!(status_code, E_FAIL);
        assert!(conv.is_none());
        assert!(output.iter().all(|&this_output| this_output == 0.0));

        // Subsequent calls on the disabled stream output silence cleanly with S_OK.
        output.fill(2.0);
        let zeros = [0.0f32; BLOCK_SIZE];
        assert_eq!(
            run_convolution(&mut conv, &zeros, &mut output, [1.0, 1.0]),
            S_OK
        );
        assert!(output.iter().all(|&this_output| this_output == 0.0));
    }

    /// Exact pre-tiling (`d4cac2c9`) reference implementation for offline numerical
    /// parity verification and A/B microbenchmarking.
    struct ReferenceConvolutionState {
        ir_re: Vec<f32>,
        ir_im: Vec<f32>,
        num_partitions: usize,
        ring_re: Vec<f32>,
        ring_im: Vec<f32>,
        ring_head: usize,
        fft_re: Box<[f32; FFT_SIZE]>,
        fft_im: Box<[f32; FFT_SIZE]>,
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    #[allow(clippy::too_many_arguments)]
    unsafe fn ref_convolve_partitions_soa_avx2(
        ring_re: &[f32],
        ring_im: &[f32],
        ir_re: &[f32],
        ir_im: &[f32],
        ring_head: usize,
        number_partitions: usize,
        acc_re: &mut [f32],
        acc_im: &mut [f32],
    ) {
        use std::arch::x86_64::*;
        let rrp = ring_re.as_ptr();
        let rip = ring_im.as_ptr();
        let irp = ir_re.as_ptr();
        let iip = ir_im.as_ptr();
        let arp = acc_re.as_mut_ptr();
        let aip = acc_im.as_mut_ptr();
        let mut b = 0usize;
        while b < HALF_BINS {
            let mut ar0 = _mm256_setzero_ps();
            let mut ai0 = _mm256_setzero_ps();
            let mut ar1 = _mm256_setzero_ps();
            let mut ai1 = _mm256_setzero_ps();
            let mut ar2 = _mm256_setzero_ps();
            let mut ai2 = _mm256_setzero_ps();
            let mut ar3 = _mm256_setzero_ps();
            let mut ai3 = _mm256_setzero_ps();
            let mut slot = ring_head;
            for index in 0..number_partitions {
                let xoff = slot * HALF_BINS + b;
                let ioff = index * HALF_BINS + b;
                macro_rules! soa_cmac {
                    ($ar:ident, $ai:ident, $o:expr) => {{
                        let xr = unsafe { _mm256_loadu_ps(rrp.add(xoff + $o)) };
                        let xi = unsafe { _mm256_loadu_ps(rip.add(xoff + $o)) };
                        let hr = unsafe { _mm256_loadu_ps(irp.add(ioff + $o)) };
                        let hi = unsafe { _mm256_loadu_ps(iip.add(ioff + $o)) };
                        $ar = _mm256_fmadd_ps(xr, hr, $ar);
                        $ar = _mm256_fnmadd_ps(xi, hi, $ar);
                        $ai = _mm256_fmadd_ps(xr, hi, $ai);
                        $ai = _mm256_fmadd_ps(xi, hr, $ai);
                    }};
                }
                soa_cmac!(ar0, ai0, 0);
                soa_cmac!(ar1, ai1, 8);
                soa_cmac!(ar2, ai2, 16);
                soa_cmac!(ar3, ai3, 24);
                slot = if slot == 0 {
                    number_partitions - 1
                } else {
                    slot - 1
                };
            }
            unsafe {
                _mm256_storeu_ps(arp.add(b), ar0);
                _mm256_storeu_ps(aip.add(b), ai0);
                _mm256_storeu_ps(arp.add(b + 8), ar1);
                _mm256_storeu_ps(aip.add(b + 8), ai1);
                _mm256_storeu_ps(arp.add(b + 16), ar2);
                _mm256_storeu_ps(aip.add(b + 16), ai2);
                _mm256_storeu_ps(arp.add(b + 24), ar3);
                _mm256_storeu_ps(aip.add(b + 24), ai3);
            }
            b += 32;
        }
    }

    impl ReferenceConvolutionState {
        fn from_desc(descriptor: &StreamDesc) -> Option<Self> {
            let (category, frames, channels, ir_floats, ir) = (
                descriptor.kind,
                descriptor.frames,
                descriptor.channels,
                descriptor.ir_floats,
                descriptor.ir,
            );
            if category != CONVOLUTION
                || channels != 1
                || frames != BLOCK_SIZE as u32
                || ir.is_null()
            {
                return None;
            }
            let mut number_partitions = (ir_floats as usize) / FFT_SIZE;
            if number_partitions == 0 {
                return None;
            }
            let ir_slice = unsafe { slice::from_raw_parts(ir, number_partitions * FFT_SIZE) };
            if ir_slice[(number_partitions - 1) * FFT_SIZE].to_bits() == IR_SENTINEL {
                number_partitions -= 1;
            }
            if number_partitions == 0 {
                return None;
            }
            let mut ir_re = Vec::with_capacity(number_partitions * HALF_BINS);
            let mut ir_im = Vec::with_capacity(number_partitions * HALF_BINS);
            for index in 0..number_partitions {
                let piece = &ir_slice[index * FFT_SIZE..(index + 1) * FFT_SIZE];
                for this_index in 0..HALF_BINS {
                    ir_re.push(piece[2 * this_index]);
                    ir_im.push(piece[2 * this_index + 1]);
                }
            }
            Some(Self {
                ir_re,
                ir_im,
                num_partitions: number_partitions,
                ring_re: vec![0.0; number_partitions * HALF_BINS],
                ring_im: vec![0.0; number_partitions * HALF_BINS],
                ring_head: 0,
                fft_re: Box::new([0.0; FFT_SIZE]),
                fft_im: Box::new([0.0; FFT_SIZE]),
            })
        }

        fn process(
            &mut self,
            input: &[f32],
            output: &mut [f32],
            gains: [f32; 2],
            allow_avx2: bool,
        ) {
            for (target, &sample) in self.fft_re[..BLOCK_SIZE]
                .iter_mut()
                .zip(&input[..BLOCK_SIZE])
            {
                *target = if sample.is_finite() { sample } else { 0.0 };
            }
            self.fft_re[BLOCK_SIZE..].fill(0.0);
            self.fft_im.fill(0.0);

            fft(&mut self.fft_re, &mut self.fft_im, false, false);

            let head = self.ring_head;
            let head_offset = head * HALF_BINS;
            self.ring_re[head_offset..head_offset + HALF_BINS]
                .copy_from_slice(&self.fft_re[..HALF_BINS]);
            self.ring_im[head_offset..head_offset + HALF_BINS]
                .copy_from_slice(&self.fft_im[..HALF_BINS]);

            #[cfg(target_arch = "x86_64")]
            let used_avx2 = if allow_avx2 && has_avx2_fma() {
                unsafe {
                    ref_convolve_partitions_soa_avx2(
                        &self.ring_re,
                        &self.ring_im,
                        &self.ir_re,
                        &self.ir_im,
                        head,
                        self.num_partitions,
                        &mut self.fft_re[..HALF_BINS],
                        &mut self.fft_im[..HALF_BINS],
                    );
                }
                true
            } else {
                false
            };
            #[cfg(not(target_arch = "x86_64"))]
            let used_avx2 = {
                let _ = allow_avx2;
                false
            };

            if !used_avx2 {
                let split = head_offset + HALF_BINS;
                let (ring_re_first, ring_re_second) = self.ring_re.split_at(split);
                let (ring_im_first, ring_im_second) = self.ring_im.split_at(split);
                let (ir_re_first, ir_re_second) = self.ir_re.split_at(split);
                let (ir_im_first, ir_im_second) = self.ir_im.split_at(split);

                let acc_re = &mut self.fft_re[..HALF_BINS];
                let acc_im = &mut self.fft_im[..HALF_BINS];
                acc_re.fill(0.0);
                acc_im.fill(0.0);
                for (rr, ri, ir, ii) in [
                    (ring_re_first, ring_im_first, ir_re_first, ir_im_first),
                    (ring_re_second, ring_im_second, ir_re_second, ir_im_second),
                ] {
                    for (((chunk, xi), ir_p), ii_p) in rr
                        .chunks_exact(HALF_BINS)
                        .rev()
                        .zip(ri.chunks_exact(HALF_BINS).rev())
                        .zip(ir.chunks_exact(HALF_BINS))
                        .zip(ii.chunks_exact(HALF_BINS))
                    {
                        for index in 0..HALF_BINS {
                            let (xr, xi, ir_v, ii_v) =
                                (chunk[index], xi[index], ir_p[index], ii_p[index]);
                            acc_re[index] += xr * ir_v - xi * ii_v;
                            acc_im[index] += xr * ii_v + xi * ir_v;
                        }
                    }
                }
            }

            self.ring_head = if head + 1 == self.num_partitions {
                0
            } else {
                head + 1
            };

            self.fft_re[HALF_BINS] = 0.0;
            self.fft_im[HALF_BINS] = 0.0;
            for index in 1..HALF_BINS {
                self.fft_re[FFT_SIZE - index] = self.fft_re[index];
                self.fft_im[FFT_SIZE - index] = -self.fft_im[index];
            }

            fft(&mut self.fft_re, &mut self.fft_im, true, false);

            let gain_start = gains[0];
            let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
            for (index, (target, &re)) in output[..BLOCK_SIZE]
                .iter_mut()
                .zip(&self.fft_re[BLOCK_SIZE..FFT_SIZE])
                .enumerate()
            {
                let gain = gain_start + gain_step * (index as f32);
                *target = re * IFFT_SCALE * gain;
            }
        }
    }

    fn process_scalar_only(
        conv: &mut ConvolutionState,
        input: &[f32],
        output: &mut [f32],
        gains: [f32; 2],
    ) {
        conv.process_with_simd(input, output, gains, false);
    }

    fn synth_reverb_ir(partitions: usize) -> Vec<f32> {
        let decay_denom = (partitions.max(1) as f32) * 0.65;
        let mut ir = vec![0.0f32; partitions * FFT_SIZE];
        for index in 0..partitions {
            let environment = (-(index as f32) / decay_denom).exp() * 0.08;
            for this_index in 0..HALF_BINS {
                let idx = index * 1031 + this_index * 17 + 5;
                ir[index * FFT_SIZE + 2 * this_index] = ((idx as f32) * 0.037).sin() * environment;
                ir[index * FFT_SIZE + 2 * this_index + 1] = if this_index == 0 {
                    0.0
                } else {
                    ((idx as f32) * 0.053).cos() * environment
                };
            }
        }
        ir
    }

    #[test]
    fn exact_reference_parity_across_short_medium_long_irs_and_120_blocks() {
        for &(partitions, blocks) in &[
            (1usize, 16usize),
            (2, 16),
            (3, 24),
            (5, 24),
            (16, 36),
            (17, 40),
            (31, 48),
            (32, 48),
            (33, 120),
            (64, 48),
            (141, 120), // ~3.01 s reverb @ 48 kHz over 120 consecutive blocks
            (235, 24),  // ~5.01 s reverb @ 48 kHz
        ] {
            let ir = synth_reverb_ir(partitions);
            let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            let mut option = ConvolutionState::from_desc(&descriptor).expect("opt conv");
            let mut ref_avx2 = ReferenceConvolutionState::from_desc(&descriptor).expect("ref avx2");
            let mut ref_scalar =
                ReferenceConvolutionState::from_desc(&descriptor).expect("ref scalar");

            let mut maximum_error_vs_avx2 = 0.0f32;
            let mut maximum_error_vs_scalar = 0.0f32;

            for step in 0..blocks {
                let input: [f32; BLOCK_SIZE] = std::array::from_fn(|i| match step % 6 {
                    0 => (((step * BLOCK_SIZE + i) as f32) * 0.061).sin() * 0.8,
                    1 => {
                        let t = (step * BLOCK_SIZE + i) as f32;
                        (t * 0.013).sin() * 0.4 + (t * 0.173).cos() * 0.35
                    }
                    2 => {
                        if i == (step * 37) % BLOCK_SIZE {
                            1.0
                        } else {
                            0.0
                        }
                    }
                    3 => 0.0,
                    4 => ((((step * 977 + i * 131) % 2003) as f32 - 1001.0) / 1001.0) * 0.6,
                    _ => (((i as f32) * 0.004).cos()) * -0.45,
                });
                let gains = match step % 4 {
                    0 => [0.25, 1.0],
                    1 => [1.0, 0.1],
                    2 => [0.75, 0.75],
                    _ => [0.0, 0.85],
                };

                let mut actual = [0.0f32; BLOCK_SIZE];
                let mut exp_avx2 = [0.0f32; BLOCK_SIZE];
                let mut exp_scalar = [0.0f32; BLOCK_SIZE];
                option.process(&input, &mut actual, gains);
                ref_avx2.process(&input, &mut exp_avx2, gains, true);
                ref_scalar.process(&input, &mut exp_scalar, gains, false);

                for index in 0..BLOCK_SIZE {
                    assert!(
                        actual[index].is_finite(),
                        "P={partitions} step={step} i={index} non-finite"
                    );
                    assert!(
                        exp_avx2[index].is_finite(),
                        "P={partitions} step={step} i={index} ref_avx2 non-finite"
                    );
                    assert!(
                        exp_scalar[index].is_finite(),
                        "P={partitions} step={step} i={index} ref_scalar non-finite"
                    );
                    #[cfg(target_arch = "x86_64")]
                    if has_avx2_fma() {
                        assert_eq!(
                            actual[index].to_bits(),
                            exp_avx2[index].to_bits(),
                            "P={partitions} step={step} i={index}: AVX2 bit-exact mismatch got={} ({:#010x}) vs exp={} ({:#010x})",
                            actual[index],
                            actual[index].to_bits(),
                            exp_avx2[index],
                            exp_avx2[index].to_bits()
                        );
                    }
                    maximum_error_vs_avx2 =
                        maximum_error_vs_avx2.max((actual[index] - exp_avx2[index]).abs());
                    maximum_error_vs_scalar =
                        maximum_error_vs_scalar.max((actual[index] - exp_scalar[index]).abs());
                }
            }

            assert!(
                maximum_error_vs_avx2 <= 1e-6,
                "P={partitions}: max_abs_err vs AVX2 reference {maximum_error_vs_avx2:e} > 1e-6"
            );
            assert!(
                maximum_error_vs_scalar <= 1e-6,
                "P={partitions}: max_abs_err vs scalar reference {maximum_error_vs_scalar:e} > 1e-6"
            );
        }
    }

    #[test]
    fn scalar_tiled_fallback_matches_original_scalar_and_avx2() {
        for &partitions in &[1usize, 3, 19, 65] {
            let ir = synth_reverb_ir(partitions);
            let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            let mut tiled_scalar = ConvolutionState::from_desc(&descriptor).unwrap();
            let mut tiled_default = ConvolutionState::from_desc(&descriptor).unwrap();
            let mut orig_scalar = ReferenceConvolutionState::from_desc(&descriptor).unwrap();

            for step in 0..40usize {
                let input: [f32; BLOCK_SIZE] = std::array::from_fn(|i| {
                    (((step * BLOCK_SIZE + i) as f32) * 0.049).sin() * 0.65
                });
                let gains = [0.4, 0.9];
                let mut out_ts = [0.0f32; BLOCK_SIZE];
                let mut out_td = [0.0f32; BLOCK_SIZE];
                let mut out_os = [0.0f32; BLOCK_SIZE];

                process_scalar_only(&mut tiled_scalar, &input, &mut out_ts, gains);
                tiled_default.process(&input, &mut out_td, gains);
                orig_scalar.process(&input, &mut out_os, gains, false);

                for index in 0..BLOCK_SIZE {
                    assert_eq!(
                        out_ts[index].to_bits(),
                        out_os[index].to_bits(),
                        "P={partitions} step={step} sample={index}: scalar tiled drifted from original scalar"
                    );
                    assert!(
                        (out_ts[index] - out_td[index]).abs() <= 1e-6,
                        "P={partitions} step={step} sample={index}: scalar vs AVX2 diff {:e}",
                        (out_ts[index] - out_td[index]).abs()
                    );
                }
            }
        }
    }

    #[test]
    fn subnormals_signed_zeros_trailing_floats_and_multi_partition_sentinel_match_reference() {
        // 5 partitions + trailing non-partition floats (< FFT_SIZE) + sentinel on partition 4 => 4 active partitions.
        let mut ir = synth_reverb_ir(5);
        ir[4 * FFT_SIZE] = f32::from_bits(IR_SENTINEL);
        ir[4 * FFT_SIZE + 2] = 999.0; // must be ignored because partition 4 is sentinel-marked
        ir[3] = f32::from_bits(1); // smallest positive subnormal in IR
        ir[7] = -0.0;
        ir.extend_from_slice(&[42.0f32; 333]); // trailing partial partition ignored via integer division

        let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut option = ConvolutionState::from_desc(&descriptor).unwrap();
        let mut reference = ReferenceConvolutionState::from_desc(&descriptor).unwrap();
        assert_eq!(option.num_partitions, 4);
        assert_eq!(reference.num_partitions, 4);

        for block in 0..12usize {
            let mut input = [0.0f32; BLOCK_SIZE];
            match block % 4 {
                0 => {
                    input[0] = -0.0;
                    input[1] = f32::from_bits(1);
                    input[2] = -f32::from_bits(0x007F_FFFF);
                    input[17] = f32::NAN;
                    input[511] = f32::INFINITY;
                    input[1023] = f32::NEG_INFINITY;
                    input[64] = 0.5;
                }
                1 => {
                    for (index, s) in input.iter_mut().enumerate() {
                        *s = if index % 2 == 0 {
                            f32::from_bits(1)
                        } else {
                            -0.0
                        };
                    }
                }
                2 => {
                    // Zero gain ramp including negative-to-positive sweep
                    input.fill(0.25);
                }
                _ => {}
            }
            let gains = match block % 3 {
                0 => [0.0, 0.0],
                1 => [-0.5, 0.5],
                _ => [1.0, 1.0],
            };
            let mut actual = [123.0f32; BLOCK_SIZE];
            let mut exp = [456.0f32; BLOCK_SIZE];
            option.process(&input, &mut actual, gains);
            reference.process(&input, &mut exp, gains, true);
            for index in 0..BLOCK_SIZE {
                assert!(
                    actual[index].is_finite(),
                    "block={block} i={index} non-finite"
                );
                assert!(
                    exp[index].is_finite(),
                    "block={block} i={index} exp non-finite"
                );
                #[cfg(target_arch = "x86_64")]
                if has_avx2_fma() {
                    assert_eq!(
                        actual[index].to_bits(),
                        exp[index].to_bits(),
                        "block={block} i={index}: bit-exact mismatch got={} ({:#010x}) exp={} ({:#010x})",
                        actual[index],
                        actual[index].to_bits(),
                        exp[index],
                        exp[index].to_bits()
                    );
                }
                assert!(
                    (actual[index] - exp[index]).abs() <= 1e-6,
                    "block={block} i={index}: got {}, exp {}",
                    actual[index],
                    exp[index]
                );
            }
        }
    }

    #[test]
    fn silence_skip_matches_full_convolution_across_avx2_and_scalar() {
        fn normalize_zero(amount: f32) -> f32 {
            if amount == 0.0 { 0.0 } else { amount }
        }

        fn check_block(
            skip_conv: &mut ConvolutionState,
            full_conv: &mut ConvolutionState,
            allow_avx2: bool,
            partitions: usize,
            step_label: &str,
            input: &[f32; BLOCK_SIZE],
            gains: [f32; 2],
        ) {
            let mut out_skip = [123.0f32; BLOCK_SIZE];
            let mut out_full = [456.0f32; BLOCK_SIZE];
            skip_conv.process_with_options(input, &mut out_skip, gains, allow_avx2, true, false);
            full_conv.process_with_options(input, &mut out_full, gains, allow_avx2, false, false);
            assert_eq!(
                skip_conv.ring_head, full_conv.ring_head,
                "avx2={allow_avx2} P={partitions} {step_label}: ring_head drifted"
            );
            for index in 0..BLOCK_SIZE {
                let normalize_zero_result = normalize_zero(out_skip[index]);
                let result = normalize_zero(out_full[index]);
                assert_eq!(
                    normalize_zero_result.to_bits(),
                    result.to_bits(),
                    "avx2={allow_avx2} P={partitions} {step_label} sample={index}: got {} ({:#010x}) vs full {} ({:#010x})",
                    out_skip[index],
                    out_skip[index].to_bits(),
                    out_full[index],
                    out_full[index].to_bits()
                );
            }
        }

        assert_eq!(parse_dsp_toggle(None), None);
        assert_eq!(parse_dsp_toggle(Some("1")), Some(true));
        assert_eq!(parse_dsp_toggle(Some("0")), Some(false));

        for &allow_avx2 in &[true, false] {
            for &partitions in &[1usize, 2, 3, 5, 16] {
                let ir = synth_reverb_ir(partitions);
                let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
                let mut skip_conv = ConvolutionState::from_desc(&descriptor).unwrap();
                let mut full_conv = ConvolutionState::from_desc(&descriptor).unwrap();

                let zeros = [0.0f32; BLOCK_SIZE];
                let mut non_finite_silent = [0.0f32; BLOCK_SIZE];
                non_finite_silent[0] = -0.0;
                non_finite_silent[13] = f32::NAN;
                non_finite_silent[257] = f32::INFINITY;
                non_finite_silent[BLOCK_SIZE - 1] = f32::NEG_INFINITY;

                let impulse_a: [f32; BLOCK_SIZE] = std::array::from_fn(|i| {
                    if i == 0 {
                        1.0
                    } else {
                        ((i as f32) * 0.041).sin() * 0.35
                    }
                });
                let impulse_b: [f32; BLOCK_SIZE] = std::array::from_fn(|i| {
                    if i == 17 {
                        -0.9
                    } else {
                        ((i as f32) * 0.097).cos() * 0.4
                    }
                });

                // Phase 1: initial silence through full partition drain + 3 skipped blocks.
                for index in 0..(partitions + 3) {
                    let inp = if index == partitions + 1 {
                        &non_finite_silent
                    } else {
                        &zeros
                    };
                    check_block(
                        &mut skip_conv,
                        &mut full_conv,
                        allow_avx2,
                        partitions,
                        &format!("init_silence_{index}"),
                        inp,
                        [0.5, 1.0],
                    );
                }
                assert_eq!(
                    skip_conv.skipped_blocks, 3,
                    "avx2={allow_avx2} P={partitions}: expected 3 initial skipped blocks"
                );

                // Phase 2: first impulse wakes convolution cleanly.
                check_block(
                    &mut skip_conv,
                    &mut full_conv,
                    allow_avx2,
                    partitions,
                    "impulse_a",
                    &impulse_a,
                    [0.25, 1.0],
                );
                assert_eq!(skip_conv.silent_blocks, 0);

                // Phase 3: full `num_partitions` decay tail must run without skipping.
                let skipped_before_tail = skip_conv.skipped_blocks;
                for index in 0..partitions {
                    let gains = match index % 3 {
                        0 => [0.25, 0.85],
                        1 => [1.0, 0.2],
                        _ => [0.75, 0.75],
                    };
                    let inp = if index == 0 {
                        &non_finite_silent
                    } else {
                        &zeros
                    };
                    check_block(
                        &mut skip_conv,
                        &mut full_conv,
                        allow_avx2,
                        partitions,
                        &format!("decay_tail_{index}"),
                        inp,
                        gains,
                    );
                }
                assert_eq!(
                    skip_conv.skipped_blocks, skipped_before_tail,
                    "avx2={allow_avx2} P={partitions}: skip must not engage during decay tail"
                );
                assert_eq!(skip_conv.silent_blocks, partitions);

                // Phase 4: sustained silence must engage full skip on every block.
                for index in 0..5 {
                    let inp = if index == 2 {
                        &non_finite_silent
                    } else {
                        &zeros
                    };
                    check_block(
                        &mut skip_conv,
                        &mut full_conv,
                        allow_avx2,
                        partitions,
                        &format!("sustained_silence_{index}"),
                        inp,
                        [1.0, 0.5],
                    );
                }
                assert_eq!(
                    skip_conv.skipped_blocks,
                    skipped_before_tail + 5,
                    "avx2={allow_avx2} P={partitions}: expected skip on all 5 sustained silent blocks"
                );

                // Phase 5: new impulse wakes cleanly with zero stale ring residue.
                check_block(
                    &mut skip_conv,
                    &mut full_conv,
                    allow_avx2,
                    partitions,
                    "impulse_b",
                    &impulse_b,
                    [0.6, 0.9],
                );
                assert_eq!(skip_conv.silent_blocks, 0);
                for index in 0..(partitions + 2) {
                    check_block(
                        &mut skip_conv,
                        &mut full_conv,
                        allow_avx2,
                        partitions,
                        &format!("post_wakeup_tail_{index}"),
                        &zeros,
                        [0.8, 0.8],
                    );
                }
                assert_eq!(
                    skip_conv.skipped_blocks,
                    skipped_before_tail + 7,
                    "avx2={allow_avx2} P={partitions}: expected 2 skips after second decay"
                );
            }
        }
    }

    fn lcg_noise(random_seed: &mut u32) -> f32 {
        *random_seed = random_seed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        (*random_seed as i32) as f32 / 2_147_483_648.0
    }

    fn zero_signless_bits(amount: f32) -> u32 {
        if amount == 0.0 { 0 } else { amount.to_bits() }
    }

    #[test]
    fn dsp_fast_and_silence_skip_are_on_unless_switched_off() {
        for enabled in [None, Some(""), Some("fast")] {
            assert!(default_on_setting(enabled), "{enabled:?}");
        }
        for off in ["0", "off", " OFF ", "false", "No"] {
            assert!(!default_on_setting(Some(off)), "{off:?}");
        }
        for enabled in ["1", "on", "true", " TRUE ", "yes"] {
            assert!(default_on_setting(Some(enabled)), "{enabled:?}");
        }
    }

    #[test]
    fn folded_fft_head_matches_bit_reversed_stages_bit_exact() {
        let chosen_plan = fft_plan();
        let mut random_seed = 0x5eed;
        for inverse in [false, true] {
            let (tw_re, tw_im) = if inverse {
                (chosen_plan.inv_re.as_slice(), chosen_plan.inv_im.as_slice())
            } else {
                (chosen_plan.fwd_re.as_slice(), chosen_plan.fwd_im.as_slice())
            };
            for category in 0..3 {
                let mut a_re = [0.0f32; FFT_SIZE];
                let mut a_im = [0.0f32; FFT_SIZE];
                for index in 0..FFT_SIZE {
                    match category {
                        0 => {
                            a_re[index] = lcg_noise(&mut random_seed);
                            a_im[index] = lcg_noise(&mut random_seed);
                        }
                        1 if index < BLOCK_SIZE => a_re[index] = lcg_noise(&mut random_seed),
                        2 if index % BLOCK_SIZE < BLOCK_SIZE / 2 => {
                            a_re[index] = ((index % BLOCK_SIZE) as f32 * 0.37).sin()
                        }
                        2 => a_re[index] = lcg_noise(&mut random_seed),
                        _ => {}
                    }
                }
                a_re[3] = -0.0;
                a_re[5] = f32::from_bits(1);
                let (mut b_re, mut b_im) = (a_re, a_im);
                let (mut c_re, mut c_im) = (a_re, a_im);
                let (mut d_re, mut d_im) = (a_re, a_im);
                fft_head(&mut a_re, &mut a_im, &chosen_plan.bit_rev, tw_re, tw_im);
                fft_folded_head(&mut b_re, &mut b_im, &chosen_plan.bit_rev, tw_re, tw_im);
                fft(&mut c_re, &mut c_im, inverse, false);
                fft(&mut d_re, &mut d_im, inverse, true);
                for (stage, x, y) in [
                    ("head", (&a_re, &a_im), (&b_re, &b_im)),
                    ("full", (&c_re, &c_im), (&d_re, &d_im)),
                ] {
                    for index in 0..FFT_SIZE {
                        assert_eq!(
                            (x.0[index].to_bits(), x.1[index].to_bits()),
                            (y.0[index].to_bits(), y.1[index].to_bits()),
                            "inverse={inverse} kind={category} {stage} bin={index}"
                        );
                    }
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_gain_ramp_matches_scalar_bit_exact() {
        if !has_avx2_fma() {
            return;
        }
        let mut random_seed = 99;
        let spectrum: [f32; FFT_SIZE] =
            std::array::from_fn(|_| lcg_noise(&mut random_seed) * 300.0);
        for gains in [
            [0.0, 0.0],
            [0.25, 1.0],
            [1.0, -0.3],
            [-0.75, 0.6],
            [0.1, 0.1],
            [3.0e-7, 17.5],
        ] {
            let step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
            let mut scalar = [7.0f32; BLOCK_SIZE + 1];
            let mut simd = [7.0f32; BLOCK_SIZE + 1];
            gain_ramp_scalar(&spectrum, &mut scalar, gains[0], step);
            unsafe { gain_ramp_avx2(&spectrum, &mut simd, gains[0], step) };
            for index in 0..=BLOCK_SIZE {
                assert_eq!(
                    scalar[index].to_bits(),
                    simd[index].to_bits(),
                    "{gains:?} sample={index}"
                );
            }
        }
    }

    #[test]
    fn fast_lags_skip_dead_ir_partitions_and_silent_ring_slots_in_lag_order() {
        let mut ir = vec![0.0f32; 4 * FFT_SIZE];
        for item in [0usize, 2, 3] {
            ir[item * FFT_SIZE + 6] = 0.25;
        }
        let mut non_finite = ir.clone();
        non_finite[1] = f32::INFINITY;
        let impulse: [f32; BLOCK_SIZE] = std::array::from_fn(|i| if i == 9 { 1.0 } else { 0.0 });
        let zeros = [0.0f32; BLOCK_SIZE];
        let mut output = [0.0f32; BLOCK_SIZE];
        for (ir, expected) in [
            (
                &ir,
                [vec![(3, 0)], vec![], vec![(3, 2)], vec![(3, 3)], vec![]],
            ),
            (
                &non_finite,
                [
                    vec![(3, 0), (1, 2), (2, 3)],
                    vec![(2, 0), (0, 2), (1, 3)],
                    vec![(1, 0), (3, 2), (0, 3)],
                    vec![(0, 0), (2, 2), (3, 3)],
                    vec![(3, 0), (1, 2), (2, 3)],
                ],
            ),
        ] {
            let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, ir);
            let mut conv = ConvolutionState::from_desc(&descriptor).unwrap();
            assert_eq!(&*conv.ir_live, &[true, false, true, true]);
            for (block, lags) in expected.iter().enumerate() {
                let input = if block == 0 { &impulse } else { &zeros };
                conv.process_with_options(input, &mut output, [1.0, 1.0], false, false, true);
                assert_eq!(&conv.lags, lags, "finite={} block={block}", conv.ir_finite);
            }
        }
    }

    #[test]
    fn fast_mode_matches_default_bit_exact_across_sparse_irs_silence_and_kernels() {
        fn sparse_ir(partitions: usize, variant: usize) -> Vec<f32> {
            let mut ir = synth_reverb_ir(partitions);
            match variant {
                1 => {
                    for piece in ir.chunks_exact_mut(FFT_SIZE).skip(1).step_by(3) {
                        piece.fill(0.0);
                    }
                    let latest = (partitions - 1) * FFT_SIZE;
                    ir[latest..].fill(-0.0);
                }
                2 => ir[FFT_SIZE..].fill(0.0),
                _ => {}
            }
            ir
        }

        let kernels: &[bool] = if cfg!(target_arch = "x86_64") {
            &[false, true]
        } else {
            &[false]
        };
        let mut random_seed = 0xfa57;
        let mut skipped_lags = 0usize;
        let mut empty_blocks = 0usize;
        for &silence_skip in &[false, true] {
            for variant in 0..3 {
                for &partitions in &[1usize, 2, 3, 5, 16, 33] {
                    let ir = sparse_ir(partitions, variant);
                    let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
                    let mut states: Vec<[ConvolutionState; 2]> = kernels
                        .iter()
                        .map(|_| {
                            [
                                ConvolutionState::from_desc(&descriptor).unwrap(),
                                ConvolutionState::from_desc(&descriptor).unwrap(),
                            ]
                        })
                        .collect();
                    for step in 0..(3 * partitions + 9) {
                        let mut input = [0.0f32; BLOCK_SIZE];
                        match step % 7 {
                            0 | 3 | 5 if step < 2 * partitions + 3 => {
                                input.fill_with(|| lcg_noise(&mut random_seed) * 0.7)
                            }
                            1 => input[step % BLOCK_SIZE] = 1.0,
                            4 => {
                                input[0] = -0.0;
                                input[11] = f32::NAN;
                                input[700] = f32::NEG_INFINITY;
                            }
                            _ => {}
                        }
                        let gains = [lcg_noise(&mut random_seed), lcg_noise(&mut random_seed)];
                        let mut outputs = Vec::new();
                        for (&allow_avx2, pair) in kernels.iter().zip(states.iter_mut()) {
                            let mut default_out = [11.0f32; BLOCK_SIZE];
                            let mut fast_out = [22.0f32; BLOCK_SIZE];
                            pair[0].process_with_options(
                                &input,
                                &mut default_out,
                                gains,
                                allow_avx2,
                                silence_skip,
                                false,
                            );
                            pair[1].process_with_options(
                                &input,
                                &mut fast_out,
                                gains,
                                allow_avx2,
                                silence_skip,
                                true,
                            );
                            assert_eq!(pair[0].ring_head, pair[1].ring_head);
                            assert_eq!(pair[0].silent_blocks, pair[1].silent_blocks);
                            skipped_lags += pair[0].lags.len() - pair[1].lags.len();
                            empty_blocks += usize::from(pair[1].lags.is_empty());
                            for index in 0..BLOCK_SIZE {
                                assert_eq!(
                                    zero_signless_bits(default_out[index]),
                                    zero_signless_bits(fast_out[index]),
                                    "avx2={allow_avx2} skip={silence_skip} variant={variant} \
                                     P={partitions} step={step} sample={index}: {} vs {}",
                                    default_out[index],
                                    fast_out[index]
                                );
                            }
                            outputs.push(fast_out);
                        }
                        if let [scalar, simd] = outputs.as_slice() {
                            for index in 0..BLOCK_SIZE {
                                assert!(
                                    (scalar[index] - simd[index]).abs() <= 1e-6,
                                    "variant={variant} P={partitions} step={step} sample={index}: \
                                     {} vs {}",
                                    scalar[index],
                                    simd[index]
                                );
                            }
                        }
                    }
                }
            }
        }
        assert!(
            skipped_lags > 0 && empty_blocks > 0,
            "{skipped_lags} {empty_blocks}"
        );
    }

    #[test]
    #[ignore = "manual release microbenchmark: cargo test --release -p velo-hle bench_convolution_ab_release -- --ignored --nocapture"]
    fn bench_convolution_ab_release() {
        use std::hint::black_box;
        use std::time::Instant;

        let _ = fft_plan();
        let input: [f32; BLOCK_SIZE] = std::array::from_fn(|i| (i as f32 * 0.031).sin() * 0.5);
        let mut output = [0.0f32; BLOCK_SIZE];

        for &(item, iters, label) in &[
            (32usize, 1500usize, "L2-resident (P=32, 0.68s IR, 512 KiB)"),
            (96, 800, "Medium reverb (P=96, 2.05s IR, 1.5 MiB)"),
            (188, 500, "Long reverb (P=188, 4.01s IR, 3.0 MiB)"),
            (256, 400, "Hall reverb (P=256, 5.46s IR, 4.0 MiB)"),
        ] {
            let ir = synth_reverb_ir(item);
            let descriptor = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            let mut initial = ReferenceConvolutionState::from_desc(&descriptor).unwrap();
            let mut option = ConvolutionState::from_desc(&descriptor).unwrap();

            for _ in 0..25 {
                initial.process(black_box(&input), black_box(&mut output), [0.5, 1.0], true);
                option.process(black_box(&input), black_box(&mut output), [0.5, 1.0]);
            }

            let t0 = Instant::now();
            for _ in 0..iters {
                initial.process(black_box(&input), black_box(&mut output), [0.5, 1.0], true);
            }
            let us_orig = t0.elapsed().as_secs_f64() * 1e6 / (iters as f64);

            let t0 = Instant::now();
            for _ in 0..iters {
                option.process(black_box(&input), black_box(&mut output), [0.5, 1.0]);
            }
            let us_opt = t0.elapsed().as_secs_f64() * 1e6 / (iters as f64);

            println!(
                "{label}: before={us_orig:7.2} us/block | after={us_opt:7.2} us/block | speedup={:.2}x",
                us_orig / us_opt
            );
        }
    }
}
