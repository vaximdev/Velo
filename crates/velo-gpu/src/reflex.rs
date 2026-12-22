//! Reflex (NVIDIA's low latency mode): the driver holds the title's update
//! thread at the start of a game tick until the card can take the frame that
//! tick makes, so the frame's input is read as late as it can be and no
//! frame waits in the queue behind another.
//!
//! The driver needs two things from an application: a call in which it may
//! sleep, just before a frame's simulation reads its input, and markers that
//! say where a frame's simulation, its submission and its present begin and
//! end, each with the frame's number. The title has neither (a console has
//! no such driver), so the layer gives both from what it knows of the
//! title's frame:
//!
//! - The sleep and the simulation's markers stand around the title's
//!   in-game tick (`velo_game::hooks::Hooks::ingame_tick`), on its update
//!   thread: the tick runs the job graph that reads the pads, updates the
//!   game, then waits for the render thread and builds the frame's draws.
//! - The submission begins where the title's submit thread begins a frame
//!   (the origin event, [`crate::frame`]) and ends at its present; the
//!   present's markers stand around the layer's present of it. With frame
//!   generation that is where the frame is handed over: the driver puts the
//!   number on the swap chain's next present, whichever picture that shows.
//!
//! A frame's number is given at its tick and has to stand on its present,
//! which another thread makes a tick or two later. It goes there with the
//! frame, by the three places where the title hands a frame on:
//!
//! - The update thread flips the frame heaps once in the tick, when the
//!   render thread has finished the frame before and before it is let into
//!   this one ([`frame_built`]): the tick's number waits there for the
//!   render thread. A number still waiting from an earlier flip is of a
//!   frame the render thread never began.
//! - The render thread begins a frame by posting its token item to the
//!   submit thread ([`frame_posted`], `Hooks::post_frame_token`): the
//!   number joins a queue in the items' order, or with no number waiting
//!   (a frame no tick built: the loading screen) a new one does.
//! - The submit thread runs that item as the origin event and takes the
//!   queue's oldest number; the present that follows carries it.
//!
//! A tick that builds no frame (a change of the game's state) marks a
//! simulation whose number no present takes.
//!
//! The calls are NVAPI's (`nvapi64.dll`): the driver's own on Windows, and
//! under Proton dxvk-nvapi's, which hands them to vkd3d-proton's low latency
//! device (`VK_NV_low_latency2`). dxvk-nvapi numbers the frames anew in the
//! order it first sees each; vkd3d-proton takes the number 0 as none,
//! expects the presents' numbers to rise, and gives each submission the
//! lowest number of a simulation start above the last present's end. Numbers
//! from one counter, first marked at their ticks and presented in the ticks'
//! order, meet all of it; where frames of ticks and frames of none mix (into
//! and out of the loading screen) a present can come out of order, and
//! vkd3d-proton then leaves it without a number.
//!
//! The mode is asked for ([`set`]: off, on, or on with boost, which also
//! holds the card at its highest clock whatever the load) by the layer's
//! settings, at the start and from its menu while the title runs. What is
//! asked for is given to the driver by the title's thread that next comes
//! to a tick, an origin event or a present, so NVAPI is first called where
//! the host device is sure to be there, and is not loaded at all while the
//! mode stays off.

use crate::dlssfg;
use crate::host;
use crate::nvapi;
use crate::nvapi::ID_GET_LATENCY;
use crate::nvapi::ID_GET_SLEEP_STATUS;
use crate::nvapi::ID_SET_ASYNC_FRAME_MARKER;
use crate::outputrate;
use crate::pacing;
use crate::pacing::CapPlan;
use crate::pacing::FgCounts;
use crate::pacing::transitions;
use crate::present_queue;
use crate::slfg;
use crate::slfg::abi;
use crate::xefg;
use std::collections::VecDeque;
use std::env;
use std::ffi::c_void;
use std::mem;
use std::sync::MutexGuard;
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use velo_core::i18n;
use velo_core::phase;
use windows_sys::Win32;

use windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue;
use windows::core::Interface;

pub use crate::nvapi::{OutOfBandQueue, notify_out_of_band_queue};

/// NVAPI's functions, by their numbers for `nvapi_QueryInterface`.
const SET_SLEEP_MODE: u32 = 0xAC1C_A9E0;
const SLEEP: u32 = 0x852C_D1D2;
const SET_LATENCY_MARKER: u32 = 0xD998_4C05;
const SET_ASYNC_FRAME_MARKER: u32 = ID_SET_ASYNC_FRAME_MARKER;
const GET_LATENCY: u32 = ID_GET_LATENCY;
const GET_SLEEP_STATUS: u32 = ID_GET_SLEEP_STATUS;

/// `NV_SET_SLEEP_MODE_PARAMS_V1`.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    /// The shortest frame the driver's sleep allows, 0 for no limit.
    minimum_interval_us: u32,
    use_markers: u8,
    use_min_queue_time: u8,
    reserved: [u8; 30],
}

/// `NV_LATENCY_MARKER_PARAMS_V1`.
#[repr(C)]
struct Marker {
    version: u32,
    frame: u64,
    kind: u32,
    reserved0: u64,
    reserved: [u8; 56],
}

/// `NV_ASYNC_FRAME_MARKER_PARAMS_V1` for `NvAPI_D3D12_SetAsyncFrameMarker` (`0x13c98f73`).
#[repr(C)]
struct AsyncMarker {
    version: u32,
    frame: u64,
    kind: u32,
    present_frame: u64,
    reserved: [u8; 56],
}

/// `NV_GET_SLEEP_STATUS_PARAMS_V1` for `NvAPI_D3D_GetSleepStatus` (`0xaef96ca1`, 136 B / `0x0001_0088`).
#[repr(C)]
pub(crate) struct SleepStatus {
    pub(crate) version: u32,
    pub(crate) low_latency_mode: u8,
    pub(crate) fs_vrr: u8,
    pub(crate) cpl_vsync_on: u8,
    pub(crate) sleep_interval_us: u32,
    pub(crate) use_game_sleep: u8,
    pub(crate) fullscreen_iflip: u8,
    pub(crate) fg_multiplier: u8,
    pub(crate) dfg_control: u8,
    pub(crate) dfg_frame_time_target_us: u32,
    pub(crate) reserved: [u8; 114],
}

/// Per-frame entry inside `NV_LATENCY_RESULT_PARAMS` (64-frame ring).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct FrameReport {
    pub(crate) frame: u64,
    pub(crate) input_sample: u64,
    pub(crate) simulation_start: u64,
    pub(crate) simulation_end: u64,
    pub(crate) submit_start: u64,
    pub(crate) submit_end: u64,
    pub(crate) present_start: u64,
    pub(crate) present_end: u64,
    pub(crate) driver_start: u64,
    pub(crate) driver_end: u64,
    pub(crate) os_queue_start: u64,
    pub(crate) os_queue_end: u64,
    pub(crate) gpu_start: u64,
    pub(crate) gpu_end: u64,
    pub(crate) gpu_active_us: u32,
    pub(crate) gpu_frame_us: u32,
    pub(crate) camera_constructed: u64,
    pub(crate) cross_adapter_copy_us: u32,
    pub(crate) generated_frame_us: u32,
    pub(crate) reserved: [u8; 104],
}

/// `NV_LATENCY_RESULT_PARAMS` v1 (`NvAPI_D3D_GetLatency`, `0x1a587f9c`).
#[repr(C)]
pub(crate) struct LatencyResult {
    pub(crate) version: u32,
    pub(crate) frames: [FrameReport; 64],
    pub(crate) reserved: [u8; 32],
}

const _: () = assert!(
    size_of::<SleepMode>() == 44
        && size_of::<Marker>() == 88
        && size_of::<AsyncMarker>() == 88
        && size_of::<SleepStatus>() == 136
        && size_of::<FrameReport>() == 240
        && size_of::<LatencyResult>() == 15_400
);

/// A structure's version word: its size, and version 1 above it.
const fn version<T>() -> u32 {
    size_of::<T>() as u32 | 1 << 16
}

/// `NV_LATENCY_MARKER_TYPE` (synchronous device/PCL markers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Kind {
    SimulationStart = 0,
    SimulationEnd = 1,
    SubmitStart = 2,
    SubmitEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
    PcLatencyPing = 8,
}

/// `NV_LATENCY_MARKER_TYPE` async out-of-band queue markers (`9..=12`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum AsyncKind {
    OutOfBandRenderSubmitStart = 9,
    OutOfBandRenderSubmitEnd = 10,
    OutOfBandPresentStart = 11,
    OutOfBandPresentEnd = 12,
}

type AsyncMarkerFn = unsafe extern "C" fn(*mut c_void, *mut AsyncMarker) -> i32;
type GetLatencyFn = unsafe extern "C" fn(*mut c_void, *mut LatencyResult) -> i32;
type GetSleepStatusFn = unsafe extern "C" fn(*mut c_void, *mut SleepStatus) -> i32;

struct Api {
    /// Through Streamline (`crate::slfg`, whose frame generation needs its
    /// Reflex): the NVAPI fields are not used.
    streamline: bool,
    /// The host device (it lives as long as the process), as NVAPI takes it.
    device: usize,
    set_sleep_mode: unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
    sleep: unsafe extern "C" fn(*mut c_void) -> i32,
    marker: unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
    async_marker: Option<AsyncMarkerFn>,
    get_latency: Option<GetLatencyFn>,
    get_sleep_status: Option<GetSleepStatusFn>,
}

/// What the driver's low latency mode is asked to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Mode {
    Off = 0,
    On = 1,
    /// On, and the card held at its highest clock.
    Boost = 2,
}

/// NVAPI's calls, or why there are none; looked for when the mode is first
/// asked to be on.
static API: OnceLock<Result<Api, String>> = OnceLock::new();
/// The mode asked for, the one last given to the driver (`NONE` before the
/// first), and whether the driver has the mode on.
static WANTED: AtomicU8 = AtomicU8::new(Mode::On as u8);
static GIVEN: AtomicU64 = AtomicU64::new(NONE);
static ACTIVE: AtomicBool = AtomicBool::new(false);
const NONE: u64 = u64::MAX;
static LIMITER_REFUSED: AtomicBool = AtomicBool::new(false);
static SLEEP_REFUSED: AtomicBool = AtomicBool::new(false);
static SLEEP_REFUSALS: AtomicU32 = AtomicU32::new(0);
static RESET: AtomicBool = AtomicBool::new(false);
static TICKS: AtomicU64 = AtomicU64::new(0);
static APPLIED: AtomicU64 = AtomicU64::new(0);

const BACKEND_UNLOADED: u8 = 0;
const BACKEND_NVAPI: u8 = 1;
const BACKEND_STREAMLINE: u8 = 3;
const EPOCH_MASK: u64 = (1 << 24) - 1;
const SLEEP_REFUSALS_TO_LATCH: u32 = 3;
const CLEAR_RETRIES: u8 = 3;
const CLEAR_RETRY_TICKS: u64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Setting {
    mode: u8,
    backend: u8,
    interval_us: u32,
}

impl Setting {
    const fn key(self) -> u64 {
        (self.mode as u64 & 0xF) | (self.backend as u64 & 0xF) << 4 | (self.interval_us as u64) << 8
    }

    const fn on(self) -> bool {
        self.mode != Mode::Off as u8
    }

    const fn cleared(self) -> Self {
        Self {
            interval_us: 0,
            ..self
        }
    }

    fn same(self, another: Self, rebind: bool) -> bool {
        self.mode == another.mode
            && self.interval_us == another.interval_us
            && (!rebind || self.backend == another.backend)
    }
}

const fn key_mode(lookup_key: u64) -> u8 {
    (lookup_key & 0xF) as u8
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Driver {
    accepted: Option<Setting>,
    attempted: Option<Setting>,
    stuck: Option<Setting>,
    retries: u8,
    retry_at: u64,
    limiter_refused: bool,
    refused: bool,
}

impl Driver {
    const fn new() -> Self {
        Self {
            accepted: None,
            attempted: None,
            stuck: None,
            retries: 0,
            retry_at: 0,
            limiter_refused: false,
            refused: false,
        }
    }

    fn active(&self) -> bool {
        self.accepted.is_some_and(Setting::on)
    }

    fn held_interval_us(&self) -> u32 {
        let accepted = self
            .accepted
            .map_or(0, |this_accepted| this_accepted.interval_us);
        self.stuck
            .map_or(accepted, |this_stuck| this_stuck.interval_us.max(accepted))
    }

    fn held(&self) -> (u8, u32) {
        (
            self.accepted
                .map_or(BACKEND_UNLOADED, |this_accepted| this_accepted.backend),
            self.held_interval_us(),
        )
    }

    fn give(
        &mut self,
        setting: Setting,
        rebind: bool,
        tick: u64,
        send: &mut dyn FnMut(Setting) -> i32,
    ) -> bool {
        let earlier = *self;
        if self.retry_stuck(tick, send) && self.attempted != self.accepted {
            self.attempted = None;
        }
        if self
            .attempted
            .is_none_or(|this_attempted| !this_attempted.same(setting, rebind))
        {
            let released = !rebind || self.release_old_provider(setting, tick, send);
            let landing = if released { setting } else { setting.cleared() };
            if self
                .attempted
                .is_none_or(|this_attempted| !this_attempted.same(landing, rebind))
            {
                self.attempted = Some(landing);
                self.apply(landing, tick, send);
            }
        }
        (self.accepted, self.stuck, self.limiter_refused)
            != (earlier.accepted, earlier.stuck, earlier.limiter_refused)
    }

    fn reset(&mut self, tick: u64, send: &mut dyn FnMut(Setting) -> i32) {
        if let Some(retained) = self
            .accepted
            .filter(|this_accepted| this_accepted.interval_us != 0)
        {
            self.clear(retained, tick, send);
        }
        self.attempted = None;
        self.limiter_refused = false;
    }

    fn retry_stuck(&mut self, tick: u64, send: &mut dyn FnMut(Setting) -> i32) -> bool {
        let Some(stuck) = self.stuck else {
            return false;
        };
        if self.retries >= CLEAR_RETRIES || tick < self.retry_at {
            return false;
        }
        self.retries += 1;
        self.clear(stuck, tick, send)
    }

    fn clear(
        &mut self,
        retained: Setting,
        tick: u64,
        send: &mut dyn FnMut(Setting) -> i32,
    ) -> bool {
        let zero = self
            .attempted
            .filter(|this_attempted| {
                this_attempted.backend == retained.backend && this_attempted.interval_us == 0
            })
            .unwrap_or(retained.cleared());
        if send(zero) == 0 {
            if self
                .accepted
                .is_some_and(|this_accepted| this_accepted.backend == retained.backend)
            {
                self.accepted = Some(zero);
            }
            self.stuck = None;
            self.retries = 0;
            true
        } else {
            if self.stuck.is_none() {
                self.retries = 0;
            }
            self.stuck = Some(retained);
            self.retry_at = tick + CLEAR_RETRY_TICKS;
            false
        }
    }

    fn release_old_provider(
        &mut self,
        setting: Setting,
        tick: u64,
        send: &mut dyn FnMut(Setting) -> i32,
    ) -> bool {
        match self.accepted {
            Some(previous)
                if previous.backend != setting.backend
                    && previous.backend != BACKEND_UNLOADED
                    && previous.interval_us != 0
                    && self
                        .stuck
                        .is_none_or(|this_stuck| this_stuck.backend != previous.backend) =>
            {
                self.clear(previous, tick, send)
            }
            _ => self
                .stuck
                .is_none_or(|this_stuck| this_stuck.backend == setting.backend),
        }
    }

    fn accept(&mut self, setting: Setting) {
        if self
            .stuck
            .is_some_and(|this_stuck| this_stuck.backend == setting.backend)
        {
            self.stuck = None;
            self.retries = 0;
        }
        self.accepted = Some(setting);
    }

    fn apply(&mut self, setting: Setting, tick: u64, send: &mut dyn FnMut(Setting) -> i32) {
        self.refused = false;
        if send(setting) == 0 {
            self.limiter_refused &= setting.interval_us == 0;
            self.accept(setting);
            return;
        }
        if setting.interval_us != 0 {
            self.limiter_refused = true;
            if send(setting.cleared()) == 0 {
                self.accept(setting.cleared());
                return;
            }
        }
        self.refused = true;
        if let Some(retained) = self.accepted.filter(|this_accepted| {
            this_accepted.backend == setting.backend
                && this_accepted.interval_us != 0
                && this_accepted.interval_us != setting.interval_us
        }) {
            self.stuck = Some(retained);
            self.retries = 0;
            self.retry_at = tick + CLEAR_RETRY_TICKS;
        }
    }
}

static DRIVER: Mutex<Driver> = Mutex::new(Driver::new());

fn backend() -> u8 {
    #[cfg(test)]
    if let Some(alive) = testing::LIVE_BACKEND.get() {
        return alive;
    }
    let loaded = match API.get() {
        Some(Ok(api)) => Some(api.streamline),
        _ => None,
    };
    backend_from(loaded, slfg::reflex_ready(), pacing::active())
}

fn backend_from(loaded: Option<bool>, sl_ready: bool, paced: bool) -> u8 {
    match loaded {
        Some(true) => BACKEND_STREAMLINE,
        Some(false) if paced && sl_ready => BACKEND_UNLOADED,
        Some(false) => BACKEND_NVAPI,
        None => BACKEND_UNLOADED,
    }
}

fn routed(published: u8, alive: u8) -> Option<u8> {
    (published == alive && published != BACKEND_UNLOADED).then_some(published)
}

fn call_backend() -> Option<u8> {
    let alive = backend();
    if !pacing::active() {
        return Some(alive);
    }
    let published = applied().setting.backend;
    let route = routed(published, alive);
    BACKEND_MISMATCH.store(route.is_none(), Relaxed);
    route
}

static BACKEND_MISMATCH: AtomicBool = AtomicBool::new(false);

fn backend_name(backend: u8) -> &'static str {
    match backend {
        BACKEND_NVAPI => "nvapi",
        BACKEND_STREAMLINE => "streamline",
        _ => "unloaded",
    }
}

fn wanted_setting(chosen_mode: u8, interval_us: u32) -> Setting {
    Setting {
        mode: chosen_mode,
        backend: backend(),
        interval_us: if chosen_mode == Mode::Off as u8 {
            0
        } else {
            interval_us
        },
    }
}

fn given_mode() -> Option<u8> {
    let given = GIVEN.load(Relaxed);
    (given != NONE).then(|| key_mode(given))
}

/// Asks for `mode`, from any thread at any time.
pub fn set(chosen_mode: Mode) {
    WANTED.store(chosen_mode as u8, Relaxed);
}

/// For the settings menu: how the mode stands now.
pub fn status() -> String {
    let desired = wanted_now();
    if given_mode() != Some(desired) {
        return i18n::text("status.reflex_next_frame").to_owned();
    }
    match API.get() {
        Some(Err(reason)) if desired != Mode::Off as u8 => {
            i18n::format("status.not_there", &[reason])
        }
        _ if desired != Mode::Off as u8 && !ACTIVE.load(Relaxed) => {
            i18n::text("status.reflex_refused").to_owned()
        }
        _ => String::new(),
    }
}

/// Opt-in override (`VELO_REFLEX_WITH_XEFG=1`) to keep raw NVAPI Reflex active
/// alongside Intel XeSS Frame Generation's XeLL pacer.
fn reflex_with_xefg() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("VELO_REFLEX_WITH_XEFG")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("1" | "on" | "ON" | "true" | "TRUE" | "yes" | "YES")
        )
    })
}

/// The mode asked for:
/// - While Intel XeSS FG is active (running its own XeLL pacer on a proxy swap
///   chain), pause raw NVAPI Reflex so the two sleepers do not fight over
///   mismatched DXGI present counts (`VELO_REFLEX_WITH_XEFG=1` overrides).
/// - At least on while Streamline generates frames, which needs Reflex.
fn wanted_now() -> u8 {
    let desired = WANTED.load(Relaxed);
    if xefg::on() && !reflex_with_xefg() {
        if desired != Mode::Off as u8 {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::info!(
                    "Reflex: paused while XeSS frame generation uses Intel XeLL (set VELO_REFLEX_WITH_XEFG=1 to force both)"
                );
            }
        }
        return Mode::Off as u8;
    }
    if desired == Mode::Off as u8 && slfg::live() && dlssfg::asked_count() != 0 {
        Mode::On as u8
    } else {
        desired
    }
}

