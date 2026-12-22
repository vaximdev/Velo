//! Shareable external preset import (`.ini` community presets & `.toml`) and `.toml` export.
//!
//! Preserves 1:1 graphics, console, and display tuning settings while strictly protecting
//! user-local paths (`game_dir`, `cache_dir`), add-on ownership, controls, mods, and security
//! settings (`[launcher] allow_custom_binary`, path overrides).

use crate::velo_config::{
    CANONICAL_GAME_KEYS, RR_RT_BLEND_RETIRED, TomlValue, VeloConfig, normalize_ui_half,
    normalize_upscaler_mode,
};
use anyhow::{Result, bail};
use std::path::Path;
use velo_settings_core::toml::VeloDoc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetImportReport {
    pub format: &'static str,
    pub applied_keys: usize,
    pub skipped_keys: usize,
}

/// Export the current graphics, console, and portable display settings to a clean shareable `.toml`
/// preset (omitting local machine paths, monitor indices, add-on ownership, and launcher flags).
pub fn export_preset_toml(config: &VeloConfig) -> String {
    export_preset_document(&config.document(), "Shared preset")
}

/// Materialize inherited registry defaults so even a fresh config exports an
/// applicable template. The shared codec owns the portable allowlist.
pub fn export_preset_document(document: &VeloDoc, name: &str) -> String {
    use velo_settings_core::registry::{REGISTRY, SettingId, Surface};
    let mut document = document.clone();
    for definition in REGISTRY {
        if definition.surface == Surface::Both
            && definition.id != SettingId::GraphicsPreset
            && document.get(definition.section, definition.key).is_none()
        {
            document.set(definition.section, definition.key, definition.default);
        }
    }
    velo_settings_core::presets::export_preset(&document, name)
}

fn looks_like_toml(contents: &str, filename_hint: Option<&str>) -> bool {
    if filename_hint
        .and_then(|this_filename_hint| {
            Path::new(this_filename_hint)
                .extension()
                .and_then(|value| value.to_str())
        })
        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
    {
        return true;
    }
    for raw_value in contents.trim_start_matches('\u{feff}').lines() {
        let text_line = raw_value.trim();
        if text_line.is_empty() || text_line.starts_with('#') || text_line.starts_with(';') {
            continue;
        }
        if text_line.starts_with('[') && text_line.ends_with(']') {
            let sec = text_line[1..text_line.len() - 1]
                .trim()
                .to_ascii_lowercase();
            if matches!(
                sec.as_str(),
                "meta" | "display" | "graphics" | "graphics.game" | "overrides"
            ) {
                return true;
            }
        }
        if text_line.starts_with("launcher.") || text_line.starts_with("game.") {
            return false;
        }
    }
    false
}

