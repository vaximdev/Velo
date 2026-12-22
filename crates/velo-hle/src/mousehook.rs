//! Direct 1:1 mouse camera (`VELO_MOUSE_CAMERA=direct`, default on when MnK is
//! active), for build 1.0.2.1 (RVAs from the preferred base `0x140000000`). Set
//! `VELO_MOUSE_CAMERA=stick` (or `0`/`off`) to restore emulated right-stick
//! camera control (`gameinput::mouse`).
//!
//! Direct mouse camera hook (GPL-3.0-or-later): the look hook and the radial
//! wheel check.
//!
//! Hooks `look_pull` (`0x140e4e3d0`), the one consumer that fills the
//! `LookInputBlock` `(dHeading, dPitch)` radian deltas for both of the
//! title's look cameras. When it returns, the raw mouse motion since the last
//! call, times the sensitivity and the title's own zoom scale (`[block +
//! 0x30]`, `[block + 0x34]`), is added to the deltas `[block + 0x00]`
//! (heading) and `[block + 0x04]` (pitch): no stick, no dead zone, no
//! smoothing, no acceleration. While the weapon / radio wheel is open, or
//! the title has not asked for the camera lately (menus, the map), the mouse
//! goes to the right stick as before. Nothing is hooked unless the hook's
//! prologue matches that build's bytes.

use crate::firstperson;
use crate::modules::gameinput;
use crate::vehicle;
use crate::vehicle::Seat;
use std::array;
use std::cell::RefCell;
use std::env;
use std::mem;
use std::panic;
use std::process;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;
use velo_gpu::framewarp;
use velo_gpu::framewarp::Input;
use velo_gpu::framewarp::MouseAnchor;
use velo_gpu::qa_remote;
use velo_gpu::reflex;
use velo_gpu::slfg;

use velo_loader::callhook::{self, Regs};

use crate::modules::gameinput::mouse;

const PREFERRED: usize = 0x1_4000_0000;
const LOOK_PULL: usize = 0x00e4_e3d0;
const LOOK_PULL_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];

const ENGINE_TIME_MS: usize = 0x0abb_ef40;
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;
const UI_HUD_MGR: usize = 0x0999_abd8;
const HUD_STD_STATE_VFN: usize = 0x04df_8430;

const HUD_QUICK_SELECT: u32 = 0x2c79_0e9c; // joaat("hud_quick_select"): weapon / equipment / radio wheel
const HUD_PAUSE_MENU: u32 = 0x01c4_6ad2; // joaat("pause_menu")
const HUD_SHOP_MENU: u32 = 0x4ce0_2008; // joaat("shop_menu")

/// Radians per mouse count at `sensitivity = 1.0`.
const DEFAULT_CAMERA_SENS: f32 = 0.0015;
/// The camera counts as live while the title asked for it this recently (350 ms so a brief
/// streaming hitch does not discard accumulated mouse motion).
const LIVE_US: u64 = 350_000;
/// Fallback wall-clock window for two-camera blend sharing when `ENGINE_TIME_MS` is 0;
/// primary sharing keys on identical `ENGINE_TIME_MS` within `BLEND_MAX_US`.
const BLEND_US: u64 = 2_500;
const BLEND_MAX_US: u64 = 45_000;
/// Smooth hold duration (150 ms) for the controller "looked lately" fields (`+0x8c/+0x90/+0x94`)
/// so camera follow/auto-align springs do not snap `1.0 -> 0.0 -> 1.0` during slow mouse pans.
const LOOK_HOLD_US: u64 = 150_000;
/// Maximum age of the cached radial-wheel hint before falling back to a live HUD check.
const RADIAL_HINT_MAX_AGE_US: u64 = 50_000;
/// Cached UI / radial-wheel active state updated on the 8 ms poll so vehicle
/// driving overrides yield cleanly to radial-wheel healing and shop/refuel UI (#114).
static UI_OR_WHEEL_CACHED: AtomicBool = AtomicBool::new(false);
static LAST_UI_OR_WHEEL_US: AtomicU64 = AtomicU64::new(0);

/// Adaptive anti-judder mode (`VELO_MOUSE_SMOOTH=auto|off|0|<0.35..1.0>`):
/// exact-conservation residual carry that eliminates integer-count and frame-interval
/// judder during smooth pans while emitting 100% immediately on direction reversals and flicks.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SmoothMode {
    Off,
    Auto,
    Fixed(f32),
}

impl SmoothMode {
    fn parse(value: Option<&str>) -> Self {
        match value.map(|this_value| this_value.trim().to_ascii_lowercase()) {
            None => Self::Auto,
            Some(v) if v.is_empty() || v == "auto" || v == "on" || v == "1" => Self::Auto,
            Some(v) if matches!(v.as_str(), "0" | "off" | "false" | "no" | "raw") => Self::Off,
            Some(v) => v
                .parse::<f32>()
                .ok()
                .filter(|item| item.is_finite() && (0.35..=1.0).contains(item))
                .map(|item| {
                    if item >= 0.999 {
                        Self::Off
                    } else {
                        Self::Fixed(item)
                    }
                })
                .unwrap_or(Self::Auto),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Fixed(_) => "fixed",
        }
    }
}

/// Lossless residual anti-judder state: `sum(emitted) == sum(raw)` to floating-point precision.
#[derive(Default)]
struct MotionSmoother {
    rem_x: f32,
    rem_y: f32,
    prev_emit_x: f32,
    prev_emit_y: f32,
    last_motion_us: u64,
    hold_mag: f32,
}

