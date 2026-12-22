//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub mod settings_facts;

use crate::cardmem;
use crate::framewaits;
use crate::framewaits::Call;
use crate::host;
use crate::reflex;
use crate::stall;
use crate::submitzones;
use crate::submitzones::Place;
use std::cell::RefCell;
use std::env;
use std::hint;
use std::ptr;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32;

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// Spin tail after a high-resolution waitable timer wakes: Windows high-res
/// waitable timers still exhibit ~0.3–0.6 ms wake jitter, so waking ~1.2 ms
/// early and spinning to the exact `Instant` achieves sub-50 us frame pacing
/// while sleeping ~93% of a 16.67 ms interval.
const SPIN_TAIL: Duration = Duration::from_micros(1_200);

/// Thread-local high-resolution waitable timer handle (`CreateWaitableTimerExW`
/// with `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`, Windows 10 1803+). Falls back
/// to `None` on environments that refuse it so `sleep_precise` degrades cleanly
/// to `std::thread::sleep`.
struct HighResTimer(Win32::Foundation::HANDLE);

impl HighResTimer {
    fn open() -> Option<Self> {
        use windows_sys::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
        };
        // SAFETY: creating an unnamed, auto-reset high-resolution waitable timer.
        let raw_handle = unsafe {
            CreateWaitableTimerExW(
                ptr::null(),
                ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        if raw_handle.is_null() {
            None
        } else {
            Some(Self(raw_handle))
        }
    }

    fn wait(&self, dur: Duration) -> bool {
        use windows_sys::Win32::System::Threading::{
            INFINITE, SetWaitableTimer, WaitForSingleObject,
        };
        // Relative waitable timer due time is negative in 100-nanosecond units.
        let ticks_100ns = dur.as_nanos() / 100;
        let Ok(ticks) = i64::try_from(ticks_100ns) else {
            return false;
        };
        if ticks <= 0 {
            return true;
        }
        let due = -ticks;
        // SAFETY: `self.0` is a valid waitable timer handle owned by this thread.
        unsafe {
            if SetWaitableTimer(self.0, &due, 0, None, ptr::null(), 0) == 0 {
                return false;
            }
            WaitForSingleObject(self.0, INFINITE) == 0
        }
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `CreateWaitableTimerExW` and is non-null.
        unsafe {
            Win32::Foundation::CloseHandle(self.0);
        }
    }
}

thread_local! {
    static WAIT_TIMER: RefCell<Option<Option<HighResTimer>>> = const { RefCell::new(None) };
}

/// Sleeps for `dur` with sub-50 us precision on Windows 10 1803+ using a
/// cached thread-local high-resolution waitable timer plus a short spin tail.
/// Returns immediately without yielding on `Duration::ZERO` (zero-timeout
/// origin polls and already-late frames).
fn sleep_precise(dur: Duration) {
    if dur.is_zero() {
        return;
    }
    let deadline = Instant::now() + dur;
    if dur > SPIN_TAIL {
        let coarse = dur - SPIN_TAIL;
        let waited = WAIT_TIMER.with(|cell| {
            let mut slot = cell.borrow_mut();
            let timer = slot.get_or_insert_with(HighResTimer::open);
            timer
                .as_ref()
                .is_some_and(|this_timer| this_timer.wait(coarse))
        });
        if !waited {
            // Fallback for environments without high-resolution waitable timers:
            // coarse `std::thread::sleep` only when there is enough slack to avoid
            // overshooting the spin tail on a 1 ms tick.
            if coarse > Duration::from_millis(2) {
                thread::sleep(coarse - Duration::from_millis(1));
            } else {
                thread::sleep(dur);
                return;
            }
        }
    }
    // Cap the spin loop to `2 * SPIN_TAIL` in case a fallback sleep returned
    // unexpectedly early, so we never burn CPU indefinitely.
    let mut current_time = Instant::now();
    if deadline.saturating_duration_since(current_time) <= SPIN_TAIL * 2 {
        while current_time < deadline {
            hint::spin_loop();
            current_time = Instant::now();
        }
    } else if current_time < deadline {
        thread::sleep(deadline - current_time);
    }
}

/// Sleeps without a busy spin tail when the window is unfocused under an
/// explicit `VELO_UNFOCUSED_FPS` cap, yielding CPU time instead of spinning.
fn sleep_unfocused(dur: Duration) {
    if dur.is_zero() {
        return;
    }
    let waited = WAIT_TIMER.with(|cell| {
        let mut slot = cell.borrow_mut();
        let timer = slot.get_or_insert_with(HighResTimer::open);
        timer
            .as_ref()
            .is_some_and(|this_timer| this_timer.wait(dur))
    });
    if !waited {
        thread::sleep(dur);
    }
}

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
    generation: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);
/// Persistent user FPS cap from startup (`VELO_FRAME_RATE` / settings file) or a live
/// settings menu change, in microseconds (`0` = inactive). Persists across subsequent
/// title `SetFrameIntervalX` calls until cleared via `apply_live_fps(None)` or `apply_startup_fps(None)`.
static STARTUP_OVERRIDE_US: AtomicU64 = AtomicU64::new(0);
static STARTUP_OVERRIDE_INIT: Once = Once::new();
/// Foreground focus state of the presentation window (`true` by default so
/// headless / automated runs never throttle unless `VELO_UNFOCUSED_FPS > 0`).
static WINDOW_FOCUSED: AtomicBool = AtomicBool::new(true);
/// Optional FPS cap in microseconds while unfocused (`VELO_UNFOCUSED_FPS`;
/// `0` = disabled by default).
static UNFOCUSED_CAP_US: AtomicU64 = AtomicU64::new(0);
static UNFOCUSED_CAP_INIT: Once = Once::new();
static PACING_OVERRIDE_NS: AtomicU64 = AtomicU64::new(0);
static VBLANK_HOLD_NS: AtomicU64 = AtomicU64::new(0);

/// Frame pacing mode (`VELO_FRAME_PACING`, #72):
/// - `Cap` (default): preserve existing fixed-tick frame cap behavior.
/// - `Smooth`: EMA-smoothed dynamic frame interval with bounded slew so
///   oscillating scenes stay even while respecting active frame & focus caps.
/// - `Static`: steady phase-locked interval (`VELO_FRAME_PACING_FPS` or active cap),
///   re-anchoring on late frames to prevent catch-up bursts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PacingMode {
    Cap = 0,
    Smooth = 1,
    Static = 2,
}

impl PacingMode {
    fn from_u8(number: u8) -> Self {
        match number {
            1 => Self::Smooth,
            2 => Self::Static,
            _ => Self::Cap,
        }
    }
}

static PACING_MODE: AtomicU8 = AtomicU8::new(PacingMode::Cap as u8);
/// Explicit target interval in microseconds from `VELO_FRAME_PACING_FPS` (`0` = `auto`).
static PACING_TARGET_US: AtomicU64 = AtomicU64::new(0);
static PACING_INIT: Once = Once::new();

