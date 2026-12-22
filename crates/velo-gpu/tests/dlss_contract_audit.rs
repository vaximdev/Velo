//! Contract audit suite for DLSS SR/RR IQ, auto mip-LOD bias, Halton jitter phase floor,
//! reactive + `0x108` `transparency_and_composition` mask defaults, CAS sharpening default,
//! DLSS 5 NR `fp16` auto-selection, launcher preset `.ini` contracts, and `RR ON -> OFF` teardown.

use std::ffi::c_void;
use std::sync::Mutex;

use velo_gpu::{dlss, ffx, mfg, nr, sampler, sharpen};

#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKVersion: u32 = 620;

#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKPath: &u8 = &b".\\D3D12\\\0"[0];

static UPSCALER_STATE: Mutex<()> = Mutex::new(());

#[test]
fn contract_nyquist_mip_bias_holds_dlss_scales_at_the_floor_and_dlaa_at_zero() {
    let console_word12 = |factor: f32| (factor.log2() - 1.0).clamp(-2.0, 31.0 / 16.0);
    let effective_bias = |factor: f32| {
        let sec = console_word12(factor);
        let off = sampler::nyquist_offset_for_scale(factor, sec);
        sampler::level_bias_with_offset(0.0, sec, off)
    };

    // 1.0x DLAA: +1.0 offset -> 0.0 effective secondary bias (no -0.42 native shimmer).
    assert_eq!(sampler::nyquist_offset_for_scale(1.0, -1.0), 1.0);
    assert_eq!(effective_bias(1.0), 0.0);

    for &(label, factor) in &[
        ("UltraQuality 0.77x", 0.77_f32),
        ("Quality 0.67x", 0.67_f32),
        ("Quality 2/3", 2.0 / 3.0),
        ("Balanced 0.58x", 0.58_f32),
        ("Performance 0.50x", 0.50_f32),
        ("UltraPerformance 0.33x", 0.33_f32),
        ("UltraPerformance 1/3", 1.0 / 3.0),
    ] {
        let eff = effective_bias(factor);
        let expected = factor.log2().clamp(sampler::AUTO_BIAS_FLOOR, 0.0);
        assert!(
            (eff - expected).abs() < 1e-4,
            "{label}: effective bias {eff} diverged from Nyquist target {expected}"
        );
    }

    // Also holds under 6-bit s2.4 (1/16) hardware quantization of console word 12.
    for &(factor, q_sec) in &[
        (0.77_f32, -22.0 / 16.0),
        (0.67_f32, -25.0 / 16.0),
        (0.58_f32, -28.0 / 16.0),
        (0.50_f32, -32.0 / 16.0),
        (0.33_f32, -32.0 / 16.0),
    ] {
        let off = sampler::nyquist_offset_for_scale(factor, q_sec);
        let eff = sampler::level_bias_with_offset(0.0, q_sec, off);
        let expected = factor.log2().clamp(sampler::AUTO_BIAS_FLOOR, 0.0);
        assert!(
            (eff - expected).abs() <= 1.0 / 16.0,
            "quantized scale={factor}: eff={eff} vs nyquist={expected}"
        );
    }

    // Manual VELO_SECONDARY_MIP_BIAS override remains intact.
    assert_eq!(sampler::parse_secondary_mip_bias(None), None);
    assert_eq!(sampler::parse_secondary_mip_bias(Some("raw")), Some(0.0));
    assert_eq!(sampler::parse_secondary_mip_bias(Some("native")), Some(0.0));
    assert_eq!(
        sampler::parse_secondary_mip_bias(Some("-0.75")),
        Some(-0.75)
    );
}

