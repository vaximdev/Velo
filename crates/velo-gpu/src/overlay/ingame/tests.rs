use crate::host;
use crate::queues::GRAPHICS;
use std::env;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};
use velo_ingame_ui::showcase;

use velo_ingame_ui::input::{InputKind, Key, PadButton, PadFamily};
use velo_ingame_ui::settings::value;
use velo_ingame_ui::showcase::RecordingHost;
use velo_ingame_ui::{
    GamePauseState, InputEvent, OverlayShell, PrewarmLook, PrewarmReport, SettingId, Settings,
};
use velo_ui::primitives::{FramePacket, OutputSpec};
use velo_ui::raster::{Image, render};
use velo_ui::shade::UiParams;
use velo_ui::text::{ATLAS_SIZE, TextSystem};
use velo_ui_d3d12::device::{DeviceOwnership, Gpu};
use velo_ui_d3d12::probe::{Offscreen, OffscreenFormat};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{
    BackBuffer, NO, PREWARM_MISSES_BEFORE_FALLBACK, Queue, Sent, TICK_ACTIVE, UNKNOWN, WANTED, YES,
    bench_mode, boot_settings, chord_enabled, draws_prewarm, end_prewarm, finish, frame_presented,
    hint_disabled, install, is_open, lock, note_screen, on_loading_screen, prewarm_drawable,
    prewarm_flags, prewarm_from, prewarm_presented, record, report_prewarm, route, set_pause, tick,
    update_back_buffer, usable,
};
use crate::host::Host;

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const CHILD: &str = "VELO_TEST_INGAME_CHILD";

fn vars(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn loud_saved() -> Settings {
    Settings::defaults()
        .with(SettingId::BootHint, value::ON)
        .with(SettingId::PerfHud, value::HUD_EXPANDED)
}

fn quiet_saved() -> Settings {
    Settings::defaults()
        .with(SettingId::BootHint, value::OFF)
        .with(SettingId::PerfHud, value::HUD_OFF)
}

#[test]
fn bench_mode_is_set_by_bench_runs_only_and_the_hint_switch_only_hides_the_hint() {
    for bench in [
        vars(&[("VELO_BENCH_PROFILE", "default_profile")]),
        vars(&[("PATH", "/bin"), ("VELO_BENCH_EVENT_PATH", "x.jsonl")]),
        vars(&[("VELO_INPUT_SCRIPT", "walk.json")]),
    ] {
        assert!(bench_mode(bench.clone()), "{bench:?}");
    }
    for play in [
        vars(&[]),
        vars(&[("VELO_OVERLAY_HINT", "0")]),
        vars(&[("VELO_OVERLAY_HINT", "1")]),
        vars(&[("VELO_INPUT_SCRIPT_ANCHOR", "a"), ("VELO_UPSCALER", "dlss")]),
        vars(&[("VELO_BENCHMARK", "1")]),
        vars(&[("VELO_SETTINGS_INBOX", r"C:\velo\inbox.txt")]),
        vars(&[("VELO_QA_REMOTE", "1")]),
        vars(&[("VELO_BENCH_ROUTE", "route.txt")]),
        vars(&[("VELO_QA_REMOTE", "1"), ("VELO_BENCH_ROUTE", "route.txt")]),
        vars(&[
            ("VELO_SETTINGS_INBOX", r"C:\velo\inbox.txt"),
            ("VELO_QA_REMOTE", "1"),
            ("VELO_BENCH_ROUTE", "route.txt"),
        ]),
        vars(&[("VELO_ENFORCE_PIPELINE", "1")]),
        vars(&[
            ("VELO_MV_FLICKER", "1"),
            ("VELO_MV_FLICKER_LOG", r"C:\velo\mv_flicker.jsonl"),
            ("VELO_MV_FLICKER_THRESH", "0.08"),
            ("VELO_MV_FLICKER_MIN_PX", "16"),
        ]),
    ] {
        assert!(!bench_mode(play.clone()), "{play:?}");
    }
    assert!(hint_disabled(vars(&[("VELO_OVERLAY_HINT", " 0 ")])));
    for keep in [
        vars(&[]),
        vars(&[("VELO_OVERLAY_HINT", "1")]),
        vars(&[("VELO_BENCH_PROFILE", "x")]),
    ] {
        assert!(!hint_disabled(keep.clone()), "{keep:?}");
    }
}

#[test]
fn only_supported_color_targets_are_drawable() {
    assert_eq!(
        super::target_format(DXGI_FORMAT_R10G10B10A2_UNORM),
        Some(DXGI_FORMAT_R10G10B10A2_UNORM)
    );
    assert!(super::target_format(DXGI_FORMAT_UNKNOWN).is_none());
    assert!(Queue::Graphics.matches(&None));
}

fn first_frame_mask(stored: Settings, bench: bool) -> (bool, u32) {
    let mut host = RecordingHost::default();
    let mut shell = OverlayShell::new(boot_settings(stored, bench), showcase::display_4k(), 0.0);
    shell.set_pause_state(GamePauseState::Loading, 0.0);
    shell.set_pause_state(GamePauseState::Playing, 0.5);
    let _ = shell.tick(0.6, &mut host);
    let mut packet = FramePacket::with_capacity();
    let mut contents = TextSystem::new();
    let bit_mask = shell
        .build(
            &mut packet,
            &mut contents,
            OutputSpec::new(1920, 1080, 1),
            1,
        )
        .expect("build");
    (shell.is_idle(), bit_mask)
}

#[test]
fn a_bench_run_boots_with_nothing_to_draw_even_when_the_saved_hint_and_hud_are_on() {
    assert_eq!(first_frame_mask(loud_saved(), true), (true, 0));
    let (idle, bit_mask) = first_frame_mask(loud_saved(), false);
    assert!(
        !idle && bit_mask != 0,
        "the same saved settings draw outside a bench run"
    );
}

fn run_in_child(test: &str) -> bool {
    if env::var(CHILD).as_deref() == Ok(test) {
        return false;
    }
    let name = format!("overlay::ingame::tests::{test}");
    let status = Command::new(env::current_exe().expect("test executable"))
        .args(["--exact", &name, "--test-threads=1", "--nocapture"])
        .env(CHILD, test)
        .status()
        .expect("ingame test child");
    assert!(status.success(), "ingame test child: {test}: {status}");
    true
}

#[test]
fn generation_uses_reported_frames_and_never_invents_an_active_single_frame() {
    use super::{Generation::*, Generator, generation_status as status};
    use velo_ingame_ui::FgHealth;
    let off = (FgHealth::Off, 1, "");
    assert_eq!(status(Off), off);
    assert_eq!(
        status(Streamline {
            shown: 3,
            asked: 5,
            on: true
        }),
        (FgHealth::Active, 3, "Streamline")
    );
    assert_eq!(
        status(Streamline {
            shown: 1,
            asked: 2,
            on: true
        }),
        (FgHealth::Fallback, 1, "Streamline")
    );
    assert_eq!(
        status(Streamline {
            shown: 1,
            asked: 9,
            on: false
        }),
        (FgHealth::Paused, 6, "Streamline")
    );
    assert_eq!(
        status(Streamline {
            shown: 1,
            asked: 0,
            on: false
        }),
        off
    );
    assert_eq!(
        status(Xe {
            shown: 3,
            asked: 2,
            on: true
        }),
        (FgHealth::Active, 3, "XeSS")
    );
    assert_eq!(
        status(Xe {
            shown: 0,
            asked: 1,
            on: true
        }),
        (FgHealth::Paused, 2, "XeSS")
    );
    assert_eq!(
        status(Xe {
            shown: 0,
            asked: 3,
            on: true
        }),
        (FgHealth::Paused, 4, "XeSS")
    );
    assert_eq!(
        status(Xe {
            shown: 0,
            asked: 0,
            on: true
        }),
        off
    );
    assert_eq!(
        status(Xe {
            shown: 0,
            asked: 1,
            on: false
        }),
        off
    );
    for item in [
        Generator::Dlss,
        Generator::Fsr,
        Generator::Mvfg,
        Generator::Ditto,
    ] {
        assert_eq!(status(Host(item, 0)), off);
        assert_eq!(
            status(Host(item, 2)),
            (
                FgHealth::Active,
                3,
                if item == Generator::Dlss {
                    "NGX"
                } else {
                    item.name()
                }
            )
        );
        assert_eq!(status(Host(item, u32::MAX)).1, 255);
    }
}

#[test]
fn loading_and_warmup_stalls_leave_output_pacing_clean() {
    if run_in_child("loading_and_warmup_stalls_leave_output_pacing_clean") {
        return;
    }
    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        false
    ));
    use velo_core::flight;
    flight::on_present_end(flight::qpc_now(), 0, 0, 0, 0);
    thread::sleep(Duration::from_millis(2));
    flight::note_present_call();
    flight::on_present_end(flight::qpc_now(), 0, 0, 0, 0);
    assert!(flight::last_cpu_ms() > 0.0);
    let mut current_state = lock();
    let this_state = current_state.as_mut().unwrap();
    for pause in [GamePauseState::Playing, GamePauseState::Frontend] {
        this_state.set_pause(GamePauseState::Loading, 0.0);
        let head = this_state.drained;
        frame_presented();
        frame_presented();
        assert_eq!(super::PRESENT.head.load(super::Acquire), head);
        this_state.set_pause(pause, 1.0);
        assert!(this_state.shell.telemetry().is_empty());
        super::sample_present(1_000_000_000, 1);
        super::sample_present(1_330_000_000, 1);
        this_state.drain(1.4);
        this_state.drain(3.0);
        for index in 0..=60 {
            super::sample_present(3_100_000_000 + index * 43_700_000, 3);
        }
        this_state.drain(6.0);
        let statistics = this_state.shell.telemetry().stats();
        assert_eq!(statistics.samples, 60);
        assert_eq!(statistics.cpu_ms, flight::last_cpu_ms());
        assert_eq!(statistics.gpu_ms, None);
        assert!((statistics.frame_ms - 14.6).abs() < 0.05);
        assert!((statistics.fps - 68.6).abs() < 0.1);
        assert_eq!(statistics.jitter_ms, 0.0);
        assert_eq!(statistics.low1_fps, statistics.fps);
    }
}

