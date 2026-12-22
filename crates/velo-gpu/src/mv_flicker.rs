//! In-engine GPU compute motion-vector + depth ABA/ABBA flicker & NaN watchdog (`VELO_MV_FLICKER`).
//!
//! # Zero-overhead dormancy
//! When `VELO_MV_FLICKER` is unset/0 and `diag.mv_flicker` is 0, [`enabled`] is a single relaxed
//! `AtomicU8` load with zero GPU allocations, zero shader compiles, zero copies, and zero barriers.
//!
//! # Two-stage GPU pipeline
//! - **Stage A (`PASS 4`, [`inspect_hdr`])**: scans linear HDR upscaler input (`color`) and output
//!   (`out`) for pre-tonemap NaN / Inf / negative / >65504 fireflies to separate engine-input vs
//!   upscaler-output blame.
//! - **Stage B (`PASS 0..3`, [`record_present`])**: captures full-res color (visiting every source
//!   texel in each ring cell up to 4x4), nearest depth, and motion vectors into a 4-frame ring
//!   (capped at `960x540`), proves 3-frame ABA (luma + chroma) and 4-frame ABBA anomalies via
//!   backward + fixed-point forward cycle-consistent MV tracking, depth consistency, and 3x3
//!   tolerant envelopes, and extracts exact race-free worst-pixel samples via async 6-slot
//!   readback rings (zero GPU/CPU stalls).

use crate::barriers;
use crate::dlssfg;
use crate::draw::State;
use crate::frame;
use crate::host;
use crate::hudless;
use crate::mini_pix;
use crate::mvfg;
use std::any::Any;
use std::env;
use std::ffi;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write as _};
use std::mem;
use std::mem::ManuallyDrop;
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr;
use std::slice;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, s};

use crate::barriers::{ACCESS_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS};
use crate::host::{Host, HostList, QueueFence, transition};
use crate::qa_remote::{
    self, MVF_FLAG_ABA_BRIGHT, MVF_FLAG_ABA_CHROMA, MVF_FLAG_ABA_DARK, MVF_FLAG_ABBA_2F,
    MVF_FLAG_BLACK_FRAME, MVF_FLAG_FIREFLY, MVF_FLAG_FLAT_FRAME, MVF_FLAG_HDR_IN_NAN,
    MVF_FLAG_HDR_OUT_NAN, MVF_FLAG_MV_BROKEN, MVF_FLAG_MV_MISSING, MVF_FLAG_NAN_INF,
    MvFlickerSnapshot, SCREEN_PLAYING,
};

const SOURCE: &str = include_str!("mv_flicker.hlsl");

const PASS_CLEAR: usize = 0;
const PASS_CAPTURE: usize = 1;
const PASS_ANALYZE: usize = 2;
const PASS_WORST_SAMPLE: usize = 3;
const PASS_HDR_SCAN: usize = 4;
const PASSES: usize = 5;

// Shader flag bits (must match `mv_flicker.hlsl`)
const F_DEPTH_INVERTED: u32 = 1 << 0;
const F_HDR: u32 = 1 << 1;
const F_MVFLIP: u32 = 1 << 2;
const F_HAS_MV_DEPTH: u32 = 1 << 3;
const F_HAS_4FRAME: u32 = 1 << 4;
const F_CLEAR_HDR: u32 = 1 << 5;

const CONSTANTS_WORDS: u32 = 16;
const SRV_COUNT: u32 = 10;
const UAV_COUNT: u32 = 3;
const TABLE_SIZE: u32 = SRV_COUNT + UAV_COUNT;
const TABLES: u32 = 128;

const MAX_RING_W: u32 = 960;
const MAX_RING_H: u32 = 540;
const HISTORY_SLOTS: usize = 4;
const READBACK_SLOTS: usize = 6;
const HDR_READBACK_SLOTS: usize = 6;

const DEFAULT_ABA_THRESH: f32 = 0.075;
const DEFAULT_CHROMA_THRESH: f32 = 0.09;
const DEFAULT_MIN_PX: u32 = 16;
const MAX_FULL_EVENTS: u64 = 200;
const RATE_LIMIT_INTERVAL: Duration = Duration::from_secs(1);
const MINI_PIX_COOLDOWN: Duration = Duration::from_secs(5);

const FIRST_SUBRESOURCE: [u32; 6] = [0, 1, 0, 1, 0, 1];

// ---------------------------------------------------------------------------
// Zero-overhead mode / config
// ---------------------------------------------------------------------------

const MODE_UNSET: u8 = u8::MAX;
static MODE: AtomicU8 = AtomicU8::new(MODE_UNSET);

/// Parses a `VELO_MV_FLICKER` / `diag.mv_flicker` value into `0` (off), `1` (on), or `2` (verbose).
pub fn parse_mode(contents: &str) -> Option<u8> {
    match contents.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Some(0),
        "1" | "on" | "true" | "yes" => Some(1),
        "2" | "verbose" => Some(2),
        _ => None,
    }
}

/// Canonical display name for a mode (`0`/`1`/`2`).
pub const fn mode_name(chosen_mode: u8) -> &'static str {
    match chosen_mode {
        0 => "off",
        1 => "on",
        _ => "verbose",
    }
}

#[cold]
fn init_mode_cold() -> u8 {
    let parsed = env::var("VELO_MV_FLICKER")
        .ok()
        .and_then(|value| parse_mode(&value))
        .unwrap_or(0);
    match MODE.compare_exchange(MODE_UNSET, parsed, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            if parsed != 0 {
                tracing::info!(
                    mode = mode_name(parsed),
                    thresh = configured_aba_thresh(),
                    min_px = configured_min_px(),
                    log = %configured_log_path().display(),
                    "mv_flicker: GPU motion-vector + depth flicker watchdog enabled"
                );
            }
            parsed
        }
        Err(existing) => existing,
    }
}

/// Fast-path dormancy guard: a single relaxed `AtomicU8` load once initialized.
#[inline]
pub fn enabled() -> bool {
    let raw_value = MODE.load(Ordering::Relaxed);
    if raw_value < 3 {
        raw_value != 0
    } else {
        init_mode_cold() != 0
    }
}

/// Current watchdog mode (`0` = off, `1` = on, `2` = verbose).
#[inline]
pub fn mode() -> u8 {
    let raw_value = MODE.load(Ordering::Relaxed);
    if raw_value < 3 {
        raw_value
    } else {
        init_mode_cold()
    }
}

/// Live runtime toggle (`0` = off, `1` = on, `2` = verbose), wired to `diag.mv_flicker`.
pub fn set_mode(new_mode: u8) {
    let clamped = new_mode.min(2);
    let prev = mode();
    MODE.store(clamped, Ordering::Release);
    if prev != clamped {
        tracing::info!(
            prev = mode_name(prev),
            next = mode_name(clamped),
            "mv_flicker: mode changed via runtime control"
        );
        hudless::update_wanted();
        if clamped == 0 {
            dlssfg::invalidate_inputs(false);
            if let Ok(mut lock_guard) = STATE.lock()
                && let Some(current_state) = lock_guard.as_mut()
            {
                current_state.history_len = 0;
                current_state.playing_frames = 0;
                current_state.publish_qa(0);
            }
        }
    }
}

fn configured_log_path() -> &'static PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        env::var_os("VELO_MV_FLICKER_LOG")
            .filter(|item| !item.is_empty())
            .map_or_else(|| PathBuf::from("mv_flicker.jsonl"), PathBuf::from)
    })
}

fn configured_aba_thresh() -> f32 {
    static THRESH: OnceLock<f32> = OnceLock::new();
    *THRESH.get_or_init(|| {
        env::var("VELO_MV_FLICKER_THRESH")
            .ok()
            .and_then(|value| value.trim().parse::<f32>().ok())
            .filter(|item| item.is_finite())
            .map_or(DEFAULT_ABA_THRESH, |value| value.clamp(0.01, 0.95))
    })
}

fn configured_min_px() -> u32 {
    static MIN_PX: OnceLock<u32> = OnceLock::new();
    *MIN_PX.get_or_init(|| {
        env::var("VELO_MV_FLICKER_MIN_PX")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .map_or(DEFAULT_MIN_PX, |value| value.max(1))
    })
}

fn mv_flip_enabled() -> bool {
    static FLIP: OnceLock<bool> = OnceLock::new();
    *FLIP.get_or_init(|| {
        env::var("VELO_MVFG_OFF")
            .ok()
            .is_some_and(|list| list.split(',').any(|item| item.trim() == "mvflip"))
    })
}

// ---------------------------------------------------------------------------
// Non-destructive inputs passed from `dlssfg`
// ---------------------------------------------------------------------------

/// Cloned depth + motion-vector inputs for the watchdog (holds the underlying `Arc<InputCopies>`
/// alive without ever consuming `dlssfg::SUBMITTED`).
pub(crate) struct WatchdogInputs {
    pub depth: ID3D12Resource,
    pub vectors: ID3D12Resource,
    pub hold: Arc<dyn Any + Send + Sync>,
    pub render: [u32; 2],
    pub vectors_size: [u32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub depth_inverted: bool,
    pub reset: bool,
    pub submit_gen: u64,
}

// SAFETY: D3D12 resources are free-threaded and `hold` is `Send + Sync`.
unsafe impl Send for WatchdogInputs {}
unsafe impl Sync for WatchdogInputs {}

/// Ticket returned by [`record_present`] so the caller can bind the submitted GPU fence.
pub(crate) struct PresentTicket {
    slot_idx: usize,
    meta: FrameMeta,
}

// ---------------------------------------------------------------------------
// GPU Constant & Readback Layouts (exact match with `mv_flicker.hlsl`)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    color_sz: [u32; 2],
    ring_sz: [u32; 2],
    mv_sz: [u32; 2],
    depth_sz: [u32; 2],
    vscale_ring: [f32; 2],
    nearp: f32,
    farp: f32,
    aba_thresh: f32,
    chroma_thresh: f32,
    flags: u32,
    stats_offset: u32,
}
const _: () = assert!(size_of::<Constants>() == CONSTANTS_WORDS as usize * 4);

/// Exact 512-byte (`128 x u32`) readback layout produced by `PASS 0..3`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct StatsRaw {
    pub nan_px: u32,
    pub inf_px: u32,
    pub neg_px: u32,
    pub firefly_px: u32,
    pub magenta_px: u32,
    pub neon_px: u32,
    pub mv_nan_px: u32,
    pub mv_zero_px: u32,
    pub depth_zero_px: u32,
    pub luma_sum_fixed: u32,
    pub luma_sq_sum_fixed: u32,
    pub mv_mag_sum_fixed: u32,
    pub tracked_valid_px: u32,
    pub disoccluded_px: u32,
    pub aba_bright_px: u32,
    pub aba_dark_px: u32,
    pub aba_chroma_px: u32,
    pub abba_2f_px: u32,
    pub bbox_min_x: u32,
    pub bbox_min_y: u32,
    pub bbox_max_x: u32,
    pub bbox_max_y: u32,
    pub worst_key: u32,
    pub worst_y_a_bits: u32,
    pub worst_y_b_bits: u32,
    pub worst_y_c_bits: u32,
    pub worst_z_b_bits: u32,
    pub worst_mv_x_bits: u32,
    pub worst_mv_y_bits: u32,
    pub valid_color_px: u32,
    pub valid_mv_px: u32,
    pub reserved_31: u32,
    pub tile_counts: [u32; 64],
    pub reserved: [u32; 32],
}
const _: () = assert!(size_of::<StatsRaw>() == 512);

impl Default for StatsRaw {
    fn default() -> Self {
        Self {
            nan_px: 0,
            inf_px: 0,
            neg_px: 0,
            firefly_px: 0,
            magenta_px: 0,
            neon_px: 0,
            mv_nan_px: 0,
            mv_zero_px: 0,
            depth_zero_px: 0,
            luma_sum_fixed: 0,
            luma_sq_sum_fixed: 0,
            mv_mag_sum_fixed: 0,
            tracked_valid_px: 0,
            disoccluded_px: 0,
            aba_bright_px: 0,
            aba_dark_px: 0,
            aba_chroma_px: 0,
            abba_2f_px: 0,
            bbox_min_x: u32::MAX,
            bbox_min_y: u32::MAX,
            bbox_max_x: 0,
            bbox_max_y: 0,
            worst_key: 0,
            worst_y_a_bits: 0,
            worst_y_b_bits: 0,
            worst_y_c_bits: 0,
            worst_z_b_bits: 0,
            worst_mv_x_bits: 0,
            worst_mv_y_bits: 0,
            valid_color_px: 0,
            valid_mv_px: 0,
            reserved_31: 0,
            tile_counts: [0; 64],
            reserved: [0; 32],
        }
    }
}

/// Exact 64-byte (`16 x u32`) HDR scan block produced by `PASS 4`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct HdrScanRaw {
    pub nan_px: u32,
    pub inf_px: u32,
    pub neg_px: u32,
    pub firefly_px: u32,
    pub bbox_min_x: u32,
    pub bbox_min_y: u32,
    pub bbox_max_x: u32,
    pub bbox_max_y: u32,
    pub reserved: [u32; 8],
}
const _: () = assert!(size_of::<HdrScanRaw>() == 64);

impl Default for HdrScanRaw {
    fn default() -> Self {
        Self {
            nan_px: 0,
            inf_px: 0,
            neg_px: 0,
            firefly_px: 0,
            bbox_min_x: u32::MAX,
            bbox_min_y: u32::MAX,
            bbox_max_x: 0,
            bbox_max_y: 0,
            reserved: [0; 8],
        }
    }
}

/// Pair of Stage A HDR scans (`in` at byte 0, `out` at byte 64) for one upscaler dispatch.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct HdrStatsPair {
    pub input: HdrScanRaw,
    pub output: HdrScanRaw,
}
const _: () = assert!(size_of::<HdrStatsPair>() == 128);