#[test]
fn contract_default_mip_bias_follows_the_nvidia_dlss_guide_and_nyquist_stays_opt_in() {
    let effective_bias = |environment: Option<&str>, factor: f32| {
        let sec = (factor.log2() - 1.0).clamp(-2.0, 31.0 / 16.0);
        sampler::level_bias_with_offset(
            0.0,
            sec,
            sampler::auto_offset_for_env(environment, factor, sec),
        )
    };
    let scales = [1.0_f32, 2.0 / 3.0, 0.58, 0.50];
    let guide = [0.0_f32, -1.535, -1.736, -1.95];
    let nyquist = [0.0_f32, -0.585, -0.786, -1.0];

    for environment in [None, Some(""), Some("auto"), Some("nvidia")] {
        for (factor, expected) in scales.into_iter().zip(guide) {
            let eff = effective_bias(environment, factor);
            assert!(
                (eff - expected).abs() < 2e-3,
                "{environment:?} scale={factor}: effective bias {eff} vs guide {expected}"
            );
        }
    }
    for environment in [Some("nyquist"), Some("soft")] {
        for (factor, expected) in scales.into_iter().zip(nyquist) {
            let eff = effective_bias(environment, factor);
            assert!(
                (eff - expected).abs() < 2e-3,
                "{environment:?} scale={factor}: effective bias {eff} vs nyquist {expected}"
            );
        }
    }
}

#[test]
fn contract_query_phase_count_follows_the_area_ratio_under_dlss_and_rr() {
    assert!(
        std::env::var_os("VELO_DLSS_JITTER_32").is_none(),
        "pins the default phase floor: unset VELO_DLSS_JITTER_32"
    );
    let _upscaler = UPSCALER_STATE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // Pure helper contract across all standard upscaler scales (4K output).
    let expected = [
        (7680_u32, 16),
        (3840, 16),
        (2960, 16),
        (2560, 18),
        (2224, 24),
        (1920, 32),
        (1280, 72),
    ];
    let another = [
        (7680_u32, 8),
        (3840, 8),
        (2960, 13),
        (2560, 18),
        (2224, 23),
        (1920, 32),
        (1280, 72),
    ];
    for ((render_w, phases), (_, other_phases)) in expected.into_iter().zip(another) {
        assert_eq!(
            dlss::jitter_phase_count(render_w, 3840, true),
            phases,
            "render={render_w}"
        );
        assert_eq!(
            dlss::jitter_phase_count_for(render_w, 3840, true, true),
            phases.max(32),
            "render={render_w}"
        );
        assert_eq!(
            dlss::jitter_phase_count(render_w, 3840, false),
            other_phases,
            "render={render_w}"
        );
    }

    // End-to-end C-ABI `ffxCreateContext` -> `ffxQuery(QUERY_UPSCALE_JITTER_PHASE_COUNT)` -> `ffxDestroyContext`.
    #[repr(C)]
    struct CreateDesc {
        kind: u64,
        next: *mut c_void,
        flags: u32,
        max_render: [u32; 2],
        max_upscale: [u32; 2],
        message: *const c_void,
    }
    #[repr(C)]
    struct PhaseQueryDesc {
        kind: u64,
        next: *mut c_void,
        render_width: u32,
        display_width: u32,
        out_phases: *mut i32,
    }

    dlss::ask_upscaler(Some(dlss::DLSS));
    let mut context: *mut c_void = std::ptr::null_mut();
    let create = CreateDesc {
        kind: ffx::CREATE_UPSCALE,
        next: std::ptr::null_mut(),
        flags: 1,
        max_render: [3840, 2160],
        max_upscale: [3840, 2160],
        message: std::ptr::null(),
    };
    assert_eq!(
        dlss::create_context(
            &raw mut context,
            (&raw const create).cast(),
            std::ptr::null()
        ),
        ffx::OK
    );
    assert!(!context.is_null());

    for (render_w, want) in expected {
        let mut phases: i32 = 0;
        let mut phase_query_descriptor = PhaseQueryDesc {
            kind: ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT,
            next: std::ptr::null_mut(),
            render_width: render_w,
            display_width: 3840,
            out_phases: &raw mut phases,
        };
        assert_eq!(
            dlss::query(&raw mut context, (&raw mut phase_query_descriptor).cast()),
            ffx::OK
        );
        assert_eq!(phases, want, "C-ABI query at render_w={render_w}");
    }

    assert_eq!(
        dlss::destroy_context(&raw mut context, std::ptr::null()),
        ffx::OK
    );
    assert!(context.is_null());
}