#[test]
fn f9_edges_and_classic_pin_are_independent_of_f10_and_disabled_in_bench() {
    if run_in_child("f9_edges_and_classic_pin_are_independent_of_f10_and_disabled_in_bench") {
        return;
    }
    use crate::overlay::perf::{Size, key, size};
    let chosen_mode = || {
        lock()
            .as_ref()
            .unwrap()
            .shell
            .settings()
            .get(SettingId::PerfHud)
    };
    let tap = |shift| {
        key(true, shift);
        key(true, false);
        key(false, false);
    };
    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        false
    ));
    update_back_buffer(DXGI_FORMAT_R8G8B8A8_UNORM);
    for value in [value::HUD_COMPACT, value::HUD_EXPANDED, value::HUD_OFF] {
        super::set_hud_mode(value as u8);
        tick();
        assert_eq!(chosen_mode(), value);
    }
    for (pause, expected) in [
        (GamePauseState::Loading, value::HUD_COMPACT),
        (GamePauseState::Frontend, value::HUD_EXPANDED),
        (GamePauseState::Playing, value::HUD_OFF),
    ] {
        set_pause(pause);
        tap(false);
        assert_eq!(chosen_mode(), expected);
        tap(true);
        assert_eq!(size(), Size::Medium);
        assert!(!crate::overlay::perf::ingame_owns_corner());
        assert!(usable());
        let hud_vis = lock().as_ref().unwrap().shell.view().hud_vis;
        assert!(hud_vis.abs() < 1e-4, "the HUD has faded out: {hud_vis}");
        tap(true);
        assert_eq!(size(), Size::Off);
        assert!(crate::overlay::perf::ingame_owns_corner());
        assert_eq!(chosen_mode(), expected);
    }
    assert!(install(
        Box::new(RecordingHost::default()),
        loud_saved(),
        true
    ));
    tap(false);
    tap(true);
    assert_eq!((size(), chosen_mode()), (Size::Off, value::HUD_OFF));
}

#[test]
fn an_idle_tick_skips_the_lock_and_a_deferred_select_wakes_it() {
    if run_in_child("an_idle_tick_skips_the_lock_and_a_deferred_select_wakes_it") {
        return;
    }
    use std::sync::atomic::Ordering::Acquire;

    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        false
    ));
    update_back_buffer(DXGI_FORMAT_R8G8B8A8_UNORM);
    set_pause(GamePauseState::Playing);
    assert!(!TICK_ACTIVE.load(Acquire));
    {
        let _guard = lock();
        let (sender, receiver) = std::sync::mpsc::channel();
        thread::spawn(move || sender.send(tick()).unwrap());
        assert!(
            receiver
                .recv_timeout(Duration::from_secs(2))
                .expect("tick must not acquire STATE")
                .is_empty()
        );
    }

    // Zero-lag Start passes straight through without deferring or waking tick.
    let start_press = InputEvent {
        t: super::now() - 2.0,
        kind: InputKind::Pad {
            button: PadButton::Start,
            down: true,
            family: PadFamily::Xbox,
        },
    };
    assert_eq!(
        route(start_press).unwrap().verdict,
        velo_ingame_ui::Verdict::Pass
    );
    assert!(!TICK_ACTIVE.load(Acquire));
    let _ = route(InputEvent {
        t: super::now() - 1.5,
        kind: InputKind::Pad {
            button: PadButton::Start,
            down: false,
            family: PadFamily::Xbox,
        },
    });

    // Solo Select defers for the 80 ms chord window and wakes tick until replayed.
    let press = InputEvent {
        t: super::now() - 1.0,
        kind: InputKind::Pad {
            button: PadButton::Select,
            down: true,
            family: PadFamily::Xbox,
        },
    };
    assert_eq!(
        route(press).unwrap().verdict,
        velo_ingame_ui::Verdict::Defer
    );
    assert!(!WANTED.load(Acquire));
    assert!(TICK_ACTIVE.load(Acquire));
    assert_eq!(tick().as_slice()[0].button, PadButton::Select);
    assert!(!TICK_ACTIVE.load(Acquire));

    let release = InputEvent {
        t: super::now(),
        kind: InputKind::Pad {
            button: PadButton::Select,
            down: false,
            family: PadFamily::Xbox,
        },
    };
    let _ = route(release);
    let _ = route(press);
    super::release_input();
    assert!(
        TICK_ACTIVE.load(Acquire),
        "release queues a replay while the sheet is closed"
    );
    assert_eq!(tick().as_slice()[0].button, PadButton::Select);
    assert!(!TICK_ACTIVE.load(Acquire));
}

fn flip_pad_chord() {
    let home = SettingId::PadChord.spec().home;
    let shell = || {
        lock()
            .as_ref()
            .map(|item| (item.shell.tab(), item.shell.focused()))
            .expect("installed")
    };
    for _ in 0..8 {
        if shell().0 == home {
            break;
        }
        press(Key::Tab);
    }
    for _ in 0..24 {
        if shell().1 == Some(SettingId::PadChord) {
            break;
        }
        press(Key::Down);
    }
    assert_eq!(
        shell(),
        (home, Some(SettingId::PadChord)),
        "the chord row is reachable from the keyboard"
    );
    press(Key::Enter);
}

