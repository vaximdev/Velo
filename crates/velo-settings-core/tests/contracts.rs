use std::collections::BTreeSet;
use std::fs;

use velo_settings_core::pipeline::*;
use velo_settings_core::presets::*;
use velo_settings_core::registry::*;
use velo_settings_core::toml::*;

#[test]
fn schema_is_unique_and_block_fields_fit_without_aliases() {
    let mut ids = BTreeSet::new();
    let mut keys = BTreeSet::new();
    let mut occupied = [false; BLOCK_SIZE];
    let mut occupy = |displacement: usize, category: BlockKind| {
        for byte in &mut occupied[displacement..displacement + category.size()] {
            assert!(!*byte, "overlap at {displacement:#x}");
            *byte = true;
        }
    };
    for definition in REGISTRY {
        assert!(ids.insert(definition.id));
        assert!(keys.insert((definition.section, definition.key)));
        assert_eq!(setting(definition.id).key, definition.key);
        assert!(
            definition.accepts(definition.default),
            "invalid default for {}",
            definition.key
        );
        assert_eq!(
            definition.surface == Surface::LauncherOnly,
            definition.tab == Tab::PreLaunch
        );
        if let Backend::GameBlock {
            offset: displacement,
            kind: category,
        } = definition.backend
        {
            occupy(displacement, category);
        }
    }
    for raw_value in RAW_BLOCK_REGISTRY {
        assert!(keys.insert(("raw_block", raw_value.key)));
        assert!(!raw_value.choices.is_empty());
        assert_eq!(raw_value.when, When::Restart, "{}", raw_value.key);
        occupy(raw_value.offset, raw_value.kind);
    }
    assert_eq!(RAW_BLOCK_REGISTRY.len(), 76);
    for (identifier, displacement, category) in [
        (SettingId::Resolution, 0x654, BlockKind::Resolution),
        (SettingId::DirectionalShadowQuality, 0x4a0, BlockKind::I32),
        (SettingId::LocalShadowQuality, 0x4b8, BlockKind::I32),
        (SettingId::VolumetricsQuality, 0x4d8, BlockKind::I32),
        (SettingId::ReflectionQuality, 0x4c4, BlockKind::I32),
        (SettingId::WaterQuality, 0x4dc, BlockKind::I32),
    ] {
        assert_eq!(
            setting(identifier).backend,
            Backend::GameBlock {
                offset: displacement,
                kind: category
            }
        );
    }
    assert_eq!(
        setting(SettingId::StreamBudget).backend,
        Backend::Engine("--stream-budget")
    );
}

#[test]
fn slash_search_obeys_surface_and_raw_visibility() {
    let hits = |query, raw_value, surface| search_settings(query, raw_value, surface);
    assert_eq!(
        hits("/sun quality", false, SurfaceFilter::F10)[0].tier(),
        Tier::Standard
    );
    assert_eq!(
        hits("/neural rendering", false, SurfaceFilter::Launcher)[0].tier(),
        Tier::Experimental
    );
    assert_eq!(
        hits("/decoration texture", true, SurfaceFilter::F10)[0].tier(),
        Tier::RawBlock
    );
    assert!(hits("/decoration texture", false, SurfaceFilter::Launcher).is_empty());
    assert!(
        hits("/monitor", false, SurfaceFilter::F10)
            .iter()
            .all(|hit| hit.key() != "monitor")
    );
    assert!(
        hits("/monitor", false, SurfaceFilter::Launcher)
            .iter()
            .any(|hit| hit.key() == "monitor")
    );
}

fn hardware() -> [SystemCaps; 6] {
    let template = SystemCaps {
        gpu_vendor: GpuVendor::Nvidia,
        nvidia_arch: NvidiaArch::Blackwell50,
        vram_mib: 32768,
        hags_enabled: true,
        has_streamline_dll: true,
        has_dlssg_dll: true,
        has_mfg_unlocker_dll: true,
        has_xess_fg_dll: true,
        has_dlss5_fp8: true,
        has_dlss5_fp16: true,
        hdr_capable: true,
        vrr_capable: true,
        refresh_hz: Some(144),
    };
    [
        template, // RTX 5090
        SystemCaps {
            nvidia_arch: NvidiaArch::Ada40,
            vram_mib: 16384,
            ..template
        }, // RTX 4080
        SystemCaps {
            nvidia_arch: NvidiaArch::Ampere30,
            vram_mib: 8192,
            ..template
        }, // RTX 3070
        SystemCaps {
            nvidia_arch: NvidiaArch::Turing20,
            vram_mib: 8192,
            ..template
        }, // RTX 2070
        SystemCaps {
            gpu_vendor: GpuVendor::Amd,
            nvidia_arch: NvidiaArch::None,
            vram_mib: 16384,
            ..template
        }, // RX 9070 XT
        SystemCaps {
            gpu_vendor: GpuVendor::Intel,
            nvidia_arch: NvidiaArch::None,
            vram_mib: 12288,
            ..template
        }, // Arc B580
    ]
}

fn features(pipeline: &EffectivePipeline) -> [&FeatureTruth; 8] {
    [
        &pipeline.upscaler,
        &pipeline.ray_reconstruction,
        &pipeline.frame_gen,
        &pipeline.mfg_unlocker,
        &pipeline.dlss5_nr,
        &pipeline.latency,
        &pipeline.frame_warp,
        &pipeline.hdr,
    ]
}

