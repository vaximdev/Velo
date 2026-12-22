//! Zero-dependency `velo.toml` (`schema_version = 1`) parser, serializer, and typed schema.
//!
//! Matches `Velo-TOML-CONTRACT.md`:
//! - Strict valid TOML v1.0 output with deterministic section order and literal `'...'`
//!   strings for Windows paths containing backslashes.
//! - Tolerant Notepad-friendly reader: strips UTF-8 BOM, supports `#` and `;` comments,
//!   tolerates unescaped Windows drive/path backslashes inside double quotes, accepts
//!   `true`/`false`/`on`/`off`/`1`/`0` booleans, and preserves unknown keys and sections
//!   losslessly.

use crate::Map;
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;
use velo_settings_core::presets;

mod document;

pub const SCHEMA_VERSION: u32 = 1;

/// Canonical keys owned by `[display]` or `[graphics]` that must not be duplicated in
/// `[graphics.game]`.
pub const CANONICAL_GAME_KEYS: &[&str] = &[
    "resolution",
    "upscaler",
    "upscaler_mode",
    "rr_mode",
    "frame_generator",
    "frame_generation",
    "reflex",
    "frame_rate",
    "vram_limit",
    "depth_of_field",
    "tree_tessellation_enabled",
    "hdr_peak_nits",
    "borderless",
    "first_person",
    "first_person_fov",
    "sync_interval",
];

const LEGACY_PAD_CHORD_KEY: &str = "overlay_pad_chord";

pub const SUPPORTED_RESOLUTIONS: &[&str] = &[
    "1280x720",
    "1664x936",
    "1920x1080",
    "1920x1200",
    "2560x1080",
    "2560x1440",
    "2560x1600",
    "3440x1440",
    "3840x1600",
    "3840x2160",
    "5120x1440",
    "5120x2160",
];

pub fn normalize_upscaler_mode(contents: &str) -> String {
    match contents.trim().to_ascii_lowercase().as_str() {
        "ultra-quality" | "ultra_quality" | "ultra quality" => "ultra-quality".into(),
        "ultra-perf" | "ultra_perf" | "ultra performance" | "ultra-performance" => {
            "ultra-perf".into()
        }
        "perf" | "performance" => "perf".into(),
        "balanced" => "balanced".into(),
        "quality" => "quality".into(),
        "native" | "dlaa" => "native".into(),
        ascii_lowercase => ascii_lowercase.into(),
    }
}

pub const RR_RT_BLEND_RETIRED: &str = "off";

pub fn normalize_ui_half(contents: &str) -> String {
    match contents.trim().to_ascii_lowercase().as_str() {
        "half" | "on" | "1" => "default".into(),
        "0" => "off".into(),
        ascii_lowercase => ascii_lowercase.into(),
    }
}

pub const ADDON_ULTIMATE_EDITION: &str = "9PN4LLBR8RCH";
pub const ADDON_VICE_CITY_PACK: &str = "9PLVSSH8849X";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TomlValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetaConfig {
    pub schema_version: u32,
    pub profile: String,
    pub console: String,
    pub game_dir: String,
    pub setup_done: bool,
    pub cache_dir: String,
    pub shader_replace_version: String,
    pub cache_epoch: String,
    pub shader_hash: String,
    pub last_version: String,
    pub cache_slot: String,
    pub old_cache_dir: String,
}

impl Default for MetaConfig {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            profile: "auto".into(),
            console: "series-x".into(),
            game_dir: String::new(),
            setup_done: false,
            cache_dir: String::new(),
            shader_replace_version: String::new(),
            cache_epoch: String::new(),
            shader_hash: String::new(),
            last_version: String::new(),
            cache_slot: String::new(),
            old_cache_dir: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DisplayConfig {
    pub monitor: String,
    pub resolution: String,
    pub window_mode: String,
    pub frame_pacing: String,
    pub vsync_before_auto: bool,
    pub frame_rate: u32,
    pub vsync: bool,
    pub no_tearing: bool,
    #[serde(default)]
    pub sync_interval: u32,
    pub hdr: bool,
    pub hdr_auto: bool,
    pub hdr_tonemap: String,
    pub hdr_peak_nits: u32,
    pub hdr_paper_white: u32,
    #[serde(default = "default_hdr_brightness")]
    pub hdr_brightness: f32,
    /// Distinguishes an explicit 1.0 from the inherited runtime default.
    #[serde(default)]
    hdr_brightness_default_explicit: bool,
    pub background_fps: u32,
    pub stretch: bool,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            monitor: "primary".into(),
            resolution: "match_monitor".into(),
            window_mode: "borderless".into(),
            frame_pacing: "manual".into(),
            vsync_before_auto: false,
            frame_rate: 0,
            vsync: false,
            no_tearing: false,
            sync_interval: 0,
            hdr: false,
            hdr_auto: true,
            hdr_tonemap: "vanilla".into(),
            hdr_peak_nits: 0,
            hdr_paper_white: 203,
            hdr_brightness: default_hdr_brightness(),
            hdr_brightness_default_explicit: false,
            background_fps: 30,
            stretch: false,
        }
    }
}

fn default_hdr_brightness() -> f32 {
    1.0
}

impl DisplayConfig {
    pub fn set_hdr_brightness(&mut self, value: f32) {
        if !value.is_nan() {
            self.hdr_brightness = value.clamp(0.25, 4.0);
            self.hdr_brightness_default_explicit = self.hdr_brightness == default_hdr_brightness();
        }
    }

    pub fn hdr_brightness_override(&self) -> Option<f32> {
        let value = self.hdr_brightness.clamp(0.25, 4.0);
        (value.is_finite()
            && (value != default_hdr_brightness() || self.hdr_brightness_default_explicit))
            .then_some(value)
    }
}