#[test]
fn the_pad_chord_is_on_by_default_follows_the_controls_toggle_live_and_never_runs_in_bench() {
    if run_in_child(
        "the_pad_chord_is_on_by_default_follows_the_controls_toggle_live_and_never_runs_in_bench",
    ) {
        return;
    }
    assert!(!chord_enabled(), "no chord before the overlay is installed");
    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        false
    ));
    update_back_buffer(DXGI_FORMAT_R8G8B8A8_UNORM);
    set_pause(GamePauseState::Playing);
    assert!(
        chord_enabled(),
        "the quick panel chord is enabled by default"
    );

    press(Key::F10);
    assert!(is_open());
    flip_pad_chord();
    assert!(!chord_enabled(), "the opt-out takes effect at once");
    flip_pad_chord();
    assert!(chord_enabled(), "turning it back on takes effect at once");
    press(Key::Escape);
    assert!(!is_open());
    assert!(chord_enabled());

    let saved_on = quiet_saved().with(SettingId::PadChord, value::ON);
    assert!(install(Box::new(RecordingHost::default()), saved_on, false));
    assert!(chord_enabled(), "a saved on enables the chord at boot");
    assert!(install(Box::new(RecordingHost::default()), saved_on, true));
    assert!(
        !chord_enabled(),
        "a bench run never holds back Start, whatever is saved"
    );
}

struct Rig {
    host: &'static Host,
    gpu: Gpu,
    target: Offscreen,
    backdrop: Image,
}

impl Rig {
    fn new(host: &'static Host) -> Self {
        let queue = host.with_queue(GRAPHICS, |q| q.clone());
        let mut gpu = Gpu::from_queue(&host.device, &queue, DeviceOwnership::SharedEngine)
            .expect("probe gpu");
        let mut target =
            Offscreen::new(&gpu, WIDTH, HEIGHT, OffscreenFormat::Srgb8).expect("offscreen");
        let rgba = (0..WIDTH * HEIGHT)
            .flat_map(|index| {
                [
                    (index % 251) as u8,
                    (index % 241) as u8,
                    (index % 239) as u8,
                    255,
                ]
            })
            .collect();
        let backdrop = Image {
            width: WIDTH,
            height: HEIGHT,
            rgba,
        };
        target
            .set_backdrop(&mut gpu, &backdrop, 0)
            .expect("backdrop");
        Self {
            host,
            gpu,
            target,
            backdrop,
        }
    }

    fn present(&mut self) -> (bool, Image) {
        self.present_in(D3D12_RESOURCE_STATE_COPY_DEST, true, Sent::Submitted)
    }

    fn present_in(
        &mut self,
        current_state: D3D12_RESOURCE_STATES,
        admitted: bool,
        dispatched: Sent,
    ) -> (bool, Image) {
        let list = self.host.new_list().expect("Host::new_list");
        let back = self.target.keep_alive().0;
        self.target.restore(&list.list, D3D12_RESOURCE_STATE_COMMON);
        let destination = |states: D3D12_RESOURCE_STATES, destination: D3D12_RESOURCE_STATES| {
            if states != destination {
                unsafe {
                    list.list
                        .ResourceBarrier(&[host::transition(&back, states, destination)])
                };
            }
        };
        destination(D3D12_RESOURCE_STATE_COMMON, current_state);
        let format = if admitted {
            DXGI_FORMAT_R8G8B8A8_UNORM
        } else {
            DXGI_FORMAT_UNKNOWN
        };
        let buffer = BackBuffer {
            resource: &back,
            hdr: false,
            format,
            width: WIDTH,
            height: HEIGHT,
            state: current_state,
        };
        update_back_buffer(buffer.format);
        let waiting = record(self.host, &list.list, buffer, Queue::Graphics);
        destination(current_state, D3D12_RESOURCE_STATE_COMMON);
        list.close();
        self.host.execute(&[&list]);
        let drew = waiting.is_some();
        finish(self.host, waiting, dispatched);
        let displayed = self
            .target
            .read(&mut self.gpu, D3D12_RESOURCE_STATE_COMMON)
            .expect("read back");
        (drew, displayed)
    }

    fn changed(&self, displayed: &Image) -> usize {
        displayed
            .rgba
            .chunks_exact(4)
            .zip(self.backdrop.rgba.chunks_exact(4))
            .filter(|(chunk, this_chunk)| chunk != this_chunk)
            .count()
    }

    fn glyphs_drawn(&self, displayed: &Image) -> (usize, usize) {
        self.drawn_against(displayed, &vec![0u8; (ATLAS_SIZE * ATLAS_SIZE) as usize])
    }

    fn drawn_against(&self, displayed: &Image, other_atlas: &[u8]) -> (usize, usize) {
        let current_state = lock();
        let this_state = current_state.as_ref().expect("installed");
        let packet = this_state
            .packet
            .as_ref()
            .expect("a drawn frame has a packet");
        let contents = this_state.text.as_ref().expect("a drawn frame has text");
        let uploaded = this_state
            .draw
            .as_ref()
            .and_then(|this_draw| this_draw.atlas);
        assert_eq!(
            uploaded,
            Some(contents.atlas().revision()),
            "the drawn atlas revision is the one on the GPU"
        );
        let with = render(
            packet,
            &self.backdrop,
            contents.atlas().pixels(),
            ATLAS_SIZE,
            UiParams::default(),
        );
        let without = render(
            packet,
            &self.backdrop,
            other_atlas,
            ATLAS_SIZE,
            UiParams::default(),
        );
        let far = |raw_bytes: &[u8], this_bytes: &[u8]| {
            (0..3)
                .map(|index| raw_bytes[index].abs_diff(this_bytes[index]) as u32)
                .sum::<u32>()
        };
        let mut ink = 0;
        let mut matched = 0;
        for ((chunk, w), this_chunk) in displayed
            .rgba
            .chunks_exact(4)
            .zip(with.rgba.chunks_exact(4))
            .zip(without.rgba.chunks_exact(4))
        {
            if far(w, this_chunk) <= 3 * 64 {
                continue;
            }
            ink += 1;
            if far(chunk, w) < far(chunk, this_chunk) {
                matched += 1;
            }
        }
        (ink, matched)
    }

    fn assert_glyphs(&self, displayed: &Image, step: &str) {
        let (ink, matched) = self.glyphs_drawn(displayed);
        assert!(
            ink > 2000,
            "{step}: only {ink} glyph pixels in the reference"
        );
        assert!(
            matched * 100 >= ink * 95,
            "{step}: {matched} of {ink} glyph pixels drawn"
        );
    }

    fn assert_new_glyphs(&self, displayed: &Image, earlier: &[u8], step: &str) {
        let (ink, matched) = self.drawn_against(displayed, earlier);
        assert!(
            ink >= 20,
            "{step}: only {ink} pixels use glyphs added since the last frame"
        );
        assert!(
            matched * 100 >= ink * 95,
            "{step}: {matched} of {ink} new glyph pixels drawn"
        );
    }
}

fn atlas_revision() -> u64 {
    lock()
        .as_ref()
        .and_then(|value| value.text.as_ref())
        .map_or(0, |value| value.atlas().revision())
}

fn atlas_pixels() -> Vec<u8> {
    lock()
        .as_ref()
        .and_then(|value| value.text.as_ref())
        .map(|item| item.atlas().pixels().to_vec())
        .expect("a drawn frame has text")
}

