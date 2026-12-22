use super::audit;
use super::boot;
use super::frame_generation_needs_streamline_restart;
use super::frame_generator_awaits_restart;
use super::gi_ultra_allowed;
use super::requested_resolution;
use super::set_dof_enabled;
use super::set_rain_fix_enabled;
use crate::achievements;
use crate::achievements::AchievementsConfig;
use crate::modules::gameinput;
use crate::modules::gameinput::mouse::ControlsMode;
use crate::modules::lifecycle;
use std::cell::OnceCell;
use std::env;
use std::fs;
use std::mem;
use std::path::Path;
use std::path::PathBuf;
use std::ptr;
use std::sync::OnceLock;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
use velo_game::prompts::hook;
use velo_game::settings::When;
use velo_gpu::bug_bundle;
use velo_gpu::framewarp;
use velo_gpu::hdr;
use velo_gpu::hdrshot;
use velo_gpu::nr;
use velo_gpu::overlay::ingame;
use velo_gpu::overlay::panels;
use velo_gpu::overlay::perf;
use velo_gpu::overlay::perf::Style;
use velo_gpu::sharpen;
use velo_gpu::tonemap;
use velo_ingame_ui::PipelineBase;
use velo_ingame_ui::achievements::AchievementNotice;
use velo_ingame_ui::achievements::AchievementSettingsView;
use velo_ingame_ui::achievements::AchievementsSnapshot;
use velo_ingame_ui::host::SAVED_PRESET_SLOTS;
use velo_ingame_ui::host::ScreenshotNotice;
use velo_ingame_ui::settings::value;
use velo_ingame_ui::{
    BundleNotice, DisplayInfo, HostError, OverlayHost, SettingId, Settings, ToastKind,
    When as Takes,
};

use velo_ingame_ui::Canon;
use velo_ingame_ui::host::LockReason;
use velo_settings_core::presets::{self as templates, BUILTIN_PRESETS, Preset as Template};
use velo_settings_core::registry::{
    Backend, BlockKind, Kind, RAW_BLOCK_REGISTRY, REGISTRY, RawBlockDef, SettingDef,
};
use velo_settings_core::toml::{self as core, VeloDoc};

use super::velo_config::{self, VeloDocument};
use super::{Opt, Pick, State, extra, state, store};

#[cfg(test)]
mod contract;

enum Link {
    Opt {
        key: &'static str,
        picks: &'static [&'static str],
    },
    Kept {
        key: &'static str,
        var: Option<&'static str>,
        values: &'static [&'static str],
        takes: Takes,
    },
    Start {
        key: &'static str,
        picks: &'static [&'static str],
    },
    Upscaler,
    RayReconstruction,
    MotionBlur,
    KbmEnabled,
    KeyboardDriving,
    Achievements,
    Canon,
    Latency,
    Session,
    Template,
}

const REFLEX: &str = "reflex";
const REFLEX_PICKS: [&str; 3] = ["off", "on", "boost"];
const FRAME_WARP_CHOICE: u16 = 3;
const LATENCY_TOKENS: [&str; 4] = ["off", "reflex", "reflex_boost", "frame_warp"];

const UPSCALERS: [&str; 6] = ["dlss", "fsr", "xess", "off", "dlss-rr", "dittosr"];
const DLSS: &str = "dlss";
const DLSS_RR: &str = "dlss-rr";
const UPSCALER: &str = "upscaler";
const PAD_CHORD: &str = "overlay_pad_chord";
const DLSS_PRESET: &str = "dlss_preset";
const RT_ULTRA: &str = "rt_ultra";
const MOTION_BLUR: &str = "motion_blur";
const MOTION_BLUR_SCALE: &str = "motion_blur_scale";
const BLUR_STEPS: [&str; 7] = ["off", "0.25", "0.5", "0.75", "1", "1.5", "2"];
const FIRST_PERSON_FOV_PICKS: [&str; 62] = [
    "", "60", "61", "62", "63", "64", "65", "66", "67", "68", "69", "70", "71", "72", "73", "74",
    "75", "76", "77", "78", "79", "80", "81", "82", "83", "84", "85", "86", "87", "88", "89", "90",
    "91", "92", "93", "94", "95", "96", "97", "98", "99", "100", "101", "102", "103", "104", "105",
    "106", "107", "108", "109", "110", "111", "112", "113", "114", "115", "116", "117", "118",
    "119", "120",
];
const HDR_BRIGHTNESS: &str = "hdr_brightness";
pub(super) const HDR_BRIGHTNESS_STEPS: [&str; 35] = [
    "0.50", "0.55", "0.60", "0.65", "0.70", "0.75", "0.80", "0.85", "0.90", "0.95", "1.00", "1.05",
    "1.10", "1.15", "1.20", "1.25", "1.30", "1.35", "1.40", "1.45", "1.50", "1.55", "1.60", "1.65",
    "1.70", "1.75", "1.80", "1.85", "1.90", "1.95", "2.00", "0.25", "2.50", "3.00", "4.00",
];
const SHARPEN_MODES: [&str; 2] = ["nis", "cas"];