fn api() -> Option<&'static Api> {
    if pacing::active() {
        return applied_api();
    }
    let desired = wanted_now();
    if given_mode() != Some(desired) {
        give(desired, 0, false);
    }
    if ACTIVE.load(Relaxed) {
        API.get()?.as_ref().ok()
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Applied {
    setting: Setting,
    epoch: u64,
}

impl Applied {
    const fn pack(self) -> u64 {
        self.setting.key() | (self.epoch & EPOCH_MASK) << 40
    }

    const fn unpack(number: u64) -> Self {
        Self {
            setting: Setting {
                mode: (number & 0xF) as u8,
                backend: (number >> 4 & 0xF) as u8,
                interval_us: (number >> 8) as u32,
            },
            epoch: number >> 40,
        }
    }
}

fn applied() -> Applied {
    Applied::unpack(APPLIED.load(Acquire))
}

fn applied_api() -> Option<&'static Api> {
    if applied().setting.on() {
        API.get()?.as_ref().ok()
    } else {
        None
    }
}

fn publish_applied(epoch: u64) {
    let accepted = DRIVER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .accepted;
    let setting = accepted.unwrap_or(Setting {
        mode: Mode::Off as u8,
        backend: BACKEND_UNLOADED,
        interval_us: 0,
    });
    APPLIED.store(Applied { setting, epoch }.pack(), Release);
}

/// Gives the mode asked for to the driver: one thread at a time.
#[cold]
fn give(chosen_mode: u8, interval_us: u32, rebind: bool) -> bool {
    let mut driver = DRIVER.lock().unwrap_or_else(PoisonError::into_inner);
    let api = if chosen_mode != Mode::Off as u8 {
        Some(API.get_or_init(load))
    } else {
        API.get()
    };
    let expected = wanted_setting(chosen_mode, interval_us);
    let earlier = *driver;
    let modified = driver.give(expected, rebind, TICKS.load(Relaxed), &mut |s| {
        send_to(api, s)
    });
    publish_driver(&driver, &earlier, expected, api);
    modified
}

fn reset_driver() {
    let mut driver = DRIVER.lock().unwrap_or_else(PoisonError::into_inner);
    let api = API.get();
    let earlier = *driver;
    driver.reset(TICKS.load(Relaxed), &mut |s| send_to(api, s));
    let expected = driver.accepted.unwrap_or(Setting {
        mode: Mode::Off as u8,
        backend: BACKEND_UNLOADED,
        interval_us: 0,
    });
    publish_driver(&driver, &earlier, expected, api);
    revoke_driver_credit();
    SLEEP_REFUSED.store(false, Relaxed);
    SLEEP_REFUSALS.store(0, Relaxed);
    CPU_BYPASS_ACTIVE.store(false, Relaxed);
    if let Ok(mut bypass) = CPU_BYPASS_STATE.lock() {
        bypass.reset();
    }
}

#[inline(never)]
pub(crate) fn provider_reset() {
    if pacing::active() {
        RESET.store(true, Relaxed);
        revoke_driver_credit();
    }
}

fn publish_driver(
    driver: &Driver,
    earlier: &Driver,
    want: Setting,
    api: Option<&Result<Api, String>>,
) {
    if driver.held() != earlier.held() {
        revoke_driver_credit();
    }
    LIMITER_REFUSED.store(driver.limiter_refused, Relaxed);
    ACTIVE.store(driver.active(), Relaxed);
    GIVEN.store(driver.attempted.map_or(NONE, Setting::key), Relaxed);
    if driver.attempted != earlier.attempted {
        match api {
            Some(Err(why)) if want.on() => tracing::info!("Reflex: not available: {why}"),
            Some(Ok(_)) if driver.refused => tracing::warn!(
                "Reflex: NvAPI_D3D_SetSleepMode refused the low latency mode (status -3: the driver has none)"
            ),
            Some(Ok(_)) if driver.active() => tracing::info!(
                boost = want.mode == Mode::Boost as u8,
                "Reflex: low latency mode on; the update thread sleeps before each game tick for as long as the driver says"
            ),
            Some(Ok(_)) => tracing::info!("Reflex: low latency mode off"),
            _ => {}
        }
    }
    if driver.limiter_refused && !earlier.limiter_refused {
        tracing::warn!(
            interval_us = want.interval_us,
            "fg_cap: the driver refused the Reflex frame limit; the mode is given without it and the frame clock paces the cap"
        );
    }
    match (earlier.stuck, driver.stuck) {
        (None, Some(stuck)) => tracing::warn!(
            interval_us = stuck.interval_us,
            backend = backend_name(stuck.backend),
            retries = CLEAR_RETRIES,
            "fg_cap degraded: the driver refused to clear its Reflex frame limit; the Reflex sleep is skipped while it is held, the frame clock paces the cap and the clear is retried"
        ),
        (Some(stuck), None) => tracing::info!(
            backend = backend_name(stuck.backend),
            "fg_cap: the Reflex frame limit is cleared"
        ),
        _ => {}
    }
}

fn parse_use_markers(value: Option<&str>) -> u8 {
    u8::from(parse_sleep_enabled(value))
}

fn use_markers_flag() -> u8 {
    static USE_MARKERS: OnceLock<u8> = OnceLock::new();
    *USE_MARKERS.get_or_init(|| {
        let use_markers = parse_use_markers(env::var("VELO_REFLEX_USE_MARKERS").ok().as_deref());
        if use_markers == 0 {
            tracing::info!("Reflex: bUseMarkersToOptimize=0 (VELO_REFLEX_USE_MARKERS=0)");
        }
        use_markers
    })
}

fn sleep_mode(enabled: bool, boost: bool, interval_us: u32) -> SleepMode {
    SleepMode {
        version: version::<SleepMode>(),
        low_latency: u8::from(enabled),
        boost: u8::from(boost),
        minimum_interval_us: interval_us,
        use_markers: use_markers_flag(),
        use_min_queue_time: 0,
        reserved: [0; 30],
    }
}

const fn streamline_mode(enabled: bool, boost: bool) -> u32 {
    enabled as u32 + boost as u32
}

type SetSleepMode = unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32;

fn nvapi_set(set_sleep_mode: SetSleepMode, device: usize, setting: Setting) -> i32 {
    let mut chosen_mode = sleep_mode(
        setting.on(),
        setting.mode == Mode::Boost as u8,
        setting.interval_us,
    );
    // SAFETY: the host device and a structure of the version it names. The
    // mode is the device's: a swap chain made later takes it.
    let status = unsafe { set_sleep_mode(device as *mut c_void, &mut chosen_mode) };
    note_refused("NvAPI_D3D_SetSleepMode", status, &SLEEP_MODE_STATUS_SAID);
    status
}

static SLEEP_MODE_STATUS_SAID: AtomicI32 = AtomicI32::new(0);
static SLEEP_STATUS_SAID: AtomicI32 = AtomicI32::new(0);
static MARKER_STATUS_SAID: AtomicI32 = AtomicI32::new(0);
static ASYNC_STATUS_SAID: AtomicI32 = AtomicI32::new(0);

fn note_refused(call: &'static str, status: i32, said: &AtomicI32) {
    if status != 0 && said.swap(status, Relaxed) != status {
        tracing::warn!(call, status, "Reflex: NVAPI refused a call (NvAPI_Status)");
    }
}

const ASYNC_REFUSALS_BEFORE_OFF: u64 = 64;

fn async_markers_give_up(refused_in_a_row: u64, ever_accepted: bool) -> bool {
    !ever_accepted && refused_in_a_row >= ASYNC_REFUSALS_BEFORE_OFF
}

static ASYNC_REFUSED: AtomicU64 = AtomicU64::new(0);
static ASYNC_REFUSED_IN_A_ROW: AtomicU64 = AtomicU64::new(0);
static ASYNC_EVER_ACCEPTED: AtomicBool = AtomicBool::new(false);
static ASYNC_OFF: AtomicBool = AtomicBool::new(false);

fn note_async_status(status: i32) {
    if status == 0 {
        ASYNC_EVER_ACCEPTED.store(true, Relaxed);
        ASYNC_REFUSED_IN_A_ROW.store(0, Relaxed);
        return;
    }
    ASYNC_REFUSED.fetch_add(1, Relaxed);
    note_refused(
        "NvAPI_D3D12_SetAsyncFrameMarker",
        status,
        &ASYNC_STATUS_SAID,
    );
    let in_a_row = ASYNC_REFUSED_IN_A_ROW.fetch_add(1, Relaxed) + 1;
    if async_markers_give_up(in_a_row, ASYNC_EVER_ACCEPTED.load(Relaxed))
        && !ASYNC_OFF.swap(true, Relaxed)
    {
        tracing::warn!(
            status,
            in_a_row,
            "Reflex: the driver refused every NvAPI_D3D12_SetAsyncFrameMarker on the present queue; async markers stop, PCL ETW markers and the out-of-band queue stay"
        );
    }
}

static LOW_LATENCY_REASSERTS: AtomicU32 = AtomicU32::new(0);
const LOW_LATENCY_REASSERTS_MAX: u32 = 3;

fn reassert_low_latency(status: Option<(bool, bool, bool, u32)>) {
    if status.is_none_or(|this_status| this_status.0) || !ACTIVE.load(Relaxed) {
        return;
    }
    let Some(Ok(api)) = API.get() else { return };
    if api.streamline {
        return;
    }
    let attempt = LOW_LATENCY_REASSERTS.fetch_add(1, Relaxed);
    if attempt >= LOW_LATENCY_REASSERTS_MAX {
        return;
    }
    let Some(code) = resend_accepted_nvapi(&DRIVER, |setting| {
        nvapi_set(api.set_sleep_mode, api.device, setting)
    }) else {
        return;
    };
    if code == 0 {
        ASYNC_REFUSED_IN_A_ROW.store(0, Relaxed);
        ASYNC_OFF.store(false, Relaxed);
    }
    tracing::warn!(
        code,
        attempt = attempt + 1,
        "Reflex: GetSleepStatus reports low latency mode off although the driver took it; NvAPI_D3D_SetSleepMode given again"
    );
}

fn resend_accepted_nvapi(driver: &Mutex<Driver>, send: impl FnOnce(Setting) -> i32) -> Option<i32> {
    let driver = driver.lock().unwrap_or_else(PoisonError::into_inner);
    let setting = driver
        .accepted
        .filter(|this_accepted| this_accepted.backend == BACKEND_NVAPI && this_accepted.on())?;
    Some(send(setting))
}

fn send_to(api: Option<&Result<Api, String>>, setting: Setting) -> i32 {
    match api {
        Some(Ok(api)) => send(api, setting),
        _ => {
            if setting.on() {
                -1
            } else {
                0
            }
        }
    }
}

fn send(api: &Api, setting: Setting) -> i32 {
    route(setting, api.streamline, slfg::reflex_set, |s| {
        nvapi_set(api.set_sleep_mode, api.device, s)
    })
}

fn route(
    setting: Setting,
    streamline: bool,
    sl: fn(u32, u32) -> i32,
    nvapi: impl FnOnce(Setting) -> i32,
) -> i32 {
    let chosen_mode = streamline_mode(setting.on(), setting.mode == Mode::Boost as u8);
    match setting.backend {
        BACKEND_STREAMLINE if streamline => sl(chosen_mode, setting.interval_us),
        BACKEND_NVAPI if !streamline => nvapi(setting),
        _ if setting.on() => -1,
        _ => 0,
    }
}

struct Limiter {
    mode: u8,
    sleeps: bool,
    title_pacer_idle: bool,
    refused: bool,
    api_failed: bool,
    given: Option<u8>,
    active: bool,
}

fn can_limit(limiter: Limiter) -> bool {
    limiter.mode != Mode::Off as u8
        && limiter.sleeps
        && limiter.title_pacer_idle
        && !limiter.refused
        && !limiter.api_failed
        && !(limiter.given == Some(limiter.mode) && !limiter.active)
}

fn reflex_can_limit(chosen_mode: u8) -> bool {
    can_limit(Limiter {
        mode: chosen_mode,
        sleeps: sleep_enabled() && !SLEEP_REFUSED.load(Relaxed),
        title_pacer_idle: crate::frame::pacing_mode() == crate::frame::PacingMode::Cap,
        refused: LIMITER_REFUSED.load(Relaxed),
        api_failed: matches!(API.get(), Some(Err(_))),
        given: given_mode(),
        active: ACTIVE.load(Relaxed),
    })
}

fn generator_name() -> &'static str {
    if xefg::on() {
        "xefg"
    } else if slfg::live() {
        "dlss_sl"
    } else if dlssfg::running().is_some() {
        "other"
    } else {
        "none"
    }
}

fn generated_counts() -> FgCounts {
    if slfg::live() {
        let fg = pacing::fg();
        let requested = if dlssfg::asked_count() == 0 {
            0
        } else {
            fg.requested
        };
        FgCounts { requested, ..fg }
    } else {
        let generated = dlssfg::generated_each();
        FgCounts {
            requested: generated,
            accepted: generated,
            dynamic: false,
        }
    }
}

