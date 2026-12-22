//! Darner-style shared-memory QA state block (`VELO_QA_REMOTE`).
//!
//! Opt-in via `VELO_QA_REMOTE`:
//! - Unset, empty, `0`, `false`, or `off`: completely dormant (single `OnceLock` check, zero overhead).
//! - `1`, `true`, or `on`: maps `Local\VeloQaRemoteV1_<pid>`.
//! - Any other string: maps that exact Win32 file-mapping name.
//!
//! Layout is a fixed 4096-byte (`0x1000`) little-endian `#[repr(C)]` page guarded by a Boehm
//! seqlock at offset `0x10`. External Python/C++ readers open the mapping read-only
//! (`FILE_MAP_READ`), spin while `seq == 0 || (seq & 1) != 0`, read with Acquire barriers,
//! and verify `s1 == s2`.
//!
//! Neither `VELO_QA_REMOTE` nor `VELO_BENCH_ROUTE` triggers `overlay::ingame::bench_mode()`.

use crate::dlss;
use crate::dlss::DITTO;
use crate::dlss::DLSS;
use crate::dlss::DLSS_RR;
use crate::dlss::FSR;
use crate::dlss::OWN;
use crate::dlss::XESS;
use crate::dlssfg;
use crate::draw;
use crate::frame;
use crate::hdr;
use crate::host;
use crate::outputrate;
use crate::overlay::ingame;
use crate::pipeline;
use crate::pipeline::make;
use crate::reflex;
use crate::slfg;
use crate::texheap;
use crate::xefg;
use std::env;
use std::ffi::c_void;
use std::hint;
use std::iter;
use std::mem::{align_of, offset_of, size_of};
use std::process;
use std::ptr;
use std::sync::atomic;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use velo_core::flight;

use velo_ingame_ui::GamePauseState;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_READWRITE, UnmapViewOfFile,
};

pub const QA_REMOTE_MAGIC: [u8; 4] = *b"LRQA";
pub const QA_REMOTE_VERSION: u32 = 1;
pub const QA_REMOTE_SIZE: u32 = 4096;

/// `screen_state` enum values (`0x40`).
pub const SCREEN_BOOT: u32 = 0;
pub const SCREEN_PREWARM: u32 = 1;
pub const SCREEN_BINK: u32 = 2;
pub const SCREEN_LOADING: u32 = 3;
pub const SCREEN_FRONTEND: u32 = 4;
pub const SCREEN_PLAYING: u32 = 5;
pub const SCREEN_NATIVE_PAUSE: u32 = 6;
pub const SCREEN_CUTSCENE: u32 = 7;

/// `flags` bitmask (`0x44`).
pub const FLAG_WINDOW_FOCUSED: u32 = 1 << 0;
pub const FLAG_WORLD_ENTERED: u32 = 1 << 1;
pub const FLAG_GAMEPLAY_READY: u32 = 1 << 2;
pub const FLAG_MENU_ACCEPT_WINDOW: u32 = 1 << 3;
pub const FLAG_OVERLAY_F10_OPEN: u32 = 1 << 4;
pub const FLAG_PREWARM_ACTIVE: u32 = 1 << 5;
pub const FLAG_BINK_ACTIVE: u32 = 1 << 6;
pub const FLAG_HDR_ACTIVE: u32 = 1 << 7;
pub const FLAG_VRR_ACTIVE: u32 = 1 << 8;
pub const FLAG_RR_ACTIVE: u32 = 1 << 9;
pub const FLAG_IN_VEHICLE: u32 = 1 << 10;

/// `display_mode` enum values (`0x6C`).
pub const DISPLAY_BORDERLESS: u32 = 0;
pub const DISPLAY_FULLSCREEN: u32 = 1;
pub const DISPLAY_WINDOWED: u32 = 2;

/// `upscaler_id` enum values (`0x90`).
pub const UPSCALER_NATIVE: u32 = 0;
pub const UPSCALER_DLSS_SR: u32 = 1;
pub const UPSCALER_DLSS_RR: u32 = 2;
pub const UPSCALER_FSR: u32 = 3;
pub const UPSCALER_XESS: u32 = 4;
pub const UPSCALER_DITTOSR: u32 = 5;

/// `fg_backend` enum values (`0x98`).
pub const FG_BACKEND_OFF: u32 = 0;
pub const FG_BACKEND_STREAMLINE: u32 = 1;
pub const FG_BACKEND_XEFG: u32 = 2;
pub const FG_BACKEND_NATIVE: u32 = 3;

/// `fg_health` enum values (`0x9C`).
pub const FG_HEALTH_OFF: u32 = 0;
pub const FG_HEALTH_ACTIVE: u32 = 1;
pub const FG_HEALTH_PAUSED: u32 = 2;
pub const FG_HEALTH_FALLBACK: u32 = 3;

/// `route_phase` enum values (`0x110`).
pub const ROUTE_IDLE: u32 = 0;
pub const ROUTE_WAIT_WORLD: u32 = 1;
pub const ROUTE_SETTLE: u32 = 2;
pub const ROUTE_FLY: u32 = 3;
pub const ROUTE_DONE: u32 = 4;
pub const ROUTE_ERROR: u32 = 5;

/// `mvf_last_flags` bitmask (`0x144`) published by `crate::mv_flicker`.
pub const MVF_FLAG_ABA_BRIGHT: u32 = 1 << 0;
pub const MVF_FLAG_ABA_DARK: u32 = 1 << 1;
pub const MVF_FLAG_ABA_CHROMA: u32 = 1 << 2;
pub const MVF_FLAG_ABBA_2F: u32 = 1 << 3;
pub const MVF_FLAG_NAN_INF: u32 = 1 << 4;
pub const MVF_FLAG_BLACK_FRAME: u32 = 1 << 5;
pub const MVF_FLAG_FLAT_FRAME: u32 = 1 << 6;
pub const MVF_FLAG_HDR_IN_NAN: u32 = 1 << 7;
pub const MVF_FLAG_HDR_OUT_NAN: u32 = 1 << 8;
pub const MVF_FLAG_MV_MISSING: u32 = 1 << 9;
pub const MVF_FLAG_MV_BROKEN: u32 = 1 << 10;
pub const MVF_FLAG_FIREFLY: u32 = 1 << 11;

const MIN_GAMEPLAY_DRAWS: u64 = 500;
/// Throttle expensive OS/DXGI memory & display queries to ~8 Hz (125 ms).
const SLOW_QUERY_INTERVAL_US: u64 = 125_000;
/// Consider Bink active for 500 ms after the most recent decode call increment.
const BINK_ACTIVE_WINDOW_US: u64 = 500_000;

/// Fixed 4096-byte (`0x1000`) little-endian shared-memory state block.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VeloQaRemoteV1 {
    pub magic: [u8; 4],                // 0x00
    pub version: u32,                  // 0x04
    pub size_bytes: u32,               // 0x08
    pub pid: u32,                      // 0x0C
    pub seq: u64,                      // 0x10
    pub qpc: u64,                      // 0x18
    pub qpc_freq: u64,                 // 0x20
    pub frame: u64,                    // 0x28
    pub present_seq: u64,              // 0x30
    pub unix_ms: u64,                  // 0x38
    pub screen_state: u32,             // 0x40
    pub flags: u32,                    // 0x44
    pub hwnd: u64,                     // 0x48
    pub client_w: u32,                 // 0x50
    pub client_h: u32,                 // 0x54
    pub render_w: u32,                 // 0x58
    pub render_h: u32,                 // 0x5C
    pub prewarm_made: u32,             // 0x60
    pub prewarm_of: u32,               // 0x64
    pub refresh_hz: u32,               // 0x68
    pub display_mode: u32,             // 0x6C
    pub inbox_seq: u64,                // 0x70
    pub reset_done_gen: u64,           // 0x78
    pub frame_draws: u32,              // 0x80
    pub dropped_total: u32,            // 0x84
    pub pso_making: u32,               // 0x88
    pub steady_streak_frames: u32,     // 0x8C
    pub upscaler_id: u32,              // 0x90
    pub upscaler_scale: f32,           // 0x94
    pub fg_backend: u32,               // 0x98
    pub fg_health: u32,                // 0x9C
    pub fg_shown_per_frame: u32,       // 0xA0
    pub rr_fallbacks: u32,             // 0xA4
    pub present_interval_us: u32,      // 0xA8
    pub sl_tag_drops: u32,             // 0xAC
    pub vram_used_mib: f32,            // 0xB0
    pub vram_budget_mib: f32,          // 0xB4
    pub nonlocal_mib: f32,             // 0xB8
    pub ram_private_mib: f32,          // 0xBC
    pub texheap_pool_mib: f32,         // 0xC0
    pub texheap_taken_mib: f32,        // 0xC4
    pub pso_wait_ms_sum: f32,          // 0xC8
    pub reflex_latency_p50_ms: f32,    // 0xCC
    pub _reserved_gpu: [u32; 4],       // 0xD0
    pub ped_x: f32,                    // 0xE0
    pub ped_y: f32,                    // 0xE4
    pub ped_z: f32,                    // 0xE8
    pub ped_heading: f32,              // 0xEC
    pub cam_x: f32,                    // 0xF0
    pub cam_y: f32,                    // 0xF4
    pub cam_z: f32,                    // 0xF8
    pub cam_vel_mps: f32,              // 0xFC
    pub cam_fov_deg: f32,              // 0x100
    pub clock_h: u32,                  // 0x104
    pub clock_m: u32,                  // 0x108
    pub clock_s: u32,                  // 0x10C
    pub route_phase: u32,              // 0x110
    pub route_zone_idx: u32,           // 0x114
    pub route_adherence_permille: u32, // 0x118
    pub route_frame_idx: u32,          // 0x11C
    pub interior_id: u32,              // 0x120
    pub room_key: u32,                 // 0x124
    pub _reserved_world: [u32; 6],     // 0x128
    pub mvf_enabled: u32,              // 0x140
    pub mvf_last_flags: u32,           // 0x144
    pub mvf_frames_analyzed: u64,      // 0x148
    pub mvf_event_frames: u32,         // 0x150
    pub mvf_nan_frames: u32,           // 0x154
    pub mvf_black_frames: u32,         // 0x158
    pub mvf_last_aba_px: u32,          // 0x15C
    pub mvf_last_abba_px: u32,         // 0x160
    pub mvf_last_nan_px: u32,          // 0x164
    pub mvf_max_aba_px: u32,           // 0x168
    pub mvf_max_spike_milli: u32,      // 0x16C
    pub mvf_hdr_in_nan_total: u32,     // 0x170
    pub mvf_hdr_out_nan_total: u32,    // 0x174
    pub mvf_last_tile_mask: u64,       // 0x178
    pub mvf_bbox_x0: u16,              // 0x180
    pub mvf_bbox_y0: u16,              // 0x182
    pub mvf_bbox_x1: u16,              // 0x184
    pub mvf_bbox_y1: u16,              // 0x186
    pub mvf_ring_w: u16,               // 0x188
    pub mvf_ring_h: u16,               // 0x18A
    pub mvf_worst_x: u16,              // 0x18C
    pub mvf_worst_y: u16,              // 0x18E
    pub mvf_last_valid_frac: f32,      // 0x190
    pub mvf_last_mean_mv_px: f32,      // 0x194
    pub mvf_last_mean_luma: f32,       // 0x198
    pub mvf_last_luma_std: f32,        // 0x19C
    pub mvf_last_event_frame: u64,     // 0x1A0
    pub _reserved_mvf: [u32; 6],       // 0x1A8
    pub _pad: [u8; 3648],              // 0x1C0..0x1000
}