impl MotionSmoother {
    fn clear(&mut self) {
        self.rem_x = 0.0;
        self.rem_y = 0.0;
        self.prev_emit_x = 0.0;
        self.prev_emit_y = 0.0;
        self.last_motion_us = 0;
        self.hold_mag = 0.0;
    }

    fn step_axis(
        chosen_mode: SmoothMode,
        raw_value: f32,
        rem: &mut f32,
        previous_emit: &mut f32,
        speed_cps: f32,
    ) -> f32 {
        let total = *rem + raw_value;
        if total == 0.0 {
            *rem = 0.0;
            *previous_emit = 0.0;
            return 0.0;
        }
        let alpha = match chosen_mode {
            SmoothMode::Off => 1.0,
            SmoothMode::Auto | SmoothMode::Fixed(_) => {
                // Instant zero-lag snap on direction reversal or sign flip.
                if (raw_value != 0.0 && *previous_emit != 0.0 && raw_value * *previous_emit < 0.0)
                    || (total * *previous_emit < 0.0)
                {
                    1.0
                } else if raw_value == 0.0 {
                    // Flush sub-count tail cleanly on stop so the camera stops dead-still.
                    if total.abs() < 0.35 { 1.0 } else { 0.85 }
                } else {
                    match chosen_mode {
                        SmoothMode::Fixed(fixed) => fixed,
                        SmoothMode::Auto => {
                            // Light 0.78 steady-pan anti-judder below 350 counts/s, ramping
                            // smoothly to 1.0 (0 ms lag) at >= 900 counts/s for instant flicks.
                            const LOW_CPS: f32 = 350.0;
                            const HIGH_CPS: f32 = 900.0;
                            const BASE_ALPHA: f32 = 0.78;
                            if speed_cps <= LOW_CPS {
                                BASE_ALPHA
                            } else if speed_cps >= HIGH_CPS {
                                1.0
                            } else {
                                let t = (speed_cps - LOW_CPS) / (HIGH_CPS - LOW_CPS);
                                BASE_ALPHA + t * (1.0 - BASE_ALPHA)
                            }
                        }
                        SmoothMode::Off => 1.0,
                    }
                }
            }
        };
        let emit = total * alpha;
        *rem = total - emit;
        if rem.abs() < 1e-4 {
            *rem = 0.0;
        }
        *previous_emit = emit;
        emit
    }

    fn filter(
        &mut self,
        chosen_mode: SmoothMode,
        raw_dx: i32,
        raw_dy: i32,
        dt_us: u64,
        now_us: u64,
    ) -> (f32, f32, f32) {
        let dt_s = (dt_us.clamp(1_000, 100_000) as f32) * 1e-6;
        let rx = raw_dx as f32;
        let ry = raw_dy as f32;
        let speed_cps = rx.hypot(ry) / dt_s;
        let ex = Self::step_axis(
            chosen_mode,
            rx,
            &mut self.rem_x,
            &mut self.prev_emit_x,
            speed_cps,
        );
        let ey = Self::step_axis(
            chosen_mode,
            ry,
            &mut self.rem_y,
            &mut self.prev_emit_y,
            speed_cps,
        );

        let mag = ex.hypot(ey);
        let hold = if mag > 0.01 {
            self.last_motion_us = now_us;
            let target = (mag / 6.0).clamp(0.12, 1.0);
            self.hold_mag = self.hold_mag.max(target);
            self.hold_mag
        } else if self.last_motion_us != 0 {
            let age = now_us.saturating_sub(self.last_motion_us);
            if age < LOOK_HOLD_US {
                let frac = 1.0 - (age as f32 / LOOK_HOLD_US as f32);
                self.hold_mag * frac
            } else {
                self.hold_mag = 0.0;
                0.0
            }
        } else {
            0.0
        };
        (ex, ey, hold)
    }
}

/// Engine-tick-locked camera latch + lossless anti-judder state.
#[derive(Default)]
struct CameraLatch {
    last_block: usize,
    last_us: u64,
    last_engine_ms: u32,
    last_ex: f32,
    last_ey: f32,
    last_hold: f32,
    smoother: MotionSmoother,
    taken: [i32; 2],
}

/// The image, once the look hook is in (0: not hooked).
static BASE: AtomicUsize = AtomicUsize::new(0);
static AFTER: AtomicUsize = AtomicUsize::new(0);
/// Cached radial-wheel flag refreshed on the 8 ms poll so `look_returned` avoids
/// walking the HUD table on the camera thread.
static RADIAL_WHEEL_CACHED: AtomicBool = AtomicBool::new(false);
static RADIAL_WHEEL_CACHED_US: AtomicU64 = AtomicU64::new(0);
/// Two `i32` mouse counters packed into one `AtomicU64` so `(dx, dy)` are
/// always accumulated and drained as an indivisible pair without diagonal tearing.
struct AtomicPair(AtomicU64);

impl AtomicPair {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    #[inline]
    fn pack(dx: i32, dy: i32) -> u64 {
        u64::from(dx as u32) | (u64::from(dy as u32) << 32)
    }

    #[inline]
    fn unpack(bit_pattern: u64) -> (i32, i32) {
        (bit_pattern as u32 as i32, (bit_pattern >> 32) as u32 as i32)
    }

