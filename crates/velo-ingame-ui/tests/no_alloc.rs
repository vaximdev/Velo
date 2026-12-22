use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use velo_ingame_ui::host::{DisplayInfo, HostError, OverlayHost, ToastKind};
use velo_ingame_ui::input::{InputEvent, InputKind, Key};
use velo_ingame_ui::settings::{SettingId, Settings, When, value};
use velo_ingame_ui::showcase::{display_4k, gameplay_samples, perf_status, states};
use velo_ingame_ui::{FrameSample, OverlayShell};
use velo_ui::primitives::{FramePacket, OutputSpec};
use velo_ui::text::TextSystem;

struct Counting;

thread_local! {
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
}

/// Forwards each allocation and its safety contract to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.with(|c| c.set(c.get() + 1));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.with(|c| c.set(c.get() + 1));
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn allocations(callback: impl FnOnce()) -> u64 {
    let earlier = ALLOCS.with(Cell::get);
    callback();
    ALLOCS.with(Cell::get) - earlier
}

struct NullHost;

impl OverlayHost for NullHost {
    fn apply_live_setting(&mut self, _: SettingId, _: u16, when: When) -> Result<When, HostError> {
        Ok(when)
    }
    fn persist_setting(&mut self, _: SettingId, _: u16) -> Result<(), HostError> {
        Ok(())
    }
    fn undo_last(&mut self, _: &[(SettingId, u16)]) {}
    fn current_display_info(&self) -> DisplayInfo {
        display_4k()
    }
    fn trigger_toast(&mut self, _: ToastKind) {}
}

#[test]
fn pushing_frame_samples_never_allocates() {
    let mut shell = OverlayShell::new(Settings::defaults(), display_4k(), 0.0);
    let samples = gameplay_samples();
    let allocations_result = allocations(|| {
        for _ in 0..3 {
            for sample in &samples {
                shell.push_frame_sample(*sample);
            }
        }
        shell.push_frame_sample(FrameSample {
            frame_ms: f32::NAN,
            gpu_ms: Some(1.0),
            cpu_ms: 1.0,
        });
    });
    assert_eq!(allocations_result, 0);
    assert_eq!(shell.telemetry().len(), samples.len());
}

#[test]
fn steady_state_frames_never_allocate_in_any_showcase_state() {
    let specification = OutputSpec::new(3840, 2160, 1);
    let mut contents = TextSystem::new();
    let mut packet = FramePacket::with_capacity();
    let mut host = NullHost;
    for (name, mut shell) in states(specification).unwrap() {
        let mut now_result = shell.now();
        for rev in 0..8 {
            now_result += 1.0 / 120.0;
            shell.tick(now_result, &mut host);
            shell
                .build(&mut packet, &mut contents, specification, rev)
                .unwrap();
        }
        let samples = gameplay_samples();
        let allocations_result = allocations(|| {
            for (rev, sample) in samples.iter().take(240).enumerate() {
                now_result += 1.0 / 120.0;
                shell.push_frame_sample(*sample);
                shell.tick(now_result, &mut host);
                shell
                    .build(&mut packet, &mut contents, specification, 100 + rev as u64)
                    .unwrap();
            }
        });
        assert_eq!(allocations_result, 0, "{name}");
    }
}