impl Default for VeloQaRemoteV1 {
    fn default() -> Self {
        Self {
            magic: QA_REMOTE_MAGIC,
            version: QA_REMOTE_VERSION,
            size_bytes: QA_REMOTE_SIZE,
            pid: 0,
            seq: 0,
            qpc: 0,
            qpc_freq: 0,
            frame: 0,
            present_seq: 0,
            unix_ms: 0,
            screen_state: SCREEN_BOOT,
            flags: 0,
            hwnd: 0,
            client_w: 0,
            client_h: 0,
            render_w: 0,
            render_h: 0,
            prewarm_made: 0,
            prewarm_of: 0,
            refresh_hz: 0,
            display_mode: DISPLAY_WINDOWED,
            inbox_seq: 0,
            reset_done_gen: 0,
            frame_draws: 0,
            dropped_total: 0,
            pso_making: 0,
            steady_streak_frames: 0,
            upscaler_id: UPSCALER_NATIVE,
            upscaler_scale: 1.0,
            fg_backend: FG_BACKEND_OFF,
            fg_health: FG_HEALTH_OFF,
            fg_shown_per_frame: 1,
            rr_fallbacks: 0,
            present_interval_us: 0,
            sl_tag_drops: 0,
            vram_used_mib: 0.0,
            vram_budget_mib: 0.0,
            nonlocal_mib: 0.0,
            ram_private_mib: 0.0,
            texheap_pool_mib: 0.0,
            texheap_taken_mib: 0.0,
            pso_wait_ms_sum: 0.0,
            reflex_latency_p50_ms: 0.0,
            _reserved_gpu: [0; 4],
            ped_x: 0.0,
            ped_y: 0.0,
            ped_z: 0.0,
            ped_heading: 0.0,
            cam_x: 0.0,
            cam_y: 0.0,
            cam_z: 0.0,
            cam_vel_mps: 0.0,
            cam_fov_deg: 0.0,
            clock_h: 0,
            clock_m: 0,
            clock_s: 0,
            route_phase: ROUTE_IDLE,
            route_zone_idx: 0,
            route_adherence_permille: 0,
            route_frame_idx: 0,
            interior_id: 0,
            room_key: 0,
            _reserved_world: [0; 6],
            mvf_enabled: 0,
            mvf_last_flags: 0,
            mvf_frames_analyzed: 0,
            mvf_event_frames: 0,
            mvf_nan_frames: 0,
            mvf_black_frames: 0,
            mvf_last_aba_px: 0,
            mvf_last_abba_px: 0,
            mvf_last_nan_px: 0,
            mvf_max_aba_px: 0,
            mvf_max_spike_milli: 0,
            mvf_hdr_in_nan_total: 0,
            mvf_hdr_out_nan_total: 0,
            mvf_last_tile_mask: 0,
            mvf_bbox_x0: 0,
            mvf_bbox_y0: 0,
            mvf_bbox_x1: 0,
            mvf_bbox_y1: 0,
            mvf_ring_w: 0,
            mvf_ring_h: 0,
            mvf_worst_x: 0,
            mvf_worst_y: 0,
            mvf_last_valid_frac: 0.0,
            mvf_last_mean_mv_px: 0.0,
            mvf_last_mean_luma: 0.0,
            mvf_last_luma_std: 0.0,
            mvf_last_event_frame: 0,
            _reserved_mvf: [0; 6],
            _pad: [0; 3648],
        }
    }
}

// Compile-time ABI contract verification (matches Python `qa_remote_client.py` byte for byte).
const _: () = {
    assert!(size_of::<VeloQaRemoteV1>() == 4096);
    assert!(align_of::<VeloQaRemoteV1>() == 8);
    assert!(offset_of!(VeloQaRemoteV1, magic) == 0x00);
    assert!(offset_of!(VeloQaRemoteV1, version) == 0x04);
    assert!(offset_of!(VeloQaRemoteV1, size_bytes) == 0x08);
    assert!(offset_of!(VeloQaRemoteV1, pid) == 0x0C);
    assert!(offset_of!(VeloQaRemoteV1, seq) == 0x10);
    assert!(offset_of!(VeloQaRemoteV1, qpc) == 0x18);
    assert!(offset_of!(VeloQaRemoteV1, qpc_freq) == 0x20);
    assert!(offset_of!(VeloQaRemoteV1, frame) == 0x28);
    assert!(offset_of!(VeloQaRemoteV1, present_seq) == 0x30);
    assert!(offset_of!(VeloQaRemoteV1, unix_ms) == 0x38);
    assert!(offset_of!(VeloQaRemoteV1, screen_state) == 0x40);
    assert!(offset_of!(VeloQaRemoteV1, flags) == 0x44);
    assert!(offset_of!(VeloQaRemoteV1, hwnd) == 0x48);
    assert!(offset_of!(VeloQaRemoteV1, client_w) == 0x50);
    assert!(offset_of!(VeloQaRemoteV1, client_h) == 0x54);
    assert!(offset_of!(VeloQaRemoteV1, render_w) == 0x58);
    assert!(offset_of!(VeloQaRemoteV1, render_h) == 0x5C);
    assert!(offset_of!(VeloQaRemoteV1, prewarm_made) == 0x60);
    assert!(offset_of!(VeloQaRemoteV1, prewarm_of) == 0x64);
    assert!(offset_of!(VeloQaRemoteV1, refresh_hz) == 0x68);
    assert!(offset_of!(VeloQaRemoteV1, display_mode) == 0x6C);
    assert!(offset_of!(VeloQaRemoteV1, inbox_seq) == 0x70);
    assert!(offset_of!(VeloQaRemoteV1, reset_done_gen) == 0x78);
    assert!(offset_of!(VeloQaRemoteV1, frame_draws) == 0x80);
    assert!(offset_of!(VeloQaRemoteV1, dropped_total) == 0x84);
    assert!(offset_of!(VeloQaRemoteV1, pso_making) == 0x88);
    assert!(offset_of!(VeloQaRemoteV1, steady_streak_frames) == 0x8C);
    assert!(offset_of!(VeloQaRemoteV1, upscaler_id) == 0x90);
    assert!(offset_of!(VeloQaRemoteV1, upscaler_scale) == 0x94);
    assert!(offset_of!(VeloQaRemoteV1, fg_backend) == 0x98);
    assert!(offset_of!(VeloQaRemoteV1, fg_health) == 0x9C);
    assert!(offset_of!(VeloQaRemoteV1, fg_shown_per_frame) == 0xA0);
    assert!(offset_of!(VeloQaRemoteV1, rr_fallbacks) == 0xA4);
    assert!(offset_of!(VeloQaRemoteV1, present_interval_us) == 0xA8);
    assert!(offset_of!(VeloQaRemoteV1, sl_tag_drops) == 0xAC);
    assert!(offset_of!(VeloQaRemoteV1, vram_used_mib) == 0xB0);
    assert!(offset_of!(VeloQaRemoteV1, vram_budget_mib) == 0xB4);
    assert!(offset_of!(VeloQaRemoteV1, nonlocal_mib) == 0xB8);
    assert!(offset_of!(VeloQaRemoteV1, ram_private_mib) == 0xBC);
    assert!(offset_of!(VeloQaRemoteV1, texheap_pool_mib) == 0xC0);
    assert!(offset_of!(VeloQaRemoteV1, texheap_taken_mib) == 0xC4);
    assert!(offset_of!(VeloQaRemoteV1, pso_wait_ms_sum) == 0xC8);
    assert!(offset_of!(VeloQaRemoteV1, reflex_latency_p50_ms) == 0xCC);
    assert!(offset_of!(VeloQaRemoteV1, _reserved_gpu) == 0xD0);
    assert!(offset_of!(VeloQaRemoteV1, ped_x) == 0xE0);
    assert!(offset_of!(VeloQaRemoteV1, ped_y) == 0xE4);
    assert!(offset_of!(VeloQaRemoteV1, ped_z) == 0xE8);
    assert!(offset_of!(VeloQaRemoteV1, ped_heading) == 0xEC);
    assert!(offset_of!(VeloQaRemoteV1, cam_x) == 0xF0);
    assert!(offset_of!(VeloQaRemoteV1, cam_y) == 0xF4);
    assert!(offset_of!(VeloQaRemoteV1, cam_z) == 0xF8);
    assert!(offset_of!(VeloQaRemoteV1, cam_vel_mps) == 0xFC);
    assert!(offset_of!(VeloQaRemoteV1, cam_fov_deg) == 0x100);
    assert!(offset_of!(VeloQaRemoteV1, clock_h) == 0x104);
    assert!(offset_of!(VeloQaRemoteV1, clock_m) == 0x108);
    assert!(offset_of!(VeloQaRemoteV1, clock_s) == 0x10C);
    assert!(offset_of!(VeloQaRemoteV1, route_phase) == 0x110);
    assert!(offset_of!(VeloQaRemoteV1, route_zone_idx) == 0x114);
    assert!(offset_of!(VeloQaRemoteV1, route_adherence_permille) == 0x118);
    assert!(offset_of!(VeloQaRemoteV1, route_frame_idx) == 0x11C);
    assert!(offset_of!(VeloQaRemoteV1, interior_id) == 0x120);
    assert!(offset_of!(VeloQaRemoteV1, room_key) == 0x124);
    assert!(offset_of!(VeloQaRemoteV1, _reserved_world) == 0x128);
    assert!(offset_of!(VeloQaRemoteV1, mvf_enabled) == 0x140);
    assert!(offset_of!(VeloQaRemoteV1, mvf_last_flags) == 0x144);
    assert!(offset_of!(VeloQaRemoteV1, mvf_frames_analyzed) == 0x148);
    assert!(offset_of!(VeloQaRemoteV1, mvf_event_frames) == 0x150);
    assert!(offset_of!(VeloQaRemoteV1, mvf_nan_frames) == 0x154);
    assert!(offset_of!(VeloQaRemoteV1, mvf_black_frames) == 0x158);
    assert!(offset_of!(VeloQaRemoteV1, mvf_last_aba_px) == 0x15C);
    assert!(offset_of!(VeloQaRemoteV1, mvf_last_abba_px) == 0x160);
    assert!(offset_of!(VeloQaRemoteV1, mvf_last_nan_px) == 0x164);
    assert!(offset_of!(VeloQaRemoteV1, mvf_max_aba_px) == 0x168);
    assert!(offset_of!(VeloQaRemoteV1, mvf_max_spike_milli) == 0x16C);
    assert!(offset_of!(VeloQaRemoteV1, mvf_hdr_in_nan_total) == 0x170);
    assert!(offset_of!(VeloQaRemoteV1, mvf_hdr_out_nan_total) == 0x174);
    assert!(offset_of!(VeloQaRemoteV1, mvf_last_tile_mask) == 0x178);
    assert!(offset_of!(VeloQaRemoteV1, mvf_bbox_x0) == 0x180);
    assert!(offset_of!(VeloQaRemoteV1, mvf_bbox_y0) == 0x182);
    assert!(offset_of!(VeloQaRemoteV1, mvf_bbox_x1) == 0x184);
    assert!(offset_of!(VeloQaRemoteV1, mvf_bbox_y1) == 0x186);
    assert!(offset_of!(VeloQaRemoteV1, mvf_ring_w) == 0x188);
    assert!(offset_of!(VeloQaRemoteV1, mvf_ring_h) == 0x18A);
    assert!(offset_of!(VeloQaRemoteV1, mvf_worst_x) == 0x18C);
    assert!(offset_of!(VeloQaRemoteV1, mvf_worst_y) == 0x18E);
    assert!(offset_of!(VeloQaRemoteV1, mvf_last_valid_frac) == 0x190);
    assert!(offset_of!(VeloQaRemoteV1, mvf_last_mean_mv_px) == 0x194);
    assert!(offset_of!(VeloQaRemoteV1, mvf_last_mean_luma) == 0x198);
    assert!(offset_of!(VeloQaRemoteV1, mvf_last_luma_std) == 0x19C);
    assert!(offset_of!(VeloQaRemoteV1, mvf_last_event_frame) == 0x1A0);
    assert!(offset_of!(VeloQaRemoteV1, _reserved_mvf) == 0x1A8);
    assert!(offset_of!(VeloQaRemoteV1, _pad) == 0x1C0);
};