// ---------------------------------------------------------------------------
// Pure analysis, classification, and JSONL formatting (unit-tested)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct FrameMeta {
    pub frame: u64,
    pub present_seq: u64,
    pub color_wh: [u32; 2],
    pub ring_wh: [u32; 2],
    pub render_wh: [u32; 2],
    pub screen_state: u32,
    pub has_mv_depth: bool,
    pub analyzed: bool,
    pub analyzed_4f: bool,
    pub reset_frame: bool,
    pub frames_since_reset: u32,
    pub playing_frames: u32,
    pub is_hdr: bool,
    pub unix_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WorstSample {
    pub x: u16,
    pub y: u16,
    pub spike: f32,
    pub spike_milli: u32,
    pub y_a: f32,
    pub y_b: f32,
    pub y_c: f32,
    pub z_b: f32,
    pub mv_x: f32,
    pub mv_y: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrameAnalysis {
    pub flags: u32,
    pub aba_total_px: u32,
    pub aba_bright_px: u32,
    pub aba_dark_px: u32,
    pub aba_chroma_px: u32,
    pub abba_2f_px: u32,
    pub nan_inf_px: u32,
    pub firefly_px: u32,
    pub neg_px: u32,
    pub magenta_px: u32,
    pub neon_px: u32,
    pub mv_nan_px: u32,
    pub mv_zero_px: u32,
    pub depth_zero_px: u32,
    pub tracked_valid_px: u32,
    pub disoccluded_px: u32,
    pub valid_frac: f32,
    pub mean_mv_px: f32,
    pub mean_luma: f32,
    pub luma_std: f32,
    pub tile_mask: u64,
    pub hot_tiles: Vec<(u8, u8, u32)>,
    pub bbox: [u16; 4],
    pub worst: Option<WorstSample>,
    pub hdr_in_nan_inf: u32,
    pub hdr_out_nan_inf: u32,
    pub hdr_in_firefly: u32,
    pub hdr_out_firefly: u32,
}

#[inline]
pub fn compute_ring_size(color_wh: [u32; 2]) -> [u32; 2] {
    let w = (color_wh[0] / 2).clamp(1, MAX_RING_W);
    let clamp_result = (color_wh[1] / 2).clamp(1, MAX_RING_H);
    [w, clamp_result]
}

#[inline]
pub fn is_float_hdr_format(fmt: DXGI_FORMAT) -> bool {
    matches!(
        crate::mvfg::read_format(fmt),
        DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R11G11B10_FLOAT
            | DXGI_FORMAT_R32G32B32A32_FLOAT
            | DXGI_FORMAT_R32G32B32_FLOAT
    )
}

/// Decodes a packed `worst_key` `(spike_q << 22) | ((y & 0x7FF) << 11) | (x & 0x7FF)` plus exact
/// `PASS 3` words into a [`WorstSample`].
pub fn decode_worst_sample(statistics_raw: &StatsRaw) -> Option<WorstSample> {
    if statistics_raw.worst_key == 0 {
        return None;
    }
    let lookup_key = statistics_raw.worst_key;
    let x = (lookup_key & 0x7FF) as u16;
    let y = ((lookup_key >> 11) & 0x7FF) as u16;
    let spike_q = (lookup_key >> 22) & 0x3FF;
    let spike = spike_q as f32 / 1023.0;
    let spike_milli = (spike * 1000.0).round() as u32;
    Some(WorstSample {
        x,
        y,
        spike,
        spike_milli,
        y_a: f32::from_bits(statistics_raw.worst_y_a_bits),
        y_b: f32::from_bits(statistics_raw.worst_y_b_bits),
        y_c: f32::from_bits(statistics_raw.worst_y_c_bits),
        z_b: f32::from_bits(statistics_raw.worst_z_b_bits),
        mv_x: f32::from_bits(statistics_raw.worst_mv_x_bits),
        mv_y: f32::from_bits(statistics_raw.worst_mv_y_bits),
    })
}

/// Normalizes GPU min/max bbox counters (`u32::MAX` sentinel -> `[0, 0, 0, 0]`).
pub fn normalize_bbox(statistics_raw: &StatsRaw, ring_wh: [u32; 2]) -> [u16; 4] {
    if statistics_raw.bbox_min_x == u32::MAX
        || statistics_raw.bbox_min_y == u32::MAX
        || statistics_raw.bbox_min_x > statistics_raw.bbox_max_x
        || statistics_raw.bbox_min_y > statistics_raw.bbox_max_y
    {
        return [0, 0, 0, 0];
    }
    let maximum_x = ring_wh[0].saturating_sub(1).min(u32::from(u16::MAX));
    let maximum_y = ring_wh[1].saturating_sub(1).min(u32::from(u16::MAX));
    [
        statistics_raw.bbox_min_x.min(maximum_x) as u16,
        statistics_raw.bbox_min_y.min(maximum_y) as u16,
        statistics_raw.bbox_max_x.min(maximum_x) as u16,
        statistics_raw.bbox_max_y.min(maximum_y) as u16,
    ]
}

/// Computes the 64-bit tile occupancy mask and top-4 hottest `(tx, ty, count)` tiles sorted desc.
pub fn summarize_tiles(tile_counts: &[u32; 64]) -> (u64, Vec<(u8, u8, u32)>) {
    let mut bit_mask = 0u64;
    let mut hot: Vec<(u8, u8, u32)> = Vec::new();
    for (index, &total) in tile_counts.iter().enumerate() {
        if total > 0 {
            bit_mask |= 1u64 << index;
            hot.push(((index % 8) as u8, (index / 8) as u8, total));
        }
    }
    hot.sort_by(|first, second| {
        second
            .2
            .cmp(&first.2)
            .then_with(|| first.1.cmp(&second.1))
            .then_with(|| first.0.cmp(&second.0))
    });
    hot.truncate(4);
    (bit_mask, hot)
}

/// Classifies one completed 512-byte GPU [`StatsRaw`] + optional Stage A [`HdrStatsPair`].
pub fn analyze_stats(
    statistics_raw: &StatsRaw,
    metadata: &FrameMeta,
    header: Option<&HdrStatsPair>,
    minimum_px: u32,
) -> FrameAnalysis {
    let minimum_px = minimum_px.max(1);
    let n_color = statistics_raw.valid_color_px.max(1) as f64;
    let (mean_luma, luma_std) = if statistics_raw.valid_color_px > 0 {
        let mean_255 = f64::from(statistics_raw.luma_sum_fixed) / n_color;
        let mean_sq_255 = (f64::from(statistics_raw.luma_sq_sum_fixed) * 16.0) / n_color;
        let variable_255 = (mean_sq_255 - mean_255 * mean_255).max(0.0);
        (
            (mean_255 / 255.0) as f32,
            (variable_255.sqrt() / 255.0) as f32,
        )
    } else {
        (0.0, 0.0)
    };

    let scale_x = if metadata.ring_wh[0] > 0 {
        metadata.color_wh[0] as f32 / metadata.ring_wh[0] as f32
    } else {
        1.0
    };
    let mean_mv_px = if statistics_raw.valid_mv_px > 0 {
        (statistics_raw.mv_mag_sum_fixed as f32 / (16.0 * statistics_raw.valid_mv_px as f32))
            * scale_x
    } else {
        0.0
    };

    let total_tracked = statistics_raw
        .tracked_valid_px
        .saturating_add(statistics_raw.disoccluded_px);
    let valid_frac = if metadata.analyzed && total_tracked > 0 {
        statistics_raw.tracked_valid_px as f32 / total_tracked as f32
    } else {
        0.0
    };

    let aba_total_px = statistics_raw
        .aba_bright_px
        .saturating_add(statistics_raw.aba_dark_px)
        .saturating_add(statistics_raw.aba_chroma_px);
    let nan_inf_px = statistics_raw.nan_px.saturating_add(statistics_raw.inf_px);

    let (header_in_nan_inf, header_out_nan_inf, header_in_firefly, header_out_firefly) =
        match header {
            Some(this_header) => (
                this_header
                    .input
                    .nan_px
                    .saturating_add(this_header.input.inf_px),
                this_header
                    .output
                    .nan_px
                    .saturating_add(this_header.output.inf_px),
                this_header.input.firefly_px,
                this_header.output.firefly_px,
            ),
            None => (0, 0, 0, 0),
        };

    let mut flag_bits = 0u32;
    if metadata.analyzed {
        if statistics_raw.aba_bright_px >= minimum_px {
            flag_bits |= MVF_FLAG_ABA_BRIGHT;
        }
        if statistics_raw.aba_dark_px >= minimum_px {
            flag_bits |= MVF_FLAG_ABA_DARK;
        }
        if statistics_raw.aba_chroma_px >= minimum_px {
            flag_bits |= MVF_FLAG_ABA_CHROMA;
        }
        if metadata.analyzed_4f && statistics_raw.abba_2f_px >= minimum_px {
            flag_bits |= MVF_FLAG_ABBA_2F;
        }
    }
    if nan_inf_px > 0 {
        flag_bits |= MVF_FLAG_NAN_INF;
    }
    if statistics_raw.firefly_px > 0 || header_in_firefly > 0 || header_out_firefly > 0 {
        flag_bits |= MVF_FLAG_FIREFLY;
    }
    if header_in_nan_inf > 0 {
        flag_bits |= MVF_FLAG_HDR_IN_NAN;
    }
    if header_out_nan_inf > 0 {
        flag_bits |= MVF_FLAG_HDR_OUT_NAN;
    }

    let in_gameplay = metadata.screen_state == SCREEN_PLAYING;
    let settled = metadata.playing_frames >= SETTLED_PLAYING_FRAMES
        && (!metadata.has_mv_depth || metadata.frames_since_reset >= POST_RESET_GRACE_FRAMES);
    if in_gameplay && settled && statistics_raw.valid_color_px > 0 {
        let is_black = mean_luma < 0.005 && luma_std < 0.005;
        if is_black {
            flag_bits |= MVF_FLAG_BLACK_FRAME;
        } else if luma_std < 0.003
            || statistics_raw.magenta_px >= minimum_px.saturating_mul(4)
            || statistics_raw.neon_px >= minimum_px.saturating_mul(4)
        {
            flag_bits |= MVF_FLAG_FLAT_FRAME;
        }
    }
    if in_gameplay && !metadata.has_mv_depth {
        flag_bits |= MVF_FLAG_MV_MISSING;
    }
    if metadata.has_mv_depth {
        let depth_all_zero = in_gameplay
            && statistics_raw.valid_color_px > 0
            && statistics_raw.depth_zero_px >= statistics_raw.valid_color_px;
        let tracking_collapsed =
            metadata.analyzed && total_tracked >= 64 && valid_frac < 0.15 && mean_mv_px > 0.5;
        if statistics_raw.mv_nan_px > 0 || depth_all_zero || tracking_collapsed {
            flag_bits |= MVF_FLAG_MV_BROKEN;
        }
    }

    let (tile_mask, hot_tiles) = summarize_tiles(&statistics_raw.tile_counts);
    let bounding_box = normalize_bbox(statistics_raw, metadata.ring_wh);
    let worst = decode_worst_sample(statistics_raw);

    FrameAnalysis {
        flags: flag_bits,
        aba_total_px,
        aba_bright_px: statistics_raw.aba_bright_px,
        aba_dark_px: statistics_raw.aba_dark_px,
        aba_chroma_px: statistics_raw.aba_chroma_px,
        abba_2f_px: statistics_raw.abba_2f_px,
        nan_inf_px,
        firefly_px: statistics_raw.firefly_px,
        neg_px: statistics_raw.neg_px,
        magenta_px: statistics_raw.magenta_px,
        neon_px: statistics_raw.neon_px,
        mv_nan_px: statistics_raw.mv_nan_px,
        mv_zero_px: statistics_raw.mv_zero_px,
        depth_zero_px: statistics_raw.depth_zero_px,
        tracked_valid_px: statistics_raw.tracked_valid_px,
        disoccluded_px: statistics_raw.disoccluded_px,
        valid_frac,
        mean_mv_px,
        mean_luma,
        luma_std,
        tile_mask,
        hot_tiles,
        bbox: bounding_box,
        worst,
        hdr_in_nan_inf: header_in_nan_inf,
        hdr_out_nan_inf: header_out_nan_inf,
        hdr_in_firefly: header_in_firefly,
        hdr_out_firefly: header_out_firefly,
    }
}

/// Human-readable event names for a `MVF_FLAG_*` bitmask.
pub fn flag_names(flag_bits: u32) -> Vec<&'static str> {
    const TABLE: [(u32, &str); 12] = [
        (MVF_FLAG_ABA_BRIGHT, "ABA_BRIGHT"),
        (MVF_FLAG_ABA_DARK, "ABA_DARK"),
        (MVF_FLAG_ABA_CHROMA, "ABA_CHROMA"),
        (MVF_FLAG_ABBA_2F, "ABBA_2F"),
        (MVF_FLAG_NAN_INF, "NAN_INF"),
        (MVF_FLAG_BLACK_FRAME, "BLACK_FRAME"),
        (MVF_FLAG_FLAT_FRAME, "FLAT_FRAME"),
        (MVF_FLAG_HDR_IN_NAN, "HDR_IN_NAN"),
        (MVF_FLAG_HDR_OUT_NAN, "HDR_OUT_NAN"),
        (MVF_FLAG_MV_MISSING, "MV_MISSING"),
        (MVF_FLAG_MV_BROKEN, "MV_BROKEN"),
        (MVF_FLAG_FIREFLY, "FIREFLY"),
    ];
    TABLE
        .iter()
        .filter(|&&(bit, _)| flag_bits & bit != 0)
        .map(|&(_, name)| name)
        .collect()
}

pub const POST_RESET_GRACE_FRAMES: u32 = 4;

pub const SETTLED_PLAYING_FRAMES: u32 = 8;