fn link(setting_id: SettingId) -> Link {
    match setting_id {
        SettingId::Upscaler => Link::Upscaler,
        SettingId::RayReconstruction => Link::RayReconstruction,
        SettingId::DlssPreset => Link::Kept {
            key: DLSS_PRESET,
            var: Some("VELO_DLSS_PRESET"),
            values: &["", "j", "k", "l", "m"],
            takes: Takes::Reset,
        },
        SettingId::RrMode => Link::Opt {
            key: "rr_mode",
            picks: &[
                "",
                "native",
                "quality",
                "balanced",
                "performance",
                "ultra performance",
            ],
        },
        SettingId::UpscaleQuality => Link::Opt {
            key: "upscaler_mode",
            picks: &[
                "performance",
                "balanced",
                "quality",
                "ultra quality",
                "native",
                "ultra performance",
            ],
        },
        SettingId::FrameGen => Link::Opt {
            key: "frame_generation",
            picks: &["off", "2x", "3x", "4x", "5x", "6x"],
        },
        SettingId::FgCamera if velo_config::active_path().is_some() => Link::Canon,
        SettingId::FgCamera => Link::Kept {
            key: "fg_camera",
            var: Some("VELO_FG_CAMERA"),
            values: &["projection", "synced", "real"],
            takes: Takes::Start,
        },
        SettingId::StreamlineFg if velo_config::active_path().is_some() => Link::Canon,
        SettingId::StreamlineFg => Link::Kept {
            key: "fg_backend",
            var: Some("VELO_FG_BACKEND"),
            values: &["", "off", "streamline", "ngx", "fsr", "xess", "mvfg"],
            takes: Takes::Start,
        },
        SettingId::Reflex => Link::Latency,
        SettingId::Refresh => Link::Opt {
            key: "frame_rate",
            picks: &["unlimited", "30", "40", "60", "120", "240"],
        },
        SettingId::TextureDetail => Link::Opt {
            key: "texture_detail",
            picks: &["full", "1 level down", "2 levels down"],
        },
        SettingId::MotionBlur => Link::MotionBlur,
        SettingId::HdrPeak => Link::Opt {
            key: "hdr_peak_nits",
            picks: &[
                "400",
                "500",
                "600",
                "700",
                "800",
                "900",
                "1000",
                "1100",
                "1200",
                "1300",
                "1400",
                "1500",
                "1600",
                "1700",
                "1800",
                "1900",
                "2000",
                "2100",
                "2200",
                "2300",
                "2400",
                "2500",
                "2600",
                "2700",
                "2800",
                "2900",
                "3000",
                "3100",
                "3200",
                "3300",
                "3400",
                "3500",
                "3600",
                "3700",
                "3800",
                "3900",
                "4000",
                "4100",
                "4200",
                "4300",
                "4400",
                "4500",
                "4600",
                "4700",
                "4800",
                "4900",
                "5000",
                "5100",
                "5200",
                "5300",
                "5400",
                "5500",
                "5600",
                "5700",
                "5800",
                "5900",
                "6000",
                "6100",
                "6200",
                "6300",
                "6400",
                "6500",
                "6600",
                "6700",
                "6800",
                "6900",
                "7000",
                "7100",
                "7200",
                "7300",
                "7400",
                "7500",
                "7600",
                "7700",
                "7800",
                "7900",
                "8000",
                "8100",
                "8200",
                "8300",
                "8400",
                "8500",
                "8600",
                "8700",
                "8800",
                "8900",
                "9000",
                "9100",
                "9200",
                "9300",
                "9400",
                "9500",
                "9600",
                "9700",
                "9800",
                "9900",
                "10000",
                HDR_PEAK_DISPLAY,
            ],
        },
        SettingId::Sharpening => Link::Opt {
            key: "upscaler_sharpening",
            picks: &[
                "off", "0.1", "0.2", "0.3", "0.4", "0.5", "0.6", "0.7", "0.8", "0.9", "1",
            ],
        },
        SettingId::RtQuality => Link::Kept {
            key: RT_ULTRA,
            var: Some("VELO_RT_ULTRA"),
            values: &["", "crisp", "max", "auto", "raw", "rr"],
            takes: Takes::Start,
        },
        SettingId::Hdr => Link::Kept {
            key: "hdr",
            var: Some("VELO_HDR"),
            values: &["", "1"],
            takes: Takes::Start,
        },
        SettingId::Prompts => Link::Kept {
            key: "prompts",
            var: Some("VELO_PROMPTS"),
            values: &["", "xbox", "playstation", "keys", "steam"],
            takes: Takes::Now,
        },
        SettingId::PerfHud => Link::Kept {
            key: "overlay_hud",
            var: None,
            values: &["off", "compact", "expanded"],
            takes: Takes::Now,
        },
        SettingId::ReduceMotion => Link::Kept {
            key: "overlay_reduce_motion",
            var: None,
            values: &["", "1"],
            takes: Takes::Now,
        },
        SettingId::BootHint => Link::Kept {
            key: "overlay_hint",
            var: Some("VELO_OVERLAY_HINT"),
            values: &["0", ""],
            takes: Takes::Now,
        },
        SettingId::PadChord => Link::Kept {
            key: PAD_CHORD,
            var: Some("VELO_OVERLAY_PAD_CHORD"),
            values: &["0", "1"],
            takes: Takes::Now,
        },
        SettingId::FrameWarp => Link::Kept {
            key: "frame_warp",
            var: Some("VELO_FRAME_WARP"),
            values: &["", "on"],
            takes: Takes::Start,
        },
        SettingId::DlssNr => Link::Kept {
            key: "dlss_nr",
            var: Some("VELO_DLSS_NR"),
            values: &["", "1"],
            takes: Takes::Start,
        },
        SettingId::HdrPaperWhite => Link::Opt {
            key: "hdr_game_nits",
            picks: &[
                "80", "100", "120", "150", "180", "200", "203", "220", "250", "300", "350", "400",
                "450", "500",
            ],
        },
        SettingId::KbmEnabled => Link::KbmEnabled,
        SettingId::KeyboardDriving => Link::KeyboardDriving,
        SettingId::HeatHaze => Link::Kept {
            key: "heatwave",
            var: None,
            values: &["0", "1"],
            takes: Takes::Start,
        },
        SettingId::DepthOfField => Link::Kept {
            key: "depth_of_field",
            var: Some("VELO_DOF"),
            values: &["off", "on"],
            takes: Takes::Now,
        },
        SettingId::Vignette => Link::Kept {
            key: "vignette",
            var: Some("VELO_VIGNETTE"),
            values: &["0", "1"],
            takes: Takes::Start,
        },
        SettingId::Resolution => Link::Opt {
            key: "resolution",
            picks: &[
                "",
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
        },
        SettingId::Vsync => Link::Kept {
            key: "vsync",
            var: Some("VELO_VSYNC"),
            values: &["0", "1"],
            takes: Takes::Now,
        },
        SettingId::RtGiUltra => Link::Kept {
            key: "rt_gi_ultra",
            var: Some("VELO_RT_GI_ULTRA"),
            values: &["0", "1"],
            takes: Takes::Start,
        },
        SettingId::ControlPreset => Link::Kept {
            key: "preset",
            var: None,
            values: &["default", "vodka", "classic", "custom"],
            takes: Takes::Now,
        },
        SettingId::FirstPerson => Link::Opt {
            key: "first_person",
            picks: &["off", "on"],
        },
        SettingId::TouchpadMap => Link::Kept {
            key: "ds_touchpad_map",
            var: Some("VELO_DS_TOUCHPAD_MAP"),
            values: &["0", "1"],
            takes: Takes::Now,
        },
        SettingId::PadFirstPerson => Link::Kept {
            key: "pad_first_person",
            var: Some("VELO_PAD_FIRST_PERSON"),
            values: &["off", "square_dpad_down", "stick_clicks", "steam_grip"],
            takes: Takes::Now,
        },
        SettingId::WindowMode => Link::Kept {
            key: "display_mode",
            var: Some("VELO_DISPLAY_MODE"),
            values: &["borderless", "fullscreen", "windowed"],
            takes: Takes::Now,
        },
        SettingId::HdrBrightness => Link::Kept {
            key: HDR_BRIGHTNESS,
            var: Some("VELO_HDR_BRIGHTNESS"),
            values: &HDR_BRIGHTNESS_STEPS,
            takes: Takes::Now,
        },
        SettingId::SharpenMode => Link::Kept {
            key: "sharpen_mode",
            var: Some("VELO_SHARPEN_MODE"),
            values: &SHARPEN_MODES,
            takes: Takes::Now,
        },
        SettingId::DsTriggers => Link::Kept {
            key: "ds_triggers",
            var: Some("VELO_DS_TRIGGERS"),
            values: &["0", "1"],
            takes: Takes::Now,
        },
        SettingId::DsHaptics => Link::Kept {
            key: "ds_haptics",
            var: Some("VELO_DS_HAPTICS"),
            values: &["0", "1"],
            takes: Takes::Now,
        },
        SettingId::DsPs5Feel => Link::Kept {
            key: "ds_ps5_feel",
            var: Some("VELO_DS_PS5_FEEL"),
            values: &["auto", "on", "off"],
            takes: Takes::Start,
        },
        SettingId::Achievements => Link::Achievements,
        SettingId::AimVignette => Link::Kept {
            key: "aim_vignette",
            var: Some("VELO_AIM_VIGNETTE"),
            values: &["0", "1"],
            takes: Takes::Start,
        },
        SettingId::PerfOverlayStyle => Link::Kept {
            key: "perf_overlay_style",
            var: Some("VELO_PERF_OVERLAY_STYLE"),
            values: &["modern", "classic"],
            takes: Takes::Now,
        },
        SettingId::PerfCorner => Link::Kept {
            key: "panel_corner",
            var: Some("VELO_PANEL_CORNER"),
            values: &[
                "top-right",
                "top-center",
                "top-left",
                "bottom-right",
                "bottom-left",
            ],
            takes: Takes::Now,
        },
        SettingId::ShaderToast => Link::Kept {
            key: "shader_toast",
            var: Some("VELO_SHADER_TOAST"),
            values: &["0", "1"],
            takes: Takes::Now,
        },
        SettingId::WeatherFix => Link::Kept {
            key: "weather_fix",
            var: Some("VELO_WEATHER_FIX"),
            values: &["0", "1"],
            takes: Takes::Start,
        },
        SettingId::RainFix => Link::Kept {
            key: "rain_fix",
            var: Some("VELO_RAIN_FIX"),
            values: &["0", "1"],
            takes: Takes::Now,
        },
        SettingId::FirstPersonFov => Link::Opt {
            key: "first_person_fov",
            picks: &FIRST_PERSON_FOV_PICKS,
        },
        SettingId::LookSensitivity => Link::Start {
            key: "sensitivity",
            picks: &["0.25", "0.5", "0.75", "1", "1.25", "1.5", "2", "3"],
        },
        SettingId::InvertY => Link::Start {
            key: "invert_y",
            picks: &["0", "1"],
        },
        SettingId::WheelInvert => Link::Start {
            key: "wheel_invert",
            picks: &["0", "1"],
        },
        SettingId::VehicleAutoCenter => Link::Start {
            key: "vehicle_auto_center",
            picks: &["1", "auto", "0"],
        },
        SettingId::MixedInput => Link::Start {
            key: "mixed_input",
            picks: &["off", "on"],
        },
        SettingId::TextureBias => Link::Opt {
            key: "texture_bias",
            picks: &["auto", "0", "0.25", "0.5", "0.75", "1", "1.25", "1.5", "2"],
        },
        SettingId::CardBudget if velo_config::active_path().is_some() => Link::Canon,
        SettingId::CardBudget => Link::Start {
            key: "card_budget",
            picks: &["", "4096", "6144", "8192", "10240", "12288"],
        },
        SettingId::ScalingMode => Link::Opt {
            key: "scaling_mode",
            picks: &[
                "", "1/1", "1/2", "2/3", "3/4", "4/5", "5/6", "7/8", "9/10", "11/12", "14/15",
                "29/30",
            ],
        },
        SettingId::Taa => Link::Opt {
            key: "taa",
            picks: &["", "0", "1", "2"],
        },
        SettingId::Gamma => Link::Opt {
            key: "gamma",
            picks: &[
                "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14",
                "15", "16", "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "28",
                "29", "30",
            ],
        },
        SettingId::StreamBudget if velo_config::active_path().is_some() => Link::Canon,
        SettingId::StreamBudget => Link::Start {
            key: "stream_budget",
            picks: &["", "2000", "3000", "4000", "5000", "6000"],
        },
        SettingId::MotionBlurLimit => Link::Opt {
            key: "motion_blur_limit",
            picks: &["4", "8", "12", "16", "24", "32"],
        },
        SettingId::SyncInterval => Link::Opt {
            key: "sync_interval",
            picks: &["", "1", "2", "3", "4"],
        },
        SettingId::HdrTonemap => Link::Opt {
            key: "hdr_tonemap",
            picks: &[
                "game", "off", "renodrt", "renodx", "psychov", "aces", "dice", "reinhard",
            ],
        },
        SettingId::MfgUnlocker => Link::Start {
            key: "mfg_unlocker",
            picks: &["auto", "0"],
        },
        SettingId::ViewDistance
        | SettingId::SoftShadows
        | SettingId::LodScale
        | SettingId::Aniso16
        | SettingId::HairTileShadows
        | SettingId::TreeTessellation
        | SettingId::RrRtBlend
        | SettingId::DirectionalShadowQuality
        | SettingId::LocalShadowQuality
        | SettingId::VolumetricsQuality
        | SettingId::ReflectionQuality
        | SettingId::WaterQuality
        | SettingId::FramePacing
        | SettingId::NoTearing
        | SettingId::BackgroundFps
        | SettingId::HdrAuto
        | SettingId::DsHapticsGain
        | SettingId::DsTriggerStrength
        | SettingId::DsTriggerRumble
        | SettingId::DsSpeaker
        | SettingId::DsSpeakerGain
        | SettingId::DsPoliceRadio
        | SettingId::DsLightbar
        | SettingId::HudSpecs
        | SettingId::DlssNrIntensity
        | SettingId::DlssNrStructure
        | SettingId::DlssNrTone
        | SettingId::DlssNrSkin
        | SettingId::DlssNrBuild
        | SettingId::FrameWarpWithFg
        | SettingId::WaterDisturberOrder => Link::Canon,
        SettingId::GraphicsPreset => Link::Template,
        SettingId::RawTweaks => Link::Session,
        SettingId::RawAmbientLightingQuality
        | SettingId::RawDesiredFps
        | SettingId::RawGlobalIlluminationQuality
        | SettingId::RawGraphicsQualityPreset
        | SettingId::RawLightingQuality
        | SettingId::RawMirrorQuality
        | SettingId::RawParticleQuality
        | SettingId::RawSubsurfaceScatterQuality
        | SettingId::RawTessellation
        | SettingId::RawTextureQuality
        | SettingId::RawAsyncComputeEnabled
        | SettingId::RawAlphaTransmission
        | SettingId::RawBvhQuality
        | SettingId::RawDamageModelsEnabled
        | SettingId::RawDecalQuality
        | SettingId::RawDecorationResolutionShift
        | SettingId::RawDeepsurfaceQuality
        | SettingId::RawDirectionalScreenSpaceShadowQuality
        | SettingId::RawFurDisplayQuality
        | SettingId::RawGrassLod
        | SettingId::RawHairGpuMemoryBudget
        | SettingId::RawHairSimulationQuality
        | SettingId::RawTexLodScaleGlobal
        | SettingId::RawTexLodScaleMatHigh
        | SettingId::RawTexLodScaleMatMed
        | SettingId::RawTexLodScaleMatLow
        | SettingId::RawTexLodScaleBuildings
        | SettingId::RawTexLodScaleObjects
        | SettingId::RawTexLodScaleHd
        | SettingId::RawTexLodScaleOrphanHd
        | SettingId::RawTexLodScaleLod
        | SettingId::RawTexLodScaleSlod1
        | SettingId::RawTexLodScaleSlod2
        | SettingId::RawTexLodScaleSlod3
        | SettingId::RawTexLodScaleSlod4
        | SettingId::RawSmallCullThreshold
        | SettingId::RawMaxTexUpgradesPerFrame
        | SettingId::RawTextureStreamingQuality
        | SettingId::RawLensFlaresScreenResDivExponent
        | SettingId::RawParticleLightingQuality
        | SettingId::RawPedMaxTextureQuality
        | SettingId::RawPedPropMaxTextureQuality
        | SettingId::RawPomQuality
        | SettingId::RawRtDirectionalShadows
        | SettingId::RawRtLocalShadows
        | SettingId::RawRtLodLightShadows
        | SettingId::RawRtDynamicShadows
        | SettingId::RawShadowAlphaShadowQuality
        | SettingId::RawShadowAlphaTintedShadows
        | SettingId::RawShadowGrassShadows
        | SettingId::RawShadowLongShadows
        | SettingId::RawShadowParticleShadows
        | SettingId::RawSharpenIntensity
        | SettingId::RawSsroSampleCount
        | SettingId::RawTransferQueuesEnabled
        | SettingId::RawTreeQuality
        | SettingId::RawImposterQuality
        | SettingId::RawVehicleLodBias
        | SettingId::RawVehicleMaxTextureQuality
        | SettingId::RawVehicleHdCount
        | SettingId::RawVolumetricsLightingQuality
        | SettingId::RawVolumetricsRaymarchQuality
        | SettingId::RawVolumetricsRaymarchResolutionUnclamped
        | SettingId::RawWaterLightingQuality
        | SettingId::RawWaterReflectionResX
        | SettingId::RawWaterReflectionResY
        | SettingId::RawWaterReflectionSsr
        | SettingId::RawWaterSimulationQuality
        | SettingId::RawWaterSurfaceWaveSimQuality
        | SettingId::RawWaterTessellationQuality
        | SettingId::RawWeaponMaxTextureQuality
        | SettingId::RawWorldHeightShadowQuality
        | SettingId::RawMapMsaa
        | SettingId::RawVrsEnabled
        | SettingId::RawTimecycleQuality
        | SettingId::RawManualMipBias
        | SettingId::RrRaw => Link::Canon,
        SettingId::RrPreset
        | SettingId::Exposure
        | SettingId::HudPlacement
        | SettingId::HudScale
        | SettingId::VramLimit
        | SettingId::NvapiCvv
        | SettingId::Language
        | SettingId::HdrExposure
        | SettingId::HdrHighlights
        | SettingId::HdrShadows
        | SettingId::HdrContrast
        | SettingId::HdrSaturation
        | SettingId::HdrHighlightSaturation
        | SettingId::HdrBlowout
        | SettingId::HdrBlackFloor
        | SettingId::HdrVignette
        | SettingId::HdrDither
        | SettingId::HdrHueCorrection
        | SettingId::HdrGradeStrength
        | SettingId::HdrWhiteClip
        | SettingId::HdrGammaCorrection
        | SettingId::HdrHueProcessor
        | SettingId::HdrPerChannel
        | SettingId::HdrBlowoutRestoration
        | SettingId::HdrSaturationCorrection
        | SettingId::HdrGradeHueCorrection
        | SettingId::HdrRenodxUpgrade => Link::Opt {
            key: setting_id.game_key().expect("game setting key"),
            picks: setting_id.spec().options,
        },
        SettingId::MotionBlurScale => Link::Opt {
            key: MOTION_BLUR_SCALE,
            picks: &["0.25", "0.5", "0.75", "1", "1.5", "2"],
        },
    }
}

fn takes(when: When) -> Takes {
    match when {
        When::Now => Takes::Now,
        When::Reset => Takes::Reset,
        When::Start(_) => Takes::Start,
    }
}

pub(super) fn opt(current_state: &State, lookup_key: &str) -> Result<usize, HostError> {
    current_state
        .opts
        .iter()
        .position(|this_opt| this_opt.def.key == lookup_key)
        .ok_or(HostError::Unavailable)
}

fn pick_of(
    current_state: &State,
    number: usize,
    contents: Option<&str>,
) -> Result<Pick, HostError> {
    match contents {
        None => Ok(None),
        Some(this_contents) => current_state.opts[number]
            .def
            .choices
            .iter()
            .position(|choice| choice.text == this_contents)
            .map(Some)
            .ok_or(HostError::Unavailable),
    }
}

pub(super) fn chosen(option: &Opt) -> Option<&str> {
    match &option.env {
        Some((contents, number)) => option
            .def
            .choices
            .iter()
            .find(|choice| choice.value == *number)
            .map_or(Some(contents.trim()), |this_choices| {
                Some(this_choices.text)
            }),
        None => option
            .wanted
            .map(|this_wanted| option.def.choices[this_wanted].text),
    }
}

pub(super) fn effective(option: &Opt) -> Option<&str> {
    if option.def.key == "frame_rate"
        && chosen(option).is_none()
        && let Some(limit) = option.launch_value
    {
        return option
            .def
            .choices
            .iter()
            .find(|choice| choice.text != "unlimited" && choice.value == limit)
            .map(|choice| choice.text);
    }
    chosen(option)
        .or_else(|| {
            option
                .title
                .and_then(|this_title| {
                    option
                        .def
                        .choices
                        .iter()
                        .find(|choice| choice.value == this_title)
                })
                .map(|item| item.text)
        })
        .or_else(|| option.def.target.layer_default())
}

pub(super) fn set_pick(
    current_state: &mut State,
    number: usize,
    contents: Option<&str>,
) -> Result<Takes, HostError> {
    if store::opt_lock(current_state, number).is_some() {
        return Err(HostError::Rejected);
    }
    let choice = pick_of(current_state, number, contents)?;
    if current_state.opts[number].env.is_none() && current_state.opts[number].wanted == choice {
        return Ok(takes(current_state.opts[number].when(current_state.live)));
    }
    Ok(takes(store::apply_pick(current_state, number, choice)))
}

fn upscaler_text(_s: &State, number: u16) -> Result<&'static str, HostError> {
    match UPSCALERS.get(usize::from(number)) {
        Some(upscaler) => Ok(*upscaler),
        None => Err(HostError::Rejected),
    }
}