// ---------------------------------------------------------------------------
// Activation & map-name parsing
// ---------------------------------------------------------------------------

/// Resolves the Win32 file-mapping name from `VELO_QA_REMOTE` and process PID.
pub fn parse_map_name(contents: Option<&str>, pid: u32) -> Option<String> {
    let raw_value = contents?;
    let trimmed = raw_value.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "0" | "false" | "off" => None,
        "1" | "true" | "on" => Some(format!("Local\\VeloQaRemoteV1_{pid}")),
        _ => Some(raw_value.to_owned()),
    }
}

fn configured_map_name() -> Option<&'static str> {
    static MAP_NAME: OnceLock<Option<String>> = OnceLock::new();
    MAP_NAME
        .get_or_init(|| parse_map_name(env::var("VELO_QA_REMOTE").ok().as_deref(), process::id()))
        .as_deref()
}

/// Fast-path guard: single `OnceLock` load (~1 ns) when `VELO_QA_REMOTE` is unset.
#[inline]
pub fn enabled() -> bool {
    configured_map_name().is_some()
}

// ---------------------------------------------------------------------------
// Cross-crate lock-free publishers (zero circular crate dependencies)
// ---------------------------------------------------------------------------

static PRESENT_SEQ: AtomicU64 = AtomicU64::new(0);
static INBOX_SEQ: AtomicU64 = AtomicU64::new(0);

const PAUSE_UNKNOWN: u8 = 0;
const PAUSE_PLAYING: u8 = 1;
const PAUSE_NATIVE_MENU: u8 = 2;
const PAUSE_CUTSCENE: u8 = 3;
const PAUSE_FRONTEND: u8 = 4;
const PAUSE_LOADING: u8 = 5;

static PAUSE_STATE: AtomicU8 = AtomicU8::new(PAUSE_UNKNOWN);

// Ped & interior state published from `apps/velo` (`spawn_spot` / `bench_route`).
static PED_X_BITS: AtomicU32 = AtomicU32::new(0);
static PED_Y_BITS: AtomicU32 = AtomicU32::new(0);
static PED_Z_BITS: AtomicU32 = AtomicU32::new(0);
static PED_HEADING_BITS: AtomicU32 = AtomicU32::new(0);
static PED_IN_VEHICLE: AtomicBool = AtomicBool::new(false);
static INTERIOR_ID: AtomicU32 = AtomicU32::new(0);
static ROOM_KEY: AtomicU32 = AtomicU32::new(0);

// Camera state published from `apps/velo` (`hooks::camera` / `bench_route`).
static CAM_X_BITS: AtomicU32 = AtomicU32::new(0);
static CAM_Y_BITS: AtomicU32 = AtomicU32::new(0);
static CAM_Z_BITS: AtomicU32 = AtomicU32::new(0);
static CAM_VEL_MPS_BITS: AtomicU32 = AtomicU32::new(0);
static CAM_FOV_DEG_BITS: AtomicU32 = AtomicU32::new(0);
static CAM_LAST_QPC: AtomicU64 = AtomicU64::new(0);

// Game clock published from `apps/velo` (`spawn_spot` / `bench_route`).
static CLOCK_H: AtomicU32 = AtomicU32::new(0);
static CLOCK_M: AtomicU32 = AtomicU32::new(0);
static CLOCK_S: AtomicU32 = AtomicU32::new(0);

// Scripted camera route state published from `apps/velo/src/bench_route.rs`.
static ROUTE_PHASE: AtomicU32 = AtomicU32::new(ROUTE_IDLE);
static ROUTE_ZONE_IDX: AtomicU32 = AtomicU32::new(0);
static ROUTE_ADHERENCE_PERMILLE: AtomicU32 = AtomicU32::new(0);
static ROUTE_FRAME_IDX: AtomicU32 = AtomicU32::new(0);

/// Monotonic present counter (1-based after the first presented frame).
#[inline]
pub fn present_seq() -> u64 {
    PRESENT_SEQ.load(Ordering::Acquire)
}

/// Records the latest processed inbox command sequence (`inbox::last_inbox_seq()`).
#[inline]
pub fn set_inbox_seq(sequence: u64) {
    INBOX_SEQ.store(sequence, Ordering::Release);
}

/// Records the latest `GamePauseState` from `mousehook::pause_state()` / `overlay::ingame`.
#[inline]
pub fn set_pause_state(pause: GamePauseState) {
    let encoded = match pause {
        GamePauseState::Playing => PAUSE_PLAYING,
        GamePauseState::NativePauseMenu => PAUSE_NATIVE_MENU,
        GamePauseState::Cutscene => PAUSE_CUTSCENE,
        GamePauseState::Frontend => PAUSE_FRONTEND,
        GamePauseState::Loading => PAUSE_LOADING,
    };
    PAUSE_STATE.store(encoded, Ordering::Release);
}

fn decode_pause_state(raw_value: u8) -> Option<GamePauseState> {
    match raw_value {
        PAUSE_PLAYING => Some(GamePauseState::Playing),
        PAUSE_NATIVE_MENU => Some(GamePauseState::NativePauseMenu),
        PAUSE_CUTSCENE => Some(GamePauseState::Cutscene),
        PAUSE_FRONTEND => Some(GamePauseState::Frontend),
        PAUSE_LOADING => Some(GamePauseState::Loading),
        _ => None,
    }
}

/// Publishes player ped position/heading/vehicle/interior state from `apps/velo`.
#[inline]
pub fn set_ped_state(
    x: f32,
    y: f32,
    z: f32,
    heading: f32,
    in_vehicle: bool,
    interior_id: u32,
    room_key: u32,
) {
    if x.is_finite() {
        PED_X_BITS.store(x.to_bits(), Ordering::Relaxed);
    }
    if y.is_finite() {
        PED_Y_BITS.store(y.to_bits(), Ordering::Relaxed);
    }
    if z.is_finite() {
        PED_Z_BITS.store(z.to_bits(), Ordering::Relaxed);
    }
    if heading.is_finite() {
        PED_HEADING_BITS.store(heading.to_bits(), Ordering::Relaxed);
    }
    PED_IN_VEHICLE.store(in_vehicle, Ordering::Relaxed);
    INTERIOR_ID.store(interior_id, Ordering::Relaxed);
    ROOM_KEY.store(room_key, Ordering::Relaxed);
}

/// Publishes explicit camera pose, speed, and vertical FOV (used by `bench_route` and tests).
#[inline]
pub fn set_camera_state(x: f32, y: f32, z: f32, vel_mps: f32, fov_deg: f32) {
    if x.is_finite() {
        CAM_X_BITS.store(x.to_bits(), Ordering::Relaxed);
    }
    if y.is_finite() {
        CAM_Y_BITS.store(y.to_bits(), Ordering::Relaxed);
    }
    if z.is_finite() {
        CAM_Z_BITS.store(z.to_bits(), Ordering::Relaxed);
    }
    if vel_mps.is_finite() {
        CAM_VEL_MPS_BITS.store(vel_mps.to_bits(), Ordering::Relaxed);
    }
    if fov_deg.is_finite() {
        CAM_FOV_DEG_BITS.store(fov_deg.to_bits(), Ordering::Relaxed);
    }
}

/// The last published camera position.
pub fn camera_pos() -> [f32; 3] {
    [&CAM_X_BITS, &CAM_Y_BITS, &CAM_Z_BITS]
        .map(|bit_pattern| f32::from_bits(bit_pattern.load(Ordering::Relaxed)))
}

/// Publishes live viewport camera position + FOV and estimates linear speed (m/s) from QPC delta.
/// Skips overwriting when a scripted `bench_route` flight is actively publishing exact pose/speed.
pub fn publish_camera_pos(x: f32, y: f32, z: f32, fov_deg: f32, qpc: u64) {
    if !enabled() {
        return;
    }
    let route_phase = ROUTE_PHASE.load(Ordering::Relaxed);
    if route_phase == ROUTE_SETTLE || route_phase == ROUTE_FLY {
        return;
    }
    if ![x, y, z].into_iter().all(f32::is_finite) {
        return;
    }
    let previous_x = f32::from_bits(CAM_X_BITS.swap(x.to_bits(), Ordering::Relaxed));
    let previous_y = f32::from_bits(CAM_Y_BITS.swap(y.to_bits(), Ordering::Relaxed));
    let previous_z = f32::from_bits(CAM_Z_BITS.swap(z.to_bits(), Ordering::Relaxed));
    if fov_deg.is_finite() {
        CAM_FOV_DEG_BITS.store(fov_deg.to_bits(), Ordering::Relaxed);
    }
    let previous_qpc = CAM_LAST_QPC.swap(qpc, Ordering::Relaxed);
    if previous_qpc != 0 && qpc > previous_qpc {
        let freq = flight::qpc_freq().max(1);
        let dt = (qpc - previous_qpc) as f64 / freq as f64;
        if (0.001..=2.0).contains(&dt) {
            let dx = f64::from(x) - f64::from(previous_x);
            let dy = f64::from(y) - f64::from(previous_y);
            let dz = f64::from(z) - f64::from(previous_z);
            let speed = ((dx * dx + dy * dy + dz * dz).sqrt() / dt) as f32;
            if speed.is_finite() && speed <= 500.0 {
                CAM_VEL_MPS_BITS.store(speed.to_bits(), Ordering::Relaxed);
            }
        }
    }
}

/// Publishes in-game clock hours/minutes/seconds.
#[inline]
pub fn set_clock(number: u32, this_number: u32, inner_number: u32) {
    CLOCK_H.store(number, Ordering::Relaxed);
    CLOCK_M.store(this_number, Ordering::Relaxed);
    CLOCK_S.store(inner_number, Ordering::Relaxed);
}

/// Publishes scripted camera route state from `apps/velo/src/bench_route.rs`.
#[inline]
pub fn set_route_state(phase: u32, zone_index: u32, adherence_permille: u32, frame_index: u32) {
    ROUTE_PHASE.store(phase, Ordering::Relaxed);
    ROUTE_ZONE_IDX.store(zone_index, Ordering::Relaxed);
    ROUTE_ADHERENCE_PERMILLE.store(adherence_permille.min(1000), Ordering::Relaxed);
    ROUTE_FRAME_IDX.store(frame_index, Ordering::Relaxed);
}

/// Returns the latest published route phase (`ROUTE_*`).
#[inline]
pub fn route_phase() -> u32 {
    ROUTE_PHASE.load(Ordering::Relaxed)
}

/// Snapshot of `crate::mv_flicker` watchdog telemetry published into `VeloQaRemoteV1` (`0x140..0x1BF`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MvFlickerSnapshot {
    pub enabled: u32,
    pub last_flags: u32,
    pub frames_analyzed: u64,
    pub event_frames: u32,
    pub nan_frames: u32,
    pub black_frames: u32,
    pub last_aba_px: u32,
    pub last_abba_px: u32,
    pub last_nan_px: u32,
    pub max_aba_px: u32,
    pub max_spike_milli: u32,
    pub hdr_in_nan_total: u32,
    pub hdr_out_nan_total: u32,
    pub last_tile_mask: u64,
    pub bbox_x0: u16,
    pub bbox_y0: u16,
    pub bbox_x1: u16,
    pub bbox_y1: u16,
    pub ring_w: u16,
    pub ring_h: u16,
    pub worst_x: u16,
    pub worst_y: u16,
    pub last_valid_frac: f32,
    pub last_mean_mv_px: f32,
    pub last_mean_luma: f32,
    pub last_luma_std: f32,
    pub last_event_frame: u64,
}