fn feed_frames(number: usize, gap: Duration) {
    for _ in 0..number {
        frame_presented();
        thread::sleep(gap);
    }
}

fn open_settled(rig: &mut Rig) {
    let (drew, _) = rig.present();
    assert!(!drew);
    press(Key::F10);
    assert!(is_open());
    thread::sleep(Duration::from_millis(700));
}

#[test]
fn glyphs_reach_the_screen_on_first_open_after_new_digits_and_on_another_tab() {
    if run_in_child("glyphs_reach_the_screen_on_first_open_after_new_digits_and_on_another_tab") {
        return;
    }
    let Some(host) = host::host() else {
        panic!("no D3D12 device: the glyph proof needs one");
    };
    let mut rig = Rig::new(host);
    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        false
    ));
    set_pause(GamePauseState::Playing);
    let _ = tick();
    open_settled(&mut rig);

    let (drew, displayed) = rig.present();
    assert!(drew);
    rig.assert_glyphs(&displayed, "first open");
    let first = atlas_revision();
    let earlier = atlas_pixels();

    press(Key::F9);
    press(Key::F9);
    feed_frames(40, Duration::from_millis(7));
    thread::sleep(Duration::from_millis(500));
    let (drew, displayed) = rig.present();
    assert!(drew);
    rig.assert_glyphs(&displayed, "new digits");
    let digits = atlas_revision();
    assert!(
        digits > first,
        "the expanded HUD's large frame rate digits were never drawn before"
    );
    rig.assert_new_glyphs(&displayed, &earlier, "new digits");
    let earlier = atlas_pixels();

    press(Key::Tab);
    press(Key::Tab);
    thread::sleep(Duration::from_millis(500));
    let (drew, displayed) = rig.present();
    assert!(drew);
    assert!(
        atlas_revision() > digits,
        "the new tab adds glyphs the first one never drew"
    );
    rig.assert_glyphs(&displayed, "tab switch");
    rig.assert_new_glyphs(&displayed, &earlier, "tab switch");
}

#[test]
fn the_overlay_hands_the_buffer_back_in_the_state_it_found_it_in() {
    if run_in_child("the_overlay_hands_the_buffer_back_in_the_state_it_found_it_in") {
        return;
    }
    let Some(host) = host::host() else {
        panic!("no D3D12 device: the barrier proof needs one");
    };
    let mut rig = Rig::new(host);
    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        false
    ));
    set_pause(GamePauseState::Playing);
    let _ = tick();
    open_settled(&mut rig);
    for current_state in [
        D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_STATE_PRESENT,
    ] {
        let (drew, displayed) = rig.present_in(current_state, true, Sent::Submitted);
        assert!(drew, "{current_state:?}");
        rig.assert_glyphs(&displayed, &format!("{current_state:?}"));
    }
}

#[test]
fn unfenced_frames_never_wedge_the_overlay() {
    if run_in_child("unfenced_frames_never_wedge_the_overlay") {
        return;
    }
    let Some(host) = host::host() else {
        panic!("no D3D12 device: the ring proof needs one");
    };
    let mut rig = Rig::new(host);
    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        false
    ));
    set_pause(GamePauseState::Playing);
    let _ = tick();
    open_settled(&mut rig);
    for index in 0..6 {
        feed_frames(3, Duration::from_millis(5));
        let (drew, shown) = rig.present_in(D3D12_RESOURCE_STATE_COPY_DEST, true, Sent::Unfenced);
        assert!(drew, "unfenced frame {index} was not recorded");
        assert!(
            rig.changed(&shown) > 1000,
            "unfenced frame {index} drew nothing"
        );
        let shown_stamp = lock().as_ref().and_then(|value| value.displayed);
        assert!(
            shown_stamp.is_some(),
            "unfenced frame {index} was never marked on screen"
        );
    }
    assert!(usable());
    let (drew, shown) = rig.present();
    assert!(drew);
    rig.assert_glyphs(&shown, "after unfenced frames");
}

#[test]
fn losing_drawable_support_closes_the_sheet_and_gives_input_back() {
    if run_in_child("losing_drawable_support_closes_the_sheet_and_gives_input_back") {
        return;
    }
    let Some(host) = host::host() else {
        panic!("no D3D12 device: the support proof needs one");
    };
    let mut rig = Rig::new(host);
    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        false
    ));
    set_pause(GamePauseState::Playing);
    let _ = tick();
    assert!(
        !usable(),
        "nothing is known about the swap chain before the first frame"
    );
    assert!(
        route(key(Key::F10, true)).is_none(),
        "F10 goes to the previous menu until the overlay can draw"
    );
    open_settled(&mut rig);
    let retained = route(key(Key::Down, true)).expect("routed");
    assert_eq!(retained.verdict, velo_ingame_ui::Verdict::Consume);

    let (drew, displayed) = rig.present_in(D3D12_RESOURCE_STATE_COPY_DEST, false, Sent::Submitted);
    assert!(!drew);
    assert_eq!(rig.changed(&displayed), 0);
    assert!(
        !is_open(),
        "the sheet closed the moment it could not be drawn"
    );
    assert!(!usable());
    assert!(route(key(Key::Down, false)).is_none());

    let (drew, _) = rig.present();
    assert!(!drew || !is_open());
    assert!(usable());
    let released = route(key(Key::Down, false)).expect("routed");
    assert_eq!(
        released.verdict,
        velo_ingame_ui::Verdict::Pass,
        "the held key belongs to the game again"
    );
}

#[test]
fn bench_runs_leave_f10_to_the_game() {
    if run_in_child("bench_runs_leave_f10_to_the_game") {
        return;
    }
    let Some(host) = host::host() else {
        panic!("no D3D12 device: the bench proof needs one");
    };
    let mut rig = Rig::new(host);
    assert!(install(
        Box::new(RecordingHost::default()),
        loud_saved(),
        true
    ));
    set_pause(GamePauseState::Playing);
    let _ = tick();
    let (drew, displayed) = rig.present();
    assert!(!drew);
    assert_eq!(rig.changed(&displayed), 0);
    assert!(!usable());
    assert!(route(key(Key::F10, true)).is_none());
    assert!(
        lock()
            .as_ref()
            .is_some_and(|value| value.text.is_none() && value.packet.is_none()),
        "a bench run allocates no text or packet"
    );
}