fn default_sharpen_mode() -> String {
    "cas".into()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphicsConfig {
    pub upscaler: String,
    pub upscaler_mode: String,
    pub rr_mode: String,
    pub dlss_preset: String,
    #[serde(default = "default_sharpen_mode")]
    pub sharpen_mode: String,
    pub frame_generator: String,
    pub frame_generation: String,
    pub streamline: String,
    pub mfg_unlocker: String,
    pub xess_fg: String,
    pub reflex: String,
    pub frame_warp: String,
    pub frame_warp_with_fg: bool,
    pub dlss_nr: bool,
    pub dlss_nr_build: String,
    pub dlss_nr_intensity: u32,
    pub dlss_nr_structure: u32,
    pub dlss_nr_tone: u32,
    pub dlss_nr_skin: u32,
    pub rt_ultra: String,
    pub rt_gi_ultra: bool,
    pub depth_of_field: bool,
    pub vignette: bool,
    pub heatwave: bool,
    pub view_distance: String,
    pub movies: String,
    pub tree_tessellation_enabled: bool,
    pub hair_tile_shadows: bool,
    pub rr_rt_blend: String,
    pub aniso_16: bool,
    pub weather_fix: bool,
    #[serde(default = "default_true")]
    pub rain_fix: bool,
    #[serde(default = "default_true")]
    pub water_disturber_order: bool,
    pub ui_half: String,
    pub low_memory: String,
    pub prewarm_tier: String,
    pub vram_limit: String,
    pub shader_replace: String,
    pub stream_budget: u32,
    pub card_budget: u32,
    pub game: Map<String>,
}

impl Default for GraphicsConfig {
    fn default() -> Self {
        Self {
            upscaler: "dlss".into(),
            upscaler_mode: "quality".into(),
            rr_mode: "default".into(),
            dlss_preset: "default".into(),
            sharpen_mode: default_sharpen_mode(),
            frame_generator: "dlss".into(),
            frame_generation: "off".into(),
            streamline: "auto".into(),
            mfg_unlocker: "auto".into(),
            xess_fg: "auto".into(),
            reflex: "on".into(),
            frame_warp: "off".into(),
            frame_warp_with_fg: false,
            dlss_nr: false,
            dlss_nr_build: "auto".into(),
            dlss_nr_intensity: 100,
            dlss_nr_structure: 50,
            dlss_nr_tone: 50,
            dlss_nr_skin: 50,
            rt_ultra: "off".into(),
            rt_gi_ultra: false,
            depth_of_field: true,
            vignette: true,
            heatwave: true,
            view_distance: "1.00".into(),
            movies: "intro".into(),
            tree_tessellation_enabled: false,
            hair_tile_shadows: true,
            rr_rt_blend: RR_RT_BLEND_RETIRED.into(),
            aniso_16: true,
            weather_fix: true,
            rain_fix: true,
            water_disturber_order: true,
            ui_half: "default".into(),
            low_memory: "auto".into(),
            prewarm_tier: "full".into(),
            vram_limit: "off".into(),
            shader_replace: "auto".into(),
            stream_budget: 0,
            card_budget: 0,
            game: Map::new(),
        }
    }
}

/// Format revision written under `[controls] bindings_rev` matching engine `mouse.rs`
/// (`VELO_CONTROLS_BINDINGS_REV = 2`) so launcher-saved `velo.toml` files preserve explicit
/// `[controls.bindings]` overrides out-of-the-box without requiring an F10 save first.
pub const CONTROLS_BINDINGS_REV: u32 = 2;

/// Horizontal first-person FOV degrees at 16:9 that `[controls] first_person_fov` accepts.
pub const FIRST_PERSON_FOV_DEGREES: RangeInclusive<u32> = 60..=120;

/// Keeps `degrees` when it is in [`FIRST_PERSON_FOV_DEGREES`], otherwise `0` (the game's own FOV).
pub fn first_person_fov_or_default(degrees: u32) -> u32 {
    if FIRST_PERSON_FOV_DEGREES.contains(&degrees) {
        degrees
    } else {
        0
    }
}

fn default_bindings_rev() -> u32 {
    CONTROLS_BINDINGS_REV
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlsConfig {
    pub kbm_enabled: bool,
    pub keyboard_driving: bool,
    pub mixed_input: bool,
    pub prompts: String,
    pub preset: String,
    #[serde(default = "default_bindings_rev")]
    pub bindings_rev: u32,
    pub sensitivity: f32,
    pub invert_y: bool,
    pub native_aim: bool,
    pub menu_mouse: bool,
    pub first_person: bool,
    #[serde(default)]
    pub first_person_fov: u32,
    pub pad_first_person: String,
    pub ds_haptics: bool,
    pub ds_haptics_gain: i32,
    pub ds_triggers: bool,
    pub ds_trigger_strength: u32,
    pub ds_trigger_rumble: bool,
    pub ds_speaker: bool,
    pub ds_speaker_gain: i32,
    pub ds_police_radio: bool,
    pub ds_lightbar: bool,
    pub ds_touchpad_map: bool,
    pub bindings: Map<String>,
}

impl Default for ControlsConfig {
    fn default() -> Self {
        Self {
            kbm_enabled: true,
            keyboard_driving: false,
            mixed_input: true,
            prompts: "auto".into(),
            preset: "default".into(),
            bindings_rev: CONTROLS_BINDINGS_REV,
            sensitivity: 1.0,
            invert_y: false,
            native_aim: true,
            menu_mouse: true,
            first_person: false,
            first_person_fov: 0,
            pad_first_person: "off".into(),
            ds_haptics: true,
            ds_haptics_gain: 0,
            ds_triggers: true,
            ds_trigger_strength: 100,
            ds_trigger_rumble: true,
            ds_speaker: true,
            ds_speaker_gain: 0,
            ds_police_radio: true,
            ds_lightbar: true,
            ds_touchpad_map: true,
            bindings: Map::new(),
        }
    }
}

impl ControlsConfig {
    pub fn set_pad_first_person(&mut self, contents: &str) -> bool {
        let choice = contents.trim().to_ascii_lowercase();
        match choice.as_str() {
            "default" => {
                self.pad_first_person = "off".into();
                true
            }
            "square_dpad_down" | "off" | "stick_clicks" | "steam_grip" => {
                self.pad_first_person = choice;
                true
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AddonsConfig {
    pub ultimate_edition: bool,
    pub vice_city_pack: bool,
    pub extra_ids: Vec<String>,
}

fn default_perf_overlay_style() -> String {
    "modern".into()
}

pub fn normalize_perf_overlay_style(contents: &str) -> String {
    match contents.trim().to_ascii_lowercase().as_str() {
        "classic" | "legacy" | "v0.6.3" | "0.6.3" => "classic".into(),
        _ => "modern".into(),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiConfig {
    pub overlay_style: String,
    pub perf_overlay: String,
    #[serde(default = "default_perf_overlay_style")]
    pub perf_overlay_style: String,
    pub hud_specs: bool,
    #[serde(default = "default_true")]
    pub shader_toast: bool,
    pub pad_chord: bool,
    pub panel_corner: String,
    pub panel_opacity: u32,
    pub panel_scale: u32,
    pub panel_color: String,
    pub advisor: bool,
    pub reduce_motion: bool,
    pub check_updates: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            overlay_style: "quick".into(),
            perf_overlay: "mini".into(),
            perf_overlay_style: default_perf_overlay_style(),
            hud_specs: false,
            shader_toast: true,
            pad_chord: true,
            panel_corner: "top-right".into(),
            panel_opacity: 75,
            panel_scale: 100,
            panel_color: "graphite".into(),
            advisor: true,
            reduce_motion: false,
            check_updates: true,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModsSection {
    #[serde(default)]
    pub clean_launch: bool,
    #[serde(default = "default_true")]
    pub vise_auto_disable_mnk: bool,
    #[serde(default = "default_true")]
    pub auto_backup_saves: bool,
    #[serde(default)]
    pub vise_release_url: String,
    #[serde(default)]
    pub last_vise_check_epoch: u64,
}

impl Default for ModsSection {
    fn default() -> Self {
        Self {
            clean_launch: false,
            vise_auto_disable_mnk: true,
            auto_backup_saves: true,
            vise_release_url: String::new(),
            last_vise_check_epoch: 0,
        }
    }
}

fn default_ach_toasts() -> String {
    "auto".into()
}

fn default_ach_volume() -> u8 {
    50
}

fn default_ach_position() -> String {
    "top_center".into()
}

pub fn normalize_achievements_toasts(contents: &str) -> String {
    match contents.trim().to_ascii_lowercase().as_str() {
        "on" | "always" | "yes" | "force" | "true" | "1" => "on".into(),
        "off" | "never" | "no" | "false" | "0" => "off".into(),
        _ => "auto".into(),
    }
}

pub fn normalize_achievements_position(contents: &str) -> String {
    let norm = contents.trim().to_ascii_lowercase().replace('-', "_");
    match norm.as_str() {
        "top_center" | "bottom_center" | "top_right" | "bottom_right" => norm,
        _ => "top_center".into(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AchievementsSection {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_ach_toasts")]
    pub toasts: String,
    #[serde(default = "default_true")]
    pub sound: bool,
    #[serde(default = "default_ach_volume")]
    pub volume: u8,
    #[serde(default = "default_ach_position")]
    pub position: String,
    #[serde(default = "default_true")]
    pub hide_secrets: bool,
    #[serde(default)]
    pub progress_toasts: bool,
}

impl Default for AchievementsSection {
    fn default() -> Self {
        Self {
            enabled: true,
            toasts: "auto".into(),
            sound: true,
            volume: 50,
            position: "top_center".into(),
            hide_secrets: true,
            progress_toasts: false,
        }
    }
}

fn default_update_channel() -> String {
    "auto".into()
}

pub fn normalize_update_channel(contents: &str) -> String {
    match contents.trim().to_ascii_lowercase().as_str() {
        "stable" => "stable".into(),
        "experimental" | "preview" | "beta" | "prerelease" | "pre" => "experimental".into(),
        _ => "auto".into(),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherConfig {
    /// Opt-in developer/tester bypass for strict binary SHA-256 verification
    /// when dropping a custom-built `bin/velo.exe` (default `false` for security).
    #[serde(default)]
    pub allow_custom_binary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatesSection {
    #[serde(default = "default_true")]
    pub check_on_startup: bool,
    #[serde(default = "default_update_channel")]
    pub channel: String,
    #[serde(default)]
    pub skipped_version: String,
}

impl Default for UpdatesSection {
    fn default() -> Self {
        Self {
            check_on_startup: true,
            channel: "auto".into(),
            skipped_version: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VeloConfig {
    pub meta: MetaConfig,
    pub display: DisplayConfig,
    pub graphics: GraphicsConfig,
    pub controls: ControlsConfig,
    pub addons: AddonsConfig,
    pub ui: UiConfig,
    #[serde(default)]
    pub launcher: LauncherConfig,
    #[serde(default)]
    pub updates: UpdatesSection,
    #[serde(default)]
    pub mods: ModsSection,
    #[serde(default)]
    pub achievements: AchievementsSection,
    pub overrides: Map<String>,
    /// Unknown keys inside known sections, preserved losslessly across round-trips.
    pub extra_keys: Map<Map<TomlValue>>,
    /// Unknown sections, preserved losslessly across round-trips.
    pub extra_sections: Map<Map<TomlValue>>,
    #[serde(skip)]
    document: Option<velo_settings_core::toml::VeloDoc>,
}

impl VeloConfig {
    pub fn parse(input: &str) -> Result<Self> {
        let mut config = Self::default();
        // Start at 0 so pre-v0.7.1 files without `[controls] bindings_rev` are detected and
        // scrubbed before rev=2 is stamped on save (matching engine mouse.rs:1972-1989).
        config.controls.bindings_rev = 0;
        let contents = input.strip_prefix('\u{feff}').unwrap_or(input);
        let mut section = String::new();
        let mut padding_chord_written = false;
        let mut ui_check_updates_written = false;
        let mut updates_check_written = false;
        let mut display_sync_interval_written = false;
        let mut legacy_game_sync_interval: Option<u32> = None;

        for (index, raw_line) in contents.lines().enumerate() {
            let line_no = index + 1;
            let stripped = strip_comment(raw_line).trim();
            if stripped.is_empty() {
                continue;
            }
            if stripped.starts_with('[') {
                ensure!(
                    stripped.ends_with(']') && stripped.len() >= 3,
                    "velo.toml:{line_no}: malformed section header"
                );
                let name = stripped[1..stripped.len() - 1].trim();
                ensure!(
                    !name.is_empty() && !name.contains(['[', ']']),
                    "velo.toml:{line_no}: invalid section header"
                );
                section = name.to_ascii_lowercase();
                continue;
            }
            let Some((raw_key, raw_value)) = split_key_value(stripped) else {
                bail!("velo.toml:{line_no}: expected key = value");
            };
            let lookup_key = unquote_key(raw_key.trim());
            ensure!(!lookup_key.is_empty(), "velo.toml:{line_no}: empty key");
            let val = parse_value(raw_value.trim(), line_no)?;
            padding_chord_written |=
                section == "ui" && lookup_key.eq_ignore_ascii_case("pad_chord");
            ui_check_updates_written |=
                section == "ui" && lookup_key.eq_ignore_ascii_case("check_updates");
            updates_check_written |= section == "updates"
                && (lookup_key.eq_ignore_ascii_case("check_on_startup")
                    || lookup_key.eq_ignore_ascii_case("check_updates"));
            if section == "display" && lookup_key.eq_ignore_ascii_case("sync_interval") {
                display_sync_interval_written = true;
            } else if section == "graphics.game" && lookup_key.eq_ignore_ascii_case("sync_interval")
            {
                if let Some(this_u32) = as_u32(&val) {
                    legacy_game_sync_interval = Some(this_u32.min(4));
                }
            }
            config.apply_parsed_entry(&section, &lookup_key, val);
        }

        if ui_check_updates_written && !updates_check_written {
            config.updates.check_on_startup = config.ui.check_updates;
        } else if updates_check_written && !ui_check_updates_written {
            config.ui.check_updates = config.updates.check_on_startup;
        }
        if !display_sync_interval_written {
            if let Some(n) = legacy_game_sync_interval {
                config.display.sync_interval = n;
            }
        }
        config.adopt_legacy_pad_chord(padding_chord_written);
        config.dedup_canonical_game_keys();
        config.migrate_legacy_controls_bindings();
        Ok(config)
    }

    pub fn serialize(&self) -> String {
        let mut output = ConfigOutput::Legacy(String::with_capacity(4096));
        self.write_fields(&mut output);
        let ConfigOutput::Legacy(contents) = output else {
            unreachable!()
        };
        contents
    }

    fn write_fields(&self, config_output: &mut ConfigOutput) {
        let mut duplicate = self.clone();
        duplicate.dedup_canonical_game_keys();

        // [meta]
        config_output.section("meta");
        write_u32(
            config_output,
            "schema_version",
            duplicate.meta.schema_version,
        );
        write_str(config_output, "profile", &duplicate.meta.profile);
        write_str(config_output, "console", &duplicate.meta.console);
        write_str(config_output, "game_dir", &duplicate.meta.game_dir);
        write_bool(config_output, "setup_done", duplicate.meta.setup_done);
        write_str(config_output, "cache_dir", &duplicate.meta.cache_dir);
        write_str(
            config_output,
            "shader_replace_version",
            &duplicate.meta.shader_replace_version,
        );
        for (lookup_key, value) in [
            ("cache_epoch", &duplicate.meta.cache_epoch),
            ("shader_hash", &duplicate.meta.shader_hash),
            ("last_version", &duplicate.meta.last_version),
            ("cache_slot", &duplicate.meta.cache_slot),
            ("old_cache_dir", &duplicate.meta.old_cache_dir),
        ] {
            if !value.is_empty() {
                write_str(config_output, lookup_key, value);
            }
        }
        write_extras(config_output, duplicate.extra_keys.get("meta"));

        // [display]
        config_output.section("display");
        write_str(config_output, "monitor", &duplicate.display.monitor);
        write_str(config_output, "resolution", &duplicate.display.resolution);
        write_str(config_output, "window_mode", &duplicate.display.window_mode);
        write_str(
            config_output,
            "frame_pacing",
            &duplicate.display.frame_pacing,
        );
        write_bool(
            config_output,
            "vsync_before_auto",
            duplicate.display.vsync_before_auto,
        );
        write_u32(config_output, "frame_rate", duplicate.display.frame_rate);
        write_bool(config_output, "vsync", duplicate.display.vsync);
        write_bool(config_output, "no_tearing", duplicate.display.no_tearing);
        if duplicate.display.sync_interval > 0 {
            write_u32(
                config_output,
                "sync_interval",
                duplicate.display.sync_interval.min(4),
            );
        }
        write_bool(config_output, "hdr", duplicate.display.hdr);
        write_bool(config_output, "hdr_auto", duplicate.display.hdr_auto);
        write_str(config_output, "hdr_tonemap", &duplicate.display.hdr_tonemap);
        write_u32(
            config_output,
            "hdr_peak_nits",
            duplicate.display.hdr_peak_nits,
        );
        write_u32(
            config_output,
            "hdr_paper_white",
            duplicate.display.hdr_paper_white,
        );
        if let Some(value) = duplicate.display.hdr_brightness_override() {
            config_output.value("hdr_brightness", TomlValue::Float(f64::from(value)), false);
        }
        write_u32(
            config_output,
            "background_fps",
            duplicate.display.background_fps,
        );
        write_bool(config_output, "stretch", duplicate.display.stretch);
        write_extras(config_output, duplicate.extra_keys.get("display"));

        // [graphics]
        config_output.section("graphics");
        write_str(config_output, "upscaler", &duplicate.graphics.upscaler);
        write_str(
            config_output,
            "upscaler_mode",
            &duplicate.graphics.upscaler_mode,
        );
        write_str(config_output, "rr_mode", &duplicate.graphics.rr_mode);
        write_str(
            config_output,
            "dlss_preset",
            &duplicate.graphics.dlss_preset,
        );
        write_str(
            config_output,
            "sharpen_mode",
            &duplicate.graphics.sharpen_mode,
        );
        write_str(
            config_output,
            "frame_generator",
            &duplicate.graphics.frame_generator,
        );
        write_str(
            config_output,
            "frame_generation",
            &duplicate.graphics.frame_generation,
        );
        write_str(config_output, "streamline", &duplicate.graphics.streamline);
        write_str(
            config_output,
            "mfg_unlocker",
            &duplicate.graphics.mfg_unlocker,
        );
        write_str(config_output, "xess_fg", &duplicate.graphics.xess_fg);
        write_str(config_output, "reflex", &duplicate.graphics.reflex);
        write_str(config_output, "frame_warp", &duplicate.graphics.frame_warp);
        write_bool(
            config_output,
            "frame_warp_with_fg",
            duplicate.graphics.frame_warp_with_fg,
        );
        write_bool(config_output, "dlss_nr", duplicate.graphics.dlss_nr);
        write_str(
            config_output,
            "dlss_nr_build",
            &duplicate.graphics.dlss_nr_build,
        );
        write_u32(
            config_output,
            "dlss_nr_intensity",
            duplicate.graphics.dlss_nr_intensity,
        );
        write_u32(
            config_output,
            "dlss_nr_structure",
            duplicate.graphics.dlss_nr_structure,
        );
        write_u32(
            config_output,
            "dlss_nr_tone",
            duplicate.graphics.dlss_nr_tone,
        );
        write_u32(
            config_output,
            "dlss_nr_skin",
            duplicate.graphics.dlss_nr_skin,
        );
        write_str(config_output, "rt_ultra", &duplicate.graphics.rt_ultra);
        write_bool(config_output, "rt_gi_ultra", duplicate.graphics.rt_gi_ultra);
        write_bool(
            config_output,
            "depth_of_field",
            duplicate.graphics.depth_of_field,
        );
        write_bool(config_output, "vignette", duplicate.graphics.vignette);
        write_bool(config_output, "heatwave", duplicate.graphics.heatwave);
        write_str(
            config_output,
            "view_distance",
            &duplicate.graphics.view_distance,
        );
        write_str(config_output, "movies", &duplicate.graphics.movies);
        write_bool(
            config_output,
            "tree_tessellation_enabled",
            duplicate.graphics.tree_tessellation_enabled,
        );
        write_bool(
            config_output,
            "hair_tile_shadows",
            duplicate.graphics.hair_tile_shadows,
        );
        write_str(
            config_output,
            "rr_rt_blend",
            &duplicate.graphics.rr_rt_blend,
        );
        write_bool(config_output, "aniso_16", duplicate.graphics.aniso_16);
        write_bool(config_output, "weather_fix", duplicate.graphics.weather_fix);
        write_bool(config_output, "rain_fix", duplicate.graphics.rain_fix);
        if !duplicate.graphics.water_disturber_order {
            write_bool(
                config_output,
                "water_disturber_order",
                duplicate.graphics.water_disturber_order,
            );
        }
        write_str(config_output, "ui_half", &duplicate.graphics.ui_half);
        write_str(config_output, "low_memory", &duplicate.graphics.low_memory);
        write_str(
            config_output,
            "prewarm_tier",
            &duplicate.graphics.prewarm_tier,
        );
        write_str(config_output, "vram_limit", &duplicate.graphics.vram_limit);
        write_str(
            config_output,
            "shader_replace",
            &duplicate.graphics.shader_replace,
        );
        write_u32(
            config_output,
            "stream_budget",
            duplicate.graphics.stream_budget,
        );
        write_u32(config_output, "card_budget", duplicate.graphics.card_budget);
        write_extras(config_output, duplicate.extra_keys.get("graphics"));

        // [graphics.game]
        config_output.section("graphics.game");
        for (k, v) in &duplicate.graphics.game {
            write_str(config_output, k, v);
        }

        // [controls]
        config_output.section("controls");
        write_bool(config_output, "kbm_enabled", duplicate.controls.kbm_enabled);
        write_bool(
            config_output,
            "keyboard_driving",
            duplicate.controls.keyboard_driving,
        );
        write_bool(config_output, "mixed_input", duplicate.controls.mixed_input);
        write_str(config_output, "prompts", &duplicate.controls.prompts);
        write_str(config_output, "preset", &duplicate.controls.preset);
        write_u32(
            config_output,
            "bindings_rev",
            duplicate.controls.bindings_rev.max(CONTROLS_BINDINGS_REV),
        );
        write_f32(config_output, "sensitivity", duplicate.controls.sensitivity);
        write_bool(config_output, "invert_y", duplicate.controls.invert_y);
        write_bool(config_output, "native_aim", duplicate.controls.native_aim);
        write_bool(config_output, "menu_mouse", duplicate.controls.menu_mouse);
        write_bool(
            config_output,
            "first_person",
            duplicate.controls.first_person,
        );
        write_u32(
            config_output,
            "first_person_fov",
            duplicate.controls.first_person_fov,
        );
        write_str(
            config_output,
            "pad_first_person",
            &duplicate.controls.pad_first_person,
        );
        write_bool(config_output, "ds_haptics", duplicate.controls.ds_haptics);
        write_i32(
            config_output,
            "ds_haptics_gain",
            duplicate.controls.ds_haptics_gain,
        );
        write_bool(config_output, "ds_triggers", duplicate.controls.ds_triggers);
        write_u32(
            config_output,
            "ds_trigger_strength",
            duplicate.controls.ds_trigger_strength,
        );
        write_bool(
            config_output,
            "ds_trigger_rumble",
            duplicate.controls.ds_trigger_rumble,
        );
        write_bool(config_output, "ds_speaker", duplicate.controls.ds_speaker);
        write_i32(
            config_output,
            "ds_speaker_gain",
            duplicate.controls.ds_speaker_gain,
        );
        write_bool(
            config_output,
            "ds_police_radio",
            duplicate.controls.ds_police_radio,
        );
        write_bool(config_output, "ds_lightbar", duplicate.controls.ds_lightbar);
        write_bool(
            config_output,
            "ds_touchpad_map",
            duplicate.controls.ds_touchpad_map,
        );
        write_extras(config_output, duplicate.extra_keys.get("controls"));

        // [controls.bindings]
        config_output.section("controls.bindings");
        for (k, v) in &duplicate.controls.bindings {
            write_str(config_output, k, v);
        }

        // [addons]
        config_output.section("addons");
        write_bool(
            config_output,
            "ultimate_edition",
            duplicate.addons.ultimate_edition,
        );
        write_bool(
            config_output,
            "vice_city_pack",
            duplicate.addons.vice_city_pack,
        );
        write_array(config_output, "extra_ids", &duplicate.addons.extra_ids);
        write_extras(config_output, duplicate.extra_keys.get("addons"));

        // [ui]
        config_output.section("ui");
        write_str(config_output, "overlay_style", &duplicate.ui.overlay_style);
        write_str(config_output, "perf_overlay", &duplicate.ui.perf_overlay);
        write_str(
            config_output,
            "perf_overlay_style",
            &normalize_perf_overlay_style(&duplicate.ui.perf_overlay_style),
        );
        write_bool(config_output, "hud_specs", duplicate.ui.hud_specs);
        write_bool(config_output, "shader_toast", duplicate.ui.shader_toast);
        write_bool(config_output, "pad_chord", duplicate.ui.pad_chord);
        write_str(config_output, "panel_corner", &duplicate.ui.panel_corner);
        write_u32(config_output, "panel_opacity", duplicate.ui.panel_opacity);
        write_u32(config_output, "panel_scale", duplicate.ui.panel_scale);
        write_str(config_output, "panel_color", &duplicate.ui.panel_color);
        write_bool(config_output, "advisor", duplicate.ui.advisor);
        write_bool(config_output, "reduce_motion", duplicate.ui.reduce_motion);
        write_bool(config_output, "check_updates", duplicate.ui.check_updates);
        write_extras(config_output, duplicate.extra_keys.get("ui"));

        // [launcher] (omitted when all defaults and no unknown keys)
        if duplicate.launcher != LauncherConfig::default()
            || duplicate.extra_keys.contains_key("launcher")
        {
            config_output.section("launcher");
            write_bool(
                config_output,
                "allow_custom_binary",
                duplicate.launcher.allow_custom_binary,
            );
            write_extras(config_output, duplicate.extra_keys.get("launcher"));
        }

        // [updates] (omitted when all defaults and no unknown keys)
        duplicate.updates.channel = normalize_update_channel(&duplicate.updates.channel);
        duplicate.updates.skipped_version = duplicate.updates.skipped_version.trim().to_string();
        if duplicate.updates != UpdatesSection::default()
            || duplicate.extra_keys.contains_key("updates")
        {
            config_output.section("updates");
            write_bool(
                config_output,
                "check_on_startup",
                duplicate.updates.check_on_startup,
            );
            write_str(config_output, "channel", &duplicate.updates.channel);
            if !duplicate.updates.skipped_version.is_empty() {
                write_str(
                    config_output,
                    "skipped_version",
                    &duplicate.updates.skipped_version,
                );
            }
            write_extras(config_output, duplicate.extra_keys.get("updates"));
        }

        // [mods] (omitted when all defaults and no unknown keys)
        if duplicate.mods != ModsSection::default() || duplicate.extra_keys.contains_key("mods") {
            config_output.section("mods");
            write_bool(config_output, "clean_launch", duplicate.mods.clean_launch);
            write_bool(
                config_output,
                "vise_auto_disable_mnk",
                duplicate.mods.vise_auto_disable_mnk,
            );
            write_bool(
                config_output,
                "auto_backup_saves",
                duplicate.mods.auto_backup_saves,
            );
            if !duplicate.mods.vise_release_url.is_empty() {
                write_str(
                    config_output,
                    "vise_release_url",
                    &duplicate.mods.vise_release_url,
                );
            }
            if duplicate.mods.last_vise_check_epoch != 0 {
                write_u64(
                    config_output,
                    "last_vise_check_epoch",
                    duplicate.mods.last_vise_check_epoch,
                );
            }
            write_extras(config_output, duplicate.extra_keys.get("mods"));
        }

        // [achievements] (omitted when all defaults and no unknown keys)
        duplicate.achievements.toasts =
            normalize_achievements_toasts(&duplicate.achievements.toasts);
        duplicate.achievements.position =
            normalize_achievements_position(&duplicate.achievements.position);
        duplicate.achievements.volume = duplicate.achievements.volume.min(100);
        if duplicate.achievements != AchievementsSection::default()
            || duplicate.extra_keys.contains_key("achievements")
        {
            config_output.section("achievements");
            write_bool(config_output, "enabled", duplicate.achievements.enabled);
            write_str(config_output, "toasts", &duplicate.achievements.toasts);
            write_bool(config_output, "sound", duplicate.achievements.sound);
            write_u32(
                config_output,
                "volume",
                u32::from(duplicate.achievements.volume),
            );
            write_str(config_output, "position", &duplicate.achievements.position);
            write_bool(
                config_output,
                "hide_secrets",
                duplicate.achievements.hide_secrets,
            );
            write_bool(
                config_output,
                "progress_toasts",
                duplicate.achievements.progress_toasts,
            );
            write_extras(config_output, duplicate.extra_keys.get("achievements"));
        }

        // [overrides]
        config_output.section("overrides");
        for (k, v) in &duplicate.overrides {
            write_str(config_output, k, v);
        }
        const HELPFUL_OVERRIDES: &[(&str, &str)] = &[
            (
                "VELO_TEXTURE_BIAS",
                "# RR FLICKER: texture bias defaults to the NVIDIA DLSS curve (auto). Uncomment for the softer Nyquist curve:\n# VELO_TEXTURE_BIAS = \"nyquist\"\n",
            ),
            (
                "VELO_DLSS_RR_PRESET",
                "# VELO_DLSS_RR_PRESET = \"d\"       # try \"d\" or \"e\" if default RR model shimmers\n",
            ),
            (
                "VELO_RR_HIT_DISTANCE",
                "# VELO_RR_HIT_DISTANCE = \"0\"      # disables reflection hit-distance guide for RR\n",
            ),
            (
                "VELO_DLSS_JITTER_32",
                "# VELO_DLSS_JITTER_32 = \"0\"       # disables 32-phase jitter if distant lights shimmer\n",
            ),
            (
                "VELO_OVERLAY_LEGACY",
                "# VELO_OVERLAY_LEGACY = \"1\"       # classic compact FPS counter (or press Shift+F9 in-game)\n",
            ),
            (
                "VELO_PREWARM_TIER",
                "# VELO_PREWARM_TIER = \"fast\"      # faster boot once cache is warm\n",
            ),
        ];
        if !duplicate.overrides.contains_key("VELO_TEXTURE_BIAS") {
            config_output.comment(HELPFUL_OVERRIDES[0].1);
        }
        let missing_helpful: Vec<&str> = HELPFUL_OVERRIDES[1..]
            .iter()
            .filter(|(lookup_key, _)| !duplicate.overrides.contains_key(*lookup_key))
            .map(|(_, text_line)| *text_line)
            .collect();
        if !missing_helpful.is_empty() {
            config_output.comment("# Helpful optional overrides (uncomment as needed):\n");
            for text_line in missing_helpful {
                config_output.comment(text_line);
            }
        }

        // Unknown sections preserved losslessly
        for (sec, kvs) in &duplicate.extra_sections {
            config_output.section(sec);
            write_extras(config_output, Some(kvs));
        }
    }

    /// Canonicalize profile name from UI/CLI aliases (`"PS5 Pro"`, `"High End PC"`, `"Cinematic"`, etc.).
    pub fn canonical_profile_name(name: &str) -> Option<&'static str> {
        let norm = name.trim().to_ascii_lowercase().replace('_', "-");
        match norm.as_str() {
            "low-end" | "low end" | "low-end pc" | "low end pc" | "low-end (6 gb)" | "low" => {
                Some("low-end")
            }
            "low-spec"
            | "low spec"
            | "low-spec (8 gb)"
            | "low-spec (8 gb / 16 gb ram)"
            | "low spec (8 gb / 16 gb ram)"
            | "8gb"
            | "8gb-16gb" => Some("low-spec"),
            "series-s" | "series s" | "series s (xss)" | "xss" => Some("series-s"),
            "series-x" | "series x" | "series x (xsx)" | "xsx" => Some("series-x"),
            "ps5-pro" | "ps5 pro" => Some("ps5-pro"),
            "high-end" | "high end" | "high-end pc" | "high end pc" | "cinematic" | "ultra" => {
                Some("high-end")
            }
            "default" | "auto" => Some("ps5-pro"),
            "custom" => Some("custom"),
            _ => None,
        }
    }

    /// Apply a named quality profile while preserving display resolution and visual preferences.
    /// Restore `vsync` if leaving `auto_vrr`
    /// and avoid the old `Cinematic` `sync_interval = 2` + `alpha_transmission = ultra` self-conflict.
    pub fn apply_profile(&mut self, name: &str) -> Result<()> {
        let trimmed = name.trim();
        let builtin_name = if velo_settings_core::presets::BUILTIN_PRESETS
            .iter()
            .any(|preset| preset.name.eq_ignore_ascii_case(trimmed))
        {
            velo_settings_core::presets::BUILTIN_PRESETS
                .iter()
                .find(|preset| preset.name.eq_ignore_ascii_case(trimmed))
                .unwrap()
                .name
                .as_str()
        } else {
            match Self::canonical_profile_name(trimmed)
                .ok_or_else(|| anyhow::anyhow!("Unknown profile: {name}"))?
            {
                "custom" => {
                    if self.display.frame_pacing == "auto_vrr" {
                        self.display.vsync = self.display.vsync_before_auto;
                        self.display.frame_pacing = "manual".into();
                    }
                    self.edit_document(|document| {
                        document.set("meta", "profile", "custom");
                    });
                    return Ok(());
                }
                "ps5-pro" => "ps5_pro",
                "series-x" => "series_x",
                "series-s" => "series_s",
                "low-spec" | "low-end" => "low_spec_8gb",
                "high-end" => "high_end_pc",
                _ => unreachable!(),
            }
        };

        // Always restore vsync when leaving auto_vrr via a preset switch!
        if self.display.frame_pacing == "auto_vrr" {
            self.display.vsync = self.display.vsync_before_auto;
            self.display.frame_pacing = "manual".into();
        }
        let preset = velo_settings_core::presets::BUILTIN_PRESETS
            .iter()
            .find(|preset| preset.name == builtin_name)
            .ok_or_else(|| anyhow::anyhow!("Unknown profile: {name}"))?;
        self.edit_document(|document| {
            presets::apply_preset(document, preset);
            document.set("meta", "profile", builtin_name);
            for lookup_key in ["shadow_quality", "sync_interval", "alpha_transmission"] {
                document.remove("graphics.game", lookup_key);
            }
        });
        Ok(())
    }

    /// Set frame pacing mode (`"manual"` or `"auto_vrr"`), saving and restoring `vsync`.
    pub fn set_frame_pacing(&mut self, chosen_mode: &str) {
        let following = if chosen_mode.eq_ignore_ascii_case("auto_vrr")
            || chosen_mode.eq_ignore_ascii_case("auto")
        {
            "auto_vrr"
        } else {
            "manual"
        };
        if following == "auto_vrr" && self.display.frame_pacing != "auto_vrr" {
            self.display.vsync_before_auto = self.display.vsync;
            self.display.vsync = false;
            self.display.frame_rate = 0;
        } else if following != "auto_vrr" && self.display.frame_pacing == "auto_vrr" {
            self.display.vsync = self.display.vsync_before_auto;
        }
        self.display.frame_pacing = following.into();
    }

    /// Set display resolution and clear any conflicting entry in `[graphics.game]`.
    pub fn set_resolution(&mut self, contents: &str) {
        let normalized = match contents.trim().to_ascii_lowercase().as_str() {
            "" | "default" | "monitor" | "match_monitor" => "match_monitor".to_string(),
            ascii_lowercase => ascii_lowercase.to_string(),
        };
        self.display.resolution = normalized;
        self.graphics.game.remove("resolution");
    }

    /// Canonical Vodka PC bindings matching `velo-hle` `gameinput/mouse.rs` (`VODKA_PRESET`).
    pub const VODKA_CONTROL_BINDINGS: &'static [(&'static str, &'static str)] = &[
        ("move_up", "W"),
        ("move_down", "S"),
        ("move_left", "A"),
        ("move_right", "D"),
        ("walk", "G"),
        ("sprint", "SPACE"),
        ("jump", "E"),
        ("crouch", "SHIFT"),
        ("reload", "CTRL, BACKSPACE"),
        ("enter_vehicle", "F"),
        ("interact", "none"),
        ("weapon_wheel", "TAB"),
        ("cover", "Q"),
        ("look_behind", "C"),
        ("focus", "CAPSLOCK"),
        ("confirm", "ENTER"),
        ("cancel", "BACKSPACE"),
        ("view", "V, M"),
        ("menu", "ESC"),
        ("pause", "P"),
        ("map", "none"),
        ("dpad_up", "UP, T"),
        ("dpad_down", "DOWN"),
        ("dpad_left", "LEFT"),
        ("dpad_right", "RIGHT"),
        ("aim_key", "Z"),
        ("shoot_key", "X"),
        ("handbrake", "SPACE"),
        ("partial_trigger", "ALT"),
        ("right_stick_mouse", "none"),
        ("horn", "G"),
        ("radio_wheel", "Q"),
        ("headlights", "H"),
        ("left_stick_drag", "MOUSE4"),
        ("right_stick_drag", "MOUSE5"),
        ("flight_throttle_up", "NUMADD"),
        ("flight_throttle_down", "NUMSUBTRACT"),
        ("flight_yaw_left", "Q, NUM7"),
        ("flight_yaw_right", "E, NUM9"),
        ("flight_pitch_down", "W, NUM8"),
        ("flight_pitch_up", "S, NUM5"),
        ("flight_roll_left", "A, NUM4"),
        ("flight_roll_right", "D, NUM6"),
        ("flight_fire", "SPACE, NUM0"),
        ("flight_gear", "G"),
    ];

    /// Canonical Classic PC bindings matching `velo-hle` `gameinput/mouse.rs` (`CLASSIC_PRESET`).
    pub const CLASSIC_CONTROL_BINDINGS: &'static [(&'static str, &'static str)] = &[
        ("move_up", "W"),
        ("move_down", "S"),
        ("move_left", "A"),
        ("move_right", "D"),
        ("walk", "G"),
        ("sprint", "SPACE"),
        ("jump", "MOUSE3, B"),
        ("crouch", "SHIFT"),
        ("reload", "CTRL"),
        ("enter_vehicle", "F, E"),
        ("interact", "none"),
        ("weapon_wheel", "TAB"),
        ("cover", "Q"),
        ("look_behind", "C"),
        ("focus", "CAPSLOCK"),
        ("confirm", "ENTER"),
        ("cancel", "BACKSPACE"),
        ("view", "V, M"),
        ("menu", "ESC"),
        ("pause", "P"),
        ("map", "none"),
        ("dpad_up", "UP, T"),
        ("dpad_down", "DOWN"),
        ("dpad_left", "LEFT"),
        ("dpad_right", "RIGHT"),
        ("aim_key", "Z"),
        ("shoot_key", "X"),
        ("handbrake", "SPACE"),
        ("right_stick_mouse", "ALT"),
        ("horn", "G"),
        ("radio_wheel", "Q"),
        ("headlights", "H"),
        ("left_stick_drag", "MOUSE4"),
        ("right_stick_drag", "MOUSE5"),
        ("flight_throttle_up", "NUMADD"),
        ("flight_throttle_down", "NUMSUBTRACT"),
        ("flight_yaw_left", "Q, NUM7"),
        ("flight_yaw_right", "E, NUM9"),
        ("flight_pitch_down", "W, NUM8"),
        ("flight_pitch_up", "S, NUM5"),
        ("flight_roll_left", "A, NUM4"),
        ("flight_roll_right", "D, NUM6"),
        ("flight_fire", "SPACE, NUM0"),
        ("flight_gear", "G"),
    ];

    /// Apply a controls preset (`"default"`, `"vodka"`, `"classic"`, or `"custom"`).
    /// `"custom"` preserves existing `[controls.bindings]` untouched.
    pub fn apply_controls_preset(&mut self, preset: &str) {
        let p = match preset.trim().to_ascii_lowercase().as_str() {
            "vodka" => "vodka",
            "classic" => "classic",
            "custom" => "custom",
            _ => "default",
        };
        self.controls.preset = p.into();
        self.controls.bindings_rev = self.controls.bindings_rev.max(CONTROLS_BINDINGS_REV);
        if p == "custom" {
            return;
        }
        self.controls.bindings.clear();
        let table: &[(&str, &str)] = match p {
            "vodka" => Self::VODKA_CONTROL_BINDINGS,
            "classic" => Self::CLASSIC_CONTROL_BINDINGS,
            _ => &[],
        };
        for &(item, this_item) in table {
            self.controls.bindings.insert(item.into(), this_item.into());
        }
    }

    /// Override a single KBM binding in `[controls.bindings]` using canonical `mouse.rs`
    /// key names, stripping any shadowing legacy alias (`X`/`Y`/`B`/`A`/`LS`/`HalfTrigger`)
    /// so single-key rebinds always take effect and persist cleanly across launches.
    pub fn set_control_binding(&mut self, action: &str, keys: &str) {
        let canonical = action.trim().to_ascii_lowercase();
        if canonical.is_empty() {
            return;
        }
        let shadowing: &[&str] = match canonical.as_str() {
            "sprint" => &["a"],
            "jump" => &["x"],
            "reload" => &["b"],
            "enter_vehicle" => &["y"],
            "weapon_wheel" => &["lb"],
            "cover" => &["rb"],
            "crouch" => &["ls", "walkrunsprint"],
            "look_behind" => &["rs"],
            "partial_trigger" => &["halftrigger"],
            _ => &[],
        };
        if !shadowing.is_empty() {
            self.controls
                .bindings
                .retain(|k, _| !shadowing.iter().any(|alias| k.eq_ignore_ascii_case(alias)));
        }
        let value = keys.trim();
        if value.is_empty() {
            self.controls.bindings.remove(&canonical);
        } else {
            self.controls.bindings.insert(canonical, value.into());
        }
        self.controls.preset = "custom".into();
        self.controls.bindings_rev = self.controls.bindings_rev.max(CONTROLS_BINDINGS_REV);
    }

    /// Align pre-v0.7.1 `velo.toml` files (missing or `< 2` `[controls] bindings_rev`) with
    /// engine `mouse.rs` (`VELO_CONTROLS_BINDINGS_REV = 2`): discard stale `[controls.bindings]`
    /// left behind on built-in presets (`default`/`vodka`/`classic`) and re-seed canonical tables
    /// before stamping `bindings_rev = 2`, while preserving `preset = "custom"` bindings untouched.
    fn migrate_legacy_controls_bindings(&mut self) {
        if self.controls.bindings_rev < CONTROLS_BINDINGS_REV {
            let preset = self.controls.preset.clone();
            if matches!(preset.as_str(), "default" | "vodka" | "classic") {
                self.apply_controls_preset(&preset);
            } else {
                self.controls.bindings_rev = CONTROLS_BINDINGS_REV;
            }
            return;
        }
        self.repair_legacy_preset_bindings();
    }

    /// Upgrade broken v0.7.0-hf2 stub preset bindings (`Y`/`X`/`HalfTrigger`/`WalkRunSprint`)
    /// when `preset = "vodka"` or `"classic"` has only those legacy stub keys.
    fn repair_legacy_preset_bindings(&mut self) {
        if self.controls.preset == "vodka" && !self.controls.bindings.is_empty() {
            let is_legacy_stub = self
                .controls
                .bindings
                .keys()
                .all(|k| matches!(k.as_str(), "Y" | "X" | "HalfTrigger" | "WalkRunSprint"))
                && self.controls.bindings.contains_key("WalkRunSprint");
            if is_legacy_stub {
                self.apply_controls_preset("vodka");
            }
        } else if self.controls.preset == "classic"
            && self.controls.bindings.len() == 2
            && self.controls.bindings.get("Y").map(String::as_str) == Some("F")
            && self.controls.bindings.get("X").map(String::as_str) == Some("R")
        {
            self.apply_controls_preset("classic");
        }
    }

    /// Compute deduplicated `VELO_OWNED` addon IDs from `[addons]`.
    pub fn owned_addon_ids(&self) -> Vec<String> {
        let mut output = Vec::new();
        let mut push = |contents: &str| {
            let norm = contents.trim().to_ascii_uppercase();
            if !norm.is_empty() && norm != "NONE" && !output.contains(&norm) {
                output.push(norm);
            }
        };
        if self.addons.ultimate_edition {
            push(ADDON_ULTIMATE_EDITION);
        }
        if self.addons.vice_city_pack {
            push(ADDON_VICE_CITY_PACK);
        }
        for extra in &self.addons.extra_ids {
            for piece in extra.split(',') {
                push(piece);
            }
        }
        output
    }

    pub fn effective_console(&self) -> &str {
        if self.meta.console.eq_ignore_ascii_case("series-s") {
            "series-s"
        } else {
            "series-x"
        }
    }

    /// Build a short human-readable summary of differences from `previous` (for snapshot history).
    pub fn diff_summary(&self, previous: &Self) -> String {
        let mut changes = Vec::new();
        if self.meta.profile != previous.meta.profile {
            changes.push(format!("profile -> {}", self.meta.profile));
        }
        if self.display.resolution != previous.display.resolution {
            changes.push(format!("resolution -> {}", self.display.resolution));
        }
        if self.display.frame_pacing != previous.display.frame_pacing {
            changes.push(format!("pacing -> {}", self.display.frame_pacing));
        }
        if self.display.vsync != previous.display.vsync {
            changes.push(format!("vsync -> {}", self.display.vsync));
        }
        if self.display.hdr != previous.display.hdr {
            changes.push(format!("hdr -> {}", self.display.hdr));
        }
        if self.graphics.upscaler != previous.graphics.upscaler {
            changes.push(format!("upscaler -> {}", self.graphics.upscaler));
        }
        if self.graphics.frame_generator != previous.graphics.frame_generator {
            changes.push(format!(
                "frame_generator -> {}",
                self.graphics.frame_generator
            ));
        }
        if self.graphics.frame_generation != previous.graphics.frame_generation {
            changes.push(format!(
                "frame_generation -> {}",
                self.graphics.frame_generation
            ));
        }
        if self.graphics.frame_warp != previous.graphics.frame_warp {
            changes.push(format!("frame_warp -> {}", self.graphics.frame_warp));
        }
        if self.graphics.dlss_nr != previous.graphics.dlss_nr {
            changes.push(format!("dlss_nr -> {}", self.graphics.dlss_nr));
        }
        if self.controls.preset != previous.controls.preset {
            changes.push(format!("controls -> {}", self.controls.preset));
        }
        if self.mods.clean_launch != previous.mods.clean_launch {
            changes.push(format!("clean_launch -> {}", self.mods.clean_launch));
        }
        if self.achievements != previous.achievements {
            changes.push("achievements updated".into());
        }
        if self.overrides != previous.overrides {
            changes.push("overrides updated".into());
        }
        if changes.is_empty() {
            "Settings updated".into()
        } else if changes.len() <= 3 {
            changes.join(", ")
        } else {
            format!("{}, +{} more", changes[..2].join(", "), changes.len() - 2)
        }
    }

    fn adopt_legacy_pad_chord(&mut self, padding_chord_written: bool) {
        let Some(extra_key) = self.extra_keys.get_mut("ui") else {
            return;
        };
        let legacy = extra_key.remove(LEGACY_PAD_CHORD_KEY);
        if extra_key.is_empty() {
            self.extra_keys.remove("ui");
        }
        if padding_chord_written {
            return;
        }
        if let Some(enabled) = legacy.as_ref().and_then(as_bool) {
            self.ui.pad_chord = enabled;
        }
    }

    pub(crate) fn dedup_canonical_game_keys(&mut self) {
        for canonical_game_key in CANONICAL_GAME_KEYS {
            self.graphics.game.remove(*canonical_game_key);
        }
    }

    fn apply_parsed_entry(&mut self, section: &str, lookup_key: &str, toml_value: TomlValue) {
        let lower_key = lookup_key.to_ascii_lowercase();
        match section {
            "meta" => match lower_key.as_str() {
                "schema_version" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.meta.schema_version = u32;
                    }
                }
                "profile" => {
                    let string = as_string(&toml_value);
                    let trimmed = string.trim();
                    let lower = trimmed.to_ascii_lowercase();
                    self.meta.profile =
                        if matches!(lower.as_str(), "" | "auto" | "default" | "custom") {
                            lower
                        } else {
                            Self::canonical_profile_name(trimmed)
                                .map(str::to_owned)
                                .unwrap_or(string)
                        };
                }
                "console" => self.meta.console = as_string(&toml_value).to_ascii_lowercase(),
                "game_dir" => self.meta.game_dir = as_string(&toml_value),
                "setup_done" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.meta.setup_done = b;
                    }
                }
                "cache_dir" => self.meta.cache_dir = as_string(&toml_value),
                "shader_replace_version" => {
                    self.meta.shader_replace_version = as_string(&toml_value)
                }
                "cache_epoch" => self.meta.cache_epoch = as_string(&toml_value),
                "shader_hash" => self.meta.shader_hash = as_string(&toml_value),
                "last_version" => self.meta.last_version = as_string(&toml_value),
                "cache_slot" => self.meta.cache_slot = as_string(&toml_value),
                "old_cache_dir" => self.meta.old_cache_dir = as_string(&toml_value),
                _ => {
                    self.extra_keys
                        .entry("meta".into())
                        .or_default()
                        .insert(lookup_key.into(), toml_value);
                }
            },
            "display" => match lower_key.as_str() {
                "monitor" => self.display.monitor = as_string(&toml_value),
                "resolution" => {
                    let ascii_lowercase = as_string(&toml_value).to_ascii_lowercase();
                    self.display.resolution = if ascii_lowercase == "monitor"
                        || ascii_lowercase == "default"
                        || ascii_lowercase.is_empty()
                    {
                        "match_monitor".into()
                    } else {
                        ascii_lowercase
                    };
                }
                "window_mode" => {
                    self.display.window_mode = as_string(&toml_value).to_ascii_lowercase()
                }
                "frame_pacing" => {
                    self.display.frame_pacing = as_string(&toml_value).to_ascii_lowercase()
                }
                "vsync_before_auto" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.display.vsync_before_auto = b;
                    }
                }
                "frame_rate" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.display.frame_rate = u32;
                    }
                }
                "vsync" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.display.vsync = b;
                    }
                }
                "no_tearing" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.display.no_tearing = b;
                    }
                }
                "sync_interval" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.display.sync_interval = u32.min(4);
                    }
                }
                "hdr" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.display.hdr = b;
                    }
                }
                "hdr_auto" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.display.hdr_auto = b;
                    }
                }
                "hdr_tonemap" => {
                    self.display.hdr_tonemap = as_string(&toml_value).to_ascii_lowercase()
                }
                "hdr_peak_nits" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.display.hdr_peak_nits = u32;
                    }
                }
                "hdr_paper_white" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.display.hdr_paper_white = u32;
                    }
                }
                "hdr_brightness" => {
                    if let Some(value) = as_f32(&toml_value) {
                        self.display.set_hdr_brightness(value);
                    }
                }
                "background_fps" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.display.background_fps = u32;
                    }
                }
                "stretch" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.display.stretch = b;
                    }
                }
                _ => {
                    self.extra_keys
                        .entry("display".into())
                        .or_default()
                        .insert(lookup_key.into(), toml_value);
                }
            },
            "graphics" => match lower_key.as_str() {
                "upscaler" => self.graphics.upscaler = as_string(&toml_value).to_ascii_lowercase(),
                "upscaler_mode" => {
                    self.graphics.upscaler_mode = normalize_upscaler_mode(&as_string(&toml_value))
                }
                "rr_mode" => self.graphics.rr_mode = as_string(&toml_value).to_ascii_lowercase(),
                "dlss_preset" => {
                    self.graphics.dlss_preset = as_string(&toml_value).to_ascii_lowercase()
                }
                "sharpen_mode" => {
                    let mode = as_string(&toml_value).trim().to_ascii_lowercase();
                    if matches!(mode.as_str(), "nis" | "cas") {
                        self.graphics.sharpen_mode = mode;
                    }
                }
                "frame_generator" => {
                    let ascii_lowercase = as_string(&toml_value).to_ascii_lowercase();
                    self.graphics.frame_generator = if ascii_lowercase == "skodar" {
                        "dlss".into()
                    } else {
                        ascii_lowercase
                    };
                }
                "frame_generation" => {
                    self.graphics.frame_generation = as_string(&toml_value).to_ascii_lowercase()
                }
                "streamline" => {
                    self.graphics.streamline = as_string(&toml_value).to_ascii_lowercase()
                }
                "mfg_unlocker" => {
                    self.graphics.mfg_unlocker = as_string(&toml_value).to_ascii_lowercase()
                }
                "xess_fg" => self.graphics.xess_fg = as_string(&toml_value).to_ascii_lowercase(),
                "reflex" => self.graphics.reflex = as_string(&toml_value).to_ascii_lowercase(),
                "frame_warp" => {
                    self.graphics.frame_warp = as_string(&toml_value).to_ascii_lowercase()
                }
                "frame_warp_with_fg" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.frame_warp_with_fg = b;
                    }
                }
                "dlss_nr" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.dlss_nr = b;
                    }
                }
                "dlss_nr_build" => {
                    self.graphics.dlss_nr_build = as_string(&toml_value).to_ascii_lowercase()
                }
                "dlss_nr_intensity" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.graphics.dlss_nr_intensity = u32;
                    }
                }
                "dlss_nr_structure" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.graphics.dlss_nr_structure = u32;
                    }
                }
                "dlss_nr_tone" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.graphics.dlss_nr_tone = u32;
                    }
                }
                "dlss_nr_skin" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.graphics.dlss_nr_skin = u32;
                    }
                }
                "rt_ultra" => self.graphics.rt_ultra = as_string(&toml_value).to_ascii_lowercase(),
                "rt_gi_ultra" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.rt_gi_ultra = b;
                    }
                }
                "depth_of_field" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.depth_of_field = b;
                    }
                }
                "vignette" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.vignette = b;
                    }
                }
                "heatwave" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.heatwave = b;
                    }
                }
                "view_distance" => self.graphics.view_distance = as_string(&toml_value),
                "movies" => self.graphics.movies = as_string(&toml_value).to_ascii_lowercase(),
                "tree_tessellation" | "tree_tessellation_enabled" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.tree_tessellation_enabled = b;
                    }
                }
                "hair_tile_shadows" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.hair_tile_shadows = b;
                    }
                }
                "rr_rt_blend" => self.graphics.rr_rt_blend = RR_RT_BLEND_RETIRED.into(),
                "aniso_16" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.aniso_16 = b;
                    }
                }
                "weather_fix" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.weather_fix = b;
                    }
                }
                "rain_fix" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.rain_fix = b;
                    }
                }
                "water_disturber_order" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.graphics.water_disturber_order = b;
                    }
                }
                "ui_half" => self.graphics.ui_half = normalize_ui_half(&as_string(&toml_value)),
                "low_memory" => {
                    self.graphics.low_memory = as_string(&toml_value).to_ascii_lowercase()
                }
                "prewarm_tier" => {
                    self.graphics.prewarm_tier = as_string(&toml_value).to_ascii_lowercase()
                }
                "vram_limit" => {
                    self.graphics.vram_limit = as_string(&toml_value).to_ascii_lowercase()
                }
                "shader_replace" => {
                    self.graphics.shader_replace = as_string(&toml_value).to_ascii_lowercase()
                }
                "stream_budget" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.graphics.stream_budget = u32;
                    }
                }
                "card_budget" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.graphics.card_budget = u32;
                    }
                }
                _ => {
                    self.extra_keys
                        .entry("graphics".into())
                        .or_default()
                        .insert(lookup_key.into(), toml_value);
                }
            },
            "graphics.game" => {
                if lower_key == "first_person" {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.first_person = b;
                    }
                } else if !CANONICAL_GAME_KEYS.contains(&lower_key.as_str()) {
                    self.graphics.game.insert(lower_key, as_string(&toml_value));
                }
            }
            "controls" => match lower_key.as_str() {
                "kbm_enabled" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.kbm_enabled = b;
                    }
                }
                "keyboard_driving" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.keyboard_driving = b;
                    }
                }
                "mixed_input" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.mixed_input = b;
                    }
                }
                "prompts" => self.controls.prompts = canonical_prompts(&as_string(&toml_value)),
                "preset" => {
                    let ascii_lowercase = as_string(&toml_value).trim().to_ascii_lowercase();
                    self.controls.preset = if ascii_lowercase == "modern" {
                        "default".into()
                    } else {
                        ascii_lowercase
                    };
                }
                "bindings_rev" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.controls.bindings_rev = u32;
                    }
                }
                "sensitivity" => {
                    if let Some(f32) = as_f32(&toml_value) {
                        self.controls.sensitivity = f32;
                    }
                }
                "invert_y" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.invert_y = b;
                    }
                }
                "native_aim" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.native_aim = b;
                    }
                }
                "menu_mouse" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.menu_mouse = b;
                    }
                }
                "first_person" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.first_person = b;
                    }
                }
                "first_person_fov" => {
                    self.controls.first_person_fov =
                        as_u32(&toml_value).map_or(0, first_person_fov_or_default);
                }
                "pad_first_person" => {
                    self.controls.set_pad_first_person(&as_string(&toml_value));
                }
                "ds_touchpad_map" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.ds_touchpad_map = b;
                    }
                }
                "ds_haptics" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.ds_haptics = b;
                    }
                }
                "ds_haptics_gain" => {
                    if let Some(i32) = as_i32(&toml_value) {
                        self.controls.ds_haptics_gain = i32;
                    }
                }
                "ds_triggers" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.ds_triggers = b;
                    }
                }
                "ds_trigger_strength" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.controls.ds_trigger_strength = u32.min(100);
                    }
                }
                "ds_trigger_rumble" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.ds_trigger_rumble = b;
                    }
                }
                "ds_speaker" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.ds_speaker = b;
                    }
                }
                "ds_speaker_gain" => {
                    if let Some(i32) = as_i32(&toml_value) {
                        self.controls.ds_speaker_gain = i32.clamp(-12, 12);
                    }
                }
                "ds_police_radio" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.ds_police_radio = b;
                    }
                }
                "ds_lightbar" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.controls.ds_lightbar = b;
                    }
                }
                _ => {
                    self.extra_keys
                        .entry("controls".into())
                        .or_default()
                        .insert(lookup_key.into(), toml_value);
                }
            },
            "controls.bindings" => {
                self.controls
                    .bindings
                    .insert(lookup_key.into(), as_string(&toml_value));
            }
            "addons" => match lower_key.as_str() {
                "ultimate_edition" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.addons.ultimate_edition = b;
                    }
                }
                "vice_city_pack" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.addons.vice_city_pack = b;
                    }
                }
                "extra_ids" => {
                    self.addons.extra_ids = as_array(&toml_value);
                }
                _ => {
                    self.extra_keys
                        .entry("addons".into())
                        .or_default()
                        .insert(lookup_key.into(), toml_value);
                }
            },
            "ui" => match lower_key.as_str() {
                "overlay_style" => {
                    let ascii_lowercase = as_string(&toml_value).to_ascii_lowercase();
                    self.ui.overlay_style = match ascii_lowercase.as_str() {
                        "quick" => "quick".into(),
                        "full" | "classic" | "modern" => "full".into(),
                        _ => ascii_lowercase,
                    };
                }
                "perf_overlay" => {
                    let string = as_string(&toml_value);
                    self.ui.perf_overlay = match string.trim().to_ascii_lowercase().as_str() {
                        "off" | "0" => "off".into(),
                        "compact" | "small" | "mini" => "mini".into(),
                        "medium" | "expanded" | "detail" | "detailed" | "full" | "1" => {
                            "medium".into()
                        }
                        ascii_lowercase => ascii_lowercase.into(),
                    };
                }
                "perf_overlay_style" => {
                    self.ui.perf_overlay_style =
                        normalize_perf_overlay_style(&as_string(&toml_value));
                }
                "hud_specs" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.ui.hud_specs = b;
                    }
                }
                "shader_toast" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.ui.shader_toast = b;
                    }
                }
                "pad_chord" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.ui.pad_chord = b;
                    }
                }
                "panel_corner" => {
                    let string = as_string(&toml_value);
                    self.ui.panel_corner = match string.trim().to_ascii_lowercase().as_str() {
                        "top-left" | "top_left" | "left" => "top-left".into(),
                        "top-center" | "top_center" | "top-middle" | "center" => {
                            "top-center".into()
                        }
                        "top-right" | "top_right" | "right" => "top-right".into(),
                        "bottom-left" | "bottom_left" => "bottom-left".into(),
                        "bottom-right" | "bottom_right" => "bottom-right".into(),
                        ascii_lowercase => ascii_lowercase.into(),
                    };
                }
                "panel_opacity" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.ui.panel_opacity = u32;
                    }
                }
                "panel_scale" => {
                    if let Some(u32) = as_u32(&toml_value) {
                        self.ui.panel_scale = u32;
                    }
                }
                "panel_color" => self.ui.panel_color = as_string(&toml_value).to_ascii_lowercase(),
                "advisor" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.ui.advisor = b;
                    }
                }
                "reduce_motion" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.ui.reduce_motion = b;
                    }
                }
                "check_updates" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.ui.check_updates = b;
                    }
                }
                _ => {
                    self.extra_keys
                        .entry("ui".into())
                        .or_default()
                        .insert(lookup_key.into(), toml_value);
                }
            },
            "launcher" => match lower_key.as_str() {
                "allow_custom_binary" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.launcher.allow_custom_binary = b;
                    }
                }
                _ => {
                    self.extra_keys
                        .entry("launcher".into())
                        .or_default()
                        .insert(lookup_key.into(), toml_value);
                }
            },
            "updates" => match lower_key.as_str() {
                "check_on_startup" | "check_updates" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.updates.check_on_startup = b;
                    }
                }
                "channel" => {
                    self.updates.channel = normalize_update_channel(&as_string(&toml_value));
                }
                "skipped_version" => {
                    self.updates.skipped_version = as_string(&toml_value).trim().to_string();
                }
                _ => {
                    self.extra_keys
                        .entry("updates".into())
                        .or_default()
                        .insert(lookup_key.into(), toml_value);
                }
            },
            "mods" => match lower_key.as_str() {
                "clean_launch" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.mods.clean_launch = b;
                    }
                }
                "vise_auto_disable_mnk" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.mods.vise_auto_disable_mnk = b;
                    }
                }
                "auto_backup_saves" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.mods.auto_backup_saves = b;
                    }
                }
                "vise_release_url" => self.mods.vise_release_url = as_string(&toml_value),
                "last_vise_check_epoch" => {
                    if let Some(u64) = as_u64(&toml_value) {
                        self.mods.last_vise_check_epoch = u64;
                    }
                }
                _ => {
                    self.extra_keys
                        .entry("mods".into())
                        .or_default()
                        .insert(lookup_key.into(), toml_value);
                }
            },
            "achievements" => match lower_key.as_str() {
                "enabled" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.achievements.enabled = b;
                    }
                }
                "toasts" => {
                    self.achievements.toasts =
                        normalize_achievements_toasts(&as_string(&toml_value));
                }
                "sound" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.achievements.sound = b;
                    }
                }
                "volume" => {
                    if let Some(i32) = as_i32(&toml_value) {
                        self.achievements.volume = i32.clamp(0, 100) as u8;
                    }
                }
                "position" => {
                    self.achievements.position =
                        normalize_achievements_position(&as_string(&toml_value));
                }
                "hide_secrets" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.achievements.hide_secrets = b;
                    }
                }
                "progress_toasts" => {
                    if let Some(b) = as_bool(&toml_value) {
                        self.achievements.progress_toasts = b;
                    }
                }
                _ => {
                    self.extra_keys
                        .entry("achievements".into())
                        .or_default()
                        .insert(lookup_key.into(), toml_value);
                }
            },
            "overrides" => {
                self.overrides
                    .insert(lookup_key.to_ascii_uppercase(), as_string(&toml_value));
            }
            another => {
                self.extra_sections
                    .entry(another.into())
                    .or_default()
                    .insert(lookup_key.into(), toml_value);
            }
        }
    }
}