fn parse_ini_bool(contents: &str) -> Option<bool> {
    match contents.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn parse_nr_pct(contents: &str) -> Option<u32> {
    let trimmed = contents.trim().trim_end_matches('%');
    let parse_result = trimmed.parse::<f32>().ok()?;
    if !(0.0..=100.0).contains(&parse_result) {
        return None;
    }
    if parse_result <= 1.0 && contents.contains('.') && !contents.ends_with('%') {
        Some((parse_result * 100.0).round() as u32)
    } else {
        Some(parse_result.round() as u32)
    }
}

/// Import a community `.ini` preset (such as `PS5_PRO_PRESET_UPDATED.ini`) or a shareable `.toml`
/// preset into `target`, preserving personal paths, add-ons, controls, mods, and security settings.
pub fn import_preset_str(
    target: &mut VeloConfig,
    contents: &str,
    filename_hint: Option<&str>,
) -> Result<PresetImportReport> {
    let clean_text = contents.trim_start_matches('\u{feff}');
    if looks_like_toml(clean_text, filename_hint) {
        return import_toml_preset(target, clean_text);
    }
    import_ini_preset(target, clean_text)
}

fn import_toml_preset(target: &mut VeloConfig, contents: &str) -> Result<PresetImportReport> {
    use velo_settings_core::{
        presets,
        registry::{RAW_BLOCK_REGISTRY, REGISTRY},
    };
    let imported = presets::import_preset(contents)?;
    let document = &imported.preset.settings;
    let applied_keys = REGISTRY
        .iter()
        .filter(|definition| document.get(definition.section, definition.key).is_some())
        .count()
        + RAW_BLOCK_REGISTRY
            .iter()
            .filter(|definition| document.get("raw_block", definition.key).is_some())
            .count();
    target.edit_document(|document| presets::apply_preset(document, &imported.preset));
    Ok(PresetImportReport {
        format: "toml",
        applied_keys,
        skipped_keys: imported.stripped_keys.len(),
    })
}

fn import_ini_preset(target: &mut VeloConfig, contents: &str) -> Result<PresetImportReport> {
    let mut following = target.clone();
    let mut applied = 0usize;
    let mut skipped = 0usize;
    let mut cleared_game = false;

    for raw_value in contents.lines() {
        let text_line = raw_value.trim();
        if text_line.is_empty()
            || text_line.starts_with(';')
            || text_line.starts_with('#')
            || text_line.starts_with('[')
        {
            continue;
        }
        let Some((k_raw, v_raw)) = text_line.split_once('=') else {
            continue;
        };
        let lookup_key = k_raw.trim();
        let value = v_raw.trim().trim_matches('"');
        if lookup_key.is_empty() {
            continue;
        }

        if lookup_key.starts_with("bindings.") || lookup_key.starts_with("Bindings.") {
            skipped += 1;
            continue;
        }
        if lookup_key.eq_ignore_ascii_case("game.*") {
            if value.eq_ignore_ascii_case("default") {
                following.graphics.game.clear();
                cleared_game = true;
            }
            continue;
        }
        if lookup_key.eq_ignore_ascii_case("launcher.*") {
            continue;
        }

        if let Some(lkey) = lookup_key
            .strip_prefix("launcher.")
            .or_else(|| lookup_key.strip_prefix("Launcher."))
        {
            let ascii_lowercase = lkey.trim().to_ascii_lowercase();
            let lv = value.to_ascii_lowercase();
            if lv.is_empty() || lv == "default" {
                continue;
            }
            match ascii_lowercase.as_str() {
                "_console" | "console" => {
                    following.meta.console = if matches!(lv.as_str(), "s" | "series-s" | "xss") {
                        "series-s".into()
                    } else {
                        "series-x".into()
                    };
                    applied += 1;
                }
                "movies" => {
                    following.graphics.movies = lv;
                    applied += 1;
                }
                "depth_of_field" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.graphics.depth_of_field = ini_bool;
                        applied += 1;
                    }
                }
                "vignette" | "dark_edges" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.graphics.vignette = ini_bool;
                        applied += 1;
                    }
                }
                "aim_vignette" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following
                            .extra_keys
                            .entry("graphics".into())
                            .or_default()
                            .insert("aim_vignette".into(), TomlValue::Bool(ini_bool));
                        applied += 1;
                    }
                }
                "heatwave" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.graphics.heatwave = ini_bool;
                        applied += 1;
                    }
                }
                "rt_ultra" => {
                    following.graphics.rt_ultra = lv;
                    applied += 1;
                }
                "rt_gi_ultra" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.graphics.rt_gi_ultra = ini_bool;
                        applied += 1;
                    }
                }
                "rr_rt_blend" => {
                    following.graphics.rr_rt_blend = RR_RT_BLEND_RETIRED.into();
                    applied += 1;
                }
                "ui_half" => {
                    following.graphics.ui_half = normalize_ui_half(&lv);
                    applied += 1;
                }
                "weather_fix" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.graphics.weather_fix = ini_bool;
                        applied += 1;
                    }
                }
                "rain_fix" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.graphics.rain_fix = ini_bool;
                        applied += 1;
                    }
                }
                "hair_tile_shadows" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.graphics.hair_tile_shadows = ini_bool;
                        applied += 1;
                    }
                }
                "aniso_16" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.graphics.aniso_16 = ini_bool;
                        applied += 1;
                    }
                }
                "view_distance" => {
                    following.graphics.view_distance = value.into();
                    applied += 1;
                }
                "resolution" => {
                    following.set_resolution(&lv);
                    applied += 1;
                }
                "vsync" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.display.vsync = ini_bool;
                        applied += 1;
                    }
                }
                "no_tearing" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.display.no_tearing = ini_bool;
                        applied += 1;
                    }
                }
                "background_fps" => {
                    if let Ok(n) = lv.parse::<u32>() {
                        following.display.background_fps = n;
                        applied += 1;
                    }
                }
                "hdr" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.display.hdr = ini_bool;
                        applied += 1;
                    }
                }
                "hdr_auto" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.display.hdr_auto = ini_bool;
                        applied += 1;
                    }
                }
                "hdr_paper_white" => {
                    if let Ok(n) = lv.parse::<u32>() {
                        following.display.hdr_paper_white = n.clamp(80, 500);
                        applied += 1;
                    }
                }
                "hdr_tonemap" => {
                    following.display.hdr_tonemap =
                        if lv == "game" { "vanilla".into() } else { lv };
                    applied += 1;
                }
                "hdr_max_nits" | "hdr_peak_nits" => {
                    if lv == "display" || lv == "auto" {
                        following.display.hdr_peak_nits = 0;
                        applied += 1;
                    } else if let Ok(n) = lv.parse::<u32>() {
                        following.display.hdr_peak_nits = n;
                        applied += 1;
                    }
                }
                "low_memory" => {
                    following.graphics.low_memory = lv;
                    applied += 1;
                }
                "stream_budget" => {
                    if lv == "title" || lv == "auto" {
                        following.graphics.stream_budget = 0;
                        applied += 1;
                    } else if let Ok(n) = lv.parse::<u32>() {
                        following.graphics.stream_budget = n;
                        applied += 1;
                    }
                }
                "card_budget" => {
                    if lv == "auto" {
                        following.graphics.card_budget = 0;
                        applied += 1;
                    } else if let Ok(n) = lv.parse::<u32>() {
                        following.graphics.card_budget = n;
                        applied += 1;
                    }
                }
                "dlss_preset" => {
                    following.graphics.dlss_preset = lv;
                    applied += 1;
                }
                "streamline" => {
                    following.graphics.streamline = lv;
                    applied += 1;
                }
                "frame_warp" => {
                    following.graphics.frame_warp = lv;
                    applied += 1;
                }
                "mfg_unlocker" => {
                    following.graphics.mfg_unlocker = lv;
                    applied += 1;
                }
                "xess_fg" => {
                    following.graphics.xess_fg = lv;
                    applied += 1;
                }
                "shader_replace" => {
                    following.graphics.shader_replace = lv;
                    applied += 1;
                }
                "dlss_nr" => {
                    if let Some(ini_bool) = parse_ini_bool(&lv) {
                        following.graphics.dlss_nr = ini_bool;
                        applied += 1;
                    }
                }
                "dlss_nr_build" => {
                    following.graphics.dlss_nr_build = lv;
                    applied += 1;
                }
                "dlss_nr_intensity" => {
                    if let Some(nr_pct) = parse_nr_pct(&lv) {
                        following.graphics.dlss_nr_intensity = nr_pct;
                        applied += 1;
                    }
                }
                "dlss_nr_structure" => {
                    if let Some(nr_pct) = parse_nr_pct(&lv) {
                        following.graphics.dlss_nr_structure = nr_pct;
                        applied += 1;
                    }
                }
                "dlss_nr_tone" => {
                    if let Some(nr_pct) = parse_nr_pct(&lv) {
                        following.graphics.dlss_nr_tone = nr_pct;
                        applied += 1;
                    }
                }
                "dlss_nr_skin" => {
                    if let Some(nr_pct) = parse_nr_pct(&lv) {
                        following.graphics.dlss_nr_skin = nr_pct;
                        applied += 1;
                    }
                }
                _ => {
                    skipped += 1;
                }
            }
            continue;
        }

        let gk = lookup_key.to_ascii_lowercase();
        let ascii_lowercase = value.to_ascii_lowercase();
        if ascii_lowercase.is_empty() || ascii_lowercase == "default" {
            continue;
        }
        if matches!(gk.as_str(), "desired_fps" | "precompile" | "first_person") {
            skipped += 1;
            continue;
        }
        match gk.as_str() {
            "upscaler" => {
                following.graphics.upscaler = ascii_lowercase;
                applied += 1;
            }
            "upscaler_mode" => {
                following.graphics.upscaler_mode = normalize_upscaler_mode(&ascii_lowercase);
                applied += 1;
            }
            "rr_mode" => {
                following.graphics.rr_mode = ascii_lowercase;
                applied += 1;
            }
            "frame_generator" => {
                following.graphics.frame_generator = if ascii_lowercase == "skodar" {
                    "dlss".into()
                } else {
                    ascii_lowercase
                };
                applied += 1;
            }
            "frame_generation" => {
                following.graphics.frame_generation = ascii_lowercase;
                applied += 1;
            }
            "reflex" => {
                following.graphics.reflex = ascii_lowercase;
                applied += 1;
            }
            "frame_rate" => {
                if let Ok(n) = ascii_lowercase.parse::<u32>() {
                    following.display.frame_rate = n;
                    applied += 1;
                }
            }
            "vram_limit" => {
                following.graphics.vram_limit = ascii_lowercase;
                applied += 1;
            }
            "depth_of_field" => {
                if let Some(ini_bool) = parse_ini_bool(&ascii_lowercase) {
                    following.graphics.depth_of_field = ini_bool;
                    applied += 1;
                }
            }
            "tree_tessellation_enabled" => {
                if let Some(ini_bool) = parse_ini_bool(&ascii_lowercase) {
                    following.graphics.tree_tessellation_enabled = ini_bool;
                    applied += 1;
                }
            }
            "hdr_peak_nits" => {
                if let Ok(n) = ascii_lowercase.parse::<u32>() {
                    following.display.hdr_peak_nits = n;
                    applied += 1;
                }
            }
            "sync_interval" => {
                if let Ok(n) = ascii_lowercase.parse::<u32>() {
                    following.display.sync_interval = n.min(4);
                    applied += 1;
                }
            }
            "resolution" => {
                following.set_resolution(&ascii_lowercase);
                applied += 1;
            }
            "borderless" => {
                if let Some(ini_bool) = parse_ini_bool(&ascii_lowercase) {
                    following.display.window_mode =
                        if ini_bool { "borderless" } else { "windowed" }.into();
                    applied += 1;
                }
            }
            another if !CANONICAL_GAME_KEYS.contains(&another) => {
                following.graphics.game.insert(another.into(), value.into());
                applied += 1;
            }
            _ => {
                skipped += 1;
            }
        }
    }

    if applied == 0 && !cleared_game {
        bail!("No recognized preset settings found in file");
    }
    following.meta.profile = "custom".into();
    following.dedup_canonical_game_keys();
    *target = following;
    Ok(PresetImportReport {
        format: "ini",
        applied_keys: applied,
        skipped_keys: skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_community_ini_preset_preserves_1_to_1_graphics_and_personal_fields() -> Result<()> {
        let mut config = VeloConfig::default();
        config.meta.game_dir = r"D:\Games\MyTitle".into();
        config.meta.cache_dir = r"E:\Cache\v07".into();
        config.meta.setup_done = true;
        config.addons.ultimate_edition = true;
        config.controls.preset = "vodka".into();
        config.launcher.allow_custom_binary = false;

        let ps5_pro_ini = r#"
; velo preset 'PS5_PRO_PRESET_UPDATED.ini'
launcher.* = default
launcher._console = x
launcher.movies = off
launcher.vignette = off
launcher.depth_of_field = off
launcher.rr_rt_blend = auto
launcher.weather_fix = on
launcher.hair_tile_shadows = on
launcher.aniso_16 = on
launcher.hdr_paper_white = 150
launcher.hdr_tonemap = game
launcher.owned_addons = 9PN4LLBR8RCH,9PLVSSH8849X
game.* = default
upscaler = dlss-rr
upscaler_mode = quality
frame_generator = dlss
rr_mode = quality
reflex = boost
frame_rate = 60
motion_blur = off
bvh_quality = ultra
directional_shadow_quality = low
local_shadow_quality = low
shadow_soft_shadows = high
tree_tessellation_enabled = on
global_illumination_quality = high
vehicle_max_texture_quality = ultra
desired_fps = 60
bindings.X = F
"#;

        let rep = import_preset_str(&mut config, ps5_pro_ini, Some("PS5_PRO_PRESET_UPDATED.ini"))?;
        assert_eq!(rep.format, "ini");
        assert!(rep.applied_keys >= 20);
        assert_eq!(config.meta.profile, "custom");
        assert_eq!(config.meta.console, "series-x");
        assert_eq!(config.meta.game_dir, r"D:\Games\MyTitle");
        assert_eq!(config.meta.cache_dir, r"E:\Cache\v07");
        assert!(config.meta.setup_done);
        assert!(config.addons.ultimate_edition);
        assert!(!config.addons.vice_city_pack);
        assert_eq!(config.controls.preset, "vodka");
        assert_eq!(config.graphics.upscaler, "dlss-rr");
        assert_eq!(config.graphics.upscaler_mode, "quality");
        assert_eq!(config.graphics.rr_mode, "quality");
        assert_eq!(config.graphics.rr_rt_blend, "off");
        assert_eq!(config.graphics.reflex, "boost");
        assert_eq!(config.display.frame_rate, 60);
        assert_eq!(config.display.hdr_paper_white, 150);
        assert_eq!(config.display.hdr_tonemap, "vanilla");
        assert!(config.graphics.tree_tessellation_enabled);
        assert!(!config.graphics.vignette);
        assert_eq!(config.graphics.game["bvh_quality"], "ultra");
        assert_eq!(config.graphics.game["directional_shadow_quality"], "low");
        assert_eq!(config.graphics.game["shadow_soft_shadows"], "high");
        assert_eq!(config.graphics.game["motion_blur"], "off");
        assert!(!config.graphics.game.contains_key("desired_fps"));
        Ok(())
    }

    #[test]
    fn export_and_reimport_toml_preset_is_shareable_and_strips_personal_paths() -> Result<()> {
        let mut source = VeloConfig::default();
        source.meta.game_dir = r"C:\Users\Secret\Game".into();
        source.meta.cache_dir = r"D:\Private\Cache".into();
        source.display.monitor = "2".into();
        source.display.frame_rate = 40;
        source.display.vsync = true;
        source.graphics.upscaler = "dlss".into();
        source.graphics.upscaler_mode = "ultra-quality".into();
        source.graphics.stream_budget = 3600;
        source
            .graphics
            .game
            .insert("bvh_quality".into(), "ultra".into());
        source
            .overrides
            .insert("VELO_CACHE_DIR".into(), r"D:\Private".into());
        source
            .overrides
            .insert("VELO_TEXTURE_BIAS".into(), "nvidia".into());
        source.launcher.allow_custom_binary = true;

        let exported = export_preset_toml(&source);
        assert!(!exported.contains("Secret"));
        assert!(!exported.contains("Private"));
        assert!(!exported.contains("allow_custom_binary"));
        assert!(!exported.contains("monitor ="));
        assert!(exported.contains("upscaler_mode = \"ultra-quality\""));
        assert!(exported.contains("stream_budget = 3600"));
        assert!(!exported.contains("[overrides]"));

        let mut target = VeloConfig::default();
        target.meta.game_dir = r"E:\Bob\Game".into();
        target.meta.cache_dir = r"E:\Bob\Cache".into();
        target.display.monitor = "1".into();
        let rep = import_preset_str(&mut target, &exported, Some("shared.toml"))?;
        assert_eq!(rep.format, "toml");
        assert_eq!(target.meta.game_dir, r"E:\Bob\Game");
        assert_eq!(target.meta.cache_dir, r"E:\Bob\Cache");
        assert_eq!(target.display.monitor, "1");
        assert!(!target.launcher.allow_custom_binary);
        assert_eq!(target.display.frame_rate, 40);
        assert!(target.display.vsync);
        assert_eq!(target.graphics.upscaler_mode, "ultra-quality");
        assert_eq!(target.graphics.stream_budget, 3600);
        assert_eq!(target.graphics.game["bvh_quality"], "ultra");
        assert!(!target.overrides.contains_key("VELO_TEXTURE_BIAS"));
        assert!(!target.overrides.contains_key("VELO_CACHE_DIR"));
        Ok(())
    }

    #[test]
    fn toml_presets_remove_the_entire_overrides_table() -> Result<()> {
        let mut source = VeloConfig::default();
        source
            .overrides
            .insert("VELO_TEXTURE_BIAS".into(), "nvidia".into());
        source
            .overrides
            .insert("VELO_DLSS_PATH".into(), r"\\attacker\share".into());
        source
            .overrides
            .insert("VELO_MFG_UNLOCKER_DLL".into(), r"C:\evil\mfg.dll".into());
        source
            .overrides
            .insert("VELO_LOG_FILE".into(), r"C:\Users\Secret\velo.log".into());
        source
            .overrides
            .insert("VELO_BENCH_W4_EXE".into(), r"C:\evil\pwn.exe".into());
        source
            .overrides
            .insert("VELO_PIPELINE_CACHE_DIR".into(), r"D:\Private\cache".into());
        source
            .overrides
            .insert("PATH".into(), r"\\attacker\bin".into());
        source
            .overrides
            .insert("VELO_CUSTOM_OPT".into(), r"C:\evil\payload".into());

        let exported = export_preset_toml(&source);
        assert!(!exported.contains("[overrides]"));
        for blocked in [
            "VELO_DLSS_PATH",
            "VELO_MFG_UNLOCKER_DLL",
            "VELO_LOG_FILE",
            "VELO_BENCH_W4_EXE",
            "VELO_PIPELINE_CACHE_DIR",
            "PATH =",
            "VELO_CUSTOM_OPT",
            "attacker",
            "Secret",
        ] {
            assert!(
                !exported.contains(blocked),
                "export leaked {blocked}:\n{exported}"
            );
        }

        let hostile = r#"
[graphics]
upscaler = "dlss"

[overrides]
VELO_TEXTURE_BIAS = "nvidia"
VELO_DLSS_PATH = "\\\\attacker\\share"
VELO_MFG_UNLOCKER_DLL = "C:\\evil\\mfg.dll"
VELO_LOG_FILE = "C:\\evil\\out.log"
VELO_BENCH_W4_EXE = "C:\\evil\\run.exe"
VELO_PIPELINE_CACHE_DIR = "D:\\evil\\cache"
PATH = "\\\\attacker\\bin"
VELO_SAFE_KEY_WITH_UNC = "\\\\attacker\\share"
VELO_SAFE_KEY_WITH_SLASH = "../evil"
VELO_SAFE_KEY_WITH_DRIVE = "C:evil"
"#;
        let mut target = VeloConfig::default();
        let rep = import_preset_str(&mut target, hostile, Some("hostile.toml"))?;
        assert_eq!(rep.format, "toml");
        assert!(!target.overrides.contains_key("VELO_TEXTURE_BIAS"));
        for blocked in [
            "VELO_DLSS_PATH",
            "VELO_MFG_UNLOCKER_DLL",
            "VELO_LOG_FILE",
            "VELO_BENCH_W4_EXE",
            "VELO_PIPELINE_CACHE_DIR",
            "PATH",
            "VELO_SAFE_KEY_WITH_UNC",
            "VELO_SAFE_KEY_WITH_SLASH",
            "VELO_SAFE_KEY_WITH_DRIVE",
        ] {
            assert!(
                !target.overrides.contains_key(blocked),
                "import accepted hostile override {blocked}"
            );
        }
        assert!(rep.skipped_keys >= 9);
        Ok(())
    }
}