#[test]
fn frontend_hud_and_sheet_survive_staging_and_direct_queue_changes() {
    if run_in_child("frontend_hud_and_sheet_survive_staging_and_direct_queue_changes") {
        return;
    }
    use crate::present_queue::{DrainOutcome, create};
    use velo_ui_d3d12::renderer::OneShot;
    let host = host::host().expect("device");
    let pq = create(&host.device, 8 << 30, true, false).expect("dedicated queue");
    let graphics = host.with_queue(GRAPHICS, |q| q.clone());
    assert_ne!(graphics, *pq.queue());
    assert_eq!(
        unsafe { pq.queue().GetDesc().Type },
        D3D12_COMMAND_LIST_TYPE_DIRECT
    );
    let stored = quiet_saved().with(SettingId::PerfCorner, value::CORNER_TOP_RIGHT);
    assert!(install(Box::new(RecordingHost::default()), stored, false));
    set_pause(GamePauseState::Frontend);
    crate::hdr::set_paper_white(203.0);
    let remainder = D3D12_RESOURCE_STATE_PRESENT;
    let mut reader =
        Gpu::from_queue(&host.device, &graphics, DeviceOwnership::SharedEngine).unwrap();
    for (format, offscreen, header) in [
        (DXGI_FORMAT_R8G8B8A8_UNORM, OffscreenFormat::Srgb8, false),
        (
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            OffscreenFormat::Fp16 { scale: 1.0 },
            false,
        ),
        (DXGI_FORMAT_R10G10B10A2_UNORM, OffscreenFormat::Rgb10, true),
        (DXGI_FORMAT_R10G10B10A2_UNORM, OffscreenFormat::Rgb10, false),
    ] {
        update_back_buffer(format);
        assert!(usable());
        let name = match format {
            DXGI_FORMAT_R8G8B8A8_UNORM => "DLSS",
            DXGI_FORMAT_R16G16B16A16_FLOAT => "Skodar",
            _ => "XeSS",
        };
        let mut target = Offscreen::new(&reader, WIDTH, HEIGHT, offscreen).unwrap();
        let black = Image {
            width: WIDTH,
            height: HEIGHT,
            rgba: [0, 0, 0, 255].repeat((WIDTH * HEIGHT) as usize),
        };
        target.set_backdrop(&mut reader, &black, 0).unwrap();
        let back = target.keep_alive().0;
        let staging = pq.staging(&host.device, &back).unwrap();
        let mut show = |direct: bool| {
            let (queue, resource) = if direct {
                (Queue::Present(&pq), &back)
            } else {
                assert!(pq.before_copy(&graphics));
                (Queue::Graphics, &staging)
            };
            let shot = OneShot::new(&host.device).unwrap();
            target.restore(&shot.list, remainder);
            if !direct {
                unsafe {
                    shot.list.ResourceBarrier(&[
                        host::transition(&back, remainder, D3D12_RESOURCE_STATE_COPY_SOURCE),
                        host::transition(&staging, remainder, D3D12_RESOURCE_STATE_COPY_DEST),
                    ]);
                    shot.list.CopyResource(&staging, &back);
                    shot.list.ResourceBarrier(&[
                        host::transition(&back, D3D12_RESOURCE_STATE_COPY_SOURCE, remainder),
                        host::transition(&staging, D3D12_RESOURCE_STATE_COPY_DEST, remainder),
                    ]);
                }
            }
            let tracked = BackBuffer {
                resource,
                hdr: header,
                format,
                width: WIDTH,
                height: HEIGHT,
                state: remainder,
            };
            {
                let mut current_state = lock();
                let this_state = current_state.as_mut().unwrap();
                this_state.status_at = super::now();
                this_state.shell.set_perf_status(super::PerfStatus {
                    fg: super::FgHealth::Active,
                    fg_name: name,
                    fg_factor: 3,
                    ..Default::default()
                });
            }
            let waiting = record(host, &shot.list, tracked, queue).expect("overlay recorded");
            unsafe { shot.list.Close().unwrap() };
            queue.with(host, |q| unsafe {
                use windows::core::Interface;
                q.ExecuteCommandLists(&[Some(shot.list.cast().unwrap())]);
            });
            finish(host, Some(waiting), Sent::Submitted);
            {
                let lock_guard = lock();
                let draw = lock_guard.as_ref().unwrap().draw.as_ref().unwrap();
                assert!(queue.matches(&draw.present));
                assert_eq!(&draw.gpu.queue, if direct { pq.queue() } else { &graphics });
                assert_eq!(draw.mode, super::output_mode(draw.rtv, header));
                draw.gpu.wait(draw.renderer.frame().last_fence()).unwrap();
            }
            if !direct {
                let turn = pq.present();
                assert!(turn.copy_to_back(&host.device, &graphics, &back, &staging));
                turn.presented();
            }
            assert_eq!(pq.idle(), DrainOutcome::Drained);
            let picture = target.read(&mut reader, remainder).unwrap();
            let lit = picture
                .rgba
                .chunks_exact(4)
                .filter(|chunk| chunk[..3] != [0; 3])
                .count();
            eprintln!(
                "{} format={} hdr={header} direct={direct} sheet={} fg={name} lit={lit}",
                reader.adapter,
                format.0,
                is_open()
            );
            assert!(lit > 100);
            if !is_open() {
                let corner = picture
                    .rgba
                    .chunks_exact(4)
                    .enumerate()
                    .filter(|(index, chunk)| {
                        *index % (WIDTH as usize) >= WIDTH as usize / 2
                            && *index / (WIDTH as usize) < HEIGHT as usize / 4
                            && chunk[..3] != [0; 3]
                    })
                    .count();
                assert_eq!(
                    corner, lit,
                    "HUD pixels must be in the top right corner the fixture picks"
                );
            }
            lit
        };
        press(Key::F9);
        thread::sleep(Duration::from_millis(350));
        let hud = show(false);
        show(true);
        for down in [true, false] {
            for button in [PadButton::Start, PadButton::Select] {
                route(InputEvent {
                    t: super::now(),
                    kind: InputKind::Pad {
                        button,
                        down,
                        family: PadFamily::Xbox,
                    },
                })
                .unwrap();
            }
        }
        assert!(is_open());
        thread::sleep(Duration::from_millis(450));
        assert!(show(true) > hud);
        assert!(show(false) > hud);
        if offscreen == OffscreenFormat::Rgb10 {
            // Exercise the live renderer's output selection with a known
            // half-white sample over black, independent of font coverage.
            use velo_ui::primitives::{Rect, SLOT_CORNER};
            use velo_ui::resolve::{OutputMode, resolve_pixel};
            use velo_ui::theme::Rgba;
            use velo_ui::views::Painter;
            use velo_ui_d3d12::upload::{f16_to_f32, f32_to_f16};
            let mut lock_guard = lock();
            let overlay = lock_guard.as_mut().unwrap();
            let this_draw = overlay.draw.as_mut().unwrap();
            let contents = overlay.text.as_mut().unwrap();
            let mut sample = FramePacket::with_capacity();
            overlay.revision += 1;
            sample.reset(this_draw.renderer.spec(), overlay.revision);
            let mut painter = Painter::new(&mut sample, contents);
            painter.begin_slot(SLOT_CORNER);
            painter.rect(
                Rect::new(0.0, 0.0, 128.0, 128.0),
                Rgba::hex(0xffffff).with_alpha(128),
                0.0,
            );
            sample.finish();
            sample.set_atlas_generation(contents.atlas().generation());
            this_draw.renderer.gate().publish(SLOT_CORNER);
            let shot = OneShot::new(&host.device).unwrap();
            target.restore(&shot.list, remainder);
            let external = target.target(remainder, false);
            let recorded = this_draw
                .renderer
                .record_into_target(
                    &this_draw.gpu,
                    &shot.list,
                    &sample,
                    &external,
                    this_draw.gpu.completed().unwrap(),
                )
                .unwrap();
            assert_eq!(recorded.draws, 1);
            unsafe { shot.list.Close().unwrap() };
            let fence = this_draw.gpu.execute(&shot.list).unwrap();
            this_draw.renderer.submitted(fence).unwrap();
            this_draw.gpu.wait(fence).unwrap();
            let data_word =
                target.read_rgb10(&mut reader, remainder).unwrap()[(WIDTH * 8 + 8) as usize];
            let actual = [0, 10, 20].map(|shift| (data_word >> shift) & 1023);
            let chosen_mode = if header {
                OutputMode::Pq {
                    paper_white_nits: 203.0,
                }
            } else {
                OutputMode::SdrUnorm
            };
            let alpha = f16_to_f32(f32_to_f16(128.0 / 255.0));
            let expected = resolve_pixel(chosen_mode, [alpha; 4], [0.0; 3])
                .map(|item| (item * 1023.0).round() as u32);
            eprintln!("live {chosen_mode:?} actual={actual:?} reference={expected:?}");
            assert_eq!(actual, expected);
        }
        press(Key::F10);
        assert!(!is_open());
        press(Key::F9);
        press(Key::F9);
        assert_eq!(
            lock()
                .as_ref()
                .unwrap()
                .shell
                .settings()
                .get(SettingId::PerfHud),
            value::HUD_OFF
        );
    }
    let debug = reader.debug_report();
    eprintln!("info_queue={} {debug:?}", reader.info.is_some());
    assert_eq!(debug.errors, 0);
    unsafe { host.device.GetDeviceRemovedReason().unwrap() };
}