pub fn canonical_prompts(contents: &str) -> String {
    let lowered = contents.trim().to_ascii_lowercase();
    match lowered.as_str() {
        "" => "auto",
        "ps" | "ps4" | "ps5" | "dualsense" => "playstation",
        "keycaps" | "keyboard" | "kb" | "kbm" | "mnk" => "keys",
        "steamdeck" | "sc" => "steam",
        _ => return lowered,
    }
    .into()
}

fn strip_comment(text_line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, character) in text_line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_double = false;
            }
        } else if in_single {
            if character == '\'' {
                in_single = false;
            }
        } else {
            match character {
                '\'' => in_single = true,
                '"' => in_double = true,
                '#' | ';' => return &text_line[..i],
                _ => {}
            }
        }
    }
    text_line
}

fn split_key_value(text_line: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, character) in text_line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_double = false;
            }
        } else if in_single {
            if character == '\'' {
                in_single = false;
            }
        } else {
            match character {
                '\'' => in_single = true,
                '"' => in_double = true,
                '=' => return Some((&text_line[..i], &text_line[i + 1..])),
                _ => {}
            }
        }
    }
    None
}

fn unquote_key(contents: &str) -> String {
    if contents.len() >= 2
        && ((contents.starts_with('"') && contents.ends_with('"'))
            || (contents.starts_with('\'') && contents.ends_with('\'')))
    {
        contents[1..contents.len() - 1].to_string()
    } else {
        contents.to_string()
    }
}

