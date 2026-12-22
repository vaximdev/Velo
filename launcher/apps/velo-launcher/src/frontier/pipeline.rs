use super::*;
use crate::mfg_unlocker;
use std::env;
use velo_settings_core::{
    pipeline::{
        self, EffectivePipeline, FeatureStatus, FeatureTruth, FixPatch, NvidiaArch, PipelineIntent,
        RawHardwareProbe, SystemCaps,
    },
    registry::{Backend, SettingDef, SettingId, setting},
    toml::VeloDoc,
};

pub fn override_names(definition: &SettingDef) -> impl Iterator<Item = &str> {
    use SettingId::*;
    let aliases: &[&str] = match definition.id {
        RayReconstruction => &["VELO_DLSS_RR"],
        FgBackend => &["VELO_FRAME_GENERATOR", "VELO_XESS_FG"],
        FgMultiplier => &["VELO_XESS_FG"],
        LatencyMode => &["VELO_FRAME_WARP"],
        FrameRate => &["VELO_FRAME_RATE"],
        SyncInterval => &["VELO_SYNC_INTERVAL"],
        SoftShadows => &["VELO_SOFT_SHADOWS_LOW"],
        Monitor => &["VELO_MONITOR"],
        Movies => &["VELO_MOVIES"],
        UltimateEdition | ViceCityPack | ExtraIds => &["VELO_OWNED"],
        LowMemory => &["VELO_LOW_MEMORY"],
        PrewarmTier => &["VELO_PREWARM_TIER"],
        VramLimit => &["VELO_VRAM_LIMIT"],
        ShaderReplace => &["VELO_SHADER_REPLACE"],
        UiHalf => &["VELO_UI_HALF"],
        _ => &[],
    };
    let backend = match definition.backend {
        Backend::Engine(name) if name.starts_with("VELO_") => Some(name),
        _ => None,
    };
    backend.into_iter().chain(aliases.iter().copied())
}

pub fn override_for<'a>(definition: &SettingDef, overrides: &'a Map<String>) -> Option<&'a str> {
    override_names(definition).find_map(|name| {
        overrides
            .keys()
            .find(|lookup_key| lookup_key.trim().eq_ignore_ascii_case(name))
            .map(String::as_str)
    })
}

