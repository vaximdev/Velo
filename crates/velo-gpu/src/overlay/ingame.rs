use super::perf;
use crate::bug_bundle;
use crate::bvh;
use crate::dlss;
use crate::dlss::DLSS;
use crate::dlss::DLSS_RR;
use crate::dlss::FSR;
use crate::dlss::XESS;
use crate::dlssfg;
use crate::hdr;
use crate::hdrshot;
use crate::host;
use crate::overlay::panels;
use crate::overlay::panels::Corner;
use crate::pacing;
use crate::qa_remote;
use crate::queues::GRAPHICS;
use crate::slfg;
use crate::xefg;
use std::env;
use std::fmt;
use std::fmt::Formatter;
use std::mem;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;
use velo_core::flight;
use velo_core::i18n;
use velo_ingame_ui::input::Key;
use velo_ingame_ui::line::Line;
use velo_ui::primitives::PacketError;

use velo_ingame_ui::input::InputKind;
use velo_ingame_ui::settings::value;
use velo_ingame_ui::{
    DisplayInfo, FgHealth, FrameSample, GamePauseState, HudCorner, InputEvent, OverlayHost,
    OverlayShell, PerfStats, PerfStatus, PrewarmLook, PrewarmReport, Replays, Routed, SettingId,
    Settings, SheetState,
};
use velo_ui::primitives::{FramePacket, OutputSpec, Stamp};
use velo_ui::resolve::OutputMode;
use velo_ui::shade::UiParams;
use velo_ui::text::{TextSystem, Weight};
use velo_ui_d3d12::device::{DeviceOwnership, Gpu};
use velo_ui_d3d12::renderer::{ExternalTarget, RenderError, UiRenderer};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::dlssfg::Generator;
use crate::host::Host;
use crate::present_queue::PresentQueue;

const SAMPLES: usize = 128;
const STATUS_EVERY_S: f64 = 0.5;

#[cfg(test)]
static RAM_SAMPLES: AtomicU64 = AtomicU64::new(0);

fn bytes_to_gib(raw_bytes: u64) -> f32 {
    (raw_bytes as f64 / f64::from(1u32 << 30)) as f32
}

fn process_ram_gb() -> f32 {
    #[cfg(test)]
    RAM_SAMPLES.fetch_add(1, Relaxed);
    bytes_to_gib(host::private_bytes())
}

fn pack_present_sample(millis: f32, base_millis: f32) -> u64 {
    u64::from(millis.to_bits()) | (u64::from(base_millis.to_bits()) << 32)
}

fn unpack_present_sample(raw_value: u64) -> (f32, f32) {
    let millis = f32::from_bits(raw_value as u32);
    let base_millis = f32::from_bits((raw_value >> 32) as u32);
    (millis, base_millis)
}

const UNKNOWN: u8 = 0;
const YES: u8 = 1;
const NO: u8 = 2;

static LOADING: AtomicBool = AtomicBool::new(true);
static WANTED: AtomicBool = AtomicBool::new(false);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static OPEN: AtomicBool = AtomicBool::new(false);
// Settings callbacks may already hold STATE through the F10 input path.
static REQUESTED_HUD: AtomicU8 = AtomicU8::new(u8::MAX);
static REQUESTED_HUD_HIDDEN: AtomicU8 = AtomicU8::new(u8::MAX);
static REQUESTED_HUD_STYLE: AtomicU8 = AtomicU8::new(u8::MAX);
static ACHIEVEMENT_PENDING: AtomicBool = AtomicBool::new(false);
static REQUESTED_OPEN_ACHIEVEMENTS: AtomicBool = AtomicBool::new(false);

pub fn set_hud_mode(chosen_mode: u8) {
    REQUESTED_HUD.store(chosen_mode, Release);
}

/// Wakes `tick()` so `OverlayShell` drains newly enqueued achievement unlock toasts.
pub fn notify_achievement_pending() {
    if !BENCH.load(Relaxed) {
        ACHIEVEMENT_PENDING.store(true, Release);
    }
}

/// Requests opening the F10 Achievements tab (for example from `XGameUiShowAchievementsAsync`).
pub fn request_open_achievements() {
    if !BENCH.load(Relaxed) {
        REQUESTED_OPEN_ACHIEVEMENTS.store(true, Release);
    }
}

static TICK_ACTIVE: AtomicBool = AtomicBool::new(false);
static BENCH: AtomicBool = AtomicBool::new(false);
static PAD_CHORD: AtomicBool = AtomicBool::new(true);
static FAILED: AtomicBool = AtomicBool::new(false);
static DRAWABLE: AtomicU8 = AtomicU8::new(UNKNOWN);
static STATE: Mutex<Option<Ingame>> = Mutex::new(None);

const PREWARM_ACTIVE: u8 = 1;
const PREWARM_LOADING: u8 = 2;
const PREWARM_BANNER: u8 = 4;
pub(crate) const PREWARM_MISSES_BEFORE_FALLBACK: u64 = 240;

static PREWARM_MADE: AtomicU64 = AtomicU64::new(0);
static PREWARM_OF: AtomicU64 = AtomicU64::new(0);
static PREWARM_FLAGS: AtomicU8 = AtomicU8::new(0);
static PREWARM_LIVE: AtomicBool = AtomicBool::new(false);
static PREWARM_MISSES: AtomicU64 = AtomicU64::new(0);
static PREWARM_PRESENTED: AtomicU64 = AtomicU64::new(0);
static LOADING_SCREEN: AtomicBool = AtomicBool::new(true);

// Isolate the counters written by Present from the input-poll flags.
#[repr(align(64))]
struct PresentSamples {
    last: AtomicU64,
    head: AtomicU64,
    ring: [AtomicU64; SAMPLES],
}