static MVF_SNAPSHOT: Mutex<MvFlickerSnapshot> = Mutex::new(MvFlickerSnapshot {
    enabled: 0,
    last_flags: 0,
    frames_analyzed: 0,
    event_frames: 0,
    nan_frames: 0,
    black_frames: 0,
    last_aba_px: 0,
    last_abba_px: 0,
    last_nan_px: 0,
    max_aba_px: 0,
    max_spike_milli: 0,
    hdr_in_nan_total: 0,
    hdr_out_nan_total: 0,
    last_tile_mask: 0,
    bbox_x0: 0,
    bbox_y0: 0,
    bbox_x1: 0,
    bbox_y1: 0,
    ring_w: 0,
    ring_h: 0,
    worst_x: 0,
    worst_y: 0,
    last_valid_frac: 0.0,
    last_mean_mv_px: 0.0,
    last_mean_luma: 0.0,
    last_luma_std: 0.0,
    last_event_frame: 0,
});

/// Publishes the latest `crate::mv_flicker` telemetry snapshot for `VeloQaRemoteV1` (`0x140..0x1BF`).
pub fn set_mv_flicker(snapshot: MvFlickerSnapshot) {
    let mut mvf_snapshot = MVF_SNAPSHOT
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    *mvf_snapshot = snapshot;
}

static LAST_SCREEN_STATE: AtomicU32 = AtomicU32::new(SCREEN_BOOT);

/// Returns the current classified screen state (`SCREEN_*`), even when `VELO_QA_REMOTE` is disabled.
pub fn current_screen_state() -> u32 {
    if enabled() {
        return LAST_SCREEN_STATE.load(Ordering::Relaxed);
    }
    let (prewarm_active, _, _) = ingame::prewarm_counts();
    let world_entered = host::world_entered();
    let gameplay_ready = host::gameplay_ready();
    let pause = decode_pause_state(PAUSE_STATE.load(Ordering::Acquire));
    let sequence = PRESENT_SEQ.load(Ordering::Relaxed);
    classify_screen_state(
        pause,
        prewarm_active,
        false,
        world_entered,
        gameplay_ready,
        sequence,
    )
}

// ---------------------------------------------------------------------------
// Classification helpers (pure, unit-tested)
// ---------------------------------------------------------------------------

/// Maps engine pause/prewarm/bink/world-readiness signals into `VeloQaRemoteV1::screen_state`.
pub fn classify_screen_state(
    pause: Option<GamePauseState>,
    prewarm_active: bool,
    bink_active: bool,
    world_entered: bool,
    gameplay_ready: bool,
    present_sequence: u64,
) -> u32 {
    if prewarm_active {
        return SCREEN_PREWARM;
    }
    if bink_active && !world_entered {
        return SCREEN_BINK;
    }
    match pause {
        Some(GamePauseState::Cutscene) => SCREEN_CUTSCENE,
        Some(GamePauseState::NativePauseMenu) => SCREEN_NATIVE_PAUSE,
        Some(GamePauseState::Frontend) => SCREEN_FRONTEND,
        Some(GamePauseState::Loading) => {
            if present_sequence == 0 && !world_entered {
                SCREEN_BOOT
            } else {
                SCREEN_LOADING
            }
        }
        Some(GamePauseState::Playing) => {
            if world_entered || gameplay_ready {
                SCREEN_PLAYING
            } else if present_sequence == 0 {
                SCREEN_BOOT
            } else {
                SCREEN_LOADING
            }
        }
        None => {
            if world_entered || gameplay_ready {
                SCREEN_PLAYING
            } else {
                SCREEN_BOOT
            }
        }
    }
}

/// Maps `crate::dlss::*` constants to the `VeloQaRemoteV1::upscaler_id` ABI.
pub const fn map_upscaler_id(dlss_mode: u32) -> u32 {
    match dlss_mode {
        OWN => UPSCALER_NATIVE,
        DLSS => UPSCALER_DLSS_SR,
        DLSS_RR => UPSCALER_DLSS_RR,
        FSR => UPSCALER_FSR,
        XESS => UPSCALER_XESS,
        DITTO => UPSCALER_DITTOSR,
        _ => UPSCALER_NATIVE,
    }
}

/// Classifies live frame-generation telemetry into `(fg_backend, fg_health, fg_shown_per_frame)`.
#[allow(clippy::too_many_arguments)]
pub const fn classify_fg_state(
    sl_live: bool,
    sl_shown: u32,
    sl_asked: u32,
    sl_on: bool,
    xe_presents: bool,
    xe_shown: u32,
    xe_asked: u32,
    xe_on: bool,
    native_running: bool,
    native_generated_each: u32,
) -> (u32, u32, u32) {
    if sl_live {
        let health = if sl_shown > 1 {
            FG_HEALTH_ACTIVE
        } else if sl_asked > 0 && sl_on {
            FG_HEALTH_FALLBACK
        } else if sl_asked > 0 {
            FG_HEALTH_PAUSED
        } else {
            FG_HEALTH_OFF
        };
        (FG_BACKEND_STREAMLINE, health, sl_shown)
    } else if xe_presents {
        let health = if xe_shown > 1 {
            FG_HEALTH_ACTIVE
        } else if xe_asked > 0 && xe_on {
            FG_HEALTH_PAUSED
        } else {
            FG_HEALTH_OFF
        };
        (FG_BACKEND_XEFG, health, xe_shown)
    } else if native_running {
        if native_generated_each > 0 {
            (
                FG_BACKEND_NATIVE,
                FG_HEALTH_ACTIVE,
                native_generated_each.saturating_add(1),
            )
        } else {
            (FG_BACKEND_NATIVE, FG_HEALTH_OFF, 1)
        }
    } else {
        (FG_BACKEND_OFF, FG_HEALTH_OFF, 1)
    }
}

// ---------------------------------------------------------------------------
// Boehm seqlock writer & reader
// ---------------------------------------------------------------------------

/// Writes a full `VeloQaRemoteV1` snapshot into `dst` using the Boehm seqlock protocol:
/// 1. Increment `seq` to odd (`Relaxed`) + `fence(Release)`
/// 2. Volatile writes of header + payload fields (`0x00..0x10`, `0x18..0x140`, skipping `_pad`)
/// 3. `fence(Release)` + store even `seq` (`Release`).
///
/// # Safety
/// `dst` must point to a valid, 8-byte aligned, writable `VeloQaRemoteV1` buffer with a single
/// serialized writer (or exclusive ownership).
pub unsafe fn write_seqlock(target: *mut VeloQaRemoteV1, snapshot: &VeloQaRemoteV1) {
    // SAFETY: `seq` is 8-byte aligned at offset 0x10 in `VeloQaRemoteV1`.
    let sequence_atom = unsafe { &*((&raw const (*target).seq).cast::<AtomicU64>()) };
    let current = sequence_atom.load(Ordering::Relaxed);
    let odd = current.wrapping_add(1) | 1;
    let even = odd.wrapping_add(1);

    sequence_atom.store(odd, Ordering::Relaxed);
    atomic::fence(Ordering::Release);

    // SAFETY: volatile writes to all active header & payload fields; `_pad` stays zeroed.
    unsafe {
        ptr::write_volatile(&raw mut (*target).magic, snapshot.magic);
        ptr::write_volatile(&raw mut (*target).version, snapshot.version);
        ptr::write_volatile(&raw mut (*target).size_bytes, snapshot.size_bytes);
        ptr::write_volatile(&raw mut (*target).pid, snapshot.pid);

        ptr::write_volatile(&raw mut (*target).qpc, snapshot.qpc);
        ptr::write_volatile(&raw mut (*target).qpc_freq, snapshot.qpc_freq);
        ptr::write_volatile(&raw mut (*target).frame, snapshot.frame);
        ptr::write_volatile(&raw mut (*target).present_seq, snapshot.present_seq);
        ptr::write_volatile(&raw mut (*target).unix_ms, snapshot.unix_ms);

        ptr::write_volatile(&raw mut (*target).screen_state, snapshot.screen_state);
        ptr::write_volatile(&raw mut (*target).flags, snapshot.flags);
        ptr::write_volatile(&raw mut (*target).hwnd, snapshot.hwnd);
        ptr::write_volatile(&raw mut (*target).client_w, snapshot.client_w);
        ptr::write_volatile(&raw mut (*target).client_h, snapshot.client_h);
        ptr::write_volatile(&raw mut (*target).render_w, snapshot.render_w);
        ptr::write_volatile(&raw mut (*target).render_h, snapshot.render_h);
        ptr::write_volatile(&raw mut (*target).prewarm_made, snapshot.prewarm_made);
        ptr::write_volatile(&raw mut (*target).prewarm_of, snapshot.prewarm_of);
        ptr::write_volatile(&raw mut (*target).refresh_hz, snapshot.refresh_hz);
        ptr::write_volatile(&raw mut (*target).display_mode, snapshot.display_mode);

        ptr::write_volatile(&raw mut (*target).inbox_seq, snapshot.inbox_seq);
        ptr::write_volatile(&raw mut (*target).reset_done_gen, snapshot.reset_done_gen);

        ptr::write_volatile(&raw mut (*target).frame_draws, snapshot.frame_draws);
        ptr::write_volatile(&raw mut (*target).dropped_total, snapshot.dropped_total);
        ptr::write_volatile(&raw mut (*target).pso_making, snapshot.pso_making);
        ptr::write_volatile(
            &raw mut (*target).steady_streak_frames,
            snapshot.steady_streak_frames,
        );
        ptr::write_volatile(&raw mut (*target).upscaler_id, snapshot.upscaler_id);
        ptr::write_volatile(&raw mut (*target).upscaler_scale, snapshot.upscaler_scale);
        ptr::write_volatile(&raw mut (*target).fg_backend, snapshot.fg_backend);
        ptr::write_volatile(&raw mut (*target).fg_health, snapshot.fg_health);
        ptr::write_volatile(
            &raw mut (*target).fg_shown_per_frame,
            snapshot.fg_shown_per_frame,
        );
        ptr::write_volatile(&raw mut (*target).rr_fallbacks, snapshot.rr_fallbacks);
        ptr::write_volatile(
            &raw mut (*target).present_interval_us,
            snapshot.present_interval_us,
        );
        ptr::write_volatile(&raw mut (*target).sl_tag_drops, snapshot.sl_tag_drops);

        ptr::write_volatile(&raw mut (*target).vram_used_mib, snapshot.vram_used_mib);
        ptr::write_volatile(&raw mut (*target).vram_budget_mib, snapshot.vram_budget_mib);
        ptr::write_volatile(&raw mut (*target).nonlocal_mib, snapshot.nonlocal_mib);
        ptr::write_volatile(&raw mut (*target).ram_private_mib, snapshot.ram_private_mib);
        ptr::write_volatile(
            &raw mut (*target).texheap_pool_mib,
            snapshot.texheap_pool_mib,
        );
        ptr::write_volatile(
            &raw mut (*target).texheap_taken_mib,
            snapshot.texheap_taken_mib,
        );
        ptr::write_volatile(&raw mut (*target).pso_wait_ms_sum, snapshot.pso_wait_ms_sum);
        ptr::write_volatile(
            &raw mut (*target).reflex_latency_p50_ms,
            snapshot.reflex_latency_p50_ms,
        );
        ptr::write_volatile(&raw mut (*target)._reserved_gpu, snapshot._reserved_gpu);

        ptr::write_volatile(&raw mut (*target).ped_x, snapshot.ped_x);
        ptr::write_volatile(&raw mut (*target).ped_y, snapshot.ped_y);
        ptr::write_volatile(&raw mut (*target).ped_z, snapshot.ped_z);
        ptr::write_volatile(&raw mut (*target).ped_heading, snapshot.ped_heading);
        ptr::write_volatile(&raw mut (*target).cam_x, snapshot.cam_x);
        ptr::write_volatile(&raw mut (*target).cam_y, snapshot.cam_y);
        ptr::write_volatile(&raw mut (*target).cam_z, snapshot.cam_z);
        ptr::write_volatile(&raw mut (*target).cam_vel_mps, snapshot.cam_vel_mps);
        ptr::write_volatile(&raw mut (*target).cam_fov_deg, snapshot.cam_fov_deg);
        ptr::write_volatile(&raw mut (*target).clock_h, snapshot.clock_h);
        ptr::write_volatile(&raw mut (*target).clock_m, snapshot.clock_m);
        ptr::write_volatile(&raw mut (*target).clock_s, snapshot.clock_s);
        ptr::write_volatile(&raw mut (*target).route_phase, snapshot.route_phase);
        ptr::write_volatile(&raw mut (*target).route_zone_idx, snapshot.route_zone_idx);
        ptr::write_volatile(
            &raw mut (*target).route_adherence_permille,
            snapshot.route_adherence_permille,
        );
        ptr::write_volatile(&raw mut (*target).route_frame_idx, snapshot.route_frame_idx);
        ptr::write_volatile(&raw mut (*target).interior_id, snapshot.interior_id);
        ptr::write_volatile(&raw mut (*target).room_key, snapshot.room_key);
        ptr::write_volatile(&raw mut (*target)._reserved_world, snapshot._reserved_world);

        ptr::write_volatile(&raw mut (*target).mvf_enabled, snapshot.mvf_enabled);
        ptr::write_volatile(&raw mut (*target).mvf_last_flags, snapshot.mvf_last_flags);
        ptr::write_volatile(
            &raw mut (*target).mvf_frames_analyzed,
            snapshot.mvf_frames_analyzed,
        );
        ptr::write_volatile(
            &raw mut (*target).mvf_event_frames,
            snapshot.mvf_event_frames,
        );
        ptr::write_volatile(&raw mut (*target).mvf_nan_frames, snapshot.mvf_nan_frames);
        ptr::write_volatile(
            &raw mut (*target).mvf_black_frames,
            snapshot.mvf_black_frames,
        );
        ptr::write_volatile(&raw mut (*target).mvf_last_aba_px, snapshot.mvf_last_aba_px);
        ptr::write_volatile(
            &raw mut (*target).mvf_last_abba_px,
            snapshot.mvf_last_abba_px,
        );
        ptr::write_volatile(&raw mut (*target).mvf_last_nan_px, snapshot.mvf_last_nan_px);
        ptr::write_volatile(&raw mut (*target).mvf_max_aba_px, snapshot.mvf_max_aba_px);
        ptr::write_volatile(
            &raw mut (*target).mvf_max_spike_milli,
            snapshot.mvf_max_spike_milli,
        );
        ptr::write_volatile(
            &raw mut (*target).mvf_hdr_in_nan_total,
            snapshot.mvf_hdr_in_nan_total,
        );
        ptr::write_volatile(
            &raw mut (*target).mvf_hdr_out_nan_total,
            snapshot.mvf_hdr_out_nan_total,
        );
        ptr::write_volatile(
            &raw mut (*target).mvf_last_tile_mask,
            snapshot.mvf_last_tile_mask,
        );
        ptr::write_volatile(&raw mut (*target).mvf_bbox_x0, snapshot.mvf_bbox_x0);
        ptr::write_volatile(&raw mut (*target).mvf_bbox_y0, snapshot.mvf_bbox_y0);
        ptr::write_volatile(&raw mut (*target).mvf_bbox_x1, snapshot.mvf_bbox_x1);
        ptr::write_volatile(&raw mut (*target).mvf_bbox_y1, snapshot.mvf_bbox_y1);
        ptr::write_volatile(&raw mut (*target).mvf_ring_w, snapshot.mvf_ring_w);
        ptr::write_volatile(&raw mut (*target).mvf_ring_h, snapshot.mvf_ring_h);
        ptr::write_volatile(&raw mut (*target).mvf_worst_x, snapshot.mvf_worst_x);
        ptr::write_volatile(&raw mut (*target).mvf_worst_y, snapshot.mvf_worst_y);
        ptr::write_volatile(
            &raw mut (*target).mvf_last_valid_frac,
            snapshot.mvf_last_valid_frac,
        );
        ptr::write_volatile(
            &raw mut (*target).mvf_last_mean_mv_px,
            snapshot.mvf_last_mean_mv_px,
        );
        ptr::write_volatile(
            &raw mut (*target).mvf_last_mean_luma,
            snapshot.mvf_last_mean_luma,
        );
        ptr::write_volatile(
            &raw mut (*target).mvf_last_luma_std,
            snapshot.mvf_last_luma_std,
        );
        ptr::write_volatile(
            &raw mut (*target).mvf_last_event_frame,
            snapshot.mvf_last_event_frame,
        );
        ptr::write_volatile(&raw mut (*target)._reserved_mvf, snapshot._reserved_mvf);
    }

    atomic::fence(Ordering::Release);
    sequence_atom.store(even, Ordering::Release);
}