pub(super) fn rr_text(
    current_state: &State,
    number: u16,
) -> Result<Option<&'static str>, HostError> {
    let opt_result = opt(current_state, UPSCALER)?;
    let now = chosen(&current_state.opts[opt_result]);
    let dlss = matches!(now, Some(DLSS | DLSS_RR));
    match (number, now) {
        (value::OFF, Some(DLSS_RR)) => Ok(Some(DLSS)),
        (value::OFF, _) => Ok(None),
        (value::ON, None) => Ok(Some(DLSS_RR)),
        (value::ON, _) if dlss => Ok(Some(DLSS_RR)),
        _ => Err(HostError::Rejected),
    }
}

fn blur_choice(number: usize) -> Option<(&'static str, Option<&'static str>)> {
    BLUR_STEPS.get(number).map(|&step| {
        if step == "off" {
            ("off", None)
        } else {
            ("on", Some(step))
        }
    })
}

fn apply_blur(current_state: &mut State, number: u16) -> Result<Takes, HostError> {
    let (enabled, factor) = blur_choice(usize::from(number)).ok_or(HostError::Rejected)?;
    let blur = opt(current_state, MOTION_BLUR)?;
    let strength = opt(current_state, MOTION_BLUR_SCALE)?;
    if fixed(current_state, SettingId::MotionBlur) {
        return Err(HostError::Rejected);
    }

    // Resolve both picks before changing either. Off retains the saved strength.
    let enabled = pick_of(current_state, blur, Some(enabled))?;
    if let Some(factor) = factor {
        let factor = pick_of(current_state, strength, Some(factor))?;
        if current_state.opts[strength].env.is_some()
            || current_state.opts[strength].wanted != factor
        {
            current_state.store.ephemeral_opts.remove(MOTION_BLUR_SCALE);
            store::apply_pick(current_state, strength, factor);
        }
    }
    if current_state.opts[blur].env.is_some() || current_state.opts[blur].wanted != enabled {
        store::apply_pick(current_state, blur, enabled);
    }
    Ok(takes(current_state.opts[blur].when(current_state.live)))
}

fn shown_blur(current_state: &State) -> Option<u16> {
    let blur = &current_state.opts[opt(current_state, MOTION_BLUR).ok()?];
    let enabled = chosen(blur).map_or_else(
        || blur.title.is_none_or(|this_title| this_title != 0.0),
        |contents| contents.eq_ignore_ascii_case("on"),
    );
    if !enabled {
        return Some(value::OFF);
    }
    let strength = &current_state.opts[opt(current_state, MOTION_BLUR_SCALE).ok()?];
    let factor = match chosen(strength) {
        Some(contents) => contents.parse::<f64>().ok()?,
        None => strength.title.unwrap_or(1.0),
    };
    BLUR_STEPS[1..]
        .iter()
        .position(|contents| {
            contents
                .parse::<f64>()
                .is_ok_and(|step| (step - factor).abs() < 0.001)
        })
        .map(|item| item as u16 + 1)
}

fn start_row(lookup_key: &str) -> Result<(usize, &'static extra::Start), HostError> {
    let ok_or_result = extra::start(lookup_key).ok_or(HostError::Unavailable)?;
    Ok((ok_or_result, &extra::STARTS[ok_or_result]))
}

fn apply_start(
    current_state: &mut State,
    setting_id: SettingId,
    lookup_key: &str,
    picks: &[&str],
    number: u16,
) -> Result<Takes, HostError> {
    let (i, table_row) = start_row(lookup_key)?;
    let choice = *picks.get(usize::from(number)).ok_or(HostError::Rejected)?;
    let destination = table_row
        .values
        .iter()
        .position(|(value, _)| *value == choice)
        .ok_or(HostError::Rejected)?;
    if extra::fixed(i) {
        return Err(HostError::Rejected);
    }
    extra::set(current_state, i, destination).map_err(|_| HostError::Io)?;
    Ok(setting_id.spec().when)
}