fn parse_pacing_mode(contents: Option<&str>) -> PacingMode {
    match contents
        .map(|this_text| this_text.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("smooth") => PacingMode::Smooth,
        Some("static") => PacingMode::Static,
        _ => PacingMode::Cap,
    }
}

/// Parses `VELO_FRAME_PACING_FPS`: `"auto"` / unset / `"0"` / invalid -> `None`;
/// finite positive FPS in `1.0..=1000.0` -> `Some(interval_us)`.
fn parse_pacing_fps_us(contents: Option<&str>) -> Option<u64> {
    let trim_result = contents?.trim();
    if trim_result.is_empty() || trim_result.eq_ignore_ascii_case("auto") || trim_result == "0" {
        return None;
    }
    let fps = trim_result.parse::<f64>().ok()?;
    if !fps.is_finite() || !(1.0..=1000.0).contains(&fps) {
        return None;
    }
    Some((1_000_000.0 / fps).round().max(1_000.0) as u64)
}

fn ensure_pacing_initialized() {
    PACING_INIT.call_once(|| {
        let mode = parse_pacing_mode(env::var("VELO_FRAME_PACING").ok().as_deref());
        let target_us =
            parse_pacing_fps_us(env::var("VELO_FRAME_PACING_FPS").ok().as_deref()).unwrap_or(0);
        PACING_MODE.store(mode as u8, Ordering::Release);
        PACING_TARGET_US.store(target_us, Ordering::Release);
        if mode != PacingMode::Cap || target_us != 0 {
            tracing::info!(
                ?mode,
                target_us,
                "frame pacing: configured (VELO_FRAME_PACING / VELO_FRAME_PACING_FPS)"
            );
        }
    });
}

/// Returns the active frame pacing mode (`Cap`, `Smooth`, or `Static`).
pub fn pacing_mode() -> PacingMode {
    ensure_pacing_initialized();
    PacingMode::from_u8(PACING_MODE.load(Ordering::Acquire))
}

/// Updates the active frame pacing mode and optional target FPS live at runtime (#72).
pub fn set_pacing(mode: PacingMode, fps: Option<f64>) {
    ensure_pacing_initialized();
    let target_us = fps
        .filter(|this_fps| this_fps.is_finite() && (1.0..=1000.0).contains(this_fps))
        .map_or(0, |this_fps| {
            (1_000_000.0 / this_fps).round().max(1_000.0) as u64
        });
    PACING_MODE.store(mode as u8, Ordering::Release);
    PACING_TARGET_US.store(target_us, Ordering::Release);
    PACER
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .reset();
    tracing::info!(?mode, target_us, "frame pacing: updated live");
}

#[derive(Default)]
struct PacerState {
    /// Phase-locked next deadline for `PacingMode::Static`.
    static_deadline: Option<Instant>,
    /// Previous frame release instant for `PacingMode::Smooth`.
    smooth_last: Option<Instant>,
    /// Current EMA-smoothed frame interval in microseconds for `PacingMode::Smooth`.
    smooth_target_us: f64,
    generation: u64,
}

fn pacer_floor(limit: Duration, explicit: Option<Duration>) -> Duration {
    explicit
        .map_or(limit, |this_explicit| this_explicit.max(limit))
        .max(Duration::from_millis(1))
}

impl PacerState {
    fn reset(&mut self) {
        self.static_deadline = None;
        self.smooth_last = None;
        self.smooth_target_us = 0.0;
    }

    fn follow(&mut self, generation: u64) {
        if self.generation != generation {
            self.reset();
            self.generation = generation;
        }
    }

    /// Computes wait duration for `PacingMode::Static` at timestamp `now`.
    fn pace_static(
        &mut self,
        current_time: Instant,
        limit: Duration,
        explicit: Option<Duration>,
    ) -> Duration {
        let interval = pacer_floor(limit, explicit);
        match self.static_deadline {
            None => {
                self.static_deadline = Some(current_time + interval);
                Duration::ZERO
            }
            Some(deadline) => {
                if current_time < deadline {
                    let wait = deadline - current_time;
                    self.static_deadline = Some(deadline + interval);
                    wait
                } else {
                    // Re-anchor on late frames so a hitch never causes catch-up bursts.
                    self.static_deadline = Some(current_time + interval);
                    Duration::ZERO
                }
            }
        }
    }

    /// Computes wait duration for `PacingMode::Smooth` at timestamp `now`.
    /// Tracks real frame times with asymmetric EMA (faster rise on heavy frames,
    /// gentler decay on lighter frames) and bounded per-frame slew, rejecting
    /// >250 ms loading hitches and always honoring active frame & focus caps.
    fn pace_smooth(
        &mut self,
        current_time: Instant,
        limit: Duration,
        explicit: Option<Duration>,
    ) -> Duration {
        const HITCH: Duration = Duration::from_millis(250);
        const ALPHA_UP: f64 = 0.25;
        const ALPHA_DOWN: f64 = 0.08;
        const MAX_UP_US: f64 = 2_000.0;
        const MAX_DOWN_US: f64 = 500.0;

        let minimum_f = pacer_floor(limit, explicit).as_nanos() as f64 / 1_000.0;
        let maximum_f = 100_000f64.max(minimum_f);

        let Some(previous) = self.smooth_last else {
            self.smooth_target_us = minimum_f;
            self.smooth_last = Some(current_time);
            return Duration::ZERO;
        };

        let workload = current_time.saturating_duration_since(previous);
        if workload > HITCH {
            // Loading screen / pause hitch: keep prior smoothed target clamped, reset anchor.
            self.smooth_target_us = self.smooth_target_us.clamp(minimum_f, maximum_f);
            self.smooth_last = Some(current_time);
            return Duration::ZERO;
        }
        let work_us = workload.as_nanos() as f64 / 1_000.0;

        if self.smooth_target_us < minimum_f {
            self.smooth_target_us = minimum_f;
        }
        let sample = work_us.clamp(minimum_f, maximum_f);
        let delta = if sample > self.smooth_target_us {
            ((sample - self.smooth_target_us) * ALPHA_UP).min(MAX_UP_US)
        } else {
            -((self.smooth_target_us - sample) * ALPHA_DOWN).min(MAX_DOWN_US)
        };
        self.smooth_target_us = (self.smooth_target_us + delta).clamp(minimum_f, maximum_f);

        let sleep_ns = ((self.smooth_target_us - work_us).max(0.0) * 1_000.0).round() as u64;
        let sleep = Duration::from_nanos(sleep_ns);
        self.smooth_last = Some(current_time + sleep);
        sleep
    }

    /// Runs the active pacer and clamps the wait to `limit` so a blocking wait
    /// never returns `TIMEOUT` after advancing the pacer's deadline, keeping the
    /// internal phase anchor aligned with `now + clamped`.
    fn pace_clamped(
        &mut self,
        chosen_mode: PacingMode,
        current_time: Instant,
        cap: Duration,
        explicit: Option<Duration>,
        limit: Duration,
    ) -> Duration {
        let raw_value = match chosen_mode {
            PacingMode::Static => self.pace_static(current_time, cap, explicit),
            PacingMode::Smooth => self.pace_smooth(current_time, cap, explicit),
            PacingMode::Cap => Duration::ZERO,
        };
        if raw_value <= limit {
            return raw_value;
        }
        let clamped = limit;
        match chosen_mode {
            PacingMode::Static => {
                self.static_deadline = Some(current_time + clamped + pacer_floor(cap, explicit));
            }
            PacingMode::Smooth => {
                self.smooth_last = Some(current_time + clamped);
            }
            PacingMode::Cap => {}
        }
        clamped
    }
}