/// Reads a consistent `VeloQaRemoteV1` snapshot via the Boehm seqlock protocol.
///
/// # Safety
/// `src` must point to a valid, 8-byte aligned, readable `VeloQaRemoteV1` mapping.
pub unsafe fn read_seqlock(source: *const VeloQaRemoteV1) -> Option<VeloQaRemoteV1> {
    let sequence_atom = unsafe { &*((&raw const (*source).seq).cast::<AtomicU64>()) };
    for _ in 0..32 {
        let s1 = sequence_atom.load(Ordering::Relaxed);
        if s1 == 0 || (s1 & 1) != 0 {
            hint::spin_loop();
            continue;
        }
        atomic::fence(Ordering::Acquire);
        let mut snapshot = unsafe { ptr::read_volatile(source) };
        atomic::fence(Ordering::Acquire);
        let s2 = sequence_atom.load(Ordering::Relaxed);
        if s1 == s2 {
            if snapshot.magic != QA_REMOTE_MAGIC
                || snapshot.version != QA_REMOTE_VERSION
                || snapshot.size_bytes != QA_REMOTE_SIZE
            {
                return None;
            }
            snapshot.seq = s1;
            return Some(snapshot);
        }
        hint::spin_loop();
    }
    None
}

// ---------------------------------------------------------------------------
// Win32 shared-memory publisher & per-present update
// ---------------------------------------------------------------------------

struct ShmHandle {
    handle: HANDLE,
    view: *mut c_void,
}

// SAFETY: Mapped Windows shared memory view owned by the publisher Mutex.
unsafe impl Send for ShmHandle {}

impl Drop for ShmHandle {
    fn drop(&mut self) {
        if !self.view.is_null() {
            // SAFETY: view came from `MapViewOfFile`.
            unsafe {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view });
            }
        }
        if !self.handle.is_null() {
            // SAFETY: handle came from `CreateFileMappingW`.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

fn wide_nul(contents: &str) -> Vec<u16> {
    contents.encode_utf16().chain(iter::once(0)).collect()
}

fn create_shm(name: &str) -> Option<ShmHandle> {
    let wname = wide_nul(name);
    // SAFETY: creating/opening an anonymous page-file backed shared memory section of 4096 bytes.
    let raw_handle = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            ptr::null(),
            PAGE_READWRITE,
            0,
            QA_REMOTE_SIZE,
            wname.as_ptr(),
        )
    };
    if raw_handle.is_null() {
        return None;
    }
    // SAFETY: `handle` is valid and sized to `QA_REMOTE_SIZE`.
    let resource_view = unsafe {
        MapViewOfFile(
            raw_handle,
            FILE_MAP_ALL_ACCESS,
            0,
            0,
            QA_REMOTE_SIZE as usize,
        )
    }
    .Value;
    if resource_view.is_null() {
        unsafe {
            let _ = CloseHandle(raw_handle);
        }
        return None;
    }
    // Zero the entire 4096-byte page once so `_pad` and reserved words start clean.
    // SAFETY: `view` is writable for `QA_REMOTE_SIZE` bytes.
    unsafe {
        ptr::write_bytes(resource_view.cast::<u8>(), 0, QA_REMOTE_SIZE as usize);
    }
    Some(ShmHandle {
        handle: raw_handle,
        view: resource_view,
    })
}

#[derive(Default)]
struct SlowCache {
    last_qpc: u64,
    last_hwnd: u64,
    client_w: u32,
    client_h: u32,
    refresh_hz: u32,
    vram_used_mib: f32,
    vram_budget_mib: f32,
    nonlocal_mib: f32,
    ram_private_mib: f32,
    texheap_pool_mib: f32,
    texheap_taken_mib: f32,
}

struct Publisher {
    shm: ShmHandle,
    pid: u32,
    qpc_freq: u64,
    prev_dropped_total: u64,
    steady_streak_frames: u32,
    last_bink_calls: u64,
    last_bink_change_qpc: u64,
    slow: SlowCache,
}

enum PublisherSlot {
    Uninit,
    Ready(Publisher),
    Failed,
}

static PUBLISHER: Mutex<PublisherSlot> = Mutex::new(PublisherSlot::Uninit);

fn mib(raw_bytes: u64) -> f32 {
    (raw_bytes as f64 / (1024.0 * 1024.0)) as f32
}

fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| {
            value.as_millis().min(u128::from(u64::MAX)) as u64
        })
}

fn init_publisher_locked(slot: &mut PublisherSlot) {
    if !matches!(*slot, PublisherSlot::Uninit) {
        return;
    }
    let Some(name) = configured_map_name() else {
        *slot = PublisherSlot::Failed;
        return;
    };
    let Some(shm) = create_shm(name) else {
        tracing::warn!(
            map_name = name,
            "qa_remote: CreateFileMappingW/MapViewOfFile failed"
        );
        *slot = PublisherSlot::Failed;
        return;
    };
    let pid = process::id();
    let qpc_freq = flight::qpc_freq().max(1);
    let qpc = flight::qpc_now();
    let initial = VeloQaRemoteV1 {
        pid,
        qpc,
        qpc_freq,
        unix_ms: unix_ms_now(),
        screen_state: SCREEN_BOOT,
        ..VeloQaRemoteV1::default()
    };
    // SAFETY: `shm.view` is an owned, aligned 4096-byte writable mapping.
    unsafe { write_seqlock(shm.view.cast::<VeloQaRemoteV1>(), &initial) };
    tracing::info!(
        map_name = name,
        pid,
        "qa_remote: shared-memory state block mapped"
    );
    *slot = PublisherSlot::Ready(Publisher {
        shm,
        pid,
        qpc_freq,
        prev_dropped_total: 0,
        steady_streak_frames: 0,
        last_bink_calls: 0,
        last_bink_change_qpc: 0,
        slow: SlowCache::default(),
    });
}

fn refresh_slow_cache(slow: &mut SlowCache, qpc: u64, qpc_freq: u64, window: u64) {
    let elapsed_us = if slow.last_qpc == 0 {
        u64::MAX
    } else {
        flight::qpc_to_us(qpc.saturating_sub(slow.last_qpc), qpc_freq)
    };
    if elapsed_us < SLOW_QUERY_INTERVAL_US && slow.last_hwnd == window {
        return;
    }
    slow.last_qpc = qpc;

    if let Some([cw, character]) = host::shown_client_size() {
        slow.client_w = cw;
        slow.client_h = character;
    } else {
        let [sw, sh] = host::shown_swap_size();
        if sw > 0 && sh > 0 {
            slow.client_w = sw;
            slow.client_h = sh;
        }
    }

    if window != 0 && (slow.last_hwnd != window || slow.refresh_hz == 0 || elapsed_us >= 1_000_000)
    {
        if let Some(r) = outputrate::exact_refresh(window as usize) {
            if r.den > 0 {
                slow.refresh_hz = (f64::from(r.num) / f64::from(r.den)).round().max(0.0) as u32;
            }
        }
    }
    slow.last_hwnd = window;

    if let Some(groups) = host::host_if_initialized().and_then(|value| value.video_memory_groups())
    {
        slow.vram_budget_mib = mib(groups[0][0]);
        slow.vram_used_mib = mib(groups[0][1]);
        slow.nonlocal_mib = mib(groups[1][1]);
    }
    slow.ram_private_mib = mib(host::private_bytes());
    let texture = texheap::vram_snapshot();
    slow.texheap_pool_mib = mib(texture.pooled_bytes);
    slow.texheap_taken_mib = mib(texture.taken);
}

