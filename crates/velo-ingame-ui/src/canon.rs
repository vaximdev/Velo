use crate::settings::{Canon, SettingId};

pub(crate) const fn of(setting_id: SettingId) -> Option<&'static Canon> {
    match setting_id {
        SettingId::Upscaler => Some(&Canon {
            section: "graphics",
            key: "upscaler",
            tokens: &["dlss", "fsr", "xess", "off", "dlss", "dittosr"],
        }),
        SettingId::UpscaleQuality => Some(&Canon {
            section: "graphics",
            key: "upscaler_mode",
            tokens: &[
                "perf",
                "balanced",
                "quality",
                "ultra-quality",
                "native",
                "ultra-perf",
            ],
        }),
        SettingId::DlssPreset => Some(&Canon {
            section: "graphics",
            key: "dlss_preset",
            tokens: &["default", "j", "k", "l", "m"],
        }),
        SettingId::RayReconstruction => Some(&Canon {
            section: "graphics",
            key: "ray_reconstruction",
            tokens: &["off", "on"],
        }),
        SettingId::RrMode => Some(&Canon {
            section: "graphics",
            key: "rr_mode",
            tokens: &[
                "default",
                "native",
                "quality",
                "balanced",
                "perf",
                "ultra-perf",
            ],
        }),
        SettingId::FrameGen => Some(&Canon {
            section: "graphics",
            key: "fg_multiplier",
            tokens: &["off", "2x", "3x", "4x", "5x", "6x"],
        }),
        SettingId::Reflex => Some(&Canon {
            section: "graphics",
            key: "latency_mode",
            tokens: &["off", "reflex", "reflex_boost", "frame_warp"],
        }),
        SettingId::RtQuality => Some(&Canon {
            section: "graphics",
            key: "rt_ultra",
            tokens: &["off", "crisp", "max", "auto", "raw", "rr"],
        }),
        SettingId::Refresh => Some(&Canon {
            section: "display",
            key: "frame_rate",
            tokens: &["0", "30", "40", "60", "120", "240"],
        }),
        SettingId::Hdr => Some(&Canon {
            section: "display",
            key: "hdr",
            tokens: &["off", "on"],
        }),
        SettingId::HdrPeak => Some(&Canon {
            section: "display",
            key: "hdr_peak_nits",
            tokens: &[
                "400", "500", "600", "700", "800", "900", "1000", "1100", "1200", "1300", "1400",
                "1500", "1600", "1700", "1800", "1900", "2000", "2100", "2200", "2300", "2400",
                "2500", "2600", "2700", "2800", "2900", "3000", "3100", "3200", "3300", "3400",
                "3500", "3600", "3700", "3800", "3900", "4000", "4100", "4200", "4300", "4400",
                "4500", "4600", "4700", "4800", "4900", "5000", "5100", "5200", "5300", "5400",
                "5500", "5600", "5700", "5800", "5900", "6000", "6100", "6200", "6300", "6400",
                "6500", "6600", "6700", "6800", "6900", "7000", "7100", "7200", "7300", "7400",
                "7500", "7600", "7700", "7800", "7900", "8000", "8100", "8200", "8300", "8400",
                "8500", "8600", "8700", "8800", "8900", "9000", "9100", "9200", "9300", "9400",
                "9500", "9600", "9700", "9800", "9900", "10000", "0",
            ],
        }),
        SettingId::Sharpening => Some(&Canon {
            section: "graphics",
            key: "sharpening",
            tokens: &[
                "0", "0.1", "0.2", "0.3", "0.4", "0.5", "0.6", "0.7", "0.8", "0.9", "1",
            ],
        }),
        SettingId::TextureDetail => Some(&Canon {
            section: "graphics",
            key: "texture_detail",
            tokens: &["full", "1 level down", "2 levels down"],
        }),
        SettingId::MotionBlur => Some(&Canon {
            section: "graphics",
            key: "motion_blur",
            tokens: &["off", "on", "on", "on", "on", "on", "on"],
        }),
        SettingId::PerfHud => Some(&Canon {
            section: "ui",
            key: "perf_overlay",
            tokens: &["off", "mini", "medium"],
        }),
        SettingId::Prompts => Some(&Canon {
            section: "controls",
            key: "prompts",
            tokens: &["auto", "xbox", "playstation", "keys", "steam"],
        }),
        SettingId::ReduceMotion => Some(&Canon {
            section: "ui",
            key: "reduce_motion",
            tokens: &["off", "on"],
        }),
        SettingId::BootHint => Some(&Canon {
            section: "ui",
            key: "boot_hint",
            tokens: &["off", "on"],
        }),
        SettingId::PadChord => Some(&Canon {
            section: "ui",
            key: "pad_chord",
            tokens: &["off", "on"],
        }),
        SettingId::FrameWarp => Some(&Canon {
            section: "graphics",
            key: "latency_mode",
            tokens: &["reflex", "frame_warp"],
        }),
        SettingId::DlssNr => Some(&Canon {
            section: "graphics",
            key: "dlss_nr",
            tokens: &["off", "on"],
        }),
        SettingId::HdrPaperWhite => Some(&Canon {
            section: "display",
            key: "hdr_paper_white",
            tokens: &[
                "80", "100", "120", "150", "180", "200", "203", "220", "250", "300", "350", "400",
                "450", "500",
            ],
        }),
        SettingId::KbmEnabled => Some(&Canon {
            section: "controls",
            key: "kbm_enabled",
            tokens: &["off", "on"],
        }),
        SettingId::KeyboardDriving => Some(&Canon {
            section: "controls",
            key: "keyboard_driving",
            tokens: &["off", "on"],
        }),
        SettingId::HeatHaze => Some(&Canon {
            section: "graphics",
            key: "heatwave",
            tokens: &["off", "on"],
        }),
        SettingId::DepthOfField => Some(&Canon {
            section: "graphics",
            key: "depth_of_field",
            tokens: &["off", "on"],
        }),
        SettingId::Vignette => Some(&Canon {
            section: "graphics",
            key: "vignette",
            tokens: &["off", "on"],
        }),
        SettingId::Resolution => Some(&Canon {
            section: "display",
            key: "resolution",
            tokens: &[
                "match_monitor",
                "5120x2160",
                "3840x2160",
                "5120x1440",
                "3840x1600",
                "3440x1440",
                "2560x1600",
                "2560x1440",
                "2560x1080",
                "1920x1200",
                "1920x1080",
                "1664x936",
                "1280x720",
            ],
        }),
        SettingId::Vsync => Some(&Canon {
            section: "display",
            key: "vsync",
            tokens: &["off", "on"],
        }),
        SettingId::RtGiUltra => Some(&Canon {
            section: "graphics",
            key: "rt_gi_ultra",
            tokens: &["off", "on"],
        }),
        SettingId::ControlPreset => Some(&Canon {
            section: "controls",
            key: "preset",
            tokens: &["default", "vodka", "classic", "custom"],
        }),
        SettingId::FirstPerson => Some(&Canon {
            section: "controls",
            key: "first_person",
            tokens: &["off", "on"],
        }),
        SettingId::TouchpadMap => Some(&Canon {
            section: "controls",
            key: "ds_touchpad_map",
            tokens: &["off", "on"],
        }),
        SettingId::PadFirstPerson => Some(&Canon {
            section: "controls",
            key: "pad_first_person",
            tokens: &["off", "square_dpad_down", "stick_clicks", "steam_grip"],
        }),
        SettingId::WindowMode => Some(&Canon {
            section: "display",
            key: "window_mode",
            tokens: &["borderless", "fullscreen", "windowed"],
        }),
        SettingId::HdrBrightness => Some(&Canon {
            section: "display",
            key: "hdr_brightness",
            tokens: &[
                "0.5", "0.55", "0.6", "0.65", "0.7", "0.75", "0.8", "0.85", "0.9", "0.95", "1",
                "1.05", "1.1", "1.15", "1.2", "1.25", "1.3", "1.35", "1.4", "1.45", "1.5", "1.55",
                "1.6", "1.65", "1.7", "1.75", "1.8", "1.85", "1.9", "1.95", "2", "0.25", "2.5",
                "3", "4",
            ],
        }),
        SettingId::SharpenMode => Some(&Canon {
            section: "graphics",
            key: "sharpen_mode",
            tokens: &["nis", "cas"],
        }),
        SettingId::DsTriggers => Some(&Canon {
            section: "controls",
            key: "ds_triggers",
            tokens: &["off", "on"],
        }),
        SettingId::DsHaptics => Some(&Canon {
            section: "controls",
            key: "ds_haptics",
            tokens: &["off", "on"],
        }),
        SettingId::DsPs5Feel => Some(&Canon {
            section: "controls",
            key: "ds_ps5_feel",
            tokens: &["auto", "on", "off"],
        }),
        SettingId::Achievements => Some(&Canon {
            section: "achievements",
            key: "enabled",
            tokens: &["off", "on"],
        }),
        SettingId::AimVignette => Some(&Canon {
            section: "graphics",
            key: "aim_vignette",
            tokens: &["off", "on"],
        }),
        SettingId::PerfOverlayStyle => Some(&Canon {
            section: "ui",
            key: "perf_overlay_style",
            tokens: &["modern", "classic"],
        }),
        SettingId::PerfCorner => Some(&Canon {
            section: "ui",
            key: "panel_corner",
            tokens: &[
                "top-right",
                "top-center",
                "top-left",
                "bottom-right",
                "bottom-left",
            ],
        }),
        SettingId::ShaderToast => Some(&Canon {
            section: "ui",
            key: "shader_toast",
            tokens: &["off", "on"],
        }),
        SettingId::WeatherFix => Some(&Canon {
            section: "graphics",
            key: "weather_fix",
            tokens: &["off", "on"],
        }),
        SettingId::RainFix => Some(&Canon {
            section: "graphics",
            key: "rain_fix",
            tokens: &["off", "on"],
        }),
        SettingId::FirstPersonFov => Some(&Canon {
            section: "controls",
            key: "first_person_fov",
            tokens: &[
                "0", "60", "61", "62", "63", "64", "65", "66", "67", "68", "69", "70", "71", "72",
                "73", "74", "75", "76", "77", "78", "79", "80", "81", "82", "83", "84", "85", "86",
                "87", "88", "89", "90", "91", "92", "93", "94", "95", "96", "97", "98", "99",
                "100", "101", "102", "103", "104", "105", "106", "107", "108", "109", "110", "111",
                "112", "113", "114", "115", "116", "117", "118", "119", "120",
            ],
        }),
        SettingId::MixedInput => Some(&Canon {
            section: "controls",
            key: "mixed_input",
            tokens: &["off", "on"],
        }),
        SettingId::FgCamera => Some(&Canon {
            section: "graphics",
            key: "fg_camera",
            tokens: &["projection", "synced", "real"],
        }),
        SettingId::StreamlineFg => Some(&Canon {
            section: "graphics",
            key: "fg_backend",
            tokens: &[
                "auto",
                "off",
                "dlss_streamline",
                "dlss_ngx",
                "fsr",
                "xess",
                "mvfg",
            ],
        }),
        SettingId::TextureBias => Some(&Canon {
            section: "graphics",
            key: "texture_bias",
            tokens: &["auto", "0", "0.25", "0.5", "0.75", "1", "1.25", "1.5", "2"],
        }),
        SettingId::ViewDistance => Some(&Canon {
            section: "graphics",
            key: "view_distance",
            tokens: &["0.75", "1", "1.25", "1.5"],
        }),
        SettingId::SoftShadows => Some(&Canon {
            section: "graphics",
            key: "soft_shadows",
            tokens: &["default", "low", "medium", "high", "ultra"],
        }),
        SettingId::LodScale => Some(&Canon {
            section: "graphics",
            key: "lod_scale",
            tokens: &["default", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"],
        }),
        SettingId::Aniso16 => Some(&Canon {
            section: "graphics",
            key: "aniso_16",
            tokens: &["off", "on"],
        }),
        SettingId::HairTileShadows => Some(&Canon {
            section: "graphics",
            key: "hair_tile_shadows",
            tokens: &["off", "on"],
        }),
        SettingId::TreeTessellation => Some(&Canon {
            section: "graphics",
            key: "tree_tessellation",
            tokens: &["off", "on"],
        }),
        SettingId::RrRtBlend => Some(&Canon {
            section: "graphics",
            key: "rr_rt_blend",
            tokens: &["off"],
        }),
        SettingId::DirectionalShadowQuality => Some(&Canon {
            section: "graphics",
            key: "directional_shadow_quality",
            tokens: &["default", "low", "medium", "high", "ultra"],
        }),
        SettingId::LocalShadowQuality => Some(&Canon {
            section: "graphics",
            key: "local_shadow_quality",
            tokens: &["default", "low", "medium", "high", "ultra"],
        }),
        SettingId::VolumetricsQuality => Some(&Canon {
            section: "graphics",
            key: "volumetrics_quality",
            tokens: &["default", "low", "medium", "high", "ultra"],
        }),
        SettingId::ReflectionQuality => Some(&Canon {
            section: "graphics",
            key: "reflection_quality",
            tokens: &["default", "low", "medium", "high", "ultra"],
        }),
        SettingId::WaterQuality => Some(&Canon {
            section: "graphics",
            key: "water_quality",
            tokens: &["default", "low", "medium", "high", "ultra"],
        }),
        SettingId::CardBudget => Some(&Canon {
            section: "graphics",
            key: "card_budget",
            tokens: &["0", "4096", "6144", "8192", "10240", "12288"],
        }),
        SettingId::ScalingMode => Some(&Canon {
            section: "graphics",
            key: "scaling_mode",
            tokens: &[
                "default", "1/1", "1/2", "2/3", "3/4", "4/5", "5/6", "7/8", "9/10", "11/12",
                "14/15", "29/30",
            ],
        }),
        SettingId::Taa => Some(&Canon {
            section: "graphics",
            key: "taa",
            tokens: &["default", "0", "1", "2"],
        }),
        SettingId::Gamma => Some(&Canon {
            section: "display",
            key: "gamma",
            tokens: &[
                "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14",
                "15", "16", "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "28",
                "29", "30",
            ],
        }),
        SettingId::StreamBudget => Some(&Canon {
            section: "graphics",
            key: "stream_budget",
            tokens: &["0", "2000", "3000", "4000", "5000", "6000"],
        }),
        SettingId::MotionBlurLimit => Some(&Canon {
            section: "graphics",
            key: "motion_blur_limit",
            tokens: &["4", "8", "12", "16", "24", "32"],
        }),
        SettingId::FramePacing => Some(&Canon {
            section: "display",
            key: "frame_pacing",
            tokens: &["manual", "auto_vrr"],
        }),
        SettingId::NoTearing => Some(&Canon {
            section: "display",
            key: "no_tearing",
            tokens: &["off", "on"],
        }),
        SettingId::SyncInterval => Some(&Canon {
            section: "display",
            key: "sync_interval",
            tokens: &["0", "1", "2", "3", "4"],
        }),
        SettingId::BackgroundFps => Some(&Canon {
            section: "display",
            key: "background_fps",
            tokens: &[
                "0", "10", "15", "20", "30", "40", "45", "60", "90", "120", "144", "165", "240",
            ],
        }),
        SettingId::HdrAuto => Some(&Canon {
            section: "display",
            key: "hdr_auto",
            tokens: &["off", "on"],
        }),
        SettingId::HdrTonemap => Some(&Canon {
            section: "display",
            key: "hdr_tonemap",
            tokens: &[
                "vanilla", "off", "renodrt", "renodx", "psychov", "aces", "dice", "reinhard",
            ],
        }),
        SettingId::DsHapticsGain => Some(&Canon {
            section: "controls",
            key: "ds_haptics_gain",
            tokens: &[
                "-12", "-11", "-10", "-9", "-8", "-7", "-6", "-5", "-4", "-3", "-2", "-1", "0",
                "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12",
            ],
        }),
        SettingId::DsTriggerStrength => Some(&Canon {
            section: "controls",
            key: "ds_trigger_strength",
            tokens: &[
                "0", "5", "10", "15", "20", "25", "30", "35", "40", "45", "50", "55", "60", "65",
                "70", "75", "80", "85", "90", "95", "100",
            ],
        }),
        SettingId::DsTriggerRumble => Some(&Canon {
            section: "controls",
            key: "ds_trigger_rumble",
            tokens: &["off", "on"],
        }),
        SettingId::DsSpeaker => Some(&Canon {
            section: "controls",
            key: "ds_speaker",
            tokens: &["off", "on"],
        }),
        SettingId::DsSpeakerGain => Some(&Canon {
            section: "controls",
            key: "ds_speaker_gain",
            tokens: &[
                "-12", "-11", "-10", "-9", "-8", "-7", "-6", "-5", "-4", "-3", "-2", "-1", "0",
                "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12",
            ],
        }),
        SettingId::DsPoliceRadio => Some(&Canon {
            section: "controls",
            key: "ds_police_radio",
            tokens: &["off", "on"],
        }),
        SettingId::DsLightbar => Some(&Canon {
            section: "controls",
            key: "ds_lightbar",
            tokens: &["off", "on"],
        }),
        SettingId::HudSpecs => Some(&Canon {
            section: "ui",
            key: "hud_specs",
            tokens: &["off", "on"],
        }),
        SettingId::DlssNrIntensity => Some(&Canon {
            section: "graphics",
            key: "dlss_nr_intensity",
            tokens: &[
                "0", "5", "10", "15", "20", "25", "30", "35", "40", "45", "50", "55", "60", "65",
                "70", "75", "80", "85", "90", "95", "100",
            ],
        }),
        SettingId::DlssNrStructure => Some(&Canon {
            section: "graphics",
            key: "dlss_nr_structure",
            tokens: &[
                "0", "5", "10", "15", "20", "25", "30", "35", "40", "45", "50", "55", "60", "65",
                "70", "75", "80", "85", "90", "95", "100",
            ],
        }),
        SettingId::DlssNrTone => Some(&Canon {
            section: "graphics",
            key: "dlss_nr_tone",
            tokens: &[
                "0", "5", "10", "15", "20", "25", "30", "35", "40", "45", "50", "55", "60", "65",
                "70", "75", "80", "85", "90", "95", "100",
            ],
        }),
        SettingId::DlssNrSkin => Some(&Canon {
            section: "graphics",
            key: "dlss_nr_skin",
            tokens: &[
                "0", "5", "10", "15", "20", "25", "30", "35", "40", "45", "50", "55", "60", "65",
                "70", "75", "80", "85", "90", "95", "100",
            ],
        }),
        SettingId::DlssNrBuild => Some(&Canon {
            section: "graphics",
            key: "dlss_nr_build",
            tokens: &["auto", "fp8", "fp16"],
        }),
        SettingId::FrameWarpWithFg => Some(&Canon {
            section: "graphics",
            key: "frame_warp_with_fg",
            tokens: &["off", "on"],
        }),
        SettingId::MfgUnlocker => Some(&Canon {
            section: "graphics",
            key: "mfg_unlocker",
            tokens: &["auto", "off"],
        }),
        SettingId::WaterDisturberOrder => Some(&Canon {
            section: "graphics",
            key: "water_disturber_order",
            tokens: &["off", "on"],
        }),
        SettingId::RawAmbientLightingQuality => Some(&Canon {
            section: "raw_block",
            key: "ambient_lighting_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawDesiredFps => Some(&Canon {
            section: "raw_block",
            key: "desired_fps",
            tokens: &["", "30", "40", "60"],
        }),
        SettingId::RawGlobalIlluminationQuality => Some(&Canon {
            section: "raw_block",
            key: "global_illumination_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawGraphicsQualityPreset => Some(&Canon {
            section: "raw_block",
            key: "graphics_quality_preset",
            tokens: &["", "0", "1", "2", "3"],
        }),
        SettingId::RawLightingQuality => Some(&Canon {
            section: "raw_block",
            key: "lighting_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawMirrorQuality => Some(&Canon {
            section: "raw_block",
            key: "mirror_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawParticleQuality => Some(&Canon {
            section: "raw_block",
            key: "particle_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawSubsurfaceScatterQuality => Some(&Canon {
            section: "raw_block",
            key: "subsurface_scatter_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawTessellation => Some(&Canon {
            section: "raw_block",
            key: "tessellation",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawTextureQuality => Some(&Canon {
            section: "raw_block",
            key: "texture_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawAsyncComputeEnabled => Some(&Canon {
            section: "raw_block",
            key: "async_compute_enabled",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawAlphaTransmission => Some(&Canon {
            section: "raw_block",
            key: "alpha_transmission",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawBvhQuality => Some(&Canon {
            section: "raw_block",
            key: "bvh_quality",
            tokens: &["", "low", "medium", "high", "ultra", "ultra+"],
        }),
        SettingId::RawDamageModelsEnabled => Some(&Canon {
            section: "raw_block",
            key: "damage_models_enabled",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawDecalQuality => Some(&Canon {
            section: "raw_block",
            key: "decal_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawDecorationResolutionShift => Some(&Canon {
            section: "raw_block",
            key: "decoration_resolution_shift",
            tokens: &["", "0", "1", "2", "3"],
        }),
        SettingId::RawDeepsurfaceQuality => Some(&Canon {
            section: "raw_block",
            key: "deepsurface_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawDirectionalScreenSpaceShadowQuality => Some(&Canon {
            section: "raw_block",
            key: "directional_screen_space_shadow_quality",
            tokens: &["", "0", "1", "2", "3"],
        }),
        SettingId::RawFurDisplayQuality => Some(&Canon {
            section: "raw_block",
            key: "fur_display_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawGrassLod => Some(&Canon {
            section: "raw_block",
            key: "grass_lod",
            tokens: &["", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"],
        }),
        SettingId::RawHairGpuMemoryBudget => Some(&Canon {
            section: "raw_block",
            key: "hair_gpu_memory_budget",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawHairSimulationQuality => Some(&Canon {
            section: "raw_block",
            key: "hair_simulation_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawTexLodScaleGlobal => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_global",
            tokens: &["", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"],
        }),
        SettingId::RawTexLodScaleMatHigh => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_mat_high",
            tokens: &["", "0.0625", "0.125", "0.1875", "0.25", "0.375", "0.5", "1"],
        }),
        SettingId::RawTexLodScaleMatMed => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_mat_med",
            tokens: &["", "0.125", "0.25", "0.375", "0.5", "0.75", "1", "2"],
        }),
        SettingId::RawTexLodScaleMatLow => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_mat_low",
            tokens: &["", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"],
        }),
        SettingId::RawTexLodScaleBuildings => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_buildings",
            tokens: &["", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"],
        }),
        SettingId::RawTexLodScaleObjects => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_objects",
            tokens: &["", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"],
        }),
        SettingId::RawTexLodScaleHd => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_hd",
            tokens: &["", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"],
        }),
        SettingId::RawTexLodScaleOrphanHd => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_orphan_hd",
            tokens: &["", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"],
        }),
        SettingId::RawTexLodScaleLod => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_lod",
            tokens: &["", "0.5", "1", "1.5", "2", "3", "4", "8"],
        }),
        SettingId::RawTexLodScaleSlod1 => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_slod1",
            tokens: &["", "1", "2", "3", "4", "6", "8", "16"],
        }),
        SettingId::RawTexLodScaleSlod2 => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_slod2",
            tokens: &["", "2", "4", "6", "8", "12", "16", "32"],
        }),
        SettingId::RawTexLodScaleSlod3 => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_slod3",
            tokens: &["", "4", "8", "12", "16", "24", "32", "64"],
        }),
        SettingId::RawTexLodScaleSlod4 => Some(&Canon {
            section: "raw_block",
            key: "tex_lod_scale_slod4",
            tokens: &["", "8", "16", "24", "32", "48", "64", "128"],
        }),
        SettingId::RawSmallCullThreshold => Some(&Canon {
            section: "raw_block",
            key: "small_cull_threshold",
            tokens: &["", "0", "0.5", "1", "2", "4"],
        }),
        SettingId::RawMaxTexUpgradesPerFrame => Some(&Canon {
            section: "raw_block",
            key: "max_tex_upgrades_per_frame",
            tokens: &["", "1", "2", "5", "10", "20", "40"],
        }),
        SettingId::RawTextureStreamingQuality => Some(&Canon {
            section: "raw_block",
            key: "texture_streaming_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawLensFlaresScreenResDivExponent => Some(&Canon {
            section: "raw_block",
            key: "lens_flares_screen_res_div_exponent",
            tokens: &["", "0", "1", "2", "3", "4"],
        }),
        SettingId::RawParticleLightingQuality => Some(&Canon {
            section: "raw_block",
            key: "particle_lighting_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawPedMaxTextureQuality => Some(&Canon {
            section: "raw_block",
            key: "ped_max_texture_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawPedPropMaxTextureQuality => Some(&Canon {
            section: "raw_block",
            key: "ped_prop_max_texture_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawPomQuality => Some(&Canon {
            section: "raw_block",
            key: "pom_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawRtDirectionalShadows => Some(&Canon {
            section: "raw_block",
            key: "rt_directional_shadows",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawRtLocalShadows => Some(&Canon {
            section: "raw_block",
            key: "rt_local_shadows",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawRtLodLightShadows => Some(&Canon {
            section: "raw_block",
            key: "rt_lod_light_shadows",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawRtDynamicShadows => Some(&Canon {
            section: "raw_block",
            key: "rt_dynamic_shadows",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawShadowAlphaShadowQuality => Some(&Canon {
            section: "raw_block",
            key: "shadow_alpha_shadow_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawShadowAlphaTintedShadows => Some(&Canon {
            section: "raw_block",
            key: "shadow_alpha_tinted_shadows",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawShadowGrassShadows => Some(&Canon {
            section: "raw_block",
            key: "shadow_grass_shadows",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawShadowLongShadows => Some(&Canon {
            section: "raw_block",
            key: "shadow_long_shadows",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawShadowParticleShadows => Some(&Canon {
            section: "raw_block",
            key: "shadow_particle_shadows",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawSharpenIntensity => Some(&Canon {
            section: "raw_block",
            key: "sharpen_intensity",
            tokens: &["", "0", "0.25", "0.5", "0.75", "1", "1.25", "1.5", "2"],
        }),
        SettingId::RawSsroSampleCount => Some(&Canon {
            section: "raw_block",
            key: "ssro_sample_count",
            tokens: &["", "1", "2", "4", "8"],
        }),
        SettingId::RawTransferQueuesEnabled => Some(&Canon {
            section: "raw_block",
            key: "transfer_queues_enabled",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawTreeQuality => Some(&Canon {
            section: "raw_block",
            key: "tree_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawImposterQuality => Some(&Canon {
            section: "raw_block",
            key: "imposter_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawVehicleLodBias => Some(&Canon {
            section: "raw_block",
            key: "vehicle_lod_bias",
            tokens: &["", "-1", "-0.5", "0", "0.5", "1"],
        }),
        SettingId::RawVehicleMaxTextureQuality => Some(&Canon {
            section: "raw_block",
            key: "vehicle_max_texture_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawVehicleHdCount => Some(&Canon {
            section: "raw_block",
            key: "vehicle_hd_count",
            tokens: &["", "0", "1", "2", "3", "4", "6", "8"],
        }),
        SettingId::RawVolumetricsLightingQuality => Some(&Canon {
            section: "raw_block",
            key: "volumetrics_lighting_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawVolumetricsRaymarchQuality => Some(&Canon {
            section: "raw_block",
            key: "volumetrics_raymarch_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawVolumetricsRaymarchResolutionUnclamped => Some(&Canon {
            section: "raw_block",
            key: "volumetrics_raymarch_resolution_unclamped",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawWaterLightingQuality => Some(&Canon {
            section: "raw_block",
            key: "water_lighting_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawWaterReflectionResX => Some(&Canon {
            section: "raw_block",
            key: "water_reflection_res_x",
            tokens: &["", "256", "512", "1024", "2048"],
        }),
        SettingId::RawWaterReflectionResY => Some(&Canon {
            section: "raw_block",
            key: "water_reflection_res_y",
            tokens: &["", "128", "256", "512", "1024"],
        }),
        SettingId::RawWaterReflectionSsr => Some(&Canon {
            section: "raw_block",
            key: "water_reflection_ssr",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawWaterSimulationQuality => Some(&Canon {
            section: "raw_block",
            key: "water_simulation_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawWaterSurfaceWaveSimQuality => Some(&Canon {
            section: "raw_block",
            key: "water_surface_wave_sim_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawWaterTessellationQuality => Some(&Canon {
            section: "raw_block",
            key: "water_tessellation_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawWeaponMaxTextureQuality => Some(&Canon {
            section: "raw_block",
            key: "weapon_max_texture_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawWorldHeightShadowQuality => Some(&Canon {
            section: "raw_block",
            key: "world_height_shadow_quality",
            tokens: &["", "0", "1", "2", "3"],
        }),
        SettingId::RawMapMsaa => Some(&Canon {
            section: "raw_block",
            key: "map_msaa",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawVrsEnabled => Some(&Canon {
            section: "raw_block",
            key: "vrs_enabled",
            tokens: &["", "off", "on"],
        }),
        SettingId::RawTimecycleQuality => Some(&Canon {
            section: "raw_block",
            key: "timecycle_quality",
            tokens: &["", "low", "medium", "high", "ultra"],
        }),
        SettingId::RawManualMipBias => Some(&Canon {
            section: "raw_block",
            key: "manual_mip_bias",
            tokens: &["", "-2", "-1", "-0.5", "0", "0.5", "1"],
        }),
        SettingId::MotionBlurScale => Some(&Canon {
            section: "graphics",
            key: "motion_blur_scale",
            tokens: &["0.25", "0.5", "0.75", "1", "1.5", "2"],
        }),
        SettingId::RrRaw => Some(&Canon {
            section: "graphics",
            key: "rr_raw",
            tokens: &["off", "on"],
        }),
        SettingId::GraphicsPreset => Some(&Canon {
            section: "meta",
            key: "profile",
            tokens: &[
                "custom",
                "ps5_pro",
                "series_x",
                "series_s",
                "low_spec_8gb",
                "high_end_pc",
                "",
                "",
                "",
                "",
            ],
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use velo_settings_core::presets::BUILTIN_PRESETS;
    use velo_settings_core::registry::{
        Backend, Kind, RAW_BLOCK_REGISTRY, REGISTRY, SearchHit, Surface, SurfaceFilter, Tier,
        When as Core, search_settings,
    };
    use velo_settings_core::toml::parse_tolerant_bool;

    use crate::host::SAVED_PRESET_SLOTS;
    use crate::settings::{PRESET_CHOICES, Rows, SettingId, Tab, When};

    const NOT_A_ROW_OF_ITS_OWN: [(&str, &str); 0] = [];
    const ROWS_OUTSIDE_VELO_CANON: [SettingId; 5] = [
        SettingId::LookSensitivity,
        SettingId::InvertY,
        SettingId::WheelInvert,
        SettingId::VehicleAutoCenter,
        SettingId::RawTweaks,
    ];

    fn takes(when: Core) -> When {
        match when {
            Core::Live => When::Now,
            Core::FrameReset => When::Reset,
            Core::Restart => When::Start,
        }
    }

    fn row_timing_fits(table_row: When, lookup_key: Core) -> bool {
        table_row == takes(lookup_key) || table_row == When::Start
    }

    #[test]
    fn a_row_may_wait_for_a_restart_but_never_applies_sooner_than_its_key() {
        for lookup_key in [Core::Live, Core::FrameReset, Core::Restart] {
            assert!(
                row_timing_fits(takes(lookup_key), lookup_key),
                "{lookup_key:?}"
            );
            assert!(row_timing_fits(When::Start, lookup_key), "{lookup_key:?}");
        }
        assert!(!row_timing_fits(When::Now, Core::Restart));
        assert!(!row_timing_fits(When::Reset, Core::Restart));
        assert!(!row_timing_fits(When::Now, Core::FrameReset));
    }

    fn rows_for(section: &str, lookup_key: &str) -> Vec<SettingId> {
        SettingId::ALL
            .into_iter()
            .filter(|everything| {
                everything
                    .canon()
                    .is_some_and(|value| value.section == section && value.key == lookup_key)
            })
            .collect()
    }

    #[test]
    fn every_both_setting_has_a_row_with_its_key_choices_default_and_timing() {
        for definition in REGISTRY
            .iter()
            .filter(|definition| definition.surface == Surface::Both)
        {
            let table_rows = rows_for(definition.section, definition.key);
            if NOT_A_ROW_OF_ITS_OWN.contains(&(definition.section, definition.key)) {
                assert!(
                    table_rows.is_empty(),
                    "{}.{}",
                    definition.section,
                    definition.key
                );
                continue;
            }
            assert!(
                !table_rows.is_empty(),
                "{}.{} has no F10 row",
                definition.section,
                definition.key
            );
            for table_row in table_rows {
                let canon = table_row.canon().unwrap();
                let specification = table_row.spec();
                assert_eq!(
                    canon.tokens.len(),
                    specification.options.len(),
                    "{table_row:?}"
                );
                for token in canon.tokens {
                    if table_row == SettingId::GraphicsPreset && token.is_empty() {
                        continue;
                    }
                    assert!(
                        definition.accepts(token),
                        "{table_row:?} writes {token} to {}.{}",
                        definition.section,
                        definition.key
                    );
                }
                let default = canon.tokens[usize::from(specification.default)];
                assert_eq!(default, definition.default, "{table_row:?} default");
                assert!(
                    row_timing_fits(specification.when, definition.when),
                    "{table_row:?} timing {:?} vs {:?}",
                    specification.when,
                    definition.when
                );
            }
        }
    }

    #[test]
    fn rows_outside_the_shared_registry_use_a_specific_host_route() {
        for identifier in SettingId::ALL
            .into_iter()
            .filter(|everything| everything.listed())
        {
            match identifier.canon() {
                None => assert!(
                    identifier.game_key().is_some()
                        || ROWS_OUTSIDE_VELO_CANON.contains(&identifier),
                    "{identifier:?} has no settings route"
                ),
                Some(c) if c.section == "raw_block" => {}
                Some(c) => assert!(
                    REGISTRY
                        .iter()
                        .any(|definition| definition.surface == Surface::Both
                            && definition.section == c.section
                            && definition.key == c.key),
                    "{identifier:?} writes {}.{} which the launcher does not own",
                    c.section,
                    c.key
                ),
            }
        }
        let profile = REGISTRY
            .iter()
            .find(|definition| definition.section == "meta" && definition.key == "profile")
            .unwrap();
        for preset in BUILTIN_PRESETS.iter() {
            assert!(profile.accepts(&preset.name), "{}", preset.name);
        }
        assert_eq!(SettingId::GraphicsPreset.spec().options, PRESET_CHOICES);
        assert_eq!(
            PRESET_CHOICES.len(),
            1 + BUILTIN_PRESETS.len() + SAVED_PRESET_SLOTS
        );
        assert_eq!(SettingId::GraphicsPreset.spec().when, When::Start);
        assert_eq!(
            SettingId::MotionBlur.canon().map(|item| item.key),
            Some("motion_blur")
        );
    }

    #[test]
    fn every_launcher_choice_of_a_both_setting_is_reachable_from_its_rows() {
        for definition in REGISTRY
            .iter()
            .filter(|definition| definition.surface == Surface::Both)
        {
            let tokens: Vec<&str> = rows_for(definition.section, definition.key)
                .iter()
                .flat_map(|identifier| identifier.canon().unwrap().tokens.iter().copied())
                .collect();
            if tokens.is_empty() {
                continue;
            }
            let location = format!("{}.{}", definition.section, definition.key);
            match definition.kind {
                Kind::Enum(choices) => {
                    for choice in choices {
                        if definition.section == "meta"
                            && definition.key == "profile"
                            && matches!(choice.text, "low-end" | "performance" | "restore")
                        {
                            continue;
                        }
                        assert!(
                            tokens
                                .iter()
                                .any(|token| token.eq_ignore_ascii_case(choice.text)),
                            "{location} has no row for {}",
                            choice.text
                        );
                    }
                }
                Kind::Bool => {
                    for expected in [true, false] {
                        assert!(
                            tokens
                                .iter()
                                .any(|token| parse_tolerant_bool(token) == Some(expected)),
                            "{location} has no row for {expected}"
                        );
                    }
                }
                Kind::FloatStep { values } => {
                    for value in values {
                        assert!(
                            tokens
                                .iter()
                                .any(|token| token.parse::<f64>().ok() == Some(*value)),
                            "{location} has no row for {value}"
                        );
                    }
                }
                Kind::IntRange { .. } | Kind::Text => {}
            }
        }
        for raw in RAW_BLOCK_REGISTRY {
            let shared = REGISTRY.iter().find(|def| matches!(def.backend, Backend::GameBlock { offset, .. } if offset == raw.offset));
            assert!(
                shared.is_none(),
                "raw {} shares {:#x} with {:?}",
                raw.key,
                raw.offset,
                shared.map(|definition| definition.key)
            );
        }
    }

    #[test]
    fn every_raw_block_field_has_one_restart_row_with_game_default_first() {
        let raw_rows = SettingId::ALL
            .into_iter()
            .filter(|identifier| identifier.is_raw())
            .count();
        assert_eq!(raw_rows, RAW_BLOCK_REGISTRY.len());
        for raw_value in RAW_BLOCK_REGISTRY {
            let table_rows = rows_for("raw_block", raw_value.key);
            assert_eq!(table_rows.len(), 1, "{}", raw_value.key);
            let table_row = table_rows[0];
            let canon = table_row.canon().unwrap();
            let specification = table_row.spec();
            assert_eq!(canon.tokens[0], "", "{table_row:?}");
            assert!(
                canon.tokens[1..]
                    .iter()
                    .eq(raw_value.choices.iter().map(|choice| &choice.text)),
                "{table_row:?}"
            );
            assert!(
                canon.tokens[1..]
                    .iter()
                    .all(|token| raw_value.accepts(token)),
                "{table_row:?}"
            );
            assert_eq!(
                (
                    specification.home,
                    specification.advanced,
                    specification.when,
                    specification.default
                ),
                (Tab::Experimental, true, When::Start, 0),
                "{table_row:?}"
            );
        }
    }

    #[test]
    fn search_finds_standard_experimental_and_raw_entries_as_rows() {
        let hits = search_settings("water", true, SurfaceFilter::F10);
        let tier = |hit: &SearchHit| match hit {
            SearchHit::Setting(definition) => definition.tier,
            SearchHit::RawBlock(_) => Tier::RawBlock,
        };
        for desired in [Tier::Standard, Tier::Experimental, Tier::RawBlock] {
            assert!(hits.iter().any(|hit| tier(hit) == desired), "{desired:?}");
        }
        let table_rows = Rows::search("water", true);
        for hit in &hits {
            let (section, lookup_key) = match hit {
                SearchHit::Setting(definition) => (definition.section, definition.key),
                SearchHit::RawBlock(raw_block) => ("raw_block", raw_block.key),
            };
            if NOT_A_ROW_OF_ITS_OWN.contains(&(section, lookup_key)) {
                continue;
            }
            assert!(
                table_rows.as_slice().iter().any(|table_row| table_row
                    .canon()
                    .is_some_and(|value| value.section == section && value.key == lookup_key)),
                "{section}.{lookup_key} is missing from {:?}",
                table_rows.as_slice()
            );
        }
        let hidden = Rows::search("water", false);
        assert!(!hidden.as_slice().is_empty());
        assert!(
            !hidden
                .as_slice()
                .iter()
                .any(|identifier| identifier.is_raw())
        );
    }
}