static PACER: Mutex<PacerState> = Mutex::new(PacerState {
    static_deadline: None,
    smooth_last: None,
    smooth_target_us: 0.0,
    generation: 0,
});

#[inline]
fn fps_to_interval_us(fps: u32) -> u64 {
    let clamped = fps.clamp(1, 1000);
    (1_000_000u64 + u64::from(clamped) / 2) / u64::from(clamped)
}

/// Parses `VELO_FRAME_RATE` from an env string: `"0"` / `"unlimited"` -> `1000` fps,
/// `1..=1000` -> `Some(v)`, out-of-range (`> 1000`) / unset / invalid -> `None`
/// (matching `velo_game::settings` / `velo_hle::settings` validation).
fn parse_env_fps(contents: Option<&str>) -> Option<u32> {
    let trim_result = contents?.trim();
    if trim_result.is_empty() {
        return None;
    }
    if trim_result == "0" || trim_result.eq_ignore_ascii_case("unlimited") {
        return Some(1000);
    }
    trim_result
        .parse::<u32>()
        .ok()
        .filter(|&item| (1..=1000).contains(&item))
}

/// The variable that caps the frame rate while the window is in the background.
pub const UNFOCUSED_FPS_VAR: &str = "VELO_UNFOCUSED_FPS";

/// Parses `VELO_UNFOCUSED_FPS`: unset / `"0"` / `"off"` / `"false"` / `"no"` -> `None`
/// (cap disabled by default so unfocused benchmarks never throttle); `1..=1000` -> `Some(fps)`.
pub fn parse_unfocused_fps(contents: Option<&str>) -> Option<u32> {
    let trim_result = contents?.trim();
    if trim_result.is_empty()
        || trim_result == "0"
        || trim_result.eq_ignore_ascii_case("off")
        || trim_result.eq_ignore_ascii_case("false")
        || trim_result.eq_ignore_ascii_case("no")
    {
        return None;
    }
    trim_result
        .parse::<u32>()
        .ok()
        .filter(|&item| (1..=1000).contains(&item))
}

fn ensure_unfocused_cap_initialized() {
    UNFOCUSED_CAP_INIT.call_once(|| {
        if let Some(fps) = parse_unfocused_fps(env::var(UNFOCUSED_FPS_VAR).ok().as_deref()) {
            let micros = fps_to_interval_us(fps);
            UNFOCUSED_CAP_US.store(micros, Ordering::Release);
            let interval = Duration::from_micros(micros);
            tracing::info!(
                fps,
                ?interval,
                "frame interval: unfocused FPS cap armed (VELO_UNFOCUSED_FPS)"
            );
        }
    });
}

#[inline]
fn unfocused_cap_us() -> u64 {
    ensure_unfocused_cap_initialized();
    UNFOCUSED_CAP_US.load(Ordering::Acquire)
}

#[inline]
fn interval_for_focus(duration: Duration, focused: bool, unfocused_cap_us: u64) -> Duration {
    if focused || unfocused_cap_us == 0 {
        duration
    } else {
        duration.max(Duration::from_micros(unfocused_cap_us))
    }
}

#[inline]
fn with_override(interval: Duration) -> Duration {
    match PACING_OVERRIDE_NS.load(Ordering::Acquire) {
        0 => interval,
        ns => interval.max(Duration::from_nanos(ns)),
    }
}

#[inline]
fn title_with_focus(title: Duration) -> Duration {
    interval_for_focus(
        title,
        WINDOW_FOCUSED.load(Ordering::Acquire),
        UNFOCUSED_CAP_US.load(Ordering::Acquire),
    )
}

const MOST_HOLD_SHORTENING_PER_CENT: u128 = 1;

#[inline]
fn held_to_vblanks(interval: Duration) -> Duration {
    match VBLANK_HOLD_NS.load(Ordering::Acquire) {
        0 => interval,
        ns if u128::from(ns) * 100
            < interval.as_nanos() * (100 - MOST_HOLD_SHORTENING_PER_CENT) =>
        {
            interval
        }
        ns => interval.min(Duration::from_nanos(ns)),
    }
}

#[inline]
fn paced(title: Duration) -> Duration {
    with_override(title_with_focus(title))
}

#[inline]
fn schedule_for(title: Duration) -> Duration {
    held_to_vblanks(paced(title))
}

fn fallback_title() -> Duration {
    match STARTUP_OVERRIDE_US.load(Ordering::Acquire) {
        0 => SIXTIETH,
        micros => Duration::from_micros(micros),
    }
}

fn ensure_inputs_initialized() {
    ensure_startup_override_initialized();
    ensure_unfocused_cap_initialized();
}