fn observed(chosen_mode: u8) -> crate::pacing::Observed {
    let fg = generated_counts();
    crate::pacing::Observed {
        refresh: pacing::refresh(),
        requested_generated: fg.requested,
        confirmed_generated: fg.accepted,
        vendor_pacer: xefg::on(),
        dynamic_target: fg.dynamic,
        reflex_can_limit: reflex_can_limit(chosen_mode),
        title_interval_ns: u64::try_from(crate::frame::title_schedule().as_nanos())
            .unwrap_or(u64::MAX),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pace {
    sleep: bool,
    clock: Option<Duration>,
    armed: u32,
    slept: u32,
}

fn pace(chosen_plan: &CapPlan, held_us: u32, stuck: bool, sleeps: bool, title: Duration) -> Pace {
    use crate::pacing::Owner;
    let driver_paces =
        sleeps && !stuck && held_us != 0 && held_us == chosen_plan.reflex_interval_us();
    let sleep = sleeps && (held_us == 0 || driver_paces);
    let clock = match (chosen_plan.owner, chosen_plan.resolved) {
        (Owner::Reflex | Owner::FallbackClock, Ok(r)) if !driver_paces => {
            Some(Duration::from_nanos(r.fallback_ns))
        }
        _ => None,
    };
    let ns = |duration: Duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
    let by_driver = if driver_paces {
        u64::from(held_us) * 1000
    } else {
        0
    };
    let enforced = ns(title).max(clock.map_or(0, ns));
    let armed = pacing::armed_generated(chosen_plan, enforced);
    Pace {
        sleep,
        clock,
        armed,
        slept: pacing::armed_generated(chosen_plan, enforced.max(by_driver)),
    }
}

static DRIVER_SLEEPS: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SleepArm {
    backend: u8,
    limit_us: u32,
    armed: u32,
    slept: u32,
}

static SLEEP_ARM: Mutex<SleepArm> = Mutex::new(SleepArm {
    backend: BACKEND_UNLOADED,
    limit_us: 0,
    armed: 0,
    slept: 0,
});
static SLEEP_LANDED: Mutex<Option<(u8, u32)>> = Mutex::new(None);
static SLEEP_EPOCH: AtomicU64 = AtomicU64::new(0);

fn enforce(chosen_plan: &CapPlan, driver: &Driver) -> Pace {
    let sleeps = sleep_enabled() && !SLEEP_REFUSED.load(Relaxed);
    let pace_result = pace(
        chosen_plan,
        driver.held_interval_us(),
        driver.stuck.is_some(),
        sleeps,
        crate::frame::title_schedule(),
    );
    crate::frame::set_pacing_override(pace_result.clock);
    DRIVER_SLEEPS.store(pace_result.sleep, Relaxed);
    let arm = SleepArm {
        backend: driver
            .accepted
            .map_or(BACKEND_UNLOADED, |this_accepted| this_accepted.backend),
        limit_us: if pace_result.sleep {
            driver.held_interval_us()
        } else {
            0
        },
        armed: pace_result.armed,
        slept: pace_result.slept,
    };
    *SLEEP_ARM.lock().unwrap_or_else(PoisonError::into_inner) = arm;
    let mut proven = SLEEP_LANDED.lock().unwrap_or_else(PoisonError::into_inner);
    if *proven != Some((arm.backend, arm.limit_us)) {
        *proven = None;
    }
    pacing::arm(if proven.is_some() {
        arm.slept
    } else {
        arm.armed
    });
    pace_result
}

fn revoke_driver_credit() {
    let mut proven = SLEEP_LANDED.lock().unwrap_or_else(PoisonError::into_inner);
    SLEEP_EPOCH.fetch_add(1, AcqRel);
    *proven = None;
    pacing::arm(
        SLEEP_ARM
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .armed,
    );
}

fn arm_after_sleep(paced: bool, landed: Option<(u8, u64)>) {
    let mut proven = SLEEP_LANDED.lock().unwrap_or_else(PoisonError::into_inner);
    if !paced {
        *proven = None;
        return;
    }
    let arm = *SLEEP_ARM.lock().unwrap_or_else(PoisonError::into_inner);
    let published = applied().setting;
    let focused = !crate::frame::unfocused_throttled();
    *proven = landed
        .filter(|&(_, epoch)| epoch == SLEEP_EPOCH.load(Acquire) && !RESET.load(Relaxed))
        .filter(|&(backend, _)| {
            focused
                && arm.limit_us != 0
                && backend == arm.backend
                && published.backend == backend
                && published.interval_us == arm.limit_us
        })
        .map(|(backend, _)| (backend, arm.limit_us));
    pacing::arm(if proven.is_some() {
        arm.slept
    } else {
        arm.armed
    });
}

fn floor_took_over() -> bool {
    SLEEP_ARM
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .limit_us
        != 0
        && crate::frame::unfocused_throttled()
}

pub(crate) fn sleep_yields_to_floor() -> bool {
    pacing::active() && floor_took_over()
}

fn names() -> (&'static str, &'static str) {
    (generator_name(), backend_name(backend()))
}

fn paced_tick() -> Option<&'static Api> {
    outputrate::on_tick();
    transitions::say_queued();
    if RESET.swap(false, Relaxed) {
        reset_driver();
    }
    let request = pacing::request();
    let chosen_mode = wanted_now();
    let (mut chosen_plan, mut modified) =
        pacing::refresh_plan(request, observed(chosen_mode), names());
    if give(chosen_mode, chosen_plan.reflex_interval_us(), true) {
        let (again, changed_again) = pacing::refresh_plan(request, observed(chosen_mode), names());
        chosen_plan = again;
        modified |= changed_again;
        give(chosen_mode, chosen_plan.reflex_interval_us(), true);
    }
    let driver = *DRIVER.lock().unwrap_or_else(PoisonError::into_inner);
    enforce(&chosen_plan, &driver);
    publish_applied(chosen_plan.epoch);
    say_mismatch(chosen_plan.epoch);
    if modified {
        pacing::say_plan(request, names(), &chosen_plan);
    }
    applied_api()
}

fn load() -> Result<Api, String> {
    let host = host::host().ok_or("no host device")?;
    if slfg::reflex_ready() {
        unsafe extern "C" fn unused_mode(_: *mut c_void, _: *mut SleepMode) -> i32 {
            -1
        }
        unsafe extern "C" fn unused_sleep(_: *mut c_void) -> i32 {
            -1
        }
        unsafe extern "C" fn unused_marker(_: *mut c_void, _: *mut Marker) -> i32 {
            -1
        }
        tracing::info!(
            "Reflex: through Streamline (its frame generation needs Streamline's Reflex and PCL markers)"
        );
        return Ok(Api {
            streamline: true,
            device: 0,
            set_sleep_mode: unused_mode,
            sleep: unused_sleep,
            marker: unused_marker,
            async_marker: None,
            get_latency: None,
            get_sleep_status: None,
        });
    }
    nvapi::ensure_initialized()?;
    let find = |identifier: u32, name: &str| {
        nvapi::query_interface(identifier).ok_or_else(|| format!("NVAPI has no {name}"))
    };
    // SAFETY: each pointer is resolved from `nvapi_QueryInterface` and transmuted to NVIDIA's C ABI signature.
    let (set_sleep_mode, sleep, marker, async_marker, get_latency, get_sleep_status) = unsafe {
        (
            mem::transmute::<*const c_void, unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32>(
                find(SET_SLEEP_MODE, "NvAPI_D3D_SetSleepMode")?,
            ),
            mem::transmute::<*const c_void, unsafe extern "C" fn(*mut c_void) -> i32>(find(
                SLEEP,
                "NvAPI_D3D_Sleep",
            )?),
            mem::transmute::<*const c_void, unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32>(
                find(SET_LATENCY_MARKER, "NvAPI_D3D_SetLatencyMarker")?,
            ),
            nvapi::query_interface(SET_ASYNC_FRAME_MARKER)
                .map(|item| mem::transmute::<*const c_void, AsyncMarkerFn>(item)),
            nvapi::query_interface(GET_LATENCY)
                .map(|item| mem::transmute::<*const c_void, GetLatencyFn>(item)),
            nvapi::query_interface(GET_SLEEP_STATUS)
                .map(|item| mem::transmute::<*const c_void, GetSleepStatusFn>(item)),
        )
    };
    pclstats::ensure_registered();
    Ok(Api {
        streamline: false,
        device: host.device.as_raw() as usize,
        set_sleep_mode,
        sleep,
        marker,
        async_marker,
        get_latency,
        get_sleep_status,
    })
}

/// The counter the frames' numbers come from (the first is 1).
static LAST: AtomicU64 = AtomicU64::new(0);

fn number() -> u64 {
    LAST.fetch_add(1, Relaxed) + 1
}

/// The frame of the tick being run (only the update thread ticks), whether its
/// simulation marker window is still open (`SIM_OPEN`), and the last one whose heaps flipped.
static TICK: AtomicU64 = AtomicU64::new(0);
static TICK_TID: AtomicU32 = AtomicU32::new(0);
static SIM_OPEN: AtomicU64 = AtomicU64::new(0);
static INPUT_SAMPLED_FRAME: AtomicU64 = AtomicU64::new(0);
static INPUT_SAMPLE_QPC: AtomicU64 = AtomicU64::new(0);

#[inline]
fn current_tid() -> u32 {
    // SAFETY: Win32 thread-local TEB read, infallible.
    unsafe { Win32::System::Threading::GetCurrentThreadId() }
}
static PING_PENDING: AtomicBool = AtomicBool::new(false);
static FLIPPED: AtomicU64 = AtomicU64::new(0);

/// The frame the update thread has built and the render thread has not
/// begun, 0 for none.
static BUILT: AtomicU64 = AtomicU64::new(0);

/// A frame's number, and whether a tick gave it.
type Frame = (u64, bool);

/// Frames whose token item the render thread has posted and the submit
/// thread has not run, oldest first, and the frame the submit thread is in.
#[derive(Default)]
struct Submitting {
    posted: VecDeque<Frame>,
    current: Option<Frame>,
}

/// The render thread ends a frame only when the submit thread has made the
/// present before last (one present is in flight), so more posted frames
/// than this are of items that did not come to the origin event.
const POSTED: usize = 4;

fn submitting() -> MutexGuard<'static, Submitting> {
    static SUBMITTING: OnceLock<Mutex<Submitting>> = OnceLock::new();
    SUBMITTING
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Since the last line: sleeps, their microseconds and the longest; presents
/// that carried a tick's number and those that carried their own; built
/// frames the render thread did not begin and posted ones the submit thread
/// did not; calls NVAPI refused.
static SLEEPS: AtomicU64 = AtomicU64::new(0);
static SLEPT_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
static OF_A_TICK: AtomicU64 = AtomicU64::new(0);
static OF_THEIR_OWN: AtomicU64 = AtomicU64::new(0);
static NOT_BEGUN: AtomicU64 = AtomicU64::new(0);
static NOT_RUN: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

fn say_mismatch(epoch: u64) {
    static SAID: AtomicBool = AtomicBool::new(false);
    let mismatch = BACKEND_MISMATCH.load(Relaxed);
    if mismatch && !SAID.swap(true, Relaxed) {
        tracing::warn!(
            published = backend_name(applied().setting.backend),
            live = backend_name(backend()),
            epoch,
            "fg_cap degraded: the Reflex provider changed since the driver was given its setting; markers and the sleep wait for the rebind"
        );
    } else if !mismatch {
        SAID.store(false, Relaxed);
    }
}

fn mark(api: &Api, frame: u64, category: Kind) {
    let Some(backend) = call_backend() else {
        return;
    };
    let _ = backend;
    if api.streamline {
        let status = slfg::pcl_marker(frame, category as u32);
        if status != 0 {
            REFUSED.fetch_add(1, Relaxed);
            note_refused("Streamline Reflex marker", status, &MARKER_STATUS_SAID);
        }
        return;
    }
    pclstats::marker(category as u32, frame);
    let mut marker = Marker {
        version: version::<Marker>(),
        frame,
        kind: category as u32,
        reserved0: 0,
        reserved: [0; 56],
    };
    // SAFETY: the host device and a structure of the version it names.
    let status = unsafe { (api.marker)(api.device as *mut c_void, &mut marker) };
    if status != 0 {
        REFUSED.fetch_add(1, Relaxed);
        note_refused("NvAPI_D3D_SetLatencyMarker", status, &MARKER_STATUS_SAID);
    }
}

static PRESENT_FRAME_SEQ: AtomicU64 = AtomicU64::new(0);
static LATCHED_PRESENT_FRAME: AtomicU64 = AtomicU64::new(0);

fn present_frame_id(category: AsyncKind, sequence: &AtomicU64, latched: &AtomicU64) -> u64 {
    match category {
        AsyncKind::OutOfBandPresentStart => {
            let identifier = sequence.fetch_add(1, Relaxed) + 1;
            latched.store(identifier, Relaxed);
            identifier
        }
        AsyncKind::OutOfBandPresentEnd => match latched.load(Relaxed) {
            0 => sequence.load(Relaxed).max(1),
            identifier => identifier,
        },
        AsyncKind::OutOfBandRenderSubmitStart | AsyncKind::OutOfBandRenderSubmitEnd => {
            sequence.load(Relaxed) + 1
        }
    }
}

/// Emits an asynchronous out-of-band queue marker (`9..=12`) via `NvAPI_D3D12_SetAsyncFrameMarker`
/// (`0x13c98f73`) and `PCLStats` ETW on `BACKEND_NVAPI`, with a monotonic per-present `presentFrameID`.
pub fn async_frame_marker(queue: &ID3D12CommandQueue, frame_id: u64, category: AsyncKind) {
    if frame_id == 0 || !ACTIVE.load(Relaxed) || !present_queue::out_of_band_accepted() {
        return;
    }
    let Some(Ok(api)) = API.get() else { return };
    if api.streamline || call_backend() != Some(BACKEND_NVAPI) {
        return;
    }
    pclstats::marker(category as u32, frame_id);
    let present_frame = present_frame_id(category, &PRESENT_FRAME_SEQ, &LATCHED_PRESENT_FRAME);
    if let Some(set_async) = api.async_marker.filter(|_| !ASYNC_OFF.load(Relaxed)) {
        let mut parameters = AsyncMarker {
            version: version::<AsyncMarker>(),
            frame: frame_id,
            kind: category as u32,
            present_frame,
            reserved: [0; 56],
        };
        // SAFETY: `queue.as_raw()` is a live `ID3D12CommandQueue` and `params` has `NV_ASYNC_FRAME_MARKER_PARAMS_V1` layout.
        note_async_status(unsafe { set_async(queue.as_raw(), &mut parameters) });
    }
}

/// Current active presentation frame ID (or latest tick frame ID while Reflex is active), 0 when off.
pub(crate) fn active_present_frame() -> u64 {
    if !ACTIVE.load(Relaxed) {
        return 0;
    }
    let load_result = PRESENTING.load(Relaxed);
    if load_result != 0 {
        load_result
    } else {
        LAST.load(Relaxed)
    }
}

/// Latest latched QPC timestamp (ticks) when input was sampled for the active tick,
/// falling back to [`crate::slfg::abi::live_qpc_ticks`] before the first tick sample.
#[inline]
pub(crate) fn input_sample_qpc() -> u64 {
    let latched = INPUT_SAMPLE_QPC.load(Relaxed);
    if latched != 0 {
        latched
    } else {
        abi::live_qpc_ticks()
    }
}

/// Latches the tick's input-sample QPC timestamp once for the active tick frame
/// (`SIM_OPEN == frame`) on the simulation thread; the deprecated `INPUT_SAMPLE` marker is not sent.
pub fn input_sampled() {
    let frame = TICK.load(Relaxed);
    if frame == 0 || SIM_OPEN.load(Relaxed) != frame {
        return;
    }
    let thread_id = TICK_TID.load(Relaxed);
    if thread_id != 0 && current_tid() != thread_id {
        return;
    }
    latch_input_sample(frame);
}

fn latch_input_sample(frame: u64) {
    if frame != 0 && INPUT_SAMPLED_FRAME.swap(frame, Relaxed) != frame {
        INPUT_SAMPLE_QPC.store(abi::live_qpc_ticks(), Relaxed);
    }
}

/// Queries `NvAPI_D3D12_GetSleepStatus` (`0xaef96ca1`) when running on raw-NVAPI Reflex.
#[cfg(test)]
pub(crate) fn probe_silicon_interfaces(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    queue: &ID3D12CommandQueue,
) -> (Option<i32>, Option<i32>, Option<i32>) {
    if let Some(p) = nvapi::query_interface(SET_SLEEP_MODE) {
        unsafe {
            let set_mode = mem::transmute::<
                *const c_void,
                unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
            >(p);
            let mut chosen_mode = SleepMode {
                version: version::<SleepMode>(),
                low_latency: 1,
                boost: 0,
                minimum_interval_us: 0,
                use_markers: 1,
                use_min_queue_time: 0,
                reserved: [0; 30],
            };
            let _ = set_mode(device.as_raw(), &mut chosen_mode);
        }
    }
    if let Some(p) = nvapi::query_interface(SET_LATENCY_MARKER) {
        unsafe {
            let set_mark = mem::transmute::<
                *const c_void,
                unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
            >(p);
            for category in [
                Kind::SimulationStart,
                Kind::SimulationEnd,
                Kind::SubmitStart,
                Kind::SubmitEnd,
                Kind::PresentStart,
            ] {
                let mut marker = Marker {
                    version: version::<Marker>(),
                    frame: 1,
                    kind: category as u32,
                    reserved0: 0,
                    reserved: [0; 56],
                };
                let _ = set_mark(device.as_raw(), &mut marker);
            }
        }
    }
    let rc_async = nvapi::query_interface(SET_ASYNC_FRAME_MARKER).map(|item| unsafe {
        let transmute_result = mem::transmute::<*const c_void, AsyncMarkerFn>(item);
        let mut parameters = AsyncMarker {
            version: version::<AsyncMarker>(),
            frame: 1,
            kind: AsyncKind::OutOfBandPresentStart as u32,
            present_frame: 1,
            reserved: [0; 56],
        };
        transmute_result(queue.as_raw(), &mut parameters)
    });
    let rc_sleep_status = nvapi::query_interface(GET_SLEEP_STATUS).map(|item| unsafe {
        let transmute_result = mem::transmute::<*const c_void, GetSleepStatusFn>(item);
        let mut status = SleepStatus {
            version: version::<SleepStatus>(),
            low_latency_mode: 0,
            fs_vrr: 0,
            cpl_vsync_on: 0,
            sleep_interval_us: 0,
            use_game_sleep: 0,
            fullscreen_iflip: 0,
            fg_multiplier: 0,
            dfg_control: 0,
            dfg_frame_time_target_us: 0,
            reserved: [0; 114],
        };
        transmute_result(device.as_raw(), &mut status)
    });
    let rc_latency = nvapi::query_interface(GET_LATENCY).map(|item| unsafe {
        let transmute_result = mem::transmute::<*const c_void, GetLatencyFn>(item);
        let layout = std::alloc::Layout::new::<LatencyResult>();
        let pointer = std::alloc::alloc_zeroed(layout).cast::<LatencyResult>();
        assert!(!pointer.is_null());
        let mut box_lat = Box::from_raw(pointer);
        box_lat.version = version::<LatencyResult>();
        transmute_result(device.as_raw(), &raw mut *box_lat)
    });
    (rc_async, rc_sleep_status, rc_latency)
}

pub fn sleep_status() -> Option<(bool, bool, bool, u32)> {
    let Some(Ok(api)) = API.get() else {
        return None;
    };
    if api.streamline {
        return None;
    }
    let get_status = api.get_sleep_status?;
    let mut parameters = SleepStatus {
        version: version::<SleepStatus>(),
        low_latency_mode: 0,
        fs_vrr: 0,
        cpl_vsync_on: 0,
        sleep_interval_us: 0,
        use_game_sleep: 0,
        fullscreen_iflip: 0,
        fg_multiplier: 0,
        dfg_control: 0,
        dfg_frame_time_target_us: 0,
        reserved: [0; 114],
    };
    // SAFETY: live D3D12 device pointer and versioned `NV_GET_SLEEP_STATUS_PARAMS_V1` out-struct.
    let code = unsafe { get_status(api.device as *mut c_void, &mut parameters) };
    (code == 0).then_some((
        parameters.low_latency_mode != 0,
        parameters.fs_vrr != 0,
        parameters.cpl_vsync_on != 0,
        parameters.sleep_interval_us,
    ))
}

/// Registered `PC_Latency_Stats_Ping` window message ID.
pub fn ping_message_id() -> u32 {
    pclstats::ping_message_id()
}

/// Called from `host.rs` `window_proc` / `alt_enter` / `WH_GETMESSAGE` when a Win32 message arrives.
/// Returns `true` if `message` is `PC_Latency_Stats_Ping`, queuing `Kind::PcLatencyPing = 8` for the next `tick_begin`.
pub fn note_pcl_ping_message(notice: u32) -> bool {
    let identifier = pclstats::ping_message_id();
    if identifier != 0 && notice == identifier {
        PING_PENDING.store(true, Relaxed);
        true
    } else {
        false
    }
}

/// Rolling 16-frame EMA hysteresis state for dynamic CPU-bound pre-tick sleep bypass
/// (`VELO_REFLEX_CPU_BYPASS`, default OFF; `1` opts in).
#[derive(Clone, Copy, Debug, Default)]
struct CpuSleepBypass {
    seeded: bool,
    cpu_ema_us: f64,
    gpu_ema_us: f64,
    consecutive_cpu_bound: u8,
    bypassed: bool,
}

impl CpuSleepBypass {
    const EMA_ALPHA: f64 = 2.0 / 17.0; // N = 16 rolling EMA
    const ENGAGE_RATIO: f64 = 0.92;
    const REARM_RATIO: f64 = 0.85;
    const ENGAGE_CONSECUTIVE: u8 = 8;

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn observe(&mut self, cpu_frame_us: u64, gpu_busy_us: u64, active_cap_pacing: bool) -> bool {
        if active_cap_pacing {
            self.consecutive_cpu_bound = 0;
            self.bypassed = false;
            return false;
        }
        if cpu_frame_us == 0 || gpu_busy_us == 0 {
            return self.bypassed;
        }
        let cpu = cpu_frame_us as f64;
        let gpu = gpu_busy_us as f64;
        if !self.seeded {
            self.cpu_ema_us = cpu;
            self.gpu_ema_us = gpu;
            self.seeded = true;
        } else {
            self.cpu_ema_us += Self::EMA_ALPHA * (cpu - self.cpu_ema_us);
            self.gpu_ema_us += Self::EMA_ALPHA * (gpu - self.gpu_ema_us);
        }
        if !self.bypassed {
            if self.cpu_ema_us >= Self::ENGAGE_RATIO * self.gpu_ema_us {
                self.consecutive_cpu_bound = self.consecutive_cpu_bound.saturating_add(1);
                if self.consecutive_cpu_bound >= Self::ENGAGE_CONSECUTIVE {
                    self.bypassed = true;
                }
            } else {
                self.consecutive_cpu_bound = 0;
            }
        } else if self.cpu_ema_us < Self::REARM_RATIO * self.gpu_ema_us {
            self.bypassed = false;
            self.consecutive_cpu_bound = 0;
        }
        self.bypassed
    }
}

static CPU_BYPASS_STATE: Mutex<CpuSleepBypass> = Mutex::new(CpuSleepBypass {
    seeded: false,
    cpu_ema_us: 0.0,
    gpu_ema_us: 0.0,
    consecutive_cpu_bound: 0,
    bypassed: false,
});
static CPU_BYPASS_ACTIVE: AtomicBool = AtomicBool::new(false);
static LAST_TICK_SLEEP_US: AtomicU64 = AtomicU64::new(0);
static LAST_DRIVER_GPU_ACTIVE_US: AtomicU64 = AtomicU64::new(0);
static LAST_LATENCY_P50_US: Mutex<[u64; 4]> = Mutex::new([0; 4]);
static LAST_LATENCY_TOTAL_P50_US: AtomicU32 = AtomicU32::new(0);

/// Latest 1 Hz p50 total driver latency reported by Reflex GetLatency, in milliseconds (0 when unavailable).
pub(crate) fn last_latency_p50_ms() -> f32 {
    LAST_LATENCY_TOTAL_P50_US.load(Relaxed) as f32 / 1000.0
}
static PRESENT_FRAME_SEQ_LINED: AtomicU64 = AtomicU64::new(0);
static SLEEP_BYPASSED_COUNT: AtomicU64 = AtomicU64::new(0);

fn cpu_bypass_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = testing::CPU_BYPASS.get() {
        return enabled;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let cpu_bypass = parse_cpu_bypass(env::var("VELO_REFLEX_CPU_BYPASS").ok().as_deref());
        if cpu_bypass {
            tracing::info!(
                "Reflex: dynamic CPU-bound sleep bypass enabled (VELO_REFLEX_CPU_BYPASS=1)"
            );
        }
        cpu_bypass
    })
}

fn active_reflex_cap_pacing() -> bool {
    if pacing::active() {
        SLEEP_ARM
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .limit_us
            != 0
    } else {
        applied().setting.interval_us != 0
    }
}

/// Feeds per-frame CPU and GPU busy durations from `host.rs` (`Meter::frame`) into the
/// 16-frame EMA hysteresis controller for `VELO_REFLEX_CPU_BYPASS`.
pub(crate) fn note_frame_timings(
    interval_us: u64,
    raw_cpu_before_present_us: u64,
    submission_gpu_wait_us: u64,
    card_gpu_busy_us: Option<u64>,
) {
    if !ACTIVE.load(Relaxed) || !cpu_bypass_enabled() || interval_us == 0 {
        return;
    }
    let gpu_busy_us = card_gpu_busy_us
        .filter(|&this_card_gpu_busy_us| this_card_gpu_busy_us > 0)
        .unwrap_or_else(|| LAST_DRIVER_GPU_ACTIVE_US.load(Relaxed));
    if gpu_busy_us == 0 {
        return;
    }
    let last_sleep = LAST_TICK_SLEEP_US.load(Relaxed);
    let base_cpu = if raw_cpu_before_present_us > 0 {
        raw_cpu_before_present_us
    } else {
        interval_us
    };
    let cpu_frame_us = base_cpu
        .saturating_sub(submission_gpu_wait_us)
        .saturating_sub(last_sleep);
    let cap_active = active_reflex_cap_pacing();
    let mut current_state = CPU_BYPASS_STATE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let was = current_state.bypassed;
    let now = current_state.observe(cpu_frame_us, gpu_busy_us, cap_active);
    let (cpu_ema, gpu_ema) = (current_state.cpu_ema_us, current_state.gpu_ema_us);
    drop(current_state);
    CPU_BYPASS_ACTIVE.store(now, Relaxed);
    if now != was {
        tracing::debug!(
            bypass = now,
            cpu_ema_us = cpu_ema as u64,
            gpu_ema_us = gpu_ema as u64,
            cap_active,
            "Reflex: dynamic CPU-bound sleep bypass transition"
        );
    }
}

fn note_sleep(rejected: bool) {
    if !pacing::active() {
        return;
    }
    if !rejected {
        SLEEP_REFUSALS.store(0, Relaxed);
        return;
    }
    if SLEEP_REFUSALS.fetch_add(1, Relaxed) + 1 == SLEEP_REFUSALS_TO_LATCH
        && !SLEEP_REFUSED.swap(true, Relaxed)
    {
        tracing::warn!(
            refusals = SLEEP_REFUSALS_TO_LATCH,
            "fg_cap degraded: the driver refused the Reflex sleep; the frame clock paces the cap"
        );
    }
}

fn parse_cpu_bypass(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

fn parse_sleep_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Whether [`tick_begin`] invokes the driver's pre-tick sleep (`VELO_REFLEX_SLEEP`,
/// default `1`). Setting `VELO_REFLEX_SLEEP=0` keeps Reflex initialized and all
/// Streamline PCL frame markers active (required by DLSS Frame Generation) while
/// allowing one queued frame ahead so copy-queue work can overlap with graphics
/// work instead of waiting behind the pre-tick sleep.
fn sleep_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = testing::SLEEP_ENABLED.get() {
        return enabled;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = parse_sleep_enabled(env::var("VELO_REFLEX_SLEEP").ok().as_deref());
        if !enabled {
            tracing::info!(
                "Reflex: pre-tick CPU sleep disabled (VELO_REFLEX_SLEEP=0); Streamline Reflex & PCL markers remain active for frame generation"
            );
        }
        enabled
    })
}

fn say_unpaced_boot() {
    if pacing::boot_said() || given_mode().is_none() {
        return;
    }
    let request = pacing::request();
    let chosen_mode = wanted_now();
    let chosen_plan = pacing::plan(
        request,
        observed(chosen_mode),
        0,
        crate::pacing::CapPolicy::default(),
    );
    pacing::say_plan(request, names(), &chosen_plan);
}