#[test]
fn contract_sr_and_rr_preset_defaults_and_explicit_overrides() {
    // SR PRESET_DEFAULT (0) -> K (11) for DLAA..Balanced, M (13) for Performance, L (12) for UltraPerformance.
    assert_eq!(dlss::parse_sr_preset(None), dlss::PRESET_DEFAULT);
    assert_eq!(dlss::parse_sr_preset(Some("default")), dlss::PRESET_DEFAULT);
    let sr_hints = dlss::sr_preset_hints(dlss::PRESET_DEFAULT);
    assert_eq!(sr_hints[0].1, dlss::PRESET_K); // DLAA
    assert_eq!(sr_hints[1].1, dlss::PRESET_K); // UltraQuality
    assert_eq!(sr_hints[2].1, dlss::PRESET_K); // Quality
    assert_eq!(sr_hints[3].1, dlss::PRESET_K); // Balanced
    assert_eq!(sr_hints[4].1, dlss::PRESET_M); // Performance
    assert_eq!(sr_hints[5].1, dlss::PRESET_L); // UltraPerformance

    // RR default preset (0) -> 0 (NVSDK_NGX_RayReconstruction_Hint_Render_Preset_Default) across all 6 modes.
    assert_eq!(dlss::parse_rr_preset("default"), Some(0));
    assert_eq!(dlss::parse_rr_preset(""), Some(0));
    assert_eq!(dlss::parse_rr_preset("0"), Some(0));
    let rr_default = dlss::rr_preset_hints(0);
    assert_eq!(dlss::RR_PRESET_DEFAULT, 0);
    assert!(
        rr_default.iter().all(|&(_, item)| item == 0),
        "{rr_default:?}"
    );

    // Driver-aware RR default maps to explicit Preset F (6) on driver >= 580.00 (#188, #267),
    // safely downgrading to Preset E (5) on older drivers.
    assert_eq!(
        dlss::rr_render_preset_for_driver(dlss::RR_PRESET_DEFAULT, Some(580_00)),
        (dlss::RR_PRESET_F, false)
    );
    assert_eq!(
        dlss::rr_render_preset_for_driver(dlss::RR_PRESET_DEFAULT, Some(566_36)),
        (dlss::RR_PRESET_E, true)
    );
    assert!(
        dlss::rr_preset_hints(dlss::RR_PRESET_F)
            .iter()
            .all(|&(_, item)| item == dlss::RR_PRESET_F)
    );

    // Explicit d (4), e (5), f (6) overrides apply uniformly.
    for (name, code) in [("d", 4_u32), ("e", 5), ("f", 6)] {
        assert_eq!(dlss::parse_rr_preset(name), Some(code));
        let hints = dlss::rr_preset_hints(code);
        assert!(hints.iter().all(|&(_, item)| item == code));
    }
}