fn key(lookup_key: Key, down: bool) -> InputEvent {
    InputEvent {
        t: super::now(),
        kind: InputKind::Key {
            key: lookup_key,
            down,
        },
    }
}

fn press(this_key: Key) {
    route(key(this_key, true)).expect("overlay routes keys");
    route(key(this_key, false)).expect("overlay routes keys");
}

#[test]
fn prewarm_progress_survives_the_trip_through_the_atomics() {
    for summary in [
        PrewarmReport::IDLE,
        PrewarmReport::active(58_565, 60_620, false, PrewarmLook::Boot),
        PrewarmReport::active(25_460, 60_620, true, PrewarmLook::Boot),
        PrewarmReport::active(0, 0, false, PrewarmLook::Boot),
        PrewarmReport::active(812, 4_096, true, PrewarmLook::Banner),
    ] {
        let back = prewarm_from(summary.made, summary.of, prewarm_flags(summary));
        assert_eq!(back.look, summary.look);
        if summary.look.is_some() {
            assert_eq!(back, summary);
        }
    }
}

#[test]
fn the_overlay_draws_prewarm_only_when_it_can_and_falls_back_after_repeated_misses() {
    assert!(prewarm_drawable(true, false, false, YES, 0));
    assert!(prewarm_drawable(true, false, false, UNKNOWN, 0));
    assert!(
        !prewarm_drawable(false, false, false, YES, 0),
        "before install the top panel shows the progress"
    );
    assert!(
        !prewarm_drawable(true, true, false, YES, 0),
        "a failed overlay hands the progress back"
    );
    assert!(
        !prewarm_drawable(true, false, true, YES, 0),
        "bench runs keep the previous panel"
    );
    assert!(
        !prewarm_drawable(true, false, false, NO, 0),
        "an unsupported back buffer hands the progress back"
    );
    assert!(prewarm_drawable(
        true,
        false,
        false,
        YES,
        PREWARM_MISSES_BEFORE_FALLBACK - 1
    ));
    assert!(!prewarm_drawable(
        true,
        false,
        false,
        YES,
        PREWARM_MISSES_BEFORE_FALLBACK
    ));
}

fn changed_outside_middle(rig: &Rig, displayed: &Image) -> usize {
    let (top, bottom) = (HEIGHT as usize * 35 / 100, HEIGHT as usize * 65 / 100);
    displayed
        .rgba
        .chunks_exact(4)
        .zip(rig.backdrop.rgba.chunks_exact(4))
        .enumerate()
        .filter(|(index, (chunk, this_chunk))| {
            let y = index / WIDTH as usize;
            (y < top || y >= bottom) && chunk != this_chunk
        })
        .count()
}

fn present_faded_in(rig: &mut Rig) -> (bool, Image) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let (drew, _) = rig.present();
        if drew {
            thread::sleep(Duration::from_millis(300));
            return rig.present();
        }
        assert!(Instant::now() < deadline, "the prewarm screen never drew");
        thread::sleep(Duration::from_millis(16));
    }
}

fn present_until_idle(rig: &mut Rig) -> usize {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut faded = 0;
    loop {
        assert!(
            Instant::now() < deadline,
            "the prewarm screen never faded out"
        );
        let (drew, displayed) = rig.present();
        if !drew && rig.changed(&displayed) == 0 && !WANTED.load(Ordering::Acquire) {
            return faded;
        }
        faded += usize::from(drew);
        thread::sleep(Duration::from_millis(16));
    }
}

#[test]
fn a_second_boot_prewarm_after_the_hold_draws_the_boot_screen_with_the_hud_off_and_a_progress_file()
{
    if run_in_child(
        "a_second_boot_prewarm_after_the_hold_draws_the_boot_screen_with_the_hud_off_and_a_progress_file",
    ) {
        return;
    }
    let Some(host) = host::host() else {
        panic!("no D3D12 device: the prewarm proof needs one");
    };
    let file = env::temp_dir().join(format!("velo-prewarm-progress-{}.json", std::process::id()));
    crate::progress::set_path(Some(file.clone()));
    let mut rig = Rig::new(host);
    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        false
    ));
    set_pause(GamePauseState::Loading);
    note_screen(GamePauseState::Loading);
    let _ = tick();
    let (drew, displayed) = rig.present();
    assert!(
        !drew && rig.changed(&displayed) == 0,
        "the HUD is off and nothing compiles yet"
    );
    assert!(!WANTED.load(Ordering::Acquire));

    let (hold, waiting, created, of) = (false, 10_316, 12_550, 22_866);
    crate::progress::emit("prewarm", created, of, "Warming shaders (12550 / 22866)...");
    let look = crate::pipeline::make::prewarm_look(hold, waiting, of, on_loading_screen(), false);
    assert_eq!(look, Some(PrewarmLook::Boot));
    assert!(
        draws_prewarm(),
        "the overlay owns the progress, the top panel stays hidden"
    );
    report_prewarm(PrewarmReport::active(created, of, false, PrewarmLook::Boot));
    let (drew, displayed) = present_faded_in(&mut rig);
    assert!(drew, "the boot screen was not recorded");
    assert!(
        WANTED.load(Ordering::Acquire),
        "the prewarm screen keeps the overlay awake"
    );
    assert!(
        rig.changed(&displayed) > 1000,
        "the boot screen changed {} pixels",
        rig.changed(&displayed)
    );
    assert_eq!(
        changed_outside_middle(&rig, &displayed),
        0,
        "the boot screen stays centered"
    );
    assert!(prewarm_presented() >= 1);
    let progress = std::fs::read_to_string(&file).expect("progress file");
    assert!(
        progress.contains("\"phase\":\"prewarm\"") && progress.contains("\"done\":12550"),
        "{progress}"
    );
    let _ = std::fs::remove_file(&file);

    for step in 1..=5u64 {
        report_prewarm(PrewarmReport::active(
            created + step * 1_000,
            of,
            false,
            PrewarmLook::Boot,
        ));
        let (drew, displayed) = rig.present();
        assert!(drew, "step {step}: progress stopped drawing");
        assert_eq!(changed_outside_middle(&rig, &displayed), 0);
        thread::sleep(Duration::from_millis(16));
    }

    note_screen(GamePauseState::Playing);
    assert_eq!(
        crate::pipeline::make::prewarm_look(false, waiting, of, on_loading_screen(), false),
        None
    );
    end_prewarm();
    let faded = present_until_idle(&mut rig);
    assert!(faded >= 1, "the boot screen vanished without a fade");
    assert!(
        !WANTED.load(Ordering::Acquire),
        "the overlay sleeps once the fade is over"
    );
    let (drew, displayed) = rig.present();
    assert!(!drew && rig.changed(&displayed) == 0);
}