/// The title's update thread is about to run a game tick: the driver's
/// sleep, then the simulation of a new frame begins.
pub fn tick_begin() {
    let api = if pacing::active() {
        TICKS.fetch_add(1, Relaxed);
        paced_tick()
    } else {
        let api = api();
        say_unpaced_boot();
        api
    };
    begin_tick(api);
}

fn begin_tick(api: Option<&Api>) {
    let Some(api) = api else {
        TICK_TID.store(0, Relaxed);
        SIM_OPEN.store(0, Relaxed);
        LAST_TICK_SLEEP_US.store(0, Relaxed);
        arm_after_sleep(pacing::active(), None);
        phase::tick_begin(0);
        return;
    };
    let frame = number();
    let slept_us = sleep_before_tick(api, frame)
        .inspect(|&micros| slept(micros))
        .unwrap_or(0);
    LAST_TICK_SLEEP_US.store(slept_us, Relaxed);
    record_sleep_sample(slept_us);
    phase::tick_begin(slept_us);
    TICK_TID.store(current_tid(), Relaxed);
    TICK.store(frame, Relaxed);
    SIM_OPEN.store(frame, Relaxed);
    if PING_PENDING.swap(false, Relaxed) {
        mark(api, frame, Kind::PcLatencyPing);
    }
    mark(api, frame, Kind::SimulationStart);
}

fn sleep_before_tick(api: &Api, frame: u64) -> Option<u64> {
    let paced = pacing::active();
    let cap_pacing = if paced {
        SLEEP_ARM
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .limit_us
            != 0
    } else {
        false
    };
    if !api.streamline && !cap_pacing && CPU_BYPASS_ACTIVE.load(Relaxed) && cpu_bypass_enabled() {
        SLEEP_BYPASSED_COUNT.fetch_add(1, Relaxed);
        arm_after_sleep(paced, None);
        return None;
    }
    let sleeps = if paced {
        DRIVER_SLEEPS.load(Relaxed) && !floor_took_over()
    } else {
        sleep_enabled()
    };
    let Some(backend) = sleeps.then(call_backend).flatten() else {
        arm_after_sleep(paced, None);
        return None;
    };
    let _zone = velo_tracy::zone!("Reflex: the driver's sleep before the game tick");
    let epoch = SLEEP_EPOCH.load(Acquire);
    let earlier = Instant::now();
    let _ = backend;
    let status = if api.streamline {
        slfg::reflex_sleep(frame)
    } else {
        // SAFETY: the host device.
        Some(unsafe { (api.sleep)(api.device as *mut c_void) })
    };
    let Some(status) = status else {
        arm_after_sleep(paced, None);
        return None;
    };
    let rejected = status != 0;
    if rejected {
        REFUSED.fetch_add(1, Relaxed);
        note_refused("NvAPI_D3D_Sleep", status, &SLEEP_STATUS_SAID);
    }
    note_sleep(rejected);
    arm_after_sleep(paced, (!rejected).then_some((backend, epoch)));
    Some(earlier.elapsed().as_micros() as u64)
}

/// Counts a sleep before a game tick of `us` microseconds, for [`line`].
fn slept(micros: u64) {
    SLEEPS.fetch_add(1, Relaxed);
    SLEPT_US.fetch_add(micros, Relaxed);
    LONGEST_US.fetch_max(micros, Relaxed);
}

/// The game tick [`tick_begin`] opened has returned. Only emits `SimulationEnd` on
/// non-flip ticks that have not already closed `SIM_OPEN` at [`frame_built`].
pub fn tick_end() {
    phase::tick_end();
    TICK_TID.store(0, Relaxed);
    let frame = TICK.swap(0, Relaxed);
    if frame != 0
        && SIM_OPEN
            .compare_exchange(frame, 0, Relaxed, Relaxed)
            .is_ok()
    {
        latch_input_sample(frame);
        if let Some(api) = api() {
            mark(api, frame, Kind::SimulationEnd);
        }
    }
}

/// The update thread flips the frame heaps at the simulation-to-render handoff
/// (right before RAGE's `3.74-4.54 ms` `T_render` wait): closes `SimulationEnd (1)`
/// idempotently via `SIM_OPEN` and hands the tick's frame number to the render thread.
pub fn frame_built() {
    phase::flip();
    let frame = TICK.load(Relaxed);
    if frame != 0 {
        if SIM_OPEN
            .compare_exchange(frame, 0, Relaxed, Relaxed)
            .is_ok()
        {
            latch_input_sample(frame);
            if let Some(api) = api() {
                mark(api, frame, Kind::SimulationEnd);
            }
        }
        if FLIPPED.swap(frame, Relaxed) != frame && BUILT.swap(frame, Relaxed) != 0 {
            NOT_BEGUN.fetch_add(1, Relaxed);
        }
    }
}

/// The render thread posts a frame's token item, with the token the frame's
/// record has: 0 for a new frame, whose item the submit thread runs as the
/// origin event. A record that has its token is shown again with no origin
/// event; its present takes a number of its own.
pub fn frame_posted(token: u64) {
    phase::frame_posted();
    let assembled = BUILT.swap(0, Relaxed);
    if token != 0 {
        NOT_BEGUN.fetch_add(u64::from(assembled != 0), Relaxed);
        return;
    }
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let frame = if assembled != 0 {
        (assembled, true)
    } else {
        (number(), false)
    };
    let mut submitting = submitting();
    submitting.posted.push_back(frame);
    while submitting.posted.len() > POSTED {
        submitting.posted.pop_front();
        NOT_RUN.fetch_add(1, Relaxed);
    }
}

/// The title's submit thread begins a frame at the origin event: the oldest
/// posted one, or with none posted one of its own.
pub(crate) fn submit_begin() {
    phase::submit_begin();
    let Some(api) = api() else { return };
    let frame = {
        let mut submitting = submitting();
        let frame = submitting
            .posted
            .pop_front()
            .unwrap_or_else(|| (number(), false));
        submitting.current = Some(frame);
        frame.0
    };
    mark(api, frame, Kind::SubmitStart);
}

/// The title presents: the frame its submission ends and its present
/// begins with, for [`present_end`]; 0 without the mode.
pub(crate) fn present_begin() -> u64 {
    phase::present_begin();
    let Some(api) = api() else { return 0 };
    let (frame, ticked) = submitting()
        .current
        .take()
        .unwrap_or_else(|| (number(), false));
    if ticked { &OF_A_TICK } else { &OF_THEIR_OWN }.fetch_add(1, Relaxed);
    mark(api, frame, Kind::SubmitEnd);
    mark(api, frame, Kind::PresentStart);
    PRESENTING.store(frame, Relaxed);
    frame
}

/// The number of the frame being presented (0: none, Reflex inactive), for
/// Streamline's tags of it (`crate::slfg`).
static PRESENTING: AtomicU64 = AtomicU64::new(0);

pub(crate) fn presenting() -> u64 {
    if ACTIVE.load(Relaxed) {
        PRESENTING.load(Relaxed)
    } else {
        0
    }
}

/// The present [`present_begin`] opened has been made.
pub(crate) fn present_end(frame: u64) {
    if frame != 0
        && let Some(api) = api()
    {
        mark(api, frame, Kind::PresentEnd);
        maybe_log_latency_1hz(api);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LatencyBreakdown {
    count: usize,
    max_frame: u64,
    latest_gpu_render_us: u64,
    sim_us: [u64; 2],
    submit_us: [u64; 2],
    os_queue_us: [u64; 2],
    gpu_render_us: [u64; 2],
    total_driver_lat_us: [u64; 2],
    sleep_us: [u64; 2],
}

fn percentile_pair(values: &mut [u64]) -> [u64; 2] {
    if values.is_empty() {
        return [0, 0];
    }
    values.sort_unstable();
    let latest = values.len() - 1;
    let location = |amount: f64| values[((latest as f64) * amount).round() as usize];
    [location(0.50), location(0.95)]
}

fn summarize_latency_reports(
    reports: &[FrameReport],
    previous_maximum_frame: u64,
    sleep_samples: &[u64],
) -> Option<LatencyBreakdown> {
    let mut sim = Vec::with_capacity(64);
    let mut submit = Vec::with_capacity(64);
    let mut os_q = Vec::with_capacity(64);
    let mut gpu = Vec::with_capacity(64);
    let mut total = Vec::with_capacity(64);
    let mut maximum_frame = previous_maximum_frame;
    let mut latest_gpu_render_us = 0u64;

    for summary in reports {
        if summary.frame <= previous_maximum_frame
            || summary.simulation_start == 0
            || summary.gpu_end < summary.simulation_start
        {
            continue;
        }
        let gpu_us = if summary.gpu_active_us != 0 {
            u64::from(summary.gpu_active_us)
        } else {
            summary.gpu_end.saturating_sub(summary.gpu_start)
        };
        if summary.frame >= maximum_frame {
            maximum_frame = summary.frame;
            latest_gpu_render_us = gpu_us;
        }
        sim.push(
            summary
                .simulation_end
                .saturating_sub(summary.simulation_start),
        );
        submit.push(summary.submit_end.saturating_sub(summary.submit_start));
        os_q.push(summary.os_queue_end.saturating_sub(summary.os_queue_start));
        gpu.push(gpu_us);
        total.push(summary.gpu_end.saturating_sub(summary.simulation_start));
    }
    if sim.is_empty() {
        return None;
    }
    let mut sleeps = sleep_samples.to_vec();
    Some(LatencyBreakdown {
        count: sim.len(),
        max_frame: maximum_frame,
        latest_gpu_render_us,
        sim_us: percentile_pair(&mut sim),
        submit_us: percentile_pair(&mut submit),
        os_queue_us: percentile_pair(&mut os_q),
        gpu_render_us: percentile_pair(&mut gpu),
        total_driver_lat_us: percentile_pair(&mut total),
        sleep_us: percentile_pair(&mut sleeps),
    })
}

struct LatencyTracker {
    last_log: Instant,
    last_frame_id: u64,
    sleep_samples: Vec<u64>,
}

static LATENCY_TRACKER: OnceLock<Mutex<LatencyTracker>> = OnceLock::new();

fn latency_tracker() -> &'static Mutex<LatencyTracker> {
    LATENCY_TRACKER.get_or_init(|| {
        Mutex::new(LatencyTracker {
            last_log: Instant::now(),
            last_frame_id: 0,
            sleep_samples: Vec::with_capacity(256),
        })
    })
}

fn record_sleep_sample(micros: u64) {
    if let Ok(mut tracker) = latency_tracker().try_lock()
        && tracker.sleep_samples.len() < 1024
    {
        tracker.sleep_samples.push(micros);
    }
}

fn maybe_log_latency_1hz(api: &Api) {
    if api.streamline {
        return;
    }
    let Some(get_latency) = api.get_latency else {
        return;
    };
    let (previous_maximum_frame, sleep_samples) = {
        let Ok(mut tracker) = latency_tracker().try_lock() else {
            return;
        };
        if tracker.last_log.elapsed() < Duration::from_secs(1) {
            return;
        }
        tracker.last_log = Instant::now();
        (tracker.last_frame_id, mem::take(&mut tracker.sleep_samples))
    };

    // Allocate 15.4 KiB `NV_LATENCY_RESULT_PARAMS` on the heap rather than the render/submit stack.
    // SAFETY: `LatencyResult` is plain integer/array data (`#[repr(C)]`), valid when zero-initialized.
    let mut box_resource: Box<LatencyResult> = unsafe {
        let layout = std::alloc::Layout::new::<LatencyResult>();
        let pointer = std::alloc::alloc_zeroed(layout).cast::<LatencyResult>();
        if pointer.is_null() {
            return;
        }
        Box::from_raw(pointer)
    };
    box_resource.version = version::<LatencyResult>();
    // SAFETY: `api.device` is the live `ID3D12Device` and `box_res` has `NV_LATENCY_RESULT_PARAMS_VER1` layout.
    let status = unsafe { get_latency(api.device as *mut c_void, &raw mut *box_resource) };
    if status != 0 {
        return;
    }
    let Some(summary) =
        summarize_latency_reports(&box_resource.frames, previous_maximum_frame, &sleep_samples)
    else {
        return;
    };
    if summary.latest_gpu_render_us > 0 {
        LAST_DRIVER_GPU_ACTIVE_US.store(summary.latest_gpu_render_us, Relaxed);
    }
    if let Ok(mut tracker) = latency_tracker().lock() {
        tracker.last_frame_id = tracker.last_frame_id.max(summary.max_frame);
    }
    *LAST_LATENCY_P50_US
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = [
        summary.sim_us[0],
        summary.submit_us[0],
        summary.os_queue_us[0],
        summary.gpu_render_us[0],
    ];
    LAST_LATENCY_TOTAL_P50_US.store(
        summary.total_driver_lat_us[0].min(u64::from(u32::MAX)) as u32,
        Relaxed,
    );
    tracing::info!(
        target: "velo_gpu::reflex_latency",
        frames = summary.count,
        sim_us = ?summary.sim_us,
        submit_us = ?summary.submit_us,
        os_queue_us = ?summary.os_queue_us,
        gpu_render_us = ?summary.gpu_render_us,
        total_driver_lat_us = ?summary.total_driver_lat_us,
        sleep_us = ?summary.sleep_us,
        cpu_bypass = CPU_BYPASS_ACTIVE.load(Relaxed),
        "Reflex GetLatency 1Hz p50/p95 stage breakdown (us)"
    );
}

/// Native Windows `PCLStats` TraceLogging ETW provider (`0D216F06-82A6-4D49-BC4F-8F38AE56EFAB`)
/// and `PC_Latency_Stats_Ping` responder so PresentMon `v2.6.1 --track_pc_latency` reports real
/// `MsPCLatency` on `BACKEND_NVAPI`.
mod pclstats {
    use crate::host;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::thread;
    use std::thread::Builder;
    use std::time::Duration;

    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, RegisterWindowMessageW};
    use windows::core::{GUID, w};

    /// `PCLStatsTraceLoggingProvider` GUID `{0D216F06-82A6-4D49-BC4F-8F38AE56EFAB}`.
    pub(super) static PROVIDER_GUID: GUID =
        GUID::from_u128(0x0d21_6f06_82a6_4d49_bc4f_8f38_ae56_efab);

    const EVENT_PROVIDER_SET_TRAITS: u32 = 2;
    const EVENT_DATA_DESCRIPTOR_TYPE_NONE: u32 = 0;
    const EVENT_DATA_DESCRIPTOR_TYPE_EVENT_METADATA: u32 = 1;
    const EVENT_DATA_DESCRIPTOR_TYPE_PROVIDER_METADATA: u32 = 2;

    const EVENT_CONTROL_CODE_DISABLE_PROVIDER: u32 = 0;
    const EVENT_CONTROL_CODE_ENABLE_PROVIDER: u32 = 1;
    const EVENT_CONTROL_CODE_CAPTURE_STATE: u32 = 2;

    const TLG_CHANNEL_TRACELOGGING: u8 = 11;
    const TLG_LEVEL_INFO: u8 = 4;

    /// TraceLogging scalar `TlgIn_t` type tags from `TraceLoggingProvider.h`.
    pub(super) const TLG_IN_UINT32: u8 = 8;
    pub(super) const TLG_IN_UINT64: u8 = 10;

    /// ProviderTraits: `[u16 Size = 31, "PCLStatsTraceLoggingProvider\0"]`.
    pub(super) const PROVIDER_METADATA: [u8; 31] = [
        31, 0, b'P', b'C', b'L', b'S', b't', b'a', b't', b's', b'T', b'r', b'a', b'c', b'e', b'L',
        b'o', b'g', b'g', b'i', b'n', b'g', b'P', b'r', b'o', b'v', b'i', b'd', b'e', b'r', 0,
    ];

    /// EventMetadata for `"PCLStatsInit"` (0 fields): `[u16 Size = 16, u8 Tags = 0, "PCLStatsInit\0"]`.
    pub(super) const INIT_EVENT_METADATA: [u8; 16] = [
        16, 0, 0, b'P', b'C', b'L', b'S', b't', b'a', b't', b's', b'I', b'n', b'i', b't', 0,
    ];

    /// EventMetadata for `"PCLStatsFlags"` (`Flags: u32`): `[u16 Size = 24, u8 Tags = 0, "PCLStatsFlags\0", "Flags\0", TlgInUINT32]`.
    pub(super) const FLAGS_EVENT_METADATA: [u8; 24] = [
        24,
        0,
        0,
        b'P',
        b'C',
        b'L',
        b'S',
        b't',
        b'a',
        b't',
        b's',
        b'F',
        b'l',
        b'a',
        b'g',
        b's',
        0,
        b'F',
        b'l',
        b'a',
        b'g',
        b's',
        0,
        TLG_IN_UINT32,
    ];

    /// EventMetadata for `"PCLStatsInput"` (`MsgId: u32`): `[u16 Size = 24, u8 Tags = 0, "PCLStatsInput\0", "MsgId\0", TlgInUINT32]`.
    pub(super) const INPUT_EVENT_METADATA: [u8; 24] = [
        24,
        0,
        0,
        b'P',
        b'C',
        b'L',
        b'S',
        b't',
        b'a',
        b't',
        b's',
        b'I',
        b'n',
        b'p',
        b'u',
        b't',
        0,
        b'M',
        b's',
        b'g',
        b'I',
        b'd',
        0,
        TLG_IN_UINT32,
    ];

    /// EventMetadata for `"PCLStatsEvent"` (`Marker: u32`, `FrameID: u64`):
    /// `[u16 Size = 34, u8 Tags = 0, "PCLStatsEvent\0", "Marker\0", TlgInUINT32, "FrameID\0", TlgInUINT64]`.
    pub(super) const MARKER_EVENT_METADATA: [u8; 34] = [
        34,
        0,
        0,
        b'P',
        b'C',
        b'L',
        b'S',
        b't',
        b'a',
        b't',
        b's',
        b'E',
        b'v',
        b'e',
        b'n',
        b't',
        0,
        b'M',
        b'a',
        b'r',
        b'k',
        b'e',
        b'r',
        0,
        TLG_IN_UINT32,
        b'F',
        b'r',
        b'a',
        b'm',
        b'e',
        b'I',
        b'D',
        0,
        TLG_IN_UINT64,
    ];

    #[repr(C)]
    struct EventDescriptor {
        id: u16,
        version: u8,
        channel: u8,
        level: u8,
        opcode: u8,
        task: u16,
        keyword: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct EventDataDescriptor {
        ptr: u64,
        size: u32,
        reserved: u32,
    }

    type EnableCallback = unsafe extern "system" fn(
        source_id: *const GUID,
        is_enabled: u32,
        level: u8,
        match_any_keyword: u64,
        match_all_keyword: u64,
        filter_data: *const c_void,
        callback_context: *mut c_void,
    );

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn EventRegister(
            provider_id: *const GUID,
            enable_callback: Option<EnableCallback>,
            callback_context: *mut c_void,
            reg_handle: *mut u64,
        ) -> u32;
        fn EventSetInformation(
            reg_handle: u64,
            information_class: u32,
            event_information: *const c_void,
            information_length: u32,
        ) -> u32;
        fn EventWriteTransfer(
            reg_handle: u64,
            event_descriptor: *const EventDescriptor,
            activity_id: *const GUID,
            related_activity_id: *const GUID,
            user_data_count: u32,
            user_data: *const EventDataDescriptor,
        ) -> u32;
    }

    static REG_HANDLE: AtomicU64 = AtomicU64::new(0);
    static ETW_ENABLED: AtomicBool = AtomicBool::new(false);
    static PING_SIGNAL: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

    static TRACE_DESC: EventDescriptor = EventDescriptor {
        id: 0,
        version: 0,
        channel: TLG_CHANNEL_TRACELOGGING,
        level: TLG_LEVEL_INFO,
        opcode: 0,
        task: 0,
        keyword: 0,
    };

    pub(super) fn ping_message_id() -> u32 {
        static MSG: OnceLock<u32> = OnceLock::new();
        *MSG.get_or_init(|| {
            // SAFETY: static wide literal `"PC_Latency_Stats_Ping"`.
            unsafe { RegisterWindowMessageW(w!("PC_Latency_Stats_Ping")) }
        })
    }

    fn write_event(event_metadata: &[u8], payloads: &[(usize, u32)]) {
        let raw_handle = REG_HANDLE.load(Relaxed);
        if raw_handle == 0 {
            return;
        }
        let mut payload = [EventDataDescriptor {
            ptr: 0,
            size: 0,
            reserved: 0,
        }; 4];
        payload[0] = EventDataDescriptor {
            ptr: PROVIDER_METADATA.as_ptr() as usize as u64,
            size: PROVIDER_METADATA.len() as u32,
            reserved: EVENT_DATA_DESCRIPTOR_TYPE_PROVIDER_METADATA,
        };
        payload[1] = EventDataDescriptor {
            ptr: event_metadata.as_ptr() as usize as u64,
            size: event_metadata.len() as u32,
            reserved: EVENT_DATA_DESCRIPTOR_TYPE_EVENT_METADATA,
        };
        for (index, &(pointer, size)) in payloads.iter().take(2).enumerate() {
            payload[2 + index] = EventDataDescriptor {
                ptr: pointer as u64,
                size,
                reserved: EVENT_DATA_DESCRIPTOR_TYPE_NONE,
            };
        }
        // SAFETY: `handle` was registered via `EventRegister`, and all descriptors point to live stack/static memory.
        let _ = unsafe {
            EventWriteTransfer(
                raw_handle,
                &raw const TRACE_DESC,
                ptr::null(),
                ptr::null(),
                (2 + payloads.len().min(2)) as u32,
                payload.as_ptr(),
            )
        };
    }

    unsafe extern "system" fn enable_callback(
        _source_id: *const GUID,
        control_code: u32,
        _level: u8,
        _match_any_keyword: u64,
        _match_all_keyword: u64,
        _filter_data: *const c_void,
        _callback_context: *mut c_void,
    ) {
        match control_code {
            EVENT_CONTROL_CODE_ENABLE_PROVIDER => {
                ETW_ENABLED.store(true, Relaxed);
                write_event(&INIT_EVENT_METADATA, &[]);
                let (lock, cvar) = &PING_SIGNAL;
                if let Ok(mut active) = lock.lock() {
                    *active = true;
                    cvar.notify_all();
                }
            }
            EVENT_CONTROL_CODE_DISABLE_PROVIDER => {
                ETW_ENABLED.store(false, Relaxed);
                let (lock, _) = &PING_SIGNAL;
                if let Ok(mut active) = lock.lock() {
                    *active = false;
                }
            }
            EVENT_CONTROL_CODE_CAPTURE_STATE => {
                let flag_bits: u32 = 0;
                write_event(&FLAGS_EVENT_METADATA, &[(&raw const flag_bits as usize, 4)]);
            }
            _ => {}
        }
    }

    pub(super) fn ensure_registered() {
        static INIT: OnceLock<()> = OnceLock::new();
        INIT.get_or_init(|| {
            if host::on_wine() {
                return;
            }
            let _ = ping_message_id();
            let mut raw_handle = 0u64;
            // SAFETY: registers `PCLStatsTraceLoggingProvider` with ETW and attaches provider traits.
            let status = unsafe {
                EventRegister(
                    &raw const PROVIDER_GUID,
                    Some(enable_callback),
                    ptr::null_mut(),
                    &raw mut raw_handle,
                )
            };
            if status != 0 || raw_handle == 0 {
                tracing::debug!(status, "PCLStats ETW registration unavailable");
                return;
            }
            // SAFETY: `PROVIDER_METADATA` starts with its 16-bit size (31) followed by NUL-terminated UTF-8 name.
            let _ = unsafe {
                EventSetInformation(
                    raw_handle,
                    EVENT_PROVIDER_SET_TRAITS,
                    PROVIDER_METADATA.as_ptr().cast(),
                    PROVIDER_METADATA.len() as u32,
                )
            };
            REG_HANDLE.store(raw_handle, Relaxed);
            if ETW_ENABLED.load(Relaxed) {
                write_event(&INIT_EVENT_METADATA, &[]);
            }
            let _ = Builder::new()
                .name("velo-pcl-ping".into())
                .spawn(ping_worker);
        });
    }

    fn ping_worker() {
        let message_id = ping_message_id();
        if message_id == 0 {
            return;
        }
        let mut rng_state: u64 = 0x9E37_79B9_7F4A_7C15;
        loop {
            {
                let (lock, cvar) = &PING_SIGNAL;
                let mut active = lock.lock().unwrap_or_else(|error| error.into_inner());
                while !*active && !ETW_ENABLED.load(Relaxed) {
                    // Parked completely idle (0% CPU) whenever no ETW session is listening.
                    active = cvar.wait(active).unwrap_or_else(|error| error.into_inner());
                }
            }
            // Pseudo-random 100..300 ms interval matching NVIDIA `pclstats.h`.
            rng_state ^= rng_state << 13;
            rng_state ^= rng_state >> 7;
            rng_state ^= rng_state << 17;
            let delay_millis = 100 + (rng_state % 200);
            thread::sleep(Duration::from_millis(delay_millis));
            if !ETW_ENABLED.load(Relaxed) || !super::ACTIVE.load(Relaxed) {
                continue;
            }
            let window = host::shown_hwnd();
            if window != 0 {
                write_event(
                    &INPUT_EVENT_METADATA,
                    &[(&raw const message_id as usize, 4)],
                );
                // SAFETY: non-blocking post of registered `PC_Latency_Stats_Ping` to our swapchain window.
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(window as *mut c_void)),
                        message_id,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
            }
        }
    }

    #[inline]
    pub(super) fn marker(marker_kind: u32, frame_id: u64) {
        if !ETW_ENABLED.load(Relaxed) {
            return;
        }
        write_event(
            &MARKER_EVENT_METADATA,
            &[
                (&raw const marker_kind as usize, 4),
                (&raw const frame_id as usize, 8),
            ],
        );
    }
}