    fn add(&self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        let mut current = self.0.load(Ordering::Relaxed);
        loop {
            let (cx, cy) = Self::unpack(current);
            let following = Self::pack(cx.wrapping_add(dx), cy.wrapping_add(dy));
            match self.0.compare_exchange_weak(
                current,
                following,
                Ordering::Release,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    fn take(&self) -> (i32, i32) {
        Self::unpack(self.0.swap(0, Ordering::AcqRel))
    }

    fn clear(&self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

/// Mouse counts not yet given to the camera (indivisible `(dx, dy)` pair).
static CAM_DELTA: AtomicPair = AtomicPair::new();

static WARP_BASE: AtomicUsize = AtomicUsize::new(0);
static CUM_MOUSE_COUNTS: AtomicPair = AtomicPair::new();
static MOUSE_EPOCH: AtomicU64 = AtomicU64::new(0);

struct RawSample {
    serial: AtomicU64,
    time: AtomicU64,
    counts: AtomicU64,
}

const RAW_HISTORY: usize = 256;
static RAW_MOUSE: [RawSample; RAW_HISTORY] = [const {
    RawSample {
        serial: AtomicU64::new(0),
        time: AtomicU64::new(0),
        counts: AtomicU64::new(0),
    }
}; RAW_HISTORY];
static RAW_SERIAL: AtomicU64 = AtomicU64::new(0);

fn remember_mouse() {
    // The dedicated sink and window-procedure fallback are mutually exclusive.
    let following = RAW_SERIAL.load(Ordering::Relaxed) + 1;
    let slot = &RAW_MOUSE[following as usize % RAW_HISTORY];
    slot.serial.store(0, Ordering::SeqCst);
    slot.time.store(now_us(), Ordering::SeqCst);
    slot.counts
        .store(CUM_MOUSE_COUNTS.0.load(Ordering::Relaxed), Ordering::SeqCst);
    slot.serial.store(following, Ordering::SeqCst);
    RAW_SERIAL.store(following, Ordering::Release);
}

fn raw_sample(serial: u64) -> Option<(u64, [i32; 2])> {
    if serial == 0 {
        return None;
    }
    let slot = &RAW_MOUSE[serial as usize % RAW_HISTORY];
    let earlier = slot.serial.load(Ordering::SeqCst);
    let time = slot.time.load(Ordering::SeqCst);
    let (x, y) = AtomicPair::unpack(slot.counts.load(Ordering::SeqCst));
    (earlier == serial && slot.serial.load(Ordering::SeqCst) == serial).then_some((time, [x, y]))
}

struct TickMouseAnchor {
    sequence: AtomicU64,
    time: AtomicU64,
    counts: AtomicU64,
    gains: AtomicU64,
    epoch: AtomicU64,
}

static TICK_ANCHOR: TickMouseAnchor = TickMouseAnchor {
    sequence: AtomicU64::new(0),
    time: AtomicU64::new(0),
    counts: AtomicU64::new(0),
    gains: AtomicU64::new(0),
    epoch: AtomicU64::new(0),
};

impl TickMouseAnchor {
    fn latch(&self, time: u64, [x, y]: [i32; 2], gains: [f32; 2]) {
        let sequence = self.sequence.load(Ordering::SeqCst);
        if sequence % 2 != 0
            || self
                .sequence
                .compare_exchange(sequence, sequence + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        {
            return;
        }
        self.counts.store(AtomicPair::pack(x, y), Ordering::SeqCst);
        self.gains.store(
            AtomicPair::pack(gains[0].to_bits() as i32, gains[1].to_bits() as i32),
            Ordering::SeqCst,
        );
        self.epoch
            .store(MOUSE_EPOCH.load(Ordering::Relaxed), Ordering::SeqCst);
        self.time.store(time, Ordering::SeqCst);
        self.sequence.store(sequence + 2, Ordering::SeqCst);
    }

    fn read(&self) -> MouseAnchor {
        let sequence = self.sequence.load(Ordering::SeqCst);
        let time_us = self.time.load(Ordering::SeqCst);
        let epoch = self.epoch.load(Ordering::SeqCst);
        let (x, y) = AtomicPair::unpack(self.counts.load(Ordering::SeqCst));
        let (gx, gy) = AtomicPair::unpack(self.gains.load(Ordering::SeqCst));
        if sequence % 2 != 0
            || self.sequence.load(Ordering::SeqCst) != sequence
            || epoch != MOUSE_EPOCH.load(Ordering::Relaxed)
        {
            return Default::default();
        }
        MouseAnchor {
            time_us,
            counts: [x, y],
            epoch,
            gain: [
                f64::from(f32::from_bits(gx as u32)),
                f64::from(f32::from_bits(gy as u32)),
            ],
        }
    }
}

fn warp_input() -> Input {
    let base = WARP_BASE.load(Ordering::Acquire);
    let time_us = now_us();
    let (x, y) = AtomicPair::unpack(CUM_MOUSE_COUNTS.0.load(Ordering::Acquire));
    let serial = RAW_SERIAL.load(Ordering::Acquire);
    let mut phase = [0.0; 2];
    let mut mouse_us = time_us;
    if let Some((latest, counts)) = raw_sample(serial) {
        mouse_us = latest;
        let lag = time_us.saturating_sub(latest);
        if lag < 6_000
            && let Some((previous, counts_before)) = raw_sample(serial.saturating_sub(8))
        {
            let dt = latest.saturating_sub(previous);
            if (1..=100_000).contains(&dt) {
                phase = array::from_fn(|i| {
                    (f64::from(counts[i].wrapping_sub(counts_before[i])) * lag as f64 / dt as f64)
                        .clamp(-0.5, 0.5)
                });
            }
        }
    }
    let (stick, stick_us) = gameinput::late_stick();
    // SAFETY: WARP_BASE is set only after the known build's prologue and image size checks.
    let gameplay = base != 0
        && unsafe {
            [UI_FRONTEND_ACTIVE, USER_PAUSE, MENU_PAUSE, SYS_PAUSE]
                .into_iter()
                .all(|image_offset| ((base + image_offset) as *const u8).read_volatile() == 0)
                && ((base + LOCAL_PLAYER) as *const u64).read_volatile() != 0
        }
        && !cached_radial_wheel_active()
        && !vehicle::is_cinematic_camera_active();
    Input {
        time_us,
        mouse_us,
        mouse: [x, y],
        mouse_phase: phase,
        anchor: TICK_ANCHOR.read(),
        stick,
        stick_age_us: gameinput::late_stick_age(stick_us),
        gameplay,
        first_person: firstperson::on(),
        vehicle: gameplay && vehicle::seat() != Seat::None,
    }
}

/// Total raw packets received since last diagnostic log.
static RAW_PKTS: AtomicU64 = AtomicU64::new(0);
/// When the title last asked for the camera (µs since [`START`]; 0: never).
static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
/// Multi-camera blend latch + residual smoother.
static BLEND_LATCH: LazyLock<Mutex<CameraLatch>> =
    LazyLock::new(|| Mutex::new(CameraLatch::default()));
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

static SMOOTH_MODE: LazyLock<SmoothMode> =
    LazyLock::new(|| SmoothMode::parse(env::var("VELO_MOUSE_SMOOTH").ok().as_deref()));

static DIAG_ENABLED: LazyLock<bool> = LazyLock::new(|| {
    env::var("VELO_MOUSE_DIAG")
        .ok()
        .map(|item| item.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "1" | "on" | "true" | "yes"))
});

#[derive(Default)]
struct DiagStats {
    window_start_us: u64,
    calls: u64,
    blend_hits: u64,
    zero_dx: u64,
    max_abs_dx: i32,
    dt_sum_us: u64,
    dt_min_us: u64,
    dt_max_us: u64,
}

static DIAG: LazyLock<Mutex<DiagStats>> = LazyLock::new(|| Mutex::new(DiagStats::default()));

fn parse_direct_camera(value: Option<&str>) -> bool {
    match value.map(|this_value| this_value.trim().to_ascii_lowercase()) {
        None => true,
        Some(v) if v.is_empty() => true,
        Some(v) => !matches!(
            v.as_str(),
            "0" | "off" | "false" | "no" | "stick" | "emulated"
        ),
    }
}

/// Frame Warp can start before the live MnK setting is loaded. Install the
/// direct hook for Auto/MnK at boot so it can latch counts once capture starts.
fn wants_direct_camera(
    mnk: bool,
    warp: bool,
    controls: mouse::ControlsMode,
    value: Option<&str>,
) -> bool {
    parse_direct_camera(value) && (mnk || (warp && controls != mouse::ControlsMode::Pad))
}
/// Radians per count at `sensitivity = 1.0` (`VELO_MOUSE_CAMERA_SENS`).
static CAMERA_SENS: LazyLock<f32> = LazyLock::new(|| {
    env::var("VELO_MOUSE_CAMERA_SENS")
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|item| item.is_finite() && (0.00005..=0.05).contains(item))
        .unwrap_or(DEFAULT_CAMERA_SENS)
});

thread_local! {
    /// Calls of `look_pull` under way on this thread: `(real_ret, block)`.
    static LOOK_CALLS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn now_us() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

fn ptr_ok(location: u64) -> bool {
    location >= 0x1_0000 && (location >> 47) == 0 && (location & 3) == 0
}

/// The mapped image's size, from its headers.
fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, and the
    // 64-bit optional header's `SizeOfImage` at NT headers + 0x50.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

fn bytes(base: usize, image_offset: usize, number: usize) -> Vec<u8> {
    if image_offset.saturating_add(number) > image_size(base) {
        return Vec::new();
    }
    // SAFETY: inside the mapped image, whose headers gave its size.
    unsafe { slice::from_raw_parts((base + image_offset) as *const u8, number) }.to_vec()
}

/// Whether the direct 1:1 mouse camera hook is installed (`VELO_MOUSE_CAMERA=direct`).
pub fn active() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// Refreshes the cached radial-wheel state from the 8 ms input poll thread.
pub fn refresh_radial_wheel_cache() -> bool {
    let open = is_radial_wheel_active();
    RADIAL_WHEEL_CACHED.store(open, Ordering::Relaxed);
    RADIAL_WHEEL_CACHED_US.store(now_us(), Ordering::Release);
    open
}

fn cached_radial_wheel_active() -> bool {
    let latest = RADIAL_WHEEL_CACHED_US.load(Ordering::Acquire);
    if latest != 0 && now_us().saturating_sub(latest) <= RADIAL_HINT_MAX_AGE_US {
        RADIAL_WHEEL_CACHED.load(Ordering::Relaxed)
    } else {
        is_radial_wheel_active()
    }
}

/// Raw mouse motion (counts), from `WM_INPUT` while the mouse is captured.
pub fn add_motion(dx: i32, dy: i32) {
    if BASE.load(Ordering::Relaxed) != 0 {
        if framewarp::wanted() {
            CUM_MOUSE_COUNTS.add(dx, dy);
            remember_mouse();
        } else {
            CAM_DELTA.add(dx, dy);
        }
        if *DIAG_ENABLED {
            RAW_PKTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Drops motion not yet given to the camera (the mouse was let go).
pub fn clear_motion() {
    CAM_DELTA.clear();
    if let Ok(mut latch) = BLEND_LATCH.lock() {
        if framewarp::wanted() {
            let (x, y) = AtomicPair::unpack(CUM_MOUSE_COUNTS.0.load(Ordering::Acquire));
            latch.taken = [x, y];
            MOUSE_EPOCH.fetch_add(1, Ordering::Relaxed);
        }
        latch.smoother.clear();
        latch.last_ex = 0.0;
        latch.last_ey = 0.0;
        latch.last_hold = 0.0;
    }
}

/// Whether the mouse turns the camera directly now: the hook is in, the
/// title asked for the camera lately, and no weapon / radio wheel is open.
/// Otherwise the mouse goes to the right stick.
pub fn camera_live() -> bool {
    if BASE.load(Ordering::Relaxed) == 0
        || !mouse::mnk_enabled()
        || mouse::right_stick_mouse_active()
    {
        return false;
    }
    let latest = LAST_LOOK_US.load(Ordering::Relaxed);
    latest != 0 && now_us().saturating_sub(latest) < LIVE_US && !cached_radial_wheel_active()
}

/// Whether a second look camera `block` belongs to the same engine tick as `last_block`.
fn same_tick_blend(
    block: usize,
    last_block: usize,
    engine_millis: u32,
    last_engine_millis: u32,
    elapsed_us: u64,
) -> bool {
    if block == last_block || last_block == 0 || elapsed_us >= BLEND_MAX_US {
        return false;
    }
    (engine_millis != 0 && engine_millis == last_engine_millis) || elapsed_us < BLEND_US
}

fn record_diag(current_time: u64, dt_us: u64, raw_dx: i32, blend_hit: bool) {
    if !*DIAG_ENABLED {
        return;
    }
    let mut d = DIAG.lock().unwrap_or_else(|error| error.into_inner());
    if d.window_start_us == 0 {
        d.window_start_us = current_time;
        d.dt_min_us = u64::MAX;
    }
    d.calls += 1;
    if blend_hit {
        d.blend_hits += 1;
    } else {
        if raw_dx == 0 {
            d.zero_dx += 1;
        }
        d.max_abs_dx = d.max_abs_dx.max(raw_dx.saturating_abs());
        if dt_us > 0 && dt_us < LIVE_US {
            d.dt_sum_us += dt_us;
            d.dt_min_us = d.dt_min_us.min(dt_us);
            d.dt_max_us = d.dt_max_us.max(dt_us);
        }
    }
    if current_time.saturating_sub(d.window_start_us) >= 2_000_000 {
        let primary = d.calls.saturating_sub(d.blend_hits).max(1);
        let avg_ms = (d.dt_sum_us as f64 / primary as f64) / 1000.0;
        let min_ms = if d.dt_min_us == u64::MAX {
            0.0
        } else {
            d.dt_min_us as f64 / 1000.0
        };
        let max_ms = d.dt_max_us as f64 / 1000.0;
        let pkts = RAW_PKTS.swap(0, Ordering::Relaxed);
        #[cfg(windows)]
        let look_tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        #[cfg(not(windows))]
        let look_tid = 0u32;
        tracing::info!(
            look_tid,
            wnd_tid = mouse::wndproc_tid(),
            raw_pkts = pkts,
            calls = d.calls,
            blend_hits = d.blend_hits,
            zero_dx = d.zero_dx,
            max_abs_dx = d.max_abs_dx,
            dt_min_ms = format_args!("{min_ms:.1}"),
            dt_avg_ms = format_args!("{avg_ms:.1}"),
            dt_max_ms = format_args!("{max_ms:.1}"),
            smooth = SMOOTH_MODE.label(),
            "mouse diag (VELO_MOUSE_DIAG=1)"
        );
        *d = DiagStats {
            window_start_us: current_time,
            dt_min_us: u64::MAX,
            ..Default::default()
        };
    }
}

/// The motion since the last hand-out; repeated for any second camera that
/// asks in the same engine tick. Motion gathered while the camera was not asked
/// for (menus, the map) is dropped, so the view does not jump afterwards.
fn take_motion(block: usize, engine_millis: u32, warp: bool) -> (f32, f32, f32, [i32; 2]) {
    let current_time = now_us();
    let latest = LAST_LOOK_US.swap(current_time, Ordering::Relaxed);
    let mut latch = BLEND_LATCH
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let elapsed_us = current_time.saturating_sub(latch.last_us);
    if same_tick_blend(
        block,
        latch.last_block,
        engine_millis,
        latch.last_engine_ms,
        elapsed_us,
    ) {
        record_diag(current_time, elapsed_us, 0, true);
        return (latch.last_ex, latch.last_ey, latch.last_hold, latch.taken);
    }
    let (dx, dy) = if warp {
        let (x, y) = AtomicPair::unpack(CUM_MOUSE_COUNTS.0.load(Ordering::Acquire));
        let [old_x, old_y] = mem::replace(&mut latch.taken, [x, y]);
        (x.wrapping_sub(old_x), y.wrapping_sub(old_y))
    } else {
        CAM_DELTA.take()
    };
    let stale = latest == 0 || current_time.saturating_sub(latest) >= LIVE_US;
    let (raw_dx, raw_dy) = if stale {
        latch.smoother.clear();
        (0, 0)
    } else {
        (dx, dy)
    };
    let dt_us = if stale {
        16_667
    } else {
        current_time.saturating_sub(latest)
    };
    let (ex, ey, hold) = latch
        .smoother
        .filter(*SMOOTH_MODE, raw_dx, raw_dy, dt_us, current_time);
    latch.last_block = block;
    latch.last_us = current_time;
    latch.last_engine_ms = engine_millis;
    latch.last_ex = ex;
    latch.last_ey = ey;
    latch.last_hold = hold;
    record_diag(current_time, dt_us, raw_dx, false);
    (ex, ey, hold, latch.taken)
}

unsafe extern "C" fn look_entered(registers: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers and stack return slot.
    let registers = unsafe { &mut *registers };
    let block = registers.rcx;
    if !ptr_ok(block) {
        return;
    }
    LOOK_CALLS.with(|c| c.borrow_mut().push((registers.ret, block)));
    registers.ret = AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn look_returned(_rax: u64, slot: *mut u64) {
    let Some((result, block)) = LOOK_CALLS.with(|c| c.borrow_mut().pop()) else {
        process::abort();
    };
    // SAFETY: `after_code`'s return-address slot on the stack.
    unsafe { *slot = result };
    reflex::input_sampled();

    if !mouse::mnk_enabled() || !mouse::mouse_captured() {
        clear_motion();
        LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
        return;
    }
    if cached_radial_wheel_active() || mouse::right_stick_mouse_active() {
        clear_motion();
        return;
    }
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: `base + ENGINE_TIME_MS` lies inside the known build's mapped `.data`.
    let now_millis = unsafe { ((base + ENGINE_TIME_MS) as *const u32).read_unaligned() };
    let warp = framewarp::wanted();
    let (dx, dy, hold, counts) = take_motion(block as usize, now_millis, warp);
    if !warp && dx == 0.0 && dy == 0.0 && hold <= 0.0 {
        return;
    }
    let _ = panic::catch_unwind(|| {
        let sens = *CAMERA_SENS * mouse::camera_look_sensitivity();
        let invert_y = mouse::look_invert_y();
        // SAFETY: `block` is the live `LookInputBlock` whose callee just
        // filled `+0x00..+0x38`; `base + ENGINE_TIME_MS` lies inside mapped `.data`.
        unsafe {
            if warp || dx != 0.0 || dy != 0.0 {
                let zoom_x = (block as *const u8)
                    .add(0x30)
                    .cast::<f32>()
                    .read_unaligned();
                let zoom_y = (block as *const u8)
                    .add(0x34)
                    .cast::<f32>()
                    .read_unaligned();
                let sx = if zoom_x.is_finite() && (0.02..=2.0).contains(&zoom_x) {
                    zoom_x
                } else {
                    1.0
                };
                let sy = if zoom_y.is_finite() && (0.02..=2.0).contains(&zoom_y) {
                    zoom_y
                } else {
                    1.0
                };
                // Z up, right handed: the mouse right (+dx) turns clockwise
                // (-heading), the mouse up (-dy) raises the pitch.
                if warp {
                    let gain_h = -sens * sx;
                    let gain_p = if invert_y { sens * sy } else { -sens * sy };
                    TICK_ANCHOR.latch(now_us(), counts, [gain_h, gain_p]);
                }
                if dx != 0.0 || dy != 0.0 {
                    let dh = -dx * sens * sx;
                    let dp = if invert_y { dy } else { -dy } * sens * sy;
                    let heading_pointer = (block as *mut u8).cast::<f32>();
                    let pitch_pointer = (block as *mut u8).add(0x04).cast::<f32>();
                    let current_h = heading_pointer.read_unaligned();
                    let current_p = pitch_pointer.read_unaligned();
                    heading_pointer.write_unaligned(if current_h.is_finite() {
                        current_h + dh
                    } else {
                        dh
                    });
                    pitch_pointer.write_unaligned(if current_p.is_finite() {
                        current_p + dp
                    } else {
                        dp
                    });
                }
            }
            // Keep the block's "looked lately" fields smoothly populated across slow
            // mouse pans (decaying over 150 ms) so controller follow springs don't snap.
            if hold > 0.0 {
                (block as *mut u8)
                    .add(0x8c)
                    .cast::<f32>()
                    .write_unaligned(hold);
                (block as *mut u8)
                    .add(0x90)
                    .cast::<u32>()
                    .write_unaligned(now_millis);
                (block as *mut u8).add(0x94).write(1);
            }
        }
    });
}

/// Whether the HUD component `hash` is shown, from the HUD manager's sorted
/// table (`count` entries at `entries`).
unsafe fn hud_comp_visible(base: usize, entries: u64, total: usize, digest: u32) -> bool {
    let (mut low, mut high) = (0usize, total);
    while low < high {
        let mid = low + (high - low) / 2;
        let record = entries + (mid * 16) as u64;
        // SAFETY: the caller checked `entries` points at a table of `count` entries.
        let entry_hash = unsafe { (record as *const u32).read_unaligned() };
        match entry_hash.cmp(&digest) {
            std::cmp::Ordering::Less => low = mid + 1,
            std::cmp::Ordering::Greater => high = mid,
            std::cmp::Ordering::Equal => {
                // SAFETY: each pointer is checked before it is read through.
                unsafe {
                    let comp = ((record + 8) as *const u64).read_unaligned();
                    if !ptr_ok(comp) {
                        return false;
                    }
                    let vtable = (comp as *const u64).read_unaligned();
                    if !ptr_ok(vtable)
                        || ((vtable + 0x28) as *const u64).read_unaligned()
                            != (base + HUD_STD_STATE_VFN) as u64
                    {
                        return false;
                    }
                    if ((comp + 0x3a) as *const u8).read() != 2
                        || ((comp + 0x38) as *const u16).read_unaligned() != 0
                    {
                        return false;
                    }
                    let vis = ((comp + 0x34) as *const u32).read_unaligned();
                    return (vis & 2) != 0 || (vis & 1) == 0;
                }
            }
        }
    }
    false
}

/// The HUD table, when it is there: `(entries, count)`.
unsafe fn hud_table(base: usize) -> Option<(u64, usize)> {
    // SAFETY: `base + UI_HUD_MGR` lies in the known build's `.data`; the
    // manager is checked before it is read through.
    unsafe {
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return None;
        }
        let entries = ((mgr + 0x20) as *const u64).read_unaligned();
        let total = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
        ((1..=4096).contains(&total) && ptr_ok(entries)).then_some((entries, total))
    }
}

/// Whether the title shows its weapon / equipment / radio wheel
/// (`hud_quick_select`), and no pause or shop menu.
pub fn is_radial_wheel_active() -> bool {
    let base = match BASE.load(Ordering::Acquire) {
        0 => WARP_BASE.load(Ordering::Acquire),
        base => base,
    };
    if base == 0 {
        return false;
    }
    // SAFETY: both bases are set only for the known build and these RVAs are in its data section.
    unsafe {
        if *((base + UI_FRONTEND_ACTIVE) as *const u8) != 0
            || *((base + USER_PAUSE) as *const u8) != 0
            || *((base + MENU_PAUSE) as *const u8) != 0
            || *((base + SYS_PAUSE) as *const u8) != 0
            || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0
        {
            return false;
        }
        if let Some((entries, total)) = hud_table(base) {
            if hud_comp_visible(base, entries, total, HUD_PAUSE_MENU)
                || hud_comp_visible(base, entries, total, HUD_SHOP_MENU)
            {
                return false;
            }
            return hud_comp_visible(base, entries, total, HUD_QUICK_SELECT);
        }
    }
    false
}

/// What the title shows, for the in-game overlay: its pause menu, a loading
/// or front-end screen, or play. Play when the title build is not known.
pub fn pause_state() -> velo_ingame_ui::GamePauseState {
    use velo_ingame_ui::GamePauseState;
    let base = match BASE.load(Ordering::Acquire) {
        0 => WARP_BASE.load(Ordering::Acquire),
        base => base,
    };
    if base == 0 {
        return GamePauseState::Playing;
    }
    unsafe {
        let flag = |image_offset: usize| *((base + image_offset) as *const u8) != 0;
        let pause_menu = flag(USER_PAUSE)
            || flag(MENU_PAUSE)
            || hud_table(base).is_some_and(|(entries, total)| {
                hud_comp_visible(base, entries, total, HUD_PAUSE_MENU)
            });
        if pause_menu {
            GamePauseState::NativePauseMenu
        } else if flag(UI_FRONTEND_ACTIVE) {
            GamePauseState::Frontend
        } else if flag(SYS_PAUSE) || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0 {
            GamePauseState::Loading
        } else {
            GamePauseState::Playing
        }
    }
}

pub(crate) fn sync_menu_fg_pause() {
    use velo_ingame_ui::GamePauseState;
    let pause = pause_state();
    qa_remote::set_pause_state(pause);
    let in_menu = matches!(
        pause,
        GamePauseState::NativePauseMenu | GamePauseState::Frontend
    );
    slfg::set_menu_fg_pause(in_menu);
}

/// Whether any UI overlay, pause/shop menu, or weapon/item radial wheel is open.
/// Used by keyboard driving overrides so Spacebar and modifiers yield back to
/// in-vehicle context actions like radial-wheel healing or refueling menus (#114).
pub fn is_ui_or_wheel_active() -> bool {
    let base = match BASE.load(Ordering::Acquire) {
        0 => WARP_BASE.load(Ordering::Acquire),
        base => base,
    };
    if base == 0 {
        return false;
    }
    // SAFETY: both bases are set only for the known build and these RVAs are in its data section.
    unsafe {
        if *((base + UI_FRONTEND_ACTIVE) as *const u8) != 0
            || *((base + USER_PAUSE) as *const u8) != 0
            || *((base + MENU_PAUSE) as *const u8) != 0
            || *((base + SYS_PAUSE) as *const u8) != 0
        {
            return true;
        }
        if let Some((entries, total)) = hud_table(base) {
            return hud_comp_visible(base, entries, total, HUD_PAUSE_MENU)
                || hud_comp_visible(base, entries, total, HUD_SHOP_MENU)
                || hud_comp_visible(base, entries, total, HUD_QUICK_SELECT);
        }
    }
    false
}

/// Refreshes and returns the cached UI / radial-wheel flag from the 8 ms input poll.
pub fn refresh_ui_or_wheel_cache() -> bool {
    let active = is_ui_or_wheel_active();
    UI_OR_WHEEL_CACHED.store(active, Ordering::Relaxed);
    LAST_UI_OR_WHEEL_US.store(now_us(), Ordering::Release);
    active
}

/// Installs direct mouse look on the supported title build when requested by
/// the mouse settings or by Frame Warp with compatible controls.
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(base: usize) {
    let warp = framewarp::wanted();
    let direct = wants_direct_camera(
        mouse::mnk_enabled(),
        warp,
        mouse::controls_mode(),
        env::var("VELO_MOUSE_CAMERA").ok().as_deref(),
    );
    if !warp && !direct {
        return;
    }
    let found = bytes(base, LOOK_PULL, LOOK_PULL_PROLOGUE.len());
    if found != LOOK_PULL_PROLOGUE {
        tracing::warn!(
            ?found,
            "mouse camera: the title's look function differs (another build?): the mouse stays on the right stick"
        );
        return;
    }
    if warp && image_size(base) > ENGINE_TIME_MS + 4 {
        WARP_BASE.store(base, Ordering::Release);
        framewarp::set_input_source(warp_input);
        gameinput::start_late_stick();
    }
    if !direct {
        return;
    }
    let stub = match callhook::after_stub(look_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "mouse camera: no direct camera (after_stub failed)");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    BASE.store(base, Ordering::Release);
    // SAFETY: the caller's promise; `hook_entry` checks the 8-byte prologue again.
    match unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) } {
        Ok(()) => tracing::info!(
            at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
            radians_per_count = *CAMERA_SENS,
            smooth = SMOOTH_MODE.label(),
            diag = *DIAG_ENABLED,
            "mouse camera: direct 1:1 camera hook installed (VELO_MOUSE_CAMERA=direct)"
        ),
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!(error = %e, "mouse camera: hook not placed; the mouse stays on the right stick");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AtomicPair, MotionSmoother, SmoothMode, parse_direct_camera, same_tick_blend};

    #[test]
    fn atomic_pair_accumulates_and_drains_signed_deltas_without_carry_leak() {
        let pair = AtomicPair::new();
        assert_eq!(pair.take(), (0, 0));
        // Negative dx must not borrow from dy, and negative dy must preserve sign.
        pair.add(-12, 7);
        pair.add(-3, -20);
        pair.add(5, 1);
        assert_eq!(pair.take(), (-10, -12));
        assert_eq!(pair.take(), (0, 0));
        pair.add(42, -99);
        pair.clear();
        assert_eq!(pair.take(), (0, 0));
    }

    #[test]
    fn frame_warp_boots_direct_mouse_before_live_auto_controls_are_loaded() {
        use super::{mouse::ControlsMode, wants_direct_camera};
        assert!(wants_direct_camera(false, true, ControlsMode::Auto, None));
        assert!(wants_direct_camera(false, true, ControlsMode::Mnk, None));
        assert!(!wants_direct_camera(false, false, ControlsMode::Auto, None));
        assert!(!wants_direct_camera(false, true, ControlsMode::Pad, None));
        assert!(!wants_direct_camera(
            true,
            true,
            ControlsMode::Auto,
            Some("stick")
        ));
    }

    #[test]
    fn direct_camera_defaults_on_with_stick_opt_out() {
        assert!(parse_direct_camera(None));
        assert!(parse_direct_camera(Some("")));
        assert!(parse_direct_camera(Some("direct")));
        assert!(parse_direct_camera(Some("1")));
        assert!(parse_direct_camera(Some("native")));
        assert!(!parse_direct_camera(Some("stick")));
        assert!(!parse_direct_camera(Some("emulated")));
        assert!(!parse_direct_camera(Some("0")));
        assert!(!parse_direct_camera(Some("off")));
        assert!(!parse_direct_camera(Some("false")));
        assert!(!parse_direct_camera(Some(" OFF ")));
    }

    #[test]
    fn smoother_conserves_exact_total_displacement_and_stops_cleanly() {
        let mut motion_smoother = MotionSmoother::default();
        let inputs = [2, 4, 2, 4, 3, 2, 4, 3, 0, 0, 0, 0, 0];
        let mut total_out = 0.0f32;
        let mut t = 100_000u64;
        for &input in &inputs {
            let (ex, _, _) = motion_smoother.filter(SmoothMode::Auto, input, 0, 25_000, t);
            total_out += ex;
            t += 25_000;
        }
        let total_in: f32 = inputs.iter().map(|&input| input as f32).sum();
        assert!(
            (total_out - total_in).abs() < 1e-3,
            "out={total_out} in={total_in}"
        );
        let (tail, _, _) = motion_smoother.filter(SmoothMode::Auto, 0, 0, 25_000, t);
        assert_eq!(tail, 0.0, "must stop dead-still with zero drift");
    }

    #[test]
    fn smoother_snaps_immediately_on_direction_reversal_and_fast_flicks() {
        let mut motion_smoother = MotionSmoother::default();
        let (e1, _, _) = motion_smoother.filter(SmoothMode::Auto, 4, 0, 25_000, 100_000);
        assert!(e1 < 4.0 && e1 > 2.5, "steady pan lightly smoothed: {e1}");
        // Direction reversal must flush immediately with alpha = 1.0 (zero lag).
        let (e2, _, _) = motion_smoother.filter(SmoothMode::Auto, -5, 0, 25_000, 125_000);
        assert!(
            ((e1 + e2) - (-1.0)).abs() < 1e-4,
            "reversal conserved: e1={e1} e2={e2}"
        );
        // Fast flick (>= 900 counts/s => >= 23 counts in 25 ms) passes 100% raw.
        let mut s2 = MotionSmoother::default();
        let (ef, _, _) = s2.filter(SmoothMode::Auto, 30, 0, 25_000, 100_000);
        assert!((ef - 30.0).abs() < 1e-4, "fast flick must have 0 lag: {ef}");
    }

    #[test]
    fn engine_tick_latch_shares_across_cameras_beyond_1_5ms() {
        assert!(same_tick_blend(0x2000, 0x1000, 5000, 5000, 12_000));
        assert!(!same_tick_blend(0x1000, 0x1000, 5000, 5000, 500));
        assert!(!same_tick_blend(0x2000, 0x1000, 5025, 5000, 12_000));
        assert!(!same_tick_blend(0x2000, 0x1000, 5000, 5000, 60_000));
    }
}