static PRESENT: PresentSamples = PresentSamples {
    last: AtomicU64::new(0),
    head: AtomicU64::new(0),
    ring: [const { AtomicU64::new(0) }; SAMPLES],
};

/// The environment variables that put the overlay in bench mode: nothing is
/// drawn, neither menu opens and the pad chord never delays Start.
pub fn bench_mode(variables: impl IntoIterator<Item = (String, String)>) -> bool {
    variables.into_iter().any(|(k, _)| {
        !matches!(
            k.as_str(),
            "VELO_BENCH_ROUTE"
                | "VELO_MV_FLICKER"
                | "VELO_MV_FLICKER_LOG"
                | "VELO_MV_FLICKER_THRESH"
                | "VELO_MV_FLICKER_MIN_PX"
        ) && (k.starts_with("VELO_BENCH_") || k == "VELO_INPUT_SCRIPT")
    })
}

/// Whether `VELO_OVERLAY_HINT=0` or `VELO_BOOT_HINT=0` hides the boot hint for this run.
pub fn hint_disabled(variables: impl IntoIterator<Item = (String, String)>) -> bool {
    variables.into_iter().any(|(k, v)| {
        let t = v.trim();
        (k == "VELO_OVERLAY_HINT" && t == "0")
            || (k == "VELO_BOOT_HINT"
                && matches!(
                    t.to_ascii_lowercase().as_str(),
                    "0" | "false" | "off" | "no"
                ))
    })
}

/// Whether this run is a bench run.
pub fn bench() -> bool {
    BENCH.load(Relaxed)
}

/// The boot settings the shell starts from: in bench mode the hint and the
/// perf HUD are forced off for this run without touching what is saved.
pub fn boot_settings(stored: Settings, bench: bool) -> Settings {
    if bench {
        stored
            .with(SettingId::BootHint, value::OFF)
            .with(SettingId::PerfHud, value::HUD_OFF)
    } else {
        stored
    }
}

pub(crate) fn prewarm_flags(summary: PrewarmReport) -> u8 {
    match summary.look {
        None => 0,
        Some(look) => {
            PREWARM_ACTIVE
                | if summary.loading_cache {
                    PREWARM_LOADING
                } else {
                    0
                }
                | if look == PrewarmLook::Banner {
                    PREWARM_BANNER
                } else {
                    0
                }
        }
    }
}

pub(crate) fn prewarm_from(created: u64, of: u64, flag_bits: u8) -> PrewarmReport {
    if flag_bits & PREWARM_ACTIVE == 0 {
        return PrewarmReport::IDLE;
    }
    let look = if flag_bits & PREWARM_BANNER != 0 {
        PrewarmLook::Banner
    } else {
        PrewarmLook::Boot
    };
    PrewarmReport::active(created, of, flag_bits & PREWARM_LOADING != 0, look)
}

pub(crate) fn report_prewarm(summary: PrewarmReport) {
    let flag_bits = prewarm_flags(summary);
    PREWARM_MADE.store(summary.made, Relaxed);
    PREWARM_OF.store(summary.of, Relaxed);
    if PREWARM_FLAGS.swap(flag_bits, Release) & PREWARM_ACTIVE == 0
        && flag_bits & PREWARM_ACTIVE != 0
    {
        PREWARM_MISSES.store(0, Relaxed);
    }
}

fn reported_prewarm() -> PrewarmReport {
    let flag_bits = PREWARM_FLAGS.load(Acquire);
    prewarm_from(
        PREWARM_MADE.load(Relaxed),
        PREWARM_OF.load(Relaxed),
        flag_bits,
    )
}

fn prewarm_pending() -> bool {
    PREWARM_FLAGS.load(Acquire) & PREWARM_ACTIVE != 0 || PREWARM_LIVE.load(Acquire)
}

pub(crate) fn prewarm_counts() -> (bool, u32, u32) {
    let active = prewarm_pending();
    let created = PREWARM_MADE.load(Relaxed).min(u64::from(u32::MAX)) as u32;
    let of = PREWARM_OF.load(Relaxed).min(u64::from(u32::MAX)) as u32;
    (active, created, of)
}

pub fn note_screen(pause: GamePauseState) {
    LOADING_SCREEN.store(
        matches!(pause, GamePauseState::Loading | GamePauseState::Frontend),
        Relaxed,
    );
    qa_remote::set_pause_state(pause);
}

pub(crate) fn on_loading_screen() -> bool {
    LOADING_SCREEN.load(Relaxed)
}

pub(crate) fn prewarm_drawable(
    installed: bool,
    failed: bool,
    bench: bool,
    drawable: u8,
    misses: u64,
) -> bool {
    installed && !failed && !bench && drawable != NO && misses < PREWARM_MISSES_BEFORE_FALLBACK
}

pub(crate) fn draws_prewarm() -> bool {
    prewarm_drawable(
        INSTALLED.load(Acquire),
        FAILED.load(Relaxed),
        BENCH.load(Relaxed),
        DRAWABLE.load(Relaxed),
        PREWARM_MISSES.load(Relaxed),
    )
}

pub(crate) fn end_prewarm() {
    report_prewarm(PrewarmReport::IDLE);
    PREWARM_MISSES.store(0, Relaxed);
}

#[cfg(test)]
pub(crate) fn prewarm_presented() -> u64 {
    PREWARM_PRESENTED.load(Relaxed)
}

fn heading_drawable(contents: &TextSystem, text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(|character| {
            contents.has_glyph(Weight::Semibold, character)
                && contents.has_glyph(Weight::Regular, character)
        })
}