fn parse_double_quoted(contents: &str, line_no: usize) -> Result<String> {
    ensure!(
        contents.len() >= 2 && contents.starts_with('"') && contents.ends_with('"'),
        "velo.toml:{line_no}: unterminated double-quoted string"
    );
    let nested = &contents[1..contents.len() - 1];
    let mut output = String::with_capacity(nested.len());
    let mut chars = nested.chars().peekable();
    while let Some(char) = chars.next() {
        if char == '\\' {
            match chars.peek().copied() {
                Some('"') => {
                    chars.next();
                    output.push('"');
                }
                Some('\\') => {
                    chars.next();
                    output.push('\\');
                }
                Some('n') => {
                    chars.next();
                    output.push('\n');
                }
                Some('r') => {
                    chars.next();
                    output.push('\r');
                }
                Some('t') => {
                    chars.next();
                    output.push('\t');
                }
                // Tolerate unescaped Windows paths like "D:\Games\Cache"
                Some(another) => {
                    chars.next();
                    output.push('\\');
                    output.push(another);
                }
                None => output.push('\\'),
            }
        } else {
            output.push(char);
        }
    }
    Ok(output)
}

fn parse_array(contents: &str, line_no: usize) -> Result<Vec<String>> {
    ensure!(
        contents.starts_with('[') && contents.ends_with(']'),
        "velo.toml:{line_no}: malformed array"
    );
    let nested = contents[1..contents.len() - 1].trim();
    if nested.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut begin = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, character) in nested.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_double = false;
            }
        } else if in_single {
            if character == '\'' {
                in_single = false;
            }
        } else {
            match character {
                '\'' => in_single = true,
                '"' => in_double = true,
                ',' => {
                    let element = nested[begin..i].trim();
                    if !element.is_empty() {
                        items.push(as_string(&parse_value(element, line_no)?));
                    }
                    begin = i + 1;
                }
                _ => {}
            }
        }
    }
    let tail = nested[begin..].trim();
    if !tail.is_empty() {
        items.push(as_string(&parse_value(tail, line_no)?));
    }
    Ok(items)
}