/// Captures the current cross-crate published world/ped/cam/clock/route state into `snap`.
fn populate_published_world(snapshot: &mut VeloQaRemoteV1) {
    snapshot.inbox_seq = INBOX_SEQ.load(Ordering::Acquire);
    snapshot.ped_x = f32::from_bits(PED_X_BITS.load(Ordering::Relaxed));
    snapshot.ped_y = f32::from_bits(PED_Y_BITS.load(Ordering::Relaxed));
    snapshot.ped_z = f32::from_bits(PED_Z_BITS.load(Ordering::Relaxed));
    snapshot.ped_heading = f32::from_bits(PED_HEADING_BITS.load(Ordering::Relaxed));
    snapshot.cam_x = f32::from_bits(CAM_X_BITS.load(Ordering::Relaxed));
    snapshot.cam_y = f32::from_bits(CAM_Y_BITS.load(Ordering::Relaxed));
    snapshot.cam_z = f32::from_bits(CAM_Z_BITS.load(Ordering::Relaxed));
    snapshot.cam_vel_mps = f32::from_bits(CAM_VEL_MPS_BITS.load(Ordering::Relaxed));
    snapshot.cam_fov_deg = f32::from_bits(CAM_FOV_DEG_BITS.load(Ordering::Relaxed));
    snapshot.clock_h = CLOCK_H.load(Ordering::Relaxed);
    snapshot.clock_m = CLOCK_M.load(Ordering::Relaxed);
    snapshot.clock_s = CLOCK_S.load(Ordering::Relaxed);
    snapshot.route_phase = ROUTE_PHASE.load(Ordering::Relaxed);
    snapshot.route_zone_idx = ROUTE_ZONE_IDX.load(Ordering::Relaxed);
    snapshot.route_adherence_permille = ROUTE_ADHERENCE_PERMILLE.load(Ordering::Relaxed);
    snapshot.route_frame_idx = ROUTE_FRAME_IDX.load(Ordering::Relaxed);
    snapshot.interior_id = INTERIOR_ID.load(Ordering::Relaxed);
    snapshot.room_key = ROOM_KEY.load(Ordering::Relaxed);

    let mvf = *MVF_SNAPSHOT
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    snapshot.mvf_enabled = mvf.enabled;
    snapshot.mvf_last_flags = mvf.last_flags;
    snapshot.mvf_frames_analyzed = mvf.frames_analyzed;
    snapshot.mvf_event_frames = mvf.event_frames;
    snapshot.mvf_nan_frames = mvf.nan_frames;
    snapshot.mvf_black_frames = mvf.black_frames;
    snapshot.mvf_last_aba_px = mvf.last_aba_px;
    snapshot.mvf_last_abba_px = mvf.last_abba_px;
    snapshot.mvf_last_nan_px = mvf.last_nan_px;
    snapshot.mvf_max_aba_px = mvf.max_aba_px;
    snapshot.mvf_max_spike_milli = mvf.max_spike_milli;
    snapshot.mvf_hdr_in_nan_total = mvf.hdr_in_nan_total;
    snapshot.mvf_hdr_out_nan_total = mvf.hdr_out_nan_total;
    snapshot.mvf_last_tile_mask = mvf.last_tile_mask;
    snapshot.mvf_bbox_x0 = mvf.bbox_x0;
    snapshot.mvf_bbox_y0 = mvf.bbox_y0;
    snapshot.mvf_bbox_x1 = mvf.bbox_x1;
    snapshot.mvf_bbox_y1 = mvf.bbox_y1;
    snapshot.mvf_ring_w = mvf.ring_w;
    snapshot.mvf_ring_h = mvf.ring_h;
    snapshot.mvf_worst_x = mvf.worst_x;
    snapshot.mvf_worst_y = mvf.worst_y;
    snapshot.mvf_last_valid_frac = mvf.last_valid_frac;
    snapshot.mvf_last_mean_mv_px = mvf.last_mean_mv_px;
    snapshot.mvf_last_mean_luma = mvf.last_mean_luma;
    snapshot.mvf_last_luma_std = mvf.last_luma_std;
    snapshot.mvf_last_event_frame = mvf.last_event_frame;
}