fn environment(overrides: &Map<String>, name: &str) -> Option<String> {
    overrides
        .iter()
        .find(|(lookup_key, _)| lookup_key.trim().eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
}

fn override_path(root: &Path, overrides: &Map<String>, name: &str) -> Option<PathBuf> {
    if let Some((_, value)) = overrides
        .iter()
        .find(|(lookup_key, _)| lookup_key.trim().eq_ignore_ascii_case(name))
    {
        let value = value.trim();
        return (!value.is_empty()).then(|| root.join(value));
    }
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(|value| root.join(value))
}

/// Overlay explicit environment settings on a temporary document using the canonical core resolver.
pub fn pipeline_intent(document: &VeloDoc, overrides: &Map<String>) -> PipelineIntent {
    pipeline::resolve_pipeline_intent(document, |name| {
        overrides
            .iter()
            .find(|(lookup_key, _)| lookup_key.trim().eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    })
}

fn rtx_arch(hardware: &discover::Hardware) -> Option<NvidiaArch> {
    match hardware.arch_name() {
        "blackwell" => Some(NvidiaArch::Blackwell50),
        "ada" => Some(NvidiaArch::Ada40),
        "ampere" => Some(NvidiaArch::Ampere30),
        "turing" => Some(NvidiaArch::Turing20),
        _ => None,
    }
}

pub fn rtx_capable(hardware: &discover::Hardware) -> bool {
    hardware.vendor == Some(0x10de) && rtx_arch(hardware).is_some()
}

pub fn system_caps(root: &Path, hardware: &discover::Hardware, config: &VeloConfig) -> SystemCaps {
    let monitor = environment(&config.overrides, "VELO_MONITOR");
    let monitor = monitor.as_deref().unwrap_or(&config.display.monitor);
    let streamline_override = override_path(root, &config.overrides, "VELO_STREAMLINE_DIR");
    let dlss_override = override_path(root, &config.overrides, "VELO_DLSS_PATH");
    let nr_override = override_path(root, &config.overrides, "VELO_DLSS_NR_PATH")
        .or_else(|| override_path(root, &config.overrides, "VELO_DLSS_NR_DIR"));
    let dlls = pipeline::probe_install_dlls_with_overrides(
        &root.join("bin"),
        streamline_override.as_deref(),
        dlss_override.as_deref(),
        nr_override.as_deref(),
    );
    pipeline::normalize_caps(&RawHardwareProbe {
        vendor_id: hardware.vendor,
        nvidia_arch: rtx_arch(hardware),
        vram_mib: hardware
            .dedicated_mib
            .and_then(|this_dedicated_mib| this_dedicated_mib.try_into().ok())
            .unwrap_or_default(),
        hags_registry_value: hardware.hags_enabled,
        is_windows_11_or_newer: hardware.is_windows_11_or_newer,
        dlls,
        hdr_capable: hardware.selected_hdr_capable(monitor),
        vrr_capable: hardware.vrr_supported,
        refresh_hz: hardware.selected_refresh(monitor),
    })
}

pub fn effective_pipeline(
    root: &Path,
    config: &VeloConfig,
    hardware: &discover::Hardware,
) -> EffectivePipeline {
    pipeline::resolve_pipeline(
        &pipeline_intent(&config.document(), &config.overrides),
        &system_caps(root, hardware, config),
    )
}

pub(super) fn bootstrap_mfg_unlocker(
    root: &Path,
    config: &VeloConfig,
    hw: &discover::Hardware,
    effective: &EffectivePipeline,
    variables: &mut Map<String>,
) {
    // Supply the external proxy's startup flags on RTX cards that need it for 2x and up.
    if !config.mods.clean_launch
        && hw.vendor == Some(0x10de)
        && matches!(
            rtx_arch(hw),
            Some(NvidiaArch::Ampere30 | NvidiaArch::Turing20)
        )
        && effective.fg_backend == pipeline::FgBackend::DlssStreamline
        && effective.mfg_unlocker.effective == "on"
        && environment(&config.overrides, "VELO_MFG_UNLOCKER_DLL").is_none()
        && mfg_unlocker::installed_mfg_unlockers(root).next().is_some()
    {
        variables.insert("VELO_MFG_UNLOCKER".into(), "1".into());
        if override_for(setting(SettingId::FgBackend), &config.overrides).is_none() {
            variables.insert("VELO_FG_BACKEND".into(), "streamline".into());
        }
    }
}

pub fn beer_rr_requested(document: &VeloDoc) -> bool {
    document
        .get("graphics", "rr_raw")
        .and_then(|value| value.as_bool())
        == Some(true)
}

/// True when Beer RR is requested and DLSS Ray Reconstruction resolved on for this hardware.
pub fn beer_rr_active(document: &VeloDoc, effective: &EffectivePipeline) -> bool {
    beer_rr_requested(document)
        && effective.upscaler.effective == "dlss"
        && effective.ray_reconstruction.effective == "on"
}

pub fn pipeline_features(
    effective_pipeline: &EffectivePipeline,
) -> [(&'static str, &'static str, &FeatureTruth); 8] {
    [
        ("upscaler", "Upscaler", &effective_pipeline.upscaler),
        (
            "ray_reconstruction",
            "Ray Reconstruction",
            &effective_pipeline.ray_reconstruction,
        ),
        ("fg", "Frame generation", &effective_pipeline.frame_gen),
        (
            "mfg_unlocker",
            "MFG Unlocker",
            &effective_pipeline.mfg_unlocker,
        ),
        (
            "dlss_nr",
            "DLSS 5 Neural Rendering",
            &effective_pipeline.dlss5_nr,
        ),
        ("latency_mode", "Latency mode", &effective_pipeline.latency),
        ("frame_warp", "Frame Warp", &effective_pipeline.frame_warp),
        ("hdr", "HDR", &effective_pipeline.hdr),
    ]
}

pub(super) fn pipeline_guardrails(
    pipeline: &EffectivePipeline,
    config: &VeloConfig,
) -> Vec<Guardrail> {
    pipeline_features(pipeline)
        .into_iter()
        .filter_map(|(identifier, feature, truth)| {
            if identifier == "latency_mode" && truth.status == pipeline.frame_warp.status {
                return None;
            }
            let (severity, detail, fix) = match &truth.status {
                FeatureStatus::Blocked { reason, fix } => {
                    (GuardrailSeverity::Conflict, reason.clone(), *fix)
                }
                FeatureStatus::Adjusted { reason } => {
                    (GuardrailSeverity::Warning, reason.clone(), None)
                }
                _ => return None,
            };
            let fixes = fix
                .filter(|patch| {
                    override_for(setting(fix_setting(*patch)), &config.overrides).is_none()
                })
                .map(|patch| GuardrailFix {
                    label: format!(
                        "Set {} to {}",
                        setting(fix_setting(patch)).label,
                        fix_value(patch)
                    ),
                    action: GuardrailFixAction::Pipeline(patch),
                })
                .into_iter()
                .collect();
            Some(Guardrail {
                id: identifier.into(),
                severity,
                title: feature.into(),
                detail,
                fixes,
            })
        })
        .collect()
}

fn fix_setting(patch: FixPatch) -> SettingId {
    use SettingId::*;
    match patch {
        FixPatch::SetUpscaler(_) => Upscaler,
        FixPatch::SetRayReconstruction(_) => RayReconstruction,
        FixPatch::SetFgBackend(_) => FgBackend,
        FixPatch::SetFgMultiplier(_) => FgMultiplier,
        FixPatch::SetMfgUnlocker(_) => MfgUnlocker,
        FixPatch::SetLatencyMode(_) => LatencyMode,
        FixPatch::SetDlssNr(_) => DlssNr,
        FixPatch::SetHdr(_) => Hdr,
    }
}

fn fix_value(patch: FixPatch) -> &'static str {
    match patch {
        FixPatch::SetUpscaler(set_upscaler) => set_upscaler.as_str(),
        FixPatch::SetFgBackend(set_fg_backend) => set_fg_backend.as_str(),
        FixPatch::SetFgMultiplier(set_fg_multiplier) => set_fg_multiplier.as_str(),
        FixPatch::SetMfgUnlocker(set_mfg_unlocker) => set_mfg_unlocker.as_str(),
        FixPatch::SetLatencyMode(set_latency_mode) => set_latency_mode.as_str(),
        FixPatch::SetRayReconstruction(v) | FixPatch::SetDlssNr(v) | FixPatch::SetHdr(v) => {
            if v {
                "on"
            } else {
                "off"
            }
        }
    }
}

pub(super) fn apply_pipeline_fix(config: &mut VeloConfig, patch: FixPatch) {
    config.edit_document(|document| {
        let mut intent = PipelineIntent::from_velo(document);
        pipeline::apply_fix(&mut intent, &patch);
        let switch = |value| if value { "on" } else { "off" };
        let value = match patch {
            FixPatch::SetUpscaler(_) => intent.upscaler.as_str(),
            FixPatch::SetRayReconstruction(_) => switch(intent.ray_reconstruction),
            FixPatch::SetFgBackend(_) => intent.fg_backend.as_str(),
            FixPatch::SetFgMultiplier(_) => intent.fg_multiplier.as_str(),
            FixPatch::SetMfgUnlocker(_) => intent.mfg_unlocker.as_str(),
            FixPatch::SetLatencyMode(_) => intent.latency_mode.as_str(),
            FixPatch::SetDlssNr(_) => switch(intent.dlss_nr),
            FixPatch::SetHdr(_) => switch(intent.hdr),
        };
        let definition = setting(fix_setting(patch));
        document.set(definition.section, definition.key, value);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use velo_settings_core::{
        pipeline::{FgBackend, FgMultiplier, GpuVendor, LatencyMode, Upscaler},
        toml::VeloValue,
    };

    #[test]
    fn rtx_20_and_30_need_the_mfg_unlocker_from_2x_and_rtx_40_from_3x() {
        use pipeline::{MfgUnlocker, resolve_pipeline};
        let rtx = |nvidia_arch, has_mfg_unlocker_library| SystemCaps {
            gpu_vendor: GpuVendor::Nvidia,
            nvidia_arch,
            vram_mib: 8192,
            hags_enabled: true,
            has_streamline_dll: true,
            has_dlssg_dll: true,
            has_mfg_unlocker_dll: has_mfg_unlocker_library,
            has_xess_fg_dll: true,
            has_dlss5_fp8: true,
            has_dlss5_fp16: true,
            hdr_capable: true,
            vrr_capable: true,
            refresh_hz: Some(144),
        };
        let ask =
            |fg_backend, fg_multiplier, mfg_unlocker, latency_mode, capabilities: &SystemCaps| {
                resolve_pipeline(
                    &PipelineIntent {
                        fg_backend,
                        fg_multiplier,
                        mfg_unlocker,
                        latency_mode,
                        ..PipelineIntent::default()
                    },
                    capabilities,
                )
            };
        let reflex = LatencyMode::Reflex;
        for arch in [NvidiaArch::Ampere30, NvidiaArch::Turing20] {
            let with_library = rtx(arch, true);
            let bare = rtx(arch, false);
            for backend in [FgBackend::Auto, FgBackend::DlssStreamline] {
                for multiplier in [FgMultiplier::X2, FgMultiplier::X3, FgMultiplier::X4] {
                    let enabled = ask(
                        backend,
                        multiplier,
                        MfgUnlocker::Auto,
                        reflex,
                        &with_library,
                    );
                    assert_eq!(enabled.fg_backend, FgBackend::DlssStreamline, "{arch:?}");
                    assert_eq!(enabled.fg_multiplier, multiplier, "{arch:?}");
                    assert_eq!(
                        enabled.mfg_unlocker.effective, "on",
                        "{arch:?} {backend:?} {multiplier:?}"
                    );
                }
            }

            for (latency, capabilities) in
                [(reflex, &bare), (LatencyMode::FrameWarp, &with_library)]
            {
                let auto = ask(
                    FgBackend::Auto,
                    FgMultiplier::X2,
                    MfgUnlocker::Auto,
                    latency,
                    capabilities,
                );
                assert_eq!(auto.fg_backend, FgBackend::Fsr, "{arch:?} {latency:?}");
                assert_eq!(auto.fg_multiplier, FgMultiplier::X2);
                assert_eq!(auto.mfg_unlocker.effective, "off");
            }
            for (multiplier, unlocker, capabilities) in [
                (FgMultiplier::X2, MfgUnlocker::Auto, &bare),
                (FgMultiplier::X3, MfgUnlocker::Auto, &bare),
                (FgMultiplier::X2, MfgUnlocker::On, &bare),
                (FgMultiplier::X2, MfgUnlocker::Off, &with_library),
            ] {
                let blocked = ask(
                    FgBackend::DlssStreamline,
                    multiplier,
                    unlocker,
                    reflex,
                    capabilities,
                );
                assert_eq!(
                    blocked.fg_backend,
                    FgBackend::Off,
                    "{arch:?} {multiplier:?}"
                );
                assert_eq!(blocked.fg_multiplier, FgMultiplier::Off);
                assert_ne!(blocked.mfg_unlocker.effective, "on");
                assert!(
                    matches!(
                        blocked.frame_gen.status,
                        FeatureStatus::Blocked {
                            fix: Some(FixPatch::SetFgMultiplier(FgMultiplier::Off)),
                            ..
                        }
                    ),
                    "{arch:?} {multiplier:?} {unlocker:?}: {:?}",
                    blocked.frame_gen
                );
            }
        }

        let ada = rtx(NvidiaArch::Ada40, true);
        let native = ask(
            FgBackend::DlssStreamline,
            FgMultiplier::X2,
            MfgUnlocker::Auto,
            reflex,
            &ada,
        );
        assert_eq!(native.fg_backend, FgBackend::DlssStreamline);
        assert_eq!(native.mfg_unlocker.effective, "off");
        let unlocked = ask(
            FgBackend::DlssStreamline,
            FgMultiplier::X3,
            MfgUnlocker::Auto,
            reflex,
            &ada,
        );
        assert_eq!(unlocked.mfg_unlocker.effective, "on");
    }

    #[test]
    fn unknown_hags_uses_the_windows_build_default() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let config = VeloConfig::default();
        let mut hardware = discover::Hardware::default();
        assert!(!system_caps(folder.path(), &hardware, &config).hags_enabled);
        hardware.is_windows_11_or_newer = true;
        assert!(system_caps(folder.path(), &hardware, &config).hags_enabled);
        hardware.hags_enabled = Some(false);
        assert!(!system_caps(folder.path(), &hardware, &config).hags_enabled);
        Ok(())
    }

    #[test]
    fn ada_has_builtin_mfg_and_only_bin_mfg_paths_are_detected() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let config = VeloConfig::default();
        let mut hardware = discover::Hardware {
            vendor: Some(0x10de),
            gpu: Some("GeForce RTX 4090".into()),
            ..Default::default()
        };
        assert!(system_caps(folder.path(), &hardware, &config).has_mfg_unlocker_dll);
        hardware.gpu = Some("GeForce RTX 3090".into());
        assert!(!system_caps(folder.path(), &hardware, &config).has_mfg_unlocker_dll);
        for relative in [
            "bin/mfg/winmm.dll",
            "bin/mfg/MFGUnlocker.dll",
            "bin/MFGUnlocker.dll",
        ] {
            let file = folder.path().join(relative);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(&file, [])?;
            assert!(
                system_caps(folder.path(), &hardware, &config).has_mfg_unlocker_dll,
                "{relative}"
            );
            fs::remove_file(file)?;
        }
        // Root-level mfg/ is intentionally NOT probed by the canonical bin/ layout.
        for ignored in ["mfg/winmm.dll", "mfg/MFGUnlocker.dll"] {
            let file = folder.path().join(ignored);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(&file, [])?;
            assert!(
                !system_caps(folder.path(), &hardware, &config).has_mfg_unlocker_dll,
                "{ignored} must not be probed"
            );
            fs::remove_file(file)?;
        }
        Ok(())
    }

    #[test]
    fn dlss_nr_standard_is_fp16_and_overrides_support_both_builds() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let mut config = VeloConfig::default();
        let hardware = discover::Hardware {
            vendor: Some(0x10de),
            gpu: Some("GeForce RTX 4090".into()),
            dedicated_mib: Some(24 * 1024),
            ..Default::default()
        };
        config.graphics.dlss_nr = true;
        let standard = root.join("bin/dlssnr/standard/nvngx_dlssnr.dll");
        fs::create_dir_all(standard.parent().unwrap())?;
        fs::write(&standard, [])?;
        let capabilities = system_caps(root, &hardware, &config);
        assert!(capabilities.has_dlss5_fp16 && !capabilities.has_dlss5_fp8);
        assert_eq!(
            effective_pipeline(root, &config, &hardware)
                .dlss5_nr
                .effective,
            "fp16"
        );
        assert_eq!(
            crate::nvidia::find_dlss_nr(root, "fp16")?
                .context("standard DLSS NR model")?
                .canonicalize()?,
            standard.canonicalize()?
        );

        let override_folder = root.join("Custom Model");
        fs::create_dir(&override_folder)?;
        let library = override_folder.join("nvngx_dlssnr.dll");
        fs::write(&library, [])?;
        config
            .overrides
            .insert("VELO_DLSS_NR_DIR".into(), "Custom Model".into());
        let capabilities = system_caps(root, &hardware, &config);
        assert!(capabilities.has_dlss5_fp8 && capabilities.has_dlss5_fp16);
        config.overrides.insert(
            "VELO_DLSS_NR_PATH".into(),
            "Custom Model/nvngx_dlssnr.dll".into(),
        );
        assert_eq!(
            crate::nvidia::dlss_nr_override(root, &config),
            Some(library)
        );
        Ok(())
    }

    #[test]
    fn display_probes_fail_open_and_streamline_requires_all_five_dlls_including_pcl() -> Result<()>
    {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let config = VeloConfig::default();
        let mut hardware = discover::Hardware::default();
        let streamline = root.join("bin/streamline");
        fs::create_dir_all(&streamline)?;
        fs::write(root.join("bin/nvngx_dlssg.dll"), [])?;
        for library in [
            "sl.interposer.dll",
            "sl.common.dll",
            "sl.dlss_g.dll",
            "sl.reflex.dll",
        ] {
            fs::write(streamline.join(library), [])?;
        }
        let capabilities = system_caps(root, &hardware, &config);
        assert!(capabilities.hdr_capable && capabilities.vrr_capable && capabilities.has_dlssg_dll);
        assert!(
            !capabilities.has_streamline_dll,
            "Streamline must stay unavailable until sl.pcl.dll is present"
        );

        hardware.monitors.push(discover::MonitorInfo {
            hdr_capable: Some(false),
            ..Default::default()
        });
        hardware.vrr_supported = Some(false);
        fs::write(streamline.join("sl.pcl.dll"), [])?;
        let capabilities = system_caps(root, &hardware, &config);
        assert!(
            !capabilities.hdr_capable
                && !capabilities.vrr_capable
                && capabilities.has_streamline_dll
        );
        Ok(())
    }

    #[test]
    fn canonical_vendor_fail_open_turing20_and_env_override_parsing() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let config = VeloConfig::default();

        // vendor_id == None fails open to NVIDIA Blackwell50.
        let unknown = discover::Hardware::default();
        let capabilities = system_caps(root, &unknown, &config);
        assert_eq!(capabilities.gpu_vendor, GpuVendor::Nvidia);
        assert_eq!(capabilities.nvidia_arch, NvidiaArch::Blackwell50);

        // RTX 20 preserves Turing20 (never collapsed into Ampere30).
        let rtx20 = discover::Hardware {
            vendor: Some(0x10de),
            gpu: Some("NVIDIA GeForce RTX 2080 Ti".into()),
            ..Default::default()
        };
        let capabilities = system_caps(root, &rtx20, &config);
        assert_eq!(capabilities.gpu_vendor, GpuVendor::Nvidia);
        assert_eq!(capabilities.nvidia_arch, NvidiaArch::Turing20);

        assert!(rtx_capable(&rtx20));

        for gpu in [
            "NVIDIA GeForce GTX 1650",
            "NVIDIA GeForce GTX 1660 Ti",
            "NVIDIA GeForce GTX 1660 SUPER",
        ] {
            let gtx16 = discover::Hardware {
                vendor: Some(0x10de),
                gpu: Some(gpu.into()),
                ..Default::default()
            };
            let capabilities = system_caps(root, &gtx16, &config);
            assert_eq!(capabilities.gpu_vendor, GpuVendor::Nvidia, "{gpu}");
            assert_eq!(capabilities.nvidia_arch, NvidiaArch::Older, "{gpu}");
            assert!(!rtx_capable(&gtx16), "{gpu}");
            let mut wants_rr = VeloConfig::default();
            wants_rr.edit_document(|doc| {
                doc.set("graphics", "upscaler", "dlss");
                doc.set("graphics", "ray_reconstruction", VeloValue::Bool(true));
                doc.set("graphics", "rr_raw", VeloValue::Bool(true));
            });
            let effective = effective_pipeline(root, &wants_rr, &gtx16);
            assert_ne!(effective.upscaler.effective, "dlss", "{gpu}");
            assert_ne!(effective.ray_reconstruction.effective, "on", "{gpu}");
            assert!(!beer_rr_active(&wants_rr.document(), &effective), "{gpu}");
        }

        // Non-NVIDIA zeroes nvidia_arch to None.
        let amd = discover::Hardware {
            vendor: Some(0x1002),
            gpu: Some("AMD Radeon RX 7900 XTX".into()),
            ..Default::default()
        };
        let capabilities = system_caps(root, &amd, &config);
        assert_eq!(capabilities.gpu_vendor, GpuVendor::Amd);
        assert_eq!(capabilities.nvidia_arch, NvidiaArch::None);

        // Canonical env-override parsing matches core resolve_pipeline_intent.
        let doc = VeloDoc::new();
        let overrides = Map::from([
            ("VELO_UPSCALER".into(), "0".into()),
            ("VELO_FG_BACKEND".into(), "skodar".into()),
            ("VELO_FRAME_GENERATION".into(), "1".into()),
            ("VELO_FRAME_WARP".into(), "yes".into()),
        ]);
        let intent = pipeline_intent(&doc, &overrides);
        assert_eq!(intent.upscaler, Upscaler::Off);
        assert_eq!(intent.fg_backend, FgBackend::DlssStreamline);
        assert_eq!(intent.fg_multiplier, FgMultiplier::Off);
        assert_eq!(intent.latency_mode, LatencyMode::FrameWarp);

        let overrides = Map::from([
            ("VELO_FG_BACKEND".into(), "sl".into()),
            ("VELO_FRAME_GENERATION".into(), "3".into()),
        ]);
        let intent = pipeline_intent(&doc, &overrides);
        assert_eq!(intent.fg_backend, FgBackend::DlssStreamline);
        assert_eq!(intent.fg_multiplier, FgMultiplier::X3);

        let overrides = Map::from([("VELO_FG_BACKEND".into(), "native".into())]);
        let intent = pipeline_intent(&doc, &overrides);
        assert_eq!(intent.fg_backend, FgBackend::DlssNgx);
        Ok(())
    }

    #[test]
    fn custom_streamline_dir_override_enables_has_streamline_dll() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let custom_sl = root.join("custom-streamline");
        fs::create_dir_all(&custom_sl)?;
        for library in [
            "sl.interposer.dll",
            "sl.common.dll",
            "sl.dlss_g.dll",
            "sl.reflex.dll",
            "sl.pcl.dll",
        ] {
            fs::write(custom_sl.join(library), [])?;
        }
        let hardware = discover::Hardware {
            vendor: Some(0x10de),
            gpu: Some("GeForce RTX 5090".into()),
            dedicated_mib: Some(32 * 1024),
            ..Default::default()
        };
        let mut config = VeloConfig::default();
        assert!(!system_caps(root, &hardware, &config).has_streamline_dll);
        config
            .overrides
            .insert("VELO_STREAMLINE_DIR".into(), "custom-streamline".into());
        assert!(system_caps(root, &hardware, &config).has_streamline_dll);
        Ok(())
    }
}