#[inline]
pub fn playing_frames_after(
    previous: u32,
    screen_state: u32,
    mv_reset: bool,
    previous_color_wh: [u32; 2],
    color_wh: [u32; 2],
) -> u32 {
    if screen_state != SCREEN_PLAYING {
        0
    } else if mv_reset || color_wh != previous_color_wh {
        1
    } else {
        previous.saturating_add(1)
    }
}

#[inline]
pub fn frames_since_reset_after(previous: u32, restarted: bool) -> u32 {
    if restarted {
        0
    } else {
        previous.saturating_add(1)
    }
}

#[inline]
pub fn analysis_passes(
    has_mv: bool,
    next_history_length: usize,
    frames_since_reset: u32,
) -> (bool, bool) {
    let run_analyze =
        has_mv && next_history_length >= 3 && frames_since_reset >= POST_RESET_GRACE_FRAMES;
    (run_analyze, run_analyze && next_history_length >= 4)
}

/// Decides whether a frame's history must be reset before `PASS_ANALYZE` runs.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn should_reset_history(
    previous_color_wh: [u32; 2],
    color_wh: [u32; 2],
    previous_render_wh: [u32; 2],
    render_wh: [u32; 2],
    prev_present_seq: u64,
    present_sequence: u64,
    screen_state: u32,
    mv_reset: bool,
    has_mv_depth: bool,
) -> bool {
    mv_reset
        || !has_mv_depth
        || screen_state != SCREEN_PLAYING
        || color_wh != previous_color_wh
        || (render_wh != [0, 0] && previous_render_wh != [0, 0] && render_wh != previous_render_wh)
        || (prev_present_seq != 0 && present_sequence != prev_present_seq.wrapping_add(1))
}

/// Decides whether an event line should be written under rate-limiting (`<=200` full events, then
/// `1/sec`, or always in `verbose` mode `== 2`).
/// Fault flags that count toward `event_frames`, `mv_flicker.jsonl` anomaly logging, and
/// `tracing::warn!` alerts. `MVF_FLAG_MV_MISSING` is informational status (e.g. native AA / menu)
/// and must NOT inflate `event_frames` or trigger false `REAL_FRAME_GLITCH` blame.
pub const MVF_ANOMALY_FLAG_MASK: u32 = !MVF_FLAG_MV_MISSING;

#[inline]
pub const fn anomaly_flags(flag_bits: u32) -> u32 {
    flag_bits & MVF_ANOMALY_FLAG_MASK
}

pub fn should_log_event(
    chosen_mode: u8,
    flag_bits: u32,
    logged_events: u64,
    last_event_log: Option<Instant>,
    current_time: Instant,
) -> bool {
    if chosen_mode >= 2 {
        return true;
    }
    if anomaly_flags(flag_bits) == 0 {
        return false;
    }
    if logged_events < MAX_FULL_EVENTS {
        return true;
    }
    last_event_log
        .is_none_or(|latest| current_time.saturating_duration_since(latest) >= RATE_LIMIT_INTERVAL)
}

fn fmt_f32(amount: f32) -> f32 {
    if amount.is_finite() { amount } else { 0.0 }
}

/// Formats one structured JSONL event line for `mv_flicker.jsonl`.
pub fn format_event_jsonl(metadata: &FrameMeta, frame_analysis: &FrameAnalysis) -> String {
    let names = flag_names(frame_analysis.flags);
    let mut output = String::with_capacity(512);
    let _ = write!(
        output,
        "{{\"type\":\"frame\",\"frame\":{},\"present_seq\":{},\"unix_ms\":{},\"screen_state\":{},\"color\":[{},{}],\"ring\":[{},{}],\"render\":[{},{}],\"hdr\":{},\"has_mv\":{},\"analyzed\":{},\"frames_since_reset\":{},\"flags\":{},\"events\":[",
        metadata.frame,
        metadata.present_seq,
        metadata.unix_ms,
        metadata.screen_state,
        metadata.color_wh[0],
        metadata.color_wh[1],
        metadata.ring_wh[0],
        metadata.ring_wh[1],
        metadata.render_wh[0],
        metadata.render_wh[1],
        metadata.is_hdr,
        metadata.has_mv_depth,
        metadata.analyzed,
        metadata.frames_since_reset,
        frame_analysis.flags
    );
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        let _ = write!(output, "\"{name}\"");
    }
    let _ = write!(
        output,
        "],\"aba_bright_px\":{},\"aba_dark_px\":{},\"aba_chroma_px\":{},\"abba_2f_px\":{},\"nan_inf_px\":{},\"firefly_px\":{},\"neg_px\":{},\"magenta_px\":{},\"neon_px\":{},\"mv_nan_px\":{},\"mv_zero_px\":{},\"depth_zero_px\":{},\"tracked_valid_px\":{},\"disoccluded_px\":{},\"valid_frac\":{:.4},\"mean_mv_px\":{:.3},\"mean_luma\":{:.4},\"luma_std\":{:.4},\"hdr_in_nan_inf\":{},\"hdr_out_nan_inf\":{},\"hdr_in_firefly\":{},\"hdr_out_firefly\":{},\"bbox\":[{},{},{},{}],\"tile_mask\":\"{:#018x}\",\"hot_tiles\":[",
        frame_analysis.aba_bright_px,
        frame_analysis.aba_dark_px,
        frame_analysis.aba_chroma_px,
        frame_analysis.abba_2f_px,
        frame_analysis.nan_inf_px,
        frame_analysis.firefly_px,
        frame_analysis.neg_px,
        frame_analysis.magenta_px,
        frame_analysis.neon_px,
        frame_analysis.mv_nan_px,
        frame_analysis.mv_zero_px,
        frame_analysis.depth_zero_px,
        frame_analysis.tracked_valid_px,
        frame_analysis.disoccluded_px,
        fmt_f32(frame_analysis.valid_frac),
        fmt_f32(frame_analysis.mean_mv_px),
        fmt_f32(frame_analysis.mean_luma),
        fmt_f32(frame_analysis.luma_std),
        frame_analysis.hdr_in_nan_inf,
        frame_analysis.hdr_out_nan_inf,
        frame_analysis.hdr_in_firefly,
        frame_analysis.hdr_out_firefly,
        frame_analysis.bbox[0],
        frame_analysis.bbox[1],
        frame_analysis.bbox[2],
        frame_analysis.bbox[3],
        frame_analysis.tile_mask,
    );
    for (index, &(tx, type_id, total)) in frame_analysis.hot_tiles.iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        let _ = write!(output, "[{tx},{type_id},{total}]");
    }
    output.push(']');
    if let Some(w) = frame_analysis.worst {
        let _ = write!(
            output,
            ",\"worst\":{{\"x\":{},\"y\":{},\"spike\":{:.4},\"y_a\":{:.4},\"y_b\":{:.4},\"y_c\":{:.4},\"z_b_m\":{:.3},\"mv\":[{:.2},{:.2}]}}",
            w.x,
            w.y,
            fmt_f32(w.spike),
            fmt_f32(w.y_a),
            fmt_f32(w.y_b),
            fmt_f32(w.y_c),
            fmt_f32(w.z_b),
            fmt_f32(w.mv_x),
            fmt_f32(w.mv_y),
        );
    }
    output.push('}');
    output
}

/// Cumulative run-level summary emitted on shutdown.
#[derive(Clone, Debug, Default)]
pub struct RunTotals {
    pub frames_analyzed: u64,
    pub event_frames: u32,
    pub aba_frames: u32,
    pub abba_frames: u32,
    pub nan_frames: u32,
    pub black_frames: u32,
    pub flat_frames: u32,
    pub mv_missing_frames: u32,
    pub mv_broken_frames: u32,
    pub firefly_frames: u32,
    pub max_aba_px: u32,
    pub max_spike_milli: u32,
    pub hdr_in_nan_total: u32,
    pub hdr_out_nan_total: u32,
    pub hdr_in_firefly_total: u32,
    pub hdr_out_firefly_total: u32,
    pub last_event_frame: u64,
    pub logged_events: u64,
    pub suppressed_events: u64,
}

pub fn format_summary_jsonl(run_totals: &RunTotals) -> String {
    format!(
        "{{\"type\":\"run_summary\",\"unix_ms\":{},\"frames_analyzed\":{},\"event_frames\":{},\"aba_frames\":{},\"abba_frames\":{},\"nan_frames\":{},\"black_frames\":{},\"flat_frames\":{},\"mv_missing_frames\":{},\"mv_broken_frames\":{},\"firefly_frames\":{},\"max_aba_px\":{},\"max_spike_milli\":{},\"hdr_in_nan_total\":{},\"hdr_out_nan_total\":{},\"hdr_in_firefly_total\":{},\"hdr_out_firefly_total\":{},\"last_event_frame\":{},\"logged_events\":{},\"suppressed_events\":{}}}",
        unix_ms_now(),
        run_totals.frames_analyzed,
        run_totals.event_frames,
        run_totals.aba_frames,
        run_totals.abba_frames,
        run_totals.nan_frames,
        run_totals.black_frames,
        run_totals.flat_frames,
        run_totals.mv_missing_frames,
        run_totals.mv_broken_frames,
        run_totals.firefly_frames,
        run_totals.max_aba_px,
        run_totals.max_spike_milli,
        run_totals.hdr_in_nan_total,
        run_totals.hdr_out_nan_total,
        run_totals.hdr_in_firefly_total,
        run_totals.hdr_out_firefly_total,
        run_totals.last_event_frame,
        run_totals.logged_events,
        run_totals.suppressed_events,
    )
}

fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| {
            value.as_millis().min(u128::from(u64::MAX)) as u64
        })
}

// ---------------------------------------------------------------------------
// D3D12 Engine (lazy-initialized only on first active frame)
// ---------------------------------------------------------------------------

struct SharedGpu {
    device_raw: usize,
    root: ID3D12RootSignature,
    pipelines: [ID3D12PipelineState; PASSES],
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next_table: AtomicU32,
    stats_gpu: ID3D12Resource,
    hdr_stats_gpu: ID3D12Resource,
}

// SAFETY: D3D12 devices, root signatures, PSOs, heaps, and resources are free-threaded.
unsafe impl Send for SharedGpu {}
unsafe impl Sync for SharedGpu {}

struct RingTextures {
    ring_wh: [u32; 2],
    luma_depth: [ID3D12Resource; HISTORY_SLOTS],
    mv: [ID3D12Resource; HISTORY_SLOTS],
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for RingTextures {}

enum SlotCompletion {
    Immediate,
    MainFlight(u64),
    DirectFence(ID3D12Fence, u64),
}

// SAFETY: ID3D12Fence is free-threaded.
unsafe impl Send for SlotCompletion {}

impl SlotCompletion {
    fn is_complete(&self, completed_main_flight: u64) -> bool {
        match self {
            Self::Immediate => true,
            Self::MainFlight(main_flight) => completed_main_flight >= *main_flight,
            Self::DirectFence(fence, value) => {
                // SAFETY: plain fence completion query.
                let finished = unsafe { fence.GetCompletedValue() };
                finished != u64::MAX && finished >= *value
            }
        }
    }
}

enum SlotState {
    Free,
    Recording,
    InFlight {
        completion: SlotCompletion,
        meta: FrameMeta,
    },
}

struct ReadbackSlot {
    buf: ID3D12Resource,
    state: SlotState,
}

// SAFETY: D3D12 readback buffers are free-threaded.
unsafe impl Send for ReadbackSlot {}

enum HdrSlotState {
    Free,
    Recording,
    InFlight { fence: QueueFence, frame: u64 },
}

struct HdrReadbackSlot {
    buf: ID3D12Resource,
    state: HdrSlotState,
}

// SAFETY: D3D12 readback buffers are free-threaded.
unsafe impl Send for HdrReadbackSlot {}

struct Engine {
    shared: SharedGpu,
    ring: Option<RingTextures>,
    color_copy: Option<(ID3D12Resource, [u32; 2], DXGI_FORMAT)>,
    readbacks: [ReadbackSlot; READBACK_SLOTS],
    hdr_readbacks: [HdrReadbackSlot; HDR_READBACK_SLOTS],
    ring_cursor: usize,
    history_len: usize,
    frames_since_reset: u32,
    playing_frames: u32,
    prev_color_wh: [u32; 2],
    prev_render_wh: [u32; 2],
    prev_present_seq: u64,
    last_submit_gen: u64,
    latest_hdr_pair: Option<(u64, HdrStatsPair)>,
    totals: RunTotals,
    last_qa: MvFlickerSnapshot,
    log_writer: Option<BufWriter<File>>,
    log_open_failed: bool,
    last_event_log: Option<Instant>,
    last_mini_pix: Option<Instant>,
    summary_flushed: bool,
}

static STATE: Mutex<Option<Engine>> = Mutex::new(None);
static INIT_FAILED: AtomicBool = AtomicBool::new(false);

fn create_buffer(
    device: &ID3D12Device,
    raw_bytes: u64,
    heap_type: D3D12_HEAP_TYPE,
    flag_bits: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: heap_type,
        ..Default::default()
    };
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: raw_bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flag_bits,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: valid device and resource desc.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &descriptor,
            initial_state,
            None,
            &mut resource,
        )?;
    }
    resource.ok_or_else(|| windows::core::Error::from(Win32::Foundation::E_OUTOFMEMORY))
}

fn create_texture_2d(
    device: &ID3D12Device,
    wh: [u32; 2],
    format: DXGI_FORMAT,
    flag_bits: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(wh[0].max(1)),
        Height: wh[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flag_bits,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: valid device and texture desc.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &descriptor,
            initial_state,
            None,
            &mut resource,
        )?;
    }
    resource.ok_or_else(|| windows::core::Error::from(Win32::Foundation::E_OUTOFMEMORY))
}

