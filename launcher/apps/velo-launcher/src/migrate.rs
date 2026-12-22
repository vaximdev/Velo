//! One-time v0.6 -> v0.7 `velo.toml` auto-migrator and stale `bin/shader-replace/` quarantine.

use super::*;
use crate::launch;
use serde::{Deserialize, Serialize};
use velo_settings::legacy;
use velo_settings::velo_config::RR_RT_BLEND_RETIRED;
use velo_settings::{
    store::Ini,
    velo_config::{
        ADDON_ULTIMATE_EDITION, ADDON_VICE_CITY_PACK, CANONICAL_GAME_KEYS, TomlValue, VeloConfig,
    },
};

/// All 59 dead placebo keys from legacy `options.ini` that do nothing in v0.7.0+,
/// plus stale internal keys (`_console`, `launcher_*`, `dlc_*`).
pub const DEAD_OPTION_KEYS: &[&str] = &[
    // 9 dead Frontier-only launcher/driver controls
    "launcher_language",
    "updates",
    "system_checks",
    "nv_low_latency",
    "nv_power",
    "nv_shader_cache",
    "nv_smooth_motion",
    "nv_vsync",
    "vram_limit",
    // 50 dead legacy post-FX / video / input / audio / shader-debug options
    "antilag2",
    "apu_workers",
    "arena_keep",
    "audio_gain",
    "audio_reverb",
    "compile_async",
    "copy_in_place",
    "cpu_qos",
    "d3d12_background",
    "defer_discards",
    "defer_lists",
    "ds_create",
    "ds_full_power",
    "ds_haptics_band",
    "ds_haptics_layers",
    "ds_lightbar_idle",
    "ds_pad",
    "ds_ps5_drive",
    "ds_speed_limiter",
    "ds_touchpad",
    "dsp_thread",
    "dynamic_depth_bias",
    "exec_batch",
    "fg_proxy",
    "first_draw",
    "frame_cap",
    "fsr_fg_version",
    "guards",
    "heap_nonuniform",
    "host_dedupe",
    "input_mix",
    "intel_mesh_rest",
    "interp_f16_fix",
    "kept_auto_cap",
    "lens_flare",
    "letterbox",
    "lumasharpen",
    "memory_saver",
    "mesh_counts",
    "mesh_warm",
    "mouse_confine",
    "opt_window_clip",
    "pad_hides_cursor",
    "plane_composite",
    "precompile",
    "rt_boot_cycle",
    "rt_narrow_barriers",
    "screen_overlay",
    "vibrance",
    "xma_pool",
    // Stale pacing/internal keys
    "frame_pacing",
    "frame_pacing_fps",
    "pacing_fps",
    "max_refresh",
    "desired_fps",
    "pipeline_hold",
];