fn last_handed_out() -> u64 {
    LAST.iter()
        .map(|latest| latest.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tick {
    tick: u64,
    wait: Duration,
    interval: Duration,
    generation: u64,
}

impl Clock {
    fn new(current_time: Instant, interval: Duration, first: u64, generation: u64) -> Self {
        Self {
            start: current_time,
            interval,
            first,
            generation,
        }
    }

    fn rebase(&mut self, current_time: Instant, first: u64) {
        self.start = current_time;
        self.first = first;
        self.generation = self.generation.wrapping_add(1);
    }

    fn next(&self, current_time: Instant, interval: Duration, latest: u64) -> Tick {
        let elapsed = current_time
            .saturating_duration_since(self.start)
            .as_nanos();
        let step = interval.as_nanos().max(1);
        let tick = (self.first + (elapsed / step + 1) as u64).max(latest + 1);
        let location = u128::from(tick - self.first) * step;
        Tick {
            tick,
            wait: Duration::from_nanos(
                u64::try_from(location.saturating_sub(elapsed)).unwrap_or(u64::MAX),
            ),
            interval,
            generation: self.generation,
        }
    }
}

fn commit(change: impl FnOnce() -> bool) -> bool {
    ensure_inputs_initialized();
    let mut lock_guard = clock();
    let earlier = lock_guard
        .as_ref()
        .map(|this_lock_guard| schedule_for(this_lock_guard.interval));
    let modified = change();
    if let Some(this_lock_guard) = lock_guard.as_mut()
        && earlier != Some(schedule_for(this_lock_guard.interval))
    {
        this_lock_guard.rebase(Instant::now(), last_handed_out());
    }
    modified
}

pub(crate) fn set_pacing_override(interval: Option<Duration>) {
    let ns = interval.map_or(0, |this_interval| {
        u64::try_from(this_interval.as_nanos())
            .unwrap_or(u64::MAX)
            .max(1)
    });
    if commit(|| PACING_OVERRIDE_NS.swap(ns, Ordering::AcqRel) != ns) {
        tracing::info!(
            override_ns = ns,
            "frame interval: shown-frame cap clock override"
        );
    }
}

pub(crate) fn hold_to_vblanks(period: Option<Duration>) {
    let ns = period.map_or(0, |this_period| {
        u64::try_from(this_period.as_nanos())
            .unwrap_or(u64::MAX)
            .max(1)
    });
    if VBLANK_HOLD_NS.load(Ordering::Acquire) != ns
        && commit(|| VBLANK_HOLD_NS.swap(ns, Ordering::AcqRel) != ns)
    {
        tracing::info!(
            hold_ns = ns,
            "frame interval: held just under the display's vblanks"
        );
    }
}

pub(crate) fn paced_interval() -> Duration {
    ensure_inputs_initialized();
    let lock_guard = clock();
    paced(
        lock_guard
            .as_ref()
            .map_or_else(fallback_title, |this_lock_guard| this_lock_guard.interval),
    )
}

#[cfg(test)]
pub(crate) fn title_interval() -> Duration {
    ensure_inputs_initialized();
    clock()
        .as_ref()
        .map_or_else(fallback_title, |value| value.interval)
}

pub(crate) fn title_schedule() -> Duration {
    ensure_inputs_initialized();
    let lock_guard = clock();
    title_with_focus(
        lock_guard
            .as_ref()
            .map_or_else(fallback_title, |this_lock_guard| this_lock_guard.interval),
    )
}

#[inline]
pub(crate) fn unfocused_throttled() -> bool {
    !WINDOW_FOCUSED.load(Ordering::Relaxed) && unfocused_cap_us() != 0
}

/// Applies an unfocused FPS cap at runtime (`None` or `Some(0)` disables it).
pub fn apply_unfocused_fps(fps: Option<u32>) {
    let micros = fps
        .filter(|&this_fps| this_fps > 0)
        .map_or(0, fps_to_interval_us);
    commit(|| UNFOCUSED_CAP_US.swap(micros, Ordering::AcqRel) != micros);
}

/// Updates foreground focus of the presentation window (`host.rs` `WM_ACTIVATE`).
pub(crate) fn set_window_focused(focused: bool) {
    commit(|| WINDOW_FOCUSED.swap(focused, Ordering::AcqRel) != focused);
}

/// Whether the presentation window currently has foreground focus.
#[inline]
pub fn window_focused() -> bool {
    WINDOW_FOCUSED.load(Ordering::Acquire)
}

/// Recovers foreground focus state from Win32 when startup `WM_ACTIVATE` was missed.
pub fn heal_window_focus() {
    host::heal_window_focus();
}

fn ensure_startup_override_initialized() {
    STARTUP_OVERRIDE_INIT.call_once(|| {
        if let Some(fps) = parse_env_fps(env::var("VELO_FRAME_RATE").ok().as_deref()) {
            let micros = fps_to_interval_us(fps);
            STARTUP_OVERRIDE_US.store(micros, Ordering::Release);
            let interval = Duration::from_micros(micros);
            tracing::info!(
                fps,
                ?interval,
                "frame interval: armed startup VELO_FRAME_RATE env override"
            );
        }
    });
}

/// Applies a saved or environment-supplied startup cap immediately and keeps it
/// across subsequent title `SetFrameIntervalX` calls until changed in F10.
pub fn apply_startup_fps(fps: Option<u32>) {
    ensure_startup_override_initialized();
    let mut clock = clock();
    let Some(fps) = fps.filter(|&this_fps| this_fps > 0) else {
        STARTUP_OVERRIDE_US.store(0, Ordering::Release);
        return;
    };
    let micros = fps_to_interval_us(fps);
    STARTUP_OVERRIDE_US.store(micros, Ordering::Release);
    let interval = Duration::from_micros(micros);
    set_clock_interval(&mut clock, interval);
    drop(clock);
    tracing::info!(
        fps,
        ?interval,
        "frame interval: applied startup VELO_FRAME_RATE setting"
    );
}

/// Applies a live `frame_rate` cap from settings immediately and persists it
/// across subsequent title `SetFrameIntervalX` calls until cleared (`None`).
pub fn apply_live_fps(fps: Option<u32>) {
    ensure_startup_override_initialized();
    let mut clock = clock();
    let Some(fps) = fps.filter(|&this_fps| this_fps > 0) else {
        STARTUP_OVERRIDE_US.store(0, Ordering::Release);
        return;
    };
    let micros = fps_to_interval_us(fps);
    STARTUP_OVERRIDE_US.store(micros, Ordering::Release);
    let interval = Duration::from_micros(micros);
    set_clock_interval(&mut clock, interval);
    drop(clock);
    tracing::info!(
        fps,
        ?interval,
        "frame interval: applied live frame_rate setting"
    );
}

fn set_clock_interval(clock: &mut Option<Clock>, interval: Duration) {
    let current_time = Instant::now();
    let first = last_handed_out();
    match clock.as_mut() {
        Some(this_clock) => {
            this_clock.interval = interval;
            this_clock.rebase(current_time, first);
        }
        None => *clock = Some(Clock::new(current_time, interval, first, 1)),
    }
}

fn effective_interval_us(asked_us: u32) -> Duration {
    let override_us = STARTUP_OVERRIDE_US.load(Ordering::Acquire);
    if override_us != 0 {
        return Duration::from_micros(override_us);
    }
    match asked_us {
        0 => SIXTIETH,
        micros => Duration::from_micros(u64::from(micros)),
    }
}

fn clock() -> MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|error| error.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    ensure_startup_override_initialized();
    let mut clock = clock();
    let interval = effective_interval_us(length);
    set_clock_interval(&mut clock, interval);
    drop(clock);
    tracing::info!(
        ?interval,
        asked_us = length,
        "frame interval: asked by the title"
    );
    S_OK
}

/// The clock's interval now (startup `VELO_FRAME_RATE` override or a sixtieth before the title set one).
#[cfg(test)]
pub(crate) fn clock_interval() -> Duration {
    ensure_inputs_initialized();
    let lock_guard = clock();
    schedule_for(
        lock_guard
            .as_ref()
            .map_or_else(fallback_title, |this_lock_guard| this_lock_guard.interval),
    )
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn begin_next() -> u64 {
    FRAME.fetch_add(1, Ordering::Relaxed) + 1
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(category: u32) -> &'static AtomicU64 {
    &LAST[(category as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), the wait, and the interval used for both.
fn next_tick(category: u32) -> Tick {
    ensure_inputs_initialized();
    let mut lock_guard = clock();
    let current_time = Instant::now();
    let or_insert_with =
        lock_guard.get_or_insert_with(|| Clock::new(current_time, fallback_title(), 0, 1));
    or_insert_with.next(
        current_time,
        schedule_for(or_insert_with.interval),
        last(category).load(Ordering::Relaxed),
    )
}

fn publish(category: u32, tick: &Tick) -> bool {
    let lock_guard = clock();
    let current = lock_guard
        .as_ref()
        .is_some_and(|this_lock_guard| this_lock_guard.generation == tick.generation);
    if current {
        last(category).fetch_max(tick.tick, Ordering::Relaxed);
    }
    current
}

#[cfg(test)]
thread_local! {
    static SLEPT: RefCell<Vec<(Duration, bool)>> = const { RefCell::new(Vec::new()) };
}

fn sleep_for(dur: Duration, unfocused: bool) {
    #[cfg(test)]
    SLEPT.with(|s| s.borrow_mut().push((dur, unfocused)));
    if unfocused {
        sleep_unfocused(dur);
    } else {
        sleep_precise(dur);
    }
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    category: u32,
    timeout_millis: u32,
    _list: *const u8,
    flag_bits: u32,
    token: *mut u64,
) -> HRESULT {
    velo_tracy::title_thread_name("title: waits for frame events");
    let _zones = submitzones::enter(Place::FrameWait);
    wait_for(category, timeout_millis, flag_bits, |frame| {
        // The title's frame as it begins one: the origin event's new token.
        velo_tracy::frame_mark_named!("title frame (origin event)");
        host::tick();
        cardmem::pressure_tick(frame);
        stall::start();
        reflex::submit_begin();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    })
}

fn wait_for(kind: u32, timeout_ms: u32, flags: u32, begin: impl FnOnce(u64)) -> HRESULT {
    let origin = kind == ORIGIN;
    let mut next = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    let is_blocking_wait = limit >= next.interval;
    // A poll: its time is up before the clock's next tick can come.
    let _timed = framewaits::call(if !is_blocking_wait {
        Call::EventPoll
    } else {
        Call::EventWait
    });
    let chosen_mode = pacing_mode();
    if !origin && is_blocking_wait && chosen_mode != PacingMode::Cap {
        let explicit = match PACING_TARGET_US.load(Ordering::Acquire) {
            0 => None,
            micros => Some(Duration::from_micros(micros)),
        };
        let current_time = Instant::now();
        let mut pacer = PACER.lock().unwrap_or_else(|error| error.into_inner());
        pacer.follow(next.generation);
        next.wait = pacer.pace_clamped(chosen_mode, current_time, next.interval, explicit, limit);
    } else if limit >= next.wait && next.tick > last(kind).load(Ordering::Relaxed) + 1 {
        // A blocking wait for an event that has happened since the last wait
        // for it ended (a frame took longer than a tick) ends at once, on the
        // tick that passed: sleeping on to the next one cost 17 ms of every
        // 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Polls (a
        // time-out shorter than a tick) answer as before.
        next.tick -= 1;
        next.wait = Duration::ZERO;
    }
    framewaits::slept(next.wait.min(limit).as_micros() as u64);
    host::heal_window_focus();
    let unfocused = unfocused_throttled();
    let hr = if next.wait > limit {
        sleep_for(limit, unfocused);
        TIMEOUT
    } else {
        sleep_for(next.wait, unfocused);
        publish(kind, &next);
        S_OK
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, next.wait.min(limit).as_micros() as u64);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        begin(frame);
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick = next.tick,
        wait_us = next.wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no frame records are kept. Report their unavailability to the caller.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    total: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !total.is_null() {
        // SAFETY: checked non-null.
        unsafe { total.write(0) };
    }
    S_FALSE
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn missing_frame_statistics_are_unavailable_and_leave_output_untouched() {
        let mut total = 1;
        let mut output = [0xa5; 64];
        let status = statistics(
            std::ptr::null(),
            1,
            0x11100,
            &mut total,
            output.as_mut_ptr(),
        );
        assert_eq!(status, S_FALSE);
        assert_eq!(total, 0);
        assert_eq!(output, [0xa5; 64]);
        let status = statistics(
            std::ptr::null(),
            1,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        assert_eq!(status, S_FALSE);
    }

    #[test]
    fn sleep_precise_zero_returns_immediately() {
        let now_result = Instant::now();
        for _ in 0..1000 {
            sleep_precise(Duration::ZERO);
        }
        assert!(now_result.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn sleep_precise_reaches_deadline() {
        let target = Duration::from_millis(5);
        let now_result = Instant::now();
        sleep_precise(target);
        let elapsed = now_result.elapsed();
        assert!(elapsed >= target, "woke early: {elapsed:?} < {target:?}");
    }

    pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn live_fps_override_persists_across_later_title_set_interval_calls() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let saved_frame = FRAME.load(Ordering::Relaxed);
        FRAME.store(100, Ordering::Relaxed);

        apply_live_fps(Some(1000));
        assert_eq!(effective_interval_us(16_667), Duration::from_micros(1_000));
        FRAME.store(205, Ordering::Relaxed);
        assert_eq!(
            effective_interval_us(16_667),
            Duration::from_micros(1_000),
            "live FPS override must remain active 100+ frames after a title SetFrameIntervalX"
        );
        apply_live_fps(Some(240));
        FRAME.store(500, Ordering::Relaxed);
        assert_eq!(effective_interval_us(16_667), Duration::from_micros(4_167));

        apply_live_fps(None);
        assert_eq!(effective_interval_us(16_667), Duration::from_micros(16_667));
        FRAME.store(saved_frame, Ordering::Relaxed);
    }

    #[test]
    fn startup_fps_override_persists_across_title_set_interval_until_cleared() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let saved_frame = FRAME.load(Ordering::Relaxed);
        assert_eq!(parse_env_fps(None), None);
        assert_eq!(parse_env_fps(Some("")), None);
        assert_eq!(parse_env_fps(Some("bad")), None);
        assert_eq!(parse_env_fps(Some("0")), Some(1000));
        assert_eq!(parse_env_fps(Some("unlimited")), Some(1000));
        assert_eq!(parse_env_fps(Some(" 240 ")), Some(240));
        assert_eq!(parse_env_fps(Some("9999")), None);

        FRAME.store(0, Ordering::Relaxed);
        apply_startup_fps(Some(240));
        assert_eq!(effective_interval_us(16_667), Duration::from_micros(4_167));
        assert_eq!(effective_interval_us(33_333), Duration::from_micros(4_167));
        FRAME.store(500, Ordering::Relaxed);
        assert_eq!(effective_interval_us(16_667), Duration::from_micros(4_167));

        apply_live_fps(Some(60));
        assert_eq!(effective_interval_us(33_333), Duration::from_micros(16_667));
        FRAME.store(510, Ordering::Relaxed);
        assert_eq!(effective_interval_us(16_667), Duration::from_micros(16_667));

        apply_live_fps(None);
        apply_startup_fps(None);
        FRAME.store(saved_frame, Ordering::Relaxed);
    }

    #[test]
    fn first_wait_uses_the_startup_cap_before_the_title_sets_an_interval() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        ensure_startup_override_initialized();
        // The environment path arms the override before a Clock exists.
        let old_clock = clock().take();
        let old_startup = STARTUP_OVERRIDE_US.swap(25_000, Ordering::Relaxed);
        let interval = next_tick(ORIGIN).interval;
        let stored = clock().as_ref().unwrap().interval;
        *clock() = old_clock;
        STARTUP_OVERRIDE_US.store(old_startup, Ordering::Relaxed);
        assert_eq!(stored, Duration::from_millis(25));
        let focused = WINDOW_FOCUSED.load(Ordering::Relaxed);
        assert_eq!(
            interval,
            interval_for_focus(stored, focused, unfocused_cap_us())
        );
    }

    #[test]
    fn a_vblank_hold_only_shortens_the_schedule_and_leaves_the_paced_interval_alone() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let old_clock = clock().replace(Clock::new(
            Instant::now(),
            Duration::from_micros(33_333),
            0,
            1,
        ));
        let old_override = PACING_OVERRIDE_NS.swap(0, Ordering::AcqRel);
        let focused = WINDOW_FOCUSED.swap(true, Ordering::AcqRel);
        let generation = clock().as_ref().unwrap().generation;

        hold_to_vblanks(Some(Duration::from_micros(33_300)));
        let retained = (
            clock_interval(),
            paced_interval(),
            next_tick(ORIGIN).interval,
            clock().as_ref().unwrap().generation,
        );
        hold_to_vblanks(Some(Duration::from_micros(40_000)));
        let longer = (clock_interval(), paced_interval());
        hold_to_vblanks(None);
        let released = (clock_interval(), paced_interval());

        *clock() = old_clock;
        PACING_OVERRIDE_NS.store(old_override, Ordering::Release);
        WINDOW_FOCUSED.store(focused, Ordering::Release);
        assert_eq!(
            retained,
            (
                Duration::from_micros(33_300),
                Duration::from_micros(33_333),
                Duration::from_micros(33_300),
                generation + 1
            )
        );
        assert_eq!(
            longer,
            (Duration::from_micros(33_333), Duration::from_micros(33_333))
        );
        assert_eq!(
            released,
            (Duration::from_micros(33_333), Duration::from_micros(33_333))
        );
    }

    #[test]
    fn a_vblank_hold_far_shorter_than_the_paced_interval_never_speeds_the_schedule_up() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let old_override = PACING_OVERRIDE_NS.swap(0, Ordering::AcqRel);
        let focused = WINDOW_FOCUSED.swap(true, Ordering::AcqRel);
        let old_clock = clock().take();
        let schedule = |title: Duration, hold: Option<Duration>| {
            *clock() = Some(Clock::new(Instant::now(), title, 0, 1));
            hold_to_vblanks(hold);
            let scheduled = clock_interval();
            hold_to_vblanks(None);
            scheduled
        };
        let thirty = Duration::from_nanos(33_333_333);
        let two_at_240 = Duration::from_nanos(8_325_000);
        let stale = schedule(thirty, Some(two_at_240));
        let matched = schedule(Duration::from_nanos(8_333_333), Some(two_at_240));
        let at_60 = schedule(thirty, Some(Duration::from_nanos(33_300_000)));
        let unlimited = schedule(Duration::from_millis(1), None);

        *clock() = old_clock;
        PACING_OVERRIDE_NS.store(old_override, Ordering::Release);
        WINDOW_FOCUSED.store(focused, Ordering::Release);
        assert_eq!(stale, thirty);
        assert_eq!(matched, two_at_240);
        assert_eq!(at_60, Duration::from_nanos(33_300_000));
        assert_eq!(unlimited, Duration::from_millis(1));
    }

    #[test]
    fn unfocused_fps_defaults_off_and_caps_interval_only_when_unfocused_and_explicitly_set() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        assert_eq!(parse_unfocused_fps(None), None);
        assert_eq!(parse_unfocused_fps(Some("")), None);
        assert_eq!(parse_unfocused_fps(Some("0")), None);
        assert_eq!(parse_unfocused_fps(Some("off")), None);
        assert_eq!(parse_unfocused_fps(Some("false")), None);
        assert_eq!(parse_unfocused_fps(Some("no")), None);
        assert_eq!(parse_unfocused_fps(Some("bad")), None);
        assert_eq!(parse_unfocused_fps(Some("9999")), None);
        assert_eq!(parse_unfocused_fps(Some(" 20 ")), Some(20));
        assert_eq!(parse_unfocused_fps(Some("15")), Some(15));
        assert_eq!(parse_unfocused_fps(Some("60")), Some(60));

        let fps60 = Duration::from_micros(16_667);
        let fps10 = Duration::from_micros(100_000);
        let cap20 = fps_to_interval_us(20);
        assert_eq!(cap20, 50_000);

        // Default cap == 0 never throttles when unfocused (protects unfocused benchmarks).
        assert_eq!(interval_for_focus(fps60, false, 0), fps60);
        // Focused window never throttles even when a cap is armed.
        assert_eq!(interval_for_focus(fps60, true, cap20), fps60);
        // Unfocused with explicit cap slows 60 FPS -> 20 FPS, never speeds up 10 FPS.
        assert_eq!(
            interval_for_focus(fps60, false, cap20),
            Duration::from_micros(50_000)
        );
        assert_eq!(interval_for_focus(fps10, false, cap20), fps10);

        // Live focus transitions update the tick interval cleanly and restore on refocus.
        apply_live_fps(Some(60));
        apply_unfocused_fps(None);
        set_window_focused(false);
        assert_eq!(next_tick(ORIGIN).interval, Duration::from_micros(16_667));
        assert!(!unfocused_throttled());

        apply_unfocused_fps(Some(20));
        assert_eq!(next_tick(ORIGIN).interval, Duration::from_micros(50_000));
        assert!(unfocused_throttled());

        set_window_focused(true);
        assert_eq!(next_tick(ORIGIN).interval, Duration::from_micros(16_667));
        assert!(!unfocused_throttled());

        apply_unfocused_fps(None);
        apply_live_fps(None);
    }

    #[test]
    fn pacing_override_floors_the_clock_and_feeds_the_title_pacers_as_their_one_sleep() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        apply_unfocused_fps(None);
        set_window_focused(true);
        apply_live_fps(Some(240));
        let title = Duration::from_micros(4_167);
        assert_eq!((clock_interval(), title_interval()), (title, title));

        let limit = Duration::from_nanos(14_545_455);
        set_pacing_override(Some(limit));
        assert_eq!((clock_interval(), title_interval()), (limit, title));
        let following = next_tick(ORIGIN);
        assert_eq!(following.interval, limit);
        assert!(following.wait <= limit);

        set_pacing_override(Some(Duration::from_micros(1_000)));
        assert_eq!(clock_interval(), title);

        set_pacing_override(Some(limit));
        let current_time = Instant::now();
        let mut steady = PacerState::default();
        assert_eq!(
            steady.pace_static(current_time, clock_interval(), None),
            Duration::ZERO
        );
        assert_eq!(
            steady.pace_static(current_time, clock_interval(), None),
            limit
        );
        let mut smooth = PacerState::default();
        assert_eq!(
            smooth.pace_smooth(current_time, clock_interval(), None),
            Duration::ZERO
        );
        assert_eq!(
            smooth.pace_smooth(current_time, clock_interval(), None),
            limit
        );

        set_pacing_override(None);
        assert_eq!((clock_interval(), title_interval()), (title, title));
        apply_live_fps(None);
    }

    #[test]
    fn pacing_env_parsers_handle_cap_smooth_static_and_fps() {
        assert_eq!(parse_pacing_mode(None), PacingMode::Cap);
        assert_eq!(parse_pacing_mode(Some("")), PacingMode::Cap);
        assert_eq!(parse_pacing_mode(Some("cap")), PacingMode::Cap);
        assert_eq!(parse_pacing_mode(Some(" SMOOTH ")), PacingMode::Smooth);
        assert_eq!(parse_pacing_mode(Some("Static")), PacingMode::Static);
        assert_eq!(parse_pacing_mode(Some("invalid")), PacingMode::Cap);

        assert_eq!(parse_pacing_fps_us(None), None);
        assert_eq!(parse_pacing_fps_us(Some("auto")), None);
        assert_eq!(parse_pacing_fps_us(Some("0")), None);
        assert_eq!(parse_pacing_fps_us(Some("-5")), None);
        assert_eq!(parse_pacing_fps_us(Some("9999")), None);
        assert_eq!(parse_pacing_fps_us(Some("40")), Some(25_000));
        assert_eq!(parse_pacing_fps_us(Some("59.94")), Some(16_683));
        assert_eq!(parse_pacing_fps_us(Some("60")), Some(16_667));
    }

    #[test]
    fn static_pacer_maintains_steady_interval_and_reanchors_after_late_frame() {
        let mut pacer = PacerState::default();
        let t0 = Instant::now();
        let cap_60 = Duration::from_micros(16_667);
        let explicit_40 = Some(Duration::from_micros(25_000));

        assert_eq!(pacer.pace_static(t0, cap_60, explicit_40), Duration::ZERO);
        assert_eq!(
            pacer.pace_static(t0 + Duration::from_millis(15), cap_60, explicit_40),
            Duration::from_millis(10)
        );
        assert_eq!(
            pacer.pace_static(t0 + Duration::from_millis(45), cap_60, explicit_40),
            Duration::from_millis(5)
        );
        assert_eq!(
            pacer.pace_static(t0 + Duration::from_millis(120), cap_60, explicit_40),
            Duration::ZERO
        );
        assert_eq!(
            pacer.pace_static(t0 + Duration::from_millis(130), cap_60, explicit_40),
            Duration::from_millis(15)
        );
        pacer.reset();
        assert_eq!(
            pacer.pace_static(t0, Duration::from_millis(50), explicit_40),
            Duration::ZERO
        );
        assert_eq!(
            pacer.pace_static(
                t0 + Duration::from_millis(10),
                Duration::from_millis(50),
                explicit_40
            ),
            Duration::from_millis(40)
        );
    }

    #[test]
    fn smooth_pacer_tracks_oscillating_load_with_bounded_slew_and_rejects_hitches() {
        let mut pacer = PacerState::default();
        let mut current_time = Instant::now();
        let cap_60 = Duration::from_micros(16_667);

        assert_eq!(
            pacer.pace_smooth(current_time, cap_60, None),
            Duration::ZERO
        );

        let mut padded_valley = false;
        let mut previous_target = pacer.smooth_target_us;
        for index in 0..16 {
            let work_millis = if index % 2 == 0 { 20 } else { 30 };
            current_time += Duration::from_millis(work_millis);
            let wait = pacer.pace_smooth(current_time, cap_60, None);
            let step = pacer.smooth_target_us - previous_target;
            assert!(
                step <= 2_000.01 && step >= -500.01,
                "step out of bounds: {step}"
            );
            if work_millis == 20 && !wait.is_zero() {
                padded_valley = true;
            }
            current_time += wait;
            previous_target = pacer.smooth_target_us;
        }
        assert!(
            padded_valley,
            "smooth pacer should pad fast valleys in oscillating load"
        );
        let settled = pacer.smooth_target_us;
        assert!(
            (21_000.0..=30_000.0).contains(&settled),
            "unexpected settled target: {settled}"
        );

        current_time += Duration::from_millis(500);
        assert_eq!(
            pacer.pace_smooth(current_time, cap_60, None),
            Duration::ZERO
        );
        assert!((pacer.smooth_target_us - settled).abs() < 1.0);

        for _ in 0..60 {
            current_time += Duration::from_millis(8);
            let wait = pacer.pace_smooth(current_time, cap_60, None);
            current_time += wait;
        }
        assert!(pacer.smooth_target_us >= 16_667.0 - 0.5);
        assert!(pacer.smooth_target_us <= 16_667.0 + 500.0);
    }

    #[test]
    fn paced_wait_clamps_to_timeout_limit_and_stays_anchored() {
        let mut pacer = PacerState::default();
        let t0 = Instant::now();
        let cap_60 = Duration::from_micros(16_667);
        let explicit_30 = Some(Duration::from_micros(33_333));
        let limit = Duration::from_millis(20);

        // Static mode: raw wait of ~28.3 ms clamps cleanly to 20 ms limit (never > limit).
        assert_eq!(
            pacer.pace_clamped(PacingMode::Static, t0, cap_60, explicit_30, limit),
            Duration::ZERO
        );
        let t1 = t0 + Duration::from_millis(5);
        let waited = pacer.pace_clamped(PacingMode::Static, t1, cap_60, explicit_30, limit);
        assert_eq!(waited, limit);
        // Next frame arriving 10 ms after release (t1 + limit + 10ms) waits ~23.3 ms -> clamped to limit.
        let t2 = t1 + waited + Duration::from_millis(25);
        let following = pacer.pace_clamped(PacingMode::Static, t2, cap_60, explicit_30, limit);
        assert!(following <= limit);
        assert_eq!(
            following,
            Duration::from_micros(33_333) - Duration::from_millis(25)
        );

        // Smooth mode: clamped wait never exceeds limit and anchors smooth_last at now + limit.
        pacer.reset();
        assert_eq!(
            pacer.pace_clamped(
                PacingMode::Smooth,
                t0,
                cap_60,
                Some(Duration::from_millis(50)),
                limit
            ),
            Duration::ZERO
        );
        let waited_smooth = pacer.pace_clamped(
            PacingMode::Smooth,
            t0 + Duration::from_millis(5),
            cap_60,
            Some(Duration::from_millis(50)),
            limit,
        );
        assert_eq!(waited_smooth, limit);
        assert_eq!(
            pacer.smooth_last,
            Some(t0 + Duration::from_millis(5) + limit)
        );
    }

    pub(crate) fn title_wait() -> (Duration, bool) {
        SLEPT.with(|s| s.borrow_mut().clear());
        assert_eq!(wait_for(2, 200, 0, |_| {}), S_OK);
        assert_eq!(wait_for(2, 200, 0, |_| {}), S_OK);
        SLEPT
            .with(|s| s.borrow_mut().pop())
            .expect("the title's wait is recorded")
    }

    pub(crate) fn calm_schedule() {
        set_pacing_override(None);
        apply_unfocused_fps(None);
        set_window_focused(true);
        apply_live_fps(None);
        apply_startup_fps(None);
    }

    fn run_at(
        clock: &Clock,
        mut current_time: Instant,
        interval: Duration,
        until: Duration,
        latest: &mut u64,
    ) -> Instant {
        let finish = current_time + until;
        while current_time < finish {
            let following = clock.next(current_time, interval, *latest);
            assert!(
                following.wait <= interval,
                "wait {:?} beyond {interval:?}",
                following.wait
            );
            current_time += following.wait;
            *latest = following.tick;
        }
        current_time
    }

    #[test]
    fn interval_change_after_a_minute_waits_one_interval_not_a_stall() {
        let fast = Duration::from_millis(1);
        let slow = Duration::from_millis(20);
        let minute = Duration::from_secs(61);
        let t0 = Instant::now();

        let mut clock = Clock::new(t0, fast, 0, 1);
        let mut latest = 0;
        let current_time = run_at(&clock, t0, fast, minute, &mut latest);
        assert!(latest >= 61_000);

        let unrebased = clock.next(current_time, slow, latest);
        assert!(
            unrebased.wait > Duration::from_secs(1_100),
            "control: {:?}",
            unrebased.wait
        );

        let earlier = clock.generation;
        clock.rebase(current_time, latest);
        assert_eq!(clock.generation, earlier + 1);
        let later = clock.next(current_time, slow, latest);
        assert_eq!(
            (later.tick, later.wait, later.generation),
            (latest + 1, slow, earlier + 1)
        );
        let current_time = run_at(&clock, current_time, slow, minute, &mut latest);

        let unrebased = clock.next(current_time, fast, latest);
        assert!(unrebased.wait <= fast);
        clock.rebase(current_time, latest);
        let later = clock.next(current_time, fast, latest);
        assert_eq!((later.tick, later.wait), (latest + 1, fast));
        run_at(&clock, current_time, fast, minute, &mut latest);
    }

    #[test]
    fn a_wait_from_an_older_generation_never_publishes_its_tick() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        calm_schedule();
        apply_live_fps(Some(1000));
        let stale = next_tick(2);
        set_pacing_override(Some(Duration::from_millis(20)));
        let earlier = last(2).load(Ordering::Relaxed);
        assert!(!publish(
            2,
            &Tick {
                tick: earlier + 50_000,
                ..stale
            }
        ));
        assert_eq!(last(2).load(Ordering::Relaxed), earlier);
        let renewed = next_tick(2);
        assert_ne!(renewed.generation, stale.generation);
        assert!(renewed.wait <= Duration::from_millis(20));
        assert!(publish(2, &renewed));
        assert_eq!(last(2).load(Ordering::Relaxed), renewed.tick);
        calm_schedule();
    }

    #[test]
    fn a_new_title_interval_retires_older_waits_and_an_unmoved_schedule_keeps_them() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        calm_schedule();
        apply_live_fps(Some(1000));
        let retained = next_tick(2);
        set_window_focused(false);
        set_window_focused(true);
        assert_eq!(next_tick(2).generation, retained.generation);
        assert!(publish(2, &retained));
        let stale = next_tick(2);
        apply_live_fps(Some(500));
        let renewed = next_tick(2);
        assert_ne!(renewed.generation, stale.generation);
        assert_eq!(renewed.interval, Duration::from_micros(2_000));
        assert!(!publish(2, &stale));
        calm_schedule();
    }

    #[test]
    fn override_flips_during_waits_never_stretch_a_wait_past_the_slow_interval() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        calm_schedule();
        apply_live_fps(Some(1000));
        SLEPT.with(|s| s.borrow_mut().clear());
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let flipper = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut slow = false;
                while !stop.load(Ordering::Relaxed) {
                    slow = !slow;
                    let millis = if slow { 20 } else { 1 };
                    set_pacing_override(Some(Duration::from_millis(millis)));
                    std::thread::sleep(Duration::from_millis(3));
                }
            })
        };
        let begun = Instant::now();
        let mut waits = 0;
        while begun.elapsed() < Duration::from_millis(600) {
            assert_eq!(wait_for(2, 100, 0, |_| {}), S_OK);
            waits += 1;
        }
        stop.store(true, Ordering::Relaxed);
        flipper.join().unwrap();
        let slept = SLEPT.with(|s| std::mem::take(&mut *s.borrow_mut()));
        assert_eq!(slept.len(), waits);
        let longest = slept.iter().map(|(d, _)| *d).max().unwrap_or_default();
        assert!(
            longest <= Duration::from_millis(20),
            "longest wait {longest:?}"
        );
        calm_schedule();
    }

    #[test]
    fn recorded_waits_follow_one_schedule_across_focus_pins_timeouts_and_tokens() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        calm_schedule();
        let limit = Duration::from_nanos(14_545_455);
        let unfocused = Duration::from_millis(50);
        apply_live_fps(Some(240));
        apply_unfocused_fps(Some(20));
        set_pacing_override(Some(limit));
        assert_eq!(title_schedule(), Duration::from_micros(4_167));
        SLEPT.with(|s| s.borrow_mut().clear());

        let take = || SLEPT.with(|s| std::mem::take(&mut *s.borrow_mut()));

        assert_eq!(
            wait_for(2, 100, 0, |_| panic!("flip begins no frame")),
            S_OK
        );
        assert_eq!(wait_for(2, 100, 0, |_| {}), S_OK);
        let flips = take();
        assert_eq!(flips.len(), 2);
        assert!(flips.iter().all(|&(item, slow)| item <= limit && !slow));
        assert!(flips[1].0 > Duration::from_micros(4_167));

        let frame = current();
        let mut began = None;
        assert_eq!(wait_for(ORIGIN, 100, 0, |f| began = Some(f)), S_OK);
        let first = began.expect("origin wait begins a frame");
        assert!(first > frame);
        assert!(take().iter().all(|&(item, slow)| item <= limit && !slow));

        let mut began = None;
        assert_eq!(
            wait_for(ORIGIN, 0, TOKEN_ON_TIMEOUT, |f| began = Some(f)),
            TIMEOUT
        );
        assert!(began.expect("token on time-out begins a frame") > first);
        assert_eq!(take(), vec![(Duration::ZERO, false)]);

        let mut began = None;
        assert_eq!(wait_for(ORIGIN, 0, 0, |f| began = Some(f)), TIMEOUT);
        assert_eq!(began, None);
        assert_eq!(take(), vec![(Duration::ZERO, false)]);

        assert_eq!(wait_for(2, 1, 0, |_| {}), TIMEOUT);
        assert_eq!(take(), vec![(Duration::from_millis(1), false)]);

        set_window_focused(false);
        assert_eq!(title_schedule(), unfocused);
        assert_eq!(clock_interval(), unfocused);
        assert_eq!(wait_for(2, 100, 0, |_| {}), S_OK);
        assert_eq!(wait_for(2, 100, 0, |_| {}), S_OK);
        let slow = take();
        assert!(slow.iter().all(|&(item, slow)| item <= unfocused && slow));
        assert!(slow[1].0 > limit);

        set_window_focused(true);
        assert_eq!(clock_interval(), limit);
        assert_eq!(wait_for(2, 100, 0, |_| {}), S_OK);
        assert!(take().iter().all(|&(item, slow)| item <= limit && !slow));
        calm_schedule();
    }
}