fn shown_start(current_state: &State, lookup_key: &str, picks: &[&str]) -> Option<u16> {
    let (i, table_row) = start_row(lookup_key).ok()?;
    let value = table_row.values[extra::current(current_state, i)].0;
    picks
        .iter()
        .position(|choice| *choice == value)
        .and_then(|this_value| u16::try_from(this_value).ok())
}

#[derive(Clone, Copy)]
enum Field {
    Setting(&'static SettingDef),
    Raw(&'static RawBlockDef),
}

fn canon_of(setting_id: SettingId) -> Result<(&'static Canon, Field), HostError> {
    let canon = setting_id.canon().ok_or(HostError::Unavailable)?;
    let field = if canon.section == "raw_block" {
        RAW_BLOCK_REGISTRY
            .iter()
            .find(|raw_block_registry| raw_block_registry.key == canon.key)
            .map(Field::Raw)
    } else {
        REGISTRY
            .iter()
            .find(|registry| registry.section == canon.section && registry.key == canon.key)
            .map(Field::Setting)
    };
    Ok((canon, field.ok_or(HostError::Unavailable)?))
}

fn typed(field: Field, token: &str) -> Option<core::VeloValue> {
    match field {
        Field::Setting(definition) => typed_setting(definition, token),
        Field::Raw(raw_value) if !raw_value.accepts(token) => None,
        Field::Raw(raw_value) if raw_value.kind == BlockKind::Bool => {
            core::parse_tolerant_bool(token).map(core::VeloValue::Bool)
        }
        Field::Raw(_) => Some(core::VeloValue::from(token)),
    }
}

fn typed_setting(definition: &SettingDef, token: &str) -> Option<core::VeloValue> {
    if !definition.accepts(token) {
        return None;
    }
    match definition.kind {
        Kind::Bool => core::parse_tolerant_bool(token).map(core::VeloValue::Bool),
        Kind::IntRange { .. } => token.parse().ok().map(core::VeloValue::Int),
        Kind::FloatStep { .. } => token.parse().ok().map(core::VeloValue::Float),
        Kind::Enum(_) | Kind::Text => Some(core::VeloValue::from(token)),
    }
}

fn token_index(canon: &Canon, value: &core::VeloValue) -> Option<usize> {
    let number = match value {
        core::VeloValue::Bool(enabled) => {
            return canon
                .tokens
                .iter()
                .position(|token| *token == if *enabled { "on" } else { "off" });
        }
        core::VeloValue::Str(contents) => {
            if let Some(i) = canon
                .tokens
                .iter()
                .position(|token| token.eq_ignore_ascii_case(contents.trim()))
            {
                return Some(i);
            }
            contents.trim().parse::<f64>().ok()?
        }
        core::VeloValue::Int(int) => *int as f64,
        core::VeloValue::Float(float) => *float,
        _ => return None,
    };
    canon.tokens.iter().position(|token| {
        token
            .parse::<f64>()
            .is_ok_and(|stop| (stop - number).abs() < 1e-6)
    })
}

fn reread_canon(current_state: &mut State) {
    current_state.store.canon_doc = OnceCell::new();
    current_state.store.canon_edits.clear();
}

fn canon_doc(current_state: &State) -> &VeloDoc {
    current_state.store.canon_doc.get_or_init(|| {
        velo_config::active_path()
            .and_then(|file_path| velo_config::canonical_snapshot(&file_path).ok())
            .unwrap_or_default()
    })
}

fn shown_canon(current_state: &State, setting_id: SettingId) -> Option<u16> {
    if let Some(&canon_edit) = current_state.store.canon_edits.get(&setting_id.index()) {
        return Some(canon_edit);
    }
    let (canon, _) = canon_of(setting_id).ok()?;
    match canon_doc(current_state).get(canon.section, canon.key) {
        Some(value) => {
            token_index(canon, value).and_then(|this_value| u16::try_from(this_value).ok())
        }
        None => Some(setting_id.spec().default),
    }
}

fn canon_edit(setting_id: SettingId, number: u16) -> Result<PendingVeloEdit, HostError> {
    let (canon, field) = canon_of(setting_id)?;
    let token = *canon
        .tokens
        .get(usize::from(number))
        .ok_or(HostError::Rejected)?;
    let value = match token {
        "" => None,
        token => Some(typed(field, token).ok_or(HostError::Rejected)?),
    };
    Ok(PendingVeloEdit::Canonical {
        section: canon.section,
        key: canon.key,
        value,
    })
}

const SAVED_TEMPLATE_SLOTS: usize = SAVED_PRESET_SLOTS;

fn templates(current_state: &State) -> &[Template] {
    current_state.store.templates.get_or_init(|| {
        let stored = velo_config::active_path()
            .map(|file_path| saved_templates(&presets_dir(&file_path)))
            .unwrap_or_default();
        BUILTIN_PRESETS.iter().cloned().chain(stored).collect()
    })
}

fn presets_dir(lmb: &Path) -> PathBuf {
    lmb.parent().unwrap_or(Path::new(".")).join("presets")
}

fn saved_templates(folder: &Path) -> Vec<Template> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|record| record.ok().map(|record| record.path()))
        .filter(|file_path| file_path.extension().is_some_and(|ext| ext == "toml"))
        .collect();
    files.sort();
    files
        .iter()
        .filter_map(|file_path| templates::import_preset(&fs::read_to_string(file_path).ok()?).ok())
        .map(|imported| imported.preset)
        .take(SAVED_TEMPLATE_SLOTS)
        .collect()
}

fn template_choice(templates: &[Template], name: &str) -> u16 {
    templates
        .iter()
        .position(|template| template.name == name)
        .and_then(|value| u16::try_from(value + 1).ok())
        .unwrap_or(0)
}

fn detect_template(everything: &[Template], document: &VeloDoc) -> u16 {
    template_choice(
        everything,
        templates::detect_active_preset(document, everything),
    )
}

fn shown_template(current_state: &State) -> u16 {
    current_state
        .store
        .template
        .unwrap_or_else(|| detect_template(templates(current_state), canon_doc(current_state)))
}

fn template_edit(current_state: &State, number: u16) -> Result<PendingVeloEdit, HostError> {
    let everything = templates(current_state);
    let template = match usize::from(number).checked_sub(1) {
        None => None,
        Some(i) => Some(everything.get(i).ok_or(HostError::Rejected)?.clone()),
    };
    let builtin = template.as_ref().filter(|this_template| {
        BUILTIN_PRESETS
            .iter()
            .any(|builtin_preset| builtin_preset.name == this_template.name)
    });
    let profile = builtin.map_or_else(
        || "custom".to_owned(),
        |this_builtin| this_builtin.name.clone(),
    );
    Ok(PendingVeloEdit::Template { template, profile })
}

/// The saved templates' names for the sheet's Graphics Preset slots after the five built in.
pub(super) fn saved_template_names(current_state: &State) -> Vec<String> {
    templates(current_state)
        .iter()
        .skip(BUILTIN_PRESETS.len())
        .map(|item| item.name.clone())
        .collect()
}

pub(super) fn frame_warp_on(current_state: &State) -> bool {
    shown(current_state, SettingId::FrameWarp) == Some(value::ON)
}

fn apply_latency(current_state: &mut State, number: u16) -> Result<Takes, HostError> {
    let reflex = match number {
        FRAME_WARP_CHOICE => "on",
        _ => *REFLEX_PICKS
            .get(usize::from(number))
            .ok_or(HostError::Rejected)?,
    };
    let warp = number == FRAME_WARP_CHOICE;
    let warp_changes = warp != frame_warp_on(current_state);
    if warp_changes && fixed(current_state, SettingId::FrameWarp) {
        return Err(HostError::Rejected);
    }
    let opt_result = opt(current_state, REFLEX)?;
    let takes = set_pick(current_state, opt_result, Some(reflex))?;
    if !warp_changes {
        return Ok(takes);
    }
    apply(current_state, SettingId::FrameWarp, u16::from(warp))?;
    Ok(Takes::Start)
}

fn shown_opt(
    current_state: &State,
    setting_id: SettingId,
    lookup_key: &str,
    picks: &[&str],
) -> Option<u16> {
    let this_opt = &current_state.opts[opt(current_state, lookup_key).ok()?];
    if setting_id == SettingId::Resolution && chosen(this_opt).is_none() {
        return Some(setting_id.spec().default);
    }
    let contents = effective(this_opt).unwrap_or("");
    let unset =
        chosen(this_opt).is_none() && this_opt.launch_value.is_none() && this_opt.title.is_none();
    picks
        .iter()
        .position(|choice| choice.eq_ignore_ascii_case(contents))
        .or_else(|| {
            picks
                .iter()
                .position(|choice| choice.is_empty())
                .filter(|_| unset)
        })
        .and_then(|value| u16::try_from(value).ok())
}

fn profile_index(profile: crate::modules::gameinput::mouse::Profile) -> u16 {
    use crate::modules::gameinput::mouse::Profile;
    match profile {
        Profile::Modern => 0,
        Profile::Vodka => 1,
        Profile::Classic => 2,
        Profile::Custom => 3,
    }
}