pub fn is_dead_option_key(lookup_key: &str) -> bool {
    let lower = lookup_key.trim().to_ascii_lowercase();
    DEAD_OPTION_KEYS.contains(&lower.as_str())
        || lower == "_console"
        || (lower.starts_with("dlc_")
            && !matches!(
                lower.as_str(),
                "dlc_ultimate_edition" | "dlc_vice_city_pack"
            ))
        || (lower.starts_with("launcher_")
            && !matches!(
                lower.as_str(),
                "launcher_preset"
                    | "launcher_setup"
                    | "launcher_pacing"
                    | "launcher_before_auto"
                    | "launcher_heatwave"
                    | "launcher_prewarm_tier"
                    | "launcher_monitor"
            ))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    pub migrated: bool,
    pub tree_tess_carryover: bool,
    pub movies_off_warning: bool,
    pub migrated_keys: Vec<String>,
    pub dropped_dead_keys: usize,
    pub archived_dir: Option<PathBuf>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaderQuarantineNotice {
    pub quarantined_to: PathBuf,
    pub reason: String,
    pub dxil_count: usize,
}

fn timestamp_slug() -> String {
    let current_time = time::OffsetDateTime::now_utc();
    let fmt =
        time::format_description::parse_borrowed::<2>("[year][month][day]-[hour][minute][second]")
            .unwrap();
    current_time
        .format(&fmt)
        .unwrap_or_else(|_| current_time.unix_timestamp().to_string())
}

fn parse_bool_str(contents: &str) -> Option<bool> {
    match contents.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Parse legacy `env.ini` stripping both `#` and `;` comments outside quotes and unwrapping
/// matching outer `"..."` or `'...'` quotes on hand-edited values.
pub fn parse_legacy_env_ini(contents: &str) -> Map<String> {
    let mut mapping = Map::new();
    for raw_value in contents
        .strip_prefix('\u{feff}')
        .unwrap_or(contents)
        .split(['\r', '\n'])
    {
        let cleaned = strip_ini_comment(raw_value).trim();
        if cleaned.is_empty() || cleaned.starts_with('[') {
            continue;
        }
        let Some((k, v)) = cleaned.split_once('=') else {
            continue;
        };
        let trim_result = k.trim();
        if trim_result.is_empty()
            || !trim_result.bytes().enumerate().all(|(index, byte)| {
                byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
            })
        {
            continue;
        }
        let mut value = v.trim();
        if value.len() >= 2
            && ((value.starts_with('"') && value.ends_with('"'))
                || (value.starts_with('\'') && value.ends_with('\'')))
        {
            value = &value[1..value.len() - 1];
        }
        mapping.insert(trim_result.to_ascii_uppercase(), value.to_string());
    }
    mapping
}

fn strip_ini_comment(text_line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    for (i, character) in text_line.char_indices() {
        match character {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' | ';' if !in_single && !in_double => return &text_line[..i],
            _ => {}
        }
    }
    text_line
}

fn read_optional_ini(file_path: &Path) -> Result<Option<Ini>> {
    clean(file_path)?;
    if !file_path.try_exists()? {
        return Ok(None);
    }
    let raw_bytes = read(file_path, 4 << 20)?;
    Ok(Some(Ini::decode(&raw_bytes)?))
}

fn unique_dir(parent: &Path, base_name: &str) -> PathBuf {
    let option = parent.join(base_name);
    if !option.exists() {
        return option;
    }
    for index in 1..1000 {
        let numbered = parent.join(format!("{base_name}-{index}"));
        if !numbered.exists() {
            return numbered;
        }
    }
    parent.join(format!("{base_name}-{}", nonce()))
}

/// Run the one-time v0.6 -> v0.7 migration if `velo.toml` does not yet exist.
/// If `velo.toml` already exists, loads it cleanly without modifying legacy files.
pub fn migrate_if_needed(root: &Path) -> Result<(VeloConfig, MigrationReport)> {
    migrate_if_needed_with_hardware(root, None)
}

/// Like [`migrate_if_needed`], using detected display hardware to guard against
/// legacy `settings.ini` resolutions exceeding the primary monitor.
pub fn migrate_if_needed_with_hardware(
    root: &Path,
    hardware: Option<&discover::Hardware>,
) -> Result<(VeloConfig, MigrationReport)> {
    let lock_guard = lock(root, ".launcher-start.lock")?;
    launch::ensure_idle(root)?;
    store::recover_for_play(root)?;
    migrate_if_needed_locked_with_hardware(root, &lock_guard, hardware)
}

pub(crate) fn migrate_if_needed_locked_with_hardware(
    root: &Path,
    lock_guard: &fs::File,
    hardware: Option<&discover::Hardware>,
) -> Result<(VeloConfig, MigrationReport)> {
    if inside(root, Path::new("velo.toml"))?.try_exists()? {
        return existing_config(root);
    }
    migrate_from_legacy_locked(root, true, lock_guard, hardware)
}

fn existing_config(root: &Path) -> Result<(VeloConfig, MigrationReport)> {
    let config = store::migrate_velo_locked(root)?;
    let mut summary = MigrationReport::default();
    if config.graphics.tree_tessellation_enabled {
        summary.tree_tess_carryover = true;
        summary.warnings.push(
                "tree_tessellation_enabled is on; disable it for much better foliage FPS and stability."
                    .into(),
            );
    }
    if config.graphics.movies == "off" {
        summary.movies_off_warning = true;
        summary
            .warnings
            .push("movies = off breaks in-game TVs; switch to movies = intro.".into());
    }
    Ok((config, summary))
}

/// Explicitly import legacy v0.6 config files into a new `velo.toml` and optionally archive
/// the legacy config files under `data/migrated-v06-<ts>/` (NEVER touching `data/<id>/saves/`!).
pub fn migrate_from_legacy(
    root: &Path,
    archive_old: bool,
) -> Result<(VeloConfig, MigrationReport)> {
    migrate_from_legacy_with_hardware(root, archive_old, None)
}

/// Like [`migrate_from_legacy`], using detected display hardware to guard against
/// legacy `settings.ini` resolutions exceeding the primary monitor.
pub fn migrate_from_legacy_with_hardware(
    root: &Path,
    archive_old: bool,
    hardware: Option<&discover::Hardware>,
) -> Result<(VeloConfig, MigrationReport)> {
    let lock_guard = lock(root, ".launcher-start.lock")?;
    launch::ensure_idle(root)?;
    store::recover_for_play(root)?;
    migrate_from_legacy_locked(root, archive_old, &lock_guard, hardware)
}

fn primary_monitor_dims(hardware: &discover::Hardware) -> Option<(u32, u32)> {
    hardware
        .selected_monitor("primary")
        .filter(|item| item.width > 0 && item.height > 0)
        .map(|item| (item.width, item.height))
        .or_else(|| {
            hardware
                .resolution
                .as_deref()
                .and_then(frontier::parse_resolution)
        })
}

fn migrate_from_legacy_locked(
    root: &Path,
    archive_old: bool,
    _guard: &fs::File,
    hardware: Option<&discover::Hardware>,
) -> Result<(VeloConfig, MigrationReport)> {
    let mut config = VeloConfig::default();
    let mut summary = MigrationReport::default();
    let mut to_archive: Vec<(PathBuf, String)> = Vec::new();

    // 1. game-dir.txt
    for (base, relative_label) in [
        (root.to_path_buf(), "game-dir.txt"),
        (
            root.parent().unwrap_or(root).to_path_buf(),
            "parent-game-dir.txt",
        ),
    ] {
        let join_result = base.join("game-dir.txt");
        if clean(&join_result).is_ok()
            && join_result.try_exists().unwrap_or(false)
            && let Ok(raw_bytes) = read(&join_result, 65536)
            && let Some(text_line) = raw_bytes.split(|b| matches!(b, 10 | 13)).next()
            && let Ok(contents) = std::str::from_utf8(text_line)
        {
            let cleaned = contents
                .trim_start_matches('\u{feff}')
                .trim()
                .trim_matches('"')
                .to_string();
            if !cleaned.is_empty() && config.meta.game_dir.is_empty() {
                config.meta.game_dir = cleaned;
                summary.migrated_keys.push("meta.game_dir".into());
                if base == root {
                    to_archive.push((join_result, relative_label.into()));
                }
            }
        }
    }

    let title_id = discover::title_id(
        root,
        (!config.meta.game_dir.is_empty()).then(|| Path::new(&config.meta.game_dir)),
    );

    // 2. options.ini
    let options_path = inside(root, Path::new("options.ini"))?;
    if let Some(ini) = read_optional_ini(&options_path)? {
        to_archive.push((options_path, "options.ini".into()));
        let values = ini.all_values();
        let mut saw_auto_pacing = false;
        let mut explicit_vignette: Option<bool> = None;
        let mut legacy_dark_edges: Option<bool> = None;
        for (raw_k, raw_v) in &values {
            let ascii_lowercase = raw_k.to_ascii_lowercase();
            let v = raw_v.trim();
            if is_dead_option_key(&ascii_lowercase) {
                summary.dropped_dead_keys += 1;
                if ascii_lowercase == "_console" {
                    if v.eq_ignore_ascii_case("s") {
                        config.meta.console = "series-s".into();
                        summary.migrated_keys.push("meta.console".into());
                    } else if v.eq_ignore_ascii_case("x") {
                        config.meta.console = "series-x".into();
                        summary.migrated_keys.push("meta.console".into());
                    }
                }
                continue;
            }
            match ascii_lowercase.as_str() {
                "console" => {
                    if v.eq_ignore_ascii_case("series-s") || v.eq_ignore_ascii_case("s") {
                        config.meta.console = "series-s".into();
                    } else {
                        config.meta.console = "series-x".into();
                    }
                    summary.migrated_keys.push("meta.console".into());
                }
                "launcher_preset" => {
                    if let Some(p) = VeloConfig::canonical_profile_name(v) {
                        config.meta.profile = p.into();
                        summary.migrated_keys.push("meta.profile".into());
                    }
                }
                "launcher_setup" => {
                    config.meta.setup_done = parse_bool_str(v).unwrap_or(!v.is_empty());
                    summary.migrated_keys.push("meta.setup_done".into());
                }
                "monitor" => {
                    if !v.is_empty() && !v.eq_ignore_ascii_case("default") {
                        config.display.monitor = v.to_string();
                        summary.migrated_keys.push("display.monitor".into());
                    }
                }
                "resolution" => {
                    config.set_resolution(v);
                    summary.migrated_keys.push("display.resolution".into());
                }
                "display_mode" | "borderless" => {
                    let wm = match v.to_ascii_lowercase().as_str() {
                        "fullscreen" => "fullscreen",
                        "windowed" | "off" | "0" => "windowed",
                        _ => "borderless",
                    };
                    config.display.window_mode = wm.into();
                    summary.migrated_keys.push("display.window_mode".into());
                }
                "launcher_pacing" => {
                    if v.eq_ignore_ascii_case("auto") || v.eq_ignore_ascii_case("auto_vrr") {
                        config.display.frame_pacing = "auto_vrr".into();
                        saw_auto_pacing = true;
                    } else {
                        config.display.frame_pacing = "manual".into();
                    }
                    summary.migrated_keys.push("display.frame_pacing".into());
                }
                "launcher_before_auto" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.display.vsync_before_auto = bool_text;
                    }
                }
                "vsync" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.display.vsync = bool_text;
                        summary.migrated_keys.push("display.vsync".into());
                    }
                }
                "no_tearing" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.display.no_tearing = bool_text;
                        summary.migrated_keys.push("display.no_tearing".into());
                    }
                }
                "hdr" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.display.hdr = bool_text;
                        summary.migrated_keys.push("display.hdr".into());
                    }
                }
                "hdr_auto" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.display.hdr_auto = bool_text;
                        summary.migrated_keys.push("display.hdr_auto".into());
                    }
                }
                "hdr_tonemap" => {
                    let tm = v.to_ascii_lowercase();
                    if matches!(
                        tm.as_str(),
                        "renodrt"
                            | "renodx"
                            | "psychov"
                            | "aces"
                            | "dice"
                            | "reinhard"
                            | "off"
                            | "game"
                            | "vanilla"
                    ) {
                        config.display.hdr_tonemap = tm;
                        summary.migrated_keys.push("display.hdr_tonemap".into());
                    }
                }
                "hdr_max_nits" | "hdr_peak_nits" => {
                    if v.eq_ignore_ascii_case("auto") || v.eq_ignore_ascii_case("display") {
                        config.display.hdr_peak_nits = 0;
                        summary.migrated_keys.push("display.hdr_peak_nits".into());
                    } else if let Ok(n) = v.parse::<u32>() {
                        config.display.hdr_peak_nits = if n == 0 { 0 } else { n.clamp(400, 4000) };
                        summary.migrated_keys.push("display.hdr_peak_nits".into());
                    }
                }
                "hdr_paper_white" => {
                    if let Ok(n) = v.parse::<u32>() {
                        config.display.hdr_paper_white = n.clamp(80, 600);
                        summary.migrated_keys.push("display.hdr_paper_white".into());
                    }
                }
                "background_fps" => {
                    if v.eq_ignore_ascii_case("off") {
                        config.display.background_fps = 0;
                        summary.migrated_keys.push("display.background_fps".into());
                    } else if let Ok(n) = v.parse::<u32>() {
                        config.display.background_fps = n;
                        summary.migrated_keys.push("display.background_fps".into());
                    }
                }
                "stretch" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.display.stretch = bool_text;
                        summary.migrated_keys.push("display.stretch".into());
                    }
                }
                "streamline" => {
                    let s = v.to_ascii_lowercase();
                    if matches!(s.as_str(), "auto" | "on" | "off") {
                        config.graphics.streamline = s;
                        summary.migrated_keys.push("graphics.streamline".into());
                    }
                }
                "mfg_unlocker" => {
                    let s = v.to_ascii_lowercase();
                    if matches!(s.as_str(), "auto" | "on" | "off") {
                        config.graphics.mfg_unlocker = s;
                        summary.migrated_keys.push("graphics.mfg_unlocker".into());
                    }
                }
                "xess_fg" => {
                    let s = v.to_ascii_lowercase();
                    if matches!(s.as_str(), "auto" | "on" | "off") {
                        config.graphics.xess_fg = s;
                        summary.migrated_keys.push("graphics.xess_fg".into());
                    }
                }
                "dlss_preset" => {
                    let s = v.to_ascii_lowercase();
                    if matches!(s.as_str(), "default" | "j" | "k" | "l" | "m") {
                        config.graphics.dlss_preset = s;
                        summary.migrated_keys.push("graphics.dlss_preset".into());
                    }
                }
                "frame_warp" | "reflex2" => {
                    let enabled = parse_bool_str(v).unwrap_or(false)
                        || matches!(v.to_ascii_lowercase().as_str(), "native" | "ngx");
                    config.graphics.frame_warp = if enabled { "on" } else { "off" }.into();
                    summary.migrated_keys.push("graphics.frame_warp".into());
                }
                "dlss_nr" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.graphics.dlss_nr = bool_text;
                        summary.migrated_keys.push("graphics.dlss_nr".into());
                    }
                }
                "dlss_nr_build" => {
                    let this_ascii_lowercase = v.to_ascii_lowercase();
                    config.graphics.dlss_nr_build = match this_ascii_lowercase.as_str() {
                        "fp8" => "fp8".into(),
                        "fp16" => "fp16".into(),
                        _ => "auto".into(),
                    };
                    summary.migrated_keys.push("graphics.dlss_nr_build".into());
                }
                "dlss_nr_intensity" => {
                    if let Some(fraction) = frontier::legacy_nr_fraction(v) {
                        config.graphics.dlss_nr_intensity = (100.0 * fraction).round() as u32;
                        summary
                            .migrated_keys
                            .push("graphics.dlss_nr_intensity".into());
                    }
                }
                "dlss_nr_structure" => {
                    if let Some(fraction) = frontier::legacy_nr_fraction(v) {
                        config.graphics.dlss_nr_structure = (100.0 * fraction).round() as u32;
                        summary
                            .migrated_keys
                            .push("graphics.dlss_nr_structure".into());
                    }
                }
                "dlss_nr_tone" => {
                    if let Some(fraction) = frontier::legacy_nr_fraction(v) {
                        config.graphics.dlss_nr_tone = (100.0 * fraction).round() as u32;
                        summary.migrated_keys.push("graphics.dlss_nr_tone".into());
                    }
                }
                "dlss_nr_skin" => {
                    if let Some(fraction) = frontier::legacy_nr_fraction(v) {
                        config.graphics.dlss_nr_skin = (100.0 * fraction).round() as u32;
                        summary.migrated_keys.push("graphics.dlss_nr_skin".into());
                    }
                }
                "rt_ultra" => {
                    let s = v.to_ascii_lowercase();
                    if matches!(s.as_str(), "off" | "auto" | "crisp" | "max" | "raw" | "rr") {
                        config.graphics.rt_ultra = s;
                        summary.migrated_keys.push("graphics.rt_ultra".into());
                    }
                }
                "rt_gi_ultra" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.graphics.rt_gi_ultra = bool_text;
                        summary.migrated_keys.push("graphics.rt_gi_ultra".into());
                    }
                }
                "depth_of_field" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.graphics.depth_of_field = bool_text;
                        summary.migrated_keys.push("graphics.depth_of_field".into());
                    }
                }
                "vignette" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        explicit_vignette = Some(bool_text);
                    }
                }
                "dark_edges" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        legacy_dark_edges = Some(bool_text);
                    }
                }
                "aim_vignette" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config
                            .extra_keys
                            .entry("graphics".into())
                            .or_default()
                            .insert("aim_vignette".into(), TomlValue::Bool(bool_text));
                        summary.migrated_keys.push("graphics.aim_vignette".into());
                    }
                }
                "launcher_heatwave" | "heatwave" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.graphics.heatwave = bool_text;
                        summary.migrated_keys.push("graphics.heatwave".into());
                    }
                }
                "view_distance" => {
                    if matches!(v, "0.75" | "1.00" | "1.25" | "1.50") {
                        config.graphics.view_distance = v.to_string();
                        summary.migrated_keys.push("graphics.view_distance".into());
                    }
                }
                "movies" => {
                    let m = v.to_ascii_lowercase();
                    if matches!(m.as_str(), "intro" | "all" | "off") {
                        if m == "off" {
                            summary.movies_off_warning = true;
                            summary.warnings.push(
                                "Migrated movies = off from options.ini; note this breaks in-game TVs (recommend movies = intro)."
                                    .into(),
                            );
                        }
                        config.graphics.movies = m;
                        summary.migrated_keys.push("graphics.movies".into());
                    }
                }
                "hair_tile_shadows" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.graphics.hair_tile_shadows = bool_text;
                        summary
                            .migrated_keys
                            .push("graphics.hair_tile_shadows".into());
                    }
                }
                "rr_rt_blend" => {
                    let s = v.to_ascii_lowercase();
                    if matches!(s.as_str(), "default" | "auto" | "on" | "off") {
                        config.graphics.rr_rt_blend = RR_RT_BLEND_RETIRED.into();
                        summary.migrated_keys.push("graphics.rr_rt_blend".into());
                    }
                }
                "aniso_16" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.graphics.aniso_16 = bool_text;
                        summary.migrated_keys.push("graphics.aniso_16".into());
                    }
                }
                "weather_fix" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.graphics.weather_fix = bool_text;
                        summary.migrated_keys.push("graphics.weather_fix".into());
                    }
                }
                "rain_fix" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.graphics.rain_fix = bool_text;
                        summary.migrated_keys.push("graphics.rain_fix".into());
                    }
                }
                "ui_half" => {
                    let s = v.to_ascii_lowercase();
                    if matches!(s.as_str(), "default" | "half" | "off") {
                        config.graphics.ui_half = velo_settings::velo_config::normalize_ui_half(&s);
                        summary.migrated_keys.push("graphics.ui_half".into());
                    }
                }
                "low_memory" => {
                    let s = v.to_ascii_lowercase();
                    if matches!(s.as_str(), "auto" | "on" | "off") {
                        config.graphics.low_memory = s;
                        summary.migrated_keys.push("graphics.low_memory".into());
                    }
                }
                "launcher_prewarm_tier" | "prewarm_tier" => {
                    let s = match v.to_ascii_lowercase().as_str() {
                        "essential" | "fast" => "fast",
                        "off" | "0" => "off",
                        _ => "full",
                    };
                    config.graphics.prewarm_tier = s.into();
                    summary.migrated_keys.push("graphics.prewarm_tier".into());
                }
                "shader_replace" => {
                    let s = v.to_ascii_lowercase();
                    if matches!(s.as_str(), "auto" | "on" | "off") {
                        config.graphics.shader_replace = s;
                        summary.migrated_keys.push("graphics.shader_replace".into());
                    }
                }
                "stream_budget" => {
                    if let Ok(n) = v.parse::<u32>() {
                        config.graphics.stream_budget = n;
                        summary.migrated_keys.push("graphics.stream_budget".into());
                    }
                }
                "card_budget" => {
                    if let Ok(n) = v.parse::<u32>() {
                        config.graphics.card_budget = n;
                        summary.migrated_keys.push("graphics.card_budget".into());
                    }
                }
                "kbm_controls" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.controls.kbm_enabled = bool_text;
                        summary.migrated_keys.push("controls.kbm_enabled".into());
                    }
                }
                "pad_first_person" => {
                    if config.controls.set_pad_first_person(v) {
                        summary
                            .migrated_keys
                            .push("controls.pad_first_person".into());
                    }
                }
                "mixed_input" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.controls.mixed_input = bool_text;
                        summary.migrated_keys.push("controls.mixed_input".into());
                    }
                }
                "prompts" => {
                    let s = v.to_ascii_lowercase();
                    if matches!(
                        s.as_str(),
                        "auto" | "xbox" | "playstation" | "steam" | "keys"
                    ) {
                        config.controls.prompts = s;
                        summary.migrated_keys.push("controls.prompts".into());
                    }
                }
                "ds_haptics" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.controls.ds_haptics = bool_text;
                        summary.migrated_keys.push("controls.ds_haptics".into());
                    }
                }
                "ds_haptics_gain" => {
                    if let Ok(n) = v.parse::<i32>() {
                        config.controls.ds_haptics_gain = n;
                        summary
                            .migrated_keys
                            .push("controls.ds_haptics_gain".into());
                    }
                }
                "ds_triggers" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.controls.ds_triggers = bool_text;
                        summary.migrated_keys.push("controls.ds_triggers".into());
                    }
                }
                "ds_trigger_strength" => {
                    if let Ok(n) = v.parse::<u32>() {
                        config.controls.ds_trigger_strength = n.min(100);
                        summary
                            .migrated_keys
                            .push("controls.ds_trigger_strength".into());
                    }
                }
                "ds_trigger_rumble" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.controls.ds_trigger_rumble = bool_text;
                        summary
                            .migrated_keys
                            .push("controls.ds_trigger_rumble".into());
                    }
                }
                "ds_speaker" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.controls.ds_speaker = bool_text;
                        summary.migrated_keys.push("controls.ds_speaker".into());
                    }
                }
                "ds_speaker_gain" => {
                    if let Ok(n) = v.parse::<i32>() {
                        config.controls.ds_speaker_gain = n;
                        summary
                            .migrated_keys
                            .push("controls.ds_speaker_gain".into());
                    }
                }
                "ds_police_radio" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.controls.ds_police_radio = bool_text;
                        summary
                            .migrated_keys
                            .push("controls.ds_police_radio".into());
                    }
                }
                "ds_lightbar" => {
                    if let Some(bool_text) = parse_bool_str(v) {
                        config.controls.ds_lightbar = bool_text;
                        summary.migrated_keys.push("controls.ds_lightbar".into());
                    }
                }
                "owned_addons" => {
                    frontier::grant_addons(&mut config, v);
                    summary.migrated_keys.push("addons".into());
                }
                "dlc_ultimate_edition" | "dlc_vice_city_pack" => {
                    if parse_bool_str(v) == Some(true) {
                        let addon = if ascii_lowercase == "dlc_ultimate_edition" {
                            ADDON_ULTIMATE_EDITION
                        } else {
                            ADDON_VICE_CITY_PACK
                        };
                        frontier::grant_addons(&mut config, addon);
                        summary.migrated_keys.push("addons".into());
                    }
                }
                "frame_rate" => {
                    if let Ok(n) = v.parse::<u32>() {
                        config.display.frame_rate = n;
                        summary.migrated_keys.push("display.frame_rate".into());
                    }
                }
                _ => {
                    // Unrecognized legacy option key — drop safely and count as dropped.
                    summary.dropped_dead_keys += 1;
                }
            }
        }
        if let Some(b) = explicit_vignette.or(legacy_dark_edges) {
            config.graphics.vignette = b;
            summary.migrated_keys.push("graphics.vignette".into());
        }
        if saw_auto_pacing {
            config.display.vsync = false;
        }
    }

    // 3. env.ini -> [overrides] (and extract VELO_CACHE_DIR -> meta.cache_dir)
    let environment_path = inside(root, Path::new("env.ini"))?;
    if clean(&environment_path).is_ok() && environment_path.try_exists()? {
        let raw_bytes = read(&environment_path, 4 << 20)?;
        let contents = String::from_utf8_lossy(&raw_bytes);
        let parsed = parse_legacy_env_ini(&contents);
        to_archive.push((environment_path, "env.ini".into()));
        for (k, v) in parsed {
            if k == "VELO_CACHE_DIR" && !v.is_empty() {
                config.meta.cache_dir = v;
                summary.migrated_keys.push("meta.cache_dir".into());
            } else if k == frontier::OWNED_OVERRIDE {
                frontier::grant_addons(&mut config, &v);
                summary.migrated_keys.push("addons".into());
            } else {
                config.overrides.insert(k.clone(), v);
                summary.migrated_keys.push(format!("overrides.{k}"));
            }
        }
    }

    // 4. data/<title_id>/settings.ini
    let settings_relative = discover::settings_rel(&title_id);
    let settings_path = inside(root, Path::new(&settings_relative))?;
    if let Some(ini) = read_optional_ini(&settings_path)? {
        to_archive.push((settings_path, format!("{title_id}-settings.ini")));
        for (raw_k, raw_v) in ini.all_values() {
            let ascii_lowercase = raw_k.to_ascii_lowercase();
            let trim_result = raw_v.trim();
            if trim_result.is_empty() || trim_result.eq_ignore_ascii_case("default") {
                continue;
            }
            match ascii_lowercase.as_str() {
                "resolution" => {
                    if config.display.resolution == "match_monitor" {
                        let mut probe = VeloConfig::default();
                        probe.set_resolution(trim_result);
                        let exceeds_primary = hardware
                            .and_then(primary_monitor_dims)
                            .zip(frontier::parse_resolution(&probe.display.resolution))
                            .filter(|&((mw, mh), (rw, rh))| rw > mw || rh > mh);
                        if let Some(((mw, mh), (rw, rh))) = exceeds_primary {
                            config.display.resolution = "match_monitor".into();
                            summary.warnings.push(format!(
                                "Legacy settings.ini resolution {rw}x{rh} exceeds primary monitor ({mw}x{mh}); reset display.resolution to match_monitor."
                            ));
                        } else {
                            config.set_resolution(trim_result);
                            summary.migrated_keys.push("display.resolution".into());
                        }
                    }
                }
                "borderless" => {
                    if let Some(bool_text) = parse_bool_str(trim_result) {
                        config.display.window_mode =
                            if bool_text { "borderless" } else { "windowed" }.into();
                        summary.migrated_keys.push("display.window_mode".into());
                    }
                }
                "frame_rate" => {
                    if trim_result.eq_ignore_ascii_case("unlimited") {
                        config.display.frame_rate = 0;
                    } else if let Ok(n) = trim_result.parse::<u32>() {
                        config.display.frame_rate = n;
                    }
                    summary.migrated_keys.push("display.frame_rate".into());
                }
                "upscaler" => {
                    config.graphics.upscaler = trim_result.to_ascii_lowercase();
                    summary.migrated_keys.push("graphics.upscaler".into());
                }
                "upscaler_mode" => {
                    config.graphics.upscaler_mode = match trim_result.to_ascii_lowercase().as_str()
                    {
                        "performance" => "perf".into(),
                        "ultra-performance" => "ultra-perf".into(),
                        another => another.to_string(),
                    };
                    summary.migrated_keys.push("graphics.upscaler_mode".into());
                }
                "rr_mode" => {
                    config.graphics.rr_mode = match trim_result.to_ascii_lowercase().as_str() {
                        "performance" => "perf".into(),
                        another => another.to_string(),
                    };
                    summary.migrated_keys.push("graphics.rr_mode".into());
                }
                "frame_generator" => {
                    let lower = trim_result.to_ascii_lowercase();
                    config.graphics.frame_generator = if lower == "skodar" {
                        "dlss".into()
                    } else {
                        lower
                    };
                    summary
                        .migrated_keys
                        .push("graphics.frame_generator".into());
                }
                "frame_generation" => {
                    config.graphics.frame_generation = trim_result.to_ascii_lowercase();
                    summary
                        .migrated_keys
                        .push("graphics.frame_generation".into());
                }
                "reflex" => {
                    config.graphics.reflex = trim_result.to_ascii_lowercase();
                    summary.migrated_keys.push("graphics.reflex".into());
                }
                "vram_limit" => {
                    config.graphics.vram_limit = trim_result.to_ascii_lowercase();
                    summary.migrated_keys.push("graphics.vram_limit".into());
                }
                "depth_of_field" => {
                    if let Some(bool_text) = parse_bool_str(trim_result) {
                        config.graphics.depth_of_field = bool_text;
                        summary.migrated_keys.push("graphics.depth_of_field".into());
                    }
                }
                "first_person" => {
                    if let Some(bool_text) = parse_bool_str(trim_result) {
                        config.controls.first_person = bool_text;
                        summary.migrated_keys.push("controls.first_person".into());
                    }
                }
                "tree_tessellation_enabled" => {
                    if let Some(bool_text) = parse_bool_str(trim_result) {
                        config.graphics.tree_tessellation_enabled = bool_text;
                        if bool_text {
                            summary.tree_tess_carryover = true;
                            summary.warnings.push(
                                "Detected carried-over tree_tessellation_enabled = true from v0.6 settings.ini; disabling it is strongly recommended for v0.7.0."
                                    .into(),
                            );
                        }
                        summary
                            .migrated_keys
                            .push("graphics.tree_tessellation_enabled".into());
                    }
                }
                "hdr_peak_nits" => {
                    if trim_result.eq_ignore_ascii_case("auto")
                        || trim_result.eq_ignore_ascii_case("display")
                    {
                        config.display.hdr_peak_nits = 0;
                        summary.migrated_keys.push("display.hdr_peak_nits".into());
                    } else if let Ok(n) = trim_result.parse::<u32>() {
                        config.display.hdr_peak_nits = if n == 0 { 0 } else { n.clamp(400, 4000) };
                        summary.migrated_keys.push("display.hdr_peak_nits".into());
                    }
                }
                "overlay_style" => {
                    config.ui.overlay_style = match trim_result.to_ascii_lowercase().as_str() {
                        "quick" => "quick".into(),
                        _ => "full".into(),
                    };
                    summary.migrated_keys.push("ui.overlay_style".into());
                }
                "pad_first_person" => {
                    if config.controls.set_pad_first_person(trim_result) {
                        summary
                            .migrated_keys
                            .push("controls.pad_first_person".into());
                    }
                }
                "hdr_vignette" => {
                    config
                        .graphics
                        .game
                        .insert("hdr_vignette".into(), trim_result.to_string());
                    summary
                        .migrated_keys
                        .push("graphics.game.hdr_vignette".into());
                    if trim_result.parse::<f64>() == Ok(0.0) {
                        config.graphics.vignette = false;
                        summary.migrated_keys.push("graphics.vignette".into());
                    }
                }
                "sync_interval" | "desired_fps" => {
                    // Drop legacy sync_interval / desired_fps self-conflict traps.
                    summary.dropped_dead_keys += 1;
                }
                another => {
                    if !CANONICAL_GAME_KEYS.contains(&another) {
                        config
                            .graphics
                            .game
                            .insert(another.into(), trim_result.to_string());
                        summary
                            .migrated_keys
                            .push(format!("graphics.game.{another}"));
                    }
                }
            }
        }
    }

    // 5. data/<title_id>/menu_style.ini
    let menu_path = inside(root, Path::new(&format!("data/{title_id}/menu_style.ini")))?;
    if let Some(ini) = read_optional_ini(&menu_path)? {
        to_archive.push((menu_path, format!("{title_id}-menu_style.ini")));
        for (raw_k, raw_v) in ini.all_values() {
            let ascii_lowercase = raw_k.to_ascii_lowercase();
            let trim_result = raw_v.trim();
            match ascii_lowercase.as_str() {
                "mfg_unlocker" => {
                    if let Some(bool_text) = parse_bool_str(trim_result)
                        && config.graphics.mfg_unlocker == "auto"
                    {
                        config.graphics.mfg_unlocker = if bool_text { "on" } else { "off" }.into();
                        summary.migrated_keys.push("graphics.mfg_unlocker".into());
                    }
                }
                "corner" | "panel_corner" => {
                    config.ui.panel_corner = trim_result.to_ascii_lowercase();
                    summary.migrated_keys.push("ui.panel_corner".into());
                }
                "opacity" | "panel_opacity" => {
                    if let Ok(n) = trim_result.parse::<u32>() {
                        config.ui.panel_opacity = n.min(100);
                        summary.migrated_keys.push("ui.panel_opacity".into());
                    }
                }
                "scale" | "panel_scale" => {
                    if let Ok(n) = trim_result.parse::<u32>() {
                        config.ui.panel_scale = n.clamp(50, 150);
                        summary.migrated_keys.push("ui.panel_scale".into());
                    }
                }
                "color" | "panel_color" => {
                    config.ui.panel_color = trim_result.to_ascii_lowercase();
                    summary.migrated_keys.push("ui.panel_color".into());
                }
                "style" | "overlay_style" => {
                    config.ui.overlay_style = if trim_result.eq_ignore_ascii_case("quick") {
                        "quick".into()
                    } else {
                        "full".into()
                    };
                    summary.migrated_keys.push("ui.overlay_style".into());
                }
                "overlay_pad_chord" | "pad_chord" => {
                    if let Some(bool_text) = parse_bool_str(trim_result) {
                        config.ui.pad_chord = bool_text;
                        summary.migrated_keys.push("ui.pad_chord".into());
                    }
                }
                _ => {}
            }
        }
    }

    // 6. data/<title_id>/controls.ini
    let controls_path = inside(root, Path::new(&format!("data/{title_id}/controls.ini")))?;
    if let Some(ini) = read_optional_ini(&controls_path)? {
        to_archive.push((controls_path, format!("{title_id}-controls.ini")));
        for (raw_k, raw_v) in ini.all_values() {
            let ascii_lowercase = raw_k.to_ascii_lowercase();
            let trim_result = raw_v.trim();
            match ascii_lowercase.as_str() {
                "enabled" | "kbm_enabled" => {
                    if let Some(bool_text) = parse_bool_str(trim_result) {
                        config.controls.kbm_enabled = bool_text;
                        summary.migrated_keys.push("controls.kbm_enabled".into());
                    }
                }
                "keyboard_driving" => {
                    if let Some(bool_text) = parse_bool_str(trim_result) {
                        config.controls.keyboard_driving = bool_text;
                        summary
                            .migrated_keys
                            .push("controls.keyboard_driving".into());
                    }
                }
                "pad_first_person" => {
                    if config.controls.set_pad_first_person(trim_result) {
                        summary
                            .migrated_keys
                            .push("controls.pad_first_person".into());
                    }
                }
                "sensitivity" => {
                    if let Ok(f) = trim_result.parse::<f32>()
                        && f.is_finite()
                    {
                        config.controls.sensitivity = f;
                        summary.migrated_keys.push("controls.sensitivity".into());
                    }
                }
                "invert_y" => {
                    if let Some(bool_text) = parse_bool_str(trim_result) {
                        config.controls.invert_y = bool_text;
                        summary.migrated_keys.push("controls.invert_y".into());
                    }
                }
                "native_aim" => {
                    if let Some(bool_text) = parse_bool_str(trim_result) {
                        config.controls.native_aim = bool_text;
                        summary.migrated_keys.push("controls.native_aim".into());
                    }
                }
                "menu_mouse" => {
                    if let Some(bool_text) = parse_bool_str(trim_result) {
                        config.controls.menu_mouse = bool_text;
                        summary.migrated_keys.push("controls.menu_mouse".into());
                    }
                }
                _ => {}
            }
        }
    }

    // 7. bindings.ini
    let bindings_path = inside(root, Path::new("bindings.ini"))?;
    if let Some(ini) = read_optional_ini(&bindings_path)? {
        to_archive.push((bindings_path, "bindings.ini".into()));
        for raw_line in ini.text().lines() {
            let text_line = strip_ini_comment(raw_line).trim();
            if text_line.is_empty() || text_line.starts_with('[') {
                continue;
            }
            if let Some((k, v)) = text_line.split_once('=') {
                let trim_result = k.trim();
                let result = v.trim();
                if !trim_result.is_empty() && !result.is_empty() {
                    config
                        .controls
                        .bindings
                        .insert(trim_result.to_string(), result.to_string());
                    summary
                        .migrated_keys
                        .push(format!("controls.bindings.{trim_result}"));
                }
            }
        }
    }

    if to_archive.is_empty() {
        // Fresh install — nothing to migrate yet.
        return Ok((config, summary));
    }

    summary.migrated = true;
    if let Some(edit) = store::preview_velo(root, &config)? {
        store::save_locked_with_summary(
            root,
            &[edit],
            Some("Migrated v0.6 settings to velo.toml".into()),
        )?;
    }

    if archive_old {
        let data_folder = inside(root, Path::new("data"))?;
        fs::create_dir_all(&data_folder)?;
        let archive_folder =
            unique_dir(&data_folder, &format!("migrated-v06-{}", timestamp_slug()));
        fs::create_dir_all(&archive_folder)?;
        for (source, archive_name) in to_archive {
            // Double-check we NEVER touch anything inside saves/
            if source
                .components()
                .any(|item| item.as_os_str().eq_ignore_ascii_case("saves"))
            {
                continue;
            }
            if source.is_file() {
                let target = archive_folder.join(archive_name);
                if fs::rename(&source, &target).is_err() {
                    fs::copy(&source, &target)?;
                    let _ = fs::remove_file(&source);
                }
            }
        }
        summary.archived_dir = Some(archive_folder);
    }

    Ok((config, summary))
}