fn adopt_headings(shell: &mut OverlayShell) -> Option<TextSystem> {
    if i18n::language().starts_with("en") {
        return None;
    }
    let contents = TextSystem::new();
    let compiling = i18n::text("overlay.compiling_pipelines");
    let loading = i18n::text("overlay.loading_pipelines");
    if heading_drawable(&contents, compiling) && heading_drawable(&contents, loading) {
        shell.set_prewarm_titles(compiling, loading);
    }
    Some(contents)
}

/// Seconds on the clock every overlay event and frame is stamped with.
pub fn now() -> f64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Starts the in-game overlay over `host`'s settings. Nothing is drawn and
/// no GPU object exists until the shell has something to show.
pub fn install(host: Box<dyn OverlayHost + Send>, stored: Settings, bench: bool) -> bool {
    BENCH.store(bench, Relaxed);
    let display = host.current_display_info();
    let now_result = now();
    let mut shell = OverlayShell::new(boot_settings(stored, bench), display, now_result);
    shell.adopt_timing(&*host);
    shell.set_pause_state(GamePauseState::Loading, now_result);
    let contents = if bench {
        None
    } else {
        adopt_headings(&mut shell)
    };
    shell.set_prewarm(reported_prewarm(), now_result);
    let ingame = Ingame {
        shell,
        host,
        text: contents,
        packet: None,
        revision: 0,
        drained: PRESENT.head.load(Relaxed),
        warmup_until: 0.0,
        status_at: f64::NEG_INFINITY,
        queued: Replays::default(),
        draw: None,
        in_flight: false,
        displayed: None,
    };
    let mut current_state = lock();
    LOADING.store(true, Release);
    PRESENT.last.store(0, Relaxed);
    *current_state = Some(ingame);
    if let Some(this_state) = current_state.as_mut() {
        let hidden = match REQUESTED_HUD_HIDDEN.swap(u8::MAX, Acquire) {
            u8::MAX => perf::classic_owns_corner(),
            v => v != 0,
        };
        this_state.shell.set_hud_hidden(hidden);
        drain_requested_hud_style(this_state);
    }
    INSTALLED.store(true, Release);
    publish(current_state.as_ref());
    true
}

/// Whether the overlay is installed, owns F10 and has drawn on the current
/// swap chain; when not, F10 goes to the previous menu.
pub fn usable() -> bool {
    INSTALLED.load(Acquire)
        && !FAILED.load(Relaxed)
        && !BENCH.load(Relaxed)
        && DRAWABLE.load(Relaxed) == YES
}

/// Closes the Quick Sheet and hands every held key and button back to the
/// game; the presses it was deferring come back from the next `tick`.
pub fn release_input() {
    let mut current_state = lock();
    if let Some(this_state) = current_state.as_mut() {
        this_state.release(now());
    }
    publish(current_state.as_ref());
}

/// Whether the pad chord should run: never in bench mode.
pub fn chord_enabled() -> bool {
    INSTALLED.load(Acquire) && !BENCH.load(Relaxed) && PAD_CHORD.load(Relaxed)
}

/// Whether the Quick Sheet is open.
pub fn is_open() -> bool {
    OPEN.load(Acquire)
}

/// Routes one input event through the shell; `None` when the overlay is not
/// usable and the event belongs to the game and the previous menu.
pub fn route(input_event: InputEvent) -> Option<Routed> {
    if !usable() {
        return None;
    }
    let mut current_state = lock();
    let this_state = current_state.as_mut()?;
    let routed = this_state.shell.handle(input_event, &mut *this_state.host);
    drain_requested_hud_hidden(this_state);
    drain_requested_hud_style(this_state);
    publish(current_state.as_ref());
    Some(routed)
}

/// Routes the mouse at `(x, y)` in a client area of `client` pixels, with a
/// button edge when `down` is given; `None` before the overlay has drawn.
pub fn route_pointer(x: f32, y: f32, client: (f32, f32), down: Option<bool>) -> Option<Routed> {
    if !usable() {
        return None;
    }
    let mut current_state = lock();
    let this_state = current_state.as_mut()?;
    let (width, height) = this_state.draw.as_ref()?.size;
    let x = x * width as f32 / client.0.max(1.0);
    let y = y * height as f32 / client.1.max(1.0);
    let category = match down {
        None => InputKind::PointerMove { x, y },
        Some(down) => InputKind::PointerButton {
            x,
            y,
            down,
            displayed: this_state.displayed.unwrap_or(Stamp {
                epoch: 0,
                revision: 0,
            }),
        },
    };
    if !this_state.shell.accepts_pointer(category) {
        return None;
    }
    let routed = this_state.shell.handle(
        InputEvent {
            t: now(),
            kind: category,
        },
        &mut *this_state.host,
    );
    drain_requested_hud_hidden(this_state);
    drain_requested_hud_style(this_state);
    publish(current_state.as_ref());
    Some(routed)
}

/// Routes mouse wheel notches to the open Quick Sheet; `None` while it is closed.
pub fn route_wheel(notches: i8) -> Option<Routed> {
    if !usable() || !is_open() {
        return None;
    }
    let mut current_state = lock();
    let this_state = current_state.as_mut()?;
    let routed = this_state.shell.handle(
        InputEvent {
            t: now(),
            kind: InputKind::Wheel { notches },
        },
        &mut *this_state.host,
    );
    drain_requested_hud_hidden(this_state);
    drain_requested_hud_style(this_state);
    publish(current_state.as_ref());
    Some(routed)
}