pub(super) fn apply(
    current_state: &mut State,
    setting_id: SettingId,
    v: u16,
) -> Result<Takes, HostError> {
    if fixed(current_state, setting_id) {
        return Err(HostError::Rejected);
    }
    match link(setting_id) {
        Link::Opt {
            key: lookup_key,
            picks,
        } => {
            let opt_result = opt(current_state, lookup_key)?;
            let contents = *picks.get(usize::from(v)).ok_or(HostError::Rejected)?;
            set_pick(
                current_state,
                opt_result,
                Some(contents).filter(|content| !content.is_empty()),
            )
        }
        Link::MotionBlur => apply_blur(current_state, v),
        Link::Start {
            key: lookup_key,
            picks,
        } => apply_start(current_state, setting_id, lookup_key, picks, v),
        Link::Upscaler => {
            let opt_result = opt(current_state, UPSCALER)?;
            let contents = upscaler_text(current_state, v)?;
            set_pick(current_state, opt_result, Some(contents))
        }
        Link::RayReconstruction => {
            let opt_result = opt(current_state, UPSCALER)?;
            match rr_text(current_state, v)? {
                Some(contents) => set_pick(current_state, opt_result, Some(contents)),
                None => Ok(takes(
                    current_state.opts[opt_result].when(current_state.live),
                )),
            }
        }
        Link::Kept {
            key: lookup_key,
            values,
            takes,
            ..
        } => {
            let retained = values.get(usize::from(v)).ok_or(HostError::Rejected)?;
            match setting_id {
                SettingId::WindowMode => {
                    if !velo_gpu::set_borderless(matches!(v, 0 | 1)) {
                        current_state.store.edited.insert(lookup_key);
                        return Ok(Takes::Start);
                    }
                }
                SettingId::PerfHud => {
                    ingame::set_hud_mode(v as u8);
                    if !ingame::usable() || perf::classic_pinned() {
                        perf::set_size(velo_gpu::overlay::perf::Size::of(u32::from(v)));
                    }
                }
                SettingId::PerfOverlayStyle => {
                    let style = Style::from_choice(v as u8);
                    perf::set_style(style);
                }
                SettingId::PerfCorner => {
                    let _ = panels::set("panel_corner", retained);
                }
                SettingId::ShaderToast => {
                    perf::set_shader_toast(v == value::ON);
                }
                SettingId::Vsync => velo_gpu::set_vsync(v == value::ON),
                SettingId::DlssPreset => velo_gpu::dlss::set_sr_preset(retained),
                SettingId::ControlPreset => {
                    use crate::modules::gameinput::mouse::{Profile, set_profile};
                    set_profile(Profile::parse(retained).ok_or(HostError::Rejected)?)
                        .map_err(|_| HostError::Io)?;
                }
                SettingId::Prompts => hook::set_mode(v as u8),
                SettingId::DsTriggers => gameinput::set_adaptive_triggers(v == value::ON),
                SettingId::DsHaptics => gameinput::set_haptics(v == value::ON),
                SettingId::DepthOfField => set_dof_enabled(v == value::ON),
                SettingId::RainFix => set_rain_fix_enabled(v == value::ON),
                SettingId::TouchpadMap => gameinput::set_touchpad_map(v == value::ON),
                SettingId::PadFirstPerson => gameinput::set_pad_first_person(v as u8),
                SettingId::Vignette if vignette_live() => {
                    tonemap::set_vignette_off(v == value::OFF)
                }
                SettingId::HdrBrightness => {
                    tonemap::set_brightness(retained.parse().map_err(|_| HostError::Rejected)?);
                }
                SettingId::SharpenMode => {
                    sharpen::set_mode(sharpen_mode(v).ok_or(HostError::Rejected)?)
                }
                _ => {}
            }
            current_state.store.edited.insert(lookup_key);
            Ok(kept_timing(setting_id, takes))
        }
        Link::KbmEnabled => match v {
            value::OFF | value::ON => {
                use crate::modules::gameinput::mouse;
                if mouse::controls_mode() == mouse::ControlsMode::Pad {
                    Err(HostError::Rejected)
                } else {
                    mouse::set_live_enabled(v == value::ON)
                        .map(|_| Takes::Now)
                        .map_err(|_| HostError::Io)
                }
            }
            _ => Err(HostError::Rejected),
        },
        Link::KeyboardDriving => match v {
            value::OFF | value::ON => {
                crate::modules::gameinput::mouse::set_keyboard_driving(v == value::ON)
                    .map(|_| Takes::Now)
                    .map_err(|_| HostError::Io)
            }
            _ => Err(HostError::Rejected),
        },
        Link::Achievements => match v {
            value::OFF | value::ON => {
                if lock_reason(current_state, setting_id).is_some() {
                    return Err(HostError::Rejected);
                }
                let mut cfg = achievements::config();
                cfg.enabled = v == value::ON;
                achievements::set_config(cfg);
                Ok(Takes::Now)
            }
            _ => Err(HostError::Rejected),
        },
        Link::Latency => apply_latency(current_state, v),
        Link::Canon => {
            canon_edit(setting_id, v)?;
            if velo_config::active_path().is_none() {
                return Err(HostError::Unavailable);
            }
            if setting_id == SettingId::RrRaw && v == value::ON {
                let crisp_needed =
                    shown(current_state, SettingId::RtQuality) == Some(value::RT_STOCK);
                if crisp_needed && fixed(current_state, SettingId::RtQuality) {
                    return Err(HostError::Rejected);
                }
                let upscaler = opt(current_state, UPSCALER)?;
                if chosen(&current_state.opts[upscaler]) != Some(DLSS_RR) {
                    set_pick(current_state, upscaler, Some(DLSS_RR))?;
                }
                if crisp_needed {
                    current_state.store.edited.insert(RT_ULTRA);
                    store::set_cached_value(current_state, RT_ULTRA, Some("crisp"));
                }
            }
            current_state
                .store
                .canon_edits
                .insert(setting_id.index(), v);
            Ok(Takes::Start)
        }
        Link::Session => {
            current_state.store.raw_tweaks = v == value::ON;
            Ok(Takes::Now)
        }
        Link::Template => {
            template_edit(current_state, v)?;
            if velo_config::active_path().is_none() {
                return Err(HostError::Unavailable);
            }
            current_state.store.template = Some(v);
            Ok(Takes::Start)
        }
    }
}

fn persist(current_state: &mut State, setting_id: SettingId, number: u16) -> Result<(), HostError> {
    let o = match link(setting_id) {
        Link::Kept {
            key: lookup_key,
            values,
            ..
        } => {
            let retained = values.get(usize::from(number)).ok_or(HostError::Rejected)?;
            return store::write_value(
                current_state,
                lookup_key,
                (!retained.is_empty()).then_some(*retained),
            )
            .map_err(|_| HostError::Io);
        }
        Link::KbmEnabled | Link::KeyboardDriving | Link::Start { .. } => return Ok(()),
        Link::Canon | Link::Template => return Err(HostError::Unavailable),
        Link::Session => return Ok(()),
        Link::Latency => {
            store::persist_pick(current_state, opt(current_state, REFLEX)?)
                .map_err(|_| HostError::Io)?;
            return persist(
                current_state,
                SettingId::FrameWarp,
                u16::from(number == FRAME_WARP_CHOICE),
            );
        }
        Link::Achievements => {
            let mut cfg = achievements::config();
            cfg.enabled = number == value::ON;
            return achievements::update_config(cfg).map_err(|_| HostError::Io);
        }
        Link::MotionBlur => {
            let (_, factor) = blur_choice(usize::from(number)).ok_or(HostError::Rejected)?;
            let blur = opt(current_state, MOTION_BLUR)?;
            let result = if factor.is_some()
                && !current_state
                    .store
                    .ephemeral_opts
                    .contains(MOTION_BLUR_SCALE)
            {
                store::persist_picks(
                    current_state,
                    &[blur, opt(current_state, MOTION_BLUR_SCALE)?],
                )
            } else {
                store::persist_pick(current_state, blur)
            };
            return result.map_err(|_| HostError::Io);
        }
        Link::Opt {
            key: lookup_key, ..
        } => opt(current_state, lookup_key)?,
        Link::Upscaler | Link::RayReconstruction => opt(current_state, UPSCALER)?,
    };
    store::persist_pick(current_state, o).map_err(|_| HostError::Io)
}

const HDR_PEAK_DISPLAY: &str = "display";

/// Baseline for settings whose files describe the next launch. Sample the same switches
/// their consumers read, before a native edit can change the saved value.
pub(super) struct StartupSwitches {
    hdr: bool,
    frame_warp: bool,
    neural_rendering: bool,
    gi_ultra: bool,
}

impl StartupSwitches {
    pub(super) fn read() -> Self {
        Self {
            hdr: hdr::hdr_enabled(),
            frame_warp: framewarp::wanted(),
            neural_rendering: nr::wanted(),
            gi_ultra: gi_ultra_allowed(env::var("VELO_RT_GI_ULTRA").ok().as_deref()),
        }
    }

    fn choice(&self, setting_id: SettingId) -> Option<u16> {
        Some(u16::from(match setting_id {
            SettingId::Hdr => self.hdr,
            SettingId::FrameWarp => self.frame_warp,
            SettingId::DlssNr => self.neural_rendering,
            SettingId::RtGiUltra => self.gi_ultra,
            _ => return None,
        }))
    }
}