/// Inspect `bin/shader-replace/` for stale `.dxil` files from an overwrite over v0.5.x/v0.6.x.
/// If any `.dxil` exists without a valid `MANIFEST.json` matching `expected_release` (e.g. `"v0.7.0"`)
/// or with unlisted `.dxil` files, quarantines `bin/shader-replace` to `bin/shader-replace.old-<ts>/`.
pub fn check_and_quarantine_shader_replace(
    root: &Path,
    expected_release: &str,
) -> Result<Option<ShaderQuarantineNotice>> {
    let sr_folder = inside(root, Path::new("bin/shader-replace"))?;
    if !sr_folder.try_exists()? || !sr_folder.is_dir() {
        return Ok(None);
    }

    let mut dxil_files = Vec::new();
    for record in fs::read_dir(&sr_folder)? {
        let record = record?;
        if record.file_type()?.is_file()
            && record
                .path()
                .extension()
                .is_some_and(|value| value.eq_ignore_ascii_case("dxil"))
        {
            dxil_files.push(record.file_name().to_string_lossy().into_owned());
        }
    }
    if dxil_files.is_empty() {
        return Ok(None);
    }

    let manifest_path = sr_folder.join("MANIFEST.json");
    let reason: Option<String> = if !manifest_path.is_file() {
        Some(format!(
            "Found {} .dxil shader override(s) without a {expected_release} MANIFEST.json (likely left over from an older release).",
            dxil_files.len()
        ))
    } else {
        match read(&manifest_path, 1 << 20).and_then(|b| parse::<serde_json::Value>(&b)) {
            Err(_) => Some("bin/shader-replace/MANIFEST.json is invalid JSON.".into()),
            Ok(v) => {
                let relative = v.get("release").and_then(|r| r.as_str()).unwrap_or("");
                let series = |marker: &str| legacy::check_engine_version(marker).native_series();
                let runtime = series(expected_release);
                let compatible = |marker: &str| runtime.is_some() && series(marker) == runtime;
                let version = v
                    .get("version")
                    .and_then(|marker| marker.as_str())
                    .unwrap_or(relative);
                let compat = v
                    .get("compat_version")
                    .and_then(|marker| marker.as_str())
                    .unwrap_or(version);
                if !compatible(version)
                    || !compatible(compat)
                    || (!relative.is_empty() && !compatible(relative))
                {
                    Some(format!(
                        "bin/shader-replace/MANIFEST.json targets '{relative}' instead of '{expected_release}'."
                    ))
                } else if let Some(files) = v.get("files").and_then(|value| value.as_object()) {
                    let unlisted: Vec<&str> = dxil_files
                        .iter()
                        .map(String::as_str)
                        .filter(|name| !files.contains_key(*name))
                        .collect();
                    if !unlisted.is_empty() {
                        Some(format!(
                            "Found {} unlisted .dxil file(s) in bin/shader-replace (e.g. {}).",
                            unlisted.len(),
                            unlisted[0]
                        ))
                    } else {
                        None
                    }
                } else {
                    Some("bin/shader-replace/MANIFEST.json is missing a 'files' object.".into())
                }
            }
        }
    };

    let Some(reason) = reason else {
        return Ok(None);
    };

    let bin_folder = inside(root, Path::new("bin"))?;
    let quarantined_to = unique_dir(
        &bin_folder,
        &format!("shader-replace.old-{}", timestamp_slug()),
    );
    fs::rename(&sr_folder, &quarantined_to)?;

    Ok(Some(ShaderQuarantineNotice {
        quarantined_to,
        reason,
        dxil_count: dxil_files.len(),
    }))
}