#[test]
fn an_undrawable_back_buffer_hands_the_progress_back_to_the_top_panel() {
    if run_in_child("an_undrawable_back_buffer_hands_the_progress_back_to_the_top_panel") {
        return;
    }
    let Some(host) = host::host() else {
        panic!("no D3D12 device: the prewarm proof needs one");
    };
    let mut rig = Rig::new(host);
    assert!(!draws_prewarm(), "nothing is installed yet");
    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        false
    ));
    assert!(draws_prewarm());
    report_prewarm(PrewarmReport::active(10, 400, false, PrewarmLook::Boot));
    let (drew, displayed) = rig.present_in(D3D12_RESOURCE_STATE_COPY_DEST, false, Sent::Submitted);
    assert!(!drew && rig.changed(&displayed) == 0);
    assert!(
        !draws_prewarm(),
        "an unsupported back buffer gives the progress back"
    );
    let (drew, _) = present_faded_in(&mut rig);
    assert!(drew, "a supported back buffer takes the progress again");
    assert!(draws_prewarm());

    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        true
    ));
    assert!(!draws_prewarm(), "a bench run keeps the previous panel");
    let (drew, displayed) = rig.present();
    assert!(
        !drew && rig.changed(&displayed) == 0,
        "a bench run draws nothing in game"
    );
}

fn gpu_objects() -> bool {
    lock().as_ref().is_some_and(|value| value.draw.is_some())
}

fn settle_closed() {
    let deadline = Instant::now() + Duration::from_secs(5);
    while WANTED.load(Ordering::Acquire) {
        assert!(
            Instant::now() < deadline,
            "the overlay never went idle after closing"
        );
        thread::sleep(Duration::from_millis(50));
        let _ = tick();
    }
}

#[test]
fn a_closed_overlay_changes_no_pixel_and_makes_no_gpu_object_on_real_d3d12() {
    if run_in_child("a_closed_overlay_changes_no_pixel_and_makes_no_gpu_object_on_real_d3d12") {
        return;
    }
    let Some(host) = host::host() else {
        panic!("no D3D12 device: the closed-overlay proof needs one");
    };
    let mut rig = Rig::new(host);
    assert!(install(
        Box::new(RecordingHost::default()),
        quiet_saved(),
        false
    ));
    set_pause(GamePauseState::Playing);
    let _ = tick();

    let (drew, displayed) = rig.present();
    assert!(!drew, "a closed overlay recorded a frame");
    assert_eq!(
        rig.changed(&displayed),
        0,
        "a closed overlay changed pixels"
    );
    assert!(!gpu_objects(), "a closed overlay made GPU objects");

    press(Key::F10);
    thread::sleep(Duration::from_millis(700));
    let (drew, displayed) = rig.present();
    assert!(drew, "the open Quick Sheet was not recorded");
    assert!(
        rig.changed(&displayed) > 1000,
        "the open Quick Sheet changed {} pixels",
        rig.changed(&displayed)
    );

    press(Key::F10);
    settle_closed();
    let (drew, displayed) = rig.present();
    assert!(!drew, "the overlay still records after closing");
    assert_eq!(
        rig.changed(&displayed),
        0,
        "the overlay still changes pixels after closing"
    );
}

#[test]
fn process_ram_is_read_with_the_half_second_status_and_never_per_frame() {
    if run_in_child("process_ram_is_read_with_the_half_second_status_and_never_per_frame") {
        return;
    }
    use std::sync::atomic::Ordering::Relaxed;
    assert!(super::STATUS_EVERY_S >= 0.5);
    let ram = super::process_ram_gb();
    assert!(
        ram.is_finite() && ram > 0.0 && ram < 4096.0,
        "process RAM read {ram} GiB"
    );
    let Some(host) = host::host() else {
        panic!("no D3D12 device: the status cadence proof needs one");
    };
    let mut rig = Rig::new(host);
    let stored = Settings::defaults()
        .with(SettingId::BootHint, value::OFF)
        .with(SettingId::PerfHud, value::HUD_COMPACT);
    assert!(install(Box::new(RecordingHost::default()), stored, false));
    set_pause(GamePauseState::Playing);
    let _ = tick();
    let pin = |location: f64| lock().as_mut().unwrap().status_at = location;
    let displayed = || lock().as_ref().unwrap().shell.perf_status().ram_used_gb;

    pin(f64::INFINITY);
    feed_frames(40, Duration::from_millis(7));
    thread::sleep(Duration::from_millis(700));
    let earlier = super::RAM_SAMPLES.load(Relaxed);
    let mut drawn = 0;
    for _ in 0..12 {
        frame_presented();
        drawn += usize::from(rig.present().0);
    }
    assert!(drawn >= 10, "the mini pill drew {drawn} of 12 frames");
    assert_eq!(
        super::RAM_SAMPLES.load(Relaxed),
        earlier,
        "process RAM was read on a frame between status updates"
    );
    assert_eq!(displayed(), 0.0);

    pin(f64::NEG_INFINITY);
    let (drew, _) = rig.present();
    assert!(drew);
    assert_eq!(
        super::RAM_SAMPLES.load(Relaxed),
        earlier + 1,
        "a due status update reads process RAM once"
    );
    let location = lock().as_ref().unwrap().status_at;
    assert!(
        location.is_finite() && location <= super::now(),
        "the status clock restarted at {location}"
    );
    let ram = displayed();
    assert!(
        ram.is_finite() && ram > 0.0 && ram < 4096.0,
        "the pill was handed {ram} GiB"
    );

    pin(super::now() + 3600.0);
    for _ in 0..12 {
        frame_presented();
        assert!(rig.present().0);
    }
    assert_eq!(
        super::RAM_SAMPLES.load(Relaxed),
        earlier + 1,
        "process RAM was read again before the next status update"
    );
    assert_eq!(displayed(), ram);
}

#[test]
fn specs_strip_formats_gpu_driver_version_resolution_and_fg() {
    use velo_ingame_ui::telemetry::FgHealth;
    let strip = super::format_specs_strip(
        "NVIDIA GeForce RTX 5090",
        Some("621.01"),
        "0.7.0",
        3840,
        2160,
        "DLSS",
        FgHealth::Active,
        4,
        "Skodar",
    );
    assert_eq!(
        strip.as_str(),
        "NVIDIA GeForce RTX 5090 | drv 621.01 | v0.7.0 | 3840x2160 | DLSS + Skodar 4x"
    );
    let plain = super::format_specs_strip(
        "RTX 4090",
        None,
        "0.7.0",
        2560,
        1080,
        "DLSS RR",
        FgHealth::Off,
        1,
        "",
    );
    assert_eq!(plain.as_str(), "RTX 4090 | v0.7.0 | 2560x1080 | DLSS RR");
}

#[test]
fn achievement_wakeup_stays_dormant_in_bench_mode() {
    if run_in_child("achievement_wakeup_stays_dormant_in_bench_mode") {
        return;
    }
    use std::sync::atomic::Ordering::Relaxed;
    let was_bench = super::BENCH.swap(true, Relaxed);
    super::ACHIEVEMENT_PENDING.store(false, Relaxed);
    super::REQUESTED_OPEN_ACHIEVEMENTS.store(false, Relaxed);

    super::notify_achievement_pending();
    super::request_open_achievements();
    assert!(!super::ACHIEVEMENT_PENDING.load(Relaxed));
    assert!(!super::REQUESTED_OPEN_ACHIEVEMENTS.load(Relaxed));

    super::BENCH.store(false, Relaxed);
    super::notify_achievement_pending();
    assert!(super::ACHIEVEMENT_PENDING.swap(false, Relaxed));
    super::request_open_achievements();
    assert!(super::REQUESTED_OPEN_ACHIEVEMENTS.swap(false, Relaxed));

    super::BENCH.store(was_bench, Relaxed);
}