#[test]
fn the_mini_pill_never_allocates_as_its_rate_vram_and_ram_change() {
    use velo_ingame_ui::paint::rate_line_with_status;

    let boot = Settings::defaults()
        .with(SettingId::BootHint, value::OFF)
        .with(SettingId::PerfHud, value::HUD_COMPACT);
    let specification = OutputSpec::new(3840, 2160, 1);
    let mut shell = OverlayShell::new(boot, display_4k(), 0.0);
    let mut contents = TextSystem::new();
    let mut packet = FramePacket::with_capacity();
    let mut host = NullHost;
    let samples = gameplay_samples();
    let status = |number: usize| {
        let step = (number % 97) as f32;
        velo_ingame_ui::PerfStatus {
            fg_factor: 2 + (number % 3) as u8,
            vram_used_gb: 6.0 + step * 0.27,
            vram_total_gb: if number % 2 == 0 {
                32.0
            } else {
                11.8 + step * 0.13
            },
            ram_used_gb: 9.5 + step * 0.31,
            ..perf_status()
        }
    };
    let sample = |number: usize| {
        let this_sample = samples[number % samples.len()];
        FrameSample {
            frame_ms: this_sample.frame_ms * (1.0 + (number % 7) as f32 * 0.2),
            ..this_sample
        }
    };
    let mut t = 0.0;
    for index in 0..samples.len() {
        t += 1.0 / 120.0;
        shell.set_perf_status(status(index));
        shell.push_frame_sample(sample(index));
        shell.tick(t, &mut host);
        shell
            .build(&mut packet, &mut contents, specification, index as u64)
            .unwrap();
    }
    let mut drawn = 0;
    let mut lines = 0;
    let mut latest = rate_line_with_status(&shell.telemetry().stats(), shell.perf_status());
    let allocations_result = allocations(|| {
        for index in 0..samples.len() {
            t += 1.0 / 120.0;
            shell.set_perf_status(status(index + 31));
            shell.push_frame_sample(sample(index + 3));
            shell.tick(t, &mut host);
            drawn += usize::from(
                shell
                    .build(
                        &mut packet,
                        &mut contents,
                        specification,
                        1000 + index as u64,
                    )
                    .unwrap()
                    != 0,
            );
            let text_line = rate_line_with_status(&shell.telemetry().stats(), shell.perf_status());
            assert!(
                text_line.as_str().contains(" | VRAM ") && text_line.as_str().contains(" | RAM ")
            );
            lines += usize::from(text_line != latest);
            latest = text_line;
        }
    });
    assert_eq!(allocations_result, 0);
    assert_eq!(
        drawn,
        samples.len(),
        "the mini pill drew {drawn} of {} frames",
        samples.len()
    );
    assert!(
        lines >= samples.len() / 2,
        "the pill's line changed on only {lines} frames"
    );
    let visited = shell.perf_status();
    assert!(visited.vram_used_gb > 0.0 && visited.vram_total_gb > 0.0 && visited.ram_used_gb > 0.0);
}

#[test]
fn classic_glass_hud_never_allocates_after_the_glyphs_are_warm() {
    let specification = OutputSpec::new(3840, 2160, 1);
    let samples = gameplay_samples();
    for chosen_mode in [value::HUD_COMPACT, value::HUD_EXPANDED] {
        let boot = Settings::defaults()
            .with(SettingId::BootHint, value::OFF)
            .with(SettingId::PerfOverlayStyle, value::PERF_STYLE_CLASSIC)
            .with(SettingId::PerfHud, chosen_mode);
        let mut shell = OverlayShell::new(boot, display_4k(), 0.0);
        let mut contents = TextSystem::new();
        let mut packet = FramePacket::with_capacity();
        let mut host = NullHost;
        let mut t = 0.0;
        let mut draw = |revision: u64, sample: FrameSample| {
            t += 1.0 / 120.0;
            shell.set_perf_status(perf_status());
            shell.push_frame_sample(sample);
            shell.tick(t, &mut host);
            assert_ne!(
                shell
                    .build(&mut packet, &mut contents, specification, revision)
                    .unwrap(),
                0
            );
        };
        for (index, sample) in samples.iter().copied().enumerate() {
            draw(index as u64, sample);
        }
        assert_eq!(
            allocations(|| {
                for (index, sample) in samples.iter().copied().enumerate() {
                    draw(1000 + index as u64, sample);
                }
            }),
            0,
            "mode {chosen_mode}"
        );
    }
}

#[test]
fn input_routing_and_the_closed_gate_never_allocate() {
    let boot = Settings::defaults()
        .with(SettingId::BootHint, value::OFF)
        .with(SettingId::PerfHud, value::HUD_OFF);
    let mut shell = OverlayShell::new(boot, display_4k(), 0.0);
    shell.set_perf_status(perf_status());
    let specification = OutputSpec::new(3840, 2160, 1);
    let mut contents = TextSystem::new();
    let mut packet = FramePacket::with_capacity();
    let mut host = NullHost;
    shell.tick(0.1, &mut host);
    shell
        .build(&mut packet, &mut contents, specification, 1)
        .unwrap();
    let allocations_result = allocations(|| {
        for index in 0..600u64 {
            let t = 0.2 + index as f64 / 120.0;
            shell.tick(t, &mut host);
            let category = InputKind::Key {
                key: Key::Other(0x41),
                down: index % 2 == 0,
            };
            shell.handle(InputEvent { t, kind: category }, &mut host);
            assert_eq!(
                shell
                    .build(&mut packet, &mut contents, specification, 2 + index)
                    .unwrap(),
                0
            );
        }
    });
    assert_eq!(allocations_result, 0);
}