/// The log's lines of what was counted since the last, while the mode is
/// on, right after the frame line (`crate::host`'s meter): the sleeps for a
/// release build too, indented as that line's continuation, where there
/// were any (none with `VELO_REFLEX_SLEEP=0` or without a game tick).
pub(crate) fn line() {
    // Taken while the mode is off too: sleeps from before it went off are
    // not of the time since the last line once it is on again.
    let sleeps = SLEEPS.swap(0, Relaxed);
    let slept = SLEPT_US.swap(0, Relaxed);
    let longest = LONGEST_US.swap(0, Relaxed);
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let refused = REFUSED.swap(0, Relaxed);
    if sleeps != 0 {
        tracing::info!(
            "  Reflex: {} sleeps before a game tick since the last line, {:.1} ms on average, the longest {:.1} ms",
            sleeps,
            slept as f64 / 1e3 / sleeps as f64,
            longest as f64 / 1e3,
        );
    }
    tracing::debug!(
        "Reflex since the last line: {} sleeps before a game tick, {:.1} ms on average, the longest {:.1} ms; presents with a tick's frame number {} and with one of their own {}; built frames the render thread did not begin {} and posted ones the submit thread did not {}; calls refused {}",
        sleeps,
        slept as f64 / 1e3 / sleeps.max(1) as f64,
        longest as f64 / 1e3,
        OF_A_TICK.swap(0, Relaxed),
        OF_THEIR_OWN.swap(0, Relaxed),
        NOT_BEGUN.swap(0, Relaxed),
        NOT_RUN.swap(0, Relaxed),
        refused,
    );
    let present_sequence = PRESENT_FRAME_SEQ.load(Relaxed);
    let present_frames =
        present_sequence.saturating_sub(PRESENT_FRAME_SEQ_LINED.swap(present_sequence, Relaxed));
    let [sim_us, render_submit_us, os_queue_us, gpu_render_us] = *LAST_LATENCY_P50_US
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let status = sleep_status();
    let async_refused = ASYNC_REFUSED.swap(0, Relaxed);
    if present_frames == 0 && status.is_none() && gpu_render_us == 0 {
        return;
    }
    reassert_low_latency(status);
    tracing::info!(
        present_frames,
        low_latency_mode = status.map(|s| s.0),
        sleep_interval_us = status.map(|s| s.3),
        sim_us,
        render_submit_us,
        os_queue_us,
        gpu_render_us,
        sleeps,
        slept_ms = slept as f64 / 1e3 / sleeps.max(1) as f64,
        marker_refused = refused,
        async_refused,
        async_off = ASYNC_OFF.load(Relaxed),
        oob_present_queue = ?crate::present_queue::out_of_band_status(),
        "Reflex telemetry since the last line (GetSleepStatus, GetLatency p50)"
    );
}

/// For tests of [`line`] through the frame meter (`crate::host`'s
/// `meter_tests`, under their lock: the mode and the counts are
/// process-wide).
#[cfg(test)]
pub(crate) mod testing {
    use super::{ACTIVE, LONGEST_US, Relaxed, SLEEPS, SLEPT_US};
    use crate::pacing::CapPlan;

    /// The mode on, as if the driver had taken it, until dropped; then off
    /// with no sleeps counted.
    pub(crate) struct On;

    impl On {
        pub(crate) fn new() -> Self {
            ACTIVE.store(true, Relaxed);
            On
        }
    }

    impl Drop for On {
        fn drop(&mut self) {
            ACTIVE.store(false, Relaxed);
            for total in [&SLEEPS, &SLEPT_US, &LONGEST_US] {
                total.store(0, Relaxed);
            }
        }
    }

    /// A sleep before a game tick of `us` microseconds, counted as
    /// `tick_begin` counts the driver's.
    pub(crate) fn slept(micros: u64) {
        super::slept(micros);
    }

    pub(crate) fn tick(chosen_plan: &CapPlan) {
        super::enforce(chosen_plan, &super::Driver::new());
    }