/// Ctrl+F12: asks for a bug bundle through the overlay, which toasts it, or
/// straight when there is no overlay; `false` when refused.
pub fn bug_bundle_key() -> bool {
    if INSTALLED.load(Acquire) {
        let mut current_state = lock();
        if let Some(this_state) = current_state.as_mut() {
            let claimed = this_state
                .shell
                .request_bug_bundle(now(), &mut *this_state.host);
            publish(current_state.as_ref());
            return claimed;
        }
    }
    bug_bundle::request()
}

pub(crate) fn bundle_view() -> Option<(Settings, DisplayInfo, PerfStats)> {
    let current_state = lock();
    let this_state = current_state.as_ref()?;
    let display = this_state.host.current_display_info();
    let running = this_state
        .shell
        .running_settings(&*this_state.host)
        .with(SettingId::Hdr, u16::from(display.hdr));
    Some((running, display, this_state.shell.telemetry().stats()))
}

/// Advances the shell's timers from the input poll and returns the pad
/// presses it hands back to the game.
pub fn tick() -> Replays {
    if !TICK_ACTIVE.load(Acquire)
        && REQUESTED_HUD.load(Acquire) == u8::MAX
        && REQUESTED_HUD_HIDDEN.load(Acquire) == u8::MAX
        && REQUESTED_HUD_STYLE.load(Acquire) == u8::MAX
        && !hdrshot::notice_pending()
        && !ACHIEVEMENT_PENDING.load(Acquire)
        && !REQUESTED_OPEN_ACHIEVEMENTS.load(Acquire)
    {
        return Replays::default();
    }
    let mut current_state = lock();
    let Some(this_state) = current_state.as_mut() else {
        return Replays::default();
    };
    let now_result = now();
    let chosen_mode = REQUESTED_HUD.swap(u8::MAX, Acquire);
    if chosen_mode != u8::MAX {
        this_state
            .shell
            .set_hud_mode(u16::from(chosen_mode), now_result);
    }
    drain_requested_hud_hidden(this_state);
    drain_requested_hud_style(this_state);
    let _ = ACHIEVEMENT_PENDING.swap(false, Acquire);
    if REQUESTED_OPEN_ACHIEVEMENTS.swap(false, Acquire)
        && usable()
        && this_state.shell.pause_state().allows_sheet()
    {
        this_state
            .shell
            .open_achievements_tab(now_result, &*this_state.host);
    }
    let mut replays = this_state.shell.tick(now_result, &mut *this_state.host);
    drain_requested_hud_hidden(this_state);
    drain_requested_hud_style(this_state);
    if replays.is_empty() {
        replays = mem::take(&mut this_state.queued);
    }
    publish(current_state.as_ref());
    replays
}

/// Whether presents may tear, which a variable-refresh display follows.
pub fn variable_refresh() -> bool {
    host::tearing_allowed()
}

/// Tells the shell what the game is showing.
pub fn set_pause(pause: GamePauseState) {
    qa_remote::set_pause_state(pause);
    let mut current_state = lock();
    if let Some(this_state) = current_state.as_mut() {
        this_state.set_pause(pause, now());
    }
    publish(current_state.as_ref());
}

#[inline(never)]
pub(super) fn cycle_hud() -> bool {
    if !INSTALLED.load(Acquire) || FAILED.load(Relaxed) || DRAWABLE.load(Relaxed) == NO || bench() {
        return false;
    }
    let mut current_state = lock();
    let Some(this_state) = current_state.as_mut() else {
        return false;
    };
    let now_result = now();
    for down in [true, false] {
        let category = InputKind::Key { key: Key::F9, down };
        this_state.shell.handle(
            InputEvent {
                t: now_result,
                kind: category,
            },
            &mut *this_state.host,
        );
    }
    drain_requested_hud_hidden(this_state);
    drain_requested_hud_style(this_state);
    publish(current_state.as_ref());
    true
}

fn drain_requested_hud_hidden(ingame: &mut Ingame) -> bool {
    let hidden = REQUESTED_HUD_HIDDEN.swap(u8::MAX, Acquire);
    if hidden != u8::MAX {
        ingame.shell.set_hud_hidden(hidden != 0);
        true
    } else {
        false
    }
}

pub(super) fn set_hud_style(style: u8) {
    REQUESTED_HUD_STYLE.store(style, Release);
}

fn drain_requested_hud_style(ingame: &mut Ingame) -> bool {
    let style = REQUESTED_HUD_STYLE.swap(u8::MAX, Acquire);
    if style == u8::MAX {
        return false;
    }
    ingame.shell.set_perf_overlay_style(u16::from(style));
    true
}

pub(super) fn hide_hud(hidden: bool) {
    REQUESTED_HUD_HIDDEN.store(u8::from(hidden), Release);
}

#[inline(never)]
pub(crate) fn plain_presented(streamline: bool, xefg: bool) {
    let displayed = if streamline {
        slfg::after_present();
        slfg::shown_per_frame()
    } else if xefg {
        xefg::after_present();
        xefg::shown_each()
    } else {
        return frame_presented();
    };
    frame_presented_with(displayed);
}

#[inline(never)]
pub(crate) fn frame_presented() {
    frame_presented_with(1);
}

#[inline(never)]
pub(crate) fn frame_presented_with(shown_frames: u32) {
    if !INSTALLED.load(Acquire) || BENCH.load(Relaxed) {
        return;
    }
    if LOADING.load(Relaxed) {
        PRESENT.last.store(0, Relaxed);
        return;
    }
    sample_present(now_nanos(), shown_frames);
}