/// 1-click Restore API for a previously quarantined `bin/shader-replace.old-<ts>/` folder.
pub fn restore_quarantined_shader_replace(root: &Path, quarantined_folder: &Path) -> Result<()> {
    let bin_folder = inside(root, Path::new("bin"))?;
    clean(quarantined_folder)?;
    let canon_bin = bin_folder.canonicalize()?;
    let canon_q = quarantined_folder.canonicalize()?;
    ensure!(
        canon_q.parent() == Some(canon_bin.as_path()),
        "Quarantined folder must be inside bin/"
    );
    ensure!(
        canon_q
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.starts_with("shader-replace.old-")),
        "Unexpected quarantined shader-replace folder name"
    );
    let target = inside(root, Path::new("bin/shader-replace"))?;
    if target.try_exists()? {
        let displaced = unique_dir(
            &bin_folder,
            &format!("shader-replace.displaced-{}", timestamp_slug()),
        );
        fs::rename(&target, &displaced)?;
    }
    fs::rename(quarantined_folder, &target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use velo_settings_core::toml::VeloDoc;

    #[test]
    fn migrates_legacy_v06_strips_dead_keys_and_preserves_saves() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let game = root.join("Title");
        fs::create_dir_all(&game)?;
        fs::write(
            game.join("MicrosoftGame.config"),
            "<Game><TitleId>1234ABCD</TitleId></Game>",
        )?;
        fs::write(
            root.join("game-dir.txt"),
            format!("\"{}\"\r\n", game.display()),
        )?;
        fs::write(
            root.join("options.ini"),
            "\
_console = x
launcher_preset = PS5 Pro
launcher_setup = 1
hdr = on
hdr_tonemap = game
movies = off
ds_speaker = off
ds_police_radio = off
owned_addons = 9PN4LLBR8RCH, CUSTOM99
; dead placebo keys
nv_vsync = 0x60925292
lumasharpen = on
vibrance = 0.5
aim_vignette = off
dark_edges = off
screen_overlay = off
vram_limit = 80
updates = off
precompile = on
ds_touchpad = on
launcher_language = en
dlc_old = 1
",
        )?;
        fs::write(
            root.join("env.ini"),
            "# comment\n; semi comment\nVELO_CACHE_DIR = \"D:\\Games\\Cache\" ; inline\nVELO_CUSTOM_FLAG = 'hello' # note\n",
        )?;
        let title_data = root.join("data/1234ABCD");
        let saves = title_data.join("saves/0009000000000001");
        fs::create_dir_all(&saves)?;
        fs::write(saves.join("slot0.sav"), b"precious save data")?;
        fs::write(
            title_data.join("settings.ini"),
            "[picture]\nupscaler = dlss-rr\ntree_tessellation_enabled = on\ntexture_quality = ultra\nsync_interval = 2\nfirst_person = on\n",
        )?;
        fs::write(
            title_data.join("controls.ini"),
            "enabled = 1\nkeyboard_driving = 1\nsensitivity = 1.5\n",
        )?;
        fs::write(root.join("bindings.ini"), "Y = F\nX = E\n")?;

        let (config, summary) = migrate_if_needed(root)?;
        assert!(summary.migrated);
        assert!(summary.tree_tess_carryover);
        assert!(summary.movies_off_warning);
        assert!(summary.dropped_dead_keys >= 12);
        assert!(
            summary
                .archived_dir
                .as_ref()
                .is_some_and(|this_archived_folder| this_archived_folder.is_dir())
        );

        assert_eq!(config.meta.profile, "ps5-pro");
        assert_eq!(config.meta.cache_dir, r"D:\Games\Cache");
        assert!(config.display.hdr);
        assert_eq!(config.display.hdr_tonemap, "game");
        assert_eq!(config.graphics.movies, "off");
        assert!(
            !config.graphics.vignette,
            "legacy dark_edges = off must migrate to graphics.vignette = false"
        );
        assert_eq!(
            config
                .extra_keys
                .get("graphics")
                .and_then(|extra_key| extra_key.get("aim_vignette")),
            Some(&TomlValue::Bool(false)),
            "legacy aim_vignette = off must migrate to graphics.aim_vignette = false"
        );
        assert!(config.graphics.tree_tessellation_enabled);
        assert_eq!(config.graphics.game["texture_quality"], "ultra");
        assert!(!config.graphics.game.contains_key("sync_interval"));
        assert!(config.controls.first_person && !config.graphics.game.contains_key("first_person"));
        assert_eq!(config.controls.pad_first_person, "off");
        assert!(!config.controls.ds_speaker);
        assert!(!config.controls.ds_police_radio);
        assert!(config.controls.keyboard_driving);
        assert_eq!(config.controls.bindings["Y"], "F");
        assert!(config.addons.ultimate_edition);
        assert_eq!(config.addons.extra_ids, vec!["CUSTOM99"]);
        assert_eq!(config.overrides["VELO_CUSTOM_FLAG"], "hello");

        // Saves must be 100% untouched!
        assert_eq!(fs::read(saves.join("slot0.sav"))?, b"precious save data");
        // Legacy files archived away from root
        assert!(!root.join("options.ini").exists());
        assert!(!root.join("env.ini").exists());
        assert!(root.join("velo.toml").is_file());

        // Second call loads existing velo.toml without re-migrating
        let (cfg2, report2) = migrate_if_needed(root)?;
        assert!(!report2.migrated);
        assert_eq!(cfg2.document().to_toml(), config.document().to_toml());
        Ok(())
    }

    #[test]
    fn migration_maps_legacy_dark_edges_to_graphics_vignette() -> Result<()> {
        for (ini_body, expected, expect_migrated) in [
            ("dark_edges = off\n", false, true),
            ("dark_edges = 0\n", false, true),
            ("dark_edges = false\n", false, true),
            ("dark_edges = on\n", true, true),
            ("dark_edges = 1\n", true, true),
            ("dark_edges = true\n", true, true),
            // Explicit vignette takes precedence regardless of key order.
            ("dark_edges = off\nvignette = on\n", true, true),
            ("vignette = off\ndark_edges = on\n", false, true),
            // Unrecognized value leaves default true untouched.
            ("dark_edges = maybe\n", true, false),
        ] {
            let tempdir_result = tempfile::tempdir()?;
            fs::write(tempdir_result.path().join("options.ini"), ini_body)?;
            let (config, summary) = migrate_if_needed(tempdir_result.path())?;
            assert_eq!(config.graphics.vignette, expected, "ini={ini_body:?}");
            assert_eq!(
                summary
                    .migrated_keys
                    .iter()
                    .any(|migrated_key| migrated_key == "graphics.vignette"),
                expect_migrated,
                "ini={ini_body:?}"
            );
            assert!(!is_dead_option_key("dark_edges"));
        }
        Ok(())
    }

    #[test]
    fn legacy_dlc_switches_and_env_owned_ids_migrate_into_addons() -> Result<()> {
        for alive in ["dlc_ultimate_edition", "DLC_Vice_City_Pack"] {
            assert!(!is_dead_option_key(alive), "{alive}");
        }
        for dead in ["dlc_old", "dlc_", "dlc_vice_city_pack_2"] {
            assert!(is_dead_option_key(dead), "{dead}");
        }
        for (options, environment, ultimate, vice_city, extras) in [
            (
                "owned_addons = none\ndlc_vice_city_pack = on\n",
                "VELO_CUSTOM_FLAG = hello\n",
                false,
                true,
                vec![],
            ),
            (
                "owned_addons = none\ndlc_ultimate_edition = on\ndlc_vice_city_pack = off\n",
                "",
                true,
                false,
                vec![],
            ),
            (
                "dlc_vice_city_pack = on\n",
                "VELO_OWNED = 9pn4llbr8rch, custom77\nVELO_CUSTOM_FLAG = hello\n",
                true,
                true,
                vec!["CUSTOM77"],
            ),
            (
                "owned_addons = 9PLVSSH8849X\n",
                "VELO_OWNED =\n",
                false,
                true,
                vec![],
            ),
            (
                "dlc_ultimate_edition = off\ndlc_vice_city_pack = 0\n",
                "velo_owned = \"9PLVSSH8849X\"\n",
                false,
                true,
                vec![],
            ),
        ] {
            let tempdir_result = tempfile::tempdir()?;
            let root = tempdir_result.path();
            fs::write(root.join("options.ini"), options)?;
            if !environment.is_empty() {
                fs::write(root.join("env.ini"), environment)?;
            }
            let (config, summary) = migrate_from_legacy(root, false)?;
            let case = format!("options={options:?} env={environment:?}");
            assert_eq!(config.addons.ultimate_edition, ultimate, "{case}");
            assert_eq!(config.addons.vice_city_pack, vice_city, "{case}");
            assert_eq!(config.addons.extra_ids, extras, "{case}");
            assert!(
                !config
                    .overrides
                    .keys()
                    .any(|lookup_key| lookup_key.eq_ignore_ascii_case("VELO_OWNED")),
                "{case}"
            );
            assert_eq!(
                config.overrides.get("VELO_CUSTOM_FLAG").map(String::as_str),
                environment.contains("VELO_CUSTOM_FLAG").then_some("hello"),
                "{case}"
            );
            assert!(
                summary
                    .migrated_keys
                    .iter()
                    .any(|migrated_key| migrated_key == "addons"),
                "{case}"
            );
            assert!(frontier::owned_override(&config).is_none(), "{case}");
            let mut owned = Vec::new();
            if ultimate {
                owned.push(ADDON_ULTIMATE_EDITION.to_owned());
            }
            if vice_city {
                owned.push(ADDON_VICE_CITY_PACK.to_owned());
            }
            owned.extend(extras.iter().map(|extra| extra.to_string()));
            assert_eq!(config.owned_addon_ids(), owned, "{case}");
        }
        Ok(())
    }

    #[test]
    fn migration_preserves_explicit_aim_vignette_and_omits_when_absent() -> Result<()> {
        assert!(!is_dead_option_key("aim_vignette"));
        for (ini_body, expected) in [
            ("aim_vignette = off\n", Some(TomlValue::Bool(false))),
            ("aim_vignette = 0\n", Some(TomlValue::Bool(false))),
            ("aim_vignette = on\n", Some(TomlValue::Bool(true))),
            ("vignette = off\n", None),
        ] {
            let tempdir_result = tempfile::tempdir()?;
            fs::write(tempdir_result.path().join("options.ini"), ini_body)?;
            let (config, summary) = migrate_if_needed(tempdir_result.path())?;
            let actual = config
                .extra_keys
                .get("graphics")
                .and_then(|extra_key| extra_key.get("aim_vignette"))
                .cloned();
            assert_eq!(actual, expected, "ini={ini_body:?}");
            assert_eq!(
                summary
                    .migrated_keys
                    .iter()
                    .any(|migrated_key| migrated_key == "graphics.aim_vignette"),
                expected.is_some(),
                "ini={ini_body:?}"
            );
            let serialized = fs::read_to_string(tempdir_result.path().join("velo.toml"))?;
            assert_eq!(
                serialized.contains("aim_vignette"),
                expected.is_some(),
                "ini={ini_body:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn saved_and_legacy_upscaler_modes_survive_the_quality_default() -> Result<()> {
        for (legacy, chosen_mode) in [
            ("performance", "perf"),
            ("balanced", "balanced"),
            ("native", "native"),
        ] {
            let existing = tempfile::tempdir()?;
            let velo = existing.path().join("velo.toml");
            let stored = format!("[graphics]\nupscaler_mode = \"{chosen_mode}\"\n");
            fs::write(&velo, &stored)?;
            let (config, summary) = migrate_if_needed(existing.path())?;
            assert!(!summary.migrated, "{chosen_mode}");
            assert_eq!(config.graphics.upscaler_mode, chosen_mode);
            assert_eq!(fs::read_to_string(&velo)?, stored);

            let tempdir_result = tempfile::tempdir()?;
            let root = tempdir_result.path();
            let title_id = discover::title_id(root, None);
            let settings = root.join("data").join(title_id).join("settings.ini");
            fs::create_dir_all(settings.parent().unwrap())?;
            fs::write(&settings, format!("[picture]\nupscaler_mode = {legacy}\n"))?;
            let (config, summary) = migrate_if_needed(root)?;
            assert!(summary.migrated, "{legacy}");
            assert_eq!(config.graphics.upscaler_mode, chosen_mode, "{legacy}");
            assert_eq!(
                store::load_velo(root)?.graphics.upscaler_mode,
                chosen_mode,
                "{legacy}"
            );
        }
        Ok(())
    }

    fn stored_sync_interval(root: &Path) -> Result<Option<velo_settings_core::toml::VeloValue>> {
        let contents = fs::read_to_string(root.join("velo.toml"))?;
        let (document, _) = VeloDoc::parse_with_issues(&contents);
        assert_eq!(
            document.get("display", "vsync"),
            Some(&velo_settings_core::toml::VeloValue::Bool(true)),
            "{contents}"
        );
        assert!(
            document.get("graphics.game", "sync_interval").is_none(),
            "{contents}"
        );
        Ok(document.get("display", "sync_interval").cloned())
    }

    #[test]
    fn vsync_on_never_gains_a_zero_sync_interval_through_migrate_save_or_preset() -> Result<()> {
        use velo_settings_core::toml::VeloValue;
        for (stored, retained) in [
            ("[display]\nvsync = true\n", None),
            (
                "[display]\nvsync = true\nsync_interval = 2\n",
                Some(VeloValue::Int(2)),
            ),
            ("[display]\nvsync = true\nsync_interval = 0\n", None),
            (
                "[display]\nvsync = true\n[graphics.game]\nsync_interval = \"0\"\n",
                None,
            ),
        ] {
            let tempdir_result = tempfile::tempdir()?;
            let root = tempdir_result.path();
            fs::write(root.join("velo.toml"), stored)?;

            let (mut config, _) = migrate_if_needed(root)?;
            assert_eq!(stored_sync_interval(root)?, retained, "migrate {stored}");

            config.display.hdr = true;
            store::save_velo(root, &config, "")?;
            assert_eq!(stored_sync_interval(root)?, retained, "save {stored}");

            let mut config = store::load_velo(root)?;
            config.apply_profile("ps5-pro")?;
            store::save_velo(root, &config, "")?;
            assert_eq!(stored_sync_interval(root)?, retained, "preset {stored}");

            let reloaded = store::load_velo(root)?;
            assert!(reloaded.display.vsync && reloaded.display.hdr, "{stored}");
            assert_eq!(
                reloaded.display.sync_interval,
                if retained.is_some() { 2 } else { 0 },
                "{stored}"
            );
        }
        Ok(())
    }

    #[test]
    fn clearing_sync_interval_back_to_zero_removes_it_instead_of_forcing_vsync_off() -> Result<()> {
        use velo_settings_core::toml::VeloValue;
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::write(root.join("velo.toml"), "[display]\nvsync = true\n")?;
        let (mut config, _) = migrate_if_needed(root)?;
        config.display.sync_interval = 2;
        store::save_velo(root, &config, "")?;
        assert_eq!(stored_sync_interval(root)?, Some(VeloValue::Int(2)));

        let mut config = store::load_velo(root)?;
        config.display.sync_interval = 0;
        store::save_velo(root, &config, "")?;
        assert_eq!(stored_sync_interval(root)?, None);

        let mut config = store::load_velo(root)?;
        config
            .edit_document(|document| document.set("display", "sync_interval", VeloValue::Int(0)));
        store::save_velo(root, &config, "")?;
        assert_eq!(stored_sync_interval(root)?, None);
        Ok(())
    }

    #[test]
    fn legacy_options_ini_with_vsync_migrates_without_a_zero_sync_interval() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::write(root.join("options.ini"), "vsync = on\n")?;
        let (config, summary) = migrate_if_needed(root)?;
        assert!(summary.migrated);
        assert!(config.display.vsync);
        assert_eq!(stored_sync_interval(root)?, None);
        Ok(())
    }

    #[test]
    fn explicit_balanced_upscaling_and_overrides_survive_load_save_and_preset_switch() -> Result<()>
    {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let stored = "[graphics]\nupscaler_mode = \"balanced\"\n[overrides]\nVELO_TEXTURE_BIAS = \"nvidia\"\n";
        fs::write(root.join("velo.toml"), stored)?;
        let (mut config, _) = migrate_if_needed(root)?;
        assert_eq!(config.graphics.upscaler_mode, "balanced");
        config.display.hdr = true;
        store::save_velo(root, &config, "")?;
        let reloaded = store::load_velo(root)?;
        assert_eq!(reloaded.graphics.upscaler_mode, "balanced");
        assert_eq!(reloaded.overrides["VELO_TEXTURE_BIAS"], "nvidia");

        let mut config = reloaded;
        config.apply_profile("ps5-pro")?;
        store::save_velo(root, &config, "")?;
        assert_eq!(
            store::load_velo(root)?.overrides["VELO_TEXTURE_BIAS"],
            "nvidia"
        );
        Ok(())
    }

    #[test]
    fn migration_preserves_only_explicit_shortcut_choices() -> Result<()> {
        for (legacy, expected) in [
            ("", "off"),
            ("pad_first_person = default", "off"),
            ("pad_first_person = square_dpad_down", "square_dpad_down"),
            ("pad_first_person = Off", "off"),
            ("pad_first_person = stick_clicks", "stick_clicks"),
            ("pad_first_person = steam_grip", "steam_grip"),
        ] {
            let tempdir_result = tempfile::tempdir()?;
            let root = tempdir_result.path();
            let title_id = discover::title_id(root, None);
            let controls = root.join("data").join(title_id).join("controls.ini");
            fs::create_dir_all(controls.parent().unwrap())?;
            fs::write(&controls, format!("enabled = 1\n{legacy}\n"))?;

            let (config, summary) = migrate_if_needed(root)?;
            assert!(summary.migrated);
            assert_eq!(config.controls.pad_first_person, expected);
            assert_eq!(store::load_velo(root)?.controls.pad_first_person, expected);
        }
        Ok(())
    }

    #[test]
    fn migration_keeps_the_pad_chord_on_unless_the_menu_turned_it_off() -> Result<()> {
        for (legacy, expected, recorded) in [
            ("", true, false),
            ("overlay_pad_chord = maybe", true, false),
            ("overlay_pad_chord = 0", false, true),
            ("overlay_pad_chord = 1", true, true),
            ("overlay_pad_chord = off", false, true),
            ("overlay_pad_chord = false", false, true),
            ("pad_chord = 0", false, true),
        ] {
            let tempdir_result = tempfile::tempdir()?;
            let root = tempdir_result.path();
            let title_id = discover::title_id(root, None);
            let menu = root.join("data").join(title_id).join("menu_style.ini");
            fs::create_dir_all(menu.parent().unwrap())?;
            fs::write(&menu, format!("style = quick\n{legacy}\n"))?;

            let (config, summary) = migrate_if_needed(root)?;
            assert!(summary.migrated);
            assert_eq!(config.ui.pad_chord, expected, "{legacy:?}");
            assert_eq!(store::load_velo(root)?.ui.pad_chord, expected, "{legacy:?}");
            assert_eq!(
                summary
                    .migrated_keys
                    .iter()
                    .any(|migrated_key| migrated_key == "ui.pad_chord"),
                recorded,
                "{legacy:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn shader_replace_quarantine_and_restore() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let sr = root.join("bin/shader-replace");
        fs::create_dir_all(&sr)?;
        fs::write(sr.join("abc123.dxil"), b"stale")?;

        // Missing MANIFEST.json -> quarantined
        let notice = check_and_quarantine_shader_replace(root, "v0.7.0")?.unwrap();
        assert_eq!(notice.dxil_count, 1);
        assert!(!sr.exists());
        assert!(notice.quarantined_to.join("abc123.dxil").is_file());

        // 1-click restore brings it back
        restore_quarantined_shader_replace(root, &notice.quarantined_to)?;
        assert!(sr.join("abc123.dxil").is_file());
        assert!(!notice.quarantined_to.exists());

        // Valid v0.7.0 manifest listing the .dxil -> NOT quarantined
        fs::write(
            sr.join("MANIFEST.json"),
            r#"{"schema":1,"release":"v0.7.0","files":{"abc123.dxil":"sha"}}"#,
        )?;
        assert!(check_and_quarantine_shader_replace(root, "v0.7.0")?.is_none());

        for good in ["v0.7.0-ux-preview", "v0.7.0-rc1", "v0.7.1"] {
            let manifest = serde_json::json!({"schema":1,"release":good,"version":good,
                "compat_version":"v0.7.0","files":{"abc123.dxil":"sha"}});
            fs::write(sr.join("MANIFEST.json"), serde_json::to_vec(&manifest)?)?;
            assert!(check_and_quarantine_shader_replace(root, "v0.7.0-ux-preview")?.is_none());
        }
        let stale = serde_json::json!({"release":"v0.6.3","files":{"abc123.dxil":"sha"}});
        fs::write(sr.join("MANIFEST.json"), serde_json::to_vec(&stale)?)?;
        let stale = check_and_quarantine_shader_replace(root, "v0.7.0-ux-preview")?.unwrap();
        restore_quarantined_shader_replace(root, &stale.quarantined_to)?;
        fs::write(
            sr.join("MANIFEST.json"),
            r#"{"release":"v0.7.0","files":{"abc123.dxil":"sha"}}"#,
        )?;

        // Unlisted stale .dxil alongside valid manifest -> quarantined!
        fs::write(sr.join("old_v06.dxil"), b"stale2")?;
        let notice2 = check_and_quarantine_shader_replace(root, "v0.7.0")?.unwrap();
        assert_eq!(notice2.dxil_count, 2);
        assert!(notice2.reason.contains("unlisted"));
        Ok(())
    }

    #[test]
    fn shader_replace_accepts_v08_sealed_packs_and_quarantines_other_series() -> Result<()> {
        let pack = |tag: &str| {
            serde_json::json!({"schema":1,"release":tag,"version":tag,
                "compat_version":tag,"files":{"abc123.dxil":"sha"}})
        };
        let setup = |manifest: Option<serde_json::Value>| -> Result<tempfile::TempDir> {
            let tempdir_result = tempfile::tempdir()?;
            let sr = tempdir_result.path().join("bin/shader-replace");
            fs::create_dir_all(&sr)?;
            fs::write(sr.join("abc123.dxil"), b"dxil")?;
            if let Some(this_manifest) = manifest {
                fs::write(
                    sr.join("MANIFEST.json"),
                    serde_json::to_vec(&this_manifest)?,
                )?;
            }
            Ok(tempdir_result)
        };

        for (pack_tag, runtime) in [
            ("v0.8.0", "v0.8.0"),
            ("v0.8.0", "v0.8.1"),
            ("v0.8.1", "v0.8.0"),
            ("v0.8.0-rc1", "v0.8.0"),
            ("v0.8.1", "v1.0.0"),
            ("v1.0.0", "v1.0.0"),
            ("v0.7.1", "v0.7.0"),
        ] {
            let setup_result = setup(Some(pack(pack_tag)))?;
            assert!(
                check_and_quarantine_shader_replace(setup_result.path(), runtime)?.is_none(),
                "{pack_tag} pack on {runtime} runtime must be kept"
            );
            assert!(
                setup_result
                    .path()
                    .join("bin/shader-replace/abc123.dxil")
                    .is_file()
            );
        }

        let mut mixed = pack("v0.8.0");
        mixed["compat_version"] = "v0.7.0".into();
        for (manifest, runtime) in [
            (Some(pack("v0.7.0")), "v0.8.0"),
            (Some(pack("v0.7.0")), "v1.0.0"),
            (Some(pack("v0.8.0")), "v0.7.0"),
            (Some(pack("v0.6.3")), "v0.8.0"),
            (Some(pack("v0.9.0")), "v0.8.0"),
            (Some(pack("v0.8.0")), "v0.9.0"),
            (Some(pack("v0.8.0")), "v0.6.3"),
            (Some(mixed), "v0.8.0"),
            (None, "v0.8.0"),
        ] {
            let label = format!("{manifest:?} on {runtime}");
            let setup_result = setup(manifest)?;
            let notice = check_and_quarantine_shader_replace(setup_result.path(), runtime)?
                .unwrap_or_else(|| panic!("{label} must quarantine"));
            assert_eq!(notice.dxil_count, 1, "{label}");
            assert!(
                !setup_result.path().join("bin/shader-replace").exists(),
                "{label}"
            );
            assert!(
                notice.quarantined_to.join("abc123.dxil").is_file(),
                "{label}"
            );
        }

        let setup_result = setup(Some(pack("v0.8.0")))?;
        fs::write(
            setup_result.path().join("bin/shader-replace/old_v07.dxil"),
            b"stale",
        )?;
        let notice = check_and_quarantine_shader_replace(setup_result.path(), "v0.8.0")?.unwrap();
        assert_eq!(notice.dxil_count, 2);
        assert!(notice.reason.contains("unlisted"), "{}", notice.reason);
        Ok(())
    }

    #[test]
    fn legacy_settings_resolution_exceeding_primary_monitor_resets_to_match_monitor() -> Result<()>
    {
        let hw_1440p = discover::Hardware {
            monitors: vec![discover::MonitorInfo {
                index: 1,
                device: r"\\.\DISPLAY1".into(),
                name: "Primary 1440p".into(),
                width: 2560,
                height: 1440,
                refresh: 144,
                primary: true,
                hdr_capable: Some(false),
            }],
            ..Default::default()
        };

        // 4K settings.ini on a 1440p monitor resets to match_monitor with a migration warning,
        // and retired frame_generator=skodar migrates to dlss.
        let d1 = tempfile::tempdir()?;
        fs::create_dir_all(d1.path().join("data/1234ABCD"))?;
        fs::write(
            d1.path().join("data/1234ABCD/settings.ini"),
            "[picture]\nresolution = 3840x2160\nframe_generator = skodar\n",
        )?;
        let (cfg1, rep1) = migrate_from_legacy_with_hardware(d1.path(), false, Some(&hw_1440p))?;
        assert_eq!(cfg1.display.resolution, "match_monitor");
        assert_eq!(cfg1.graphics.frame_generator, "dlss");
        assert!(
            rep1.warnings
                .iter()
                .any(|warning| warning.contains("3840x2160")
                    && warning.contains("2560x1440")
                    && warning.contains("match_monitor")),
            "{:?}",
            rep1.warnings
        );

        // 1080p settings.ini on a 1440p monitor is preserved as 1920x1080.
        let d2 = tempfile::tempdir()?;
        fs::create_dir_all(d2.path().join("data/1234ABCD"))?;
        fs::write(
            d2.path().join("data/1234ABCD/settings.ini"),
            "[picture]\nresolution = 1920x1080\n",
        )?;
        let (cfg2, rep2) = migrate_from_legacy_with_hardware(d2.path(), false, Some(&hw_1440p))?;
        assert_eq!(cfg2.display.resolution, "1920x1080");
        assert!(
            !rep2
                .warnings
                .iter()
                .any(|warning| warning.contains("match_monitor"))
        );
        Ok(())
    }
}