#[test]
fn native_pause_pc_page_allocates_nothing_once_warmed() {
    use velo_ingame_ui::host::GamePauseState;

    let specification = OutputSpec::new(3840, 2160, 1);
    let mut shell = OverlayShell::new(Settings::defaults(), display_4k(), 0.0);
    let mut contents = TextSystem::new();
    let mut packet = FramePacket::with_capacity();
    let mut host = NullHost;
    shell.set_pause_state(GamePauseState::NativePauseMenu, 0.0);
    shell.open_from_menu(1.0, &host);
    shell.tick(2.0, &mut host);
    shell
        .build(&mut packet, &mut contents, specification, 0)
        .unwrap();
    let allocations_result = allocations(|| {
        for frame in 1..=240 {
            let t = 2.0 + frame as f64 / 120.0;
            shell.tick(t, &mut host);
            shell
                .build(&mut packet, &mut contents, specification, frame)
                .unwrap();
        }
    });
    assert_eq!(allocations_result, 0);
}

#[test]
fn the_prewarm_screen_its_banner_and_their_fade_never_allocate_once_warmed() {
    use velo_ingame_ui::{PrewarmLook, PrewarmReport};

    let boot = Settings::defaults()
        .with(SettingId::BootHint, value::OFF)
        .with(SettingId::PerfHud, value::HUD_OFF);
    let specification = OutputSpec::new(3840, 2160, 1);
    let mut shell = OverlayShell::new(boot, display_4k(), 0.0);
    let mut contents = TextSystem::new();
    let mut packet = FramePacket::with_capacity();
    let mut host = NullHost;
    let of = 60_620;
    let looks = [
        PrewarmReport::active(58_565, of, false, PrewarmLook::Boot),
        PrewarmReport::active(25_460, of, true, PrewarmLook::Boot),
        PrewarmReport::active(0, 0, false, PrewarmLook::Boot),
        PrewarmReport::active(812, 4_096, false, PrewarmLook::Banner),
        PrewarmReport::active(812, 4_096, true, PrewarmLook::Banner),
    ];
    let mut t = 0.1;
    let mut rev = 0;
    for summary in looks {
        for _ in 0..90 {
            t += 1.0 / 120.0;
            rev += 1;
            shell.set_prewarm(summary, t);
            shell.tick(t, &mut host);
            shell
                .build(&mut packet, &mut contents, specification, rev)
                .unwrap();
        }
    }
    let mut faded = 0;
    let mut drawn = 0;
    let allocations_result = allocations(|| {
        shell.set_prewarm_titles("COMPILING PIPELINES", "LOADING PIPELINES");
        for index in 0..=480u64 {
            t += 1.0 / 120.0;
            rev += 1;
            let summary = match index {
                0..=239 => PrewarmReport::active(index * of / 239, of, false, PrewarmLook::Boot),
                240..=299 => {
                    PrewarmReport::active((index - 240) * 400, of, true, PrewarmLook::Boot)
                }
                300..=359 => PrewarmReport::active(0, 0, false, PrewarmLook::Boot),
                _ => PrewarmReport::active(index * 7, 4_096, index % 2 == 0, PrewarmLook::Banner),
            };
            shell.set_prewarm(summary, t);
            shell.tick(t, &mut host);
            drawn += usize::from(
                shell
                    .build(&mut packet, &mut contents, specification, rev)
                    .unwrap()
                    != 0,
            );
            assert!(shell.prewarm_visible() && !shell.is_idle());
        }
        while shell.prewarm_visible() {
            assert!(faded < 120, "the prewarm screen never faded out");
            t += 1.0 / 120.0;
            rev += 1;
            faded += 1;
            shell.set_prewarm(PrewarmReport::IDLE, t);
            shell.tick(t, &mut host);
            shell
                .build(&mut packet, &mut contents, specification, rev)
                .unwrap();
        }
    });
    assert_eq!(allocations_result, 0);
    assert!(drawn >= 470, "only {drawn} of 481 prewarm frames drew");
    assert!(faded >= 20, "the fade lasted {faded} frames at 120 Hz");
    assert!(shell.is_idle());
    assert_eq!(
        shell
            .build(&mut packet, &mut contents, specification, rev + 1)
            .unwrap(),
        0
    );
}