fn sample_present(number: u64, shown_frames: u32) {
    let latest = PRESENT.last.swap(number, Relaxed);
    if latest == 0 || number <= latest {
        return;
    }
    let dt_millis = (number - latest) as f32 / 1.0e6;
    let millis = dt_millis / shown_frames.max(1) as f32;
    let location = PRESENT.head.load(Relaxed);
    PRESENT.ring[(location % SAMPLES as u64) as usize]
        .store(pack_present_sample(millis, dt_millis), Relaxed);
    PRESENT.head.store(location + 1, Release);
}

#[must_use]
pub(crate) struct Pending {
    stamp: Stamp,
    drawn_mask: u32,
    prewarm: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    Submitted,
    NotSubmitted,
    Unfenced,
}

#[derive(Clone, Copy)]
pub(crate) struct BackBuffer<'a> {
    pub(crate) resource: &'a ID3D12Resource,
    pub(crate) format: DXGI_FORMAT,
    pub(crate) hdr: bool,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) state: D3D12_RESOURCE_STATES,
}

// Staging belongs to graphics. Only a list submitted directly on the
// dedicated queue borrows its present turn for uploads and fence signals.
#[derive(Clone, Copy)]
pub(crate) enum Queue<'a> {
    Graphics,
    Present(&'a Arc<PresentQueue>),
}

impl Queue<'_> {
    fn with<R>(self, host: &Host, callback: impl FnOnce(&ID3D12CommandQueue) -> R) -> R {
        match self {
            Self::Graphics => host.with_queue(GRAPHICS, callback),
            Self::Present(pq) => {
                let _turn = pq.present();
                callback(pq.queue())
            }
        }
    }

    fn matches(self, bound: &Option<Arc<PresentQueue>>) -> bool {
        match (self, bound) {
            (Self::Graphics, None) => true,
            (Self::Present(left), Some(right)) => left.queue() == right.queue(),
            _ => false,
        }
    }
}

pub(crate) fn target_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => Some(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),
        DXGI_FORMAT_B8G8R8A8_UNORM => Some(DXGI_FORMAT_B8G8R8A8_UNORM_SRGB),
        DXGI_FORMAT_R10G10B10A2_UNORM => Some(format),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        _ => None,
    }
}

fn output_mode(rtv: DXGI_FORMAT, header: bool) -> OutputMode {
    match rtv {
        DXGI_FORMAT_R10G10B10A2_UNORM if header => OutputMode::Pq {
            paper_white_nits: hdr::paper_white(),
        },
        DXGI_FORMAT_R16G16B16A16_FLOAT if header => OutputMode::Scrgb {
            paper_white_nits: hdr::paper_white(),
        },
        DXGI_FORMAT_R16G16B16A16_FLOAT => OutputMode::LinearSdr,
        _ => OutputMode::SdrUnorm,
    }
}

#[inline(never)]
pub(crate) fn update_back_buffer(format: DXGI_FORMAT) {
    if !INSTALLED.load(Acquire) || BENCH.load(Relaxed) {
        return;
    }
    let drawable = target_format(format).is_some();
    DRAWABLE.store(if drawable { YES } else { NO }, Relaxed);
}

#[inline(never)]
pub(crate) fn record(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    back: BackBuffer,
    queue: Queue,
) -> Option<Pending> {
    if !INSTALLED.load(Acquire) || BENCH.load(Relaxed) {
        return None;
    }
    let prewarm = prewarm_pending();
    let rtv = target_format(back.format);
    let Some(rtv) = rtv else {
        if OPEN.load(Acquire) {
            release_input();
        }
        missed_prewarm();
        return None;
    };
    if !WANTED.load(Acquire)
        && !prewarm
        && REQUESTED_HUD_HIDDEN.load(Acquire) == u8::MAX
        && REQUESTED_HUD_STYLE.load(Acquire) == u8::MAX
    {
        return None;
    }
    let mut current_state = lock();
    let Some(this_state) = current_state.as_mut() else {
        missed_prewarm();
        return None;
    };
    if this_state.in_flight || FAILED.load(Relaxed) {
        if FAILED.load(Relaxed) {
            missed_prewarm();
        }
        return None;
    }
    let hidden_changed = drain_requested_hud_hidden(this_state);
    let style_changed = drain_requested_hud_style(this_state);
    if hidden_changed || style_changed {
        publish(Some(&*this_state));
    }
    let target = Target {
        queue,
        hdr: back.hdr,
        back: back.resource,
        rtv,
        width: back.width,
        height: back.height,
        state: back.state,
    };
    match this_state.compose(host, list, target) {
        Ok(Some(p)) => {
            this_state.in_flight = true;
            Some(p)
        }
        Ok(None) => {
            publish(current_state.as_ref());
            None
        }
        Err(error) => {
            this_state.fail(host, &error);
            publish(current_state.as_ref());
            missed_prewarm();
            None
        }
    }
}

fn missed_prewarm() {
    if PREWARM_FLAGS.load(Relaxed) & PREWARM_ACTIVE != 0 {
        PREWARM_MISSES.fetch_add(1, Relaxed);
    }
}

#[inline(never)]
pub(crate) fn finish(host: &Host, waiting: Option<Pending>, dispatched: Sent) {
    let Some(waiting) = waiting else { return };
    let mut current_state = lock();
    let Some(this_state) = current_state.as_mut() else {
        return;
    };
    this_state.in_flight = false;
    let Some(this_draw) = this_state.draw.as_mut() else {
        return;
    };
    // The pending frame pins Draw (and therefore its submitting queue) until finish.
    let bound = this_draw.present.clone();
    let finished = bound
        .as_ref()
        .map_or(Queue::Graphics, Queue::Present)
        .with(host, |_| settle(this_draw, dispatched));
    match finished {
        Ok(true) => {
            this_state
                .shell
                .presented(waiting.stamp, waiting.drawn_mask);
            this_state.displayed = Some(waiting.stamp);
            if waiting.prewarm {
                PREWARM_MISSES.store(0, Relaxed);
                PREWARM_PRESENTED.fetch_add(1, Relaxed);
            }
        }
        Ok(false) => {}
        Err(error) => this_state.fail(host, &Fault::Render(error)),
    }
    publish(current_state.as_ref());
}