pub(super) fn shown(current_state: &State, setting_id: SettingId) -> Option<u16> {
    let index = |number: usize| u16::try_from(number).ok();
    match link(setting_id) {
        Link::Opt {
            key: lookup_key,
            picks,
        } => shown_opt(current_state, setting_id, lookup_key, picks),
        Link::Latency if frame_warp_on(current_state) => Some(FRAME_WARP_CHOICE),
        Link::Latency => shown_opt(current_state, setting_id, REFLEX, &REFLEX_PICKS),
        Link::Upscaler => {
            let opt_result = opt(current_state, UPSCALER).ok()?;
            // Show the user's selection in the editor. The performance panel separately
            // reports what the current device can actually run.
            match chosen(&current_state.opts[opt_result]) {
                Some(selection) => upscaler_row(selection),
                None => upscaler_index(velo_gpu::dlss::effective_upscaler()),
            }
        }
        Link::RayReconstruction => {
            let contents = chosen(&current_state.opts[opt(current_state, UPSCALER).ok()?]);
            Some(u16::from(contents.is_some_and(|this_contents| {
                this_contents.eq_ignore_ascii_case(DLSS_RR)
            })))
        }
        Link::MotionBlur => shown_blur(current_state),
        Link::Start {
            key: lookup_key,
            picks,
        } => shown_start(current_state, lookup_key, picks),
        Link::KbmEnabled => Some(u16::from(crate::modules::gameinput::mouse::live_enabled())),
        Link::KeyboardDriving => Some(u16::from(
            crate::modules::gameinput::mouse::keyboard_driving_wanted(),
        )),
        Link::Achievements => Some(u16::from(achievements::config().enabled)),
        Link::Canon => shown_canon(current_state, setting_id),
        Link::Session => Some(u16::from(current_state.store.raw_tweaks)),
        Link::Template => Some(shown_template(current_state)),
        Link::Kept {
            key: lookup_key,
            var: variable,
            values,
            ..
        } => {
            if !current_state.store.edited.contains(lookup_key)
                && let Some(v) = current_state
                    .store
                    .startup_switches
                    .as_ref()
                    .and_then(|boot| boot.choice(setting_id))
            {
                return Some(v);
            }
            if setting_id == SettingId::FrameWarp
                && !current_state.store.edited.contains(lookup_key)
                && velo_config::active_path().is_some()
            {
                if let Some(chosen_mode) = canon_doc(current_state)
                    .get("graphics", "latency_mode")
                    .and_then(core::VeloValue::as_str)
                {
                    return match chosen_mode.trim().to_ascii_lowercase().as_str() {
                        "frame_warp" => Some(value::ON),
                        "reflex" => Some(value::OFF),
                        _ => None,
                    };
                }
            }
            if setting_id == SettingId::PerfHud
                && !current_state.store.edited.contains(lookup_key)
                && extra::launch_seed("VELO_PERF_OVERLAY")
            {
                return Some(inherited_hud(env::var("VELO_PERF_OVERLAY").ok().as_deref()));
            }
            let environment = variable
                .filter(|this_variable| {
                    !current_state.store.edited.contains(lookup_key)
                        && (extra::launch_seed(this_variable)
                            || extra::explicit_override(this_variable))
                })
                .map(|variable| env::var(variable).ok());
            let retained = kept_text(
                lookup_key,
                environment,
                store::value(current_state, lookup_key),
            );
            // Inherit the former F9 counter until the user chooses a HUD mode.
            // An explicit off must survive the next settings snapshot.
            if setting_id == SettingId::PerfHud && retained.is_none() {
                let legacy = env::var("VELO_PERF_OVERLAY")
                    .ok()
                    .or_else(|| store::value(current_state, "perf_overlay"));
                return Some(inherited_hud(legacy.as_deref()));
            }
            match retained.as_deref() {
                Some(contents) if lookup_key == HDR_BRIGHTNESS => {
                    brightness_index(contents).and_then(index)
                }
                Some(contents) => {
                    let contents = if lookup_key == "fg_backend" {
                        contents.trim()
                    } else {
                        env_alias(lookup_key, contents.trim())
                    };
                    kept_index(lookup_key, values, contents).and_then(index)
                }
                None if setting_id == SettingId::SharpenMode => {
                    Some(sharpen_index(sharpen::mode()))
                }
                None if setting_id == SettingId::ControlPreset => {
                    Some(profile_index(crate::modules::gameinput::mouse::profile()))
                }
                None => Some(setting_id.spec().default),
            }
        }
    }
}

pub(super) fn brightness_index(contents: &str) -> Option<usize> {
    let desired: f64 = contents.trim().parse().ok()?;
    HDR_BRIGHTNESS_STEPS.iter().position(|step| {
        step.parse::<f64>()
            .is_ok_and(|step| (step - desired).abs() < 0.001)
    })
}

pub(super) fn sharpen_mode(number: u16) -> Option<velo_gpu::sharpen::Mode> {
    use velo_gpu::sharpen::Mode;
    match number {
        value::SHARPEN_NIS => Some(Mode::Nis),
        value::SHARPEN_CAS => Some(Mode::Cas),
        _ => None,
    }
}

fn sharpen_index(chosen_mode: velo_gpu::sharpen::Mode) -> u16 {
    match chosen_mode {
        velo_gpu::sharpen::Mode::Nis => value::SHARPEN_NIS,
        velo_gpu::sharpen::Mode::Cas => value::SHARPEN_CAS,
    }
}

fn inherited_hud(legacy: Option<&str>) -> u16 {
    use velo_gpu::overlay::perf::Size;
    match legacy.map(Size::from_setting) {
        Some(Size::Off) => value::HUD_OFF,
        None | Some(Size::Small) => value::HUD_COMPACT,
        Some(Size::Medium) => value::HUD_EXPANDED,
    }
}

fn upscaler_index(upscaler: u32) -> Option<u16> {
    use velo_gpu::dlss;
    let contents = match upscaler {
        dlss::DLSS => DLSS,
        dlss::DLSS_RR => DLSS_RR,
        dlss::FSR => "fsr",
        dlss::XESS => "xess",
        dlss::OWN => "off",
        dlss::DITTO => "dittosr",
        _ => return None,
    };
    upscaler_row(contents)
}

fn upscaler_row(contents: &str) -> Option<u16> {
    UPSCALERS
        .iter()
        .position(|upscaler| upscaler.eq_ignore_ascii_case(contents))
        .and_then(|value| u16::try_from(value).ok())
}

fn kept_text(
    lookup_key: &str,
    environment: Option<Option<String>>,
    stored: Option<String>,
) -> Option<String> {
    match environment {
        Some(environment) => environment
            .map(|this_environment| env_alias(lookup_key, this_environment.trim()).to_owned()),
        None => stored,
    }
}

fn env_alias<'a>(lookup_key: &str, retained: &'a str) -> &'a str {
    match lookup_key {
        "fg_backend" if retained.eq_ignore_ascii_case("auto") => "",
        "fg_backend" if retained.eq_ignore_ascii_case("sl") => "streamline",
        RT_ULTRA if retained.eq_ignore_ascii_case("off") => "",
        "ds_triggers" | "ds_haptics" if retained.eq_ignore_ascii_case("auto") => "1",
        "ds_ps5_feel" => gameinput::ps5_feel_choice(retained),
        "vsync" | "rt_gi_ultra" | "vignette" | "aim_vignette" | "heatwave" | "weather_fix"
        | "rain_fix" | "ds_touchpad_map" | "ds_triggers" | "ds_haptics" | "shader_toast" => {
            match velo_config::parse_tolerant_bool(retained) {
                Some(true) => "1",
                Some(false) => "0",
                None => retained,
            }
        }
        "depth_of_field" => match velo_config::parse_tolerant_bool(retained) {
            Some(true) => "on",
            Some(false) => "off",
            None => retained,
        },
        "prompts" => velo_config::prompt_choice(retained).unwrap_or(retained),
        "overlay_reduce_motion" => match velo_config::parse_tolerant_bool(retained) {
            Some(true) => "1",
            Some(false) => "",
            None => retained,
        },
        "frame_warp" => match retained.to_ascii_lowercase().as_str() {
            "1" | "on" | "true" | "native" | "ngx" | "yes" | "reflex2" => "on",
            "0" | "off" | "false" | "no" => "",
            _ => retained,
        },
        "hdr" | "dlss_nr" => match retained.to_ascii_lowercase().as_str() {
            "1" | "on" | "true" | "yes" => "1",
            "0" | "off" | "false" | "no" => "",
            _ => retained,
        },
        "pad_first_person" => match retained.to_ascii_lowercase().as_str() {
            "square+dpad_down" | "x_dpad_down" | "3" => "square_dpad_down",
            "" | "default" | "0" | "false" | "no" | "none" => "off",
            "1" => "stick_clicks",
            "2" => "steam_grip",
            _ => retained,
        },
        "overlay_hud" => velo_config::hud_mode(retained).unwrap_or(retained),
        "perf_overlay_style" => {
            velo_config::perf_overlay_style_choice(retained).unwrap_or(retained)
        }
        "panel_corner" => velo_config::panel_corner_choice(retained).unwrap_or(retained),
        "sharpen_mode" => velo_config::sharpen_mode_choice(retained).unwrap_or(retained),
        "display_mode" if retained.eq_ignore_ascii_case("exclusive") => "fullscreen",
        DLSS_PRESET => velo_config::dlss_preset_choice(retained).unwrap_or(retained),
        _ => retained,
    }
}

fn fixed(current_state: &State, setting_id: SettingId) -> bool {
    lock_reason(current_state, setting_id).is_some()
}

pub(super) fn lock_reason(current_state: &State, setting_id: SettingId) -> Option<LockReason> {
    let by_environment = |lookup_key| {
        opt(current_state, lookup_key)
            .ok()
            .and_then(|value| store::opt_lock(current_state, value))
    };
    let by_variable = |var: &str| {
        current_state
            .store
            .lock_policy
            .reason(var, extra::launch_seed(var))
    };
    match link(setting_id) {
        Link::Kept { .. } if setting_id == SettingId::PerfHud => by_variable("VELO_PERF_OVERLAY"),
        Link::Kept { var, .. } => var.and_then(by_variable),
        Link::Opt {
            key: lookup_key, ..
        } => by_environment(lookup_key),
        Link::MotionBlur => {
            by_environment(MOTION_BLUR).or_else(|| by_environment(MOTION_BLUR_SCALE))
        }
        Link::Upscaler | Link::RayReconstruction => by_environment(UPSCALER),
        Link::KbmEnabled => (crate::modules::gameinput::mouse::controls_mode()
            == ControlsMode::Pad)
            .then_some(LockReason::Launch),
        Link::KeyboardDriving => None,
        Link::Start {
            key: lookup_key, ..
        } => start_row(lookup_key)
            .ok()
            .and_then(|(_, table_row)| extra::variable(table_row))
            .and_then(by_variable),
        Link::Achievements => by_variable("VELO_ACHIEVEMENTS"),
        Link::Latency => by_environment(REFLEX),
        Link::Canon => match canon_of(setting_id) {
            Ok((_, Field::Setting(definition))) => match definition.backend {
                Backend::Engine(var) if var.starts_with("VELO_") => by_variable(var),
                _ => None,
            },
            _ => None,
        },
        Link::Session | Link::Template => None,
    }
}

fn hinted(settings: Settings) -> Settings {
    static HINT_DISABLED: OnceLock<bool> = OnceLock::new();
    let disabled = *HINT_DISABLED.get_or_init(|| ingame::hint_disabled(env::vars()));
    if disabled {
        settings.with(SettingId::BootHint, value::OFF)
    } else {
        settings
    }
}

fn kept_index(lookup_key: &str, values: &[&str], retained: &str) -> Option<usize> {
    values
        .iter()
        .position(|value| value.eq_ignore_ascii_case(retained))
        .or_else(|| {
            let begin = extra::STARTS.iter().find(|start| start.key == lookup_key)?;
            let default = begin.values.first()?.0;
            if default.eq_ignore_ascii_case(retained) {
                values.iter().position(|value| value.is_empty())
            } else {
                None
            }
        })
}