/// Called once per host Present from `crates/velo-gpu/src/host.rs::Meter::frame`.
/// When `VELO_QA_REMOTE` is unset, returns immediately after one relaxed `OnceLock` check.
pub(crate) fn publish_frame(qpc: u64, window: u64, frame_draws: u64, interval_us: u32) {
    let sequence = PRESENT_SEQ.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if !enabled() {
        return;
    }
    let Ok(mut guard) = PUBLISHER.lock() else {
        return;
    };
    if matches!(*guard, PublisherSlot::Uninit) {
        init_publisher_locked(&mut guard);
    }
    let PublisherSlot::Ready(pub_state) = &mut *guard else {
        return;
    };

    refresh_slow_cache(&mut pub_state.slow, qpc, pub_state.qpc_freq, window);

    let making = pipeline::making();
    let dropped_total = draw::dropped_total();
    let dropped_frame = dropped_total.saturating_sub(pub_state.prev_dropped_total);
    pub_state.prev_dropped_total = dropped_total;
    if making == 0 && dropped_frame == 0 && frame_draws >= MIN_GAMEPLAY_DRAWS {
        pub_state.steady_streak_frames = pub_state.steady_streak_frames.saturating_add(1);
    } else {
        pub_state.steady_streak_frames = 0;
    }

    // Track Bink decode activity within a 500 ms window.
    let bink_calls = flight::bink_snapshot().calls;
    if bink_calls > pub_state.last_bink_calls {
        pub_state.last_bink_calls = bink_calls;
        pub_state.last_bink_change_qpc = qpc;
    }
    let bink_active = pub_state.last_bink_change_qpc != 0
        && flight::qpc_to_us(
            qpc.saturating_sub(pub_state.last_bink_change_qpc),
            pub_state.qpc_freq,
        ) <= BINK_ACTIVE_WINDOW_US;

    let (prewarm_active, prewarm_made, prewarm_of) = ingame::prewarm_counts();
    let window_focused = frame::window_focused();
    let world_entered = host::world_entered();
    let gameplay_ready = host::gameplay_ready();
    let menu_accept_window = host::menu_accept_window();
    let overlay_f10_open = ingame::is_open();
    let header_active = hdr::hdr_active();
    let vrr_active = ingame::variable_refresh();
    let rr_active = dlss::rr_active();
    let in_vehicle = PED_IN_VEHICLE.load(Ordering::Relaxed);

    let pause = decode_pause_state(PAUSE_STATE.load(Ordering::Acquire));
    let screen_state = classify_screen_state(
        pause,
        prewarm_active,
        bink_active,
        world_entered,
        gameplay_ready,
        sequence,
    );
    LAST_SCREEN_STATE.store(screen_state, Ordering::Relaxed);

    let mut flag_bits = 0u32;
    if window_focused {
        flag_bits |= FLAG_WINDOW_FOCUSED;
    }
    if world_entered {
        flag_bits |= FLAG_WORLD_ENTERED;
    }
    if gameplay_ready {
        flag_bits |= FLAG_GAMEPLAY_READY;
    }
    if menu_accept_window {
        flag_bits |= FLAG_MENU_ACCEPT_WINDOW;
    }
    if overlay_f10_open {
        flag_bits |= FLAG_OVERLAY_F10_OPEN;
    }
    if prewarm_active {
        flag_bits |= FLAG_PREWARM_ACTIVE;
    }
    if bink_active {
        flag_bits |= FLAG_BINK_ACTIVE;
    }
    if header_active {
        flag_bits |= FLAG_HDR_ACTIVE;
    }
    if vrr_active {
        flag_bits |= FLAG_VRR_ACTIVE;
    }
    if rr_active {
        flag_bits |= FLAG_RR_ACTIVE;
    }
    if in_vehicle {
        flag_bits |= FLAG_IN_VEHICLE;
    }

    let [swap_w, swap_h] = host::shown_swap_size();
    let out_w = if swap_w > 0 {
        swap_w
    } else {
        pub_state.slow.client_w
    };
    let out_h = if swap_h > 0 {
        swap_h
    } else {
        pub_state.slow.client_h
    };
    let (render_w, render_h) = dlss::current_render_dims(out_w, out_h);

    let upscaler_id = map_upscaler_id(dlss::upscaler_mode());
    let raw_scale = dlss::current_render_scale();
    let upscaler_scale = if upscaler_id == UPSCALER_NATIVE && raw_scale == 0.0 {
        1.0
    } else if raw_scale.is_finite() {
        raw_scale
    } else {
        1.0
    };

    let (fg_backend, fg_health, fg_shown_per_frame) = classify_fg_state(
        slfg::live(),
        slfg::shown_per_frame(),
        dlssfg::asked_count(),
        slfg::is_on(),
        xefg::presents(),
        xefg::shown_each(),
        xefg::requested_generated(),
        xefg::on(),
        dlssfg::running().is_some(),
        dlssfg::generated_each(),
    );

    let sl_tag_drops = slfg::driving_counts()[2].min(u64::from(u32::MAX)) as u32;

    let mut snapshot = VeloQaRemoteV1 {
        magic: QA_REMOTE_MAGIC,
        version: QA_REMOTE_VERSION,
        size_bytes: QA_REMOTE_SIZE,
        pid: pub_state.pid,
        seq: 0,
        qpc,
        qpc_freq: pub_state.qpc_freq,
        frame: frame::current(),
        present_seq: sequence,
        unix_ms: unix_ms_now(),
        screen_state,
        flags: flag_bits,
        hwnd: window,
        client_w: pub_state.slow.client_w,
        client_h: pub_state.slow.client_h,
        render_w,
        render_h,
        prewarm_made,
        prewarm_of,
        refresh_hz: pub_state.slow.refresh_hz,
        display_mode: host::display_mode(),
        inbox_seq: 0,
        reset_done_gen: dlss::reset_done_gen(),
        frame_draws: frame_draws.min(u64::from(u32::MAX)) as u32,
        dropped_total: dropped_total.min(u64::from(u32::MAX)) as u32,
        pso_making: making.min(u64::from(u32::MAX)) as u32,
        steady_streak_frames: pub_state.steady_streak_frames,
        upscaler_id,
        upscaler_scale,
        fg_backend,
        fg_health,
        fg_shown_per_frame,
        rr_fallbacks: dlss::rr_fallback_total(),
        present_interval_us: interval_us,
        sl_tag_drops,
        vram_used_mib: pub_state.slow.vram_used_mib,
        vram_budget_mib: pub_state.slow.vram_budget_mib,
        nonlocal_mib: pub_state.slow.nonlocal_mib,
        ram_private_mib: pub_state.slow.ram_private_mib,
        texheap_pool_mib: pub_state.slow.texheap_pool_mib,
        texheap_taken_mib: pub_state.slow.texheap_taken_mib,
        pso_wait_ms_sum: (make::blocked_us() as f64 / 1000.0) as f32,
        reflex_latency_p50_ms: reflex::last_latency_p50_ms(),
        ..VeloQaRemoteV1::default()
    };
    populate_published_world(&mut snapshot);

    // SAFETY: `pub_state.shm.view` is an owned, aligned 4096-byte writable mapping serialized by `PUBLISHER`.
    unsafe { write_seqlock(pub_state.shm.view.cast::<VeloQaRemoteV1>(), &snapshot) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn layout_matches_exact_4096b_abi_offsets() {
        assert_eq!(size_of::<VeloQaRemoteV1>(), 4096);
        assert_eq!(align_of::<VeloQaRemoteV1>(), 8);
        assert_eq!(offset_of!(VeloQaRemoteV1, magic), 0x00);
        assert_eq!(offset_of!(VeloQaRemoteV1, version), 0x04);
        assert_eq!(offset_of!(VeloQaRemoteV1, size_bytes), 0x08);
        assert_eq!(offset_of!(VeloQaRemoteV1, pid), 0x0C);
        assert_eq!(offset_of!(VeloQaRemoteV1, seq), 0x10);
        assert_eq!(offset_of!(VeloQaRemoteV1, qpc), 0x18);
        assert_eq!(offset_of!(VeloQaRemoteV1, qpc_freq), 0x20);
        assert_eq!(offset_of!(VeloQaRemoteV1, frame), 0x28);
        assert_eq!(offset_of!(VeloQaRemoteV1, present_seq), 0x30);
        assert_eq!(offset_of!(VeloQaRemoteV1, unix_ms), 0x38);
        assert_eq!(offset_of!(VeloQaRemoteV1, screen_state), 0x40);
        assert_eq!(offset_of!(VeloQaRemoteV1, flags), 0x44);
        assert_eq!(offset_of!(VeloQaRemoteV1, hwnd), 0x48);
        assert_eq!(offset_of!(VeloQaRemoteV1, client_w), 0x50);
        assert_eq!(offset_of!(VeloQaRemoteV1, client_h), 0x54);
        assert_eq!(offset_of!(VeloQaRemoteV1, render_w), 0x58);
        assert_eq!(offset_of!(VeloQaRemoteV1, render_h), 0x5C);
        assert_eq!(offset_of!(VeloQaRemoteV1, prewarm_made), 0x60);
        assert_eq!(offset_of!(VeloQaRemoteV1, prewarm_of), 0x64);
        assert_eq!(offset_of!(VeloQaRemoteV1, refresh_hz), 0x68);
        assert_eq!(offset_of!(VeloQaRemoteV1, display_mode), 0x6C);
        assert_eq!(offset_of!(VeloQaRemoteV1, inbox_seq), 0x70);
        assert_eq!(offset_of!(VeloQaRemoteV1, reset_done_gen), 0x78);
        assert_eq!(offset_of!(VeloQaRemoteV1, frame_draws), 0x80);
        assert_eq!(offset_of!(VeloQaRemoteV1, dropped_total), 0x84);
        assert_eq!(offset_of!(VeloQaRemoteV1, pso_making), 0x88);
        assert_eq!(offset_of!(VeloQaRemoteV1, steady_streak_frames), 0x8C);
        assert_eq!(offset_of!(VeloQaRemoteV1, upscaler_id), 0x90);
        assert_eq!(offset_of!(VeloQaRemoteV1, upscaler_scale), 0x94);
        assert_eq!(offset_of!(VeloQaRemoteV1, fg_backend), 0x98);
        assert_eq!(offset_of!(VeloQaRemoteV1, fg_health), 0x9C);
        assert_eq!(offset_of!(VeloQaRemoteV1, fg_shown_per_frame), 0xA0);
        assert_eq!(offset_of!(VeloQaRemoteV1, rr_fallbacks), 0xA4);
        assert_eq!(offset_of!(VeloQaRemoteV1, present_interval_us), 0xA8);
        assert_eq!(offset_of!(VeloQaRemoteV1, sl_tag_drops), 0xAC);
        assert_eq!(offset_of!(VeloQaRemoteV1, vram_used_mib), 0xB0);
        assert_eq!(offset_of!(VeloQaRemoteV1, vram_budget_mib), 0xB4);
        assert_eq!(offset_of!(VeloQaRemoteV1, nonlocal_mib), 0xB8);
        assert_eq!(offset_of!(VeloQaRemoteV1, ram_private_mib), 0xBC);
        assert_eq!(offset_of!(VeloQaRemoteV1, texheap_pool_mib), 0xC0);
        assert_eq!(offset_of!(VeloQaRemoteV1, texheap_taken_mib), 0xC4);
        assert_eq!(offset_of!(VeloQaRemoteV1, pso_wait_ms_sum), 0xC8);
        assert_eq!(offset_of!(VeloQaRemoteV1, reflex_latency_p50_ms), 0xCC);
        assert_eq!(offset_of!(VeloQaRemoteV1, _reserved_gpu), 0xD0);
        assert_eq!(offset_of!(VeloQaRemoteV1, ped_x), 0xE0);
        assert_eq!(offset_of!(VeloQaRemoteV1, ped_y), 0xE4);
        assert_eq!(offset_of!(VeloQaRemoteV1, ped_z), 0xE8);
        assert_eq!(offset_of!(VeloQaRemoteV1, ped_heading), 0xEC);
        assert_eq!(offset_of!(VeloQaRemoteV1, cam_x), 0xF0);
        assert_eq!(offset_of!(VeloQaRemoteV1, cam_y), 0xF4);
        assert_eq!(offset_of!(VeloQaRemoteV1, cam_z), 0xF8);
        assert_eq!(offset_of!(VeloQaRemoteV1, cam_vel_mps), 0xFC);
        assert_eq!(offset_of!(VeloQaRemoteV1, cam_fov_deg), 0x100);
        assert_eq!(offset_of!(VeloQaRemoteV1, clock_h), 0x104);
        assert_eq!(offset_of!(VeloQaRemoteV1, clock_m), 0x108);
        assert_eq!(offset_of!(VeloQaRemoteV1, clock_s), 0x10C);
        assert_eq!(offset_of!(VeloQaRemoteV1, route_phase), 0x110);
        assert_eq!(offset_of!(VeloQaRemoteV1, route_zone_idx), 0x114);
        assert_eq!(offset_of!(VeloQaRemoteV1, route_adherence_permille), 0x118);
        assert_eq!(offset_of!(VeloQaRemoteV1, route_frame_idx), 0x11C);
        assert_eq!(offset_of!(VeloQaRemoteV1, interior_id), 0x120);
        assert_eq!(offset_of!(VeloQaRemoteV1, room_key), 0x124);
        assert_eq!(offset_of!(VeloQaRemoteV1, _reserved_world), 0x128);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_enabled), 0x140);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_last_flags), 0x144);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_frames_analyzed), 0x148);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_event_frames), 0x150);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_nan_frames), 0x154);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_black_frames), 0x158);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_last_aba_px), 0x15C);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_last_abba_px), 0x160);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_last_nan_px), 0x164);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_max_aba_px), 0x168);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_max_spike_milli), 0x16C);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_hdr_in_nan_total), 0x170);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_hdr_out_nan_total), 0x174);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_last_tile_mask), 0x178);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_bbox_x0), 0x180);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_bbox_y0), 0x182);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_bbox_x1), 0x184);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_bbox_y1), 0x186);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_ring_w), 0x188);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_ring_h), 0x18A);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_worst_x), 0x18C);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_worst_y), 0x18E);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_last_valid_frac), 0x190);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_last_mean_mv_px), 0x194);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_last_mean_luma), 0x198);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_last_luma_std), 0x19C);
        assert_eq!(offset_of!(VeloQaRemoteV1, mvf_last_event_frame), 0x1A0);
        assert_eq!(offset_of!(VeloQaRemoteV1, _reserved_mvf), 0x1A8);
        assert_eq!(offset_of!(VeloQaRemoteV1, _pad), 0x1C0);
    }

    #[test]
    fn set_mv_flicker_populates_shm_fields_and_round_trips_seqlock() {
        set_mv_flicker(MvFlickerSnapshot {
            enabled: 1,
            last_flags: MVF_FLAG_ABA_DARK | MVF_FLAG_HDR_OUT_NAN,
            frames_analyzed: 420,
            event_frames: 7,
            nan_frames: 2,
            black_frames: 1,
            last_aba_px: 128,
            last_abba_px: 32,
            last_nan_px: 4,
            max_aba_px: 512,
            max_spike_milli: 315,
            hdr_in_nan_total: 0,
            hdr_out_nan_total: 9,
            last_tile_mask: 0x0000_0018_1800_0000,
            bbox_x0: 100,
            bbox_y0: 50,
            bbox_x1: 300,
            bbox_y1: 200,
            ring_w: 960,
            ring_h: 540,
            worst_x: 180,
            worst_y: 120,
            last_valid_frac: 0.91,
            last_mean_mv_px: 2.75,
            last_mean_luma: 0.44,
            last_luma_std: 0.19,
            last_event_frame: 419,
        });
        let mut snapshot = VeloQaRemoteV1::default();
        populate_published_world(&mut snapshot);
        assert_eq!(snapshot.mvf_enabled, 1);
        assert_eq!(
            snapshot.mvf_last_flags,
            MVF_FLAG_ABA_DARK | MVF_FLAG_HDR_OUT_NAN
        );
        assert_eq!(snapshot.mvf_frames_analyzed, 420);
        assert_eq!(snapshot.mvf_event_frames, 7);
        assert_eq!(snapshot.mvf_nan_frames, 2);
        assert_eq!(snapshot.mvf_black_frames, 1);
        assert_eq!(snapshot.mvf_last_aba_px, 128);
        assert_eq!(snapshot.mvf_last_abba_px, 32);
        assert_eq!(snapshot.mvf_last_nan_px, 4);
        assert_eq!(snapshot.mvf_max_aba_px, 512);
        assert_eq!(snapshot.mvf_max_spike_milli, 315);
        assert_eq!(snapshot.mvf_hdr_in_nan_total, 0);
        assert_eq!(snapshot.mvf_hdr_out_nan_total, 9);
        assert_eq!(snapshot.mvf_last_tile_mask, 0x0000_0018_1800_0000);
        assert_eq!(
            (
                snapshot.mvf_bbox_x0,
                snapshot.mvf_bbox_y0,
                snapshot.mvf_bbox_x1,
                snapshot.mvf_bbox_y1
            ),
            (100, 50, 300, 200)
        );
        assert_eq!(
            (
                snapshot.mvf_ring_w,
                snapshot.mvf_ring_h,
                snapshot.mvf_worst_x,
                snapshot.mvf_worst_y
            ),
            (960, 540, 180, 120)
        );
        assert_eq!(snapshot.mvf_last_valid_frac, 0.91);
        assert_eq!(snapshot.mvf_last_mean_mv_px, 2.75);
        assert_eq!(snapshot.mvf_last_mean_luma, 0.44);
        assert_eq!(snapshot.mvf_last_luma_std, 0.19);
        assert_eq!(snapshot.mvf_last_event_frame, 419);

        let mut page = Box::new(VeloQaRemoteV1::default());
        unsafe { write_seqlock(&raw mut *page, &snapshot) };
        let read_back = unsafe { read_seqlock(&raw const *page) }.expect("seqlock read");
        assert_eq!(read_back.mvf_last_flags, snapshot.mvf_last_flags);
        assert_eq!(read_back.mvf_last_tile_mask, snapshot.mvf_last_tile_mask);
        assert_eq!(read_back.mvf_last_event_frame, 419);
        set_mv_flicker(MvFlickerSnapshot::default());
    }

    #[test]
    fn parse_map_name_handles_default_off_and_custom_names() {
        for off in [
            None,
            Some(""),
            Some("  "),
            Some("0"),
            Some("false"),
            Some("FALSE"),
            Some("off"),
            Some(" Off "),
        ] {
            assert_eq!(parse_map_name(off, 4242), None, "{off:?}");
        }
        for enabled in [
            Some("1"),
            Some("true"),
            Some("TRUE"),
            Some("on"),
            Some(" On "),
        ] {
            assert_eq!(
                parse_map_name(enabled, 4242).as_deref(),
                Some("Local\\VeloQaRemoteV1_4242"),
                "{enabled:?}"
            );
        }
        assert_eq!(
            parse_map_name(Some("Local\\CustomQaShm_7"), 4242).as_deref(),
            Some("Local\\CustomQaShm_7")
        );
    }

    #[test]
    fn screen_state_classification_covers_all_states_and_in_world_bink() {
        assert_eq!(
            classify_screen_state(None, false, false, false, false, 0),
            SCREEN_BOOT
        );
        assert_eq!(
            classify_screen_state(Some(GamePauseState::Loading), true, false, false, false, 1),
            SCREEN_PREWARM
        );
        assert_eq!(
            classify_screen_state(Some(GamePauseState::Loading), false, true, false, false, 5),
            SCREEN_BINK
        );
        assert_eq!(
            classify_screen_state(Some(GamePauseState::Loading), false, false, false, false, 5),
            SCREEN_LOADING
        );
        assert_eq!(
            classify_screen_state(
                Some(GamePauseState::Frontend),
                false,
                false,
                false,
                false,
                10
            ),
            SCREEN_FRONTEND
        );
        assert_eq!(
            classify_screen_state(Some(GamePauseState::Playing), false, false, true, true, 20),
            SCREEN_PLAYING
        );
        // In-world Bink TV after world_entered must remain PLAYING, never BINK.
        assert_eq!(
            classify_screen_state(Some(GamePauseState::Playing), false, true, true, true, 25),
            SCREEN_PLAYING
        );
        assert_eq!(
            classify_screen_state(
                Some(GamePauseState::NativePauseMenu),
                false,
                false,
                true,
                true,
                30
            ),
            SCREEN_NATIVE_PAUSE
        );
        assert_eq!(
            classify_screen_state(Some(GamePauseState::Cutscene), false, false, true, true, 35),
            SCREEN_CUTSCENE
        );
    }

    #[test]
    fn upscaler_and_fg_classification_match_abi_ids() {
        assert_eq!(map_upscaler_id(crate::dlss::OWN), UPSCALER_NATIVE);
        assert_eq!(map_upscaler_id(crate::dlss::DLSS), UPSCALER_DLSS_SR);
        assert_eq!(map_upscaler_id(crate::dlss::DLSS_RR), UPSCALER_DLSS_RR);
        assert_eq!(map_upscaler_id(crate::dlss::FSR), UPSCALER_FSR);
        assert_eq!(map_upscaler_id(crate::dlss::XESS), UPSCALER_XESS);
        assert_eq!(map_upscaler_id(crate::dlss::DITTO), UPSCALER_DITTOSR);

        assert_eq!(
            classify_fg_state(true, 4, 3, true, false, 0, 0, false, false, 0),
            (FG_BACKEND_STREAMLINE, FG_HEALTH_ACTIVE, 4)
        );
        assert_eq!(
            classify_fg_state(true, 1, 2, true, false, 0, 0, false, false, 0),
            (FG_BACKEND_STREAMLINE, FG_HEALTH_FALLBACK, 1)
        );
        assert_eq!(
            classify_fg_state(true, 1, 2, false, false, 0, 0, false, false, 0),
            (FG_BACKEND_STREAMLINE, FG_HEALTH_PAUSED, 1)
        );
        assert_eq!(
            classify_fg_state(false, 1, 0, false, true, 2, 1, true, false, 0),
            (FG_BACKEND_XEFG, FG_HEALTH_ACTIVE, 2)
        );
        assert_eq!(
            classify_fg_state(false, 1, 0, false, false, 0, 0, false, true, 1),
            (FG_BACKEND_NATIVE, FG_HEALTH_ACTIVE, 2)
        );
        assert_eq!(
            classify_fg_state(false, 1, 0, false, false, 0, 0, false, false, 0),
            (FG_BACKEND_OFF, FG_HEALTH_OFF, 1)
        );
    }

    #[test]
    fn seqlock_round_trip_and_concurrent_consistency() {
        let mut page = Box::new(VeloQaRemoteV1::default());
        let velo_qa_remote_v1: *mut VeloQaRemoteV1 = &mut *page;
        // Before first write, seq is 0 so read_seqlock returns None.
        assert!(unsafe { read_seqlock(velo_qa_remote_v1) }.is_none());

        let mut this_velo_qa_remote_v1 = VeloQaRemoteV1::default();
        this_velo_qa_remote_v1.pid = 1337;
        this_velo_qa_remote_v1.qpc = 99_000;
        this_velo_qa_remote_v1.qpc_freq = 10_000_000;
        this_velo_qa_remote_v1.frame = 42;
        this_velo_qa_remote_v1.present_seq = 7;
        this_velo_qa_remote_v1.screen_state = SCREEN_PLAYING;
        this_velo_qa_remote_v1.flags =
            FLAG_WINDOW_FOCUSED | FLAG_WORLD_ENTERED | FLAG_GAMEPLAY_READY | FLAG_IN_VEHICLE;
        this_velo_qa_remote_v1.inbox_seq = 19;
        this_velo_qa_remote_v1.route_phase = ROUTE_FLY;
        this_velo_qa_remote_v1.route_zone_idx = 2;
        this_velo_qa_remote_v1.route_adherence_permille = 995;
        this_velo_qa_remote_v1.route_frame_idx = 123;
        unsafe { write_seqlock(velo_qa_remote_v1, &this_velo_qa_remote_v1) };

        let seqlock =
            unsafe { read_seqlock(velo_qa_remote_v1) }.expect("valid snapshot after write");
        assert_eq!(seqlock.magic, *b"LRQA");
        assert_eq!(seqlock.version, 1);
        assert_eq!(seqlock.size_bytes, 4096);
        assert_eq!(seqlock.seq, 2);
        assert_eq!(seqlock.pid, 1337);
        assert_eq!(seqlock.frame, 42);
        assert_eq!(seqlock.present_seq, 7);
        assert_eq!(seqlock.screen_state, SCREEN_PLAYING);
        assert_eq!(seqlock.flags, this_velo_qa_remote_v1.flags);
        assert_eq!(seqlock.inbox_seq, 19);
        assert_eq!(seqlock.route_phase, ROUTE_FLY);
        assert_eq!(seqlock.route_adherence_permille, 995);
        assert_eq!(seqlock.route_frame_idx, 123);

        // Concurrent writer/reader stress test: every observed snapshot must have matching
        // frame, qpc, inbox_seq, and route_frame_idx (no torn reads).
        struct SharedPtr(*mut VeloQaRemoteV1);
        unsafe impl Send for SharedPtr {}
        unsafe impl Sync for SharedPtr {}
        let shared = Arc::new(SharedPtr(velo_qa_remote_v1));
        let finished = Arc::new(AtomicBool::new(false));
        let reader_pointer = Arc::clone(&shared);
        let reader_done = Arc::clone(&finished);
        let reader = std::thread::spawn(move || {
            let mut reads = 0u64;
            while !reader_done.load(Ordering::Acquire) || reads < 100 {
                if let Some(snapshot) = unsafe { read_seqlock(reader_pointer.0) } {
                    assert_eq!(snapshot.seq & 1, 0, "observed odd seqlock sequence");
                    if snapshot.pid == 9999 {
                        let this_frame = snapshot.frame;
                        assert_eq!(snapshot.qpc, this_frame * 1000, "torn read on qpc");
                        assert_eq!(snapshot.inbox_seq, this_frame + 7, "torn read on inbox_seq");
                        assert_eq!(
                            snapshot.route_frame_idx, this_frame as u32,
                            "torn read on route_frame_idx"
                        );
                        assert_eq!(
                            snapshot.ped_x.to_bits(),
                            (this_frame as f32).to_bits(),
                            "torn read on ped_x"
                        );
                        reads += 1;
                    }
                }
            }
            reads
        });

        for index in 1u64..=4000 {
            let mut snapshot = VeloQaRemoteV1::default();
            snapshot.pid = 9999;
            snapshot.frame = index;
            snapshot.qpc = index * 1000;
            snapshot.inbox_seq = index + 7;
            snapshot.route_frame_idx = index as u32;
            snapshot.ped_x = index as f32;
            unsafe { write_seqlock(shared.0, &snapshot) };
        }
        finished.store(true, Ordering::Release);
        let reads = reader.join().expect("reader thread");
        assert!(reads >= 100);
    }

    #[test]
    fn cross_crate_publishers_populate_world_fields() {
        set_inbox_seq(88);
        set_ped_state(10.5, -20.25, 3.5, 1.25, true, 7, 0xCAFE_BABE);
        set_camera_state(11.0, -21.0, 5.0, 12.5, 55.0);
        set_clock(14, 35, 59);
        set_route_state(ROUTE_FLY, 3, 987, 456);

        let mut snapshot = VeloQaRemoteV1::default();
        populate_published_world(&mut snapshot);
        assert_eq!(snapshot.inbox_seq, 88);
        assert_eq!(snapshot.ped_x, 10.5);
        assert_eq!(snapshot.ped_y, -20.25);
        assert_eq!(snapshot.ped_z, 3.5);
        assert_eq!(snapshot.ped_heading, 1.25);
        assert!(PED_IN_VEHICLE.load(Ordering::Relaxed));
        assert_eq!(snapshot.interior_id, 7);
        assert_eq!(snapshot.room_key, 0xCAFE_BABE);
        assert_eq!(snapshot.cam_x, 11.0);
        assert_eq!(snapshot.cam_y, -21.0);
        assert_eq!(snapshot.cam_z, 5.0);
        assert_eq!(snapshot.cam_vel_mps, 12.5);
        assert_eq!(snapshot.cam_fov_deg, 55.0);
        assert_eq!(
            (snapshot.clock_h, snapshot.clock_m, snapshot.clock_s),
            (14, 35, 59)
        );
        assert_eq!(snapshot.route_phase, ROUTE_FLY);
        assert_eq!(snapshot.route_zone_idx, 3);
        assert_eq!(snapshot.route_adherence_permille, 987);
        assert_eq!(snapshot.route_frame_idx, 456);
    }

    #[test]
    fn win32_file_mapping_round_trip_opens_read_only_and_decodes_seqlock() {
        use windows_sys::Win32::System::Memory::{FILE_MAP_READ, OpenFileMappingW};

        let map_name = format!("Local\\VeloQaRemoteV1_Test_{}", std::process::id());
        let writer = create_shm(&map_name).expect("CreateFileMappingW writer");
        let mut expected = VeloQaRemoteV1::default();
        expected.pid = std::process::id();
        expected.qpc = 123_456_789;
        expected.qpc_freq = 10_000_000;
        expected.present_seq = 55;
        expected.screen_state = SCREEN_PLAYING;
        expected.flags = FLAG_WINDOW_FOCUSED | FLAG_WORLD_ENTERED | FLAG_GAMEPLAY_READY;
        expected.inbox_seq = 9;
        expected.route_phase = ROUTE_FLY;
        expected.route_adherence_permille = 998;
        unsafe { write_seqlock(writer.view.cast::<VeloQaRemoteV1>(), &expected) };

        let wname = wide_nul(&map_name);
        let ro_handle = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wname.as_ptr()) };
        assert!(
            !ro_handle.is_null(),
            "OpenFileMappingW(FILE_MAP_READ) failed"
        );
        let ro_view =
            unsafe { MapViewOfFile(ro_handle, FILE_MAP_READ, 0, 0, QA_REMOTE_SIZE as usize) }.Value;
        assert!(!ro_view.is_null(), "MapViewOfFile(FILE_MAP_READ) failed");

        let seqlock =
            unsafe { read_seqlock(ro_view.cast::<VeloQaRemoteV1>()) }.expect("seqlock read");
        assert_eq!(seqlock.magic, *b"LRQA");
        assert_eq!(seqlock.version, 1);
        assert_eq!(seqlock.size_bytes, 4096);
        assert_eq!(seqlock.seq, 2);
        assert_eq!(seqlock.pid, expected.pid);
        assert_eq!(seqlock.present_seq, 55);
        assert_eq!(seqlock.screen_state, SCREEN_PLAYING);
        assert_eq!(seqlock.flags, expected.flags);
        assert_eq!(seqlock.inbox_seq, 9);
        assert_eq!(seqlock.route_phase, ROUTE_FLY);
        assert_eq!(seqlock.route_adherence_permille, 998);
        assert!(
            seqlock._pad.iter().all(|&item| item == 0),
            "padding must be zeroed"
        );

        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: ro_view });
            let _ = CloseHandle(ro_handle);
        }
        drop(writer);
    }
}