fn settle(draw: &mut Draw, dispatched: Sent) -> Result<bool, RenderError> {
    let fenced = match dispatched {
        Sent::Submitted => draw.gpu.signal_submitted().ok(),
        Sent::NotSubmitted => return draw.renderer.abandon().map(|()| false),
        Sent::Unfenced => None,
    };
    match fenced {
        Some(fence) => draw.renderer.submitted(fence),
        None => {
            draw.renderer.retain_unfenced()?;
            draw.renderer.release_after_idle(&mut draw.gpu)
        }
    }
    .map(|()| true)
}

fn lock() -> MutexGuard<'static, Option<Ingame>> {
    STATE.lock().unwrap_or_else(|error| error.into_inner())
}

fn publish(current_state: Option<&Ingame>) {
    let failed = FAILED.load(Relaxed);
    let (desired, open, tick_active, padding_chord) =
        current_state.map_or((false, false, false, true), |this_state| {
            PREWARM_LIVE.store(!failed && this_state.shell.prewarm_visible(), Release);
            let desired = !failed && !this_state.shell.is_idle();
            let open = !failed && this_state.shell.sheet_state() == SheetState::Open;
            let tick_active =
                (!failed && this_state.shell.needs_tick()) || !this_state.queued.is_empty();
            (
                desired,
                open,
                tick_active,
                this_state.shell.settings().is_on(SettingId::PadChord),
            )
        });
    PAD_CHORD.store(padding_chord, Relaxed);
    TICK_ACTIVE.store(tick_active, Release);
    WANTED.store(desired, Release);
    OPEN.store(open, Release);
}

fn now_nanos() -> u64 {
    (now() * 1.0e9) as u64
}

enum Fault {
    Device(windows::core::Error),
    Render(RenderError),
    Packet(PacketError),
}

impl fmt::Display for Fault {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Fault::Device(this_device) => write!(formatter, "device: {this_device}"),
            Fault::Render(render) => write!(formatter, "renderer: {render}"),
            Fault::Packet(this_packet) => write!(formatter, "packet: {this_packet:?}"),
        }
    }
}

impl From<windows::core::Error> for Fault {
    fn from(error: windows::core::Error) -> Self {
        Fault::Device(error)
    }
}

impl From<RenderError> for Fault {
    fn from(render_error: RenderError) -> Self {
        Fault::Render(render_error)
    }
}

#[derive(Clone, Copy)]
struct Target<'a> {
    queue: Queue<'a>,
    hdr: bool,
    back: &'a ID3D12Resource,
    rtv: DXGI_FORMAT,
    width: u32,
    height: u32,
    state: D3D12_RESOURCE_STATES,
}

struct Draw {
    present: Option<Arc<PresentQueue>>,
    gpu: Gpu,
    renderer: UiRenderer,
    atlas: Option<u64>,
    rtv: DXGI_FORMAT,
    mode: OutputMode,
    size: (u32, u32),
    epoch: u32,
}

unsafe impl Send for Draw {}

enum Generation {
    Streamline { shown: u32, asked: u32, on: bool },
    Xe { shown: u32, asked: u32, on: bool },
    Host(Generator, u32),
    Off,
}

fn generation_status(source: Generation) -> (FgHealth, u8, &'static str) {
    use Generation::*;
    let active = |displayed: u32, name| (FgHealth::Active, displayed.min(255) as u8, name);
    let paused = |requested: u32, name| (FgHealth::Paused, (requested.min(5) + 1) as u8, name);
    match source {
        Streamline {
            shown: displayed, ..
        } if displayed > 1 => active(displayed, "Streamline"),
        Streamline {
            asked: requested,
            on: true,
            ..
        } if requested > 0 => (FgHealth::Fallback, 1, "Streamline"),
        Streamline {
            asked: requested, ..
        } if requested > 0 => paused(requested, "Streamline"),
        Xe {
            shown: displayed, ..
        } if displayed > 1 => active(displayed, "XeSS"),
        Xe {
            asked: requested,
            on: true,
            ..
        } if requested > 0 => paused(requested, "XeSS"),
        Host(Generator::Dlss, each) if each > 0 => active(each.saturating_add(1), "NGX"),
        Host(g, each) if each > 0 => active(each.saturating_add(1), g.name()),
        _ => (FgHealth::Off, 1, ""),
    }
}

struct Ingame {
    shell: OverlayShell,
    host: Box<dyn OverlayHost + Send>,
    text: Option<TextSystem>,
    packet: Option<FramePacket>,
    revision: u64,
    drained: u64,
    warmup_until: f64,
    status_at: f64,
    queued: Replays,
    draw: Option<Draw>,
    in_flight: bool,
    displayed: Option<Stamp>,
}