#[test]
fn perf_size_aliases_and_gib_and_fg_gpu_sample_packing_are_accurate() {
    if run_in_child("perf_size_aliases_and_gib_and_fg_gpu_sample_packing_are_accurate") {
        return;
    }
    use crate::overlay::perf::Size;

    for item in ["", "0", "off", " OFF "] {
        assert_eq!(Size::from_setting(item), Size::Off, "{item:?}");
    }
    for item in ["mini", "small", "compact", " Compact "] {
        assert_eq!(Size::from_setting(item), Size::Small, "{item:?}");
    }
    for item in [
        "medium",
        "expanded",
        "detail",
        "detailed",
        "full",
        "1",
        " DETAILED ",
    ] {
        assert_eq!(Size::from_setting(item), Size::Medium, "{item:?}");
    }

    // 32 GiB binary == 34_359_738_368 bytes (not 34.36 decimal GB).
    let gib32 = 32u64 << 30;
    assert!((super::bytes_to_gib(gib32) - 32.0).abs() < 1e-5);
    let rtx5090_budget = 33_400_000_000u64;
    let gib = super::bytes_to_gib(rtx5090_budget);
    assert!(gib > 31.0 && gib < 31.2, "expected ~31.1 GiB, got {gib}");

    // Under 4x FG, dt_ms=16.0 ms gives output frame_ms=4.0 ms and base_ms=16.0 ms for gpu_ms = base_ms * busy.
    let packed = super::pack_present_sample(4.0, 16.0);
    let (millis, base_millis) = super::unpack_present_sample(packed);
    assert_eq!(millis, 4.0);
    assert_eq!(base_millis, 16.0);
    let busy = 0.75f32;
    assert!((base_millis * busy - 12.0).abs() < 1e-5);

    // Sample ring stores both output and base interval when shown_frames > 1.
    let previous_head = super::PRESENT.head.load(Ordering::Relaxed);
    super::PRESENT.last.store(1_000_000_000, Ordering::Relaxed);
    super::sample_present(1_016_000_000, 4);
    let raw_value = super::PRESENT.ring[(previous_head % super::SAMPLES as u64) as usize]
        .load(Ordering::Relaxed);
    let (ring_millis, ring_base_millis) = super::unpack_present_sample(raw_value);
    assert!((ring_millis - 4.0).abs() < 1e-4, "got {ring_millis}");
    assert!(
        (ring_base_millis - 16.0).abs() < 1e-4,
        "got {ring_base_millis}"
    );
}

#[test]
fn perf_set_style_while_holding_ingame_state_never_deadlocks_and_updates_hud_hidden() {
    if run_in_child(
        "perf_set_style_while_holding_ingame_state_never_deadlocks_and_updates_hud_hidden",
    ) {
        return;
    }
    use crate::overlay::perf::{self, Style};
    use std::sync::atomic::Ordering::Acquire;
    use velo_ingame_ui::{HostError, Tab, ToastKind, When};

    struct StyleApplyingHost;
    impl velo_ingame_ui::OverlayHost for StyleApplyingHost {
        fn current_display_info(&self) -> velo_ingame_ui::DisplayInfo {
            RecordingHost::default().current_display_info()
        }
        fn apply_live_setting(
            &mut self,
            setting_id: SettingId,
            value: u16,
            _when: When,
        ) -> Result<When, HostError> {
            if setting_id == SettingId::PerfOverlayStyle {
                perf::set_style(Style::from_choice(value as u8));
            }
            Ok(When::Now)
        }
        fn persist_setting(&mut self, _id: SettingId, _value: u16) -> Result<(), HostError> {
            Ok(())
        }
        fn undo_last(&mut self, _restored: &[(SettingId, u16)]) {}
        fn trigger_toast(&mut self, _kind: ToastKind) {}
    }

    assert!(install(Box::new(StyleApplyingHost), loud_saved(), false));
    super::DRAWABLE.store(YES, Ordering::Relaxed);
    set_pause(GamePauseState::Playing);

    // 1. Direct re-entrant call while STATE mutex is held (mirrors F10 shell.handle -> apply_live_setting).
    {
        let mut lock_guard = lock();
        perf::set_style(Style::Classic);
        assert!(!perf::classic_owns_corner());
        assert_eq!(super::REQUESTED_HUD_HIDDEN.load(Acquire), 0);
        assert_eq!(super::REQUESTED_HUD_STYLE.load(Acquire), 1);
        let this_lock_guard = lock_guard.as_mut().expect("installed");
        assert!(super::drain_requested_hud_hidden(this_lock_guard));
        assert!(super::drain_requested_hud_style(this_lock_guard));
        assert_eq!(
            this_lock_guard
                .shell
                .settings()
                .get(SettingId::PerfOverlayStyle),
            value::PERF_STYLE_CLASSIC
        );
        assert!(!this_lock_guard.shell.is_idle());
    }

    for expected in [value::HUD_OFF, value::HUD_COMPACT, value::HUD_EXPANDED] {
        perf::key(true, false);
        perf::key(false, false);
        assert_eq!(
            lock()
                .as_ref()
                .unwrap()
                .shell
                .settings()
                .get(SettingId::PerfHud),
            expected
        );
    }

    perf::toggle_classic_pinned();
    assert!(perf::classic_owns_corner());
    let _ = tick();
    assert_eq!(lock().as_ref().unwrap().shell.view().hud_vis, 0.0);

    // An external style change restores the in-game HUD on tick.
    perf::set_style(Style::Modern);
    assert_eq!(super::REQUESTED_HUD_HIDDEN.load(Acquire), 0);
    let _ = tick();
    assert_eq!(super::REQUESTED_HUD_HIDDEN.load(Acquire), u8::MAX);
    assert!(
        WANTED.load(Acquire),
        "restoring Modern style must unhide the modern HUD pill"
    );
    assert!(!perf::classic_owns_corner());
    assert_eq!(super::REQUESTED_HUD_STYLE.load(Acquire), u8::MAX);

    // 3. Full route() path invoking StyleApplyingHost::apply_live_setting while STATE is locked.
    let mut now_t = 1.0;
    let mut tap = |lookup_key: Key| {
        let _ = route(InputEvent {
            t: now_t,
            kind: InputKind::Key {
                key: lookup_key,
                down: true,
            },
        });
        now_t += 0.01;
        let _ = route(InputEvent {
            t: now_t,
            kind: InputKind::Key {
                key: lookup_key,
                down: false,
            },
        });
        now_t += 0.01;
    };
    tap(Key::F10);
    let home = SettingId::PerfOverlayStyle.spec().home;
    for _ in 0..Tab::ALL.len() {
        let on_home = {
            let lock_guard = lock();
            lock_guard
                .as_ref()
                .is_some_and(|this_lock_guard| this_lock_guard.shell.tab() == home)
        };
        if on_home {
            break;
        }
        tap(Key::Tab);
    }
    let mut focused_style = false;
    for _ in 0..32 {
        let is_target = {
            let lock_guard = lock();
            lock_guard.as_ref().is_some_and(|this_lock_guard| {
                this_lock_guard.shell.focused() == Some(SettingId::PerfOverlayStyle)
            })
        };
        if is_target {
            focused_style = true;
            break;
        }
        tap(Key::Down);
    }
    assert!(
        focused_style,
        "could not navigate to SettingId::PerfOverlayStyle on {home:?}"
    );
    tap(Key::Right);
    assert_eq!(perf::style(), Style::Classic);
    assert_eq!(super::REQUESTED_HUD_HIDDEN.load(Acquire), u8::MAX);
    tap(Key::Left);
    assert_eq!(perf::style(), Style::Modern);
    assert_eq!(super::REQUESTED_HUD_HIDDEN.load(Acquire), u8::MAX);
}
