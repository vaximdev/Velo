//! RT Ultra: native tuning and correctness guards for the title's ray-traced reflections,
//! global illumination, and local shadows (RT Ultra quality preset overrides, GPL-3.0-or-later,
//! verified against retail build b99f876b).
//!
//! Three independent layers:
//! - **Always-on Q3 guards (bug fixes, never disabled):** patches the 5 degenerate `[1, 1, 1, 1]`
//!   roughness/remap vectors (`1 / (e1 - e0) = NaN`), keeps `+0x6B4DF58` (`SR_UPSCALE`) synchronized
//!   with active GI tier (eliminates the 8x8 blue/purple dot grid on cars/metal), and clears
//!   aliased tile-list pointers before `SR_DESTROY` (`+0x358D170`) to prevent double-free crashes.
//! - **Experimental RT (`VELO_RT_EXPERIMENTAL=default|on|off`):** strictly opt-in; off when unset
//!   or `default`/`auto` (always-on Q3/NaN/SR_DESTROY guards remain active); only `on`/`1`/`true`
//!   enables Q2+/Q3 experimental RT.
//! - **Live denoiser preset (`VELO_RT_ULTRA=auto|crisp|max|raw|rr|off`):** off when unset (always-on
//!   Q3/SR_DESTROY crash guards remain active); `auto`/`crisp`/`max`/`raw`/`rr` opt into tuning.

use crate::rrtitle;
use crate::settings;
use std::env;
use std::hint;
use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release, SeqCst},
};
use velo_gpu::dlss;
use velo_gpu::rrhit;
use velo_loader::callhook;
use velo_loader::callhook::Regs;

// Retail build ray-tracing quality table (stride 0x100): High (Q2) and Ultra (Q3) rows.
const Q2: usize = 0x06B4_D960;
const Q3: usize = 0x06B4_DA60;
const Q3_PROBE_SPACING: usize = Q3;
const Q3_PROBE_MULT: usize = Q3 + 0x04;
const Q3_PROBE_SCALE: usize = Q3 + 0x0C;
const Q3_CAPS: [usize; 3] = [Q3 + 0x2C, Q3 + 0x30, Q3 + 0x38];
const Q3_ROUGH: [usize; 2] = [Q3 + 0x60, Q3 + 0x70];
const Q3_REMAP: [usize; 3] = [Q3 + 0x80, Q3 + 0x90, Q3 + 0xA0];
const LIVE_ROUGH: [usize; 3] = [0x06B4_DF70, 0x06B4_DF80, 0x06B4_DF90];
const LIVE_REMAP: [usize; 3] = [0x0876_E160, 0x0876_E170, 0x0876_E180];
const GI_TIER: usize = 0x06B4_DEF4;
const SR_UPSCALE: usize = 0x06B4_DF58;
const PROBE_CLAMP: usize = 0x06B4_DC88;
const TILE_BUF_A: usize = 0x0876_E640;
const TILE_VIEW_A: usize = 0x0876_E660;
const TILE_BUF_B: usize = 0x0876_E680;
const TILE_VIEW_B: usize = 0x0876_E6A0;
const SR_RESET: usize = 0x01EE_A9E0;
const SR_RESET_ENTRY: [u8; 7] = [0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const SR_FRAME_UPDATE: usize = 0x0022_AEE0;
const SR_FRAME_UPDATE_ENTRY: [u8; 6] = [0x56, 0x53, 0x48, 0x83, 0xEC, 0x28];
const SR_DESTROY: usize = 0x0358_D170;
const SR_DESTROY_ENTRY: [u8; 16] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28,
];
// Stochastic reflections.
const SR_MIN_ALPHA2: usize = 0x06B4_DF00;
const SR_CAP1: usize = 0x06B4_DF18;
const SR_CAP2: usize = 0x06B4_DF1C;
const SR_DENOISE: usize = 0x06B4_DF28;
const SR_MIN_BLEND: usize = 0x06B4_DF40;
const SR_RAMP: usize = 0x06B4_DF48;
const SR_TRACE4: usize = 0x06B4_E010;
const SR_SPATIAL: usize = 0x06B4_E030;
// RT global illumination.
const GI_SCREEN_WEIGHT: usize = 0x06B4_DC94;
const GI_SCREEN_HYST: usize = 0x06B4_DC98;
const GI_HYST1: usize = 0x06B4_DD94;
const GI_HYST2: usize = 0x06B4_DD9C;
const GI_ITERS: usize = 0x06B4_DE20;
const GI_BATCH: usize = 0x06B4_DE24;
const GI_HYST3: usize = 0x06B4_DE28;
// RT local shadows.
const LS_BLEND: usize = 0x06B5_31DC;
const LS_BASE1: usize = 0x06B5_321C;
const LS_BASE2: usize = 0x06B5_3224;

const STOCK_MIN_ALPHA2: [f32; 2] = [0.025, 0.05];
const STOCK_TRACE4: [f32; 4] = [75.0, 150.0, 75.0, 75.0];
const STOCK_LS: [f32; 3] = [1.0, 0.25, 0.75];
const SAFE_ROUGH: [f32; 4] = [1.0, 2.0, 1.0, 1.0];
const SAFE_REMAP: [f32; 4] = [0.0, 0.25, 0.0, 0.0];

#[cfg(test)]
const NVIDIA_VENDOR_ID: u32 = 0x10DE;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Tune {
    denoise: bool,
    spatial: i32,
    cap: i32,
    ramp: f32,
    min_blend: f32,
    min_alpha_scale: f32,
    trace_scale: f32,
    screen_hyst: f32,
    screen_weight: f32,
    hyst: [f32; 3],
    iters: i32,
    batch: u32,
    ls: [f32; 3],
}

/// 2.0 default: 2-pass reflection denoiser, 1.5x trace distance, faster GI response.
const CRISP: Tune = Tune {
    denoise: true,
    spatial: 2,
    cap: 2,
    ramp: 3.0,
    min_blend: 0.15,
    min_alpha_scale: 2.0,
    trace_scale: 1.5,
    screen_hyst: 0.94,
    screen_weight: 5.0,
    hyst: [0.94, 0.90, 0.90],
    iters: 1,
    batch: 12,
    ls: STOCK_LS,
};

/// 1.x aggressive tuning preset.
const MAX: Tune = Tune {
    denoise: true,
    spatial: 1,
    cap: 1,
    ramp: 2.0,
    min_blend: 0.25,
    min_alpha_scale: 3.0,
    trace_scale: 3.0,
    screen_hyst: 0.86,
    screen_weight: 3.5,
    hyst: [0.90, 0.82, 0.85],
    iters: 3,
    batch: 24,
    ls: [0.88, 0.35, 0.82],
};

/// 2.0 raw bypass: reflection denoisers disabled, 1 sample straight to upscaler/RR.
const RAW: Tune = Tune {
    denoise: false,
    spatial: 0,
    cap: 1,
    ramp: 1.5,
    min_blend: 0.30,
    min_alpha_scale: 4.0,
    trace_scale: 1.5,
    screen_hyst: 0.94,
    screen_weight: 5.0,
    hyst: [0.94, 0.90, 0.90],
    iters: 1,
    batch: 12,
    ls: STOCK_LS,
};

const RR_LIGHT: Tune = Tune {
    denoise: true,
    spatial: 1,
    cap: 1,
    ramp: 2.0,
    min_blend: 0.25,
    min_alpha_scale: 3.0,
    trace_scale: 1.0,
    screen_hyst: 0.995,
    screen_weight: 8.0,
    hyst: [0.995, 0.95, 0.95],
    iters: 1,
    batch: 8,
    ls: STOCK_LS,
};

const NAMES: [&str; 5] = ["off", "crisp", "max", "raw", "auto"];