fn boot_from(current_state: &State) -> Settings {
    SettingId::ALL
        .into_iter()
        .fold(Settings::defaults(), |settings, identifier| {
            match shown(current_state, identifier) {
                Some(v) => settings.with(identifier, v),
                None => settings.with_unknown(identifier),
            }
        })
}

pub(super) fn vignette_live() -> bool {
    tonemap::vignette_switchable_at_runtime()
}

fn kept_timing(setting_id: SettingId, takes: Takes) -> Takes {
    if setting_id == SettingId::Vignette && vignette_live() {
        Takes::Now
    } else {
        takes
    }
}

fn timing(current_state: &State, setting_id: SettingId) -> Takes {
    if setting_id == SettingId::FrameGen
        && (frame_generation_needs_streamline_restart() || frame_generator_awaits_restart())
    {
        return Takes::Start;
    }
    match link(setting_id) {
        Link::Kept { takes, .. } => kept_timing(setting_id, takes),
        Link::KbmEnabled | Link::KeyboardDriving | Link::Achievements | Link::Session => Takes::Now,
        Link::Start { .. } | Link::Canon | Link::Template => setting_id.spec().when,
        Link::Opt {
            key: lookup_key, ..
        } => opt(current_state, lookup_key).map_or(setting_id.spec().when, |value| {
            takes(current_state.opts[value].when(current_state.live))
        }),
        Link::Latency if frame_warp_on(current_state) => Takes::Start,
        Link::Latency => opt(current_state, REFLEX).map_or(setting_id.spec().when, |value| {
            takes(current_state.opts[value].when(current_state.live))
        }),
        Link::MotionBlur => opt(current_state, MOTION_BLUR)
            .map_or(setting_id.spec().when, |value| {
                takes(current_state.opts[value].when(current_state.live))
            }),
        Link::Upscaler | Link::RayReconstruction => opt(current_state, UPSCALER)
            .map_or(setting_id.spec().when, |value| {
                takes(current_state.opts[value].when(current_state.live))
            }),
    }
}

/// The overlay's settings as the settings file, the menu's own file and the
/// environment have them; the catalog's defaults before the file is read.
pub fn overlay_boot() -> Settings {
    hinted(state().as_ref().map_or_else(Settings::defaults, boot_from))
}

const PRESET_SETTINGS: [SettingId; 8] = [
    SettingId::Upscaler,
    SettingId::UpscaleQuality,
    SettingId::FrameGen,
    SettingId::Reflex,
    SettingId::RayReconstruction,
    SettingId::DlssPreset,
    SettingId::RtQuality,
    SettingId::RtGiUltra,
];

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Preset {
    choice: u16,
}

impl Preset {
    pub(super) fn read(document: &VeloDocument) -> Self {
        Self {
            choice: detect_template(&*BUILTIN_PRESETS, &document.canonical_doc()),
        }
    }
}

enum PendingVeloEdit {
    MenuValue {
        key: &'static str,
        value: Option<&'static str>,
    },
    GameSettings(Vec<(&'static str, &'static str)>),
    Achievements(AchievementsConfig),
    Canonical {
        section: &'static str,
        key: &'static str,
        value: Option<core::VeloValue>,
    },
    BeerRr {
        crisp: bool,
    },
    Template {
        template: Option<Template>,
        profile: String,
    },
}

fn apply_pending_velo_edit(
    document: &mut VeloDocument,
    edit: Option<PendingVeloEdit>,
    mark_custom: bool,
) {
    match edit {
        Some(PendingVeloEdit::MenuValue {
            key: lookup_key,
            value,
        }) => {
            velo_config::set_menu_value(document, lookup_key, value);
        }
        Some(PendingVeloEdit::GameSettings(entries)) => {
            for (lookup_key, contents) in entries {
                velo_config::set_game_setting(document, lookup_key, contents);
            }
        }
        Some(PendingVeloEdit::Achievements(config)) => {
            velo_config::write_achievements_config(document, &config);
        }
        Some(PendingVeloEdit::Canonical {
            section,
            key: lookup_key,
            value,
        }) => {
            let mut canonical = document.canonical_doc();
            match value {
                Some(value) => canonical.set(section, lookup_key, value),
                None => drop(canonical.remove(section, lookup_key)),
            }
            *document = VeloDocument::from_file_text(&canonical.to_toml());
        }
        Some(PendingVeloEdit::BeerRr { crisp }) => {
            let mut canonical = document.canonical_doc();
            canonical.set("graphics", "rr_raw", core::VeloValue::Bool(true));
            canonical.set("graphics", "rr_rt_blend", "off");
            canonical.set("graphics", UPSCALER, DLSS);
            canonical.set(
                "graphics",
                "ray_reconstruction",
                core::VeloValue::Bool(true),
            );
            if crisp
                && canonical
                    .get("graphics", RT_ULTRA)
                    .and_then(core::VeloValue::as_str)
                    .is_none_or(|chosen_mode| chosen_mode == "off")
            {
                canonical.set("graphics", RT_ULTRA, "crisp");
            }
            *document = VeloDocument::from_file_text(&canonical.to_toml());
        }
        Some(PendingVeloEdit::Template { template, profile }) => {
            let mut canonical = document.canonical_doc();
            if let Some(template) = &template {
                templates::apply_preset(&mut canonical, template);
            }
            canonical.set("meta", "profile", profile.as_str());
            *document = VeloDocument::from_file_text(&canonical.to_toml());
        }
        None => {}
    }
    if mark_custom {
        document.set(
            "meta",
            "profile",
            velo_config::VeloValue::Str("custom".to_owned()),
        );
    }
}

fn settle_template(document: &mut VeloDocument, templates: &[Template], earlier: u16) -> u16 {
    let mut canonical = document.canonical_doc();
    let later = detect_template(templates, &canonical);
    if earlier != 0 && later == 0 {
        canonical.set("meta", "profile", "custom");
        *document = VeloDocument::from_file_text(&canonical.to_toml());
    }
    later
}

fn should_leave_preset(current_state: &State, setting_id: SettingId) -> bool {
    (PRESET_SETTINGS.contains(&setting_id) || setting_id == SettingId::RrMode)
        && current_state
            .store
            .preset
            .as_ref()
            .is_some_and(|preset| preset.choice != 0)
}

fn stage_velo_persist(
    current_state: &mut State,
    setting_id: SettingId,
    number: u16,
) -> Result<Option<PendingVeloEdit>, HostError> {
    let picks: Vec<usize> = match link(setting_id) {
        Link::Kept {
            key: lookup_key,
            values,
            ..
        } => {
            let retained = values.get(usize::from(number)).ok_or(HostError::Rejected)?;
            let destination = (!retained.is_empty()).then_some(*retained);
            store::set_cached_value(current_state, lookup_key, destination);
            return Ok(Some(PendingVeloEdit::MenuValue {
                key: lookup_key,
                value: destination,
            }));
        }
        Link::KbmEnabled | Link::KeyboardDriving | Link::Start { .. } | Link::Session => {
            return Ok(None);
        }
        Link::Canon if setting_id == SettingId::RrRaw && number == value::ON => {
            let upscaler = opt(current_state, UPSCALER)?;
            current_state
                .file
                .set(UPSCALER, DLSS_RR, current_state.opts[upscaler].def.page);
            let crisp = shown(current_state, SettingId::RtQuality) == Some(value::RT_CRISP);
            return Ok(Some(PendingVeloEdit::BeerRr { crisp }));
        }
        Link::Canon => return canon_edit(setting_id, number).map(Some),
        Link::Template => return template_edit(current_state, number).map(Some),
        Link::Latency => {
            let token = *LATENCY_TOKENS
                .get(usize::from(number))
                .ok_or(HostError::Rejected)?;
            let opt_result = opt(current_state, REFLEX)?;
            let reflex = current_state.opts[opt_result]
                .wanted
                .map_or("default", |this_wanted| {
                    current_state.opts[opt_result].def.choices[this_wanted].text
                });
            current_state
                .file
                .set(REFLEX, reflex, current_state.opts[opt_result].def.page);
            store::set_cached_value(
                current_state,
                "frame_warp",
                (number == FRAME_WARP_CHOICE).then_some("on"),
            );
            return Ok(Some(PendingVeloEdit::Canonical {
                section: "graphics",
                key: "latency_mode",
                value: Some(core::VeloValue::from(token)),
            }));
        }
        Link::Achievements => {
            let mut cfg = achievements::config();
            cfg.enabled = number == value::ON;
            return Ok(Some(PendingVeloEdit::Achievements(cfg)));
        }
        Link::MotionBlur => {
            let (_, factor) = blur_choice(usize::from(number)).ok_or(HostError::Rejected)?;
            let blur = opt(current_state, MOTION_BLUR)?;
            if factor.is_some()
                && !current_state
                    .store
                    .ephemeral_opts
                    .contains(MOTION_BLUR_SCALE)
            {
                vec![blur, opt(current_state, MOTION_BLUR_SCALE)?]
            } else {
                vec![blur]
            }
        }
        Link::Opt {
            key: lookup_key, ..
        } => vec![opt(current_state, lookup_key)?],
        Link::Upscaler | Link::RayReconstruction => vec![opt(current_state, UPSCALER)?],
    };
    let mut entries = Vec::with_capacity(picks.len());
    for choice in picks {
        let option = &current_state.opts[choice];
        let unset = if option.def.key == "resolution" {
            "match_monitor"
        } else {
            "default"
        };
        let contents = option
            .wanted
            .map_or(unset, |this_wanted| option.def.choices[this_wanted].text);
        current_state
            .file
            .set(option.def.key, contents, option.def.page);
        entries.push((option.def.key, contents));
    }
    Ok(Some(PendingVeloEdit::GameSettings(entries)))
}

/// The in-game overlay's view of the layer's settings: changes go through
/// the same paths as the menu and are kept in the same files.
pub struct OverlaySettings;

impl OverlayHost for OverlaySettings {
    fn apply_live_setting(
        &mut self,
        id: SettingId,
        value: u16,
        _when: Takes,
    ) -> Result<Takes, HostError> {
        let result = {
            let mut lock_guard = state();
            let ok_or_result = lock_guard.as_mut().ok_or(HostError::Unavailable)?;
            let result = apply(ok_or_result, id, value);
            if let Err(e) = result {
                tracing::warn!(?id, value, ?e, "in-game overlay: setting not applied");
            }
            result
        };
        audit::changed();
        result
    }