impl SharedGpu {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let spans = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: SRV_COUNT,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: UAV_COUNT,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: SRV_COUNT,
            },
        ];
        let parameters = [
            host::root_param_constants(0, CONSTANTS_WORDS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: spans.len() as u32,
                        pDescriptorRanges: spans.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let rs_descriptor = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: parameters.len() as u32,
            pParameters: parameters.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let mut blob = None;
        let mut error = None;
        // SAFETY: valid root signature description.
        unsafe {
            D3D12SerializeRootSignature(
                &rs_descriptor,
                D3D_ROOT_SIGNATURE_VERSION_1,
                &mut blob,
                Some(&mut error),
            )?;
        }
        let blob = blob.ok_or_else(|| windows::core::Error::from(Win32::Foundation::E_FAIL))?;
        let root: ID3D12RootSignature = unsafe {
            let raw_bytes =
                slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            device.CreateRootSignature(0, raw_bytes)?
        };

        let mut compiled = Vec::with_capacity(PASSES);
        for pass in 0..PASSES {
            let source = format!("#define PASS {pass}\n{SOURCE}");
            let bytecode = host::compile(&source, s!("main"), s!("cs_5_1"))?;
            // SAFETY: valid root signature and compiled CS bytecode.
            let pipeline_state: ID3D12PipelineState = unsafe {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytecode.as_ptr().cast(),
                        BytecodeLength: bytecode.len(),
                    },
                    ..Default::default()
                })?
            };
            compiled.push(pipeline_state);
        }
        let pipelines: [ID3D12PipelineState; PASSES] = compiled
            .try_into()
            .map_err(|_| windows::core::Error::from(Win32::Foundation::E_FAIL))?;

        let category = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: valid descriptor heap creation.
        let (views, cpu, gpu, step) = unsafe {
            let views: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: category,
                    NumDescriptors: TABLES * TABLE_SIZE,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?;
            let cpu = views.GetCPUDescriptorHandleForHeapStart().ptr;
            let gpu = views.GetGPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(category);
            (views, cpu, gpu, step)
        };

        let statistics_gpu = create_buffer(
            device,
            size_of::<StatsRaw>() as u64,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        let header_statistics_gpu = create_buffer(
            device,
            size_of::<HdrStatsPair>() as u64,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;

        Ok(Self {
            device_raw: device.as_raw() as usize,
            root,
            pipelines,
            views,
            cpu,
            gpu,
            step,
            next_table: AtomicU32::new(0),
            stats_gpu: statistics_gpu,
            hdr_stats_gpu: header_statistics_gpu,
        })
    }

    fn alloc_table(&self) -> (u32, D3D12_GPU_DESCRIPTOR_HANDLE) {
        let index = self.next_table.fetch_add(1, Ordering::Relaxed) % TABLES;
        let base = index * TABLE_SIZE;
        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: self.gpu + u64::from(base * self.step),
        };
        (base, gpu)
    }

    #[inline]
    fn cpu_handle(&self, base: u32, displacement: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu + ((base + displacement) * self.step) as usize,
        }
    }
}

impl RingTextures {
    fn new(device: &ID3D12Device, ring_wh: [u32; 2]) -> windows::core::Result<Self> {
        let mut ld = Vec::with_capacity(HISTORY_SLOTS);
        let mut mv = Vec::with_capacity(HISTORY_SLOTS);
        for _ in 0..HISTORY_SLOTS {
            ld.push(create_texture_2d(
                device,
                ring_wh,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )?);
            mv.push(create_texture_2d(
                device,
                ring_wh,
                DXGI_FORMAT_R16G16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )?);
        }
        Ok(Self {
            ring_wh,
            luma_depth: ld
                .try_into()
                .map_err(|_| windows::core::Error::from(Win32::Foundation::E_FAIL))?,
            mv: mv
                .try_into()
                .map_err(|_| windows::core::Error::from(Win32::Foundation::E_FAIL))?,
        })
    }
}

impl Engine {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let shared = SharedGpu::new(device)?;
        let mut rbs = Vec::with_capacity(READBACK_SLOTS);
        for _ in 0..READBACK_SLOTS {
            rbs.push(ReadbackSlot {
                buf: create_buffer(
                    device,
                    size_of::<StatsRaw>() as u64,
                    D3D12_HEAP_TYPE_READBACK,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )?,
                state: SlotState::Free,
            });
        }
        let mut hrbs = Vec::with_capacity(HDR_READBACK_SLOTS);
        for _ in 0..HDR_READBACK_SLOTS {
            hrbs.push(HdrReadbackSlot {
                buf: create_buffer(
                    device,
                    size_of::<HdrStatsPair>() as u64,
                    D3D12_HEAP_TYPE_READBACK,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )?,
                state: HdrSlotState::Free,
            });
        }
        Ok(Self {
            shared,
            ring: None,
            color_copy: None,
            readbacks: rbs
                .try_into()
                .map_err(|_| windows::core::Error::from(Win32::Foundation::E_FAIL))?,
            hdr_readbacks: hrbs
                .try_into()
                .map_err(|_| windows::core::Error::from(Win32::Foundation::E_FAIL))?,
            ring_cursor: 0,
            history_len: 0,
            frames_since_reset: 0,
            playing_frames: 0,
            prev_color_wh: [0, 0],
            prev_render_wh: [0, 0],
            prev_present_seq: 0,
            last_submit_gen: 0,
            latest_hdr_pair: None,
            totals: RunTotals::default(),
            last_qa: MvFlickerSnapshot::default(),
            log_writer: None,
            log_open_failed: false,
            last_event_log: None,
            last_mini_pix: None,
            summary_flushed: false,
        })
    }

    fn ensure_ring(&mut self, device: &ID3D12Device, ring_wh: [u32; 2]) -> Option<&RingTextures> {
        let matches = self
            .ring
            .as_ref()
            .is_some_and(|this_ring| this_ring.ring_wh == ring_wh);
        if !matches {
            if let Some(previous) = self.ring.take() {
                host::retire(previous);
            }
            self.history_len = 0;
            match RingTextures::new(device, ring_wh) {
                Ok(ring) => self.ring = Some(ring),
                Err(e) => {
                    tracing::warn!(error = %e, ring = ?ring_wh, "mv_flicker: failed to allocate ring textures");
                    return None;
                }
            }
        }
        self.ring.as_ref()
    }

    fn ensure_color_copy(
        &mut self,
        device: &ID3D12Device,
        wh: [u32; 2],
        fmt: DXGI_FORMAT,
    ) -> Option<ID3D12Resource> {
        let matches = self
            .color_copy
            .as_ref()
            .is_some_and(|(_, current_wh, current_format)| {
                *current_wh == wh && *current_format == fmt
            });
        if !matches {
            if let Some((previous, _, _)) = self.color_copy.take() {
                host::retire(previous);
            }
            match create_texture_2d(
                device,
                wh,
                fmt,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ) {
                Ok(texture) => self.color_copy = Some((texture, wh, fmt)),
                Err(e) => {
                    tracing::warn!(error = %e, wh = ?wh, fmt = fmt.0, "mv_flicker: failed to allocate scratch color copy");
                    return None;
                }
            }
        }
        self.color_copy.as_ref().map(|(t, _, _)| t.clone())
    }

    fn write_jsonl_line(&mut self, text_line: &str) {
        if self.log_open_failed {
            return;
        }
        if self.log_writer.is_none() {
            let path = configured_log_path();
            match OpenOptions::new().create(true).append(true).open(path) {
                Ok(file) => self.log_writer = Some(BufWriter::new(file)),
                Err(e) => {
                    self.log_open_failed = true;
                    tracing::warn!(path = %path.display(), error = %e, "mv_flicker: failed to open JSONL log");
                    return;
                }
            }
        }
        if let Some(w) = self.log_writer.as_mut() {
            let _ = writeln!(w, "{text_line}");
            let _ = w.flush();
        }
    }

    fn publish_qa(&mut self, active_mode: u8) {
        self.last_qa.enabled = u32::from(active_mode);
        self.last_qa.frames_analyzed = self.totals.frames_analyzed;
        self.last_qa.event_frames = self.totals.event_frames;
        self.last_qa.nan_frames = self.totals.nan_frames;
        self.last_qa.black_frames = self.totals.black_frames;
        self.last_qa.max_aba_px = self.totals.max_aba_px;
        self.last_qa.max_spike_milli = self.totals.max_spike_milli;
        self.last_qa.hdr_in_nan_total = self.totals.hdr_in_nan_total;
        self.last_qa.hdr_out_nan_total = self.totals.hdr_out_nan_total;
        self.last_qa.last_event_frame = self.totals.last_event_frame;
        qa_remote::set_mv_flicker(self.last_qa);
    }

    fn drain_hdr_completed(&mut self) {
        for slot in &mut self.hdr_readbacks {
            let prepared = match slot.state {
                HdrSlotState::InFlight { fence, frame } if fence.is_complete() => Some(frame),
                _ => None,
            };
            let Some(frame) = prepared else { continue };
            let mut pointer: *mut ffi::c_void = ptr::null_mut();
            let read_range = D3D12_RANGE {
                Begin: 0,
                End: size_of::<HdrStatsPair>(),
            };
            let empty_write = D3D12_RANGE { Begin: 0, End: 0 };
            // SAFETY: GPU fence has completed for this readback slot.
            let pair = unsafe {
                if slot
                    .buf
                    .Map(0, Some(&read_range), Some(&mut pointer))
                    .is_ok()
                    && !pointer.is_null()
                {
                    let unaligned = ptr::read_unaligned(pointer.cast::<HdrStatsPair>());
                    slot.buf.Unmap(0, Some(&empty_write));
                    Some(unaligned)
                } else {
                    None
                }
            };
            slot.state = HdrSlotState::Free;
            if let Some(pair) = pair {
                let in_nan = pair.input.nan_px.saturating_add(pair.input.inf_px);
                let out_nan = pair.output.nan_px.saturating_add(pair.output.inf_px);
                self.totals.hdr_in_nan_total = self.totals.hdr_in_nan_total.saturating_add(in_nan);
                self.totals.hdr_out_nan_total =
                    self.totals.hdr_out_nan_total.saturating_add(out_nan);
                self.totals.hdr_in_firefly_total = self
                    .totals
                    .hdr_in_firefly_total
                    .saturating_add(pair.input.firefly_px);
                self.totals.hdr_out_firefly_total = self
                    .totals
                    .hdr_out_firefly_total
                    .saturating_add(pair.output.firefly_px);
                self.latest_hdr_pair = Some((frame, pair));
            }
        }
    }

    fn drain_present_completed(&mut self, completed_main_flight: u64) {
        self.drain_hdr_completed();
        let active_mode = mode();
        let minimum_px = configured_min_px();
        let current_time = Instant::now();

        for index in 0..READBACK_SLOTS {
            let prepared = match &self.readbacks[index].state {
                SlotState::InFlight {
                    completion,
                    meta: metadata,
                } if completion.is_complete(completed_main_flight) => Some(*metadata),
                _ => None,
            };
            let Some(meta) = prepared else { continue };
            let mut pointer: *mut ffi::c_void = ptr::null_mut();
            let read_range = D3D12_RANGE {
                Begin: 0,
                End: size_of::<StatsRaw>(),
            };
            let empty_write = D3D12_RANGE { Begin: 0, End: 0 };
            // SAFETY: GPU completion verified before reading mapped readback memory.
            let raw_value = unsafe {
                if self.readbacks[index]
                    .buf
                    .Map(0, Some(&read_range), Some(&mut pointer))
                    .is_ok()
                    && !pointer.is_null()
                {
                    let unaligned = ptr::read_unaligned(pointer.cast::<StatsRaw>());
                    self.readbacks[index].buf.Unmap(0, Some(&empty_write));
                    Some(unaligned)
                } else {
                    None
                }
            };
            self.readbacks[index].state = SlotState::Free;
            let Some(raw_value) = raw_value else { continue };

            let matched_header = self
                .latest_hdr_pair
                .filter(|&(header_frame, _)| header_frame.abs_diff(meta.frame) <= 2)
                .map(|(_, pair)| pair);
            let analysis = analyze_stats(&raw_value, &meta, matched_header.as_ref(), minimum_px);

            self.totals.frames_analyzed = self.totals.frames_analyzed.saturating_add(1);
            let anom_flags = anomaly_flags(analysis.flags);
            if anom_flags != 0 {
                self.totals.event_frames = self.totals.event_frames.saturating_add(1);
                self.totals.last_event_frame = meta.frame;
            }
            if analysis.flags & (MVF_FLAG_ABA_BRIGHT | MVF_FLAG_ABA_DARK | MVF_FLAG_ABA_CHROMA) != 0
            {
                self.totals.aba_frames = self.totals.aba_frames.saturating_add(1);
            }
            if analysis.flags & MVF_FLAG_ABBA_2F != 0 {
                self.totals.abba_frames = self.totals.abba_frames.saturating_add(1);
            }
            if analysis.flags & (MVF_FLAG_NAN_INF | MVF_FLAG_HDR_IN_NAN | MVF_FLAG_HDR_OUT_NAN) != 0
            {
                self.totals.nan_frames = self.totals.nan_frames.saturating_add(1);
            }
            if analysis.flags & MVF_FLAG_BLACK_FRAME != 0 {
                self.totals.black_frames = self.totals.black_frames.saturating_add(1);
            }
            if analysis.flags & MVF_FLAG_FLAT_FRAME != 0 {
                self.totals.flat_frames = self.totals.flat_frames.saturating_add(1);
            }
            if analysis.flags & MVF_FLAG_MV_MISSING != 0 {
                self.totals.mv_missing_frames = self.totals.mv_missing_frames.saturating_add(1);
            }
            if analysis.flags & MVF_FLAG_MV_BROKEN != 0 {
                self.totals.mv_broken_frames = self.totals.mv_broken_frames.saturating_add(1);
            }
            if analysis.flags & MVF_FLAG_FIREFLY != 0 {
                self.totals.firefly_frames = self.totals.firefly_frames.saturating_add(1);
            }
            self.totals.max_aba_px = self.totals.max_aba_px.max(analysis.aba_total_px);
            if let Some(w) = analysis.worst {
                self.totals.max_spike_milli = self.totals.max_spike_milli.max(w.spike_milli);
            }

            let (worst_x, worst_y) = analysis.worst.map_or((0, 0), |w| (w.x, w.y));
            self.last_qa = MvFlickerSnapshot {
                enabled: u32::from(active_mode),
                last_flags: analysis.flags,
                frames_analyzed: self.totals.frames_analyzed,
                event_frames: self.totals.event_frames,
                nan_frames: self.totals.nan_frames,
                black_frames: self.totals.black_frames,
                last_aba_px: analysis.aba_total_px,
                last_abba_px: analysis.abba_2f_px,
                last_nan_px: analysis.nan_inf_px,
                max_aba_px: self.totals.max_aba_px,
                max_spike_milli: self.totals.max_spike_milli,
                hdr_in_nan_total: self.totals.hdr_in_nan_total,
                hdr_out_nan_total: self.totals.hdr_out_nan_total,
                last_tile_mask: analysis.tile_mask,
                bbox_x0: analysis.bbox[0],
                bbox_y0: analysis.bbox[1],
                bbox_x1: analysis.bbox[2],
                bbox_y1: analysis.bbox[3],
                ring_w: meta.ring_wh[0].min(u32::from(u16::MAX)) as u16,
                ring_h: meta.ring_wh[1].min(u32::from(u16::MAX)) as u16,
                worst_x,
                worst_y,
                last_valid_frac: analysis.valid_frac,
                last_mean_mv_px: analysis.mean_mv_px,
                last_mean_luma: analysis.mean_luma,
                last_luma_std: analysis.luma_std,
                last_event_frame: self.totals.last_event_frame,
            };
            qa_remote::set_mv_flicker(self.last_qa);

            if should_log_event(
                active_mode,
                analysis.flags,
                self.totals.logged_events,
                self.last_event_log,
                current_time,
            ) {
                let text_line = format_event_jsonl(&meta, &analysis);
                self.write_jsonl_line(&text_line);
                if anom_flags != 0 {
                    self.totals.logged_events = self.totals.logged_events.saturating_add(1);
                    self.last_event_log = Some(current_time);
                }
            } else if anom_flags != 0 {
                self.totals.suppressed_events = self.totals.suppressed_events.saturating_add(1);
            }

            if anom_flags != 0 {
                let ev = self.totals.event_frames;
                if ev == 1 || ev % 50 == 0 {
                    tracing::warn!(
                        frame = meta.frame,
                        events = ?flag_names(analysis.flags),
                        aba_px = analysis.aba_total_px,
                        abba_px = analysis.abba_2f_px,
                        nan_px = analysis.nan_inf_px,
                        hdr_in_nan = analysis.hdr_in_nan_inf,
                        hdr_out_nan = analysis.hdr_out_nan_inf,
                        valid_frac = format_args!("{:.3}", analysis.valid_frac),
                        mean_luma = format_args!("{:.3}", analysis.mean_luma),
                        event_frames = ev,
                        "mv_flicker: visual anomaly detected"
                    );
                }
                if mini_pix::active() {
                    let is_nan = analysis.flags
                        & (MVF_FLAG_NAN_INF | MVF_FLAG_HDR_IN_NAN | MVF_FLAG_HDR_OUT_NAN)
                        != 0;
                    let is_aba = analysis.flags
                        & (MVF_FLAG_ABA_BRIGHT
                            | MVF_FLAG_ABA_DARK
                            | MVF_FLAG_ABA_CHROMA
                            | MVF_FLAG_ABBA_2F)
                        != 0;
                    if (is_nan || is_aba)
                        && self.last_mini_pix.is_none_or(|this_last_mini_pix| {
                            current_time.saturating_duration_since(this_last_mini_pix)
                                >= MINI_PIX_COOLDOWN
                        })
                    {
                        self.last_mini_pix = Some(current_time);
                        mini_pix::request_anomaly_dump(if is_nan {
                            "mv_flicker_nan"
                        } else {
                            "mv_flicker_aba"
                        });
                    }
                }
            }
        }
    }
}