impl Ingame {
    fn compose(
        &mut self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        target: Target,
    ) -> Result<Option<Pending>, Fault> {
        let now_result = now();
        self.drain(now_result);
        self.shell.set_prewarm(reported_prewarm(), now_result);
        if now_result - self.status_at >= STATUS_EVERY_S {
            self.status_at = now_result;
            self.refresh_status(host, target);
        }
        let replays = self.shell.tick(now_result, &mut *self.host);
        if !replays.is_empty() {
            self.queued = replays;
        }
        if self.shell.is_idle() {
            return Ok(None);
        }
        let chosen_mode = output_mode(target.rtv, target.hdr);
        self.ready(host, target, chosen_mode)?;
        let Some(this_draw) = self.draw.as_mut() else {
            return Ok(None);
        };
        let specification = OutputSpec::new(target.width, target.height, this_draw.epoch);
        self.revision += 1;
        let contents = self.text.get_or_insert_with(TextSystem::new);
        let packet = self.packet.get_or_insert_with(FramePacket::with_capacity);
        let bit_mask = self
            .shell
            .build(packet, contents, specification, self.revision)
            .map_err(Fault::Packet)?;
        if bit_mask == 0 {
            return Ok(None);
        }
        let revision = contents.atlas().revision();
        if this_draw.atlas != Some(revision) {
            let atlas = contents.atlas();
            target.queue.with(host, |_| {
                this_draw.renderer.upload_atlas(&mut this_draw.gpu, atlas)
            })?;
            this_draw.atlas = Some(revision);
        }
        this_draw.renderer.gate().publish(bit_mask);
        let descriptor = D3D12_RENDER_TARGET_VIEW_DESC {
            Format: target.rtv,
            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let rtv = if target.rtv == DXGI_FORMAT_R10G10B10A2_UNORM {
            D3D12_CPU_DESCRIPTOR_HANDLE::default()
        } else {
            host.rtv(0, Some(target.back), Some(&descriptor))
        };
        let completed = this_draw.gpu.completed()?;
        let external = ExternalTarget {
            resource: target.back,
            rtv,
            rtv_format: target.rtv,
            width: target.width,
            height: target.height,
            initial_state: target.state,
            final_state: target.state,
            supports_srv: false,
        };
        let prewarm = self.shell.prewarm_visible();
        let recorded = this_draw.renderer.record_into_target(
            &this_draw.gpu,
            list,
            packet,
            &external,
            completed,
        )?;
        Ok(recorded.stamp.map(|timestamp| Pending {
            stamp: timestamp,
            drawn_mask: recorded.drawn_mask,
            prewarm,
        }))
    }

    fn ready(&mut self, host: &Host, target: Target, chosen_mode: OutputMode) -> Result<(), Fault> {
        let size = (target.width, target.height);
        if self
            .draw
            .as_ref()
            .is_some_and(|this_draw| !target.queue.matches(&this_draw.present))
        {
            self.retire_draw(host)?;
            self.shell.resized();
            self.displayed = None;
        }
        let shell = &mut self.shell;
        target.queue.with(host, |queue| -> Result<(), Fault> {
            let d = match self.draw.as_mut() {
                Some(this_draw) => this_draw,
                None => {
                    let mut gpu =
                        Gpu::from_queue(&host.device, queue, DeviceOwnership::SharedEngine)?;
                    let specification = OutputSpec::new(size.0, size.1, 1);
                    let mut renderer =
                        UiRenderer::new(&mut gpu, specification, UiParams::default(), chosen_mode)?;
                    renderer.prepare_target(&mut gpu, target.rtv)?;
                    let present = match target.queue {
                        Queue::Graphics => None,
                        Queue::Present(pq) => Some(Arc::clone(pq)),
                    };
                    self.draw.insert(Draw {
                        present,
                        gpu,
                        renderer,
                        atlas: None,
                        rtv: target.rtv,
                        mode: chosen_mode,
                        size,
                        epoch: 1,
                    })
                }
            };
            if d.size != size {
                d.renderer.resize(&mut d.gpu, size.0, size.1)?;
                d.size = size;
                d.epoch = d.epoch.wrapping_add(1).max(1);
                shell.resized();
            }
            if d.rtv != target.rtv {
                d.renderer.prepare_target(&mut d.gpu, target.rtv)?;
                d.rtv = target.rtv;
            }
            if d.mode != chosen_mode {
                d.renderer.set_output_mode(chosen_mode);
                d.mode = chosen_mode;
            }
            Ok(())
        })
    }

    fn retire_draw(&mut self, host: &Host) -> Result<(), RenderError> {
        let Some(mut this_draw) = self.draw.take() else {
            return Ok(());
        };
        let bound = this_draw.present.clone();
        bound
            .as_ref()
            .map_or(Queue::Graphics, Queue::Present)
            .with(host, |_| {
                let result = this_draw.renderer.release_after_idle(&mut this_draw.gpu);
                drop(this_draw);
                result
            })
    }

    fn set_pause(&mut self, pause: GamePauseState, amount: f64) {
        let loading = pause == GamePauseState::Loading;
        if loading || self.shell.pause_state() == GamePauseState::Loading {
            PRESENT.last.store(0, Relaxed);
            self.drained = PRESENT.head.load(Acquire);
            self.shell.clear_telemetry();
            self.warmup_until = amount + 2.0;
        }
        LOADING.store(loading, Release);
        self.shell.set_pause_state(pause, amount);
    }

    #[inline(never)]
    fn drain(&mut self, amount: f64) {
        if self.warmup_until > 0.0 && amount >= self.warmup_until {
            self.warmup_until = 0.0;
            self.shell.clear_telemetry();
            self.drained = PRESENT.head.load(Acquire);
            PRESENT.last.store(0, Relaxed);
        }
        let head = PRESENT.head.load(Acquire);
        let origin = self.drained.max(head.saturating_sub(SAMPLES as u64));
        let busy = crate::overlay::perf::busy_share();
        for index in origin..head {
            let (millis, base_millis) = unpack_present_sample(
                PRESENT.ring[(index % SAMPLES as u64) as usize].load(Relaxed),
            );
            if millis.is_finite() && millis > 0.0 {
                let gpu_interval_millis = if base_millis.is_finite() && base_millis > 0.0 {
                    base_millis
                } else {
                    millis
                };
                self.shell.push_frame_sample(FrameSample {
                    frame_ms: millis,
                    gpu_ms: busy.map(|this_busy| gpu_interval_millis * this_busy),
                    cpu_ms: flight::last_cpu_ms(),
                });
            }
        }
        self.drained = head;
    }

    #[inline(never)]
    fn refresh_status(&mut self, host: &Host, target: Target) {
        let source = if slfg::live() {
            Generation::Streamline {
                shown: slfg::shown_per_frame(),
                asked: dlssfg::asked_count(),
                on: slfg::is_on(),
            }
        } else if xefg::presents() {
            Generation::Xe {
                shown: xefg::shown_each(),
                asked: xefg::requested_generated(),
                on: xefg::on(),
            }
        } else {
            match dlssfg::running() {
                Some(g) => Generation::Host(g, dlssfg::generated_each()),
                None => Generation::Off,
            }
        };
        let (fg, fg_factor, fg_name) = generation_status(source);
        let upscaler = match dlss::effective_upscaler() {
            DLSS => "DLSS",
            DLSS_RR => "DLSS RR",
            FSR => "FSR",
            XESS => "XeSS",
            _ => "",
        };
        let (vram_used_gb, vram_total_gb) = host
            .video_memory()
            .map_or((0.0, 0.0), |[allowance, consumed, ..]| {
                (bytes_to_gib(consumed), bytes_to_gib(allowance))
            });
        let header = hdr::hdr_active();
        let specs = if hud_specs_enabled() {
            let (gpu_name, driver) = detected_gpu_specs().unwrap_or_else(|| host.adapter_specs());
            format_specs_strip(
                &gpu_name,
                driver.as_deref(),
                env!("CARGO_PKG_VERSION"),
                target.width,
                target.height,
                upscaler,
                fg,
                fg_factor,
                fg_name,
            )
        } else {
            Line::new()
        };
        let hud_corner = match panels::corner() {
            Corner::TopLeft => HudCorner::TopLeft,
            Corner::TopRight => HudCorner::TopRight,
            Corner::TopCenter => HudCorner::TopCenter,
            Corner::BottomLeft => HudCorner::BottomLeft,
            Corner::BottomRight => HudCorner::BottomRight,
        };
        self.shell.set_perf_status(PerfStatus {
            fg,
            fg_factor,
            fg_name,
            upscaler,
            rt: bvh::hooked(),
            hdr: header,
            reflex_cap_fps: pacing::last_reflex_cap_fps(),
            vram_used_gb,
            vram_total_gb,
            ram_used_gb: process_ram_gb(),
            specs,
            hud_corner,
        });
        let base = self.host.current_display_info();
        self.shell.set_display_info(DisplayInfo {
            width: target.width,
            height: target.height,
            hdr: header,
            ..base
        });
    }

    fn release(&mut self, amount: f64) {
        self.shell.close(amount);
        let replays = self.shell.release_input();
        if !replays.is_empty() {
            self.queued = replays;
        }
    }

    fn fail(&mut self, host: &Host, fault: &Fault) {
        static ONCE: AtomicBool = AtomicBool::new(false);
        if !ONCE.swap(true, Relaxed) {
            tracing::warn!(%fault, "in-game overlay: falling back to the previous menu");
        }
        FAILED.store(true, Relaxed);
        self.release(now());
        self.in_flight = false;
        let _ = self.retire_draw(host);
    }
}

static DETECTED_GPU_SPECS: OnceLock<(String, Option<String>)> = OnceLock::new();

/// Records the detected GPU adapter name and driver version (e.g. from `advisor.rs`)
/// for the optional 1-line F9 Hardware/Build Specs Strip (`VELO_HUD_SPECS=1`).
pub fn set_detected_gpu_specs(name: String, driver: Option<String>) {
    if !name.trim().is_empty() {
        let _ = DETECTED_GPU_SPECS.set((name, driver));
    }
}

fn detected_gpu_specs() -> Option<(String, Option<String>)> {
    DETECTED_GPU_SPECS.get().cloned()
}

pub fn hud_specs_enabled() -> bool {
    env::var("VELO_HUD_SPECS").ok().is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub fn format_specs_strip(
    gpu: &str,
    driver: Option<&str>,
    build: &str,
    width: u32,
    height: u32,
    upscaler: &str,
    fg_health: FgHealth,
    fg_factor: u8,
    fg_name: &str,
) -> Line<128> {
    use core::fmt::Write;
    let mut text_line = Line::new();
    let gpu = gpu.trim();
    if !gpu.is_empty() {
        let _ = write!(text_line, "{gpu}");
    } else {
        let _ = write!(text_line, "GPU");
    }
    if let Some(drv) = driver.filter(|this_driver| !this_driver.trim().is_empty()) {
        let _ = write!(text_line, " | drv {drv}");
    }
    if !build.trim().is_empty() {
        let _ = write!(text_line, " | v{build}");
    }
    let _ = write!(text_line, " | {width}x{height}");
    let up = if upscaler.is_empty() {
        "Native"
    } else {
        upscaler
    };
    if fg_health == FgHealth::Active && fg_factor > 1 {
        let name = if fg_name.is_empty() { "FG" } else { fg_name };
        let _ = write!(text_line, " | {up} + {name} {fg_factor}x");
    } else {
        let _ = write!(text_line, " | {up}");
    }
    text_line
}

#[cfg(test)]
pub(crate) mod tests;