/// Parses `VELO_RT_ULTRA`: 0 off/stock/keep (default when unset), 1 crisp, 2 max, 3 raw/rr, 4 auto (Crisp).
pub(crate) fn parse_mode(value: Option<&str>) -> u32 {
    match value
        .map(|this_value| this_value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("") | Some("off" | "0" | "false" | "stock" | "keep") => 0,
        Some("auto") => 4,
        Some("crisp") => 1,
        Some("max") => 2,
        Some("raw" | "rr") => 3,
        Some(other) => {
            tracing::warn!(
                "VELO_RT_ULTRA={other}: expected auto, crisp, max, raw, rr, stock, keep, or off; leaving off"
            );
            0
        }
    }
}

pub(crate) fn explicit_env_set(value: Option<&str>) -> bool {
    value
        .map(|this_value| this_value.trim().to_ascii_lowercase())
        .is_some_and(|v| !v.is_empty() && !matches!(v.as_str(), "off" | "0" | "false"))
}

fn explicit_mode_configured() -> bool {
    static EXPLICIT: OnceLock<bool> = OnceLock::new();
    *EXPLICIT.get_or_init(|| explicit_env_set(env::var("VELO_RT_ULTRA").ok().as_deref()))
}

fn mode() -> u32 {
    static MODE: OnceLock<u32> = OnceLock::new();
    *MODE.get_or_init(|| parse_mode(env::var("VELO_RT_ULTRA").ok().as_deref()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RrDenoiser {
    Stock,
    Light,
    Raw,
}

fn parse_rr_denoiser(value: Option<&str>) -> RrDenoiser {
    match value
        .map(|this_value| this_value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("light") => RrDenoiser::Light,
        Some("raw") => RrDenoiser::Raw,
        _ => RrDenoiser::Stock,
    }
}

fn rr_denoiser() -> RrDenoiser {
    static ASKED: OnceLock<RrDenoiser> = OnceLock::new();
    *ASKED.get_or_init(|| parse_rr_denoiser(env::var("VELO_RR_DENOISER").ok().as_deref()))
}

fn q3_probes() -> (i32, i32, f32) {
    static P: OnceLock<(i32, i32, f32)> = OnceLock::new();
    *P.get_or_init(
        || match env::var("VELO_RT_Q3_PROBES").as_deref().map(str::trim) {
            Ok("16") => (16, 2, 2.0),
            Ok("8") => (8, 1, 4.0),
            Ok("" | "32") | Err(_) => (32, 4, 2.0),
            Ok(other) => {
                tracing::warn!(
                    "VELO_RT_Q3_PROBES={other}: expected 32, 16, or 8; defaulting to 32"
                );
                (32, 4, 2.0)
            }
        },
    )
}

/// Resolves `VELO_RT_EXPERIMENTAL` (`off` | `default` | `on`; strictly opt-in).
/// Only explicit `1`/`on`/`true` enables Q2+/Q3 experimental RT; unset, `default`,
/// and `auto` all keep experimental RT off while Layer 1 Q3/NaN/SR_DESTROY guards stay active.
pub(crate) fn experimental_for(environment: Option<&str>, _adapter: Option<(u32, u64)>) -> bool {
    match environment
        .map(|this_environment| this_environment.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("") | Some("0" | "off" | "false" | "default" | "auto") => false,
        Some("1" | "on" | "true") => true,
        Some(other) => {
            tracing::warn!(
                "VELO_RT_EXPERIMENTAL={other}: expected on, off, or default; leaving off"
            );
            false
        }
    }
}

fn experimental_asked() -> bool {
    let environment = env::var("VELO_RT_EXPERIMENTAL").ok();
    let adapter = velo_gpu::adapter_info();
    let on = experimental_for(environment.as_deref(), adapter);
    if let Some((vendor, vram)) = adapter {
        tracing::info!(
            vendor_id = format_args!("{vendor:#06x}"),
            vram_mb = vram >> 20,
            experimental_rt = on,
            "RT Ultra: native GPU adapter detection for VELO_RT_EXPERIMENTAL"
        );
    }
    on
}

static EXPERIMENTAL: AtomicBool = AtomicBool::new(false);
static Q3_READY: AtomicBool = AtomicBool::new(false);
static UPSCALE_OK: AtomicBool = AtomicBool::new(false);

/// Whether experimental ray tracing (Q2+) is active.
pub fn experimental() -> bool {
    EXPERIMENTAL.load(Relaxed)
}

/// Whether global illumination Ultra runs as full-res Q3 (otherwise clamped to High).
pub fn q3_ready() -> bool {
    Q3_READY.load(Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct StockGlobals {
    denoise: u8,
    spatial: i32,
    cap1: i32,
    cap2: i32,
    ramp: f32,
    min_blend: f32,
    min_alpha2: [f32; 2],
    trace4: [f32; 4],
    screen_hyst: f32,
    screen_weight: f32,
    hyst: [f32; 3],
    iters: i32,
    batch: u32,
    ls: [f32; 3],
}

static STOCK_GLOBALS: OnceLock<StockGlobals> = OnceLock::new();
static STOCK_OK: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static TUNING: AtomicBool = AtomicBool::new(false);
static WROTE: AtomicU32 = AtomicU32::new(0);
static LIVE_FIXES: AtomicU32 = AtomicU32::new(0);
static DOUBLE_FREES: AtomicU32 = AtomicU32::new(0);

fn at<T: Copy>(base: usize, image_offset: usize) -> *mut T {
    (base + image_offset) as *mut T
}

/// # Safety
/// `base` is the mapped title image and `rva` points to writable data of type `T`.
unsafe fn read<T: Copy>(base: usize, image_offset: usize) -> T {
    unsafe { at::<T>(base, image_offset).read_volatile() }
}

/// # Safety
/// As [`read`].
unsafe fn write<T: Copy + PartialEq>(base: usize, image_offset: usize, v: T) {
    unsafe {
        if at::<T>(base, image_offset).read_volatile() != v {
            at::<T>(base, image_offset).write_volatile(v);
        }
    }
}

fn degenerate(v: [f32; 4]) -> bool {
    v.iter().any(|value| !value.is_finite()) || ((v[1] - v[0]).abs() < 1e-4 && v[0] > 0.5)
}

unsafe fn stock_mismatches(base: usize) -> Vec<&'static str> {
    let mut bad = Vec::new();
    let callback = |image_offset| unsafe { read::<f32>(base, image_offset) };
    let this_callback = |image_offset| unsafe { read::<i32>(base, image_offset) };
    let near = |amount: f32, this_amount: f32| (amount - this_amount).abs() < 1e-4;
    if this_callback(Q2 + 0x40) != 24 {
        bad.push("Q2 SSR steps")
    }
    if this_callback(Q2 + 0xF0) != 16 {
        bad.push("Q2 probe atlas")
    }
    if !near(callback(Q2 + 0x70), 0.5) || !near(callback(Q2 + 0x74), 0.75) {
        bad.push("Q2 roughness")
    }
    if !near(callback(SR_RAMP), 8.0) {
        bad.push("SR ramp")
    }
    if !near(callback(SR_MIN_BLEND), 0.05) {
        bad.push("SR min blend")
    }
    if !near(callback(SR_MIN_ALPHA2), 0.025) || !near(callback(SR_MIN_ALPHA2 + 4), 0.05) {
        bad.push("SR min alpha")
    }
    if !near(callback(SR_TRACE4), 75.0) || !near(callback(SR_TRACE4 + 4), 150.0) {
        bad.push("SR trace distance")
    }
    if !near(callback(GI_SCREEN_HYST), 0.995) || !near(callback(GI_SCREEN_WEIGHT), 8.0) {
        bad.push("screen probes")
    }
    if !near(callback(GI_HYST1), 0.995)
        || !near(callback(GI_HYST2), 0.95)
        || !near(callback(GI_HYST3), 0.95)
    {
        bad.push("radiance cache")
    }
    if this_callback(GI_ITERS) != 1 || this_callback(GI_BATCH) != 8 {
        bad.push("radiance cache rate")
    }
    if !near(callback(LS_BLEND), 1.0)
        || !near(callback(LS_BASE1), 0.25)
        || !near(callback(LS_BASE2), 0.75)
    {
        bad.push("local shadows")
    }
    bad
}

unsafe fn q3_mismatches(base: usize) -> Vec<&'static str> {
    let mut bad = Vec::new();
    let callback = |image_offset| unsafe { read::<i32>(base, image_offset) };
    let factor = unsafe { read::<f32>(base, Q3_PROBE_SCALE) };
    if callback(Q3_PROBE_SPACING) != 8
        || callback(Q3_PROBE_MULT) != 1
        || !factor.is_finite()
        || (factor - 4.0).abs() > 1e-4
    {
        bad.push("Q3 screen probes");
    }
    if Q3_CAPS.iter().any(|&q3_cap| callback(q3_cap) != 16) {
        bad.push("Q3 reflection passes");
    }
    if callback(PROBE_CLAMP) != 32 {
        bad.push("probe spacing clamp");
    }
    bad
}

unsafe fn guard_q3(base: usize) -> u32 {
    let mut n = 0;
    unsafe {
        for (rvas, safe) in [
            (&Q3_ROUGH[..], SAFE_ROUGH),
            (&Q3_REMAP[..], SAFE_REMAP),
            (&LIVE_ROUGH[..], SAFE_ROUGH),
            (&LIVE_REMAP[..], SAFE_REMAP),
        ] {
            for &image_offset in rvas {
                if degenerate(read(base, image_offset)) {
                    write(base, image_offset, safe);
                    n += 1;
                }
            }
        }
    }
    n
}

unsafe fn sync_upscale(base: usize) {
    if rrtitle::armed() {
        rrhit::set_full_res_reflections(true);
        return;
    }
    if UPSCALE_OK.load(Relaxed) {
        unsafe {
            let tier: i32 = read(base, GI_TIER);
            let full_resource = tier == 3 && q3_ready();
            write(base, SR_UPSCALE, u8::from(!full_resource));
            rrhit::set_full_res_reflections(full_resource);
        }
    }
}

#[repr(C)]
pub(crate) struct SpatialCells {
    pub(crate) lock: AtomicU8,
    pub(crate) fresh: AtomicI32,
    pub(crate) resets: AtomicU32,
    #[cfg(test)]
    pub(crate) taken: AtomicU32,
}

impl SpatialCells {
    pub(crate) const fn new() -> Self {
        SpatialCells {
            lock: AtomicU8::new(0),
            fresh: AtomicI32::new(0),
            resets: AtomicU32::new(0),
            #[cfg(test)]
            taken: AtomicU32::new(0),
        }
    }

    fn locked<R>(&self, callback: impl FnOnce() -> R) -> R {
        #[cfg(test)]
        self.taken.fetch_add(1, Relaxed);
        while self.lock.swap(1, Acquire) != 0 {
            hint::spin_loop();
        }
        let f_result = callback();
        self.lock.store(0, Release);
        f_result
    }
}

pub(crate) static SPATIAL: SpatialCells = SpatialCells::new();

pub(crate) unsafe fn title_switches_armed(cells: &SpatialCells, base: usize) {
    cells
        .fresh
        .store(unsafe { read(base, SR_SPATIAL) }, Relaxed);
}

pub(crate) unsafe fn title_decision(
    cells: &SpatialCells,
    base: usize,
    flag: &AtomicU8,
    requested: bool,
) {
    cells.locked(|| {
        let was_asked = flag.swap(u8::from(requested), SeqCst) != 0;
        if requested || was_asked {
            unsafe {
                write(
                    base,
                    SR_SPATIAL,
                    if requested {
                        0
                    } else {
                        cells.fresh.load(Relaxed)
                    },
                )
            };
        }
    })
}

pub(crate) fn spatial_stub(base: usize, cells: &SpatialCells, requested: usize) -> Vec<u8> {
    let imm = |code: &mut Vec<u8>, raw_bytes: [u8; 2], number: usize| {
        code.extend(raw_bytes);
        code.extend((number as u64).to_le_bytes());
    };
    let mut code = vec![0x9c, 0x50, 0x52];
    imm(&mut code, [0x48, 0xba], cells.lock.as_ptr() as usize);
    code.extend([
        0xb0, 0x01, 0x86, 0x02, 0x84, 0xc0, 0x74, 0x04, 0xf3, 0x90, 0xeb, 0xf4,
    ]);
    imm(&mut code, [0x48, 0xb8], cells.fresh.as_ptr() as usize);
    code.extend([0x89, 0x08]);
    imm(&mut code, [0x48, 0xb8], cells.resets.as_ptr() as usize);
    code.extend([0xff, 0x00]);
    imm(&mut code, [0x48, 0xb8], requested);
    code.extend([0x80, 0x38, 0x00]);
    imm(&mut code, [0x48, 0xb8], base + SR_SPATIAL);
    code.extend([
        0x75, 0x09, 0x89, 0x08, 0xc6, 0x02, 0x00, 0x5a, 0x58, 0x9d, 0xc3,
    ]);
    code.extend([
        0xc7, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc6, 0x02, 0x00, 0x5a, 0x58, 0x9d, 0x31, 0xc9, 0xc3,
    ]);
    code
}

/// Opt-in override (`VELO_RT_PROBE_ATLAS_32=1`) for raising the radiance cache
/// probe atlas from stock 16 to 32. Off by default because 32 breaks interior
/// mirror reflections (render phase 43 neon pink/blue blowout).
fn parse_probe_atlas_32(contents: Option<&str>) -> bool {
    contents.map(str::trim).is_some_and(|value| {
        value == "1" || value.eq_ignore_ascii_case("on") || value.eq_ignore_ascii_case("true")
    })
}

fn probe_atlas_32_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_probe_atlas_32(env::var("VELO_RT_PROBE_ATLAS_32").ok().as_deref()))
}

/// Patches the Q2+ experimental RT row (`Q2 + 0x40` SSR steps -> 32; leaves `Q2 + 0xF0`
/// radiance probe atlas at stock 16 unless `atlas_32` is explicitly opted in).
unsafe fn apply_q2_plus_row(q2_row: *mut u8, atlas_32: bool) {
    unsafe {
        q2_row.add(0x40).cast::<i32>().write_unaligned(32i32);
        if atlas_32 {
            q2_row.add(0xF0).cast::<i32>().write_unaligned(32i32);
        }
    }
}

/// Clamps Q3 radiance probe atlas (`Q3 + 0xF0`, natively 32) back to stock 16 unless
/// `atlas_32` is explicitly opted in so interior mirror reflections never blow out neon.
unsafe fn apply_q3_probe_atlas(q3_row: *mut u8, atlas_32: bool) {
    if !atlas_32 {
        unsafe { q3_row.add(0xF0).cast::<i32>().write_unaligned(16i32) };
    }
}

unsafe fn write_q3_row(base: usize, reset_clamp: bool) {
    let (spacing, mult, factor) = q3_probes();
    let (limit, passes) = if denoise_active_now() { (2, 2) } else { (1, 0) };
    unsafe {
        write(base, Q3_PROBE_SPACING, spacing);
        write(base, Q3_PROBE_MULT, mult);
        write(base, Q3_PROBE_SCALE, factor);
        write(base, Q3_CAPS[0], limit);
        write(base, Q3_CAPS[1], limit);
        write(base, Q3_CAPS[2], passes);
        apply_q3_probe_atlas((base + Q3) as *mut u8, probe_atlas_32_enabled());
        if reset_clamp {
            write(base, PROBE_CLAMP, spacing.max(8));
        }
    }
}

unsafe extern "C" fn on_sr_reset(_regs: *mut Regs) {
    if rrtitle::armed() {
        return unsafe { on_sr_reset_armed(BASE.load(Relaxed)) };
    }
    let base = BASE.load(Relaxed);
    unsafe {
        guard_q3(base);
        if q3_ready() {
            write_q3_row(base, true);
        }
        sync_upscale(base);
    }
}

unsafe fn on_sr_reset_armed(base: usize) {
    unsafe {
        guard_q3(base);
        if q3_ready() {
            write_q3_row(base, true);
        }
        rrtitle::on_reset(base);
        sync_upscale(base);
    }
}

unsafe extern "C" fn on_sr_frame_update(_regs: *mut Regs) {
    let base = BASE.load(Relaxed);
    if base != 0 {
        unsafe { sync_upscale(base) };
    }
}

unsafe extern "C" fn on_sr_destroy(_regs: *mut Regs) {
    let base = BASE.load(Relaxed);
    let mut cleared = 0;
    unsafe {
        for (left, right) in [(TILE_BUF_A, TILE_BUF_B), (TILE_VIEW_A, TILE_VIEW_B)] {
            for index in 0..3 {
                let x: u64 = read(base, left + index * 8);
                if x != 0 && x == read::<u64>(base, right + index * 8) {
                    at::<u64>(base, left + index * 8).write_volatile(0);
                    cleared += 1;
                }
            }
        }
    }
    if cleared > 0 && DOUBLE_FREES.fetch_add(1, Relaxed) < 4 {
        tracing::info!(
            cleared,
            "RT Ultra: cleared aliased reflection tile pointers before SR_DESTROY to prevent double-free"
        );
    }
}

/// Installs always-on Q3 guards, SR_RESET/SR_DESTROY hooks, and optional Experimental RT / live preset.
pub fn install(base: usize) -> bool {
    BASE.store(base, Relaxed);
    let guarded = unsafe { guard_q3(base) };
    let upscale = unsafe { read::<u8>(base, SR_UPSCALE) };
    UPSCALE_OK.store(upscale == 1, Relaxed);
    if upscale != 1 {
        tracing::warn!(
            upscale,
            "RT Ultra: SR_UPSCALE is not retail 1; leaving upscale switch alone"
        );
    }
    let reset = unsafe { callhook::hook_entry(base + SR_RESET, &SR_RESET_ENTRY, on_sr_reset) };
    let destroy =
        unsafe { callhook::hook_entry(base + SR_DESTROY, &SR_DESTROY_ENTRY, on_sr_destroy) };
    let frame_update = unsafe {
        callhook::hook_entry(
            base + SR_FRAME_UPDATE,
            &SR_FRAME_UPDATE_ENTRY,
            on_sr_frame_update,
        )
    };
    if let Err(e) = &frame_update {
        tracing::warn!(
            "RT Ultra: sr_frame_update hook not placed ({e}); SR_UPSCALE is kept per-frame by the settings thread only"
        );
    }
    if let Err(e) = &reset {
        tracing::warn!("RT Ultra: SR_RESET hook not placed ({e}); guards apply per-frame only");
    }
    if let Err(e) = &destroy {
        tracing::warn!("RT Ultra: SR_DESTROY hook not placed ({e}); GI Ultra stays held at High");
    }
    install_tuning(base, guarded, reset.is_ok() && destroy.is_ok());
    reset.is_ok()
}

fn install_q3(base: usize, hooks_in: bool) {
    if !hooks_in || !UPSCALE_OK.load(Relaxed) {
        tracing::warn!(
            "RT Ultra: Q3 requires the reset and destroy hooks and a verified SR_UPSCALE switch"
        );
        return;
    }
    let mismatch = unsafe { q3_mismatches(base) };
    if !mismatch.is_empty() {
        tracing::warn!(
            "RT Ultra: Q3 safety clamps skipped because stock values differ ({})",
            mismatch.join(", ")
        );
        return;
    }
    unsafe { write_q3_row(base, true) };
    Q3_READY.store(true, Release);
    unsafe { sync_upscale(base) };
    tracing::info!(
        probes = q3_probes().0,
        "RT Ultra: full-res Q3 safety clamps installed"
    );
}

fn install_tuning(base: usize, guarded: u32, hooks_in: bool) {
    let m = mode();
    let explicit_set = explicit_mode_configured();
    let q2plus = experimental_asked();
    if q2plus || settings::gi_ultra_requested() {
        install_q3(base, hooks_in);
    }
    if m == 0 && (explicit_set || rr_denoiser() == RrDenoiser::Stock) && !q2plus {
        tracing::info!(
            guarded,
            "RT Ultra: always-on Q3 guards active; experimental RT and live denoiser preset off"
        );
        return;
    }
    let bad = unsafe { stock_mismatches(base) };
    if !bad.is_empty() {
        tracing::warn!(
            "RT Ultra: stock globals mismatch ({}); leaving tuning off",
            bad.join(", ")
        );
        return;
    }
    let _ = STOCK_GLOBALS.set(unsafe { read_stock_globals(base) });
    STOCK_OK.store(true, Relaxed);
    if m == 0 && !q2plus {
        tracing::info!(
            guarded,
            rr_denoiser = ?rr_denoiser(),
            "RT Ultra: always-on Q3 guards active; VELO_RR_DENOISER override armed for DLSS Ray Reconstruction"
        );
        return;
    }
    if q2plus {
        let atlas_32 = probe_atlas_32_enabled();
        unsafe { apply_q2_plus_row((base + Q2) as *mut u8, atlas_32) };
        EXPERIMENTAL.store(true, Relaxed);
        let (spacing, ..) = q3_probes();
        tracing::info!(
            guarded,
            full_res_q3 = q3_ready(),
            q3_probes = spacing,
            probe_atlas = if atlas_32 { 32 } else { 16 },
            "RT Ultra: experimental RT enabled (Q2+ 32 SSR steps, probe atlas at {} + full-res Q3)",
            if atlas_32 { "32 (opt-in)" } else { "stock 16" }
        );
    }
    if m != 0 {
        TUNING.store(true, Relaxed);
        tracing::info!(
            preset = NAMES[m as usize],
            "RT Ultra: live denoiser preset enabled (VELO_RT_ULTRA)"
        );
    }
}

fn tune_for_mode(number: u32) -> (u32, Tune) {
    match number {
        2 => (2, MAX),
        3 => (3, RAW),
        _ => (1, CRISP),
    }
}

/// Resolves the active per-frame denoiser preset:
/// - Explicit `VELO_RT_ULTRA` (`crisp`/`max`/`raw`/`rr`/`auto`, or explicit `stock`/`keep`) always wins.
fn effective_tune(
    explicit_mode: u32,
    explicit_set: bool,
    rr_denoiser: RrDenoiser,
    rr_active: bool,
) -> Option<(u32, Tune)> {
    if explicit_mode != 0 {
        return Some(tune_for_mode(explicit_mode));
    }
    if explicit_set || !rr_active {
        return None;
    }
    match rr_denoiser {
        RrDenoiser::Stock => None,
        RrDenoiser::Light => Some((4, RR_LIGHT)),
        RrDenoiser::Raw => Some((3, RAW)),
    }
}

fn denoise_active_now() -> bool {
    if rrtitle::armed() {
        return rrtitle::asked() || denoise_tuned();
    }
    denoise_tuned()
}

fn denoise_tuned() -> bool {
    effective_tune(
        mode(),
        explicit_mode_configured(),
        rr_denoiser(),
        dlss::rr_denoising(),
    )
    .is_none_or(|(_, t)| t.denoise)
}

unsafe fn read_stock_globals(base: usize) -> StockGlobals {
    unsafe {
        StockGlobals {
            denoise: read(base, SR_DENOISE),
            spatial: read(base, SR_SPATIAL),
            cap1: read(base, SR_CAP1),
            cap2: read(base, SR_CAP2),
            ramp: read(base, SR_RAMP),
            min_blend: read(base, SR_MIN_BLEND),
            min_alpha2: read(base, SR_MIN_ALPHA2),
            trace4: read(base, SR_TRACE4),
            screen_hyst: read(base, GI_SCREEN_HYST),
            screen_weight: read(base, GI_SCREEN_WEIGHT),
            hyst: [
                read(base, GI_HYST1),
                read(base, GI_HYST2),
                read(base, GI_HYST3),
            ],
            iters: read(base, GI_ITERS),
            batch: read(base, GI_BATCH),
            ls: [
                read(base, LS_BLEND),
                read(base, LS_BASE1),
                read(base, LS_BASE2),
            ],
        }
    }
}

unsafe fn apply_tune(base: usize, tune: Tune) {
    if rrtitle::armed() {
        return unsafe { apply_tune_armed(base, tune, rrtitle::asked) };
    }
    unsafe {
        tune_reflections(base, tune, |v| write(base, SR_SPATIAL, v));
        tune_gi(base, tune);
    }
}

unsafe fn apply_tune_armed(base: usize, tune: Tune, requested: impl FnOnce() -> bool) {
    SPATIAL.locked(|| {
        if !requested() {
            unsafe { tune_reflections(base, tune, |v| write(base, SR_SPATIAL, v)) };
        }
    });
    unsafe { tune_gi(base, tune) };
}

unsafe fn tune_reflections(base: usize, tune: Tune, spatial: impl FnOnce(i32)) {
    unsafe {
        write(base, SR_DENOISE, u8::from(tune.denoise));
        spatial(if tune.denoise { tune.spatial } else { 0 });
        write(base, SR_CAP1, tune.cap);
        write(base, SR_CAP2, tune.cap);
        write(base, SR_RAMP, tune.ramp);
        write(base, SR_MIN_BLEND, tune.min_blend);
        let alpha = STOCK_MIN_ALPHA2.map(|stock_minimum_alpha2| {
            (stock_minimum_alpha2 * tune.min_alpha_scale).clamp(0.005, 0.5)
        });
        write(base, SR_MIN_ALPHA2, alpha);
        write(
            base,
            SR_TRACE4,
            STOCK_TRACE4.map(|stock_trace4| (stock_trace4 * tune.trace_scale).clamp(50.0, 600.0)),
        );
    }
}

unsafe fn tune_gi(base: usize, tune: Tune) {
    unsafe {
        write(base, GI_SCREEN_HYST, tune.screen_hyst);
        write(base, GI_SCREEN_WEIGHT, tune.screen_weight);
        write(base, GI_HYST1, tune.hyst[0]);
        write(base, GI_HYST2, tune.hyst[1]);
        write(base, GI_HYST3, tune.hyst[2]);
        write(base, GI_ITERS, tune.iters);
        write(base, GI_BATCH, tune.batch);
        write(base, LS_BLEND, tune.ls[0]);
        write(base, LS_BASE1, tune.ls[1]);
        write(base, LS_BASE2, tune.ls[2]);
    }
}

unsafe fn restore_stock_globals(base: usize, stock_globals: &StockGlobals) {
    if rrtitle::armed() {
        return unsafe { restore_stock_armed(base, stock_globals, rrtitle::asked) };
    }
    unsafe {
        restore_reflections(base, stock_globals, |v| write(base, SR_SPATIAL, v));
        restore_gi(base, stock_globals);
    }
}

unsafe fn restore_stock_armed(
    base: usize,
    stock_globals: &StockGlobals,
    requested: impl FnOnce() -> bool,
) {
    SPATIAL.locked(|| {
        let retained = requested();
        unsafe {
            restore_reflections(base, stock_globals, |v| {
                if !retained {
                    write(base, SR_SPATIAL, v);
                }
            })
        };
    });
    unsafe { restore_gi(base, stock_globals) };
}

unsafe fn restore_reflections(
    base: usize,
    stock_globals: &StockGlobals,
    spatial: impl FnOnce(i32),
) {
    unsafe {
        write(base, SR_DENOISE, stock_globals.denoise);
        spatial(stock_globals.spatial);
        write(base, SR_CAP1, stock_globals.cap1);
        write(base, SR_CAP2, stock_globals.cap2);
        write(base, SR_RAMP, stock_globals.ramp);
        write(base, SR_MIN_BLEND, stock_globals.min_blend);
        write(base, SR_MIN_ALPHA2, stock_globals.min_alpha2);
        write(base, SR_TRACE4, stock_globals.trace4);
    }
}

unsafe fn restore_gi(base: usize, stock_globals: &StockGlobals) {
    unsafe {
        write(base, GI_SCREEN_HYST, stock_globals.screen_hyst);
        write(base, GI_SCREEN_WEIGHT, stock_globals.screen_weight);
        write(base, GI_HYST1, stock_globals.hyst[0]);
        write(base, GI_HYST2, stock_globals.hyst[1]);
        write(base, GI_HYST3, stock_globals.hyst[2]);
        write(base, GI_ITERS, stock_globals.iters);
        write(base, GI_BATCH, stock_globals.batch);
        write(base, LS_BLEND, stock_globals.ls[0]);
        write(base, LS_BASE1, stock_globals.ls[1]);
        write(base, LS_BASE2, stock_globals.ls[2]);
    }
}

#[cfg(test)]
pub(crate) mod live_tune {
    use super::*;
    use std::ptr;

    const REFLECTION: [(usize, usize); 7] = [
        (SR_DENOISE, 1),
        (SR_CAP1, 4),
        (SR_CAP2, 4),
        (SR_RAMP, 4),
        (SR_MIN_BLEND, 4),
        (SR_MIN_ALPHA2, 8),
        (SR_TRACE4, 16),
    ];

    pub(crate) struct Stock(StockGlobals);

    pub(crate) unsafe fn stock(base: usize) -> Stock {
        Stock(unsafe { read_stock_globals(base) })
    }

    pub(crate) unsafe fn tune(base: usize) {
        unsafe { apply_tune(base, CRISP) }
    }

    pub(crate) unsafe fn restore(base: usize, stock: &Stock) {
        unsafe { restore_stock_globals(base, &stock.0) }
    }

    pub(crate) fn reflection(base: usize) -> Vec<u8> {
        REFLECTION
            .iter()
            .flat_map(|&(image_offset, length)| {
                (0..length).map(move |index| unsafe {
                    ((base + image_offset + index) as *const u8).read_volatile()
                })
            })
            .collect()
    }

    pub(crate) fn seed_reflection(base: usize) {
        for (index, &(image_offset, length)) in REFLECTION.iter().enumerate() {
            unsafe {
                ptr::write_bytes(
                    (base + image_offset) as *mut u8,
                    0x11 * (index as u8 + 1),
                    length,
                )
            };
        }
    }
}

/// Per-frame RT guard and live denoiser update (invoked from `settings::asking` or fallback thread).
pub fn frame() {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    unsafe {
        let n = guard_q3(base);
        if n > 0 && LIVE_FIXES.fetch_add(1, Relaxed) < 4 {
            tracing::info!(
                n,
                "RT Ultra: patched degenerate ultra reflection vector to finite range"
            );
        }
        sync_upscale(base);
    }
    if !TUNING.load(Relaxed) && !STOCK_OK.load(Relaxed) {
        return;
    }
    match effective_tune(
        mode(),
        explicit_mode_configured(),
        rr_denoiser(),
        dlss::rr_denoising(),
    ) {
        Some((which, t)) => {
            unsafe { apply_tune(base, t) };
            if WROTE.swap(which, Relaxed) != which {
                if q3_ready() {
                    unsafe { write_q3_row(base, false) };
                }
                tracing::info!(
                    preset = [
                        "",
                        "crisp",
                        "max",
                        "raw (reflection denoisers off)",
                        "rr light (stock GI, short reflection history)",
                    ][which as usize],
                    auto_rr = (mode() == 0),
                    "RT Ultra: live denoiser preset applied"
                );
            }
        }
        None => {
            if WROTE.swap(0, Relaxed) != 0 {
                if let Some(stock) = STOCK_GLOBALS.get() {
                    unsafe { restore_stock_globals(base, stock) };
                }
                if q3_ready() {
                    unsafe { write_q3_row(base, false) };
                }
                tracing::info!(
                    "RT Ultra: restored stock reflection denoiser while DLSS Ray Reconstruction is not denoising"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_presets_keep_the_values_in_range() {
        for item in [CRISP, MAX, RAW] {
            assert!(item.ramp >= 1.0 && item.min_blend <= 0.5 && item.trace_scale <= 3.0);
            assert!(
                item.hyst
                    .iter()
                    .all(|this_hyst| (0.5..1.0).contains(this_hyst))
            );
        }
        assert!(!RAW.denoise && RAW.spatial == 0);
        assert_eq!(CRISP.spatial, 2);
        assert_eq!(CRISP.trace_scale, 1.5);
        assert_eq!(CRISP.screen_hyst, 0.94);
    }

    #[test]
    fn the_safe_vectors_are_finite_and_the_stock_one_is_not() {
        assert!(degenerate([1.0; 4]));
        for item in [SAFE_ROUGH, SAFE_REMAP] {
            assert!(!degenerate(item));
            assert!((1.0 / (item[1] - item[0])).is_finite());
        }
    }

    #[test]
    fn writes_only_what_differs_and_reads_back() {
        let mut memory = vec![0u128; 4];
        let base = memory.as_mut_ptr() as usize;
        unsafe {
            write(base, 16, [1.0f32; 4]);
            assert_eq!(read::<[f32; 4]>(base, 16), [1.0; 4]);
            write(base, 16, SAFE_ROUGH);
            assert_eq!(read::<[f32; 4]>(base, 16), SAFE_ROUGH);
        }
    }

    #[test]
    fn mode_selection_defaults_off_and_supports_all_modes() {
        assert_eq!(parse_mode(None), 0);
        assert_eq!(parse_mode(Some("")), 0);
        assert_eq!(parse_mode(Some("off")), 0);
        assert_eq!(parse_mode(Some("0")), 0);
        assert_eq!(parse_mode(Some("unknown")), 0);
        assert_eq!(parse_mode(Some("auto")), 4);
        assert_eq!(tune_for_mode(4), (1, CRISP));
        assert_eq!(parse_mode(Some("crisp")), 1);
        assert_eq!(parse_mode(Some("max")), 2);
        assert_eq!(tune_for_mode(2), (2, MAX));
        assert_eq!(parse_mode(Some("raw")), 3);
        assert_eq!(parse_mode(Some("rr")), 3);
        assert_eq!(tune_for_mode(3), (3, RAW));
    }

    #[test]
    fn ultra_gi_opt_in_installs_q3_safety_clamps_without_experimental_rt() {
        const CHILD: &str = "VELO_TEST_ULTRA_GI_GUARDS";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, "1")
                .env("VELO_RT_GI_ULTRA", "1")
                .env_remove("VELO_RT_EXPERIMENTAL")
                .env("VELO_RT_ULTRA", "off")
                .env("VELO_RR_DENOISER", "stock")
                .env("VELO_RT_Q3_PROBES", "16")
                .env_remove("VELO_RT_PROBE_ATLAS_32")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }

        let mock = crate::rrtitle::title_guard::Guarded::new(0x0880_0000);
        let base = mock.base;
        unsafe {
            write(base, Q2 + 0x40, 24i32);
            write(base, Q3_PROBE_SPACING, 8i32);
            write(base, Q3_PROBE_MULT, 1i32);
            write(base, Q3_PROBE_SCALE, f32::NAN);
            for limit in Q3_CAPS {
                write(base, limit, 16i32);
            }
            write(base, PROBE_CLAMP, 32i32);
            write(base, Q3 + 0xF0, 32i32);
            write(base, Q3_ROUGH[0], [1.0f32; 4]);
            write(base, LIVE_REMAP[0], [f32::NAN, 1.0, 1.0, 1.0]);
            write(base, GI_TIER, 3i32);
            write(base, SR_UPSCALE, 1u8);
        }
        UPSCALE_OK.store(true, Relaxed);
        let guarded = unsafe { guard_q3(base) };
        assert_eq!(guarded, 2);

        install_tuning(base, guarded, true);
        assert!(
            !q3_ready(),
            "a nonfinite stock probe scale fails the Q3 identity check"
        );
        unsafe { write(base, Q3_PROBE_SCALE, 4.0f32) };
        install_tuning(base, guarded, false);
        assert!(!q3_ready(), "missing hooks hold Q3 off");
        assert_eq!(unsafe { read::<u8>(base, SR_UPSCALE) }, 1);

        install_tuning(base, guarded, true);
        assert!(q3_ready());
        assert!(!experimental());
        assert_eq!(unsafe { read::<i32>(base, Q2 + 0x40) }, 24);
        assert_eq!(unsafe { read::<i32>(base, Q3_PROBE_SPACING) }, 16);
        assert_eq!(unsafe { read::<i32>(base, Q3_PROBE_MULT) }, 2);
        assert_eq!(unsafe { read::<f32>(base, Q3_PROBE_SCALE) }, 2.0);
        assert_eq!(
            Q3_CAPS.map(|image_offset| unsafe { read::<i32>(base, image_offset) }),
            [2, 2, 2]
        );
        assert_eq!(unsafe { read::<i32>(base, PROBE_CLAMP) }, 16);
        assert_eq!(unsafe { read::<i32>(base, Q3 + 0xF0) }, 16);
        assert_eq!(unsafe { read::<[f32; 4]>(base, Q3_ROUGH[0]) }, SAFE_ROUGH);
        assert_eq!(unsafe { read::<[f32; 4]>(base, LIVE_REMAP[0]) }, SAFE_REMAP);
        assert_eq!(unsafe { read::<u8>(base, SR_UPSCALE) }, 0);
    }

    #[test]
    fn experimental_rt_defaults_off_unless_explicitly_opted_in() {
        let gb = 1024u64 * 1024 * 1024;
        for off in [
            None,
            Some(""),
            Some("default"),
            Some("auto"),
            Some("off"),
            Some("0"),
            Some("false"),
            Some("typo"),
        ] {
            assert!(!experimental_for(off, Some((NVIDIA_VENDOR_ID, 32 * gb))));
            assert!(!experimental_for(off, Some((NVIDIA_VENDOR_ID, 16 * gb))));
            assert!(!experimental_for(off, Some((NVIDIA_VENDOR_ID, 12 * gb))));
            assert!(!experimental_for(off, Some((NVIDIA_VENDOR_ID, 8 * gb))));
            assert!(!experimental_for(off, Some((0x1002, 24 * gb))));
            assert!(!experimental_for(off, None));
        }
        assert!(experimental_for(
            Some("on"),
            Some((NVIDIA_VENDOR_ID, 32 * gb))
        ));
        assert!(experimental_for(
            Some("on"),
            Some((NVIDIA_VENDOR_ID, 8 * gb))
        ));
        assert!(experimental_for(Some("1"), Some((0x1002, 8 * gb))));
        assert!(experimental_for(Some("true"), None));
        assert!(experimental_for(
            Some(" ON "),
            Some((NVIDIA_VENDOR_ID, 16 * gb))
        ));
    }

    #[test]
    fn probe_atlas_32_defaults_off_to_protect_interior_mirrors() {
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("false"),
            Some("16"),
        ] {
            assert!(!parse_probe_atlas_32(off), "{off:?}");
        }
        for enabled in [Some("1"), Some("on"), Some("ON"), Some("true"), Some(" 1 ")] {
            assert!(parse_probe_atlas_32(enabled), "{enabled:?}");
        }
    }

    #[test]
    fn experimental_q2_and_q3_keep_probe_atlas_16_by_default_and_preserve_32_ssr_steps() {
        const ROW_STRIDE: usize = Q3 - Q2;
        assert_eq!(ROW_STRIDE, 0x100);

        let mut table = [0u8; ROW_STRIDE * 2];
        let mut_pointer = table.as_mut_ptr();
        let q3 = unsafe { mut_pointer.add(ROW_STRIDE) };
        let read_i32 = |pointer: *const u8, off: usize| unsafe {
            pointer.add(off).cast::<i32>().read_unaligned()
        };
        let write_i32 = |pointer: *mut u8, off: usize, number: i32| unsafe {
            pointer.add(off).cast::<i32>().write_unaligned(number)
        };

        // Stock console table values: Q2 has 16 SSR steps and probe atlas 16; Q3 natively has probe atlas 32.
        write_i32(mut_pointer, 0x40, 16);
        write_i32(mut_pointer, 0xF0, 16);
        write_i32(q3, 0xF0, 32);

        // Default (`atlas_32 = false`): Q2+ raises SSR steps to 32, leaves Q2 probe atlas at 16,
        // and clamps Q3 probe atlas back to 16 so interior mirrors never blow out neon.
        unsafe {
            apply_q2_plus_row(mut_pointer, false);
            apply_q3_probe_atlas(q3, false);
        }
        assert_eq!(read_i32(mut_pointer, 0x40), 32);
        assert_eq!(read_i32(mut_pointer, 0xF0), 16);
        assert_eq!(read_i32(q3, 0xF0), 16);

        // Opt-in (`VELO_RT_PROBE_ATLAS_32=1` -> `atlas_32 = true`): both rows allow 32.
        write_i32(q3, 0xF0, 32);
        unsafe {
            apply_q2_plus_row(mut_pointer, true);
            apply_q3_probe_atlas(q3, true);
        }
        assert_eq!(read_i32(mut_pointer, 0x40), 32);
        assert_eq!(read_i32(mut_pointer, 0xF0), 32);
        assert_eq!(read_i32(q3, 0xF0), 32);
    }

    #[test]
    fn rr_keeps_the_stock_reflection_denoiser_unless_an_rr_denoiser_or_preset_is_asked() {
        for unset_or_off in [
            None,
            Some(""),
            Some("   "),
            Some("off"),
            Some("OFF"),
            Some("0"),
            Some("false"),
        ] {
            let (m, set) = (parse_mode(unset_or_off), explicit_env_set(unset_or_off));
            assert!(!set, "{unset_or_off:?}");
            assert_eq!(effective_tune(m, set, RrDenoiser::Stock, false), None);
            assert_eq!(effective_tune(m, set, RrDenoiser::Stock, true), None);
            assert_eq!(effective_tune(m, set, RrDenoiser::Light, false), None);
            assert_eq!(
                effective_tune(m, set, RrDenoiser::Light, true),
                Some((4, RR_LIGHT))
            );
            assert_eq!(effective_tune(m, set, RrDenoiser::Raw, false), None);
            assert_eq!(
                effective_tune(m, set, RrDenoiser::Raw, true),
                Some((3, RAW))
            );
        }

        for keep_stock in [Some("stock"), Some("STOCK"), Some("keep")] {
            let (m, set) = (parse_mode(keep_stock), explicit_env_set(keep_stock));
            assert!(set, "{keep_stock:?}");
            assert_eq!(m, 0);
            for rr in [RrDenoiser::Stock, RrDenoiser::Light, RrDenoiser::Raw] {
                assert_eq!(
                    effective_tune(m, set, rr, true),
                    None,
                    "{keep_stock:?} {rr:?}"
                );
            }
        }

        let explicit =
            |contents: &str| (parse_mode(Some(contents)), explicit_env_set(Some(contents)));
        let (crisp, crisp_set) = explicit("crisp");
        let (maximum, maximum_set) = explicit("max");
        let (raw_value, raw_set) = explicit("raw");
        assert_eq!(
            effective_tune(crisp, crisp_set, RrDenoiser::Raw, true),
            Some((1, CRISP))
        );
        assert_eq!(
            effective_tune(maximum, maximum_set, RrDenoiser::Stock, false),
            Some((2, MAX))
        );
        assert_eq!(
            effective_tune(raw_value, raw_set, RrDenoiser::Stock, false),
            Some((3, RAW))
        );
    }

    #[test]
    fn an_asked_frame_skips_the_reflection_tune_and_a_stood_down_one_tunes_and_restores_them() {
        let _serial = crate::rrtitle::title_guard::serial();
        const LO: usize = 0x06B4_0000;
        let mut memory = vec![0u8; 0x2_0000];
        let base = (memory.as_mut_ptr() as usize).wrapping_sub(LO);
        let reflection = [
            SR_DENOISE,
            SR_SPATIAL,
            SR_CAP1,
            SR_CAP2,
            SR_RAMP,
            SR_MIN_BLEND,
            SR_MIN_ALPHA2,
            SR_TRACE4,
        ];
        let sentinel = |raw_bytes: &mut Vec<u8>| {
            for image_offset in reflection {
                raw_bytes[image_offset - LO..image_offset - LO + 4].copy_from_slice(&[0xab; 4]);
            }
        };
        let untouched = |raw_bytes: &Vec<u8>| {
            reflection.iter().all(|&image_offset| {
                raw_bytes[image_offset - LO..image_offset - LO + 4] == [0xab; 4]
            })
        };
        sentinel(&mut memory);
        unsafe { apply_tune_armed(base, RAW, || true) };
        assert!(untouched(&memory));
        assert_eq!(
            unsafe { read::<f32>(base, GI_SCREEN_HYST) },
            RAW.screen_hyst
        );
        let stock = unsafe { read_stock_globals(base) };
        unsafe { apply_tune_armed(base, RAW, || false) };
        assert!(!untouched(&memory));
        assert_eq!(unsafe { read::<u8>(base, SR_DENOISE) }, 0);
        unsafe {
            restore_stock_armed(
                base,
                &StockGlobals {
                    denoise: 7,
                    spatial: 7,
                    ..stock
                },
                || false,
            )
        };
        assert_eq!(
            unsafe { (read::<u8>(base, SR_DENOISE), read::<i32>(base, SR_SPATIAL)) },
            (7, 7)
        );
    }

    #[test]
    fn the_tune_and_the_restore_each_act_on_one_reading_of_the_decision_under_the_spatial_lock() {
        let _serial = crate::rrtitle::title_guard::serial();
        const LO: usize = 0x06B4_0000;
        let mut memory = vec![0u8; 0x2_0000];
        let base = (memory.as_mut_ptr() as usize).wrapping_sub(LO);
        let stock = StockGlobals {
            spatial: 9,
            ..unsafe { read_stock_globals(base) }
        };
        let reads = std::cell::Cell::new(0u32);
        let flipping = || {
            assert_eq!(SPATIAL.lock.load(Relaxed), 1, "read {}", reads.get());
            reads.set(reads.get() + 1);
            reads.get() % 2 == 0
        };
        let fields = || unsafe {
            (
                read::<u8>(base, SR_DENOISE),
                read::<i32>(base, SR_SPATIAL),
                read::<i32>(base, SR_CAP1),
            )
        };
        unsafe { apply_tune_armed(base, CRISP, &flipping) };
        assert_eq!((reads.get(), fields()), (1, (1, CRISP.spatial, CRISP.cap)));
        unsafe { restore_stock_armed(base, &stock, &flipping) };
        assert_eq!((reads.get(), fields().1), (2, CRISP.spatial));
        unsafe { restore_stock_armed(base, &stock, &flipping) };
        assert_eq!((reads.get(), fields().1), (3, 9));
        unsafe { apply_tune_armed(base, CRISP, &flipping) };
        assert_eq!((reads.get(), fields()), (4, (0, 9, 0)));
        assert_eq!(SPATIAL.lock.load(Relaxed), 0);
        drop(memory);
    }

    #[test]
    fn install_on_an_unset_boot_touches_nothing_on_the_raw_switch_page() {
        let _serial = crate::rrtitle::title_guard::serial();
        let mock = crate::rrtitle::title_guard::Guarded::new(0x0880_0000);
        let page = SR_SPATIAL & !0xfff;
        mock.guard(page, page + 0x1000);
        assert!(!install(mock.base));
        frame();
        unsafe { on_sr_reset(std::ptr::null_mut()) };
        BASE.store(0, Relaxed);
        UPSCALE_OK.store(false, Relaxed);
        assert_eq!(mock.hits(), 0);
        let _ = unsafe { read::<i32>(mock.base, SR_SPATIAL) };
        assert_eq!(mock.hits(), 1);
    }

    #[test]
    fn an_unset_boot_with_a_tune_live_takes_no_lock_publishes_nothing_and_runs_the_release_writes()
    {
        let _serial = crate::rrtitle::title_guard::serial();
        assert!(!crate::rrtitle::armed());
        let mock = crate::rrtitle::title_guard::Guarded::new(0x0880_0000);
        let base = mock.base;
        unsafe {
            write(base, SR_UPSCALE, 1u8);
            write(base, GI_TIER, 3i32);
            write(base, SR_SPATIAL, 4i32);
        }
        let current_state = crate::rrtitle::title_guard::raw_state();
        let claimed = SPATIAL.taken.load(Relaxed);
        assert!(!install(base));
        assert!(!q3_ready());
        unsafe { on_sr_reset(std::ptr::null_mut()) };
        assert_eq!(unsafe { read::<u8>(base, SR_UPSCALE) }, 1);
        frame();
        let stock = unsafe { read_stock_globals(base) };
        let _ = STOCK_GLOBALS.set(stock);
        TUNING.store(true, Relaxed);
        STOCK_OK.store(true, Relaxed);
        unsafe { apply_tune(base, RAW) };
        assert_eq!(unsafe { read::<i32>(base, SR_SPATIAL) }, 0);
        WROTE.store(3, Relaxed);
        frame();
        assert_eq!(
            (WROTE.load(Relaxed), unsafe {
                read::<i32>(base, SR_SPATIAL)
            }),
            (0, 4)
        );
        unsafe {
            apply_tune(base, RAW);
            restore_stock_globals(base, &stock);
            write(base, SR_UPSCALE, 1u8);
            sync_upscale(base);
        }
        assert_eq!(unsafe { read::<u8>(base, SR_UPSCALE) }, 1);
        BASE.store(0, Relaxed);
        TUNING.store(false, Relaxed);
        STOCK_OK.store(false, Relaxed);
        UPSCALE_OK.store(false, Relaxed);
        assert_eq!(SPATIAL.taken.load(Relaxed), claimed);
        assert_eq!(crate::rrtitle::title_guard::raw_state(), current_state);
    }

    #[test]
    fn an_armed_boot_leaves_the_upscale_switch_to_the_title() {
        let _serial = crate::rrtitle::title_guard::serial();
        let mock = crate::rrtitle::title_guard::Guarded::new(0x0880_0000);
        let base = mock.base;
        unsafe { write(base, SR_UPSCALE, 1u8) };
        UPSCALE_OK.store(true, Relaxed);
        let grids = &crate::rrtitle::BEER_SITES[3..6];
        for chosen_mode in [
            crate::rrtitle::TitleMode::Hooks,
            crate::rrtitle::TitleMode::Beer,
        ] {
            let armed = crate::rrtitle::title_guard::ArmedAs::new(chosen_mode);
            for tier in [0i32, 3] {
                for this_grid in grids {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            this_grid.expect.as_ptr(),
                            (base + this_grid.rva) as *mut u8,
                            this_grid.expect.len(),
                        )
                    };
                }
                velo_gpu::rrhit::set_full_res_reflections(false);
                unsafe {
                    write(base, GI_TIER, tier);
                    sync_upscale(base);
                    assert!(
                        velo_gpu::rrhit::full_res_reflections(),
                        "{chosen_mode:?} {tier}"
                    );
                    velo_gpu::rrhit::set_full_res_reflections(false);
                    on_sr_reset_armed(base);
                }
                assert_eq!(
                    unsafe { read::<u8>(base, SR_UPSCALE) },
                    1,
                    "{chosen_mode:?} {tier}"
                );
                assert!(
                    velo_gpu::rrhit::full_res_reflections(),
                    "{chosen_mode:?} {tier}: a reset publishes the full grid"
                );
                let full = crate::rrtitle::hooked_mode(chosen_mode);
                for this_grid in grids {
                    let current_time = unsafe {
                        std::slice::from_raw_parts(
                            (base + this_grid.rva) as *const u8,
                            this_grid.expect.len(),
                        )
                    };
                    assert_eq!(
                        current_time
                            .iter()
                            .all(|&this_current_time| this_current_time == 0),
                        full,
                        "{chosen_mode:?} {tier} {}",
                        this_grid.name
                    );
                }
            }
            drop(armed);
        }
        velo_gpu::rrhit::set_full_res_reflections(false);
        UPSCALE_OK.store(false, Relaxed);
    }

    #[test]
    fn the_frame_update_hook_puts_the_resolve_back_after_the_time_of_day_update_flips_it() {
        let _serial = crate::rrtitle::title_guard::serial();
        assert!(!crate::rrtitle::armed());
        let mock = crate::rrtitle::title_guard::Guarded::new(0x0880_0000);
        let base = mock.base;
        BASE.store(base, Relaxed);
        UPSCALE_OK.store(true, Relaxed);
        Q3_READY.store(true, Release);
        for (tier, expected) in [(3i32, 0u8), (2, 1), (0, 1)] {
            unsafe {
                write(base, GI_TIER, tier);
                write(base, SR_UPSCALE, 1u8);
                on_sr_frame_update(std::ptr::null_mut());
            }
            assert_eq!(
                unsafe { read::<u8>(base, SR_UPSCALE) },
                expected,
                "tier {tier}"
            );
        }
        unsafe {
            write(base, GI_TIER, 3i32);
            write(base, SR_UPSCALE, 1u8);
        }
        UPSCALE_OK.store(false, Relaxed);
        unsafe { on_sr_frame_update(std::ptr::null_mut()) };
        assert_eq!(unsafe { read::<u8>(base, SR_UPSCALE) }, 1);
        Q3_READY.store(false, Release);
        BASE.store(0, Relaxed);
        unsafe { on_sr_frame_update(std::ptr::null_mut()) };
        velo_gpu::rrhit::set_full_res_reflections(false);
    }

    #[test]
    fn the_frame_update_entry_is_three_whole_instructions_of_the_retail_build() {
        assert_eq!(SR_FRAME_UPDATE, 0x22_AEE0);
        assert_eq!(SR_FRAME_UPDATE_ENTRY, [0x56, 0x53, 0x48, 0x83, 0xEC, 0x28]);
        assert!(SR_FRAME_UPDATE_ENTRY.len() >= 5);
        assert_eq!(SR_FRAME_UPDATE_ENTRY[..2], [0x56, 0x53]);
        assert_eq!(SR_FRAME_UPDATE_ENTRY[2..], [0x48, 0x83, 0xEC, 0x28]);
    }

    #[test]
    fn the_frame_update_hook_is_refused_on_code_that_is_not_the_retail_entry() {
        let _serial = crate::rrtitle::title_guard::serial();
        let mock = crate::rrtitle::title_guard::Guarded::new(0x0880_0000);
        let rejected = unsafe {
            velo_loader::callhook::hook_entry(
                mock.base + SR_FRAME_UPDATE,
                &SR_FRAME_UPDATE_ENTRY,
                on_sr_frame_update,
            )
        };
        assert!(rejected.is_err());
    }

    #[test]
    fn rr_denoiser_defaults_to_stock_and_parses_light_and_raw() {
        for stock in [
            None,
            Some(""),
            Some("stock"),
            Some("off"),
            Some("1"),
            Some("bogus"),
        ] {
            assert_eq!(parse_rr_denoiser(stock), RrDenoiser::Stock, "{stock:?}");
        }
        assert_eq!(parse_rr_denoiser(Some(" Light ")), RrDenoiser::Light);
        assert_eq!(parse_rr_denoiser(Some("RAW")), RrDenoiser::Raw);
    }

    #[test]
    fn rr_light_keeps_the_reflection_resolve_running_over_stock_gi_and_local_shadows() {
        assert!(RR_LIGHT.denoise);
        assert!(RR_LIGHT.spatial > 0);
        assert_eq!((RR_LIGHT.screen_hyst, RR_LIGHT.screen_weight), (0.995, 8.0));
        assert_eq!(RR_LIGHT.hyst, [0.995, 0.95, 0.95]);
        assert_eq!(
            (RR_LIGHT.iters, RR_LIGHT.batch, RR_LIGHT.trace_scale),
            (1, 8, 1.0)
        );
        assert_eq!(RR_LIGHT.ls, STOCK_LS);
    }
}