#[test]
fn achievements_toast_queue_and_tab_never_allocate_once_warmed() {
    use velo_ingame_ui::achievements::{
        AchievementNotice, AchievementRowView, AchievementSettingsView, AchievementTier,
        AchievementToastPosition, AchievementToastsMode, AchievementsSnapshot,
    };
    use velo_ingame_ui::line::Line;

    struct AchHost {
        snap: AchievementsSnapshot,
    }

    impl OverlayHost for AchHost {
        fn apply_live_setting(
            &mut self,
            _: SettingId,
            _: u16,
            when: When,
        ) -> Result<When, HostError> {
            Ok(when)
        }
        fn persist_setting(&mut self, _: SettingId, _: u16) -> Result<(), HostError> {
            Ok(())
        }
        fn undo_last(&mut self, _: &[(SettingId, u16)]) {}
        fn current_display_info(&self) -> DisplayInfo {
            display_4k()
        }
        fn trigger_toast(&mut self, _: ToastKind) {}
        fn achievements_snapshot(&self) -> Option<AchievementsSnapshot> {
            Some(self.snap)
        }
    }

    let mut snapshot = AchievementsSnapshot::default();
    snapshot.settings = AchievementSettingsView {
        enabled: true,
        toasts: AchievementToastsMode::Auto,
        sound: true,
        volume: 50,
        position: AchievementToastPosition::TopCenter,
        hide_secrets: true,
        progress_toasts: false,
    };
    snapshot.unlocked_base = 1;
    snapshot.total_base = 54;
    snapshot.earned_gamerscore = 40;
    snapshot.total_gamerscore = 1000;
    snapshot.rows[0] = AchievementRowView {
        id: 14,
        title: Line::format(format_args!("Daredevil Circuit")),
        description: Line::format(format_args!("Complete all 250 stunt challenges.")),
        gamerscore: 40,
        tier: AchievementTier::Silver,
        percent: 100,
        max_value: 250,
        hidden: false,
        imported: false,
        unlocked_date: Line::format(format_args!("2026-12-17")),
    };
    snapshot.len = 1;

    let boot = Settings::defaults()
        .with(SettingId::BootHint, value::OFF)
        .with(SettingId::PerfHud, value::HUD_OFF);
    let specification = OutputSpec::new(3840, 2160, 1);
    let mut shell = OverlayShell::new(boot, display_4k(), 0.0);
    let mut contents = TextSystem::new();
    let mut packet = FramePacket::with_capacity();
    let mut host = AchHost { snap: snapshot };

    let sample = AchievementNotice {
        id: 14,
        title: Line::format(format_args!("Daredevil Circuit")),
        subtitle: Line::format(format_args!("Achievement Unlocked · 40G")),
        gamerscore: 40,
        tier: AchievementTier::Silver,
        secret: false,
        progress_only: false,
        position: AchievementToastPosition::TopCenter,
    };

    // Warm glyph atlas and packet buffers on both the Achievements tab and toast.
    shell.adopt_timing(&host);
    shell.open_achievements_tab(0.1, &host);
    shell.push_achievement_toast(sample, 0.1);
    for index in 1..=60u64 {
        let t = 0.1 + index as f64 / 60.0;
        shell.tick(t, &mut host);
        shell
            .build(&mut packet, &mut contents, specification, index)
            .unwrap();
    }

    let allocations_result = allocations(|| {
        for index in 61..=180u64 {
            let t = 0.1 + index as f64 / 60.0;
            shell.tick(t, &mut host);
            shell
                .build(&mut packet, &mut contents, specification, index)
                .unwrap();
        }
    });
    assert_eq!(allocations_result, 0);
}