fn with_engine<R>(device: &ID3D12Device, callback: impl FnOnce(&mut Engine) -> R) -> Option<R> {
    if INIT_FAILED.load(Ordering::Relaxed) {
        return None;
    }
    let mut lock_guard = STATE
        .lock()
        .unwrap_or_else(|this_error| this_error.into_inner());
    let dev_raw = device.as_raw() as usize;
    let needs_initial = match lock_guard.as_ref() {
        Some(eng) => eng.shared.device_raw != dev_raw,
        None => true,
    };
    if needs_initial {
        match Engine::new(device) {
            Ok(eng) => *lock_guard = Some(eng),
            Err(e) => {
                INIT_FAILED.store(true, Ordering::Relaxed);
                tracing::warn!(error = %e, "mv_flicker: GPU watchdog init failed; disabling for this run");
                return None;
            }
        }
    }
    lock_guard.as_mut().map(callback)
}

fn srv_2d(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: mvfg::read_format(format),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                ..Default::default()
            },
        },
    }
}

fn uav_2d(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV {
                MipSlice: 0,
                PlaneSlice: 0,
            },
        },
    }
}

fn uav_raw_buffer(number_u32: u32) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                FirstElement: 0,
                NumElements: number_u32,
                StructureByteStride: 0,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            },
        },
    }
}

fn uav_barrier_all() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: ManuallyDrop::new(None),
            }),
        },
    }
}

// ---------------------------------------------------------------------------
// Stage B: Per-frame Present hook (`present_plain` and `dlssfg::present_frame`)
// ---------------------------------------------------------------------------