#[test]
fn exhaustive_pipeline_matrix_has_no_silent_noops_or_broken_fixes() {
    let upscalers = [
        Upscaler::Off,
        Upscaler::Dlss,
        Upscaler::Fsr,
        Upscaler::DittoSr,
        Upscaler::Xess,
    ];
    let backends = [
        FgBackend::Auto,
        FgBackend::Off,
        FgBackend::DlssStreamline,
        FgBackend::DlssNgx,
        FgBackend::Fsr,
        FgBackend::Xess,
        FgBackend::Mvfg,
    ];
    let multipliers = [
        FgMultiplier::Off,
        FgMultiplier::X2,
        FgMultiplier::X3,
        FgMultiplier::X4,
        FgMultiplier::X5,
        FgMultiplier::X6,
    ];
    let modes = [
        LatencyMode::Off,
        LatencyMode::Reflex,
        LatencyMode::ReflexBoost,
        LatencyMode::FrameWarp,
    ];
    let mut intent = PipelineIntent::default();
    let mut states = 0;
    let mut fixes = 0;
    for hardware in hardware() {
        for bit_mask in [0b111111, 0b000000, 0b011000] {
            let capabilities = SystemCaps {
                has_streamline_dll: bit_mask & 1 != 0,
                has_dlssg_dll: bit_mask & 2 != 0,
                has_mfg_unlocker_dll: bit_mask & 4 != 0,
                has_xess_fg_dll: bit_mask & 8 != 0,
                has_dlss5_fp8: bit_mask & 16 != 0,
                has_dlss5_fp16: bit_mask & 32 != 0,
                ..hardware
            };
            for upscaler in upscalers {
                intent.upscaler = upscaler;
                for rr in [false, true] {
                    intent.ray_reconstruction = rr;
                    for backend in backends {
                        intent.fg_backend = backend;
                        for mult in multipliers {
                            intent.fg_multiplier = mult;
                            for chosen_mode in modes {
                                intent.latency_mode = chosen_mode;
                                for nr in [false, true] {
                                    intent.dlss_nr = nr;
                                    // Rotate independent knobs across the full cross product above.
                                    intent.mfg_unlocker =
                                        [MfgUnlocker::Auto, MfgUnlocker::Off, MfgUnlocker::On]
                                            [states % 3];
                                    intent.dlss_nr_build =
                                        [DlssNrBuild::Auto, DlssNrBuild::Fp8, DlssNrBuild::Fp16]
                                            [(states / 11) % 3];
                                    intent.frame_warp_with_fg = states % 5 == 0;
                                    intent.vsync = states % 9 == 0;
                                    intent.frame_rate = if states % 7 == 0 { 60 } else { 0 };
                                    let pipeline = resolve_pipeline(&intent, &capabilities);
                                    for (index, truth) in
                                        features(&pipeline).into_iter().enumerate()
                                    {
                                        if truth.requested != "off" && truth.effective == "off" {
                                            assert!(
                                                matches!(&truth.status, FeatureStatus::Blocked { reason, .. } if !reason.is_empty()),
                                                "{intent:?} {capabilities:?} {truth:?}"
                                            );
                                        }
                                        if let FeatureStatus::Blocked { fix: Some(fix), .. } =
                                            &truth.status
                                        {
                                            fixes += 1;
                                            let mut repaired = intent.clone();
                                            apply_fix(&mut repaired, fix);
                                            let pipeline_after_fix =
                                                resolve_pipeline(&repaired, &capabilities);
                                            let fixed = features(&pipeline_after_fix)[index];
                                            assert!(
                                                !matches!(
                                                    fixed.status,
                                                    FeatureStatus::Blocked { .. }
                                                ),
                                                "{intent:?} {capabilities:?} {truth:?} still blocked: {fixed:?}"
                                            );
                                        }
                                    }
                                    assert!(
                                        pipeline.ray_reconstruction.effective == "off"
                                            || pipeline.upscaler.effective == "dlss"
                                    );
                                    assert!(
                                        pipeline.dlss5_nr.effective == "off"
                                            || pipeline.upscaler.effective == "dlss"
                                    );
                                    assert!(
                                        pipeline.dlss5_nr.effective != "fp8"
                                            || capabilities.nvidia_arch == NvidiaArch::Blackwell50
                                                && capabilities.has_dlss5_fp8
                                    );
                                    assert!(
                                        pipeline.dlss5_nr.effective != "fp16"
                                            || capabilities.has_dlss5_fp16
                                    );
                                    assert!(
                                        pipeline.frame_warp.effective == "off"
                                            || pipeline.fg_backend == FgBackend::Off
                                            || intent.frame_warp_with_fg
                                    );
                                    if backend == FgBackend::DlssStreamline {
                                        assert!(matches!(
                                            pipeline.fg_backend,
                                            FgBackend::Off | FgBackend::DlssStreamline
                                        ));
                                        if !capabilities.has_streamline_dll
                                            || !capabilities.has_dlssg_dll
                                            || capabilities.gpu_vendor != GpuVendor::Nvidia
                                        {
                                            assert_eq!(pipeline.fg_backend, FgBackend::Off);
                                        }
                                    }
                                    if matches!(
                                        pipeline.fg_backend,
                                        FgBackend::DlssStreamline | FgBackend::DlssNgx
                                    ) {
                                        assert!(matches!(
                                            pipeline.latency.effective.as_str(),
                                            "reflex" | "reflex_boost"
                                        ));
                                    }
                                    if pipeline.mfg_unlocker.effective == "on" {
                                        assert_eq!(pipeline.fg_backend, FgBackend::DlssStreamline);
                                        let minimum = match capabilities.nvidia_arch {
                                            NvidiaArch::Ada40 => 3,
                                            NvidiaArch::Ampere30 | NvidiaArch::Turing20 => 2,
                                            arch => {
                                                panic!("unexpected unlocker architecture: {arch:?}")
                                            }
                                        };
                                        assert!(pipeline.fg_multiplier.factor() >= minimum);
                                        assert_ne!(chosen_mode, LatencyMode::FrameWarp);
                                        assert!(capabilities.has_mfg_unlocker_dll);
                                    }
                                    states += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(states, 60_480);
    assert!(fixes > 10_000);
}

#[test]
fn stream_and_ngx_requirements_have_one_click_fixes() {
    let mut capabilities = hardware()[0];
    let request = |fg_backend| PipelineIntent {
        fg_backend,
        fg_multiplier: FgMultiplier::X4,
        latency_mode: LatencyMode::Off,
        ..PipelineIntent::default()
    };
    let intent = request(FgBackend::DlssStreamline);
    let native = resolve_pipeline(&intent, &capabilities);
    assert_eq!(native.fg_multiplier, FgMultiplier::X4);
    assert_eq!(native.mfg_unlocker.effective, "off");
    assert_eq!(native.latency.effective, "reflex");
    assert!(matches!(
        native.latency.status,
        FeatureStatus::Adjusted { .. }
    ));
    for (streamline, dlssg, hags) in [
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        capabilities.has_streamline_dll = streamline;
        capabilities.has_dlssg_dll = dlssg;
        capabilities.hags_enabled = hags;
        let pipeline = resolve_pipeline(&intent, &capabilities);
        assert!(matches!(
            pipeline.frame_gen.status,
            FeatureStatus::Blocked {
                fix: Some(FixPatch::SetFgMultiplier(FgMultiplier::Off)),
                ..
            }
        ));
    }
    let ngx = resolve_pipeline(&request(FgBackend::DlssNgx), &hardware()[0]);
    assert_eq!(ngx.fg_multiplier, FgMultiplier::X2);
    assert_eq!(ngx.latency.effective, "reflex");
}

#[test]
fn frame_generation_without_an_active_upscaler_is_blocked_with_a_working_fix() {
    let backends = [
        FgBackend::Auto,
        FgBackend::DlssStreamline,
        FgBackend::DlssNgx,
        FgBackend::Xess,
        FgBackend::Fsr,
    ];
    let without_upscaler = hardware()
        .into_iter()
        .map(|capabilities| (Upscaler::Off, capabilities))
        .chain(
            hardware()
                .into_iter()
                .skip(4)
                .map(|capabilities| (Upscaler::Dlss, capabilities)),
        );
    for (upscaler, capabilities) in without_upscaler {
        for fg_backend in backends {
            for fg_multiplier in [FgMultiplier::X2, FgMultiplier::X4] {
                let mut intent = PipelineIntent {
                    upscaler,
                    fg_backend,
                    fg_multiplier,
                    ..PipelineIntent::default()
                };
                let case =
                    format!("{upscaler:?} {fg_backend:?} {fg_multiplier:?} on {capabilities:?}");
                let pipeline = resolve_pipeline(&intent, &capabilities);
                assert_eq!(pipeline.fg_backend, FgBackend::Off, "{case}");
                assert_eq!(pipeline.fg_multiplier, FgMultiplier::Off, "{case}");
                let FeatureStatus::Blocked {
                    reason,
                    fix: Some(fix),
                } = &pipeline.frame_gen.status
                else {
                    panic!("{case}: {:?}", pipeline.frame_gen);
                };
                assert!(
                    reason.contains("requires an active upscaler"),
                    "{case}: {reason}"
                );
                apply_fix(&mut intent, fix);
                let fixed = resolve_pipeline(&intent, &capabilities);
                assert!(
                    !matches!(fixed.frame_gen.status, FeatureStatus::Blocked { .. }),
                    "{case}: {:?}",
                    fixed.frame_gen
                );
            }
        }
    }
    let capabilities = hardware()[0];
    for (upscaler, fg_backend, fg_multiplier, expected) in [
        (
            Upscaler::Dlss,
            FgBackend::Auto,
            FgMultiplier::X4,
            FgBackend::DlssStreamline,
        ),
        (
            Upscaler::Dlss,
            FgBackend::DlssStreamline,
            FgMultiplier::X4,
            FgBackend::DlssStreamline,
        ),
        (
            Upscaler::Dlss,
            FgBackend::DlssNgx,
            FgMultiplier::X2,
            FgBackend::DlssNgx,
        ),
        (
            Upscaler::Fsr,
            FgBackend::Auto,
            FgMultiplier::X2,
            FgBackend::Fsr,
        ),
        (
            Upscaler::Fsr,
            FgBackend::Fsr,
            FgMultiplier::X2,
            FgBackend::Fsr,
        ),
        (
            Upscaler::Xess,
            FgBackend::Auto,
            FgMultiplier::X2,
            FgBackend::Xess,
        ),
        (
            Upscaler::Xess,
            FgBackend::Xess,
            FgMultiplier::X2,
            FgBackend::Xess,
        ),
    ] {
        let intent = PipelineIntent {
            upscaler,
            fg_backend,
            fg_multiplier,
            ..PipelineIntent::default()
        };
        let pipeline = resolve_pipeline(&intent, &capabilities);
        assert_eq!(pipeline.fg_backend, expected, "{upscaler:?} {fg_backend:?}");
        assert_eq!(
            pipeline.fg_multiplier, fg_multiplier,
            "{upscaler:?} {fg_backend:?}"
        );
        assert!(
            !matches!(pipeline.frame_gen.status, FeatureStatus::Blocked { .. }),
            "{upscaler:?} {fg_backend:?}: {:?}",
            pipeline.frame_gen
        );
    }
}

#[test]
fn mfg_and_warp_exclusions_and_refresh_limit_are_explicit() {
    let mut caps = hardware()[1];
    let mut intent = PipelineIntent {
        fg_backend: FgBackend::DlssStreamline,
        fg_multiplier: FgMultiplier::X3,
        ..PipelineIntent::default()
    };
    assert_eq!(
        resolve_pipeline(&intent, &caps).mfg_unlocker.effective,
        "on"
    );
    caps.has_mfg_unlocker_dll = false;
    let limited = resolve_pipeline(&intent, &caps);
    assert_eq!(limited.fg_multiplier, FgMultiplier::X2);
    assert!(matches!(
        limited.frame_gen.status,
        FeatureStatus::Adjusted { .. }
    ));
    intent.mfg_unlocker = MfgUnlocker::On;
    assert!(matches!(
        resolve_pipeline(&intent, &caps).frame_gen.status,
        FeatureStatus::Blocked {
            fix: Some(FixPatch::SetFgMultiplier(FgMultiplier::X2)),
            ..
        }
    ));
    caps.has_mfg_unlocker_dll = true;
    intent.mfg_unlocker = MfgUnlocker::Auto;
    intent.fg_backend = FgBackend::DlssStreamline;
    intent.latency_mode = LatencyMode::FrameWarp;
    let conflicting = resolve_pipeline(&intent, &caps);
    assert_eq!(conflicting.mfg_unlocker.effective, "off");
    assert!(matches!(
        conflicting.frame_warp.status,
        FeatureStatus::Blocked {
            fix: Some(FixPatch::SetFgMultiplier(FgMultiplier::Off)),
            ..
        }
    ));
    intent.frame_warp_with_fg = true;
    intent.vsync = true;
    caps.refresh_hz = Some(60);
    let limited = resolve_pipeline(&intent, &caps);
    assert_eq!(limited.frame_warp.effective, "on");
    assert_eq!(limited.fg_multiplier, FgMultiplier::X2);
    assert!(matches!(
        limited.frame_gen.status,
        FeatureStatus::Adjusted { .. }
    ));
}

#[test]
fn neural_rendering_model_folders_and_env_override_receipts() {
    let mut capabilities = hardware()[0];
    let mut intent = PipelineIntent {
        dlss_nr: true,
        ..PipelineIntent::default()
    };
    assert_eq!(
        resolve_pipeline(&intent, &capabilities).dlss5_nr.effective,
        "fp8"
    );
    capabilities.has_dlss5_fp8 = false;
    assert_eq!(
        resolve_pipeline(&intent, &capabilities).dlss5_nr.effective,
        "fp16"
    );
    capabilities.has_dlss5_fp16 = false;
    let receipt = resolve_pipeline(&intent, &capabilities).format_boot_receipt();
    assert!(receipt.contains("bin/dlssnr/fp8"));
    assert!(receipt.contains("bin/dlssnr/fp16"));
    assert!(receipt.lines().count() <= 18);
    capabilities.nvidia_arch = NvidiaArch::Ada40;
    capabilities.has_dlss5_fp8 = true;
    assert!(
        resolve_pipeline(&intent, &capabilities)
            .format_boot_receipt()
            .contains("bin/dlssnr/fp16")
    );
    intent.upscaler = Upscaler::Fsr;
    intent.ray_reconstruction = true;
    intent.overridden_keys.insert("VELO_UPSCALER".into());
    let pipeline = resolve_pipeline(&intent, &capabilities);
    assert_eq!(
        pipeline.upscaler.status,
        FeatureStatus::OverriddenByEnv {
            env_var: "VELO_UPSCALER".into()
        }
    );
    assert!(matches!(
        pipeline.ray_reconstruction.status,
        FeatureStatus::Blocked {
            fix: Some(FixPatch::SetRayReconstruction(false)),
            ..
        }
    ));
}

#[test]
fn codec_round_trips_unknown_values_quoted_keys_and_tables() {
    let input = r####"
title = "Velo"
[display]
hdr = on ; Notepad
vsync = 0
[controls.bindings]
"key.with.dots" = "A;B#C"
["section.with.dots"]
nested.key = { txt = "x", pair = [1, 2.5], flags = { valid = true } }
numbers = [1_000, 0xFF, 0o755, 0b1000, 4e2]
dates = [2024-02-29, 07:32:00.999, 1979-05-27T07:32:00Z]
multiline = """
abc
def"""
[[future.entries]]
value = "first"
[future.entries.child]
value = 'kept'
[[future.entries]]
value = "second"
"####;
    let (mut document, issues) = VeloDoc::parse_with_issues(input);
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(
        document.get("display", "hdr").and_then(VeloValue::as_bool),
        Some(true)
    );
    assert_eq!(
        document
            .get("display", "vsync")
            .and_then(VeloValue::as_bool),
        Some(false)
    );
    assert_eq!(
        document
            .get("controls.bindings", "key.with.dots")
            .and_then(VeloValue::as_str),
        Some("A;B#C")
    );
    assert_eq!(
        document
            .get(r#""section.with.dots""#, "multiline")
            .and_then(VeloValue::as_str),
        Some("abc\ndef")
    );
    migrate_in_place(&mut document);
    let serialized = document.to_toml();
    let (round_trip, issues) = VeloDoc::parse_with_issues(&serialized);
    assert!(issues.is_empty(), "{serialized}\n{issues:?}");
    assert_eq!(round_trip, document);
    assert_eq!(round_trip.to_toml(), serialized);
    assert!(serialized.contains("hdr = true"));
    assert!(serialized.contains("vsync = false"));
}

#[test]
fn codec_tolerates_bom_comments_unescaped_paths_and_damaged_lines() {
    let input = format!(
        "\u{feff}{}",
        r#"; opening comment
[meta]
cache_dir = "C:\new\render\tmp" ; a comment
dotted = "\\server\share\new"
preserve_hash = 'C:\folder#one\semi;colon'
folder = "C:\games\" ; trailing slash
broken line
unknown = "a \"b\" c"
[display]
hdr = "YES"
frame_rate = 60
"#
    );
    let (document, issues) = VeloDoc::parse_with_issues(&input);
    assert_eq!(issues.len(), 1);
    for (lookup_key, expected) in [
        ("cache_dir", r"C:\new\render\tmp"),
        ("folder", r"C:\games\"),
        ("dotted", r"\\server\share\new"),
        ("preserve_hash", r"C:\folder#one\semi;colon"),
        ("unknown", "a \"b\" c"),
    ] {
        assert_eq!(
            document.get("meta", lookup_key).and_then(VeloValue::as_str),
            Some(expected)
        );
        assert_eq!(
            VeloDoc::parse(&document.to_toml())
                .get("meta", lookup_key)
                .and_then(VeloValue::as_str),
            Some(expected)
        );
    }
    assert_eq!(
        document.get("display", "hdr").and_then(VeloValue::as_bool),
        Some(true)
    );
}

#[test]
fn notepad_corruption_fuzz_yields_deterministic_toml() {
    let initial = "[graphics.game]\r\nwater_quality=\"high\"\r\n[future.test]\r\nchecked = [\"a\", \"b\", 42]\r\n";
    let corruptions = [
        ";", "\"", "'", "#", "[", "]", ",", "=", "\n", "\r", "X", "\u{feff}", "\x00", "é", "\\",
    ];
    for cut in initial.char_indices().map(|(index, _)| index) {
        for corruption in corruptions {
            let damaged = format!("{}{}{}", &initial[..cut], corruption, &initial[cut + 1..]);
            let canonical = VeloDoc::parse(&damaged).to_toml();
            let (parsed, issues) = VeloDoc::parse_with_issues(&canonical);
            assert!(
                issues.is_empty(),
                "{damaged:?} -> {canonical:?}: {issues:?}"
            );
            assert_eq!(parsed.to_toml(), canonical, "{damaged:?}");
        }
    }
}

#[test]
fn codec_atomic_save_replaces_existing_document() {
    let folder =
        std::env::temp_dir().join(format!("velo-settings-contract-{}", std::process::id()));
    fs::create_dir(&folder).unwrap();
    let file_path = folder.join("velo.toml");
    fs::write(&file_path, "[display]\nhdr = false\n").unwrap();
    let document = VeloDoc::parse("[display]\nhdr = on\n");
    save_atomic(&file_path, &document).unwrap();
    assert_eq!(
        fs::read_to_string(file_path).unwrap(),
        "[display]\nhdr = true\n"
    );
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn migration_collapses_duplicates_and_retains_unknown_and_override_data() {
    let mut doc = VeloDoc::parse(
        r#"
[graphics]
upscaler = "dlss-rr"
directional_shadow_quality = "high"
frame_generation = "3x"
[graphics.game]
upscaler = "fsr"
resolution = "1920x1080"
directional_shadow_quality = "ultra"
shadow_soft_shadows = "medium"
volumetrics_quality = "low"
tree_tessellation_enabled = on
water_simulation_quality = "medium"
future_field = { a = 1 }
[raw_block]
water_simulation_quality = "ultra"
[overrides]
VELO_FG_BACKEND = "ngx"
"#,
    );
    let summary = migrate_in_place(&mut doc);
    assert_eq!(summary.removed_duplicates.len(), 3);
    for (section, lookup_key, expected) in [
        ("graphics", "upscaler", "dlss"),
        ("graphics", "directional_shadow_quality", "high"),
        ("graphics", "volumetrics_quality", "low"),
        ("graphics", "soft_shadows", "medium"),
        ("display", "resolution", "1920x1080"),
        ("raw_block", "water_simulation_quality", "ultra"),
        ("overrides", "VELO_FG_BACKEND", "ngx"),
        ("graphics", "fg_multiplier", "3x"),
    ] {
        assert_eq!(
            doc.get(section, lookup_key).and_then(VeloValue::as_str),
            Some(expected),
            "{lookup_key}"
        );
    }
    assert_eq!(
        doc.get("graphics", "ray_reconstruction"),
        Some(&VeloValue::Bool(true))
    );
    assert_eq!(
        doc.get("graphics", "tree_tessellation"),
        Some(&VeloValue::Bool(true))
    );
    assert!(matches!(
        doc.get("graphics.game", "future_field"),
        Some(VeloValue::InlineTable(_))
    ));
    assert_eq!(doc.section("graphics.game").count(), 1);
    assert_eq!(migrate_in_place(&mut doc), MigrationReport::default());
}

#[test]
fn sparse_v07_upscaler_preserves_ray_reconstruction_choice() {
    for (upscaler, expected_rr) in [("dlss", false), ("dlss-rr", true)] {
        let mut document = VeloDoc::parse(&format!("[graphics]\nupscaler = \"{upscaler}\"\n"));
        migrate_in_place(&mut document);
        assert_eq!(document.get("graphics", "upscaler"), Some(&"dlss".into()));
        assert_eq!(
            document.get("graphics", "ray_reconstruction"),
            Some(&VeloValue::Bool(expected_rr))
        );
        assert_eq!(migrate_in_place(&mut document), MigrationReport::default());
    }

    for canonical in [
        "fg_backend = auto",
        "fg_multiplier = off",
        "latency_mode = reflex",
    ] {
        let mut document = VeloDoc::parse(&format!("[graphics]\nupscaler = dlss\n{canonical}\n"));
        migrate_in_place(&mut document);
        assert_eq!(document.get("graphics", "ray_reconstruction"), None);
    }
}

#[test]
fn migration_reports_and_removes_retired_overlay_style() {
    let mut document = VeloDoc::parse(
        "[ui]\noverlay_style = quick\nperf_overlay = mini\n[graphics.game]\noverlay_style = full\n",
    );
    let summary = migrate_in_place(&mut document);
    assert_eq!(
        summary.removed_retired,
        ["ui.overlay_style", "graphics.game.overlay_style"]
    );
    assert_eq!(document.get("ui", "overlay_style"), None);
    assert_eq!(document.get("graphics.game", "overlay_style"), None);
    assert_eq!(document.get("ui", "perf_overlay"), Some(&"mini".into()));
    assert_eq!(migrate_in_place(&mut document), MigrationReport::default());
}

#[test]
fn all_legacy_frame_gen_routes_keep_their_identity() {
    for (legacy, backend, mult) in [
        (
            "frame_generator = dlss\nstreamline = auto\nframe_generation = 2x",
            "auto",
            "2x",
        ),
        (
            "frame_generator = dlss\nstreamline = on\nframe_generation = 4x",
            "dlss_streamline",
            "4x",
        ),
        (
            "frame_generator = dlss\nstreamline = off\nframe_generation = 2x",
            "dlss_ngx",
            "2x",
        ),
        (
            "frame_generator = dlss\nfg_backend = ngx\nframe_generation = 2x",
            "dlss_ngx",
            "2x",
        ),
        (
            "frame_generator = skodar\nstreamline = on\nframe_generation = 6x",
            "dlss_streamline",
            "6x",
        ),
        (
            "frame_generator = fsr\nstreamline = on\nframe_generation = 2x",
            "fsr",
            "2x",
        ),
        ("frame_generator = xess", "xess", "2x"),
        (
            "frame_generator = mvfg\nframe_generation = 6x",
            "mvfg",
            "6x",
        ),
        (
            "frame_generator = mvfg\nstreamline = on\nxess_fg = 2x\nframe_generation = 3x",
            "mvfg",
            "3x",
        ),
        (
            "frame_generator = xess\nxess_fg = off\nframe_generation = 2x",
            "off",
            "off",
        ),
        (
            "frame_generator = fsr\nxess_fg = 3x\nframe_generation = 2x",
            "xess",
            "3x",
        ),
        (
            "frame_generator = xess\nxess_fg = 4x\nframe_generation = off",
            "xess",
            "off",
        ),
        (
            "fg_backend = dlss_ngx\nfg_multiplier = 3x\nframe_generator = fsr",
            "dlss_ngx",
            "3x",
        ),
    ] {
        let mut document = VeloDoc::parse(&format!("[graphics]\n{legacy}\nreflex = boost\n"));
        migrate_in_place(&mut document);
        assert_eq!(
            document
                .get("graphics", "fg_backend")
                .and_then(VeloValue::as_str),
            Some(backend)
        );
        assert_eq!(
            document
                .get("graphics", "fg_multiplier")
                .and_then(VeloValue::as_str),
            Some(mult)
        );
        assert_eq!(
            document
                .get("graphics", "latency_mode")
                .and_then(VeloValue::as_str),
            Some("reflex_boost")
        );
        assert_eq!(document.section("graphics").count(), 3);
        assert_eq!(migrate_in_place(&mut document), MigrationReport::default());
    }
    let mut unsupported =
        VeloDoc::parse("[graphics]\nframe_generator = ditto\nframe_generation = 3x\n");
    let summary = migrate_in_place(&mut unsupported);
    assert_eq!(summary.unmapped_keys, ["graphics.frame_generator"]);
    assert_eq!(
        unsupported
            .get("graphics", "frame_generator")
            .and_then(VeloValue::as_str),
        Some("ditto")
    );
}

#[test]
fn each_builtin_applies_detects_and_validates_on_its_target_gpu() {
    let gpus = hardware();
    let mut document =
        VeloDoc::parse("[display]\nmonitor = secondary\n[overrides]\nVELO_TEST = preserve\n");
    for (preset, gpu) in BUILTIN_PRESETS
        .iter()
        .zip([gpus[1], gpus[1], gpus[2], gpus[2], gpus[0]])
    {
        // Reuse the same document to exercise clearing prior preset-owned fields.
        apply_preset(&mut document, preset);
        assert_eq!(
            detect_active_preset(&document, &BUILTIN_PRESETS[..]),
            preset.name
        );
        let intent = PipelineIntent::from_velo(&document);
        let pipeline = resolve_pipeline(&intent, &gpu);
        assert!(
            features(&pipeline)
                .iter()
                .all(|truth| !matches!(truth.status, FeatureStatus::Blocked { .. })),
            "{}: {}",
            preset.name,
            pipeline.format_boot_receipt()
        );
        assert_eq!(pipeline.fg_multiplier, FgMultiplier::X2);
        assert_eq!(
            document.get("display", "monitor"),
            Some(&VeloValue::from("secondary"))
        );
        assert_eq!(
            document.get("overrides", "VELO_TEST"),
            Some(&VeloValue::from("preserve"))
        );
        let exported = export_preset(&document, &preset.name);
        let imported = import_preset(&exported).unwrap();
        assert_eq!(imported.preset.name, preset.name);
        assert!(imported.stripped_keys.is_empty());
        document.set("graphics", "fg_multiplier", "4x");
        assert_eq!(
            detect_active_preset(&document, &BUILTIN_PRESETS[..]),
            "Custom"
        );
    }
    let low = BUILTIN_PRESETS
        .iter()
        .find(|preset| preset.name == "low_spec_8gb")
        .unwrap();
    apply_preset(&mut document, low);
    assert_eq!(
        document.get("graphics", "stream_budget"),
        Some(&VeloValue::Int(3600))
    );
    assert_eq!(
        document.get("graphics", "vram_limit"),
        Some(&VeloValue::from("85"))
    );
    assert_eq!(
        document.get("graphics", "low_memory"),
        Some(&VeloValue::from("on"))
    );
    assert_eq!(
        document.get("graphics", "ui_half"),
        Some(&VeloValue::from("default"))
    );
}

#[test]
fn presets_strip_paths_machine_fields_unknowns_and_overrides() {
    let input = r#"
[meta]
name = "My settings"
cache_dir = 'C:\cache'
[graphics]
upscaler = "fsr"
view_distance = 1.25
sharpen_mode = 'C:\bin\inject.dll'
loader_path = '/tmp/a'
[display]
vsync = true
monitor = 3
[addons]
ultimate_edition = true
extra_ids = ["id"]
[updates]
channel = "experimental"
[raw_block]
particle_quality = "high"
future = "data"
[overrides]
VELO_UPSCALER = "off"
[overrides.hidden]
VELO_RR_MODE = "off"
"#;
    let imported = import_preset(input).unwrap();
    for stripped in [
        "meta.cache_dir",
        "graphics.sharpen_mode",
        "graphics.loader_path",
        "display.monitor",
        "addons.ultimate_edition",
        "addons.extra_ids",
        "updates.channel",
        "raw_block.future",
        "overrides.VELO_UPSCALER",
        "overrides.hidden.VELO_RR_MODE",
    ] {
        assert!(
            imported
                .stripped_keys
                .iter()
                .any(|lookup_key| lookup_key == stripped),
            "{stripped}"
        );
    }
    assert_eq!(
        imported.preset.settings.get("graphics", "upscaler"),
        Some(&VeloValue::from("fsr"))
    );
    assert_eq!(
        imported
            .preset
            .settings
            .get("raw_block", "particle_quality"),
        Some(&VeloValue::from("high"))
    );
    let exported = export_preset(&VeloDoc::parse(input), "My settings");
    assert_eq!(
        exported,
        imported.preset.settings.to_toml().replacen(
            "[display]",
            "[meta]\nname = \"My settings\"\n\n[display]",
            1
        )
    );
    for unsafe_fragment in [
        "cache_dir",
        "inject.dll",
        "monitor",
        "edition",
        "extra_ids",
        "[updates]",
        "overrides",
        "/tmp",
    ] {
        assert!(!exported.contains(unsafe_fragment), "{unsafe_fragment}");
    }
}

#[test]
fn preset_validation_rejects_invalid_values_and_incomplete_input() {
    for input in [
        "[graphics]\nfg_backend = 'other'\n",
        "[graphics]\nsharpening = 0.55\n",
        "[display]\nvsync = 12\n",
        "[controls]\nfirst_person_fov = 58\n",
        "[raw_block]\nbvh_quality = 'turbo'\n",
        "[graphics]\nfg_backend = ['auto']\n",
    ] {
        assert!(
            matches!(import_preset(input), Err(PresetError::InvalidValue { .. })),
            "{input}"
        );
    }
    assert!(matches!(
        import_preset("[graphics]\nupscaler = ["),
        Err(PresetError::Parse(_))
    ));
    assert_eq!(
        import_preset("[overrides]\nVELO_UPSCALER = 'fsr'"),
        Err(PresetError::Empty)
    );
}

#[test]
fn see_through_shadows_are_never_given_the_half_resolution_ultra_level() {
    for preset in BUILTIN_PRESETS.iter() {
        let value = preset
            .settings
            .get("raw_block", "shadow_alpha_shadow_quality");
        assert_ne!(value, Some(&VeloValue::from("ultra")), "{}", preset.name);
    }
    let value = |name: &str| {
        BUILTIN_PRESETS
            .iter()
            .find(|preset| preset.name == name)
            .unwrap()
            .settings
            .get("raw_block", "shadow_alpha_shadow_quality")
            .cloned()
    };
    assert_eq!(value("high_end_pc"), Some(VeloValue::from("high")));
    assert_eq!(value("ps5_pro"), Some(VeloValue::from("high")));
}

#[test]
fn the_hidden_lighting_and_raymarch_quality_fields_are_raw_block_settings() {
    for (lookup_key, displacement) in [
        ("ambient_lighting_quality", 0x494),
        ("particle_lighting_quality", 0x578),
        ("volumetrics_raymarch_quality", 0x5e4),
    ] {
        let raw_block_registry = RAW_BLOCK_REGISTRY
            .iter()
            .find(|raw_block_registry| raw_block_registry.key == lookup_key)
            .unwrap_or_else(|| panic!("{lookup_key} is not registered"));
        assert_eq!(raw_block_registry.offset, displacement, "{lookup_key}");
        assert_eq!(raw_block_registry.kind, BlockKind::I32, "{lookup_key}");
        let offered: Vec<&str> = raw_block_registry
            .choices
            .iter()
            .map(|choice| choice.text)
            .collect();
        assert_eq!(offered, ["low", "medium", "high", "ultra"], "{lookup_key}");
    }
    let offsets: Vec<usize> = RAW_BLOCK_REGISTRY
        .iter()
        .map(|raw_block_registry| raw_block_registry.offset)
        .collect();
    assert!(
        offsets.windows(2).all(|pair| pair[0] < pair[1]),
        "raw block fields are in block order"
    );
}

#[test]
fn toxic_dirty_config_preset_reset_wipes_all_quality_and_raw_keeps_user_personal() {
    let mut is_dirty = VeloDoc::new();
    // Seed EVERY REGISTRY row to a non-default toxic value.
    for definition in REGISTRY {
        let toxic: VeloValue = match definition.id {
            SettingId::LodScale => VeloValue::from("4"),
            SettingId::ViewDistance => VeloValue::Float(1.5),
            SettingId::RtUltra => VeloValue::from("max"),
            SettingId::RtGiUltra => VeloValue::Bool(true),
            SettingId::RrRaw => VeloValue::Bool(true),
            SettingId::RrRtBlend => VeloValue::from("on"),
            SettingId::DlssNr => VeloValue::Bool(true),
            SettingId::DlssNrIntensity => VeloValue::Int(77),
            SettingId::DlssNrStructure => VeloValue::Int(81),
            SettingId::DlssNrTone => VeloValue::Int(23),
            SettingId::DlssNrSkin => VeloValue::Int(19),
            SettingId::DlssNrBuild => VeloValue::from("fp8"),
            SettingId::TextureDetail => VeloValue::from("2 levels down"),
            SettingId::TextureBias => VeloValue::from("2"),
            SettingId::Sharpening => VeloValue::Float(0.9),
            SettingId::SharpenMode => VeloValue::from("cas"),
            SettingId::Vignette => VeloValue::Bool(false),
            SettingId::AimVignette => VeloValue::Bool(false),
            SettingId::MotionBlur => VeloValue::Bool(false),
            SettingId::MotionBlurScale => VeloValue::Float(2.0),
            SettingId::MotionBlurLimit => VeloValue::Float(32.0),
            SettingId::DepthOfField => VeloValue::Bool(false),
            SettingId::Heatwave => VeloValue::Bool(false),
            SettingId::Monitor => VeloValue::from("DELL-PRIMARY-2"),
            SettingId::ExtraIds => VeloValue::Array(vec![VeloValue::from("9AAA")]),
            SettingId::FrameRate => VeloValue::Int(90),
            SettingId::SyncInterval => VeloValue::Int(2),
            SettingId::FirstPersonFov => VeloValue::Int(95),
            _ => match definition.kind {
                Kind::Bool => {
                    VeloValue::Bool(parse_tolerant_bool(definition.default) == Some(false))
                }
                Kind::Enum(choices) => {
                    let pick = choices
                        .iter()
                        .rev()
                        .find(|choice| !choice.text.eq_ignore_ascii_case(definition.default))
                        .unwrap();
                    VeloValue::from(pick.text)
                }
                Kind::IntRange {
                    min: minimum,
                    max: maximum,
                    ..
                } => {
                    let definition_number: i64 = definition.default.parse().unwrap_or(minimum);
                    VeloValue::Int(if definition_number == maximum {
                        minimum
                    } else {
                        maximum
                    })
                }
                Kind::FloatStep { values } => {
                    let definition_number: f64 = definition.default.parse().unwrap_or(values[0]);
                    let pick = *values
                        .iter()
                        .rev()
                        .find(|&&this_value| (this_value - definition_number).abs() > 1e-6)
                        .unwrap();
                    VeloValue::Float(pick)
                }
                Kind::Text => VeloValue::from("custom-text"),
            },
        };
        is_dirty.set(definition.section, definition.key, toxic);
    }
    // Seed ALL 73 RAW_BLOCK_REGISTRY rows to non-default values.
    for raw_value in RAW_BLOCK_REGISTRY {
        let val = if raw_value.kind == BlockKind::Bool {
            VeloValue::Bool(true)
        } else {
            VeloValue::from(raw_value.choices.last().unwrap().text)
        };
        is_dirty.set("raw_block", raw_value.key, val);
    }
    // Seed personal non-registry sections that presets must never touch.
    is_dirty.set("controls.bindings", "jump", "Space");
    is_dirty.set("overrides", "VELO_SENTINEL", "keep");
    is_dirty.set("mods", "custom_mod", VeloValue::Bool(true));

    let personal_snapshot: Vec<(&str, &str, VeloValue)> = REGISTRY
        .iter()
        .filter(|definition| definition.preset_scope == PresetScope::UserPersonal)
        .map(|definition| {
            (
                definition.section,
                definition.key,
                is_dirty
                    .get(definition.section, definition.key)
                    .unwrap()
                    .clone(),
            )
        })
        .collect();

    for preset in BUILTIN_PRESETS.iter() {
        let mut document = is_dirty.clone();
        apply_preset(&mut document, preset);

        // 1. Zero leaked Quality keys: every Quality key not in preset.settings must be removed.
        for definition in REGISTRY
            .iter()
            .filter(|definition| definition.preset_scope == PresetScope::Quality)
        {
            assert_eq!(
                document.get(definition.section, definition.key),
                preset.settings.get(definition.section, definition.key),
                "preset {} leaked or misapplied quality key {}.{}",
                preset.name,
                definition.section,
                definition.key
            );
        }
        // 2. Zero leaked raw_block keys.
        for raw_value in RAW_BLOCK_REGISTRY {
            assert_eq!(
                document.get("raw_block", raw_value.key),
                preset.settings.get("raw_block", raw_value.key),
                "preset {} leaked raw_block.{}",
                preset.name,
                raw_value.key
            );
        }
        // 3. Every UserPersonal key & personal section must survive untouched!
        for (section, lookup_key, expected) in &personal_snapshot {
            assert_eq!(
                document.get(section, lookup_key),
                Some(expected),
                "preset {} clobbered UserPersonal key {}.{}",
                preset.name,
                section,
                lookup_key
            );
        }
        assert_eq!(
            document.get("controls.bindings", "jump"),
            Some(&VeloValue::from("Space"))
        );
        assert_eq!(
            document.get("overrides", "VELO_SENTINEL"),
            Some(&VeloValue::from("keep"))
        );
        assert_eq!(
            document.get("mods", "custom_mod"),
            Some(&VeloValue::Bool(true))
        );
        assert_eq!(
            detect_active_preset(&document, &BUILTIN_PRESETS[..]),
            preset.name,
            "active preset mismatch for {}",
            preset.name
        );
    }

    // 4. Switching PS5 Pro -> High End PC must NEVER downgrade any of the 11 RT/lighting keys.
    let ps5 = BUILTIN_PRESETS
        .iter()
        .find(|builtin_preset| builtin_preset.name == "ps5_pro")
        .unwrap();
    let high = BUILTIN_PRESETS
        .iter()
        .find(|builtin_preset| builtin_preset.name == "high_end_pc")
        .unwrap();
    let mut ps5_doc = VeloDoc::parse("[graphics]\nrr_raw = true\nrt_ultra = 'max'\n");
    apply_preset(&mut ps5_doc, ps5);
    for (lookup_key, value) in [
        ("texture_streaming_quality", "high"),
        ("texture_quality", "high"),
        ("ped_max_texture_quality", "ultra"),
        ("ped_prop_max_texture_quality", "ultra"),
        ("weapon_max_texture_quality", "high"),
        ("max_tex_upgrades_per_frame", "20"),
        ("volumetrics_lighting_quality", "medium"),
        ("rt_directional_shadows", "low"),
    ] {
        assert_eq!(
            ps5_doc.get("raw_block", lookup_key),
            Some(&VeloValue::from(value)),
            "{lookup_key}"
        );
    }
    for (lookup_key, value) in [
        ("upscaler_mode", "balanced"),
        ("directional_shadow_quality", "high"),
        ("local_shadow_quality", "medium"),
        ("reflection_quality", "high"),
    ] {
        assert_eq!(
            ps5_doc.get("graphics", lookup_key),
            Some(&VeloValue::from(value)),
            "{lookup_key}"
        );
    }
    let mut high_doc = ps5_doc.clone();
    high_doc.set("graphics", "rr_raw", VeloValue::Bool(true));
    high_doc.set("graphics", "rt_ultra", "max");
    apply_preset(&mut high_doc, high);
    for document in [&ps5_doc, &high_doc] {
        assert_eq!(
            document.get("graphics", "rr_raw"),
            Some(&VeloValue::Bool(true))
        );
        assert_eq!(
            document.get("graphics", "rt_ultra"),
            Some(&VeloValue::from("crisp"))
        );
    }

    let rank = |section: &str, lookup_key: &str, document: &VeloDoc| -> f64 {
        let val = document
            .get(section, lookup_key)
            .unwrap_or_else(|| panic!("missing {section}.{lookup_key} in preset"));
        if section == "raw_block" {
            let raw_value = RAW_BLOCK_REGISTRY
                .iter()
                .find(|raw_block_registry| raw_block_registry.key == lookup_key)
                .unwrap();
            if raw_value.kind == BlockKind::Bool {
                return if val.as_bool().unwrap() { 1.0 } else { 0.0 };
            }
            let contents = val.scalar_text().unwrap();
            raw_value
                .choices
                .iter()
                .find(|choice| choice.text.eq_ignore_ascii_case(&contents))
                .unwrap()
                .value
        } else {
            let definition = REGISTRY
                .iter()
                .find(|registry| registry.section == section && registry.key == lookup_key)
                .unwrap();
            let Kind::Enum(choices) = definition.kind else {
                panic!("expected enum for {section}.{lookup_key}");
            };
            let contents = val.scalar_text().unwrap();
            choices
                .iter()
                .find(|choice| choice.text.eq_ignore_ascii_case(&contents))
                .unwrap()
                .value
        }
    };

    for (section, lookup_key) in [
        ("raw_block", "lighting_quality"),
        ("raw_block", "rt_directional_shadows"),
        ("raw_block", "rt_lod_light_shadows"),
        ("raw_block", "rt_dynamic_shadows"),
        ("raw_block", "global_illumination_quality"),
        ("graphics", "reflection_quality"),
        ("raw_block", "mirror_quality"),
        ("raw_block", "shadow_alpha_tinted_shadows"),
        ("raw_block", "map_msaa"),
        ("raw_block", "directional_screen_space_shadow_quality"),
    ] {
        let p_value = rank(section, lookup_key, &ps5_doc);
        let h_value = rank(section, lookup_key, &high_doc);
        assert!(
            h_value >= p_value,
            "High End PC downgraded {section}.{lookup_key}: ps5_pro={p_value} high_end_pc={h_value}"
        );
    }
    // Lower shift = higher texture resolution for decoration_resolution_shift.
    assert!(
        rank("raw_block", "decoration_resolution_shift", &high_doc)
            <= rank("raw_block", "decoration_resolution_shift", &ps5_doc)
    );
}

#[test]
fn migration_produces_100_percent_registry_valid_docs_and_strips_poison() {
    let mut doc = VeloDoc::parse(
        r#"
[display]
vsync = true
sync_interval = 0

[graphics]
graphics_preset = "ultra"
mfg_unlocker = true
fg_backend = "skodar"

[raw_block]
async_compute_enabled = "true"
damage_models_enabled = "false"
map_msaa = "on"
vrs_enabled = "off"
rt_lod_light_shadows = "true"
rt_dynamic_shadows = "false"
shadow_alpha_tinted_shadows = "true"
shadow_long_shadows = "false"
shadow_particle_shadows = "true"
transfer_queues_enabled = "false"
volumetrics_raymarch_resolution_unclamped = "true"
water_reflection_ssr = "false"
"#,
    );
    let summary = migrate_in_place(&mut doc);
    assert!(
        summary
            .removed_retired
            .contains(&"display.sync_interval".to_owned()),
        "{summary:?}"
    );
    assert_eq!(doc.get("display", "sync_interval"), None);
    assert_eq!(
        doc.get("meta", "profile"),
        Some(&VeloValue::from("high_end_pc"))
    );
    assert_eq!(
        doc.get("graphics", "mfg_unlocker"),
        Some(&VeloValue::from("auto"))
    );
    assert_eq!(
        doc.get("graphics", "fg_backend"),
        Some(&VeloValue::from("dlss_streamline"))
    );
    assert!(!setting(SettingId::FgBackend).accepts("skodar"));
    assert_eq!(
        FgBackend::from_token("skodar"),
        Some(FgBackend::DlssStreamline)
    );
    assert_eq!(FgBackend::parse("Skodar"), Some(FgBackend::DlssStreamline));
    assert_eq!(FgBackend::DlssStreamline.label(), "Streamline (Skodar)");
    assert_eq!(FgBackend::parse("mvfg"), Some(FgBackend::Mvfg));
    assert_eq!(FgBackend::Mvfg.label(), "MVFG");

    // Every BlockKind::Bool in [raw_block] must be normalized to native VeloValue::Bool.
    for raw in RAW_BLOCK_REGISTRY
        .iter()
        .filter(|raw_block_registry| raw_block_registry.kind == BlockKind::Bool)
    {
        assert!(
            matches!(doc.get("raw_block", raw.key), Some(VeloValue::Bool(_))),
            "raw_block.{} was not normalized to Bool: {:?}",
            raw.key,
            doc.get("raw_block", raw.key)
        );
    }

    // Every REGISTRY key present in the migrated doc must be accepted by REGISTRY.
    for definition in REGISTRY {
        if let Some(contents) = doc
            .get(definition.section, definition.key)
            .and_then(VeloValue::scalar_text)
        {
            assert!(
                definition.accepts(&contents),
                "migrated {}.{} = {contents} rejected by REGISTRY",
                definition.section,
                definition.key
            );
        }
    }

    // Second migration is strictly idempotent.
    assert_eq!(migrate_in_place(&mut doc), MigrationReport::default());
}

#[test]
fn normalize_caps_and_probe_install_dlls_resolve_all_5_caps_divergences() {
    let folder = std::env::temp_dir().join(format!("velo-core-caps-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    let bin = folder.join("bin");
    let sl = bin.join("streamline");
    fs::create_dir_all(&sl).unwrap();
    for library in [
        "sl.interposer.dll",
        "sl.common.dll",
        "sl.dlss_g.dll",
        "sl.reflex.dll",
        "sl.pcl.dll",
    ] {
        fs::write(sl.join(library), b"").unwrap();
    }
    // Put root-level mfg/winmm.dll (must NOT count!)
    fs::create_dir_all(folder.join("mfg")).unwrap();
    fs::write(folder.join("mfg/winmm.dll"), b"").unwrap();

    // Case 1: RTX 20 preserves Turing20 (never collapses to Ampere30)
    // Case 5: root-level mfg/winmm.dll is ignored
    let dlls = probe_install_dlls(&bin, None, None);
    let rtx20 = normalize_caps(&RawHardwareProbe {
        vendor_id: Some(0x10DE),
        nvidia_arch: Some(NvidiaArch::Turing20),
        vram_mib: 8192,
        hags_registry_value: Some(true),
        dlls,
        ..RawHardwareProbe::default()
    });
    assert_eq!(rtx20.gpu_vendor, GpuVendor::Nvidia);
    assert_eq!(rtx20.nvidia_arch, NvidiaArch::Turing20);
    assert!(rtx20.has_streamline_dll);
    assert!(!rtx20.has_mfg_unlocker_dll);

    // Putting winmm.dll in bin/mfg/ DOES count.
    fs::create_dir_all(bin.join("mfg")).unwrap();
    fs::write(bin.join("mfg/winmm.dll"), b"").unwrap();
    let rtx20_mfg = normalize_caps(&RawHardwareProbe {
        vendor_id: Some(0x10DE),
        nvidia_arch: Some(NvidiaArch::Turing20),
        vram_mib: 8192,
        hags_registry_value: Some(true),
        dlls: probe_install_dlls(&bin, None, None),
        ..RawHardwareProbe::default()
    });
    assert!(rtx20_mfg.has_mfg_unlocker_dll);

    // Case 4: missing sl.pcl.dll disables has_streamline_dll.
    fs::remove_file(sl.join("sl.pcl.dll")).unwrap();
    let no_pcl = normalize_caps(&RawHardwareProbe {
        vendor_id: Some(0x10DE),
        nvidia_arch: Some(NvidiaArch::Blackwell50),
        dlls: probe_install_dlls(&bin, None, None),
        ..RawHardwareProbe::default()
    });
    assert!(!no_pcl.has_streamline_dll);

    // Cases 2 & 3: DXGI probe failure (vendor_id: None) fails open to NVIDIA Blackwell,
    // while known non-NVIDIA vendor zeroes nvidia_arch to None.
    let failed_probe = normalize_caps(&RawHardwareProbe::default());
    assert_eq!(failed_probe.gpu_vendor, GpuVendor::Nvidia);
    assert_eq!(failed_probe.nvidia_arch, NvidiaArch::Blackwell50);
    assert!(failed_probe.hdr_capable && failed_probe.vrr_capable);

    let amd = normalize_caps(&RawHardwareProbe {
        vendor_id: Some(0x1002),
        nvidia_arch: Some(NvidiaArch::Ada40),
        ..RawHardwareProbe::default()
    });
    assert_eq!(amd.gpu_vendor, GpuVendor::Amd);
    assert_eq!(amd.nvidia_arch, NvidiaArch::None);
    assert!(!amd.has_mfg_unlocker_dll);

    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn probe_install_dlls_honors_custom_streamline_dir_and_dlss_path() {
    let folder = std::env::temp_dir().join(format!("velo-core-sl-override-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    let bin = folder.join("bin");
    let custom_sl = folder.join("custom-streamline");
    let custom_dlss = folder.join("custom-dlss");
    let empty_override = folder.join("empty-streamline");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&custom_sl).unwrap();
    fs::create_dir_all(&custom_dlss).unwrap();
    fs::create_dir_all(&empty_override).unwrap();

    let sl_dlls = [
        "sl.interposer.dll",
        "sl.common.dll",
        "sl.dlss_g.dll",
        "sl.reflex.dll",
        "sl.pcl.dll",
    ];
    for library in sl_dlls {
        fs::write(custom_sl.join(library), b"").unwrap();
        fs::write(custom_dlss.join(library), b"").unwrap();
    }
    fs::write(custom_dlss.join("nvngx_dlss.dll"), b"").unwrap();

    let capabilities_for = |dlls| {
        normalize_caps(&RawHardwareProbe {
            vendor_id: Some(0x10DE),
            nvidia_arch: Some(NvidiaArch::Blackwell50),
            dlls,
            ..RawHardwareProbe::default()
        })
    };

    // Without overrides, empty bin/ has no Streamline DLLs.
    assert!(!capabilities_for(probe_install_dlls(&bin, None, None)).has_streamline_dll);

    // Custom VELO_STREAMLINE_DIR with all 5 DLLs sets has_streamline_dll = true.
    assert!(
        capabilities_for(probe_install_dlls_with_overrides(
            &bin,
            Some(&custom_sl),
            None,
            None,
        ))
        .has_streamline_dll
    );

    // VELO_DLSS_PATH (directory or file inside directory) is searched when VELO_STREAMLINE_DIR is unset.
    assert!(
        capabilities_for(probe_install_dlls_with_overrides(
            &bin,
            None,
            Some(&custom_dlss),
            None,
        ))
        .has_streamline_dll
    );
    assert!(
        capabilities_for(probe_install_dlls_with_overrides(
            &bin,
            None,
            Some(&custom_dlss.join("nvngx_dlss.dll")),
            None,
        ))
        .has_streamline_dll
    );

    // Explicit VELO_STREAMLINE_DIR takes strict precedence over bin/streamline (matches slfg::dir_in).
    let bin_sl = bin.join("streamline");
    fs::create_dir_all(&bin_sl).unwrap();
    for library in sl_dlls {
        fs::write(bin_sl.join(library), b"").unwrap();
    }
    assert!(
        !capabilities_for(probe_install_dlls_with_overrides(
            &bin,
            Some(&empty_override),
            Some(&custom_dlss),
            None,
        ))
        .has_streamline_dll
    );

    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn comfort_toggles_are_user_personal_and_survive_preset_switches() {
    for identifier in [
        SettingId::MotionBlur,
        SettingId::MotionBlurScale,
        SettingId::DepthOfField,
        SettingId::Vignette,
        SettingId::AimVignette,
    ] {
        assert_eq!(
            setting(identifier).preset_scope,
            PresetScope::UserPersonal,
            "{identifier:?} must be UserPersonal so presets never override player comfort toggles"
        );
    }

    let high = BUILTIN_PRESETS
        .iter()
        .find(|builtin_preset| builtin_preset.name == "high_end_pc")
        .unwrap();
    let ps5 = BUILTIN_PRESETS
        .iter()
        .find(|builtin_preset| builtin_preset.name == "ps5_pro")
        .unwrap();

    let mut document = VeloDoc::new();
    apply_preset(&mut document, high);
    document.set("graphics", "vignette", VeloValue::Bool(false));
    document.set("graphics", "aim_vignette", VeloValue::Bool(false));
    document.set("graphics", "motion_blur", VeloValue::Bool(false));
    document.set("graphics", "motion_blur_scale", VeloValue::Float(0.5));
    document.set("graphics", "depth_of_field", VeloValue::Bool(false));
    assert_eq!(
        detect_active_preset(&document, &BUILTIN_PRESETS[..]),
        "high_end_pc"
    );

    apply_preset(&mut document, ps5);
    assert_eq!(
        detect_active_preset(&document, &BUILTIN_PRESETS[..]),
        "ps5_pro"
    );
    assert_eq!(
        document.get("graphics", "vignette"),
        Some(&VeloValue::Bool(false))
    );
    assert_eq!(
        document.get("graphics", "aim_vignette"),
        Some(&VeloValue::Bool(false))
    );
    assert_eq!(
        document.get("graphics", "motion_blur"),
        Some(&VeloValue::Bool(false))
    );
    assert_eq!(
        document.get("graphics", "motion_blur_scale"),
        Some(&VeloValue::Float(0.5))
    );
    assert_eq!(
        document.get("graphics", "depth_of_field"),
        Some(&VeloValue::Bool(false))
    );

    apply_preset(&mut document, high);
    assert_eq!(
        detect_active_preset(&document, &BUILTIN_PRESETS[..]),
        "high_end_pc"
    );
    assert_eq!(
        document.get("graphics", "vignette"),
        Some(&VeloValue::Bool(false))
    );
    assert_eq!(
        document.get("graphics", "motion_blur"),
        Some(&VeloValue::Bool(false))
    );
}

#[test]
fn resolve_pipeline_intent_covers_all_10_env_override_divergences() {
    let base = VeloDoc::parse(
        "[graphics]\nupscaler = \"dlss\"\nfg_backend = \"auto\"\nfg_multiplier = \"2x\"\nlatency_mode = \"reflex\"\n",
    );
    let run = |pairs: &[(&str, &str)]| {
        resolve_pipeline_intent(&base, |name| {
            pairs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| (*v).to_owned())
        })
    };

    // 1 & 2: VELO_UPSCALER=0 and VELO_UPSCALER=false -> Off
    assert_eq!(run(&[("VELO_UPSCALER", "0")]).upscaler, Upscaler::Off);
    assert_eq!(run(&[("VELO_UPSCALER", "false")]).upscaler, Upscaler::Off);

    // 3 & 4: VELO_FG_BACKEND=sl -> DlssStreamline, native -> DlssNgx, skodar -> DlssStreamline
    assert_eq!(
        run(&[("VELO_FG_BACKEND", "sl")]).fg_backend,
        FgBackend::DlssStreamline
    );
    assert_eq!(
        run(&[("VELO_FG_BACKEND", "native")]).fg_backend,
        FgBackend::DlssNgx
    );
    assert_eq!(
        run(&[("VELO_FG_BACKEND", "skodar")]).fg_backend,
        FgBackend::DlssStreamline
    );

    // 5: VELO_FRAME_GENERATOR records canonical env var name in overridden_keys
    let fg_gen = run(&[("VELO_FRAME_GENERATOR", "fsr")]);
    assert_eq!(fg_gen.fg_backend, FgBackend::Fsr);
    assert!(fg_gen.overridden_keys.contains("VELO_FRAME_GENERATOR"));

    // 6: VELO_FRAME_GENERATION=1 -> Off (1x = no generated frames)
    assert_eq!(
        run(&[("VELO_FRAME_GENERATION", "1")]).fg_multiplier,
        FgMultiplier::Off
    );

    // 7, 8, 9, 10: VELO_FRAME_WARP=yes and =2 -> FrameWarp + VELO_FRAME_WARP in overridden_keys
    for value in ["yes", "2"] {
        let warp = run(&[("VELO_FRAME_WARP", value)]);
        assert_eq!(warp.latency_mode, LatencyMode::FrameWarp, "val={value}");
        assert!(
            warp.overridden_keys.contains("VELO_FRAME_WARP"),
            "val={value}"
        );
    }

    // Forced env VELO_MFG_UNLOCKER=1 still maps to MfgUnlocker::On
    assert_eq!(
        run(&[("VELO_MFG_UNLOCKER", "1")]).mfg_unlocker,
        MfgUnlocker::On
    );
    // Retired Skodar via env or TOML still requires Reflex in resolve_pipeline!
    let skodar_intent = run(&[("VELO_FG_BACKEND", "skodar"), ("VELO_REFLEX", "off")]);
    let effective = resolve_pipeline(&skodar_intent, &hardware()[0]);
    assert_eq!(effective.fg_backend, FgBackend::DlssStreamline);
    assert_eq!(effective.latency.effective, "reflex");
}

#[test]
fn quality_presets_keep_the_manual_card_budget() {
    let mut document = VeloDoc::parse("[graphics]\ncard_budget = 6144\n");
    for preset in BUILTIN_PRESETS.iter() {
        apply_preset(&mut document, preset);
        assert_eq!(
            document.get("graphics", "card_budget"),
            Some(&VeloValue::Int(6144)),
            "{}",
            preset.name
        );
    }
}

#[test]
fn rr_raw_registry_bounds_and_low_spec_export_import_roundtrip() {
    let rr_raw = setting(SettingId::RrRaw);
    assert_eq!(rr_raw.section, "graphics");
    assert_eq!(rr_raw.key, "rr_raw");
    assert_eq!(rr_raw.label, "Beer RR (Raw Reflections)");
    assert_eq!(rr_raw.when, When::Restart);
    assert_eq!(rr_raw.surface, Surface::Both);
    assert_eq!(rr_raw.preset_scope, PresetScope::Quality);
    assert_eq!(rr_raw.kind, Kind::Bool);
    assert_eq!(rr_raw.default, "off");
    assert_eq!(rr_raw.backend, Backend::Engine("VELO_RR_RAW"));

    // Aligned bounds checks
    assert!(setting(SettingId::CardBudget).accepts("65536"));
    assert!(!setting(SettingId::CardBudget).accepts("65537"));
    assert!(setting(SettingId::StreamBudget).accepts("65536"));
    assert!(!setting(SettingId::StreamBudget).accepts("65537"));
    assert!(setting(SettingId::HdrPaperWhite).accepts("500"));
    assert!(!setting(SettingId::HdrPaperWhite).accepts("501"));
    assert!(setting(SettingId::HdrPeakNits).accepts("10000"));
    assert!(setting(SettingId::VramLimit).accepts("95"));
    assert_eq!(
        setting(SettingId::VramLimit).backend,
        Backend::Engine("VELO_CARD_BUDGET_PERCENT")
    );
    assert_eq!(
        setting(SettingId::CardBudget).preset_scope,
        PresetScope::UserPersonal
    );

    // The low-spec preset round-trips its memory settings and the explicit Beer RR choice.
    let low = BUILTIN_PRESETS
        .iter()
        .find(|builtin_preset| builtin_preset.name == "low_spec_8gb")
        .unwrap();
    let mut source = VeloDoc::new();
    apply_preset(&mut source, low);
    source.set("graphics", "rr_raw", VeloValue::Bool(true));

    let exported = export_preset(&source, "My 8GB");
    let imported = import_preset(&exported).unwrap();
    assert!(
        imported.stripped_keys.is_empty(),
        "{:?}",
        imported.stripped_keys
    );
    assert_eq!(
        imported.preset.settings.get("meta", "console"),
        Some(&VeloValue::from("series-s"))
    );
    assert_eq!(
        imported.preset.settings.get("graphics", "low_memory"),
        Some(&VeloValue::from("on"))
    );
    assert_eq!(
        imported.preset.settings.get("graphics", "vram_limit"),
        Some(&VeloValue::from("85"))
    );
    assert_eq!(
        imported.preset.settings.get("graphics", "ui_half"),
        Some(&VeloValue::from("default"))
    );
    assert_eq!(
        imported.preset.settings.get("graphics", "stream_budget"),
        Some(&VeloValue::Int(3600))
    );
    assert_eq!(
        imported.preset.settings.get("graphics", "rr_raw"),
        Some(&VeloValue::Bool(true))
    );
}

fn builtin_preset(name: &str) -> &'static Preset {
    BUILTIN_PRESETS
        .iter()
        .find(|preset| preset.name == name)
        .unwrap()
}

const PERSONAL: &str =
    "[controls]\nfirst_person_fov = 90\nkbm_enabled = false\n[ui]\nperf_overlay = \"medium\"\n";

#[test]
fn builtin_preset_scrubs_misplaced_quality_keys_from_raw_block_and_keeps_personal_ones() {
    let low = builtin_preset("low_spec_8gb");
    let mut document = VeloDoc::parse(&format!(
        "{PERSONAL}[raw_block]\nreflection_quality = \"ultra\"\nvolumetrics_quality = \"ultra\"\ntexture_quality = \"ultra\"\nnot_a_title_field = 3\n"
    ));
    apply_preset(&mut document, low);

    let mut expected = VeloDoc::parse(PERSONAL);
    apply_preset(&mut expected, low);
    assert_eq!(document, expected);
    assert_eq!(document.section("raw_block").count(), 0);
    for (section, lookup_key) in [
        ("graphics", "reflection_quality"),
        ("graphics", "volumetrics_quality"),
    ] {
        assert_eq!(
            document.get(section, lookup_key),
            None,
            "{section}.{lookup_key}"
        );
    }
    assert_eq!(
        document.get("controls", "first_person_fov"),
        Some(&VeloValue::Int(90))
    );
    assert_eq!(
        document.get("controls", "kbm_enabled"),
        Some(&VeloValue::Bool(false))
    );
    assert_eq!(
        document.get("ui", "perf_overlay"),
        Some(&VeloValue::from("medium"))
    );
    assert_eq!(
        detect_active_preset(&document, &BUILTIN_PRESETS[..]),
        "low_spec_8gb"
    );
}

#[test]
fn builtin_preset_keeps_misplaced_personal_title_fields_by_rehoming_them() {
    let low = builtin_preset("low_spec_8gb");
    let mut document = VeloDoc::parse(
        "[raw_block]\nmotion_blur = false\ngamma = 20\nreflection_quality = \"ultra\"\n",
    );
    apply_preset(&mut document, low);

    let mut expected = VeloDoc::parse("[graphics]\nmotion_blur = false\n[display]\ngamma = 20\n");
    apply_preset(&mut expected, low);
    assert_eq!(document, expected);
    assert_eq!(
        document.get("graphics", "motion_blur"),
        Some(&VeloValue::Bool(false))
    );
    assert_eq!(document.get("display", "gamma"), Some(&VeloValue::Int(20)));
}

#[test]
fn imported_preset_leaves_the_raw_block_table_alone() {
    let mut document =
        VeloDoc::parse("[raw_block]\ntexture_quality = \"ultra\"\nnot_a_title_field = 3\n");
    let earlier = document.clone();
    apply_preset(
        &mut document,
        &Preset::new("mine", VeloDoc::parse("[graphics]\nupscaler = \"dlss\"\n")),
    );
    assert_eq!(
        document.section("raw_block").collect::<Vec<_>>(),
        earlier.section("raw_block").collect::<Vec<_>>()
    );
}

#[test]
fn migration_rehomes_misplaced_raw_block_title_fields_unless_the_canonical_key_is_set() {
    let mut document = VeloDoc::parse(
        "[graphics]\nvolumetrics_quality = \"low\"\n[raw_block]\nreflection_quality = \"ultra\"\nvolumetrics_quality = \"ultra\"\ntexture_quality = \"high\"\n",
    );
    let summary = migrate_in_place(&mut document);

    let expected = VeloDoc::parse(
        "[graphics]\nvolumetrics_quality = \"low\"\nreflection_quality = \"ultra\"\n[raw_block]\ntexture_quality = \"high\"\n",
    );
    assert_eq!(document, expected);
    assert_eq!(
        summary.moved_keys,
        vec!["raw_block.reflection_quality".to_owned()]
    );
    assert_eq!(
        summary.removed_duplicates,
        vec!["raw_block.volumetrics_quality".to_owned()]
    );
    assert_eq!(migrate_in_place(&mut document), MigrationReport::default());
}

#[test]
fn an_explicit_other_frame_generator_ignores_an_inherited_xess_fg() {
    let base = VeloDoc::parse(
        "[graphics]\nupscaler = \"dlss\"\nfg_backend = \"auto\"\nfg_multiplier = \"2x\"\nlatency_mode = \"reflex\"\n",
    );
    let run = |pairs: &[(&str, &str)]| {
        resolve_pipeline_intent(&base, |name| {
            pairs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| (*v).to_owned())
        })
    };
    for (variable, value, backend) in [
        ("VELO_FG_BACKEND", "fsr", FgBackend::Fsr),
        ("VELO_FG_BACKEND", "dlss_ngx", FgBackend::DlssNgx),
        ("VELO_FG_BACKEND", "ngx", FgBackend::DlssNgx),
        ("VELO_FG_BACKEND", "streamline", FgBackend::DlssStreamline),
        ("VELO_FG_BACKEND", "off", FgBackend::Off),
        ("VELO_FG_BACKEND", "0", FgBackend::Off),
        ("VELO_FG_BACKEND", "false", FgBackend::Off),
        ("VELO_FRAME_GENERATOR", "fsr", FgBackend::Fsr),
    ] {
        let intent = run(&[(variable, value), ("VELO_XESS_FG", "3")]);
        assert_eq!(intent.fg_backend, backend, "{variable}={value}");
        assert_eq!(intent.fg_multiplier, FgMultiplier::X2, "{variable}={value}");
        assert!(
            !intent.overridden_keys.contains("VELO_XESS_FG"),
            "{variable}={value}"
        );
        let effective = resolve_pipeline(&intent, &hardware()[0]);
        assert_ne!(effective.fg_backend, FgBackend::Xess, "{variable}={value}");
    }
    let xess = run(&[("VELO_FG_BACKEND", "xess"), ("VELO_XESS_FG", "3")]);
    assert_eq!(
        (xess.fg_backend, xess.fg_multiplier),
        (FgBackend::Xess, FgMultiplier::X3)
    );
    let auto = run(&[("VELO_FG_BACKEND", "auto"), ("VELO_XESS_FG", "3")]);
    assert_eq!(auto.fg_multiplier, FgMultiplier::X3);
    let inherited = run(&[("VELO_XESS_FG", "2")]);
    assert_eq!(inherited.fg_backend, FgBackend::Xess);
}

#[test]
fn reflex_frame_warp_with_frame_warp_switched_off_is_plain_reflex_and_keeps_legacy_mfg() {
    let base = VeloDoc::parse(
        "[graphics]\nupscaler = \"dlss\"\nfg_backend = \"dlss_streamline\"\nfg_multiplier = \"4x\"\nlatency_mode = \"reflex\"\n",
    );
    let run = |pairs: &[(&str, &str)]| {
        resolve_pipeline_intent(&base, |name| {
            pairs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| (*v).to_owned())
        })
    };
    let ada = hardware()[1];
    for off in ["off", "0", "false", "OFF"] {
        let intent = run(&[("VELO_REFLEX", "frame_warp"), ("VELO_FRAME_WARP", off)]);
        assert_eq!(intent.latency_mode, LatencyMode::Reflex, "{off}");
        let effective = resolve_pipeline(&intent, &ada);
        assert_eq!(effective.latency.effective, "reflex", "{off}");
        assert_eq!(effective.fg_multiplier, FgMultiplier::X4, "{off}");
        assert_eq!(effective.mfg_unlocker.effective, "on", "{off}");
        assert_eq!(effective.frame_warp.effective, "off", "{off}");
    }
    let warp = run(&[("VELO_REFLEX", "frame_warp")]);
    assert_eq!(warp.latency_mode, LatencyMode::FrameWarp);
    assert_eq!(resolve_pipeline(&warp, &ada).mfg_unlocker.effective, "off");
}