    fn persist_setting(&mut self, id: SettingId, value: u16) -> Result<(), HostError> {
        let lmb = velo_config::active_path();
        if let Some(lmb) = lmb {
            let staged = {
                let mut lock_guard = state();
                let ok_or_result = lock_guard.as_mut().ok_or(HostError::Unavailable)?;
                match stage_velo_persist(ok_or_result, id, value) {
                    Ok(edit) => {
                        let leave = should_leave_preset(ok_or_result, id);
                        if leave {
                            ok_or_result
                                .store
                                .preset
                                .iter_mut()
                                .for_each(|preset| preset.choice = 0);
                        }
                        Ok((edit, leave, templates(ok_or_result).to_vec()))
                    }
                    Err(error) => Err(error),
                }
            };
            return match staged {
                Ok((edit, leave, everything)) => {
                    if edit.is_none() && !leave {
                        return Ok(());
                    }
                    let picked = matches!(edit, Some(PendingVeloEdit::Template { .. }));
                    let settled = velo_config::update_async_returning(&lmb, |document| {
                        let earlier = detect_template(&everything, &document.canonical_doc());
                        apply_pending_velo_edit(document, edit, leave);
                        settle_template(document, &everything, earlier)
                    });
                    let detected = match settled {
                        Ok(detected) => detected,
                        Err(e) => {
                            tracing::warn!(?id, value, %e, "in-game overlay: setting not saved");
                            return Err(HostError::Io);
                        }
                    };
                    if let Some(s) = state().as_mut() {
                        if picked {
                            s.store.template = Some(value);
                            s.store.canon_edits.clear();
                        } else {
                            s.store.template = Some(detected);
                        }
                        s.store.canon_doc = OnceCell::new();
                    }
                    Ok(())
                }
                Err(e) => {
                    tracing::warn!(?id, value, ?e, "in-game overlay: setting not saved");
                    Err(e)
                }
            };
        }
        let mut lock_guard = state();
        let ok_or_result = lock_guard.as_mut().ok_or(HostError::Unavailable)?;
        let result = persist(ok_or_result, id, value);
        if let Err(e) = result {
            tracing::warn!(?id, value, ?e, "in-game overlay: setting not saved");
        }
        result
    }

    fn undo_last(&mut self, restored: &[(SettingId, u16)]) {
        println!("settings       overlay: undid {} change(s)", restored.len());
    }

    fn current_display_info(&self) -> DisplayInfo {
        let (width, height) = requested_resolution().unwrap_or((1920, 1080));
        let header = hdr::hdr_active();
        let peak_nits = tonemap::explicit_peak_nits()
            .or_else(|| hdr::display_info().map(|[_, maximum, _]| maximum))
            .map_or(0, |maximum| maximum.clamp(0.0, f32::from(u16::MAX)) as u16);
        DisplayInfo {
            width,
            height,
            refresh_hz: refresh_hz(),
            vrr: ingame::variable_refresh(),
            hdr: header,
            peak_nits,
        }
    }

    fn trigger_toast(&mut self, kind: ToastKind) {
        tracing::debug!(?kind, "in-game overlay: toast");
    }

    fn timing(&self, setting_id: SettingId) -> Takes {
        state()
            .as_ref()
            .map_or(setting_id.spec().when, |value| timing(value, setting_id))
    }

    fn current(&self, setting_id: SettingId) -> Option<u16> {
        state().as_ref().and_then(|value| shown(value, setting_id))
    }

    fn custom_label(&self, setting_id: SettingId) -> Option<velo_ingame_ui::line::Line<32>> {
        state()
            .as_ref()
            .and_then(|value| custom_label(value, setting_id))
    }

    fn snapshot(&self) -> Option<Settings> {
        let mut lock_guard = state();
        let this_lock_guard = lock_guard.as_mut()?;
        reread_canon(this_lock_guard);
        Some(hinted(boot_from(this_lock_guard)))
    }

    fn saved_preset_names(&self) -> [Option<velo_ingame_ui::line::Line<32>>; SAVED_PRESET_SLOTS] {
        let mut names = [None; SAVED_PRESET_SLOTS];
        if let Some(s) = state().as_ref() {
            for (slot, name) in names.iter_mut().zip(saved_template_names(s)) {
                *slot = Some(velo_ingame_ui::line::Line::format(format_args!("{name}")));
            }
        }
        names
    }

    fn export_preset(&mut self) -> Result<velo_ingame_ui::line::Line<192>, HostError> {
        let file_path = velo_config::active_path().ok_or(HostError::Unavailable)?;
        let document = velo_config::canonical_snapshot(&file_path).map_err(|_| HostError::Io)?;
        let current_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |value| value.as_secs());
        let name = format!(
            "exported-{}",
            achievements::format_local_stamp(current_time).as_str()
        );
        let file = presets_dir(&file_path).join(format!("{name}.toml"));
        velo_config::write_atomic_bytes(
            &file,
            templates::export_preset(&document, &name).as_bytes(),
        )
        .map_err(|e| {
            tracing::warn!(%e, file = %file.display(), "in-game overlay: preset not exported");
            HostError::Io
        })?;
        Ok(velo_ingame_ui::line::Line::format(format_args!(
            "{name}.toml"
        )))
    }

    fn pipeline_base(&self) -> Option<PipelineBase> {
        boot::boot_pipeline().map(|(intent, capabilities)| PipelineBase {
            intent,
            caps: capabilities,
        })
    }

    fn fixed(&self, setting_id: SettingId) -> bool {
        state()
            .as_ref()
            .is_some_and(|value| fixed(value, setting_id))
    }

    fn lock_reason(&self, setting_id: SettingId) -> Option<LockReason> {
        state()
            .as_ref()
            .and_then(|value| lock_reason(value, setting_id))
    }

    fn request_bug_bundle(&mut self) -> Result<(), HostError> {
        if bug_bundle::request() {
            Ok(())
        } else {
            Err(HostError::Rejected)
        }
    }

    fn poll_bundle_toast(&mut self) -> Option<BundleNotice> {
        bug_bundle::take_notice()
    }

    fn poll_screenshot_toast(&mut self) -> Option<ScreenshotNotice> {
        hdrshot::take_notice()
    }

    fn poll_achievement_toast(&mut self) -> Option<AchievementNotice> {
        achievements::poll_toast()
    }

    fn achievements_snapshot(&self) -> Option<AchievementsSnapshot> {
        Some(achievements::ui_snapshot())
    }

    fn set_achievement_settings(
        &mut self,
        settings: AchievementSettingsView,
    ) -> Result<(), HostError> {
        let config = AchievementsConfig::from_ui_view(settings);
        achievements::update_config(config).map_err(|e| {
            tracing::warn!(error = %e, "in-game overlay: could not persist [achievements]");
            HostError::Io
        })
    }

    fn trigger_test_achievement_toast(&mut self) -> Result<(), HostError> {
        if achievements::trigger_test_toast() {
            Ok(())
        } else {
            Err(HostError::Rejected)
        }
    }

    fn clamped(&self, setting_id: SettingId) -> bool {
        state()
            .as_ref()
            .is_some_and(|value| match link(setting_id) {
                Link::Opt {
                    key: lookup_key, ..
                } => opt(value, lookup_key)
                    .is_ok_and(|this_value| value.opts[this_value].is_clamped()),
                _ => false,
            })
    }

    fn exit_game(&mut self) -> bool {
        lifecycle::end_title("exit game", Box::new(|| {}));
        true
    }
}

fn refresh_hz() -> u16 {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
    };
    let mut chosen_mode = DEVMODEW {
        dmSize: mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let read =
        unsafe { EnumDisplaySettingsW(ptr::null(), ENUM_CURRENT_SETTINGS, &mut chosen_mode) };
    if read != 0 && chosen_mode.dmDisplayFrequency > 1 {
        u16::try_from(chosen_mode.dmDisplayFrequency).unwrap_or(u16::MAX)
    } else {
        0
    }
}

pub(super) fn custom_label(
    current_state: &State,
    setting_id: SettingId,
) -> Option<velo_ingame_ui::line::Line<32>> {
    use velo_ingame_ui::line::Line;
    if shown(current_state, setting_id).is_some() {
        return None;
    }
    match setting_id {
        SettingId::Refresh => {
            let this_opt = &current_state.opts[opt(current_state, "frame_rate").ok()?];
            let fps = this_opt.written().map(|item| item.round() as u32)?;
            Some(Line::format(format_args!("{fps} FPS")))
        }
        SettingId::HdrPeak => {
            let this_opt = &current_state.opts[opt(current_state, "hdr_peak_nits").ok()?];
            let nits = this_opt.written().map(|item| item.round() as u32)?;
            if nits == 0 {
                Some(Line::format(format_args!("Display")))
            } else {
                Some(Line::format(format_args!("{nits} nits")))
            }
        }
        SettingId::HdrPaperWhite => {
            let this_opt = &current_state.opts[opt(current_state, "hdr_game_nits").ok()?];
            let nits = this_opt.written().map(|item| item.round() as u32)?;
            Some(Line::format(format_args!("{nits} nits")))
        }
        SettingId::CardBudget | SettingId::StreamBudget => {
            let (canon, _) = canon_of(setting_id).ok()?;
            let megabytes = canon_doc(current_state)
                .get(canon.section, canon.key)
                .and_then(|value| match value {
                    core::VeloValue::Int(int) => Some(*int),
                    _ => None,
                })?;
            Some(Line::format(format_args!("{megabytes} MB")))
        }
        SettingId::BackgroundFps => {
            let fps = canon_doc(current_state)
                .get("display", "background_fps")
                .and_then(|value| match value {
                    core::VeloValue::Int(int) => Some(*int),
                    _ => None,
                })?;
            Some(Line::format(format_args!("{fps} FPS")))
        }
        SettingId::DsTriggerStrength
        | SettingId::DlssNrIntensity
        | SettingId::DlssNrStructure
        | SettingId::DlssNrTone
        | SettingId::DlssNrSkin => {
            let (canon, _) = canon_of(setting_id).ok()?;
            let pct = canon_doc(current_state)
                .get(canon.section, canon.key)
                .and_then(|value| match value {
                    core::VeloValue::Int(int) => Some(*int),
                    _ => None,
                })?;
            Some(Line::format(format_args!("{pct}%")))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