#[test]
fn contract_reactive_and_0x108_transparency_mask_offsets_default_off_per_dlss_guide_3_15() {
    assert_eq!(std::mem::size_of::<ffx::Resource>(), 0x30);
    assert_eq!(dlss::REACTIVE_MASK_OFFSET, 0xD8);
    assert_eq!(dlss::TRANSPARENCY_AND_COMPOSITION_OFFSET, 0x108);
    assert_eq!(
        dlss::REACTIVE_MASK_OFFSET + std::mem::size_of::<ffx::Resource>(),
        dlss::TRANSPARENCY_AND_COMPOSITION_OFFSET
    );

    use dlss::ReactiveMode;
    assert_eq!(dlss::parse_reactive_env(None), ReactiveMode::Off);
    assert_eq!(dlss::parse_reactive_env(Some("")), ReactiveMode::Off);
    assert_eq!(dlss::parse_reactive_env(Some("0")), ReactiveMode::Off);
    assert_eq!(dlss::parse_reactive_env(Some("off")), ReactiveMode::Off);
    assert_eq!(dlss::parse_reactive_env(Some("false")), ReactiveMode::Off);
    assert_eq!(dlss::parse_reactive_env(Some("1")), ReactiveMode::PresetF);
    assert_eq!(dlss::parse_reactive_env(Some("on")), ReactiveMode::PresetF);
    assert_eq!(
        dlss::parse_reactive_env(Some("true")),
        ReactiveMode::PresetF
    );
    assert_eq!(dlss::parse_reactive_env(Some("force")), ReactiveMode::Force);
    assert_eq!(dlss::parse_reactive_env(Some("all")), ReactiveMode::Force);

    assert_eq!(dlss::PRESET_F, 6);
    let default_presets: Vec<u32> = [5, 4, 2, 1, 0, 3]
        .into_iter()
        .map(|quality| dlss::effective_sr_preset(dlss::PRESET_DEFAULT, quality))
        .collect();
    assert_eq!(
        default_presets,
        [
            dlss::PRESET_K,
            dlss::PRESET_K,
            dlss::PRESET_K,
            dlss::PRESET_K,
            dlss::PRESET_M,
            dlss::PRESET_L
        ]
    );
    for preset in default_presets {
        assert!(
            !ReactiveMode::PresetF.binds(false, preset),
            "Transformer {preset} must not get the bias mask"
        );
        assert!(ReactiveMode::Force.binds(false, preset));
    }
    assert!(ReactiveMode::PresetF.binds(false, dlss::PRESET_F));
    assert!(
        !ReactiveMode::PresetF.binds(true, dlss::PRESET_F),
        "RR only takes the mask under force"
    );
    assert!(ReactiveMode::Force.binds(true, dlss::PRESET_F));
    assert!(!ReactiveMode::Off.binds(false, dlss::PRESET_F));
}

#[test]
fn contract_sharpen_defaults_to_cas_and_nr_auto_selects_fp16_on_ada_ampere() {
    assert_eq!(sharpen::resolve_mode(None, None), sharpen::Mode::Cas);
    assert_eq!(sharpen::resolve_mode(Some(""), None), sharpen::Mode::Cas);
    assert_eq!(
        sharpen::resolve_mode(Some("default"), None),
        sharpen::Mode::Cas
    );
    assert_eq!(sharpen::resolve_mode(Some("nis"), None), sharpen::Mode::Nis);

    assert_eq!(nr::resolve_build(None, mfg::Arch::Ada), "fp16");
    assert_eq!(nr::resolve_build(None, mfg::Arch::AmpereTuring), "fp16");
    assert_eq!(nr::resolve_build(Some(""), mfg::Arch::Ada), "fp16");
    assert_eq!(nr::resolve_build(None, mfg::Arch::Blackwell), "standard");
    assert_eq!(nr::resolve_build(None, mfg::Arch::Other), "standard");
    assert_eq!(
        nr::resolve_build(Some("standard"), mfg::Arch::Ada),
        "standard"
    );
}