fn parse_value(contents: &str, line_no: usize) -> Result<TomlValue> {
    if contents.is_empty() {
        return Ok(TomlValue::Str(String::new()));
    }
    if contents.starts_with('\'') {
        ensure!(
            contents.len() >= 2 && contents.ends_with('\''),
            "velo.toml:{line_no}: unterminated single-quoted literal string"
        );
        return Ok(TomlValue::Str(contents[1..contents.len() - 1].to_string()));
    }
    if contents.starts_with('"') {
        return Ok(TomlValue::Str(parse_double_quoted(contents, line_no)?));
    }
    if contents.starts_with('[') {
        return Ok(TomlValue::Array(parse_array(contents, line_no)?));
    }
    match contents.to_ascii_lowercase().as_str() {
        "true" => return Ok(TomlValue::Bool(true)),
        "false" => return Ok(TomlValue::Bool(false)),
        _ => {}
    }
    if let Ok(i) = contents.parse::<i64>() {
        return Ok(TomlValue::Int(i));
    }
    if contents.contains('.')
        && let Ok(f) = contents.parse::<f64>()
        && f.is_finite()
    {
        return Ok(TomlValue::Float(f));
    }
    Ok(TomlValue::Str(contents.to_string()))
}

fn as_bool(toml_value: &TomlValue) -> Option<bool> {
    match toml_value {
        TomlValue::Bool(b) => Some(*b),
        TomlValue::Int(0) => Some(false),
        TomlValue::Int(1) => Some(true),
        TomlValue::Str(contents) => match contents.trim().to_ascii_lowercase().as_str() {
            "true" | "on" | "1" | "yes" => Some(true),
            "false" | "off" | "0" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn as_u32(toml_value: &TomlValue) -> Option<u32> {
    match toml_value {
        TomlValue::Int(int) => u32::try_from(*int).ok(),
        TomlValue::Str(contents) => contents.trim().parse::<u32>().ok(),
        _ => None,
    }
}

fn as_u64(toml_value: &TomlValue) -> Option<u64> {
    match toml_value {
        TomlValue::Int(int) => u64::try_from(*int).ok(),
        TomlValue::Str(contents) => contents.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn as_i32(toml_value: &TomlValue) -> Option<i32> {
    match toml_value {
        TomlValue::Int(int) => i32::try_from(*int).ok(),
        TomlValue::Str(contents) => contents.trim().parse::<i32>().ok(),
        _ => None,
    }
}

fn as_f32(toml_value: &TomlValue) -> Option<f32> {
    match toml_value {
        TomlValue::Float(float) => Some(*float as f32),
        TomlValue::Int(int) => Some(*int as f32),
        TomlValue::Str(contents) => contents
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|item| item.is_finite()),
        _ => None,
    }
}

fn as_string(toml_value: &TomlValue) -> String {
    match toml_value {
        TomlValue::Str(contents) => contents.clone(),
        TomlValue::Bool(b) => if *b { "true" } else { "false" }.into(),
        TomlValue::Int(int) => int.to_string(),
        TomlValue::Float(float) => format!("{float:.2}"),
        TomlValue::Array(array) => array.join(","),
    }
}

fn as_array(toml_value: &TomlValue) -> Vec<String> {
    match toml_value {
        TomlValue::Array(array) => array.clone(),
        TomlValue::Str(contents) if contents.trim().is_empty() => Vec::new(),
        TomlValue::Str(contents) => contents
            .split(',')
            .map(|item| item.trim().to_string())
            .filter(|item| !item.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn format_key(contents: &str) -> String {
    if !contents.is_empty()
        && contents
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        contents.to_string()
    } else {
        format_toml_string(contents)
    }
}

pub fn format_toml_string(contents: &str) -> String {
    let has_bs = contents.contains('\\');
    let has_sq = contents.contains('\'');
    let has_control = contents.chars().any(|character| {
        character == '\n' || character == '\r' || character == '\t' || character.is_control()
    });
    if has_bs && !has_sq && !has_control {
        format!("'{contents}'")
    } else {
        let mut output = String::with_capacity(contents.len() + 2);
        output.push('"');
        for character in contents.chars() {
            match character {
                '\\' => output.push_str("\\\\"),
                '"' => output.push_str("\\\""),
                '\n' => output.push_str("\\n"),
                '\r' => output.push_str("\\r"),
                '\t' => output.push_str("\\t"),
                another => output.push(another),
            }
        }
        output.push('"');
        output
    }
}

enum ConfigOutput {
    Legacy(String),
    Document {
        doc: velo_settings_core::toml::VeloDoc,
        section: String,
    },
}

impl ConfigOutput {
    fn section(&mut self, name: &str) {
        match self {
            Self::Legacy(contents) => {
                if !contents.is_empty() {
                    contents.push('\n');
                }
                contents.push_str(&format!("[{name}]\n"));
            }
            Self::Document { section, .. } => name.clone_into(section),
        }
    }

    fn comment(&mut self, comment: &str) {
        if let Self::Legacy(contents) = self {
            contents.push_str(comment);
        }
    }

    fn value(&mut self, lookup_key: &str, value: TomlValue, round_float: bool) {
        use velo_settings_core::toml::VeloValue;
        match self {
            Self::Document {
                doc: document,
                section,
            } => {
                let value = match value {
                    TomlValue::Bool(value) => VeloValue::Bool(value),
                    TomlValue::Int(value) => VeloValue::Int(value),
                    TomlValue::Float(value) if round_float => {
                        VeloValue::Float((value * 100.).round() / 100.)
                    }
                    TomlValue::Float(value) => VeloValue::Float(value),
                    TomlValue::Str(value) => VeloValue::Str(value),
                    TomlValue::Array(items) => {
                        VeloValue::Array(items.into_iter().map(VeloValue::Str).collect())
                    }
                };
                document.set(section, lookup_key, value);
            }
            Self::Legacy(contents) => {
                let formatted = match value {
                    TomlValue::Bool(value) => value.to_string(),
                    TomlValue::Int(value) => value.to_string(),
                    TomlValue::Float(value) if round_float => format!("{value:.2}"),
                    TomlValue::Float(value) => format!("{:?}", value as f32),
                    TomlValue::Str(value) => format_toml_string(&value),
                    TomlValue::Array(items) => format!(
                        "[{}]",
                        items
                            .iter()
                            .map(|item| format_toml_string(item))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                };
                contents.push_str(&format!("{} = {formatted}\n", format_key(lookup_key)));
            }
        }
    }
}

fn write_str(config_output: &mut ConfigOutput, contents: &str, this_text: &str) {
    config_output.value(contents, TomlValue::Str(this_text.to_owned()), false);
}

fn write_bool(config_output: &mut ConfigOutput, contents: &str, flag: bool) {
    config_output.value(contents, TomlValue::Bool(flag), false);
}

fn write_u32(config_output: &mut ConfigOutput, contents: &str, number: u32) {
    config_output.value(contents, TomlValue::Int(i64::from(number)), false);
}

fn write_u64(config_output: &mut ConfigOutput, contents: &str, number: u64) {
    let value =
        i64::try_from(number).map_or_else(|_| TomlValue::Str(number.to_string()), TomlValue::Int);
    config_output.value(contents, value, false);
}

fn write_i32(config_output: &mut ConfigOutput, contents: &str, number: i32) {
    config_output.value(contents, TomlValue::Int(i64::from(number)), false);
}

fn write_f32(config_output: &mut ConfigOutput, contents: &str, amount: f32) {
    config_output.value(contents, TomlValue::Float(f64::from(amount)), true);
}

fn write_array(config_output: &mut ConfigOutput, contents: &str, items: &[String]) {
    config_output.value(contents, TomlValue::Array(items.to_vec()), false);
}

fn write_extras(config_output: &mut ConfigOutput, extras: Option<&Map<TomlValue>>) {
    if let Some(extras) = extras {
        for (lookup_key, value) in extras {
            config_output.value(lookup_key, value.clone(), true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_windows_paths() {
        let mut config = VeloConfig::default();
        config.meta.game_dir = r"D:\Games\GTA6\Content".into();
        config.meta.cache_dir = r"E:\Cache\v07".into();
        config.meta.setup_done = true;
        config.addons.ultimate_edition = true;
        config.addons.extra_ids = vec!["9PN4LLBR8RCH".into(), "ABCD1234".into()];
        config.overrides.insert("VELO_DEBUG".into(), "1".into());
        config.controls.bindings.insert("Y".into(), "F".into());

        let contents = config.serialize();
        assert!(contents.contains(r"game_dir = 'D:\Games\GTA6\Content'"));
        assert!(contents.contains(r"cache_dir = 'E:\Cache\v07'"));
        assert!(contents.contains("movies = \"intro\""));

        let parsed = VeloConfig::parse(&contents).unwrap();
        assert_eq!(parsed, config);
    }

    #[test]
    fn update_tracking_meta_round_trips_and_stays_out_of_untouched_files() {
        let plain = VeloConfig::default().serialize();
        for lookup_key in [
            "cache_epoch",
            "shader_hash",
            "last_version",
            "cache_slot",
            "old_cache_dir",
        ] {
            assert!(
                !plain.contains(lookup_key),
                "{lookup_key} written while empty"
            );
        }
        let mut config = VeloConfig::default();
        config.meta.cache_epoch = "v070-a".into();
        config.meta.shader_hash = "370024dc".into();
        config.meta.last_version = "v0.7.0".into();
        config.meta.cache_slot = "v070-a".into();
        config.meta.old_cache_dir = r"C:\Users\me\AppData\Local\velo\cache-v07".into();
        let contents = config.serialize();
        assert!(contents.contains("cache_epoch = \"v070-a\""));
        assert!(contents.contains("last_version = \"v0.7.0\""));
        let parsed = VeloConfig::parse(&contents).unwrap();
        assert_eq!(parsed, config);
        assert!(!parsed.extra_keys.contains_key("meta"));
    }

    #[test]
    fn tolerant_reader_bom_comments_backslashes_and_unknown_preservation() {
        let raw_value = "\u{feff}# top comment\n\
; semicolon comment\n\
[meta]\n\
game_dir = \"D:\\Games\\New\\Title\" # trailing comment\n\
future_meta_flag = true\n\
[display]\n\
hdr = on ; hand-edited boolean\n\
resolution = 2560x1440\n\
[graphics]\n\
dlss_preset = m\n\
[graphics.game]\n\
resolution = \"1920x1080\"\n\
texture_quality = \"ultra\"\n\
[custom.section]\n\
my_key = \"keep_me\"\n\
my_list = [\"a\", \"b\"]\n";
        let config = VeloConfig::parse(raw_value).unwrap();
        assert_eq!(config.meta.game_dir, r"D:\Games\New\Title");
        assert!(config.display.hdr);
        assert_eq!(config.display.resolution, "2560x1440");
        assert_eq!(config.graphics.dlss_preset, "m");
        // Duplicate canonical key stripped from [graphics.game]
        assert!(!config.graphics.game.contains_key("resolution"));
        assert_eq!(config.graphics.game["texture_quality"], "ultra");
        // Unknown key & section preserved across serialize/parse
        let output = config.serialize();
        assert!(output.contains("future_meta_flag = true"));
        assert!(output.contains("[custom.section]"));
        assert!(output.contains("my_key = \"keep_me\""));
        let reparsed = VeloConfig::parse(&output).unwrap();
        assert_eq!(reparsed, config);
    }

    #[test]
    fn auto_vrr_restores_vsync_on_leave_and_preset_switch() {
        let mut config = VeloConfig::default();
        config.display.vsync = true;
        config.set_frame_pacing("auto_vrr");
        assert!(!config.display.vsync);
        assert!(config.display.vsync_before_auto);
        assert_eq!(config.display.frame_pacing, "auto_vrr");

        // Switching presets must restore vsync!
        config.apply_profile("PS5 Pro").unwrap();
        assert_eq!(config.display.frame_pacing, "manual");
        assert!(config.display.vsync);

        // And leaving auto_vrr directly also restores vsync.
        config.display.vsync = false;
        config.set_frame_pacing("auto_vrr");
        config.set_frame_pacing("manual");
        assert!(!config.display.vsync);
    }

    #[test]
    fn high_end_profile_has_no_sync_interval_or_clamped_alpha_transmission() {
        let mut config = VeloConfig::default();
        config.apply_profile("High End PC").unwrap();
        assert_eq!(config.meta.profile, "high_end_pc");
        assert_eq!(config.graphics.frame_generation, "2x");
        assert!(!config.graphics.game.contains_key("sync_interval"));
        assert!(!config.graphics.game.contains_key("alpha_transmission"));
        assert_eq!(config.graphics.rr_mode, "default");
    }

    #[test]
    fn typed_defaults_follow_the_shared_registry() {
        use velo_settings_core::registry::{SettingId, setting};

        let config = VeloConfig::default();
        assert_eq!(
            config.graphics.upscaler,
            setting(SettingId::Upscaler).default
        );
        assert_eq!(
            config.graphics.upscaler_mode,
            setting(SettingId::UpscalerMode).default
        );
        assert_eq!(
            config.ui.perf_overlay,
            setting(SettingId::PerfOverlay).default
        );
        let rr = config.graphics.upscaler == "dlss-rr";
        assert_eq!(rr, setting(SettingId::RayReconstruction).default == "on");
    }

    #[test]
    fn default_and_presets_keep_rr_mode_default_so_it_follows_upscaler_mode() {
        let mut config = VeloConfig::default();
        assert_eq!(config.graphics.rr_mode, "default");
        config.apply_profile("PS5 Pro").unwrap();
        assert_eq!(config.graphics.upscaler_mode, "balanced");
        assert_eq!(config.graphics.rr_mode, "default");
        config.apply_profile("High End PC").unwrap();
        assert_eq!(config.graphics.rr_mode, "default");
        for preset in PRESET_NAMES {
            config.graphics.rr_mode = "perf".into();
            config.apply_profile(preset).unwrap();
            assert_eq!(config.graphics.rr_mode, "default", "{preset}");
        }
    }

    #[test]
    fn vsync_round_trips_without_a_zero_sync_interval_and_keeps_an_explicit_two() {
        let vsync = VeloConfig::parse("[display]\nvsync = true\n").unwrap();
        assert!(vsync.display.vsync);
        assert!(!vsync.serialize().contains("sync_interval"));
        assert!(!vsync.document().to_toml().contains("sync_interval"));

        let half_rate = VeloConfig::parse("[display]\nvsync = true\nsync_interval = 2\n").unwrap();
        assert!(half_rate.serialize().contains("sync_interval = 2\n"));
        assert_eq!(
            VeloConfig::parse(&half_rate.serialize()).unwrap(),
            half_rate
        );
    }

    #[test]
    fn fresh_install_defaults_to_quality_upscaling() {
        let renewed = VeloConfig::default();
        assert_eq!(renewed.graphics.upscaler_mode, "quality");
        assert!(
            renewed
                .serialize()
                .contains("upscaler_mode = \"quality\"\n")
        );
        assert_eq!(
            VeloConfig::parse("").unwrap().graphics.upscaler_mode,
            "quality"
        );
    }

    #[test]
    fn saved_upscaler_modes_survive_the_quality_default() {
        for chosen_mode in [
            "ultra-perf",
            "perf",
            "balanced",
            "quality",
            "ultra-quality",
            "native",
        ] {
            let stored = format!("[graphics]\nupscaler_mode = \"{chosen_mode}\"\n");
            let parsed = VeloConfig::parse(&stored).unwrap();
            assert_eq!(parsed.graphics.upscaler_mode, chosen_mode);
            let rewritten = parsed.serialize();
            assert!(
                rewritten.contains(&format!("upscaler_mode = \"{chosen_mode}\"\n")),
                "{chosen_mode}"
            );
            assert_eq!(
                VeloConfig::parse(&rewritten).unwrap(),
                parsed,
                "{chosen_mode}"
            );
        }
    }

    #[test]
    fn sparse_velo_toml_resolves_the_quality_default_and_keeps_preset_modes() {
        use velo_settings_core::registry::{SettingId, setting};
        use velo_settings_core::toml::{VeloDoc, VeloValue};
        let shared = setting(SettingId::UpscalerMode);
        let written_mode = |config: &VeloConfig| {
            VeloDoc::parse(&config.document().to_toml())
                .get(shared.section, shared.key)
                .and_then(VeloValue::scalar_text)
                .unwrap_or_else(|| shared.default.to_owned())
        };
        assert_eq!(VeloConfig::default().graphics.upscaler_mode, shared.default);
        assert_eq!(written_mode(&VeloConfig::default()), "quality");
        for (preset, chosen_mode) in [
            ("low-end", "quality"),
            ("low-spec", "quality"),
            ("series-s", "balanced"),
            ("series-x", "quality"),
            ("ps5-pro", "balanced"),
            ("high-end", "balanced"),
        ] {
            let mut config = VeloConfig::default();
            config.apply_profile(preset).unwrap();
            assert_eq!(config.graphics.upscaler_mode, chosen_mode, "{preset}");
            assert_eq!(written_mode(&config), chosen_mode, "{preset}");
            let reloaded = VeloConfig::from_document(VeloDoc::parse(&config.document().to_toml()));
            assert_eq!(reloaded.graphics.upscaler_mode, chosen_mode, "{preset}");
        }
    }

    const PRESET_NAMES: [&str; 6] = [
        "low-end", "low-spec", "series-s", "series-x", "ps5-pro", "high-end",
    ];

    #[test]
    fn ps5_pro_sets_expected_shadows_textures_volumetrics_and_keeps_the_risky_features_off() {
        use velo_settings_core::toml::VeloDoc;
        let mut config = VeloConfig::default();
        config.apply_profile("ps5-pro").unwrap();
        let game = |lookup_key: &str| config.graphics.game.get(lookup_key).map(String::as_str);
        assert_eq!(game("directional_shadow_quality"), Some("high"));
        assert_eq!(game("local_shadow_quality"), Some("medium"));
        assert_eq!(game("ped_max_texture_quality"), Some("ultra"));
        assert_eq!(game("ped_prop_max_texture_quality"), Some("ultra"));
        assert_eq!(game("weapon_max_texture_quality"), Some("high"));
        assert_eq!(game("max_tex_upgrades_per_frame"), Some("20"));
        assert_eq!(game("volumetrics_quality"), Some("high"));
        assert_eq!(game("vrs_enabled"), Some("false"));
        assert_eq!(game("async_compute_enabled"), Some("false"));
        assert!(!config.graphics.tree_tessellation_enabled);
        assert_eq!(game("soft_shadows"), Some("high"));
        assert_eq!(game("volumetrics_lighting_quality"), Some("medium"));
        let reread = VeloConfig::from_document(VeloDoc::parse(&config.document().to_toml()));
        assert_eq!(reread, config);
    }

    #[test]
    fn presets_match_the_shipped_launcher_presets() {
        use velo_settings_core::presets::{BUILTIN_PRESETS, detect_active_preset};
        for (
            name,
            builtin_id,
            console,
            upscaler,
            chosen_mode,
            fg,
            reflex,
            low_mem,
            ui_half,
            stream_budget,
            vram_limit,
        ) in [
            (
                "low-end",
                "low_spec_8gb",
                "series-s",
                "dlss",
                "quality",
                "2x",
                "on",
                "on",
                "default",
                3600,
                "85",
            ),
            (
                "low-spec",
                "low_spec_8gb",
                "series-s",
                "dlss",
                "quality",
                "2x",
                "on",
                "on",
                "default",
                3600,
                "85",
            ),
            (
                "series-s", "series_s", "series-s", "dlss", "balanced", "2x", "on", "auto",
                "default", 0, "off",
            ),
            (
                "series-x", "series_x", "series-x", "dlss", "quality", "2x", "boost", "auto",
                "default", 0, "off",
            ),
            (
                "ps5-pro", "ps5_pro", "series-x", "dlss-rr", "balanced", "2x", "boost", "auto",
                "default", 0, "off",
            ),
            (
                "high-end",
                "high_end_pc",
                "series-x",
                "dlss-rr",
                "balanced",
                "2x",
                "boost",
                "auto",
                "default",
                0,
                "off",
            ),
        ] {
            let mut config = VeloConfig::default();
            config.apply_profile(name).unwrap();
            assert_eq!(config.meta.console, console, "{name}");
            assert_eq!(config.graphics.upscaler, upscaler, "{name}");
            assert_eq!(config.graphics.upscaler_mode, chosen_mode, "{name}");
            assert_eq!(config.graphics.rr_mode, "default", "{name}");
            assert_eq!(config.graphics.frame_generator, "dlss", "{name}");
            assert_eq!(config.graphics.frame_generation, fg, "{name}");
            assert_eq!(config.graphics.reflex, reflex, "{name}");
            assert_eq!(config.graphics.low_memory, low_mem, "{name}");
            assert_eq!(config.graphics.ui_half, ui_half, "{name}");
            assert_eq!(config.graphics.stream_budget, stream_budget, "{name}");
            assert_eq!(config.graphics.card_budget, 0, "{name}");
            assert_eq!(config.graphics.vram_limit, vram_limit, "{name}");
            assert!(!config.graphics.tree_tessellation_enabled, "{name}");
            assert_eq!(
                detect_active_preset(&config.document(), &BUILTIN_PRESETS[..]),
                builtin_id,
                "{name}"
            );
        }

        // PS5 Pro -> High End PC parity: all 11 RT/lighting keys remain at >= PS5 Pro quality.
        let mut config = VeloConfig::default();
        config.apply_profile("ps5-pro").unwrap();
        config.apply_profile("high-end").unwrap();
        let doc = config.document();
        for (section, lookup_key, expected) in [
            ("raw_block", "lighting_quality", "ultra"),
            ("raw_block", "rt_directional_shadows", "low"),
            ("raw_block", "rt_lod_light_shadows", "true"),
            ("raw_block", "rt_dynamic_shadows", "true"),
            ("raw_block", "global_illumination_quality", "high"),
            ("graphics", "reflection_quality", "ultra"),
            ("raw_block", "mirror_quality", "ultra"),
            ("raw_block", "shadow_alpha_tinted_shadows", "true"),
            ("raw_block", "map_msaa", "true"),
            ("raw_block", "directional_screen_space_shadow_quality", "3"),
            ("raw_block", "decoration_resolution_shift", "0"),
        ] {
            assert_eq!(
                doc.get(section, lookup_key)
                    .and_then(velo_settings_core::toml::VeloValue::scalar_text)
                    .as_deref(),
                Some(expected),
                "High-End PC parity mismatch on [{section}] {lookup_key}"
            );
        }
    }

    #[test]
    fn switching_presets_leaves_nothing_behind_from_the_previous_preset() {
        use velo_settings_core::toml::VeloValue;
        for preset_name in PRESET_NAMES {
            for to in PRESET_NAMES {
                let mut velo_config = VeloConfig::default();
                velo_config.display.frame_rate = 120;
                velo_config.display.hdr_paper_white = 250;
                velo_config.graphics.card_budget = 512;
                let mut config = velo_config.clone();
                velo_config.apply_profile(to).unwrap();
                config.apply_profile(preset_name).unwrap();
                config.edit_document(|doc| {
                    doc.set("graphics", "lod_scale", "4");
                    doc.set("graphics", "view_distance", "1.5");
                    doc.set("graphics", "rt_ultra", "max");
                    doc.set("graphics", "rr_raw", VeloValue::Bool(true));
                    doc.set("raw_block", "grass_lod", "ultra");
                    doc.set("raw_block", "alpha_transmission", "ultra");
                });
                config.graphics.stream_budget = 4096;
                config.graphics.low_memory = "on".into();
                config.graphics.ui_half = "half".into();
                config.graphics.rr_mode = "quality".into();
                config.apply_profile(to).unwrap();
                assert_eq!(config, velo_config, "{preset_name} -> {to}");
                assert_eq!(config.display.frame_rate, 120, "{preset_name} -> {to}");
                assert_eq!(config.display.hdr_paper_white, 250, "{preset_name} -> {to}");
                assert_eq!(config.graphics.card_budget, 512, "{preset_name} -> {to}");
                let doc = config.document();
                assert!(
                    doc.get("graphics", "lod_scale").is_none(),
                    "{preset_name} -> {to}"
                );
                assert!(
                    doc.get("graphics", "view_distance").is_none(),
                    "{preset_name} -> {to}"
                );
                let beer_rr = matches!(to, "ps5-pro" | "high-end").then_some(VeloValue::Bool(true));
                assert_eq!(
                    doc.get("graphics", "rr_raw"),
                    beer_rr.as_ref(),
                    "{preset_name} -> {to}"
                );
                assert!(
                    doc.get("raw_block", "grass_lod").is_none(),
                    "{preset_name} -> {to}"
                );
            }
        }
    }

    #[test]
    fn vodka_controls_preset_and_addons() {
        let mut config = VeloConfig::default();
        config.apply_controls_preset("vodka");
        assert_eq!(config.controls.preset, "vodka");
        assert_eq!(config.controls.bindings["enter_vehicle"], "F");
        assert_eq!(config.controls.bindings["jump"], "E");
        assert_eq!(config.controls.bindings["crouch"], "SHIFT");
        assert_eq!(config.controls.bindings["reload"], "CTRL, BACKSPACE");
        assert_eq!(config.controls.bindings["sprint"], "SPACE");
        assert_eq!(config.controls.bindings["partial_trigger"], "ALT");
        assert_eq!(config.controls.bindings["right_stick_mouse"], "none");
        // Must never emit shadowing legacy uppercase aliases or bogus WalkRunSprint key.
        for bad in ["Y", "X", "HalfTrigger", "WalkRunSprint"] {
            assert!(
                !config.controls.bindings.contains_key(bad),
                "unexpected legacy key {bad}"
            );
        }

        // Classic preset matches mouse.rs CLASSIC_PRESET.
        config.apply_controls_preset("classic");
        assert_eq!(config.controls.preset, "classic");
        assert_eq!(config.controls.bindings["enter_vehicle"], "F, E");
        assert_eq!(config.controls.bindings["jump"], "MOUSE3, B");
        assert_eq!(config.controls.bindings["reload"], "CTRL");
        assert_eq!(config.controls.bindings["right_stick_mouse"], "ALT");
        assert!(!config.controls.bindings.contains_key("partial_trigger"));

        // Individual binding override persists cleanly across round-trip and switches preset to custom.
        config.apply_controls_preset("vodka");
        config.set_control_binding("reload", "R");
        assert_eq!(config.controls.preset, "custom");
        assert_eq!(config.controls.bindings["reload"], "R");
        assert_eq!(config.controls.bindings["enter_vehicle"], "F");
        let reparsed = VeloConfig::parse(&config.serialize()).unwrap();
        assert_eq!(reparsed.controls.preset, "custom");
        assert_eq!(reparsed.controls.bindings["reload"], "R");
        assert_eq!(reparsed.controls.bindings["enter_vehicle"], "F");

        // Re-applying "custom" preserves existing bindings without clobbering.
        let mut custom = reparsed.clone();
        custom.apply_controls_preset("custom");
        assert_eq!(custom.controls.bindings["reload"], "R");

        // Broken v0.7.0-hf2 Vodka stub (even with stray stale custom key) upgrades cleanly on parse.
        let legacy_vodka = VeloConfig::parse(
            "[controls]\npreset = \"vodka\"\n[controls.bindings]\nY = \"F\"\nX = \"E\"\nHalfTrigger = \"LeftAlt\"\nWalkRunSprint = \"LeftShift\"\nreload = \"T\"\n",
        )
        .unwrap();
        assert_eq!(legacy_vodka.controls.bindings_rev, CONTROLS_BINDINGS_REV);
        assert_eq!(legacy_vodka.controls.bindings["enter_vehicle"], "F");
        assert_eq!(legacy_vodka.controls.bindings["jump"], "E");
        assert_eq!(legacy_vodka.controls.bindings["partial_trigger"], "ALT");
        assert_eq!(legacy_vodka.controls.bindings["reload"], "CTRL, BACKSPACE");
        assert!(!legacy_vodka.controls.bindings.contains_key("WalkRunSprint"));

        // Pre-v0.7.1 default preset WITHOUT bindings_rev discards stale [controls.bindings]
        // (matching engine mouse.rs:7269-7294) instead of resurrecting them when rev=2 is saved.
        let legacy_default = VeloConfig::parse(
            "[controls]\npreset = \"default\"\n[controls.bindings]\njump = \"G\"\n",
        )
        .unwrap();
        assert_eq!(legacy_default.controls.preset, "default");
        assert_eq!(legacy_default.controls.bindings_rev, CONTROLS_BINDINGS_REV);
        assert!(legacy_default.controls.bindings.is_empty());

        // Clean v0.7.1 bindings_rev = 2 with preset = "default" preserves explicit overrides.
        let rev2_default = VeloConfig::parse(
            "[controls]\npreset = \"default\"\nbindings_rev = 2\n[controls.bindings]\njump = \"E\"\nreload = \"T\"\n",
        )
        .unwrap();
        assert_eq!(rev2_default.controls.bindings_rev, 2);
        assert_eq!(rev2_default.controls.bindings["jump"], "E");
        assert_eq!(rev2_default.controls.bindings["reload"], "T");

        // Pre-v0.7.1 preset = "custom" preserves user bindings while upgrading bindings_rev to 2.
        let legacy_custom = VeloConfig::parse(
            "[controls]\npreset = \"custom\"\n[controls.bindings]\njump = \"E\"\n",
        )
        .unwrap();
        assert_eq!(legacy_custom.controls.preset, "custom");
        assert_eq!(legacy_custom.controls.bindings_rev, CONTROLS_BINDINGS_REV);
        assert_eq!(legacy_custom.controls.bindings["jump"], "E");

        config.addons.ultimate_edition = true;
        config.addons.vice_city_pack = true;
        config.addons.extra_ids = vec!["9pn4llbr8rch".into(), "EXTRA123".into()];
        assert_eq!(
            config.owned_addon_ids(),
            vec!["9PN4LLBR8RCH", "9PLVSSH8849X", "EXTRA123"]
        );
    }

    #[test]
    fn override_edits_replace_every_spelling_the_file_used() {
        use velo_settings_core::toml::VeloDoc;
        let source = "[overrides]\nvelo_owned = \"9PN4LLBR8RCH\"\nVelo_Owned = \"NONE\"\nvelo_custom_flag = \"hello\"\nVELO_KEEP = \"1\"\n";
        let keys = |config: &VeloConfig| -> Vec<String> {
            VeloDoc::parse(&config.document().to_toml())
                .section("overrides")
                .map(|(lookup_key, _)| lookup_key.to_owned())
                .collect()
        };
        let reload = |config: &VeloConfig| {
            VeloConfig::from_document(VeloDoc::parse(&config.document().to_toml()))
        };
        let loaded = VeloConfig::from_document(VeloDoc::parse(source));
        assert_eq!(loaded.overrides["VELO_OWNED"], "9PN4LLBR8RCH");
        assert_eq!(
            keys(&loaded),
            ["VELO_KEEP", "Velo_Owned", "velo_custom_flag", "velo_owned"],
            "an untouched override keeps the spelling of its file"
        );

        let mut removed = loaded.clone();
        removed.overrides.remove("VELO_OWNED");
        assert_eq!(keys(&removed), ["VELO_KEEP", "velo_custom_flag"]);
        assert!(!reload(&removed).overrides.contains_key("VELO_OWNED"));

        let mut updated = loaded.clone();
        updated
            .overrides
            .insert("VELO_OWNED".into(), "9PLVSSH8849X".into());
        updated
            .overrides
            .insert("VELO_CUSTOM_FLAG".into(), "bye".into());
        assert_eq!(
            keys(&updated),
            ["VELO_CUSTOM_FLAG", "VELO_KEEP", "VELO_OWNED"]
        );
        let reloaded = reload(&updated);
        assert_eq!(reloaded.overrides["VELO_OWNED"], "9PLVSSH8849X");
        assert_eq!(reloaded.overrides["VELO_CUSTOM_FLAG"], "bye");
        assert_eq!(reloaded.overrides["VELO_KEEP"], "1");

        let disk = VeloConfig::from_document(VeloDoc::parse(
            &source.replace("\"hello\"", "\"changed elsewhere\""),
        ));
        let mut mine = removed.clone();
        mine.rebase_document(&loaded, &disk);
        assert_eq!(keys(&mine), ["VELO_KEEP", "velo_custom_flag"]);
        assert_eq!(mine.overrides["VELO_CUSTOM_FLAG"], "changed elsewhere");
        assert!(!mine.overrides.contains_key("VELO_OWNED"));

        let mut renamed = loaded.clone();
        renamed.overrides.remove("VELO_KEEP");
        renamed.overrides.insert("velo_keep".into(), "2".into());
        assert_eq!(
            reload(&renamed).overrides.get("VELO_KEEP"),
            Some(&"2".into())
        );
    }

    #[test]
    fn controller_polish_defaults_match_the_engine() {
        let config = VeloConfig::default();
        assert!(config.controls.ds_touchpad_map);
        assert!(!config.controls.first_person);
        assert_eq!(config.controls.pad_first_person, "off");
        assert!(config.ui.pad_chord);
        assert_eq!(config.controls.bindings_rev, CONTROLS_BINDINGS_REV);
        let contents = config.serialize();
        assert_eq!(contents.matches("bindings_rev = 2").count(), 1);
        let reparsed = VeloConfig::parse(&contents).unwrap();
        assert_eq!(reparsed.controls.bindings_rev, CONTROLS_BINDINGS_REV);
        assert!(
            !reparsed
                .extra_keys
                .get("controls")
                .is_some_and(|extra_key| extra_key.contains_key("bindings_rev")),
            "bindings_rev must not leak into extra_keys"
        );
        assert_eq!(reparsed.serialize().matches("bindings_rev = 2").count(), 1);
        let future = VeloConfig::parse("[controls]\nbindings_rev = 3\n").unwrap();
        assert_eq!(future.controls.bindings_rev, 3);
        assert!(future.serialize().contains("bindings_rev = 3"));
        for text_line in [
            "bindings_rev = 2",
            "ds_touchpad_map = true",
            "first_person = false",
            "pad_first_person = \"off\"",
            "pad_chord = true",
        ] {
            assert_eq!(
                contents
                    .lines()
                    .filter(|this_line| *this_line == text_line)
                    .count(),
                1,
                "{text_line}"
            );
        }
        assert!(!contents.contains("pad_chord = false"));
    }

    #[test]
    fn pad_chord_is_on_unless_a_file_turns_it_off() {
        for absent in ["", "[ui]\n", "[ui]\noverlay_style = \"full\"\n"] {
            assert!(
                VeloConfig::parse(absent).unwrap().ui.pad_chord,
                "{absent:?}"
            );
        }
        for off in [
            "[ui]\npad_chord = false\n",
            "[ui]\npad_chord = \"off\"\n",
            "[ui]\npad_chord = 0\n",
            "[ui]\noverlay_pad_chord = \"0\"\n",
            "[ui]\noverlay_pad_chord = 0\n",
            "[ui]\noverlay_pad_chord = \"off\"\n",
            "[ui]\noverlay_pad_chord = false\n",
        ] {
            let config = VeloConfig::parse(off).unwrap();
            assert!(!config.ui.pad_chord, "{off:?}");
            let output = config.serialize();
            assert_eq!(
                output
                    .lines()
                    .filter(|text_line| text_line.contains("pad_chord"))
                    .collect::<Vec<_>>(),
                ["pad_chord = false"],
                "{off:?}"
            );
            assert_eq!(VeloConfig::parse(&output).unwrap(), config, "{off:?}");
        }
        let unreadable = VeloConfig::parse("[ui]\noverlay_pad_chord = \"maybe\"\n").unwrap();
        assert!(unreadable.ui.pad_chord);
        assert!(!unreadable.serialize().contains("overlay_pad_chord"));
    }

    #[test]
    fn rc1_display_and_graphics_round_trip() -> Result<()> {
        let default = VeloConfig::parse("[display]\n[graphics]\n[controls]")?;
        assert_eq!(default.display.hdr_brightness, 1.0);
        assert_eq!(default.display.hdr_brightness_override(), None);
        assert!(!default.serialize().contains("hdr_brightness"));
        assert_eq!(default.graphics.sharpen_mode, "cas");
        assert_eq!(default.controls.pad_first_person, "off");

        for (input, expected) in [
            ("0.1", 0.25),
            ("1", 1.0),
            ("1.234567", 1.234567),
            ("9", 4.0),
        ] {
            let config = VeloConfig::parse(&format!(
                "[display]\nhdr_brightness = {input}\n[graphics]\nsharpen_mode = 'CAS'\n[controls]\npad_first_person = 'stick_clicks'"
            ))?;
            assert_eq!(config.display.hdr_brightness, expected);
            assert_eq!(config.display.hdr_brightness_override(), Some(expected));
            assert_eq!(config.graphics.sharpen_mode, "cas");
            assert_eq!(config.controls.pad_first_person, "stick_clicks");
            assert_eq!(VeloConfig::parse(&config.serialize())?, config);
        }

        let invalid = VeloConfig::parse(
            "[display]\nhdr_brightness = 'NaN'\n[graphics]\nsharpen_mode = 'unknown'\n[controls]\npad_first_person = ''",
        )?;
        assert_eq!(invalid, default);
        Ok(())
    }

    #[test]
    fn controller_polish_keys_round_trip_with_unknown_keys() {
        let raw_value = "[controls]\n\
prompts = \"steam\"\n\
ds_touchpad_map = false\n\
first_person = true\n\
pad_first_person = \"steam_grip\"\n\
future_pad_flag = 7\n\
[ui]\n\
pad_chord = true\n\
future_ui_flag = \"keep\"\n";
        let config = VeloConfig::parse(raw_value).unwrap();
        assert_eq!(config.controls.prompts, "steam");
        assert!(!config.controls.ds_touchpad_map);
        assert!(config.controls.first_person);
        assert_eq!(config.controls.pad_first_person, "steam_grip");
        assert!(config.ui.pad_chord);
        let output = config.serialize();
        for text_line in [
            "prompts = \"steam\"",
            "ds_touchpad_map = false",
            "first_person = true",
            "pad_first_person = \"steam_grip\"",
            "future_pad_flag = 7",
            "pad_chord = true",
            "future_ui_flag = \"keep\"",
        ] {
            assert_eq!(
                output
                    .lines()
                    .filter(|this_line| *this_line == text_line)
                    .count(),
                1,
                "{text_line}"
            );
        }
        assert_eq!(VeloConfig::parse(&output).unwrap(), config);
    }

    #[test]
    fn first_person_fov_defaults_to_the_games_own_and_keeps_only_60_to_120() {
        let config = VeloConfig::default();
        assert_eq!(config.controls.first_person_fov, 0);
        assert!(
            config
                .serialize()
                .lines()
                .any(|text_line| text_line == "first_person_fov = 0")
        );
        let read = |contents: &str| {
            VeloConfig::parse(&format!("[controls]\nfirst_person_fov = {contents}\n"))
                .unwrap()
                .controls
                .first_person_fov
        };
        for (raw_value, expected) in [
            ("60", 60),
            ("95", 95),
            ("120", 120),
            ("\"90\"", 90),
            ("0", 0),
            ("59", 0),
            ("121", 0),
            ("-1", 0),
            ("\"wide\"", 0),
            ("true", 0),
        ] {
            assert_eq!(read(raw_value), expected, "{raw_value}");
        }
        let mut config = VeloConfig::parse("[graphics.game]\nfirst_person_fov = 80\n").unwrap();
        assert!(!config.graphics.game.contains_key("first_person_fov"));
        assert_eq!(config.controls.first_person_fov, 0);
        config.controls.first_person_fov = 95;
        let output = config.serialize();
        assert!(
            output
                .lines()
                .any(|text_line| text_line == "first_person_fov = 95")
        );
        assert_eq!(VeloConfig::parse(&output).unwrap(), config);
    }

    #[test]
    fn prompt_aliases_fold_to_the_engine_choices() {
        for (raw_value, expected) in [
            ("Steam", "steam"),
            ("steamdeck", "steam"),
            ("sc", "steam"),
            ("PS5", "playstation"),
            ("keyboard", "keys"),
            ("", "auto"),
            ("xbox", "xbox"),
            ("future-pad", "future-pad"),
        ] {
            let config =
                VeloConfig::parse(&format!("[controls]\nprompts = \"{raw_value}\"\n")).unwrap();
            assert_eq!(config.controls.prompts, expected, "{raw_value}");
        }
    }

    #[test]
    fn legacy_pad_chord_and_game_first_person_move_to_their_canonical_keys() {
        let legacy = VeloConfig::parse(
            "[graphics.game]\nfirst_person = \"on\"\n[ui]\noverlay_pad_chord = \"1\"\n",
        )
        .unwrap();
        assert!(legacy.ui.pad_chord && legacy.controls.first_person);
        assert!(!legacy.graphics.game.contains_key("first_person"));
        let output = legacy.serialize();
        assert!(output.contains("\npad_chord = true\n") && !output.contains("overlay_pad_chord"));
        assert_eq!(VeloConfig::parse(&output).unwrap(), legacy);

        let canonical_wins = VeloConfig::parse(
            "[graphics.game]\nfirst_person = on\n[controls]\nfirst_person = false\n\
[ui]\noverlay_pad_chord = 1\npad_chord = false\n",
        )
        .unwrap();
        assert!(!canonical_wins.ui.pad_chord && !canonical_wins.controls.first_person);
        let either_order =
            VeloConfig::parse("[ui]\npad_chord = true\noverlay_pad_chord = 0\n").unwrap();
        assert!(either_order.ui.pad_chord);
    }

    #[test]
    fn low_spec_preset_applies_8gb_16gb_recipe_and_round_trips() -> Result<()> {
        assert_eq!(
            VeloConfig::canonical_profile_name("Low Spec (8 GB / 16 GB RAM)"),
            Some("low-spec")
        );
        let mut config = VeloConfig::default();
        config.apply_profile("low-spec")?;
        assert_eq!(config.meta.profile, "low_spec_8gb");
        assert_eq!(config.meta.console, "series-s");
        assert_eq!(config.graphics.stream_budget, 3600);
        assert_eq!(config.graphics.upscaler, "dlss");
        assert_eq!(config.graphics.upscaler_mode, "quality");
        assert_eq!(config.graphics.rr_rt_blend, "off");
        assert_eq!(config.graphics.low_memory, "on");
        assert_eq!(config.graphics.ui_half, "default");
        assert_eq!(config.graphics.vram_limit, "85");
        assert!(!config.graphics.tree_tessellation_enabled);
        let reparsed = VeloConfig::from_document(velo_settings_core::toml::VeloDoc::parse(
            &config.document().to_toml(),
        ));
        assert_eq!(reparsed, config);
        Ok(())
    }

    #[test]
    fn resolutions_16_10_and_ultra_quality_round_trip_without_downgrade() {
        for resource in ["1920x1200", "2560x1600"] {
            assert!(SUPPORTED_RESOLUTIONS.contains(&resource), "{resource}");
            let mut config = VeloConfig::default();
            config.set_resolution(resource);
            config.graphics.upscaler_mode = "ultra-quality".into();
            let parsed = VeloConfig::parse(&config.serialize()).unwrap();
            assert_eq!(parsed.display.resolution, resource);
            assert_eq!(parsed.graphics.upscaler_mode, "ultra-quality");
        }
        for alias in ["ultra-quality", "ultra_quality", "Ultra Quality"] {
            let parsed =
                VeloConfig::parse(&format!("[graphics]\nupscaler_mode = \"{alias}\"\n")).unwrap();
            assert_eq!(parsed.graphics.upscaler_mode, "ultra-quality", "{alias}");
        }
        for legacy in [
            "default", "auto", "off", "0", "on", "1", "true", "strip", "raw", "0.5",
        ] {
            let parsed =
                VeloConfig::parse(&format!("[graphics]\nrr_rt_blend = \"{legacy}\"\n")).unwrap();
            assert_eq!(parsed.graphics.rr_rt_blend, "off", "{legacy}");
            assert!(
                parsed.serialize().contains("rr_rt_blend = \"off\""),
                "{legacy}"
            );
        }
    }

    #[test]
    fn saved_half_resolution_ui_loads_as_default_and_off_stays_off() {
        for (stored, expected) in [
            ("half", "default"),
            ("Half", "default"),
            ("on", "default"),
            ("1", "default"),
            ("default", "default"),
            ("off", "off"),
            ("0", "off"),
        ] {
            let parsed =
                VeloConfig::parse(&format!("[graphics]\nui_half = \"{stored}\"\n")).unwrap();
            assert_eq!(parsed.graphics.ui_half, expected, "{stored}");
        }
        let half =
            velo_settings_core::registry::setting(velo_settings_core::registry::SettingId::UiHalf);
        assert!(!half.accepts("half"));
        assert!(half.accepts("default") && half.accepts("off"));
    }

    #[test]
    fn rr_rt_blend_defaults_off_and_overrides_include_commented_guide() {
        let mut config = VeloConfig::default();
        assert_eq!(config.graphics.rr_rt_blend, "off");
        let output = config.serialize();
        assert!(output.contains("rr_rt_blend = \"off\""));
        assert!(output.contains(
            "# RR FLICKER: texture bias defaults to the NVIDIA DLSS curve (auto). Uncomment for the softer Nyquist curve:\n# VELO_TEXTURE_BIAS = \"nyquist\"\n"
        ));
        assert!(!output.contains("# VELO_TEXTURE_BIAS = \"nvidia\""));
        assert!(output.contains("# VELO_DLSS_RR_PRESET = \"d\""));
        assert!(output.contains("# VELO_PREWARM_TIER = \"fast\""));
        assert_eq!(VeloConfig::parse(&output).unwrap(), config);

        for preset in PRESET_NAMES {
            config.graphics.rr_rt_blend = "on".into();
            config.apply_profile(preset).unwrap();
            assert_eq!(config.graphics.rr_rt_blend, "off", "{preset}");
        }

        config
            .overrides
            .insert("VELO_TEXTURE_BIAS".into(), "nvidia".into());
        let with_bias = config.serialize();
        assert!(with_bias.contains("VELO_TEXTURE_BIAS = \"nvidia\"\n"));
        assert!(!with_bias.contains("# VELO_TEXTURE_BIAS"));
        assert!(with_bias.contains("# VELO_DLSS_RR_PRESET = \"d\""));
        let parsed_with_bias = VeloConfig::parse(&with_bias).unwrap();
        assert_eq!(parsed_with_bias.overrides, config.overrides);
        assert_eq!(parsed_with_bias.graphics.rr_rt_blend, "off");
        let reloaded = VeloConfig::from_document(velo_settings_core::toml::VeloDoc::parse(
            &config.document().to_toml(),
        ));
        assert_eq!(reloaded.document(), config.document());
    }

    #[test]
    fn mods_section_defaults_omission_and_round_trip() -> Result<()> {
        let definition = VeloConfig::default();
        assert!(!definition.mods.clean_launch);
        assert!(definition.mods.vise_auto_disable_mnk);
        assert!(definition.mods.auto_backup_saves);
        assert!(definition.mods.vise_release_url.is_empty());
        assert_eq!(definition.mods.last_vise_check_epoch, 0);
        let default_toml = definition.serialize();
        assert!(!default_toml.contains("[mods]"));
        assert_eq!(VeloConfig::parse(&default_toml)?, definition);

        let mut custom = definition.clone();
        custom.mods.clean_launch = true;
        custom.mods.vise_auto_disable_mnk = false;
        custom.mods.auto_backup_saves = false;
        custom.mods.vise_release_url = "https://example.test/vise/latest".into();
        custom.mods.last_vise_check_epoch = 1_766_000_000;
        let toml = custom.serialize();
        assert!(toml.contains("[mods]"));
        assert!(toml.contains("clean_launch = true"));
        assert!(toml.contains("vise_auto_disable_mnk = false"));
        assert!(toml.contains("auto_backup_saves = false"));
        assert!(toml.contains("last_vise_check_epoch = 1766000000"));
        assert_eq!(VeloConfig::parse(&toml)?, custom);

        let with_unknown = VeloConfig::parse(
            r#"[mods]
clean_launch = on
future_mod_flag = "keep"
"#,
        )?;
        assert!(with_unknown.mods.clean_launch);
        assert!(with_unknown.mods.vise_auto_disable_mnk);
        assert!(with_unknown.mods.auto_backup_saves);
        let rt = with_unknown.serialize();
        assert!(rt.contains(r#"future_mod_flag = "keep""#));
        assert_eq!(VeloConfig::parse(&rt)?, with_unknown);
        Ok(())
    }

    #[test]
    fn achievements_section_defaults_omission_and_round_trip() -> Result<()> {
        let definition = VeloConfig::default();
        assert!(definition.achievements.enabled);
        assert_eq!(definition.achievements.toasts, "auto");
        assert!(definition.achievements.sound);
        assert_eq!(definition.achievements.volume, 50);
        assert_eq!(definition.achievements.position, "top_center");
        assert!(definition.achievements.hide_secrets);
        assert!(!definition.achievements.progress_toasts);

        let default_toml = definition.serialize();
        assert!(!default_toml.contains("[achievements]"));
        assert_eq!(VeloConfig::parse(&default_toml)?, definition);

        let mut custom = definition.clone();
        custom.achievements.enabled = false;
        custom.achievements.toasts = "on".into();
        custom.achievements.sound = false;
        custom.achievements.volume = 85;
        custom.achievements.position = "bottom_right".into();
        custom.achievements.hide_secrets = false;
        custom.achievements.progress_toasts = true;
        let toml = custom.serialize();
        assert!(toml.contains("[achievements]"));
        assert!(toml.contains("enabled = false"));
        assert!(toml.contains(r#"toasts = "on""#));
        assert!(toml.contains("sound = false"));
        assert!(toml.contains("volume = 85"));
        assert!(toml.contains(r#"position = "bottom_right""#));
        assert!(toml.contains("hide_secrets = false"));
        assert!(toml.contains("progress_toasts = true"));
        assert_eq!(VeloConfig::parse(&toml)?, custom);

        let normalized = VeloConfig::parse(
            r#"[achievements]
enabled = 1
toasts = "OFF"
sound = off
volume = 140
position = "bottom-center"
hide_secrets = 0
progress_toasts = on
future_ach_flag = "keep"
"#,
        )?;
        assert!(normalized.achievements.enabled);
        assert_eq!(normalized.achievements.toasts, "off");
        assert!(!normalized.achievements.sound);
        assert_eq!(normalized.achievements.volume, 100);
        assert_eq!(normalized.achievements.position, "bottom_center");
        assert!(!normalized.achievements.hide_secrets);
        assert!(normalized.achievements.progress_toasts);
        let rt = normalized.serialize();
        assert!(rt.contains(r#"future_ach_flag = "keep""#));
        assert_eq!(VeloConfig::parse(&rt)?, normalized);

        // Unified toast alias parity with engine (`auto` | `on`/`always`/`yes`/`force`/`true`/`1` | `off`/`never`/`no`/`false`/`0`).
        for (raw_value, expected) in [
            ("auto", "auto"),
            ("AUTO", "auto"),
            ("on", "on"),
            ("always", "on"),
            ("ALWAYS", "on"),
            ("yes", "on"),
            ("force", "on"),
            ("true", "on"),
            ("1", "on"),
            ("off", "off"),
            ("never", "off"),
            ("NEVER", "off"),
            ("no", "off"),
            ("false", "off"),
            ("0", "off"),
        ] {
            let parsed = VeloConfig::parse(&format!("[achievements]\ntoasts = \"{raw_value}\"\n"))?;
            assert_eq!(parsed.achievements.toasts, expected, "alias {raw_value}");
        }
        Ok(())
    }

    #[test]
    fn retired_skodar_frame_generator_migrates_to_dlss_on_parse() -> Result<()> {
        let config = VeloConfig::parse("[graphics]\nframe_generator = \"skodar\"\n")?;
        assert_eq!(config.graphics.frame_generator, "dlss");
        let upper = VeloConfig::parse("[graphics]\nframe_generator = \"Skodar\"\n")?;
        assert_eq!(upper.graphics.frame_generator, "dlss");
        Ok(())
    }

    #[test]
    fn updates_section_defaults_omission_sync_and_round_trip() -> Result<()> {
        let definition = VeloConfig::default();
        assert!(definition.updates.check_on_startup);
        assert!(definition.ui.check_updates);
        assert_eq!(definition.updates.channel, "auto");
        assert!(definition.updates.skipped_version.is_empty());

        let default_toml = definition.serialize();
        assert!(!default_toml.contains("[updates]"));
        assert_eq!(VeloConfig::parse(&default_toml)?, definition);

        let mut custom = definition.clone();
        custom.ui.check_updates = false;
        custom.updates.check_on_startup = false;
        custom.updates.channel = "experimental".into();
        custom.updates.skipped_version = "v0.7.1".into();
        let toml = custom.serialize();
        assert!(toml.contains("[updates]"));
        assert!(toml.contains("check_on_startup = false"));
        assert!(toml.contains(r#"channel = "experimental""#));
        assert!(toml.contains(r#"skipped_version = "v0.7.1""#));
        assert_eq!(VeloConfig::parse(&toml)?, custom);

        let legacy_off = VeloConfig::parse("[ui]\ncheck_updates = false\n")?;
        assert!(!legacy_off.ui.check_updates);
        assert!(!legacy_off.updates.check_on_startup);

        let updates_only = VeloConfig::parse(
            "[updates]\ncheck_on_startup = false\nchannel = \"preview\"\nskipped_version = \" v0.7.2 \"\nfuture_flag = true\n",
        )?;
        assert!(!updates_only.updates.check_on_startup);
        assert!(!updates_only.ui.check_updates);
        assert_eq!(updates_only.updates.channel, "experimental");
        assert_eq!(updates_only.updates.skipped_version, "v0.7.2");
        let rt = updates_only.serialize();
        assert!(rt.contains("future_flag = true"));
        assert_eq!(VeloConfig::parse(&rt)?, updates_only);
        Ok(())
    }

    #[test]
    fn hdr_defaults_match_engine_vanilla_edid_peak_and_203_paper_white() -> Result<()> {
        let definition = VeloConfig::default();
        assert_eq!(definition.display.hdr_tonemap, "vanilla");
        assert_eq!(definition.display.hdr_peak_nits, 0);
        assert_eq!(definition.display.hdr_paper_white, 203);

        let serialized = definition.serialize();
        assert!(serialized.contains(r#"hdr_tonemap = "vanilla""#));
        assert!(serialized.contains("hdr_peak_nits = 0"));
        assert!(serialized.contains("hdr_paper_white = 203"));

        let parsed = VeloConfig::parse(&serialized)?;
        assert_eq!(parsed.display.hdr_tonemap, "vanilla");
        assert_eq!(parsed.display.hdr_peak_nits, 0);
        assert_eq!(parsed.display.hdr_paper_white, 203);
        assert_eq!(parsed, definition);
        Ok(())
    }

    #[test]
    fn perf_overlay_aliases_and_panel_corner_normalize_on_parse() {
        for (raw_value, expected) in [
            ("off", "off"),
            ("0", "off"),
            (" OFF ", "off"),
            ("mini", "mini"),
            ("small", "mini"),
            ("compact", "mini"),
            (" Compact ", "mini"),
            ("medium", "medium"),
            ("expanded", "medium"),
            ("detail", "medium"),
            ("detailed", "medium"),
            ("full", "medium"),
            ("1", "medium"),
            (" DETAILED ", "medium"),
        ] {
            let parsed =
                VeloConfig::parse(&format!("[ui]\nperf_overlay = \"{raw_value}\"\n")).unwrap();
            assert_eq!(parsed.ui.perf_overlay, expected, "{raw_value:?}");
        }
        for (raw_value, expected) in [
            ("top-left", "top-left"),
            ("left", "top-left"),
            ("TOP-RIGHT", "top-right"),
            ("right", "top-right"),
            ("bottom-left", "bottom-left"),
            ("bottom-right", "bottom-right"),
        ] {
            let parsed =
                VeloConfig::parse(&format!("[ui]\npanel_corner = \"{raw_value}\"\n")).unwrap();
            assert_eq!(parsed.ui.panel_corner, expected, "{raw_value:?}");
        }
    }

    #[test]
    fn sync_interval_overlay_schema_hdr_and_dualsense_gain_round_trip() {
        let definition = VeloConfig::default();
        assert_eq!(definition.display.sync_interval, 0);
        assert_eq!(definition.ui.perf_overlay_style, "modern");
        assert_eq!(definition.ui.panel_corner, "top-right");
        assert!(definition.ui.shader_toast);

        // User-edited [graphics.game] sync_interval = "2" is adopted into [display] and preserved across presets.
        let mut parsed = VeloConfig::parse(
            "[graphics.game]\nsync_interval = \"2\"\n[display]\nhdr_tonemap = \"renodx\"\nhdr_paper_white = 203\n[controls]\nds_speaker = false\nds_speaker_gain = 12\n[ui]\nperf_overlay_style = \"v0.6.3\"\npanel_corner = \"top-center\"\nshader_toast = false\n",
        )
        .unwrap();
        assert_eq!(parsed.display.sync_interval, 2);
        assert!(!parsed.graphics.game.contains_key("sync_interval"));
        assert_eq!(parsed.display.hdr_tonemap, "renodx");
        assert_eq!(parsed.display.hdr_paper_white, 203);
        assert!(!parsed.controls.ds_speaker);
        assert_eq!(parsed.controls.ds_speaker_gain, 12);
        assert_eq!(parsed.ui.perf_overlay_style, "classic");
        assert_eq!(parsed.ui.panel_corner, "top-center");
        assert!(!parsed.ui.shader_toast);

        // Switching presets must NOT wipe [display] sync_interval.
        parsed.apply_profile("high-end").unwrap();
        assert_eq!(parsed.display.sync_interval, 2);

        let serialized = parsed.serialize();
        assert!(serialized.contains("sync_interval = 2"));
        assert!(serialized.contains(r#"perf_overlay_style = "classic""#));
        assert!(serialized.contains(r#"panel_corner = "top-center""#));
        assert!(serialized.contains("shader_toast = false"));
        let again = VeloConfig::from_document(velo_settings_core::toml::VeloDoc::parse(
            &parsed.document().to_toml(),
        ));
        assert_eq!(again, parsed);
        let legacy_again = VeloConfig::parse(&serialized).unwrap();
        assert_eq!(legacy_again.display, parsed.display);
        assert_eq!(legacy_again.ui, parsed.ui);
    }
}