/// Records `PASS 0..3` + async readback copy onto `list`.
///
/// Guarantees:
/// - `color_res` is returned in its exact incoming `color_state`.
/// - `mv_inputs.depth` and `mv_inputs.vectors` remain in `NON_PIXEL_SHADER_RESOURCE`.
/// - Returns a [`PresentTicket`] that MUST be passed to [`commit_main_flight`],
///   [`commit_direct_fence`], or [`abort_ticket`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_present(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    color_resource: &ID3D12Resource,
    color_state: D3D12_RESOURCE_STATES,
    color_wh: [u32; 2],
    color_format: DXGI_FORMAT,
    frame: u64,
    present_sequence: u64,
    mv_inputs: Option<&WatchdogInputs>,
) -> Option<PresentTicket> {
    if !enabled() || color_wh[0] == 0 || color_wh[1] == 0 {
        return None;
    }
    let device = &host.device;
    let screen_state = qa_remote::current_screen_state();
    let is_header = is_float_hdr_format(color_format);

    with_engine(device, |eng| {
        eng.drain_present_completed(host::finished());

        let slot_index = eng
            .readbacks
            .iter()
            .position(|s| matches!(s.state, SlotState::Free))?;

        let ring_wh = compute_ring_size(color_wh);
        eng.ensure_ring(device, ring_wh)?;

        // Reject stale non-consumed `SUBMITTED` copies when FG is off and no upscale ran this frame.
        let fresh_mv = mv_inputs.filter(|mv_input| {
            mv_input.submit_gen == 0 || mv_input.submit_gen != eng.last_submit_gen
        });
        if let Some(this_fresh_mv) = fresh_mv
            && this_fresh_mv.submit_gen != 0
        {
            eng.last_submit_gen = this_fresh_mv.submit_gen;
        }

        let render_wh = fresh_mv.map_or([0, 0], |this_fresh_mv| this_fresh_mv.render);
        let mv_reset = fresh_mv.is_some_and(|this_fresh_mv| this_fresh_mv.reset);
        let has_mv = fresh_mv.is_some();

        let reset_history = should_reset_history(
            eng.prev_color_wh,
            color_wh,
            eng.prev_render_wh,
            render_wh,
            eng.prev_present_seq,
            present_sequence,
            screen_state,
            mv_reset,
            has_mv,
        );
        if reset_history {
            eng.history_len = 0;
        }
        eng.frames_since_reset =
            frames_since_reset_after(eng.frames_since_reset, eng.history_len == 0);
        eng.playing_frames = playing_frames_after(
            eng.playing_frames,
            screen_state,
            mv_reset,
            eng.prev_color_wh,
            color_wh,
        );
        eng.prev_color_wh = color_wh;
        if render_wh != [0, 0] {
            eng.prev_render_wh = render_wh;
        }
        eng.prev_present_seq = present_sequence;

        let current_index = eng.ring_cursor;
        let slot_b = (current_index + HISTORY_SLOTS - 1) % HISTORY_SLOTS;
        let slot_a = (current_index + HISTORY_SLOTS - 2) % HISTORY_SLOTS;
        let slot_a0 = (current_index + HISTORY_SLOTS - 3) % HISTORY_SLOTS;

        let next_history_length = if has_mv {
            (eng.history_len + 1).min(HISTORY_SLOTS)
        } else {
            0
        };
        let (run_analyze, run_4f) =
            analysis_passes(has_mv, next_history_length, eng.frames_since_reset);

        // SAFETY: live color resource.
        let color_descriptor = unsafe { color_resource.GetDesc() };
        let needs_copy = color_descriptor.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 != 0;
        let srv_color_resource = if needs_copy {
            eng.ensure_color_copy(device, color_wh, color_format)?
        } else {
            color_resource.clone()
        };

        let ring = eng.ring.as_ref()?;
        let (mv_size, depth_size, vscale_ring, planes, depth_inv) =
            if let Some(this_fresh_mv) = fresh_mv {
                // SAFETY: live depth resource.
                let d_descriptor = unsafe { this_fresh_mv.depth.GetDesc() };
                let mv_w = this_fresh_mv.vectors_size[0].max(1);
                let mv_h = this_fresh_mv.vectors_size[1].max(1);
                let sx = if this_fresh_mv.vectors_scale[0] == 0.0 {
                    1.0
                } else {
                    this_fresh_mv.vectors_scale[0]
                };
                let sy = if this_fresh_mv.vectors_scale[1] == 0.0 {
                    1.0
                } else {
                    this_fresh_mv.vectors_scale[1]
                };
                let vs_ring = [
                    sx * (ring_wh[0] as f32 / mv_w as f32),
                    sy * (ring_wh[1] as f32 / mv_h as f32),
                ];
                (
                    [mv_w, mv_h],
                    [d_descriptor.Width as u32, d_descriptor.Height],
                    vs_ring,
                    this_fresh_mv.planes,
                    this_fresh_mv.depth_inverted,
                )
            } else {
                ([0, 0], [0, 0], [1.0, 1.0], [0.1, 10000.0], true)
            };

        let mut flag_bits = 0u32;
        if depth_inv {
            flag_bits |= F_DEPTH_INVERTED;
        }
        if is_header {
            flag_bits |= F_HDR;
        }
        if mv_flip_enabled() {
            flag_bits |= F_MVFLIP;
        }
        if has_mv {
            flag_bits |= F_HAS_MV_DEPTH;
        }
        if run_4f {
            flag_bits |= F_HAS_4FRAME;
        }

        let constants = Constants {
            color_sz: color_wh,
            ring_sz: ring_wh,
            mv_sz: mv_size,
            depth_sz: depth_size,
            vscale_ring,
            nearp: planes[0],
            farp: planes[1],
            aba_thresh: configured_aba_thresh(),
            chroma_thresh: DEFAULT_CHROMA_THRESH,
            flags: flag_bits,
            stats_offset: 0,
        };

        let null_srv = srv_2d(DXGI_FORMAT_R16G16B16A16_FLOAT);
        let null_uav_texture = uav_2d(DXGI_FORMAT_R16G16B16A16_FLOAT);
        let statistics_uav = uav_raw_buffer((size_of::<StatsRaw>() / 4) as u32);
        let ld_uav = uav_2d(DXGI_FORMAT_R16G16B16A16_FLOAT);
        let mv_uav = uav_2d(DXGI_FORMAT_R16G16_FLOAT);
        let ld_srv = srv_2d(DXGI_FORMAT_R16G16B16A16_FLOAT);
        let mv_srv = srv_2d(DXGI_FORMAT_R16G16_FLOAT);
        let color_srv = srv_2d(color_format);

        // Table 1: PASS 0 (clear) + PASS 1 (capture into ring[cur_idx]).
        let (cap_base, cap_gpu) = eng.shared.alloc_table();
        // Table 2: PASS 2 (analyze) + PASS 3 (worst sample) reading ring[cur_idx] as C.
        let (an_base, an_gpu) = eng.shared.alloc_table();

        // SAFETY: live resources and dedicated descriptor table slots.
        unsafe {
            // Populate Table 1 (capture)
            device.CreateShaderResourceView(
                &srv_color_resource,
                Some(&color_srv),
                eng.shared.cpu_handle(cap_base, 0),
            );
            if let Some(this_fresh_mv) = fresh_mv {
                let d_srv = srv_2d(this_fresh_mv.depth.GetDesc().Format);
                let m_srv = srv_2d(this_fresh_mv.vectors.GetDesc().Format);
                device.CreateShaderResourceView(
                    &this_fresh_mv.depth,
                    Some(&d_srv),
                    eng.shared.cpu_handle(cap_base, 1),
                );
                device.CreateShaderResourceView(
                    &this_fresh_mv.vectors,
                    Some(&m_srv),
                    eng.shared.cpu_handle(cap_base, 2),
                );
            } else {
                device.CreateShaderResourceView(
                    None,
                    Some(&null_srv),
                    eng.shared.cpu_handle(cap_base, 1),
                );
                device.CreateShaderResourceView(
                    None,
                    Some(&null_srv),
                    eng.shared.cpu_handle(cap_base, 2),
                );
            }
            for index in 3..SRV_COUNT {
                device.CreateShaderResourceView(
                    None,
                    Some(&null_srv),
                    eng.shared.cpu_handle(cap_base, index),
                );
            }
            device.CreateUnorderedAccessView(
                &eng.shared.stats_gpu,
                None::<&ID3D12Resource>,
                Some(&statistics_uav),
                eng.shared.cpu_handle(cap_base, SRV_COUNT),
            );
            device.CreateUnorderedAccessView(
                &ring.luma_depth[current_index],
                None::<&ID3D12Resource>,
                Some(&ld_uav),
                eng.shared.cpu_handle(cap_base, SRV_COUNT + 1),
            );
            device.CreateUnorderedAccessView(
                &ring.mv[current_index],
                None::<&ID3D12Resource>,
                Some(&mv_uav),
                eng.shared.cpu_handle(cap_base, SRV_COUNT + 2),
            );

            // Populate Table 2 (analyze + worst sample)
            if run_analyze {
                for index in 0..3 {
                    device.CreateShaderResourceView(
                        None,
                        Some(&null_srv),
                        eng.shared.cpu_handle(an_base, index),
                    );
                }
                device.CreateShaderResourceView(
                    &ring.luma_depth[slot_a0],
                    Some(&ld_srv),
                    eng.shared.cpu_handle(an_base, 3),
                );
                device.CreateShaderResourceView(
                    &ring.luma_depth[slot_a],
                    Some(&ld_srv),
                    eng.shared.cpu_handle(an_base, 4),
                );
                device.CreateShaderResourceView(
                    &ring.luma_depth[slot_b],
                    Some(&ld_srv),
                    eng.shared.cpu_handle(an_base, 5),
                );
                device.CreateShaderResourceView(
                    &ring.luma_depth[current_index],
                    Some(&ld_srv),
                    eng.shared.cpu_handle(an_base, 6),
                );
                device.CreateShaderResourceView(
                    &ring.mv[slot_a],
                    Some(&mv_srv),
                    eng.shared.cpu_handle(an_base, 7),
                );
                device.CreateShaderResourceView(
                    &ring.mv[slot_b],
                    Some(&mv_srv),
                    eng.shared.cpu_handle(an_base, 8),
                );
                device.CreateShaderResourceView(
                    &ring.mv[current_index],
                    Some(&mv_srv),
                    eng.shared.cpu_handle(an_base, 9),
                );
                device.CreateUnorderedAccessView(
                    &eng.shared.stats_gpu,
                    None::<&ID3D12Resource>,
                    Some(&statistics_uav),
                    eng.shared.cpu_handle(an_base, SRV_COUNT),
                );
                device.CreateUnorderedAccessView(
                    None::<&ID3D12Resource>,
                    None::<&ID3D12Resource>,
                    Some(&null_uav_texture),
                    eng.shared.cpu_handle(an_base, SRV_COUNT + 1),
                );
                device.CreateUnorderedAccessView(
                    None::<&ID3D12Resource>,
                    None::<&ID3D12Resource>,
                    Some(&null_uav_texture),
                    eng.shared.cpu_handle(an_base, SRV_COUNT + 2),
                );
            }

            // Prepare color resource for SRV read
            if needs_copy {
                if color_state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                    list.ResourceBarrier(&[transition(
                        color_resource,
                        color_state,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                }
                list.ResourceBarrier(&[transition(
                    &srv_color_resource,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
                list.CopyResource(&srv_color_resource, color_resource);
                list.ResourceBarrier(&[transition(
                    &srv_color_resource,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
                if color_state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                    list.ResourceBarrier(&[transition(
                        color_resource,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        color_state,
                    )]);
                }
            } else if color_state != D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE {
                list.ResourceBarrier(&[transition(
                    color_resource,
                    color_state,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
            }

            // Transition current ring slot into UAV for PASS 1 capture
            list.ResourceBarrier(&[
                transition(
                    &ring.luma_depth[current_index],
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                ),
                transition(
                    &ring.mv[current_index],
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                ),
            ]);

            let uav_bar = uav_barrier_all();
            list.SetDescriptorHeaps(&[Some(eng.shared.views.clone())]);
            list.SetComputeRootSignature(&eng.shared.root);
            list.SetComputeRoot32BitConstants(0, CONSTANTS_WORDS, (&raw const constants).cast(), 0);
            list.SetComputeRootDescriptorTable(1, cap_gpu);

            // PASS 0: Clear 512B stats
            list.SetPipelineState(&eng.shared.pipelines[PASS_CLEAR]);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(slice::from_ref(&uav_bar));

            // PASS 1: Capture full-res color + depth + MV into ring[cur_idx]
            list.SetPipelineState(&eng.shared.pipelines[PASS_CAPTURE]);
            list.Dispatch(ring_wh[0].div_ceil(8), ring_wh[1].div_ceil(8), 1);

            // Restore color_res to its exact incoming state (if we transitioned it directly)
            if !needs_copy && color_state != D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE {
                list.ResourceBarrier(&[transition(
                    color_resource,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    color_state,
                )]);
            }

            // Transition current ring slot back to NON_PIXEL_SHADER_RESOURCE (rest state + readable by PASS 2/3)
            list.ResourceBarrier(&[
                transition(
                    &ring.luma_depth[current_index],
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                ),
                transition(
                    &ring.mv[current_index],
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                ),
                uav_barrier_all(),
            ]);

            // PASS 2 + PASS 3: ABA/ABBA analysis + exact worst-pixel sample
            if run_analyze {
                list.SetComputeRootDescriptorTable(1, an_gpu);
                list.SetPipelineState(&eng.shared.pipelines[PASS_ANALYZE]);
                list.Dispatch(ring_wh[0].div_ceil(8), ring_wh[1].div_ceil(8), 1);
                list.ResourceBarrier(slice::from_ref(&uav_bar));

                list.SetPipelineState(&eng.shared.pipelines[PASS_WORST_SAMPLE]);
                list.Dispatch(1, 1, 1);
            }

            // Copy 512B stats buffer into async readback slot and restore stats_gpu to UAV
            list.ResourceBarrier(&[transition(
                &eng.shared.stats_gpu,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.CopyResource(&eng.readbacks[slot_index].buf, &eng.shared.stats_gpu);
            list.ResourceBarrier(&[transition(
                &eng.shared.stats_gpu,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }

        eng.ring_cursor = (current_index + 1) % HISTORY_SLOTS;
        eng.history_len = next_history_length;
        eng.readbacks[slot_index].state = SlotState::Recording;

        Some(PresentTicket {
            slot_idx: slot_index,
            meta: FrameMeta {
                frame,
                present_seq: present_sequence,
                color_wh,
                ring_wh,
                render_wh,
                screen_state,
                has_mv_depth: has_mv,
                analyzed: run_analyze,
                analyzed_4f: run_4f,
                reset_frame: reset_history,
                frames_since_reset: eng.frames_since_reset,
                playing_frames: eng.playing_frames,
                is_hdr: is_header,
                unix_ms: unix_ms_now(),
            },
        })
    })
    .flatten()
}

/// Commits a [`PresentTicket`] recorded on the main `present_plain` command list (`flown == 0`
/// means the submission ran synchronously and is already complete).
pub(crate) fn commit_main_flight(ticket: Option<PresentTicket>, flown: u64) {
    let Some(ticket) = ticket else { return };
    let mut lock_guard = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let Some(eng) = lock_guard.as_mut() else {
        return;
    };
    let completion = if flown == 0 {
        SlotCompletion::Immediate
    } else {
        SlotCompletion::MainFlight(flown)
    };
    eng.readbacks[ticket.slot_idx].state = SlotState::InFlight {
        completion,
        meta: ticket.meta,
    };
}

/// Commits a [`PresentTicket`] recorded on a dedicated fence (e.g., `dlssfg::Presenting::fence`).
pub(crate) fn commit_direct_fence(ticket: Option<PresentTicket>, fence: ID3D12Fence, value: u64) {
    let Some(ticket) = ticket else { return };
    let mut lock_guard = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let Some(eng) = lock_guard.as_mut() else {
        return;
    };
    eng.readbacks[ticket.slot_idx].state = SlotState::InFlight {
        completion: SlotCompletion::DirectFence(fence, value),
        meta: ticket.meta,
    };
}

/// Releases a [`PresentTicket`] if its command list was aborted before submission.
pub(crate) fn abort_ticket(ticket: Option<PresentTicket>) {
    let Some(ticket) = ticket else { return };
    let mut lock_guard = STATE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(eng) = lock_guard.as_mut() {
        eng.readbacks[ticket.slot_idx].state = SlotState::Free;
    }
}

/// Drains all completed present + HDR readback slots without ever blocking the GPU.
pub(crate) fn drain_completed(completed_main_flight: u64) {
    if !enabled() {
        return;
    }
    let mut lock_guard = STATE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(eng) = lock_guard.as_mut() {
        eng.drain_present_completed(completed_main_flight);
    }
}

// ---------------------------------------------------------------------------
// Stage A: Pre-tonemap HDR scan on upscaler input & output (`dlss.rs`/`fsr.rs`)
// ---------------------------------------------------------------------------

struct HdrSlotGuard {
    slot_idx: Option<usize>,
    frame: u64,
}

impl HdrSlotGuard {
    fn commit(mut self, fence: QueueFence) {
        if let Some(index) = self.slot_idx.take() {
            let mut lock_guard = STATE.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(eng) = lock_guard.as_mut() {
                if fence.value == u64::MAX {
                    eng.hdr_readbacks[index].state = HdrSlotState::Free;
                } else {
                    eng.hdr_readbacks[index].state = HdrSlotState::InFlight {
                        fence,
                        frame: self.frame,
                    };
                }
            }
        }
    }
}

impl Drop for HdrSlotGuard {
    fn drop(&mut self) {
        if let Some(idx) = self.slot_idx.take() {
            let mut lock_guard = STATE.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(eng) = lock_guard.as_mut()
                && matches!(eng.hdr_readbacks[idx].state, HdrSlotState::Recording)
            {
                eng.hdr_readbacks[idx].state = HdrSlotState::Free;
            }
        }
    }
}

fn can_scan_hdr_texture(resource: &ID3D12Resource) -> Option<(DXGI_FORMAT, [u32; 2])> {
    // SAFETY: live D3D12 resource.
    let descriptor = unsafe { resource.GetDesc() };
    if descriptor.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || descriptor.DepthOrArraySize != 1
        || descriptor.SampleDesc.Count != 1
        || descriptor.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 != 0
        || !is_float_hdr_format(descriptor.Format)
    {
        return None;
    }
    Some((
        descriptor.Format,
        [descriptor.Width as u32, descriptor.Height],
    ))
}

/// Stage A pre-tonemap HDR NaN / Inf / firefly scan on upscaler `color_in` (already in
/// `NON_PIXEL_SHADER_RESOURCE`) and `color_out` (in `LAYOUT_UNORDERED_ACCESS`, cleanly bracketed
/// to `ACCESS_SHADER_RESOURCE` and restored).
///
/// Strictly dormant when `!enabled()` or `!is_hdr` or non-floating-point formats.
pub(crate) fn inspect_hdr(
    host_list: &HostList,
    state: &mut State,
    color_in: Option<&ID3D12Resource>,
    color_out: Option<&ID3D12Resource>,
    render_wh: [u32; 2],
    output_wh: [u32; 2],
    is_header: bool,
) {
    if !enabled() || !is_header {
        return;
    }
    let in_details = color_in.and_then(|this_color_in| {
        can_scan_hdr_texture(this_color_in).map(|(f, size)| (this_color_in, f, size))
    });
    let out_details = color_out.and_then(|this_color_out| {
        can_scan_hdr_texture(this_color_out).map(|(f, size)| (this_color_out, f, size))
    });
    if in_details.is_none() && out_details.is_none() {
        return;
    }
    let Some(host) = host::host() else {
        return;
    };
    let device = &host.device;
    let frame = frame::current();

    let recorded_slot = with_engine(device, |eng| {
        eng.drain_hdr_completed();
        let slot_index = eng
            .hdr_readbacks
            .iter()
            .position(|s| matches!(s.state, HdrSlotState::Free))?;

        let null_srv = srv_2d(DXGI_FORMAT_R16G16B16A16_FLOAT);
        let null_uav_texture = uav_2d(DXGI_FORMAT_R16G16B16A16_FLOAT);
        let header_uav = uav_raw_buffer((size_of::<HdrStatsPair>() / 4) as u32);

        let (in_base, in_gpu) = eng.shared.alloc_table();
        let (out_base, out_gpu) = eng.shared.alloc_table();

        let this_list = &host_list.list;
        host_list.foreign(|| unsafe {
            // Table for clear + hdr_in
            if let Some((resource, format, _)) = in_details {
                let srv_2d_result = srv_2d(format);
                device.CreateShaderResourceView(
                    resource,
                    Some(&srv_2d_result),
                    eng.shared.cpu_handle(in_base, 0),
                );
            } else {
                device.CreateShaderResourceView(
                    None,
                    Some(&null_srv),
                    eng.shared.cpu_handle(in_base, 0),
                );
            }
            for index in 1..SRV_COUNT {
                device.CreateShaderResourceView(
                    None,
                    Some(&null_srv),
                    eng.shared.cpu_handle(in_base, index),
                );
            }
            device.CreateUnorderedAccessView(
                &eng.shared.hdr_stats_gpu,
                None::<&ID3D12Resource>,
                Some(&header_uav),
                eng.shared.cpu_handle(in_base, SRV_COUNT),
            );
            device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&null_uav_texture),
                eng.shared.cpu_handle(in_base, SRV_COUNT + 1),
            );
            device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&null_uav_texture),
                eng.shared.cpu_handle(in_base, SRV_COUNT + 2),
            );

            // Table for hdr_out
            if let Some((resource, format, _)) = out_details {
                let srv_2d_result = srv_2d(format);
                device.CreateShaderResourceView(
                    resource,
                    Some(&srv_2d_result),
                    eng.shared.cpu_handle(out_base, 0),
                );
                for index in 1..SRV_COUNT {
                    device.CreateShaderResourceView(
                        None,
                        Some(&null_srv),
                        eng.shared.cpu_handle(out_base, index),
                    );
                }
                device.CreateUnorderedAccessView(
                    &eng.shared.hdr_stats_gpu,
                    None::<&ID3D12Resource>,
                    Some(&header_uav),
                    eng.shared.cpu_handle(out_base, SRV_COUNT),
                );
                device.CreateUnorderedAccessView(
                    None::<&ID3D12Resource>,
                    None::<&ID3D12Resource>,
                    Some(&null_uav_texture),
                    eng.shared.cpu_handle(out_base, SRV_COUNT + 1),
                );
                device.CreateUnorderedAccessView(
                    None::<&ID3D12Resource>,
                    None::<&ID3D12Resource>,
                    Some(&null_uav_texture),
                    eng.shared.cpu_handle(out_base, SRV_COUNT + 2),
                );
            }

            let uav_bar = uav_barrier_all();
            this_list.SetDescriptorHeaps(&[Some(eng.shared.views.clone())]);
            this_list.SetComputeRootSignature(&eng.shared.root);

            // PASS 0 with F_CLEAR_HDR clears 128-byte HDR scan pair
            let clear_c = Constants {
                flags: F_CLEAR_HDR,
                ..Constants::default()
            };
            this_list.SetComputeRoot32BitConstants(
                0,
                CONSTANTS_WORDS,
                (&raw const clear_c).cast(),
                0,
            );
            this_list.SetComputeRootDescriptorTable(1, in_gpu);
            this_list.SetPipelineState(&eng.shared.pipelines[PASS_CLEAR]);
            this_list.Dispatch(1, 1, 1);
            this_list.ResourceBarrier(slice::from_ref(&uav_bar));

            this_list.SetPipelineState(&eng.shared.pipelines[PASS_HDR_SCAN]);

            // Scan upscaler HDR input (already in NON_PIXEL_SHADER_RESOURCE)
            if let Some((_, _, texture_size)) = in_details {
                let scan_w = render_wh[0].min(texture_size[0]).max(1);
                let scan_h = render_wh[1].min(texture_size[1]).max(1);
                let c_in = Constants {
                    color_sz: [scan_w, scan_h],
                    flags: F_HDR,
                    stats_offset: 0,
                    ..Constants::default()
                };
                this_list.SetComputeRoot32BitConstants(
                    0,
                    CONSTANTS_WORDS,
                    (&raw const c_in).cast(),
                    0,
                );
                this_list.Dispatch(scan_w.div_ceil(16), scan_h.div_ceil(16), 1);
            }

            // Scan upscaler HDR output (bracket LAYOUT_UNORDERED_ACCESS -> ACCESS_SHADER_RESOURCE -> restore)
            if let Some((resource, _, texture_size)) = out_details {
                let [there, back] = barriers::around(
                    resource,
                    FIRST_SUBRESOURCE,
                    LAYOUT_UNORDERED_ACCESS,
                    ACCESS_SHADER_RESOURCE,
                );
                barriers::record_textures(this_list, &[there]);
                let scan_w = output_wh[0].min(texture_size[0]).max(1);
                let scan_h = output_wh[1].min(texture_size[1]).max(1);
                let c_out = Constants {
                    color_sz: [scan_w, scan_h],
                    flags: F_HDR,
                    stats_offset: size_of::<HdrScanRaw>() as u32,
                    ..Constants::default()
                };
                this_list.SetComputeRoot32BitConstants(
                    0,
                    CONSTANTS_WORDS,
                    (&raw const c_out).cast(),
                    0,
                );
                this_list.SetComputeRootDescriptorTable(1, out_gpu);
                this_list.Dispatch(scan_w.div_ceil(16), scan_h.div_ceil(16), 1);
                barriers::record_textures(this_list, &[back]);
            }

            // Copy 128-byte HDR scan pair into async readback slot and restore UAV state
            this_list.ResourceBarrier(&[transition(
                &eng.shared.hdr_stats_gpu,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            this_list.CopyResource(
                &eng.hdr_readbacks[slot_index].buf,
                &eng.shared.hdr_stats_gpu,
            );
            this_list.ResourceBarrier(&[transition(
                &eng.shared.hdr_stats_gpu,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        });

        eng.hdr_readbacks[slot_index].state = HdrSlotState::Recording;
        Some(slot_index)
    })
    .flatten();

    if let Some(slot_index) = recorded_slot {
        state.after_foreign(host_list);
        let lock_guard = HdrSlotGuard {
            slot_idx: Some(slot_index),
            frame,
        };
        host_list.after_signal(move |fence| lock_guard.commit(fence));
    }
}

// ---------------------------------------------------------------------------
// Shutdown flush
// ---------------------------------------------------------------------------

/// Drains any completed slots, writes the final `run_summary` JSONL event, and logs a concise
/// `tracing::info!` summary. Idempotent and strictly no-op when the watchdog was never active.
pub(crate) fn flush_shutdown() {
    let mut lock_guard = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let Some(eng) = lock_guard.as_mut() else {
        return;
    };
    eng.drain_present_completed(host::finished());
    if eng.summary_flushed || eng.totals.frames_analyzed == 0 {
        return;
    }
    eng.summary_flushed = true;
    let summary = format_summary_jsonl(&eng.totals);
    eng.write_jsonl_line(&summary);
    tracing::info!(
        frames = eng.totals.frames_analyzed,
        event_frames = eng.totals.event_frames,
        aba_frames = eng.totals.aba_frames,
        abba_frames = eng.totals.abba_frames,
        nan_frames = eng.totals.nan_frames,
        black_frames = eng.totals.black_frames,
        flat_frames = eng.totals.flat_frames,
        mv_missing = eng.totals.mv_missing_frames,
        mv_broken = eng.totals.mv_broken_frames,
        max_aba_px = eng.totals.max_aba_px,
        max_spike_milli = eng.totals.max_spike_milli,
        hdr_in_nan = eng.totals.hdr_in_nan_total,
        hdr_out_nan = eng.totals.hdr_out_nan_total,
        "mv_flicker: shutdown summary"
    );
}

// ---------------------------------------------------------------------------
// Unit tests (including real HLSL compilation of all 5 passes under d3dcompiler_47)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qa_remote::{SCREEN_CUTSCENE, SCREEN_LOADING};

    fn sample_meta() -> FrameMeta {
        FrameMeta {
            frame: 120,
            present_seq: 120,
            color_wh: [3840, 2160],
            ring_wh: [960, 540],
            render_wh: [2560, 1440],
            screen_state: SCREEN_PLAYING,
            has_mv_depth: true,
            analyzed: true,
            analyzed_4f: true,
            reset_frame: false,
            frames_since_reset: 120,
            playing_frames: 120,
            is_hdr: true,
            unix_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn all_five_hlsl_passes_compile_cleanly() {
        for pass in 0..PASSES {
            let source = format!("#define PASS {pass}\n{SOURCE}");
            let code =
                crate::host::compile(&source, s!("main"), s!("cs_5_1")).unwrap_or_else(|error| {
                    panic!("mv_flicker PASS {pass} failed to compile: {error}")
                });
            assert!(
                !code.is_empty(),
                "mv_flicker PASS {pass} produced empty bytecode"
            );
        }
    }

    #[test]
    fn dormancy_default_off_and_mode_parsing_and_toggle() {
        assert_eq!(parse_mode("0"), Some(0));
        assert_eq!(parse_mode("off"), Some(0));
        assert_eq!(parse_mode("FALSE"), Some(0));
        assert_eq!(parse_mode("1"), Some(1));
        assert_eq!(parse_mode("on"), Some(1));
        assert_eq!(parse_mode("true"), Some(1));
        assert_eq!(parse_mode("2"), Some(2));
        assert_eq!(parse_mode("verbose"), Some(2));
        assert_eq!(parse_mode("invalid"), None);
        assert_eq!(mode_name(0), "off");
        assert_eq!(mode_name(1), "on");
        assert_eq!(mode_name(2), "verbose");

        // Verify dormancy by default when env var is unset, and live toggle via set_mode.
        let previous = MODE.swap(0, Ordering::AcqRel);
        assert!(!enabled());
        assert_eq!(mode(), 0);
        set_mode(1);
        assert!(enabled());
        assert_eq!(mode(), 1);
        set_mode(2);
        assert!(enabled());
        assert_eq!(mode(), 2);
        set_mode(0);
        assert!(!enabled());
        assert_eq!(mode(), 0);
        MODE.store(previous, Ordering::Release);
    }

    #[test]
    fn ring_size_caps_at_960x540_and_never_zero() {
        assert_eq!(compute_ring_size([3840, 2160]), [960, 540]);
        assert_eq!(compute_ring_size([2560, 1440]), [960, 540]);
        assert_eq!(compute_ring_size([1920, 1080]), [960, 540]);
        assert_eq!(compute_ring_size([1280, 720]), [640, 360]);
        assert_eq!(compute_ring_size([1, 1]), [1, 1]);
    }

    #[test]
    fn stats_luma_mean_stddev_and_black_flat_classification() {
        // 1) All-black gameplay frame
        let mut statistics_raw = StatsRaw::default();
        statistics_raw.valid_color_px = 1000;
        statistics_raw.luma_sum_fixed = 0;
        statistics_raw.luma_sq_sum_fixed = 0;
        statistics_raw.tracked_valid_px = 900;
        statistics_raw.disoccluded_px = 100;
        let analyze_stats_result = analyze_stats(&statistics_raw, &sample_meta(), None, 16);
        assert_eq!(
            analyze_stats_result.flags & MVF_FLAG_BLACK_FRAME,
            MVF_FLAG_BLACK_FRAME
        );
        assert_eq!(analyze_stats_result.flags & MVF_FLAG_FLAT_FRAME, 0);
        assert!(analyze_stats_result.mean_luma < 0.001);
        assert!(analyze_stats_result.luma_std < 0.001);

        // 2) Uniform mid-gray flat frame (Y = 128/255)
        statistics_raw.luma_sum_fixed = 1000 * 128;
        statistics_raw.luma_sq_sum_fixed = (1000 * 128 * 128) / 16;
        let analyze_stats_result = analyze_stats(&statistics_raw, &sample_meta(), None, 16);
        assert_eq!(analyze_stats_result.flags & MVF_FLAG_BLACK_FRAME, 0);
        assert_eq!(
            analyze_stats_result.flags & MVF_FLAG_FLAT_FRAME,
            MVF_FLAG_FLAT_FRAME
        );
        assert!((analyze_stats_result.mean_luma - (128.0 / 255.0)).abs() < 0.002);
        assert!(analyze_stats_result.luma_std < 0.002);

        // 3) High-contrast scene (half 50/255, half 200/255) -> neither black nor flat
        statistics_raw.luma_sum_fixed = 500 * 50 + 500 * 200;
        statistics_raw.luma_sq_sum_fixed = (500 * 50 * 50 + 500 * 200 * 200) / 16;
        let analyze_stats_result = analyze_stats(&statistics_raw, &sample_meta(), None, 16);
        assert_eq!(
            analyze_stats_result.flags & (MVF_FLAG_BLACK_FRAME | MVF_FLAG_FLAT_FRAME),
            0
        );
        assert!((analyze_stats_result.mean_luma - (125.0 / 255.0)).abs() < 0.005);
        assert!((analyze_stats_result.luma_std - (75.0 / 255.0)).abs() < 0.01);

        // 4) Black loading screen must NOT trigger BLACK_FRAME
        let mut loading_metadata = sample_meta();
        loading_metadata.screen_state = SCREEN_LOADING;
        statistics_raw.luma_sum_fixed = 0;
        statistics_raw.luma_sq_sum_fixed = 0;
        let analyze_stats_result = analyze_stats(&statistics_raw, &loading_metadata, None, 16);
        assert_eq!(analyze_stats_result.flags & MVF_FLAG_BLACK_FRAME, 0);
    }

    #[test]
    fn aba_abba_nan_firefly_and_hdr_blame_classification() {
        let mut statistics_raw = StatsRaw::default();
        statistics_raw.valid_color_px = 500_000;
        statistics_raw.luma_sum_fixed = 500_000 * 120;
        statistics_raw.luma_sq_sum_fixed =
            ((250_000u64 * 60 * 60 + 250_000u64 * 180 * 180) / 16) as u32;
        statistics_raw.valid_mv_px = 500_000;
        statistics_raw.mv_mag_sum_fixed = 500_000 * 16; // 1.0 ring px = 4.0 full-res px at 4K
        statistics_raw.tracked_valid_px = 450_000;
        statistics_raw.disoccluded_px = 50_000;
        statistics_raw.aba_bright_px = 24;
        statistics_raw.aba_dark_px = 3; // below min_px=16 -> should NOT set ABA_DARK
        statistics_raw.aba_chroma_px = 18;
        statistics_raw.abba_2f_px = 32;
        statistics_raw.nan_px = 2;
        statistics_raw.firefly_px = 5;
        statistics_raw.bbox_min_x = 120;
        statistics_raw.bbox_min_y = 80;
        statistics_raw.bbox_max_x = 240;
        statistics_raw.bbox_max_y = 190;
        statistics_raw.tile_counts[0] = 5;
        statistics_raw.tile_counts[10] = 40;
        statistics_raw.tile_counts[27] = 15;
        statistics_raw.tile_counts[63] = 2;
        statistics_raw.tile_counts[35] = 80;
        // Pack worst_key: spike_q = 512 (~0.500), x = 200, y = 140
        statistics_raw.worst_key = (512u32 << 22) | (140u32 << 11) | 200u32;
        statistics_raw.worst_y_a_bits = 0.25f32.to_bits();
        statistics_raw.worst_y_b_bits = 0.78f32.to_bits();
        statistics_raw.worst_y_c_bits = 0.26f32.to_bits();
        statistics_raw.worst_z_b_bits = 18.5f32.to_bits();
        statistics_raw.worst_mv_x_bits = (-1.5f32).to_bits();
        statistics_raw.worst_mv_y_bits = 0.75f32.to_bits();

        // Stage A HDR blame: clean input, NaN in upscaler output
        let header = HdrStatsPair {
            input: HdrScanRaw::default(),
            output: HdrScanRaw {
                nan_px: 3,
                ..HdrScanRaw::default()
            },
        };

        let analyze_stats_result =
            analyze_stats(&statistics_raw, &sample_meta(), Some(&header), 16);
        assert_ne!(analyze_stats_result.flags & MVF_FLAG_ABA_BRIGHT, 0);
        assert_eq!(analyze_stats_result.flags & MVF_FLAG_ABA_DARK, 0);
        assert_ne!(analyze_stats_result.flags & MVF_FLAG_ABA_CHROMA, 0);
        assert_ne!(analyze_stats_result.flags & MVF_FLAG_ABBA_2F, 0);
        assert_ne!(analyze_stats_result.flags & MVF_FLAG_NAN_INF, 0);
        assert_ne!(analyze_stats_result.flags & MVF_FLAG_FIREFLY, 0);
        assert_eq!(analyze_stats_result.flags & MVF_FLAG_HDR_IN_NAN, 0);
        assert_ne!(analyze_stats_result.flags & MVF_FLAG_HDR_OUT_NAN, 0);
        assert!((analyze_stats_result.valid_frac - 0.9).abs() < 1e-4);
        assert!((analyze_stats_result.mean_mv_px - 4.0).abs() < 1e-3);
        assert_eq!(analyze_stats_result.bbox, [120, 80, 240, 190]);
        assert_eq!(
            analyze_stats_result.tile_mask,
            (1u64 << 0) | (1u64 << 10) | (1u64 << 27) | (1u64 << 35) | (1u64 << 63)
        );
        assert_eq!(
            analyze_stats_result.hot_tiles,
            vec![(3, 4, 80), (2, 1, 40), (3, 3, 15), (0, 0, 5)]
        );

        let w = analyze_stats_result.worst.expect("worst sample decoded");
        assert_eq!((w.x, w.y), (200, 140));
        assert!((w.spike - (512.0 / 1023.0)).abs() < 1e-4);
        assert_eq!(w.spike_milli, 500);
        assert_eq!(w.y_a, 0.25);
        assert_eq!(w.y_b, 0.78);
        assert_eq!(w.y_c, 0.26);
        assert_eq!(w.z_b, 18.5);
        assert_eq!((w.mv_x, w.mv_y), (-1.5, 0.75));

        let json = format_event_jsonl(&sample_meta(), &analyze_stats_result);
        assert!(json.contains("\"ABA_BRIGHT\""), "{json}");
        assert!(json.contains("\"ABBA_2F\""), "{json}");
        assert!(json.contains("\"HDR_OUT_NAN\""), "{json}");
        assert!(json.contains("\"worst\":{\"x\":200,\"y\":140"), "{json}");
    }

    #[test]
    fn reset_cut_invalidation_and_rate_limiting() {
        assert!(!should_reset_history(
            [3840, 2160],
            [3840, 2160],
            [2560, 1440],
            [2560, 1440],
            10,
            11,
            SCREEN_PLAYING,
            false,
            true
        ));
        assert!(should_reset_history(
            [3840, 2160],
            [3840, 2160],
            [2560, 1440],
            [2560, 1440],
            10,
            11,
            SCREEN_PLAYING,
            true,
            true
        ));
        assert!(should_reset_history(
            [3840, 2160],
            [2560, 1440],
            [2560, 1440],
            [2560, 1440],
            10,
            11,
            SCREEN_PLAYING,
            false,
            true
        ));
        assert!(should_reset_history(
            [3840, 2160],
            [3840, 2160],
            [2560, 1440],
            [1920, 1080],
            10,
            11,
            SCREEN_PLAYING,
            false,
            true
        ));
        assert!(should_reset_history(
            [3840, 2160],
            [3840, 2160],
            [2560, 1440],
            [2560, 1440],
            10,
            13,
            SCREEN_PLAYING,
            false,
            true
        ));
        assert!(should_reset_history(
            [3840, 2160],
            [3840, 2160],
            [2560, 1440],
            [2560, 1440],
            10,
            11,
            SCREEN_CUTSCENE,
            false,
            true
        ));
        assert!(should_reset_history(
            [3840, 2160],
            [3840, 2160],
            [2560, 1440],
            [2560, 1440],
            10,
            11,
            SCREEN_PLAYING,
            false,
            false
        ));

        let t0 = Instant::now();
        assert!(!should_log_event(1, 0, 0, None, t0));
        assert!(should_log_event(2, 0, 500, Some(t0), t0));
        assert!(should_log_event(1, MVF_FLAG_ABA_DARK, 199, Some(t0), t0));
        assert!(!should_log_event(
            1,
            MVF_FLAG_ABA_DARK,
            200,
            Some(t0),
            t0 + Duration::from_millis(500)
        ));
        assert!(should_log_event(
            1,
            MVF_FLAG_ABA_DARK,
            200,
            Some(t0),
            t0 + Duration::from_secs(1)
        ));
    }

    #[test]
    fn a_white_fade_in_before_analysis_is_not_a_flat_frame_but_an_analyzed_one_is() {
        let mut statistics_raw = StatsRaw::default();
        statistics_raw.valid_color_px = 1000;
        statistics_raw.luma_sum_fixed = 1000 * 255;
        statistics_raw.luma_sq_sum_fixed = (1000 * 255 * 255) / 16;
        let mut fade_in = sample_meta();
        fade_in.analyzed = false;
        fade_in.analyzed_4f = false;
        fade_in.frames_since_reset = 0;
        let analyze_stats_result = analyze_stats(&statistics_raw, &fade_in, None, 16);
        assert!(
            analyze_stats_result.mean_luma > 0.99 && analyze_stats_result.luma_std < 0.003,
            "{analyze_stats_result:?}"
        );
        assert_eq!(
            analyze_stats_result.flags & (MVF_FLAG_BLACK_FRAME | MVF_FLAG_FLAT_FRAME),
            0
        );
        assert!(!format_event_jsonl(&fade_in, &analyze_stats_result).contains("FLAT_FRAME"));

        let analyze_stats_result = analyze_stats(&statistics_raw, &sample_meta(), None, 16);
        assert_eq!(
            analyze_stats_result.flags & MVF_FLAG_FLAT_FRAME,
            MVF_FLAG_FLAT_FRAME
        );
        assert_eq!(analyze_stats_result.flags & MVF_FLAG_BLACK_FRAME, 0);

        statistics_raw.luma_sum_fixed = 0;
        statistics_raw.luma_sq_sum_fixed = 0;
        assert_eq!(
            analyze_stats(&statistics_raw, &fade_in, None, 16).flags & MVF_FLAG_BLACK_FRAME,
            0
        );
        assert_eq!(
            analyze_stats(&statistics_raw, &sample_meta(), None, 16).flags & MVF_FLAG_BLACK_FRAME,
            MVF_FLAG_BLACK_FRAME
        );

        let mut empty = sample_meta();
        statistics_raw.valid_color_px = 0;
        empty.analyzed = true;
        assert_eq!(
            analyze_stats(&statistics_raw, &empty, None, 16).flags
                & (MVF_FLAG_BLACK_FRAME | MVF_FLAG_FLAT_FRAME),
            0
        );
    }

    #[test]
    fn without_motion_vectors_a_boot_fade_in_is_ignored_and_a_settled_black_or_flat_frame_is_caught()
     {
        let mut white = StatsRaw::default();
        white.valid_color_px = 1000;
        white.luma_sum_fixed = 1000 * 255;
        white.luma_sq_sum_fixed = (1000 * 255 * 255) / 16;
        let mut black = StatsRaw::default();
        black.valid_color_px = 1000;

        let size = [3840, 2160];
        let mut playing_frames = playing_frames_after(77, SCREEN_LOADING, false, size, size);
        assert_eq!(playing_frames, 0);
        let mut frames_since_reset = 0;
        let mut history_length = 0;
        for frame in 1..=12u32 {
            let reset = should_reset_history(
                size,
                size,
                [0, 0],
                [0, 0],
                0,
                0,
                SCREEN_PLAYING,
                false,
                false,
            );
            assert!(reset, "no motion vectors restart the history every frame");
            if reset {
                history_length = 0;
            }
            frames_since_reset = frames_since_reset_after(frames_since_reset, history_length == 0);
            playing_frames =
                playing_frames_after(playing_frames, SCREEN_PLAYING, false, size, size);
            assert_eq!(playing_frames, frame);
            let (analyzed, analyzed_4f) = analysis_passes(false, 0, frames_since_reset);

            let mut metadata = sample_meta();
            metadata.has_mv_depth = false;
            metadata.analyzed = analyzed;
            metadata.analyzed_4f = analyzed_4f;
            metadata.frames_since_reset = frames_since_reset;
            metadata.playing_frames = playing_frames;
            assert!(!metadata.analyzed && metadata.frames_since_reset == 0);

            let flat = analyze_stats(&white, &metadata, None, 16).flags;
            let dark = analyze_stats(&black, &metadata, None, 16).flags;
            assert_eq!(flat & MVF_FLAG_MV_MISSING, MVF_FLAG_MV_MISSING);
            if frame < SETTLED_PLAYING_FRAMES {
                assert_eq!(
                    flat & (MVF_FLAG_BLACK_FRAME | MVF_FLAG_FLAT_FRAME),
                    0,
                    "fade-in frame {frame}"
                );
                assert_eq!(
                    dark & (MVF_FLAG_BLACK_FRAME | MVF_FLAG_FLAT_FRAME),
                    0,
                    "fade-in frame {frame}"
                );
            } else {
                assert_eq!(
                    flat & (MVF_FLAG_BLACK_FRAME | MVF_FLAG_FLAT_FRAME),
                    MVF_FLAG_FLAT_FRAME,
                    "frame {frame}"
                );
                assert_eq!(
                    dark & (MVF_FLAG_BLACK_FRAME | MVF_FLAG_FLAT_FRAME),
                    MVF_FLAG_BLACK_FRAME,
                    "frame {frame}"
                );
            }
        }

        assert_eq!(
            playing_frames_after(playing_frames, SCREEN_CUTSCENE, false, size, size),
            0
        );
        assert_eq!(
            playing_frames_after(playing_frames, SCREEN_PLAYING, true, size, size),
            1
        );
        assert_eq!(
            playing_frames_after(playing_frames, SCREEN_PLAYING, false, [2560, 1440], size),
            1
        );
        assert_eq!(
            playing_frames_after(u32::MAX, SCREEN_PLAYING, false, size, size),
            u32::MAX
        );
    }

    #[test]
    fn with_motion_vectors_a_settled_frame_still_waits_out_the_post_reset_grace() {
        let mut black = StatsRaw::default();
        black.valid_color_px = 1000;
        let mut metadata = sample_meta();
        metadata.analyzed = false;
        metadata.frames_since_reset = POST_RESET_GRACE_FRAMES - 1;
        assert_eq!(
            analyze_stats(&black, &metadata, None, 16).flags & MVF_FLAG_BLACK_FRAME,
            0
        );
        metadata.frames_since_reset = POST_RESET_GRACE_FRAMES;
        assert_eq!(
            analyze_stats(&black, &metadata, None, 16).flags & MVF_FLAG_BLACK_FRAME,
            MVF_FLAG_BLACK_FRAME
        );
        metadata.playing_frames = SETTLED_PLAYING_FRAMES - 1;
        assert_eq!(
            analyze_stats(&black, &metadata, None, 16).flags & MVF_FLAG_BLACK_FRAME,
            0
        );
    }

    #[test]
    fn analysis_waits_out_the_post_reset_grace_and_jsonl_counts_frames_since_reset() {
        let mut frames_since_reset = 77;
        let mut history_length = 0;
        let mut passes = Vec::new();
        for frame in 0..8 {
            let restarted = frame == 0 || history_length == 0;
            if frame == 0 {
                history_length = 0;
            }
            frames_since_reset = frames_since_reset_after(frames_since_reset, restarted);
            assert_eq!(frames_since_reset, frame);
            history_length = (history_length + 1).min(HISTORY_SLOTS);
            passes.push(analysis_passes(true, history_length, frames_since_reset));

            let mut metadata = sample_meta();
            metadata.frames_since_reset = frames_since_reset;
            metadata.analyzed = passes[frame as usize].0;
            let analyze_stats_result = analyze_stats(&StatsRaw::default(), &metadata, None, 16);
            let json = format_event_jsonl(&metadata, &analyze_stats_result);
            assert!(
                json.contains(&format!("\"frames_since_reset\":{frame},")),
                "{json}"
            );
        }
        let skipped = passes.iter().take_while(|pass| !pass.0).count() as u32;
        assert_eq!(skipped, POST_RESET_GRACE_FRAMES);
        assert!(
            passes[POST_RESET_GRACE_FRAMES as usize..]
                .iter()
                .all(|&(analyze, four)| analyze && four)
        );

        assert_eq!(frames_since_reset_after(u32::MAX, false), u32::MAX);
        assert_eq!(analysis_passes(false, HISTORY_SLOTS, 100), (false, false));
        assert_eq!(analysis_passes(true, 2, 100), (false, false));
        assert_eq!(analysis_passes(true, 3, 100), (true, false));
        assert_eq!(
            analysis_passes(true, HISTORY_SLOTS, POST_RESET_GRACE_FRAMES - 1),
            (false, false)
        );
    }

    #[test]
    fn mv_missing_alone_is_informational_not_anomaly_event() {
        let t0 = Instant::now();
        assert_eq!(anomaly_flags(MVF_FLAG_MV_MISSING), 0);
        assert!(!should_log_event(1, MVF_FLAG_MV_MISSING, 0, None, t0));
        assert!(should_log_event(2, MVF_FLAG_MV_MISSING, 0, None, t0));
        assert_ne!(anomaly_flags(MVF_FLAG_MV_MISSING | MVF_FLAG_NAN_INF), 0);
        assert!(should_log_event(
            1,
            MVF_FLAG_MV_MISSING | MVF_FLAG_NAN_INF,
            0,
            None,
            t0
        ));
    }
}