#[test]
fn contract_launcher_presets_and_launch_ps1_match_v071_defaults() {
    let presets: [(&str, &str); 6] = [
        (
            "Default.ini",
            include_str!("../../../packaging/frontier-launcher/bin/presets/launcher/Default.ini"),
        ),
        (
            "High End PC.ini",
            include_str!(
                "../../../packaging/frontier-launcher/bin/presets/launcher/High End PC.ini"
            ),
        ),
        (
            "Low-End (6 GB).ini",
            include_str!(
                "../../../packaging/frontier-launcher/bin/presets/launcher/Low-End (6 GB).ini"
            ),
        ),
        (
            "PS5 Pro.ini",
            include_str!("../../../packaging/frontier-launcher/bin/presets/launcher/PS5 Pro.ini"),
        ),
        (
            "Series S.ini",
            include_str!("../../../packaging/frontier-launcher/bin/presets/launcher/Series S.ini"),
        ),
        (
            "XSX.ini",
            include_str!("../../../packaging/frontier-launcher/bin/presets/launcher/XSX.ini"),
        ),
    ];

    for (name, content) in presets {
        let active_lines: Vec<&str> = content
            .lines()
            .map(str::trim)
            .filter(|item| !item.is_empty() && !item.starts_with(';'))
            .collect();

        assert!(
            active_lines.contains(&"launcher.dlss_preset = default"),
            "{name}: missing `launcher.dlss_preset = default`"
        );
        for text_line in &active_lines {
            assert!(
                *text_line != "launcher.dlss_preset = k"
                    && *text_line != "launcher.dlss_preset = m",
                "{name}: still contains legacy `{text_line}`"
            );
            assert!(
                *text_line != "rr_mode = balanced",
                "{name}: still contains legacy `{text_line}`"
            );
        }

        if name == "PS5 Pro.ini" || name == "High End PC.ini" {
            assert!(
                active_lines.contains(&"rr_mode = default"),
                "{name}: missing `rr_mode = default`"
            );
        }
        if name == "High End PC.ini" {
            assert!(
                !active_lines
                    .iter()
                    .any(|active_line| active_line.starts_with("sync_interval")),
                "High End PC.ini: `sync_interval = 2` was not removed"
            );
        }
    }

    let launch_ps1 = include_str!("../../../packaging/frontier-launcher/bin/launch.ps1");
    assert!(
        !launch_ps1.contains("$env:VELO_DLSS_REACTIVE = '0'"),
        "launch.ps1 still forces VELO_DLSS_REACTIVE = '0'"
    );
}

#[test]
fn contract_rr_on_to_rr_off_teardown_and_projection_only_camera_safety() {
    #[repr(C)]
    struct CreateDesc {
        kind: u64,
        next: *mut c_void,
        flags: u32,
        max_render: [u32; 2],
        max_upscale: [u32; 2],
        message: *const c_void,
    }

    // Verify rr_camera_matrices NEVER feeds silent WorldToViewMatrix = IDENTITY when no camera exists.
    dlss::clear_rr_camera();
    assert!(
        dlss::rr_camera_matrices([2560, 1440], [0.1, 1000.0], 1.0, true).is_err(),
        "rr_camera_matrices must skip RR instead of feeding identity WorldToViewMatrix"
    );

    let _upscaler = UPSCALER_STATE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // Simulate RR ON -> RR OFF (DLSS) -> OWN across frame resets and overlapping context teardown.
    dlss::ask_upscaler(Some(dlss::DLSS_RR));
    dlss::resetting();

    let create = CreateDesc {
        kind: ffx::CREATE_UPSCALE,
        next: std::ptr::null_mut(),
        flags: 1,
        max_render: [2560, 1440],
        max_upscale: [3840, 2160],
        message: std::ptr::null(),
    };
    let mut context_a: *mut c_void = std::ptr::null_mut();
    assert_eq!(
        dlss::create_context(
            &raw mut context_a,
            (&raw const create).cast(),
            std::ptr::null()
        ),
        ffx::OK
    );

    // Switch RR -> SR and reset before destroying old context (reload overlap scenario).
    dlss::ask_upscaler(Some(dlss::DLSS));
    dlss::resetting();
    assert!(
        !dlss::rr_active(),
        "resetting away from DLSS_RR must immediately clear rr_active()"
    );

    let mut context_b: *mut c_void = std::ptr::null_mut();
    assert_eq!(
        dlss::create_context(
            &raw mut context_b,
            (&raw const create).cast(),
            std::ptr::null()
        ),
        ffx::OK
    );
    assert_eq!(
        dlss::destroy_context(&raw mut context_a, std::ptr::null()),
        ffx::OK
    );
    assert!(context_a.is_null());
    assert!(!dlss::rr_active());

    // Switch SR -> Off (OWN) and reset.
    dlss::ask_upscaler(Some(dlss::OWN));
    dlss::resetting();
    assert!(!dlss::rr_active());
    assert_eq!(
        dlss::destroy_context(&raw mut context_b, std::ptr::null()),
        ffx::OK
    );
    assert!(context_b.is_null());
    dlss::ask_upscaler(None);
}