    thread_local! {
        pub(crate) static LIVE_BACKEND: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
        pub(crate) static SLEEP_ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        pub(crate) static CPU_BYPASS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pacing;
    use crate::pacing::CapPlan;
    use crate::pacing::testing::TEST_LOCK;
    use crate::pacing::{CapPolicy, CapRequest, Observed, Refresh};
    use crate::slfg::abi::ReflexOptions;
    use crate::slfg::testing::REFLEX_SET;
    use crate::slfg::testing::REFLEX_SLEEP;
    use crate::slfg::testing::SleepParts;
    use std::mem;
    use std::ptr::NonNull;

    fn seen(requested_generated: u32) -> Observed {
        Observed {
            refresh: Some(Refresh::hz(240)),
            requested_generated,
            confirmed_generated: requested_generated,
            vendor_pacer: false,
            dynamic_target: false,
            reflex_can_limit: true,
            title_interval_ns: 1_000_000_000 / 1000,
        }
    }

    fn on(backend: u8, interval_us: u32) -> Setting {
        Setting {
            mode: Mode::On as u8,
            backend,
            interval_us,
        }
    }

    #[test]
    fn a_low_latency_resend_cannot_reinstall_a_limit_replaced_while_it_was_sending() {
        let driver = Mutex::new(Driver::new());
        let retained = std::sync::Mutex::new(Vec::new());
        driver
            .lock()
            .unwrap()
            .give(on(BACKEND_NVAPI, 4_000), false, 0, &mut |s| {
                retained.lock().unwrap().push(s);
                0
            });
        let newer = on(BACKEND_NVAPI, 0);
        std::thread::scope(|scope| {
            let resent = resend_accepted_nvapi(&driver, |stale| {
                let frame = scope.spawn(|| {
                    driver.lock().unwrap().give(newer, false, 1, &mut |s| {
                        retained.lock().unwrap().push(s);
                        0
                    })
                });
                std::thread::sleep(std::time::Duration::from_millis(50));
                assert!(
                    !frame.is_finished(),
                    "the frame thread changed the setting while the re-send held its snapshot"
                );
                retained.lock().unwrap().push(stale);
                0
            });
            assert_eq!(resent, Some(0));
        });
        assert_eq!(retained.lock().unwrap().last(), Some(&newer));
        assert_eq!(driver.lock().unwrap().accepted, Some(newer));
        assert_eq!(
            resend_accepted_nvapi(&driver, |s| i32::from(s != newer)),
            Some(0)
        );
    }

    struct Script {
        answers: std::collections::VecDeque<i32>,
        sent: Vec<Setting>,
    }

    impl Script {
        fn new(answers: &[i32]) -> Self {
            Self {
                answers: answers.iter().copied().collect(),
                sent: Vec::new(),
            }
        }

        fn send(&mut self, setting: Setting) -> i32 {
            self.sent.push(setting);
            self.answers.pop_front().unwrap_or(0)
        }

        fn take(&mut self) -> Vec<Setting> {
            mem::take(&mut self.sent)
        }
    }

    fn give(
        driver: &mut Driver,
        setting: Setting,
        rebind: bool,
        tick: u64,
        script: &mut Script,
    ) -> bool {
        driver.give(setting, rebind, tick, &mut |s| script.send(s))
    }

    #[test]
    fn the_given_setting_keys_mode_backend_and_interval_and_the_snapshot_round_trips() {
        for chosen_mode in [Mode::Off, Mode::On, Mode::Boost] {
            let this_setting = Setting {
                mode: chosen_mode as u8,
                backend: BACKEND_UNLOADED,
                interval_us: 0,
            };
            assert_eq!(this_setting.key(), chosen_mode as u64);
            assert_eq!(
                key_mode(
                    Setting {
                        backend: BACKEND_STREAMLINE,
                        interval_us: 17_242,
                        ..this_setting
                    }
                    .key()
                ),
                chosen_mode as u8
            );
        }
        assert_ne!(
            Setting {
                mode: Mode::Boost as u8,
                backend: BACKEND_STREAMLINE,
                interval_us: u32::MAX
            }
            .key(),
            NONE
        );
        let applied = Applied {
            setting: on(BACKEND_STREAMLINE, 8929),
            epoch: 7,
        };
        assert_eq!(Applied::unpack(applied.pack()), applied);
        let wrapped = Applied {
            setting: on(BACKEND_NVAPI, u32::MAX),
            epoch: EPOCH_MASK + 2,
        };
        assert_eq!(
            Applied::unpack(wrapped.pack()),
            Applied {
                epoch: 1,
                ..wrapped
            }
        );
    }

    #[test]
    fn a_two_to_three_times_shift_with_the_same_mode_gives_the_driver_a_new_interval() {
        let two = pacing::plan(CapRequest::Auto, seen(1), 1, CapPolicy::default());
        let three = pacing::plan(CapRequest::Auto, seen(2), 2, CapPolicy::default());
        assert_eq!((two.effective_m, two.reflex_interval_us()), (2, 8929));
        assert_eq!((three.effective_m, three.reflex_interval_us()), (3, 13514));
        let mut driver = Driver::new();
        let mut script = Script::new(&[]);
        assert!(give(
            &mut driver,
            on(BACKEND_STREAMLINE, two.reflex_interval_us()),
            true,
            0,
            &mut script
        ));
        assert!(give(
            &mut driver,
            on(BACKEND_STREAMLINE, three.reflex_interval_us()),
            true,
            1,
            &mut script
        ));
        assert!(!give(
            &mut driver,
            on(BACKEND_STREAMLINE, three.reflex_interval_us()),
            true,
            2,
            &mut script
        ));
        assert_eq!(
            script.take(),
            [on(BACKEND_STREAMLINE, 8929), on(BACKEND_STREAMLINE, 13514)]
        );
        assert_eq!((driver.held_interval_us(), driver.active()), (13514, true));
    }

    #[test]
    fn async_markers_stop_only_after_a_run_of_refusals_with_none_taken() {
        assert!(!async_markers_give_up(ASYNC_REFUSALS_BEFORE_OFF - 1, false));
        assert!(async_markers_give_up(ASYNC_REFUSALS_BEFORE_OFF, false));
        assert!(!async_markers_give_up(ASYNC_REFUSALS_BEFORE_OFF * 4, true));
    }

    #[test]
    fn a_refused_frame_limit_keeps_the_mode_without_it() {
        let mut driver = Driver::new();
        let mut script = Script::new(&[-1, 0]);
        assert!(give(
            &mut driver,
            on(BACKEND_NVAPI, 8929),
            true,
            0,
            &mut script
        ));
        assert_eq!(
            script.take(),
            [on(BACKEND_NVAPI, 8929), on(BACKEND_NVAPI, 0)]
        );
        assert_eq!(
            (
                driver.accepted,
                driver.limiter_refused,
                driver.refused,
                driver.held_interval_us()
            ),
            (Some(on(BACKEND_NVAPI, 0)), true, false, 0)
        );
        assert!(driver.active());
    }

    #[test]
    fn a_refused_mode_leaves_nothing_accepted_and_is_not_asked_again() {
        let mut driver = Driver::new();
        let mut script = Script::new(&[-3, -3]);
        assert!(give(
            &mut driver,
            on(BACKEND_NVAPI, 8929),
            true,
            0,
            &mut script
        ));
        assert_eq!(
            (driver.accepted, driver.refused, driver.active()),
            (None, true, false)
        );
        assert!(!give(
            &mut driver,
            on(BACKEND_NVAPI, 8929),
            true,
            1,
            &mut script
        ));
        assert_eq!(script.take().len(), 2);
    }

    #[test]
    fn a_failed_clear_keeps_the_held_interval_and_retries_a_bounded_number_of_times() {
        let mut driver = Driver::new();
        let mut script = Script::new(&[0, -1]);
        give(
            &mut driver,
            on(BACKEND_STREAMLINE, 8929),
            true,
            0,
            &mut script,
        );
        assert!(give(
            &mut driver,
            on(BACKEND_STREAMLINE, 0),
            true,
            1,
            &mut script
        ));
        assert_eq!(
            script.take(),
            [on(BACKEND_STREAMLINE, 8929), on(BACKEND_STREAMLINE, 0)]
        );
        assert_eq!(
            (driver.accepted, driver.stuck, driver.held_interval_us()),
            (
                Some(on(BACKEND_STREAMLINE, 8929)),
                Some(on(BACKEND_STREAMLINE, 8929)),
                8929
            )
        );
        script.answers.extend([-1; 8]);
        for tick in 2..1 + CLEAR_RETRY_TICKS {
            assert!(!give(
                &mut driver,
                on(BACKEND_STREAMLINE, 0),
                true,
                tick,
                &mut script
            ));
        }
        assert!(script.take().is_empty());
        let mut tick = 1;
        for _ in 0..CLEAR_RETRIES {
            tick += CLEAR_RETRY_TICKS;
            give(
                &mut driver,
                on(BACKEND_STREAMLINE, 0),
                true,
                tick,
                &mut script,
            );
        }
        assert_eq!(
            script.take(),
            vec![on(BACKEND_STREAMLINE, 0); usize::from(CLEAR_RETRIES)]
        );
        for later in 1..=4 {
            give(
                &mut driver,
                on(BACKEND_STREAMLINE, 0),
                true,
                tick + later * CLEAR_RETRY_TICKS,
                &mut script,
            );
        }
        assert!(script.take().is_empty());
        assert_eq!(driver.held_interval_us(), 8929);
    }

    #[test]
    fn a_retried_clear_lands_the_mode_asked_for_and_is_not_given_again() {
        let off = Setting {
            mode: Mode::Off as u8,
            backend: BACKEND_STREAMLINE,
            interval_us: 0,
        };
        let mut driver = Driver::new();
        let mut script = Script::new(&[0, -1, 0]);
        give(
            &mut driver,
            on(BACKEND_STREAMLINE, 8929),
            true,
            0,
            &mut script,
        );
        give(&mut driver, off, true, 1, &mut script);
        assert_eq!((driver.active(), driver.held_interval_us()), (true, 8929));
        for tick in 2..1 + CLEAR_RETRY_TICKS {
            assert!(!give(&mut driver, off, true, tick, &mut script));
        }
        assert!(give(
            &mut driver,
            off,
            true,
            1 + CLEAR_RETRY_TICKS,
            &mut script
        ));
        assert!(!give(
            &mut driver,
            off,
            true,
            2 + CLEAR_RETRY_TICKS,
            &mut script
        ));
        assert_eq!(script.take(), [on(BACKEND_STREAMLINE, 8929), off, off]);
        assert_eq!(
            (
                driver.accepted,
                driver.stuck,
                driver.held_interval_us(),
                driver.active()
            ),
            (Some(off), None, 0, false)
        );

        let mut driver = Driver::new();
        let mut script = Script::new(&[0, -1, 0]);
        give(
            &mut driver,
            on(BACKEND_STREAMLINE, 8929),
            true,
            0,
            &mut script,
        );
        give(&mut driver, on(BACKEND_STREAMLINE, 0), true, 1, &mut script);
        assert!(give(
            &mut driver,
            on(BACKEND_STREAMLINE, 0),
            true,
            1 + CLEAR_RETRY_TICKS,
            &mut script
        ));
        assert_eq!(
            script.take(),
            [
                on(BACKEND_STREAMLINE, 8929),
                on(BACKEND_STREAMLINE, 0),
                on(BACKEND_STREAMLINE, 0)
            ]
        );
        assert_eq!(
            (
                driver.accepted,
                driver.stuck,
                driver.held_interval_us(),
                driver.active()
            ),
            (Some(on(BACKEND_STREAMLINE, 0)), None, 0, true)
        );
    }

    #[test]
    fn a_provider_reset_clears_the_limit_and_gives_the_setting_again() {
        let mut driver = Driver::new();
        let mut script = Script::new(&[]);
        give(
            &mut driver,
            on(BACKEND_STREAMLINE, 8929),
            true,
            0,
            &mut script,
        );
        driver.reset(1, &mut |s| script.send(s));
        assert_eq!((driver.attempted, driver.held_interval_us()), (None, 0));
        assert!(give(
            &mut driver,
            on(BACKEND_STREAMLINE, 8929),
            true,
            2,
            &mut script
        ));
        assert_eq!(
            script.take(),
            [
                on(BACKEND_STREAMLINE, 8929),
                on(BACKEND_STREAMLINE, 0),
                on(BACKEND_STREAMLINE, 8929)
            ]
        );
    }

    #[test]
    fn a_new_provider_first_clears_the_old_ones_limit_and_keeps_it_held_when_it_cannot() {
        let mut driver = Driver::new();
        let mut script = Script::new(&[0, 0, 0]);
        give(
            &mut driver,
            on(BACKEND_STREAMLINE, 8929),
            true,
            0,
            &mut script,
        );
        assert!(!give(
            &mut driver,
            on(BACKEND_NVAPI, 8929),
            false,
            1,
            &mut script
        ));
        assert_eq!(script.take(), [on(BACKEND_STREAMLINE, 8929)]);
        give(&mut driver, on(BACKEND_NVAPI, 8929), true, 2, &mut script);
        assert_eq!(
            script.take(),
            [on(BACKEND_STREAMLINE, 0), on(BACKEND_NVAPI, 8929)]
        );
        assert_eq!(
            (driver.accepted, driver.stuck),
            (Some(on(BACKEND_NVAPI, 8929)), None)
        );

        let mut driver = Driver::new();
        let mut script = Script::new(&[0, -1, 0]);
        give(
            &mut driver,
            on(BACKEND_STREAMLINE, 13514),
            true,
            0,
            &mut script,
        );
        give(&mut driver, on(BACKEND_NVAPI, 8929), true, 1, &mut script);
        assert_eq!(
            script.take(),
            [
                on(BACKEND_STREAMLINE, 13514),
                on(BACKEND_STREAMLINE, 0),
                on(BACKEND_NVAPI, 0)
            ]
        );
        assert_eq!(
            (driver.accepted, driver.stuck, driver.held_interval_us()),
            (
                Some(on(BACKEND_NVAPI, 0)),
                Some(on(BACKEND_STREAMLINE, 13514)),
                13514
            )
        );
        for tick in 2..1 + CLEAR_RETRY_TICKS {
            give(
                &mut driver,
                on(BACKEND_NVAPI, 8929),
                true,
                tick,
                &mut script,
            );
        }
        assert!(script.take().is_empty());
        give(
            &mut driver,
            on(BACKEND_NVAPI, 8929),
            true,
            1 + CLEAR_RETRY_TICKS,
            &mut script,
        );
        assert_eq!(
            script.take(),
            [on(BACKEND_STREAMLINE, 0), on(BACKEND_NVAPI, 8929)]
        );
        assert_eq!(
            (driver.accepted, driver.stuck, driver.held_interval_us()),
            (Some(on(BACKEND_NVAPI, 8929)), None, 8929)
        );
    }

    #[test]
    fn three_refused_sleeps_in_a_row_hand_the_cap_to_the_clock() {
        let _one = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        crate::pacing::testing::force(Some(CapRequest::Auto));
        SLEEP_REFUSED.store(false, Relaxed);
        SLEEP_REFUSALS.store(0, Relaxed);
        note_sleep(true);
        note_sleep(true);
        note_sleep(false);
        note_sleep(true);
        note_sleep(true);
        assert!(!SLEEP_REFUSED.load(Relaxed));
        note_sleep(true);
        assert!(SLEEP_REFUSED.load(Relaxed));
        let sleeps = sleep_enabled() && !SLEEP_REFUSED.load(Relaxed);
        let limiter = Limiter {
            mode: Mode::On as u8,
            sleeps,
            title_pacer_idle: true,
            refused: false,
            api_failed: false,
            given: None,
            active: false,
        };
        assert!(!can_limit(limiter));
        SLEEP_REFUSED.store(false, Relaxed);
        SLEEP_REFUSALS.store(0, Relaxed);
        crate::pacing::testing::force(None);
    }

    thread_local! {
        static SL_LIMIT: std::cell::Cell<Option<(u32, u32)>> = const { std::cell::Cell::new(None) };
        static NV_LIMIT: std::cell::Cell<Option<(u8, u32)>> = const { std::cell::Cell::new(None) };
    }

    unsafe extern "C" fn sl_capture(options: *const ReflexOptions) -> i32 {
        let options = unsafe { &*options };
        SL_LIMIT.set(Some((options.mode, options.frame_limit_us)));
        0
    }

    unsafe extern "C" fn nv_capture(_: *mut c_void, chosen_mode: *mut SleepMode) -> i32 {
        let chosen_mode = unsafe { &*chosen_mode };
        NV_LIMIT.set(Some((
            chosen_mode.low_latency,
            chosen_mode.minimum_interval_us,
        )));
        0
    }

    unsafe extern "C" fn no_sleep(_: *mut c_void) -> i32 {
        0
    }

    unsafe extern "C" fn no_marker(_: *mut c_void, _: *mut Marker) -> i32 {
        0
    }

    fn reach(setting: Setting, streamline: bool) -> i32 {
        REFLEX_SET.set(Some(sl_capture));
        send(
            &Api {
                streamline,
                device: 0,
                set_sleep_mode: nv_capture,
                sleep: no_sleep,
                marker: no_marker,
                async_marker: None,
                get_latency: None,
                get_sleep_status: None,
            },
            setting,
        )
    }

    #[test]
    fn cap_reaches_sleep() {
        let two = pacing::plan(CapRequest::Auto, seen(1), 1, CapPolicy::default());
        let three = pacing::plan(CapRequest::Auto, seen(2), 2, CapPolicy::default());
        assert_eq!(
            (
                two.owner,
                two.reflex_interval_us(),
                three.reflex_interval_us()
            ),
            (crate::pacing::Owner::Reflex, 8929, 13514)
        );
        let reached = |backend: u8| match backend {
            BACKEND_STREAMLINE => SL_LIMIT.get(),
            _ => NV_LIMIT
                .get()
                .map(|(chosen_mode, interval_us)| (u32::from(chosen_mode), interval_us)),
        };
        let backends = [BACKEND_STREAMLINE, BACKEND_NVAPI];
        for backend in backends {
            let streamline = backend != BACKEND_NVAPI;
            SL_LIMIT.set(None);
            NV_LIMIT.set(None);
            let mut driver = Driver::new();
            let off = Setting {
                mode: Mode::Off as u8,
                backend,
                interval_us: 0,
            };
            let steps = [
                (on(backend, two.reflex_interval_us()), (1, 8929)),
                (on(backend, three.reflex_interval_us()), (1, 13514)),
                (on(backend, 0), (1, 0)),
                (off, (0, 0)),
            ];
            for (tick, (expected, limit)) in (0u64..).zip(steps) {
                driver.give(expected, true, tick, &mut |s| reach(s, streamline));
                assert_eq!(
                    (reached(backend), driver.held_interval_us()),
                    (Some(limit), limit.1),
                    "backend {backend} step {tick}"
                );
            }
            let others: Vec<_> = backends
                .into_iter()
                .filter(|&this_backend| this_backend != backend)
                .map(reached)
                .collect();
            assert_eq!(others, [None], "backend {backend}");
        }
        assert_eq!(reach(on(BACKEND_NVAPI, 8929), true), -1);
        assert_eq!(reach(on(BACKEND_STREAMLINE, 8929), false), -1);
        assert_eq!(reach(on(BACKEND_UNLOADED, 8929), false), -1);
        assert_eq!(
            reach(
                Setting {
                    mode: Mode::Off as u8,
                    backend: BACKEND_UNLOADED,
                    interval_us: 0
                },
                true
            ),
            0
        );

        let _clock = crate::frame::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        crate::frame::tests::calm_schedule();
        let title_ns = u64::try_from(crate::frame::title_schedule().as_nanos()).unwrap_or(u64::MAX);
        let fallback = pacing::plan(
            CapRequest::ShownMilliHz(10_000),
            Observed {
                reflex_can_limit: false,
                title_interval_ns: title_ns,
                ..seen(0)
            },
            2,
            CapPolicy::default(),
        );
        assert_eq!(fallback.owner, crate::pacing::Owner::FallbackClock);
        let interval = fallback.clock_override().expect("the clock paces the cap");
        let pace_result = pace(&fallback, 0, false, true, crate::frame::title_schedule());
        assert_eq!(
            (pace_result.sleep, pace_result.clock),
            (true, Some(interval))
        );
        crate::frame::set_pacing_override(pace_result.clock);
        assert_eq!(
            crate::frame::clock_interval(),
            interval.max(crate::frame::title_schedule())
        );
        assert_eq!(crate::frame::clock_interval(), interval);
        crate::frame::tests::calm_schedule();
    }

    #[test]
    fn the_driver_structures_carry_the_frame_limit() {
        let chosen_mode = sleep_mode(true, true, 14_493);
        assert_eq!(
            (
                chosen_mode.low_latency,
                chosen_mode.boost,
                chosen_mode.minimum_interval_us,
                chosen_mode.use_markers
            ),
            (1, 1, 14_493, 1)
        );
        assert_eq!(sleep_mode(false, false, 0).minimum_interval_us, 0);
        assert_eq!(chosen_mode.version, size_of::<SleepMode>() as u32 | 1 << 16);
        assert_eq!(
            [
                streamline_mode(false, false),
                streamline_mode(true, false),
                streamline_mode(true, true)
            ],
            [0, 1, 2]
        );
    }

    #[test]
    fn reflex_limits_only_when_on_sleeping_alone_and_accepted() {
        let enabled = Mode::On as u8;
        let limiter = Limiter {
            mode: enabled,
            sleeps: true,
            title_pacer_idle: true,
            refused: false,
            api_failed: false,
            given: None,
            active: false,
        };
        assert!(can_limit(Limiter { ..limiter }));
        assert!(can_limit(Limiter {
            given: Some(enabled),
            active: true,
            ..limiter
        }));
        assert!(can_limit(Limiter {
            given: Some(Mode::Off as u8),
            ..limiter
        }));
        assert!(!can_limit(Limiter {
            mode: Mode::Off as u8,
            ..limiter
        }));
        assert!(!can_limit(Limiter {
            sleeps: false,
            ..limiter
        }));
        assert!(!can_limit(Limiter {
            title_pacer_idle: false,
            ..limiter
        }));
        assert!(!can_limit(Limiter {
            refused: true,
            ..limiter
        }));
        assert!(!can_limit(Limiter {
            api_failed: true,
            ..limiter
        }));
        assert!(!can_limit(Limiter {
            given: Some(enabled),
            active: false,
            ..limiter
        }));
    }

    #[test]
    fn a_refused_three_times_limit_arms_the_upshift_only_at_the_tick_that_lands_the_clock() {
        use crate::pacing::{Owner, gate_upshift};
        let _one = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let _clock = crate::frame::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        crate::pacing::testing::reset();
        testing::SLEEP_ENABLED.set(Some(true));
        crate::pacing::testing::force(Some(CapRequest::Auto));
        crate::frame::tests::calm_schedule();
        crate::frame::apply_startup_fps(Some(1000));
        fresh_sleep_arm();
        let title = Duration::from_millis(1);
        let two = pacing::plan(CapRequest::Auto, seen(1), 1, CapPolicy::default());
        let mut driver = Driver::new();
        let mut script = Script::new(&[0, -1, -1]);
        give(
            &mut driver,
            on(BACKEND_STREAMLINE, 8929),
            true,
            0,
            &mut script,
        );
        assert_eq!(
            enforce(&two, &driver),
            Pace {
                sleep: true,
                clock: None,
                armed: 0,
                slept: 1
            }
        );

        give(
            &mut driver,
            on(BACKEND_STREAMLINE, 13514),
            true,
            1,
            &mut script,
        );
        assert_eq!(
            script.take(),
            [
                on(BACKEND_STREAMLINE, 8929),
                on(BACKEND_STREAMLINE, 13514),
                on(BACKEND_STREAMLINE, 0)
            ]
        );
        assert_eq!(
            (
                driver.held_interval_us(),
                driver.stuck,
                driver.limiter_refused
            ),
            (8929, Some(on(BACKEND_STREAMLINE, 8929)), true)
        );
        let presents: Vec<u32> = (0..5).map(|_| gate_upshift(1, 2)).collect();
        assert_eq!(presents, [1; 5]);

        let three = pacing::plan(
            CapRequest::Auto,
            Observed {
                reflex_can_limit: false,
                ..seen(2)
            },
            2,
            CapPolicy::default(),
        );
        assert_eq!(three.owner, Owner::FallbackClock);
        let base_three = Duration::from_nanos(three.resolved.unwrap().fallback_ns);
        assert_eq!(
            enforce(&three, &driver),
            Pace {
                sleep: false,
                clock: Some(base_three),
                armed: 2,
                slept: 2
            }
        );
        assert!(!DRIVER_SLEEPS.load(Relaxed));
        assert_eq!(gate_upshift(1, 2), 2);

        let reflex_three = pacing::plan(CapRequest::Auto, seen(2), 3, CapPolicy::default());
        assert_eq!(
            pace(&reflex_three, 13514, false, true, title),
            Pace {
                sleep: true,
                clock: None,
                armed: 0,
                slept: 2
            }
        );
        assert_eq!(
            pace(&reflex_three, 0, false, true, title),
            Pace {
                sleep: true,
                clock: Some(base_three),
                armed: 2,
                slept: 2
            }
        );
        assert_eq!(
            pace(&reflex_three, 13514, false, false, title),
            Pace {
                sleep: false,
                clock: Some(base_three),
                armed: 2,
                slept: 2
            }
        );
        assert_eq!(
            pace(&reflex_three, 8929, true, true, title),
            Pace {
                sleep: false,
                clock: Some(base_three),
                armed: 2,
                slept: 2
            }
        );
        crate::frame::tests::calm_schedule();
        fresh_sleep_arm();
        testing::SLEEP_ENABLED.set(None);
        crate::pacing::testing::force(None);
        crate::pacing::testing::reset();
    }

    #[test]
    fn focus_loss_hands_the_cap_to_the_title_floor_and_never_sleeps_on_a_stale_driver_limit() {
        use crate::frame::PacingMode;
        let _one = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let _clock = crate::frame::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        crate::pacing::testing::reset();
        testing::SLEEP_ENABLED.set(Some(true));
        crate::pacing::testing::force(Some(CapRequest::Auto));
        crate::frame::tests::calm_schedule();
        fresh_sleep_arm();
        crate::frame::apply_unfocused_fps(Some(20));
        crate::frame::set_window_focused(false);
        let floor = Duration::from_millis(50);
        assert_eq!(crate::frame::title_schedule(), floor);
        let title_ns = u64::try_from(floor.as_nanos()).unwrap();
        let mut driver_sleeps = Vec::new();
        let mut title_waits = Vec::new();
        for chosen_mode in [PacingMode::Smooth, PacingMode::Static] {
            crate::frame::set_pacing(chosen_mode, None);
            let chosen_plan = pacing::plan(
                CapRequest::Auto,
                Observed {
                    title_interval_ns: title_ns,
                    reflex_can_limit: false,
                    ..seen(1)
                },
                1,
                CapPolicy::default(),
            );
            assert_eq!(
                (chosen_plan.owner, chosen_plan.reflex_interval_us()),
                (crate::pacing::Owner::Title, 0)
            );
            assert_eq!(
                pace(&chosen_plan, 0, false, true, Duration::from_millis(1)).armed,
                0
            );
            let mut driver = Driver::new();
            let mut script = Script::new(&[0, -1, 0]);
            give(&mut driver, on(BACKEND_NVAPI, 8929), true, 0, &mut script);
            give(
                &mut driver,
                on(BACKEND_NVAPI, chosen_plan.reflex_interval_us()),
                true,
                1,
                &mut script,
            );
            assert_eq!(
                (driver.held_interval_us(), driver.stuck.is_some()),
                (8929, true)
            );
            assert_eq!(
                enforce(&chosen_plan, &driver),
                Pace {
                    sleep: false,
                    clock: None,
                    armed: 1,
                    slept: 1
                }
            );
            driver_sleeps.push((tick_sleeps(&driver), driver.held_interval_us()));
            title_waits.push(crate::frame::tests::title_wait());

            give(
                &mut driver,
                on(BACKEND_NVAPI, 0),
                true,
                1 + CLEAR_RETRY_TICKS,
                &mut script,
            );
            assert_eq!((driver.held_interval_us(), driver.stuck), (0, None));
            assert_eq!(
                enforce(&chosen_plan, &driver),
                Pace {
                    sleep: true,
                    clock: None,
                    armed: 1,
                    slept: 1
                }
            );
            driver_sleeps.push((tick_sleeps(&driver), driver.held_interval_us()));
            title_waits.push(crate::frame::tests::title_wait());
        }
        assert_eq!(
            driver_sleeps,
            [(false, 8929), (true, 0), (false, 8929), (true, 0)]
        );
        assert!(
            !driver_sleeps
                .iter()
                .any(|&(sleep, retained)| sleep && retained != 0)
        );
        assert_eq!(title_waits.len(), 4);
        assert!(
            title_waits
                .iter()
                .all(|&(wait, unfocused)| unfocused && wait > floor / 2 && wait <= floor),
            "{title_waits:?}"
        );
        crate::frame::set_pacing(PacingMode::Cap, None);
        crate::frame::tests::calm_schedule();
        fresh_sleep_arm();
        unroute();
        testing::SLEEP_ENABLED.set(None);
        crate::pacing::testing::force(None);
        crate::pacing::testing::reset();
    }

    thread_local! {
        static SLEEP_CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        static MARKS: std::cell::RefCell<Vec<(u64, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    unsafe extern "C" fn counted_sleep(_: *mut c_void) -> i32 {
        SLEEP_CALLS.set(SLEEP_CALLS.get() + 1);
        0
    }

    unsafe extern "C" fn refused_sleep(_: *mut c_void) -> i32 {
        SLEEP_CALLS.set(SLEEP_CALLS.get() + 1);
        -1
    }

    unsafe extern "C" fn counted_marker(_: *mut c_void, marker: *mut Marker) -> i32 {
        let marker = unsafe { &*marker };
        MARKS.with_borrow_mut(|m| m.push((marker.frame, marker.kind)));
        0
    }

    const NVAPI_COUNTED: Api = Api {
        streamline: false,
        device: 0,
        set_sleep_mode: nv_capture,
        sleep: counted_sleep,
        marker: counted_marker,
        async_marker: None,
        get_latency: None,
        get_sleep_status: None,
    };
    const NVAPI_REFUSING: Api = Api {
        sleep: refused_sleep,
        ..NVAPI_COUNTED
    };

    fn fresh_sleep_arm() {
        *SLEEP_ARM.lock().unwrap_or_else(PoisonError::into_inner) = SleepArm {
            backend: BACKEND_UNLOADED,
            limit_us: 0,
            armed: 0,
            slept: 0,
        };
        *SLEEP_LANDED.lock().unwrap_or_else(PoisonError::into_inner) = None;
        RESET.store(false, Relaxed);
        SLEEP_REFUSED.store(false, Relaxed);
        SLEEP_REFUSALS.store(0, Relaxed);
        CPU_BYPASS_ACTIVE.store(false, Relaxed);
        CPU_BYPASS_STATE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reset();
    }

    fn route_as(published: Setting, alive: u8) {
        APPLIED.store(
            Applied {
                setting: published,
                epoch: 1,
            }
            .pack(),
            Release,
        );
        testing::LIVE_BACKEND.set(Some(alive));
    }

    fn unroute() {
        APPLIED.store(0, Release);
        testing::LIVE_BACKEND.set(None);
        BACKEND_MISMATCH.store(false, Relaxed);
    }

    fn tick_sleeps(driver: &Driver) -> bool {
        route_as(
            driver.accepted.expect("the driver took a setting"),
            BACKEND_NVAPI,
        );
        let earlier = SLEEP_CALLS.get();
        sleep_before_tick(&NVAPI_COUNTED, 7);
        SLEEP_CALLS.get() != earlier
    }

    #[test]
    fn an_accepted_limit_arms_the_upshift_only_after_its_sleep_lands() {
        use crate::pacing::gate_upshift;
        let _one = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let _clock = crate::frame::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        crate::pacing::testing::reset();
        fresh_sleep_arm();
        testing::SLEEP_ENABLED.set(Some(true));
        crate::pacing::testing::force(Some(CapRequest::Auto));
        crate::frame::tests::calm_schedule();
        crate::frame::apply_startup_fps(Some(1000));
        let three = pacing::plan(CapRequest::Auto, seen(2), 1, CapPolicy::default());
        let base_three = Duration::from_nanos(three.resolved.unwrap().fallback_ns);
        let mut driver = Driver::new();
        give(
            &mut driver,
            on(BACKEND_NVAPI, three.reflex_interval_us()),
            true,
            0,
            &mut Script::new(&[0]),
        );
        assert_eq!((driver.held_interval_us(), driver.stuck), (13514, None));
        route_as(driver.accepted.unwrap(), BACKEND_NVAPI);
        pacing::arm(1);
        SLEEP_CALLS.set(0);
        let mut seen_steps = Vec::new();
        let mut step = |contents: &'static str| seen_steps.push((contents, gate_upshift(1, 2)));
        assert_eq!(
            enforce(&three, &driver),
            Pace {
                sleep: true,
                clock: None,
                armed: 0,
                slept: 2
            }
        );
        step("enforced");
        sleep_before_tick(&NVAPI_REFUSING, 21);
        step("refused");
        assert_eq!(enforce(&three, &driver).clock, None);
        step("enforced");
        sleep_before_tick(&NVAPI_COUNTED, 22);
        step("landed");
        enforce(&three, &driver);
        step("enforced");
        for frame in 23..25 {
            sleep_before_tick(&NVAPI_REFUSING, frame);
            step("refused");
            enforce(&three, &driver);
            step("enforced");
        }
        sleep_before_tick(&NVAPI_REFUSING, 25);
        step("refused");
        assert!(SLEEP_REFUSED.load(Relaxed));
        let fallback = enforce(&three, &driver);
        step("fallback");
        let calls = SLEEP_CALLS.get();
        crate::frame::tests::calm_schedule();
        fresh_sleep_arm();
        unroute();
        testing::SLEEP_ENABLED.set(None);
        crate::pacing::testing::force(None);
        crate::pacing::testing::drain_records();
        crate::pacing::testing::reset();
        assert_eq!(
            fallback,
            Pace {
                sleep: false,
                clock: Some(base_three),
                armed: 2,
                slept: 2
            }
        );
        assert_eq!(
            seen_steps,
            [
                ("enforced", 1),
                ("refused", 1),
                ("enforced", 1),
                ("landed", 2),
                ("enforced", 2),
                ("refused", 1),
                ("enforced", 1),
                ("refused", 1),
                ("enforced", 1),
                ("refused", 1),
                ("fallback", 2),
            ]
        );
        assert_eq!(calls, 5);
    }

    #[test]
    fn focus_lost_after_the_sleep_decision_skips_the_limited_sleep_and_its_arming() {
        use crate::pacing::gate_upshift;
        let _one = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let _clock = crate::frame::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        crate::pacing::testing::reset();
        fresh_sleep_arm();
        testing::SLEEP_ENABLED.set(Some(true));
        crate::pacing::testing::force(Some(CapRequest::Auto));
        crate::frame::tests::calm_schedule();
        crate::frame::apply_startup_fps(Some(1000));
        crate::frame::apply_unfocused_fps(Some(20));
        let floor = Duration::from_millis(50);
        let two = pacing::plan(CapRequest::Auto, seen(1), 1, CapPolicy::default());
        let mut driver = Driver::new();
        give(
            &mut driver,
            on(BACKEND_NVAPI, two.reflex_interval_us()),
            true,
            0,
            &mut Script::new(&[0]),
        );
        assert_eq!(driver.held_interval_us(), 8929);
        let mut ticks = Vec::new();
        let mut title = None;
        for focused_at_sleep in [false, true] {
            crate::frame::set_window_focused(true);
            assert_eq!(
                enforce(&two, &driver),
                Pace {
                    sleep: true,
                    clock: None,
                    armed: 0,
                    slept: 1
                }
            );
            assert!(DRIVER_SLEEPS.load(Relaxed));
            crate::frame::set_window_focused(focused_at_sleep);
            let slept = tick_sleeps(&driver);
            ticks.push((slept, gate_upshift(0, 1)));
            if !focused_at_sleep {
                title = Some(crate::frame::tests::title_wait());
            }
        }
        crate::frame::tests::calm_schedule();
        fresh_sleep_arm();
        unroute();
        testing::SLEEP_ENABLED.set(None);
        crate::pacing::testing::force(None);
        crate::pacing::testing::reset();
        assert_eq!(ticks, [(false, 0), (true, 1)]);
        let Some((wait, unfocused)) = title else {
            panic!("no title wait")
        };
        assert!(unfocused && wait > floor / 2 && wait <= floor, "{title:?}");
    }

    fn off(backend: u8) -> Setting {
        Setting {
            mode: Mode::Off as u8,
            backend,
            interval_us: 0,
        }
    }

    fn with_landed_three<T>(content: impl FnOnce(&CapPlan, &mut Driver) -> T) -> T {
        let _one = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let _clock = crate::frame::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        crate::pacing::testing::reset();
        fresh_sleep_arm();
        testing::SLEEP_ENABLED.set(Some(true));
        crate::pacing::testing::force(Some(CapRequest::Auto));
        crate::frame::tests::calm_schedule();
        crate::frame::apply_startup_fps(Some(1000));
        let three = pacing::plan(CapRequest::Auto, seen(2), 1, CapPolicy::default());
        let mut driver = Driver::new();
        give(
            &mut driver,
            on(BACKEND_NVAPI, three.reflex_interval_us()),
            true,
            0,
            &mut Script::new(&[0]),
        );
        pacing::arm(1);
        enforce(&three, &driver);
        route_as(
            driver.accepted.expect("the driver took the limit"),
            BACKEND_NVAPI,
        );
        sleep_before_tick(&NVAPI_COUNTED, 30);
        let landed = (driver.held(), pacing::gate_upshift(1, 2));
        let output = content(&three, &mut driver);
        crate::frame::tests::calm_schedule();
        fresh_sleep_arm();
        unroute();
        testing::SLEEP_ENABLED.set(None);
        crate::pacing::testing::force(None);
        crate::pacing::testing::drain_records();
        crate::pacing::testing::reset();
        assert_eq!(landed, ((BACKEND_NVAPI, 13514), 2));
        output
    }

    fn with_global_driver<T>(driver: Driver, content: impl FnOnce() -> T) -> T {
        let stored = (
            *DRIVER.lock().unwrap_or_else(PoisonError::into_inner),
            GIVEN.load(Relaxed),
            ACTIVE.load(Relaxed),
            LIMITER_REFUSED.load(Relaxed),
        );
        *DRIVER.lock().unwrap_or_else(PoisonError::into_inner) = driver;
        let output = content();
        *DRIVER.lock().unwrap_or_else(PoisonError::into_inner) = stored.0;
        GIVEN.store(stored.1, Relaxed);
        ACTIVE.store(stored.2, Relaxed);
        LIMITER_REFUSED.store(stored.3, Relaxed);
        output
    }

    #[test]
    fn an_off_tick_between_two_enforces_of_the_same_limit_drops_the_landed_proof() {
        use crate::pacing::gate_upshift;
        let (retained, steps) = with_landed_three(|three, d| {
            let mut script = Script::new(&[0, 0]);
            give(d, off(BACKEND_NVAPI), true, 1, &mut script);
            let released = d.held();
            enforce(
                &pacing::plan(CapRequest::Auto, seen(0), 1, CapPolicy::default()),
                d,
            );
            give(
                d,
                on(BACKEND_NVAPI, three.reflex_interval_us()),
                true,
                2,
                &mut script,
            );
            route_as(d.accepted.expect("the limit is back"), BACKEND_NVAPI);
            let mut steps = Vec::new();
            enforce(three, d);
            steps.push(("enforced", gate_upshift(1, 2)));
            sleep_before_tick(&NVAPI_REFUSING, 31);
            steps.push(("refused", gate_upshift(1, 2)));
            enforce(three, d);
            steps.push(("enforced", gate_upshift(1, 2)));
            sleep_before_tick(&NVAPI_COUNTED, 32);
            steps.push(("landed", gate_upshift(1, 2)));
            ([released, d.held()], steps)
        });
        assert_eq!(retained, [(BACKEND_NVAPI, 0), (BACKEND_NVAPI, 13514)]);
        assert_eq!(
            steps,
            [
                ("enforced", 1),
                ("refused", 1),
                ("enforced", 1),
                ("landed", 2)
            ]
        );
    }

    #[test]
    fn a_tick_without_the_driver_drops_the_landed_proof() {
        let gates = with_landed_three(|three, d| {
            begin_tick(None);
            let skipped = pacing::gate_upshift(1, 2);
            enforce(three, d);
            [skipped, pacing::gate_upshift(1, 2)]
        });
        assert_eq!(gates, [1, 1]);
    }

    #[test]
    fn a_driver_reset_drops_the_landed_proof() {
        let gates = with_landed_three(|three, d| {
            with_global_driver(Driver::new(), || {
                reset_driver();
                let revoked = pacing::gate_upshift(0, 2);
                enforce(three, d);
                [revoked, pacing::gate_upshift(0, 2)]
            })
        });
        assert_eq!(gates, [0, 0]);
    }

    #[test]
    fn a_release_given_between_the_sleep_and_the_next_enforce_drops_the_landed_proof() {
        let (released, gates) = with_landed_three(|three, d| {
            with_global_driver(*d, || {
                super::give(Mode::Off as u8, 0, true);
                let released = DRIVER.lock().unwrap_or_else(PoisonError::into_inner).held();
                let revoked = pacing::gate_upshift(0, 2);
                enforce(three, d);
                (released, [revoked, pacing::gate_upshift(0, 2)])
            })
        });
        assert_eq!((released, gates), ((BACKEND_NVAPI, 0), [0, 0]));
    }

    #[test]
    fn a_provider_reset_request_revokes_the_landed_upshift_until_the_driver_resets() {
        let (requested, gates) = with_landed_three(|_, _| {
            provider_reset();
            let revoked = pacing::gate_upshift(0, 2);
            sleep_before_tick(&NVAPI_COUNTED, 34);
            (RESET.load(Relaxed), [revoked, pacing::gate_upshift(0, 2)])
        });
        assert_eq!((requested, gates), (true, [0, 0]));
    }

    unsafe extern "C" fn resetting_sleep(_: *mut c_void) -> i32 {
        reset_driver();
        0
    }

    unsafe extern "C" fn reset_requesting_sleep(_: *mut c_void) -> i32 {
        provider_reset();
        0
    }

    #[test]
    fn a_reset_while_the_sleep_is_in_flight_leaves_the_upshift_unproven() {
        let sleeps: [unsafe extern "C" fn(*mut c_void) -> i32; 3] =
            [resetting_sleep, reset_requesting_sleep, counted_sleep];
        let visited = sleeps.map(|sleep| {
            with_landed_three(|three, d| {
                with_global_driver(Driver::new(), || {
                    enforce(three, d);
                    sleep_before_tick(
                        &Api {
                            sleep,
                            ..NVAPI_COUNTED
                        },
                        33,
                    );
                    (
                        SLEEP_LANDED
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .is_some(),
                        pacing::gate_upshift(0, 2),
                    )
                })
            })
        });
        assert_eq!(visited, [(false, 0), (false, 0), (true, 2)]);
    }

    thread_local! {
        static SL_SLEEPS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    unsafe extern "C" fn counted_sl_sleep(_: *const c_void) -> i32 {
        SL_SLEEPS.set(SL_SLEEPS.get() + 1);
        0
    }

    fn focused_token(_: u64) -> Option<*mut c_void> {
        Some(NonNull::dangling().as_ptr())
    }

    fn unfocusing_token(frame: u64) -> Option<*mut c_void> {
        crate::frame::set_window_focused(false);
        focused_token(frame)
    }

    unsafe extern "C" fn unfocusing_sleep(_: *mut c_void) -> i32 {
        crate::frame::set_window_focused(false);
        0
    }

    const STREAMLINE_COUNTED: Api = Api {
        streamline: true,
        ..NVAPI_COUNTED
    };

    fn with_floor_two<T>(backend: u8, content: impl FnOnce(&CapPlan, &Driver) -> T) -> T {
        let _one = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let _clock = crate::frame::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        crate::pacing::testing::reset();
        fresh_sleep_arm();
        testing::SLEEP_ENABLED.set(Some(true));
        crate::pacing::testing::force(Some(CapRequest::Auto));
        crate::frame::tests::calm_schedule();
        crate::frame::apply_startup_fps(Some(1000));
        crate::frame::apply_unfocused_fps(Some(20));
        let two = pacing::plan(CapRequest::Auto, seen(1), 1, CapPolicy::default());
        let mut driver = Driver::new();
        give(
            &mut driver,
            on(backend, two.reflex_interval_us()),
            true,
            0,
            &mut Script::new(&[0]),
        );
        route_as(driver.accepted.expect("the driver took the limit"), backend);
        let output = content(&two, &driver);
        crate::frame::set_window_focused(true);
        crate::frame::tests::calm_schedule();
        fresh_sleep_arm();
        unroute();
        testing::SLEEP_ENABLED.set(None);
        crate::pacing::testing::force(None);
        crate::pacing::testing::drain_records();
        crate::pacing::testing::reset();
        output
    }

    fn hook_streamline_sleep(_backend: u8, pieces: Option<SleepParts>) {
        REFLEX_SLEEP.set(pieces);
    }

    fn sleeps_given_the_token(
        backend: u8,
        token: fn(u64) -> Option<*mut c_void>,
    ) -> (u32, u32, u32, bool) {
        with_floor_two(backend, |two, d| {
            hook_streamline_sleep(backend, Some((counted_sl_sleep, token)));
            SL_SLEEPS.set(0);
            for frame in 40..43 {
                crate::frame::set_window_focused(true);
                enforce(two, d);
                sleep_before_tick(&STREAMLINE_COUNTED, frame);
            }
            hook_streamline_sleep(backend, None);
            (
                SL_SLEEPS.get(),
                pacing::gate_upshift(0, 1),
                SLEEP_REFUSALS.load(Relaxed),
                SLEEP_REFUSED.load(Relaxed),
            )
        })
    }

    #[test]
    fn focus_lost_while_the_streamline_token_is_taken_skips_the_sleep_without_a_refusal() {
        let tokens: [fn(u64) -> Option<*mut c_void>; 2] = [unfocusing_token, focused_token];
        let visited = tokens.map(|token| sleeps_given_the_token(BACKEND_STREAMLINE, token));
        assert_eq!(visited, [(0, 0, 0, false), (3, 1, 0, false)]);
    }

    fn proof_after_a_token_tick(backend: u8, token: fn(u64) -> Option<*mut c_void>) -> (u32, u32) {
        with_floor_two(backend, |two, d| {
            hook_streamline_sleep(backend, Some((counted_sl_sleep, focused_token)));
            crate::frame::set_window_focused(true);
            enforce(two, d);
            sleep_before_tick(&STREAMLINE_COUNTED, 60);
            let landed = pacing::gate_upshift(0, 1);
            hook_streamline_sleep(backend, Some((counted_sl_sleep, token)));
            sleep_before_tick(&STREAMLINE_COUNTED, 61);
            hook_streamline_sleep(backend, None);
            crate::frame::set_window_focused(true);
            enforce(two, d);
            (landed, pacing::gate_upshift(0, 1))
        })
    }

    #[test]
    fn a_sleep_skipped_at_the_token_drops_the_landed_proof() {
        let tokens: [fn(u64) -> Option<*mut c_void>; 2] = [unfocusing_token, focused_token];
        let visited = tokens.map(|token| proof_after_a_token_tick(BACKEND_STREAMLINE, token));
        assert_eq!(visited, [(1, 0), (1, 1)]);
    }

    #[test]
    fn focus_lost_during_the_sleep_leaves_the_upshift_unproven() {
        let sleeps: [unsafe extern "C" fn(*mut c_void) -> i32; 2] =
            [unfocusing_sleep, counted_sleep];
        let visited = sleeps.map(|sleep| {
            with_floor_two(BACKEND_NVAPI, |two, d| {
                crate::frame::set_window_focused(true);
                enforce(two, d);
                sleep_before_tick(
                    &Api {
                        sleep,
                        ..NVAPI_COUNTED
                    },
                    50,
                );
                (
                    SLEEP_LANDED
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .is_some(),
                    pacing::gate_upshift(0, 1),
                )
            })
        });
        assert_eq!(visited, [(false, 0), (true, 1)]);
    }

    #[test]
    fn the_tick_sleeps_and_marks_only_through_the_published_backend() {
        let _one = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        crate::pacing::testing::reset();
        fresh_sleep_arm();
        crate::pacing::testing::force(Some(CapRequest::Auto));
        let nvapi = on(BACKEND_NVAPI, 8929);
        let mut visited = Vec::new();
        for (published, alive, sleeps) in [
            (nvapi, BACKEND_NVAPI, true),
            (nvapi, BACKEND_NVAPI, false),
            (nvapi, BACKEND_UNLOADED, true),
            (nvapi, BACKEND_STREAMLINE, true),
            (on(BACKEND_UNLOADED, 0), BACKEND_UNLOADED, true),
        ] {
            route_as(published, alive);
            DRIVER_SLEEPS.store(sleeps, Relaxed);
            SLEEP_CALLS.set(0);
            MARKS.with_borrow_mut(Vec::clear);
            sleep_before_tick(&NVAPI_COUNTED, 11);
            mark(&NVAPI_COUNTED, 11, Kind::SimulationStart);
            visited.push((
                SLEEP_CALLS.get(),
                MARKS.with_borrow(Vec::len),
                BACKEND_MISMATCH.load(Relaxed),
            ));
        }
        crate::pacing::testing::force(Some(CapRequest::Off));
        route_as(nvapi, BACKEND_NVAPI);
        DRIVER_SLEEPS.store(false, Relaxed);
        let unpaced = [true, false].map(|enabled| {
            testing::SLEEP_ENABLED.set(Some(enabled));
            SLEEP_CALLS.set(0);
            sleep_before_tick(&NVAPI_COUNTED, 12);
            SLEEP_CALLS.get()
        });
        testing::SLEEP_ENABLED.set(None);
        unroute();
        crate::pacing::testing::force(None);
        crate::pacing::testing::reset();
        assert_eq!(
            visited,
            [
                (1, 1, false),
                (0, 1, false),
                (0, 0, true),
                (0, 0, true),
                (0, 0, true)
            ]
        );
        assert_eq!(unpaced, [1, 0]);
    }

    #[test]
    fn the_boot_line_is_said_once_with_the_cap_off() {
        let _one = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        crate::pacing::testing::reset();
        crate::pacing::testing::force(Some(CapRequest::Off));
        let given = GIVEN.swap(NONE, Relaxed);
        say_unpaced_boot();
        let before_given = pacing::boot_said();
        GIVEN.store(on(BACKEND_NVAPI, 0).key(), Relaxed);
        say_unpaced_boot();
        let said = pacing::boot_said();
        GIVEN.store(given, Relaxed);
        crate::pacing::testing::force(None);
        crate::pacing::testing::reset();
        assert_eq!((before_given, said), (false, true));
    }

    #[test]
    fn markers_and_the_sleep_follow_the_published_backend_and_wait_out_a_provider_change() {
        assert_eq!(backend_from(Some(true), true, true), BACKEND_STREAMLINE);
        assert_eq!(backend_from(Some(true), false, true), BACKEND_STREAMLINE);
        assert_eq!(backend_from(Some(false), false, true), BACKEND_NVAPI);
        assert_eq!(backend_from(Some(false), true, true), BACKEND_UNLOADED);
        assert_eq!(backend_from(Some(false), true, false), BACKEND_NVAPI);
        assert_eq!(backend_from(None, true, true), BACKEND_UNLOADED);
        assert_eq!(
            routed(BACKEND_STREAMLINE, BACKEND_STREAMLINE),
            Some(BACKEND_STREAMLINE)
        );
        assert_eq!(routed(BACKEND_NVAPI, BACKEND_NVAPI), Some(BACKEND_NVAPI));
        assert_eq!(routed(BACKEND_STREAMLINE, BACKEND_NVAPI), None);
        assert_eq!(routed(BACKEND_NVAPI, BACKEND_UNLOADED), None);
        assert_eq!(routed(BACKEND_UNLOADED, BACKEND_UNLOADED), None);

        let mut driver = Driver::new();
        let mut dispatched = Vec::new();
        for (tick, expected) in [
            (0, on(BACKEND_NVAPI, 8929)),
            (1, on(BACKEND_UNLOADED, 8929)),
        ] {
            driver.give(expected, true, tick, &mut |s| {
                dispatched.push(s);
                route(s, false, |_, _| -1, |_| 0)
            });
        }
        assert_eq!(
            dispatched,
            [
                on(BACKEND_NVAPI, 8929),
                on(BACKEND_NVAPI, 0),
                on(BACKEND_UNLOADED, 8929),
                on(BACKEND_UNLOADED, 0)
            ]
        );
        assert_eq!(
            (driver.accepted, driver.refused, driver.held_interval_us()),
            (Some(on(BACKEND_NVAPI, 0)), true, 0)
        );
        assert_eq!(
            routed(driver.accepted.unwrap().backend, BACKEND_UNLOADED),
            None
        );
    }

    #[test]
    fn reflex_sleep_defaults_on_and_honors_disable_values() {
        assert!(parse_sleep_enabled(None));
        assert!(parse_sleep_enabled(Some("")));
        assert!(parse_sleep_enabled(Some("1")));
        assert!(parse_sleep_enabled(Some("true")));
        assert!(!parse_sleep_enabled(Some("0")));
        assert!(!parse_sleep_enabled(Some("off")));
        assert!(!parse_sleep_enabled(Some("FALSE")));
        assert!(!parse_sleep_enabled(Some(" no ")));
        assert_eq!(parse_use_markers(None), 1);
        assert_eq!(parse_use_markers(Some("1")), 1);
        assert_eq!(parse_use_markers(Some("0")), 0);
        assert_eq!(parse_use_markers(Some("off")), 0);
    }

    #[test]
    fn nvapi_struct_versions_and_pclstats_tracelogging_blobs_match_spec() {
        assert_eq!(version::<SleepMode>(), 0x0001_002C);
        assert_eq!(version::<Marker>(), 0x0001_0058);
        assert_eq!(version::<AsyncMarker>(), 0x0001_0058);
        assert_eq!(version::<SleepStatus>(), 0x0001_0088);
        assert_eq!(version::<LatencyResult>(), 0x0001_3C28);
        assert_eq!(Kind::PcLatencyPing as u32, 8);
        assert_eq!(AsyncKind::OutOfBandRenderSubmitStart as u32, 9);
        assert_eq!(AsyncKind::OutOfBandRenderSubmitEnd as u32, 10);
        assert_eq!(AsyncKind::OutOfBandPresentStart as u32, 11);
        assert_eq!(AsyncKind::OutOfBandPresentEnd as u32, 12);

        // Validate TraceLogging metadata size headers match exact slice lengths.
        for blob in [
            &pclstats::PROVIDER_METADATA[..],
            &pclstats::INIT_EVENT_METADATA[..],
            &pclstats::FLAGS_EVENT_METADATA[..],
            &pclstats::INPUT_EVENT_METADATA[..],
            &pclstats::MARKER_EVENT_METADATA[..],
        ] {
            let declared = u16::from_le_bytes([blob[0], blob[1]]) as usize;
            assert_eq!(declared, blob.len());
        }
    }

    #[test]
    fn cpu_bound_sleep_bypass_engages_after_8_frames_rearms_below_85_pct_and_keeps_markers_flowing()
    {
        let mut bypass = CpuSleepBypass::default();
        // 7 consecutive CPU-bound frames (cpu >= 0.92 * gpu): not yet bypassed.
        for _ in 0..7 {
            assert!(!bypass.observe(13_000, 12_000, false));
        }
        // 8th consecutive frame engages bypass!
        assert!(bypass.observe(13_000, 12_000, false));
        // Hysteresis deadband (e.g. 0.88 * gpu): stays bypassed without flapping.
        for _ in 0..4 {
            assert!(bypass.observe(10_560, 12_000, false));
        }
        // Active Reflex FPS cap immediately re-arms driver sleep so cap pacing is respected.
        assert!(!bypass.observe(13_000, 12_000, true));

        // Re-engage bypass, then transition into GPU-bound load (< 0.85 * gpu) -> re-arms sleep!
        for _ in 0..8 {
            bypass.observe(14_000, 12_000, false);
        }
        assert!(bypass.bypassed);
        for _ in 0..30 {
            bypass.observe(9_000, 16_000, false);
        }
        assert!(
            !bypass.bypassed,
            "GPU-bound frames (< 0.85 * gpu) must re-arm Reflex sleep"
        );

        let _one = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        crate::pacing::testing::reset();
        fresh_sleep_arm();
        crate::pacing::testing::force(Some(CapRequest::Off));
        route_as(on(BACKEND_NVAPI, 0), BACKEND_NVAPI);
        testing::SLEEP_ENABLED.set(Some(true));

        assert!(!parse_cpu_bypass(None));
        assert!(!parse_cpu_bypass(Some("")));
        assert!(!parse_cpu_bypass(Some("0")));
        assert!(!parse_cpu_bypass(Some("off")));
        assert!(parse_cpu_bypass(Some("1")));
        assert!(parse_cpu_bypass(Some(" ON ")));
        assert!(parse_cpu_bypass(Some("true")));

        testing::CPU_BYPASS.set(Some(false));
        CPU_BYPASS_ACTIVE.store(true, Relaxed);
        SLEEP_CALLS.set(0);
        begin_tick(Some(&NVAPI_COUNTED));
        assert_eq!(
            SLEEP_CALLS.get(),
            1,
            "Reflex SDK 3.4.1: Sleep() runs every frame unless VELO_REFLEX_CPU_BYPASS=1"
        );
        SIM_OPEN.store(0, Relaxed);
        TICK.store(0, Relaxed);

        testing::CPU_BYPASS.set(Some(true));
        CPU_BYPASS_ACTIVE.store(true, Relaxed);
        PING_PENDING.store(true, Relaxed);
        SLEEP_CALLS.set(0);
        MARKS.with_borrow_mut(Vec::clear);
        let before_frame = LAST.load(Relaxed);

        begin_tick(Some(&NVAPI_COUNTED));
        let tick_frame = TICK.load(Relaxed);
        assert_eq!(tick_frame, before_frame + 1);
        assert_eq!(
            SLEEP_CALLS.get(),
            0,
            "sleep must be skipped while CPU-bound bypass is active"
        );
        assert_eq!(SIM_OPEN.load(Relaxed), tick_frame);

        // `SIM_OPEN` closes once at handoff (`SIM_OPEN.compare_exchange`) and `tick_end` does not duplicate!
        assert!(
            SIM_OPEN
                .compare_exchange(tick_frame, 0, Relaxed, Relaxed)
                .is_ok()
        );
        mark(&NVAPI_COUNTED, tick_frame, Kind::SimulationEnd);
        let closed_at_tick_end = SIM_OPEN
            .compare_exchange(TICK.swap(0, Relaxed), 0, Relaxed, Relaxed)
            .is_ok();
        assert!(
            !closed_at_tick_end,
            "tick_end must not emit duplicate SimulationEnd after frame_built"
        );

        // Non-flip tick: `SIM_OPEN` stays open until `tick_end`, which closes it once.
        begin_tick(Some(&NVAPI_COUNTED));
        let non_flip_frame = TICK.swap(0, Relaxed);
        assert_eq!(non_flip_frame, tick_frame + 1);
        assert!(
            SIM_OPEN
                .compare_exchange(non_flip_frame, 0, Relaxed, Relaxed)
                .is_ok()
        );
        mark(&NVAPI_COUNTED, non_flip_frame, Kind::SimulationEnd);

        let emitted = MARKS.with_borrow(Clone::clone);
        assert_eq!(
            emitted,
            vec![
                (tick_frame, Kind::PcLatencyPing as u32),
                (tick_frame, Kind::SimulationStart as u32),
                (tick_frame, Kind::SimulationEnd as u32),
                (non_flip_frame, Kind::SimulationStart as u32),
                (non_flip_frame, Kind::SimulationEnd as u32),
            ]
        );

        testing::CPU_BYPASS.set(None);
        testing::SLEEP_ENABLED.set(None);
        fresh_sleep_arm();
        unroute();
        crate::pacing::testing::force(None);
        crate::pacing::testing::reset();
    }

    #[test]
    fn get_latency_stage_summary_computes_p50_and_p95_for_new_frames_only() {
        let zero: FrameReport = unsafe { mem::zeroed() };
        let mut ring = [zero; 64];
        for index in 0..10u64 {
            ring[index as usize] = FrameReport {
                frame: 100 + index,
                simulation_start: 1_000,
                simulation_end: 1_000 + 4_000 + index * 100,
                submit_start: 6_000,
                submit_end: 6_000 + 2_000 + index * 50,
                os_queue_start: 8_500,
                os_queue_end: 8_500 + 500 + index * 20,
                gpu_start: 9_000,
                gpu_end: 9_000 + 11_000 + index * 200,
                gpu_active_us: (10_500 + index * 200) as u32,
                ..zero
            };
        }
        let sleeps = [0u64, 500, 1_000, 1_500, 2_000];
        let call_result =
            summarize_latency_reports(&ring, 104, &sleeps).expect("frames 105..=109 summarized");
        assert_eq!(call_result.count, 5);
        assert_eq!(call_result.max_frame, 109);
        assert_eq!(call_result.sim_us, [4_700, 4_900]);
        assert_eq!(call_result.submit_us, [2_350, 2_450]);
        assert_eq!(call_result.os_queue_us, [640, 680]);
        assert_eq!(call_result.gpu_render_us, [11_900, 12_300]);
        assert_eq!(call_result.total_driver_lat_us, [20_400, 20_800]);
        assert_eq!(call_result.sleep_us, [1_000, 2_000]);
        assert!(summarize_latency_reports(&ring, 109, &[]).is_none());
    }

    #[test]
    fn out_of_band_present_frame_ids_advance_per_present_and_pair_start_with_end() {
        let sequence = AtomicU64::new(0);
        let latched = AtomicU64::new(0);
        let mut visited = Vec::new();
        for _generated in 0..4 {
            let submit_start =
                present_frame_id(AsyncKind::OutOfBandRenderSubmitStart, &sequence, &latched);
            let submit_end =
                present_frame_id(AsyncKind::OutOfBandRenderSubmitEnd, &sequence, &latched);
            let begin = present_frame_id(AsyncKind::OutOfBandPresentStart, &sequence, &latched);
            let finish = present_frame_id(AsyncKind::OutOfBandPresentEnd, &sequence, &latched);
            assert_eq!((submit_start, submit_end, finish), (begin, begin, begin));
            visited.push(begin);
        }
        assert_eq!(visited, [1, 2, 3, 4]);
        assert_eq!(
            present_frame_id(
                AsyncKind::OutOfBandPresentEnd,
                &AtomicU64::new(0),
                &AtomicU64::new(0)
            ),
            1
        );
    }

    #[test]
    fn input_sampled_latches_qpc_once_per_open_tick_for_reflex_report() {
        let _one = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let previous_qpc = INPUT_SAMPLE_QPC.swap(0, Relaxed);
        let previous_sampled = INPUT_SAMPLED_FRAME.swap(0, Relaxed);
        let previous_tick = TICK.swap(0, Relaxed);
        let previous_sim = SIM_OPEN.swap(0, Relaxed);
        let previous_thread_id = TICK_TID.swap(0, Relaxed);

        // Before any tick samples input, ReflexReport falls back to live QPC (> 0).
        let fallback_report = crate::slfg::abi::ReflexReport::default();
        assert!(fallback_report.input_sample_time > 0);

        // Open tick 777 on this thread and sample input once.
        TICK_TID.store(current_tid(), Relaxed);
        TICK.store(777, Relaxed);
        SIM_OPEN.store(777, Relaxed);
        input_sampled();
        let latched = INPUT_SAMPLE_QPC.load(Relaxed);
        assert!(latched > 0);
        assert_eq!(INPUT_SAMPLED_FRAME.load(Relaxed), 777);
        assert_eq!(
            crate::slfg::abi::ReflexReport::default().input_sample_time,
            latched
        );

        // Second call within the same tick frame is a no-op (preserves first sample timestamp).
        INPUT_SAMPLE_QPC.store(123_456_789, Relaxed);
        input_sampled();
        assert_eq!(INPUT_SAMPLE_QPC.load(Relaxed), 123_456_789);
        assert_eq!(
            crate::slfg::abi::ReflexReport::default().input_sample_time,
            123_456_789
        );

        // Once SIM_OPEN closes (`SimulationEnd` emitted), late input reads do not re-latch a closed frame.
        TICK.store(778, Relaxed);
        SIM_OPEN.store(0, Relaxed);
        input_sampled();
        assert_ne!(INPUT_SAMPLED_FRAME.load(Relaxed), 778);

        TICK_TID.store(previous_thread_id, Relaxed);
        SIM_OPEN.store(previous_sim, Relaxed);
        TICK.store(previous_tick, Relaxed);
        INPUT_SAMPLED_FRAME.store(previous_sampled, Relaxed);
        INPUT_SAMPLE_QPC.store(previous_qpc, Relaxed);
    }
}

#[cfg(test)]
mod gb202_silicon {
    use super::*;
    use crate::nvapi;
    use std::mem;
    use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12CreateDevice, ID3D12Device,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD,
        DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory4,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW,
        WS_OVERLAPPEDWINDOW,
    };
    use windows::core::{Interface, w};

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        notice: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(window, notice, wparam, lparam) }
    }

    type SleepFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type SetSleepModeFn = unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32;
    type MarkerFn = unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32;

    fn nv<T>(identifier: u32) -> T {
        let query_interface_result = nvapi::query_interface(identifier).expect("NVAPI interface");
        unsafe { mem::transmute_copy::<*const c_void, T>(&query_interface_result) }
    }

    fn low_latency(device: &ID3D12Device) -> (i32, bool) {
        let nv_result: GetSleepStatusFn = nv(GET_SLEEP_STATUS);
        let mut status = SleepStatus {
            version: version::<SleepStatus>(),
            low_latency_mode: 0,
            fs_vrr: 0,
            cpl_vsync_on: 0,
            sleep_interval_us: 0,
            use_game_sleep: 0,
            fullscreen_iflip: 0,
            fg_multiplier: 0,
            dfg_control: 0,
            dfg_frame_time_target_us: 0,
            reserved: [0; 114],
        };
        let rc = unsafe { nv_result(device.as_raw(), &mut status) };
        (rc, status.low_latency_mode != 0)
    }

    fn set_mode(device: &ID3D12Device) -> i32 {
        let set_sleep_mode_fn: SetSleepModeFn = nv(SET_SLEEP_MODE);
        let mut chosen_mode = sleep_mode(true, false, 0);
        unsafe { set_sleep_mode_fn(device.as_raw(), &mut chosen_mode) }
    }

    fn async_marker(queue: &ID3D12CommandQueue, frame: u64, category: AsyncKind) -> i32 {
        let async_marker_fn: AsyncMarkerFn = nv(SET_ASYNC_FRAME_MARKER);
        let mut parameters = AsyncMarker {
            version: version::<AsyncMarker>(),
            frame,
            kind: category as u32,
            present_frame: frame,
            reserved: [0; 56],
        };
        unsafe { async_marker_fn(queue.as_raw(), &mut parameters) }
    }

    #[test]
    #[ignore = "requires real NVIDIA D3D12 + NVAPI silicon (NVIDIA hardware)"]
    fn gb202_reflex_sleep_mode_markers_and_async_queues_on_a_swap_chain() {
        let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1() }.expect("CreateDXGIFactory1");
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("D3D12CreateDevice");
        let device = device.expect("device");
        let direct = || -> ID3D12CommandQueue {
            unsafe {
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
            }
            .expect("direct queue")
        };
        let graphics = direct();
        let present_q = direct();
        println!(
            "[reflex-silicon] NotifyOutOfBandCommandQueue(present)={:?}",
            nvapi::notify_out_of_band_queue(&present_q, crate::nvapi::OutOfBandQueue::Present)
        );

        let set_before = set_mode(&device);
        let earlier = low_latency(&device);
        println!(
            "[reflex-silicon] SetSleepMode before swap chain={set_before} GetSleepStatus={earlier:?}"
        );

        let hinstance: HMODULE = unsafe { GetModuleHandleW(None) }.expect("module handle");
        let class_name = w!("VeloReflexSiliconTestWindow");
        let wndclassw = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassW(&wndclassw) };
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("velo-reflex-test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                256,
                256,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        }
        .expect("test window");
        let descriptor = DXGI_SWAP_CHAIN_DESC1 {
            Width: 256,
            Height: 256,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let swap_chain =
            unsafe { factory.CreateSwapChainForHwnd(&graphics, window, &descriptor, None, None) };
        println!(
            "[reflex-silicon] CreateSwapChainForHwnd(GRAPHICS)={:?}",
            swap_chain.as_ref().map(|_| ())
        );
        let swap_chain = swap_chain.ok();
        let after_swap_chain = low_latency(&device);
        let set_after = set_mode(&device);
        let after_reset = low_latency(&device);
        println!(
            "[reflex-silicon] after swap chain GetSleepStatus={after_swap_chain:?}; SetSleepMode again={set_after} GetSleepStatus={after_reset:?}"
        );

        let sleep: SleepFn = nv(SLEEP);
        let marker: MarkerFn = nv(SET_LATENCY_MARKER);
        let mut sleep_refused = 0;
        let mut marker_refused = 0;
        let mut async_status: Vec<(&str, AsyncKind, i32, u32)> = Vec::new();
        let mut note_async = |queue: &'static str, category: AsyncKind, rc: i32| match async_status
            .iter_mut()
            .find(|(q, k, r, _)| *q == queue && *k == category && *r == rc)
        {
            Some(record) => record.3 += 1,
            None => async_status.push((queue, category, rc, 1)),
        };
        for frame in 1..=120u64 {
            if unsafe { sleep(device.as_raw()) } != 0 {
                sleep_refused += 1;
            }
            let mut mark = |category: Kind| {
                let mut this_marker = Marker {
                    version: version::<Marker>(),
                    frame,
                    kind: category as u32,
                    reserved0: 0,
                    reserved: [0; 56],
                };
                if unsafe { marker(device.as_raw(), &mut this_marker) } != 0 {
                    marker_refused += 1;
                }
            };
            mark(Kind::SimulationStart);
            mark(Kind::SimulationEnd);
            mark(Kind::SubmitStart);
            note_async(
                "graphics",
                AsyncKind::OutOfBandRenderSubmitStart,
                async_marker(&graphics, frame, AsyncKind::OutOfBandRenderSubmitStart),
            );
            note_async(
                "graphics",
                AsyncKind::OutOfBandRenderSubmitEnd,
                async_marker(&graphics, frame, AsyncKind::OutOfBandRenderSubmitEnd),
            );
            mark(Kind::SubmitEnd);
            mark(Kind::PresentStart);
            note_async(
                "present_q",
                AsyncKind::OutOfBandPresentStart,
                async_marker(&present_q, frame, AsyncKind::OutOfBandPresentStart),
            );
            note_async(
                "graphics",
                AsyncKind::OutOfBandPresentStart,
                async_marker(&graphics, frame, AsyncKind::OutOfBandPresentStart),
            );
            if let Some(swap_chain) = &swap_chain {
                let _ = unsafe { swap_chain.Present(0, DXGI_PRESENT(0)) };
            }
            note_async(
                "present_q",
                AsyncKind::OutOfBandPresentEnd,
                async_marker(&present_q, frame, AsyncKind::OutOfBandPresentEnd),
            );
            note_async(
                "graphics",
                AsyncKind::OutOfBandPresentEnd,
                async_marker(&graphics, frame, AsyncKind::OutOfBandPresentEnd),
            );
            mark(Kind::PresentEnd);
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
        let after_frames = low_latency(&device);

        let get_latency: GetLatencyFn = nv(GET_LATENCY);
        let layout = std::alloc::Layout::new::<LatencyResult>();
        let mut summary =
            unsafe { Box::from_raw(std::alloc::alloc_zeroed(layout).cast::<LatencyResult>()) };
        summary.version = version::<LatencyResult>();
        let latency_rc = unsafe { get_latency(device.as_raw(), &raw mut *summary) };
        let timed = summary
            .frames
            .iter()
            .filter(|this_frame| {
                this_frame.frame != 0
                    && this_frame.gpu_end > this_frame.gpu_start
                    && this_frame.simulation_end > this_frame.simulation_start
            })
            .count();
        let gpu_frame_us_maximum = summary
            .frames
            .iter()
            .map(|this_frame| this_frame.gpu_frame_us)
            .max()
            .unwrap_or(0);
        println!(
            "[reflex-silicon] after 120 frames GetSleepStatus={after_frames:?} sleep_refused={sleep_refused} marker_refused={marker_refused} GetLatency rc={latency_rc} frames_timed={timed} gpu_frame_us_max={gpu_frame_us_maximum}"
        );
        for (queue, category, rc, total) in &async_status {
            println!(
                "[reflex-silicon] SetAsyncFrameMarker queue={queue} kind={category:?} status={rc} count={total}"
            );
        }
        unsafe {
            let _ = DestroyWindow(window);
        }
        assert_eq!(
            (sleep_refused, marker_refused),
            (0, 0),
            "Sleep / SetLatencyMarker refused per frame"
        );
        assert_eq!(latency_rc, 0, "GetLatency must return NVAPI_OK");
        if swap_chain.is_some() {
            assert!(
                after_frames.1,
                "GetSleepStatus.bLowLatencyMode must be on after markers and presents"
            );
            assert!(timed > 0, "GetLatency must report timed frames");
        }
    }
}
