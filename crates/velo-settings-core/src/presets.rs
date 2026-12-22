use crate::registry::Kind;
use std::collections::BTreeSet;
use std::error;
use std::fmt;
use std::sync::LazyLock;

use crate::registry::{BlockKind, PresetScope, RAW_BLOCK_REGISTRY, REGISTRY, Surface};
use crate::toml::migration::canonical_value;
use crate::toml::{ParseIssue, VeloDoc, VeloValue, migrate_in_place, parse_tolerant_bool};

#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub name: String,
    pub settings: VeloDoc,
    inherit: BTreeSet<(&'static str, &'static str)>,
}

impl Preset {
    pub fn new(name: impl Into<String>, settings: VeloDoc) -> Self {
        Self {
            name: name.into(),
            settings,
            inherit: BTreeSet::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportedPreset {
    pub preset: Preset,
    pub stripped_keys: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PresetError {
    Parse(Vec<ParseIssue>),
    InvalidValue { section: String, key: String },
    Empty,
}

impl fmt::Display for PresetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(issues) => match issues.first() {
                Some(issue) => write!(formatter, "{} on line {}", issue.message, issue.line),
                None => formatter.write_str("Invalid preset TOML"),
            },
            Self::InvalidValue {
                section,
                key: lookup_key,
            } => write!(formatter, "Invalid value for [{section}] {lookup_key}"),
            Self::Empty => formatter.write_str("Preset contains no portable settings"),
        }
    }
}

impl error::Error for PresetError {}

pub static BUILTIN_PRESETS: LazyLock<[Preset; 5]> = LazyLock::new(|| {
    [
        builtin("ps5_pro", "series-x", "balanced", true, true, PS5_PRO_GAME),
        builtin("series_x", "series-x", "quality", false, true, &[]),
        builtin("series_s", "series-s", "balanced", false, false, &[]),
        builtin("low_spec_8gb", "series-s", "quality", false, false, &[]),
        builtin(
            "high_end_pc",
            "series-x",
            "balanced",
            true,
            true,
            HIGH_END_GAME,
        ),
    ]
});

/// Every setting key owned by built-in graphics presets: every `PresetScope::Quality`
/// row in `REGISTRY` plus all 73 `RAW_BLOCK_REGISTRY` keys.
fn all_quality_keys() -> BTreeSet<(&'static str, &'static str)> {
    let mut keys = BTreeSet::new();
    for definition in REGISTRY {
        if definition.preset_scope == PresetScope::Quality {
            keys.insert((definition.section, definition.key));
        }
    }
    for raw_value in RAW_BLOCK_REGISTRY {
        keys.insert(("raw_block", raw_value.key));
    }
    keys
}

fn builtin(
    name: &str,
    console: &str,
    chosen_mode: &str,
    rr: bool,
    boost: bool,
    game: &[(&'static str, &str)],
) -> Preset {
    let mut document = VeloDoc::new();
    let low_spec = name == "low_spec_8gb";
    let beer_rr = matches!(name, "ps5_pro" | "high_end_pc");
    document.set("meta", "console", console);
    for (lookup_key, value) in [
        ("upscaler", "dlss"),
        ("upscaler_mode", chosen_mode),
        ("rr_mode", "default"),
        ("fg_backend", "auto"),
        ("fg_multiplier", "2x"),
        (
            "latency_mode",
            if boost { "reflex_boost" } else { "reflex" },
        ),
        ("low_memory", if low_spec { "on" } else { "auto" }),
        ("ui_half", "default"),
        ("vram_limit", if low_spec { "85" } else { "off" }),
        ("rr_rt_blend", "off"),
        ("rt_ultra", if beer_rr { "crisp" } else { "off" }),
        ("dlss_preset", "default"),
    ] {
        document.set("graphics", lookup_key, value);
    }
    for (lookup_key, value) in [
        ("ray_reconstruction", rr),
        ("tree_tessellation", false),
        ("rt_gi_ultra", false),
        ("hair_tile_shadows", true),
        ("aniso_16", true),
        ("weather_fix", true),
        ("rain_fix", true),
        ("water_disturber_order", true),
    ] {
        document.set("graphics", lookup_key, VeloValue::Bool(value));
    }
    document.set(
        "graphics",
        "stream_budget",
        VeloValue::Int(if low_spec { 3600 } else { 0 }),
    );
    if beer_rr {
        document.set("graphics", "rr_raw", VeloValue::Bool(true));
    }

    // Built-in presets own and reset EVERY PresetScope::Quality row and EVERY
    // RAW_BLOCK_REGISTRY key not explicitly stamped by this preset.
    let mut owned = all_quality_keys();
    for &(lookup_key, value) in game {
        let (section, lookup_key) = game_location(lookup_key);
        let value = validated(section, lookup_key, &VeloValue::from(value))
            .expect("shipped game setting must match the registry");
        document.set(section, lookup_key, value);
    }
    owned.retain(|&(section, lookup_key)| document.get(section, lookup_key).is_none());
    Preset {
        name: name.into(),
        settings: document,
        inherit: owned,
    }
}

fn game_location(lookup_key: &'static str) -> (&'static str, &'static str) {
    let lookup_key = if lookup_key == "shadow_soft_shadows" {
        "soft_shadows"
    } else {
        lookup_key
    };
    if let Some(definition) = REGISTRY
        .iter()
        .find(|definition| definition.section == "graphics" && definition.key == lookup_key)
    {
        return (definition.section, definition.key);
    }
    ("raw_block", lookup_key)
}

/// Copy the template's settings. Built-in templates remove every `PresetScope::Quality`
/// and `[raw_block]` key not stamped by the template before applying its values,
/// while leaving all `PresetScope::UserPersonal` settings untouched.
pub fn apply_preset(document: &mut VeloDoc, preset: &Preset) {
    migrate_in_place(document);
    for &(section, lookup_key) in &preset.inherit {
        document.remove(section, lookup_key);
        document.remove_empty_section(section);
    }
    if owns_raw_block(preset) {
        let keys: Vec<String> = document
            .section("raw_block")
            .map(|(lookup_key, _)| lookup_key.to_owned())
            .collect();
        for lookup_key in keys {
            document.remove("raw_block", &lookup_key);
        }
        document.remove_empty_section("raw_block");
    }
    for (file_path, lookup_key, value) in preset.settings.entries() {
        if let [section] = file_path.as_slice() {
            document.set(section, lookup_key, value.clone());
        }
    }
}

fn owns_raw_block(preset: &Preset) -> bool {
    preset
        .inherit
        .iter()
        .any(|&(section, _)| section == "raw_block")
}

fn is_default_or_inherited(section: &str, lookup_key: &str, value: &VeloValue) -> bool {
    if value
        .as_str()
        .is_some_and(|contents| contents.eq_ignore_ascii_case("default"))
    {
        return true;
    }
    if section == "raw_block" {
        return false;
    }
    let Some(definition) = REGISTRY
        .iter()
        .find(|definition| definition.section == section && definition.key == lookup_key)
    else {
        return false;
    };
    let expected = canonical_value(definition, &VeloValue::from(definition.default));
    expected.is_some() && canonical_value(definition, value) == expected
}

/// Compare template-owned values, independent of the previous preset label.
pub fn detect_active_preset<'a>(document: &VeloDoc, presets: &'a [Preset]) -> &'a str {
    presets
        .iter()
        .find(|preset| {
            let entries = preset.settings.entries();
            !entries.is_empty()
                && entries
                    .into_iter()
                    .all(|(file_path, lookup_key, expected)| {
                        let [section] = file_path.as_slice() else {
                            return false;
                        };
                        let actual = document.get(section, lookup_key);
                        actual == Some(expected)
                            || actual.is_some_and(|actual| {
                                let expected = validated(section, lookup_key, expected);
                                expected.is_some()
                                    && validated(section, lookup_key, actual) == expected
                            })
                    })
                && preset.inherit.iter().all(|&(section, lookup_key)| {
                    document
                        .get(section, lookup_key)
                        .is_none_or(|value| is_default_or_inherited(section, lookup_key, value))
                })
        })
        .map_or("Custom", |preset| preset.name.as_str())
}

/// Export a partial TOML file with only values on the portable settings allowlist.
pub fn export_preset(document: &VeloDoc, name: &str) -> String {
    let mut portable = portable_settings(document, false)
        .expect("export skips invalid values")
        .0;
    portable.set("meta", "name", name);
    portable.to_toml()
}

/// Import leaves the caller's configuration untouched until it applies the returned preset.
pub fn import_preset(contents: &str) -> Result<ImportedPreset, PresetError> {
    let (document, issues) = VeloDoc::parse_with_issues(contents);
    if !issues.is_empty() {
        return Err(PresetError::Parse(issues));
    }
    let name = document
        .get("meta", "name")
        .and_then(VeloValue::as_str)
        .unwrap_or("Imported")
        .to_owned();
    let (settings, stripped_keys) = portable_settings(&document, true)?;
    if settings.entries().is_empty() {
        return Err(PresetError::Empty);
    }
    Ok(ImportedPreset {
        preset: Preset::new(name, settings),
        stripped_keys,
    })
}

fn portable_settings(
    document: &VeloDoc,
    strict: bool,
) -> Result<(VeloDoc, Vec<String>), PresetError> {
    let mut document = document.clone();
    migrate_in_place(&mut document);
    let mut portable = VeloDoc::new();
    let mut stripped_keys = BTreeSet::new();
    for (file_path, key, value) in document.entries() {
        let section = file_path.join(".");
        if file_path.len() == 1 && section == "meta" && key == "name" {
            continue;
        }
        let direct = file_path.len() == 1;
        let allowed = direct
            && (REGISTRY.iter().any(|definition| {
                definition.section == section
                    && definition.key == key
                    && (definition.surface == Surface::Both
                        || definition.preset_scope == PresetScope::Quality)
                    && definition.kind != Kind::Text
                    && !matches!(key, "card_budget" | "profile")
            }) || (section == "raw_block"
                && RAW_BLOCK_REGISTRY
                    .iter()
                    .any(|raw_block_registry| raw_block_registry.key == key)));
        if !allowed || value.as_str().is_some_and(looks_like_path) {
            stripped_keys.insert(format!("{section}.{key}"));
            continue;
        }
        match validated(&section, key, value) {
            Some(value) => portable.set(&section, key, value),
            None if strict => {
                return Err(PresetError::InvalidValue {
                    section,
                    key: key.into(),
                });
            }
            None => {}
        }
    }
    Ok((portable, stripped_keys.into_iter().collect()))
}

fn looks_like_path(value: &str) -> bool {
    value.contains('\\')
        || value.starts_with(['/', '~'])
        || value.contains("://")
        || (value.as_bytes().get(1) == Some(&b':') && value.as_bytes()[0].is_ascii_alphabetic())
        || (value.contains('/')
            && !value
                .split('/')
                .all(|piece| !piece.is_empty() && piece.bytes().all(|byte| byte.is_ascii_digit())))
}

fn validated(section: &str, lookup_key: &str, value: &VeloValue) -> Option<VeloValue> {
    if section == "raw_block" {
        let raw_block_registry = RAW_BLOCK_REGISTRY
            .iter()
            .find(|raw_block_registry| raw_block_registry.key == lookup_key)?;
        let token = value.scalar_text()?;
        if !raw_block_registry.accepts(&token) {
            return None;
        }
        if raw_block_registry.kind == BlockKind::Bool {
            return parse_tolerant_bool(&token).map(VeloValue::Bool);
        }
        let token = raw_block_registry
            .choices
            .iter()
            .find(|choice| {
                choice.text.eq_ignore_ascii_case(&token)
                    || choice
                        .text
                        .parse::<f64>()
                        .ok()
                        .is_some_and(|choice| token.parse::<f64>().ok() == Some(choice))
            })?
            .text;
        return Some(VeloValue::from(token));
    }
    let definition = REGISTRY
        .iter()
        .find(|definition| definition.section == section && definition.key == lookup_key)?;
    canonical_value(definition, value)
}

const HIGH_END_GAME: &[(&str, &str)] = &[
    ("lighting_quality", "ultra"),
    ("particle_quality", "ultra"),
    ("subsurface_scatter_quality", "ultra"),
    ("tessellation", "ultra"),
    ("texture_quality", "ultra"),
    ("volumetrics_quality", "ultra"),
    ("water_quality", "high"),
    ("async_compute_enabled", "off"),
    ("damage_models_enabled", "on"),
    ("decal_quality", "ultra"),
    ("decoration_resolution_shift", "0"),
    ("deepsurface_quality", "high"),
    ("fur_display_quality", "ultra"),
    ("hair_gpu_memory_budget", "ultra"),
    ("hair_simulation_quality", "ultra"),
    ("tex_lod_scale_global", "4"),
    ("tex_lod_scale_mat_high", "1"),
    ("tex_lod_scale_mat_med", "2"),
    ("tex_lod_scale_mat_low", "2"),
    ("tex_lod_scale_buildings", "2"),
    ("tex_lod_scale_objects", "2"),
    ("tex_lod_scale_hd", "4"),
    ("tex_lod_scale_orphan_hd", "4"),
    ("tex_lod_scale_lod", "8"),
    ("tex_lod_scale_slod1", "16"),
    ("tex_lod_scale_slod2", "32"),
    ("tex_lod_scale_slod3", "64"),
    ("tex_lod_scale_slod4", "128"),
    ("small_cull_threshold", "4"),
    ("max_tex_upgrades_per_frame", "40"),
    ("texture_streaming_quality", "ultra"),
    ("ped_max_texture_quality", "ultra"),
    ("ped_prop_max_texture_quality", "ultra"),
    ("pom_quality", "ultra"),
    ("shadow_alpha_shadow_quality", "high"),
    ("shadow_alpha_tinted_shadows", "on"),
    ("shadow_grass_shadows", "ultra"),
    ("shadow_long_shadows", "on"),
    ("shadow_particle_shadows", "on"),
    ("ssro_sample_count", "8"),
    ("vehicle_lod_bias", "-0.5"),
    ("vehicle_max_texture_quality", "ultra"),
    ("vehicle_hd_count", "8"),
    ("volumetrics_lighting_quality", "ultra"),
    ("volumetrics_raymarch_resolution_unclamped", "on"),
    ("water_lighting_quality", "ultra"),
    ("water_simulation_quality", "ultra"),
    ("water_surface_wave_sim_quality", "ultra"),
    ("water_tessellation_quality", "ultra"),
    ("weapon_max_texture_quality", "ultra"),
    ("map_msaa", "on"),
    ("vrs_enabled", "off"),
    ("timecycle_quality", "ultra"),
    ("manual_mip_bias", "0"),
    ("bvh_quality", "ultra+"),
    ("rt_directional_shadows", "low"),
    ("rt_lod_light_shadows", "on"),
    ("rt_dynamic_shadows", "on"),
    ("global_illumination_quality", "high"),
    ("reflection_quality", "ultra"),
    ("mirror_quality", "ultra"),
    ("directional_shadow_quality", "ultra"),
    ("local_shadow_quality", "ultra"),
    ("shadow_soft_shadows", "ultra"),
    ("directional_screen_space_shadow_quality", "3"),
];

const PS5_PRO_GAME: &[(&str, &str)] = &[
    ("lighting_quality", "high"),
    ("particle_quality", "high"),
    ("subsurface_scatter_quality", "high"),
    ("tessellation", "high"),
    ("texture_quality", "high"),
    ("volumetrics_quality", "high"),
    ("water_quality", "high"),
    ("async_compute_enabled", "off"),
    ("damage_models_enabled", "on"),
    ("decal_quality", "high"),
    ("decoration_resolution_shift", "0"),
    ("deepsurface_quality", "high"),
    ("fur_display_quality", "high"),
    ("hair_gpu_memory_budget", "high"),
    ("hair_simulation_quality", "high"),
    ("max_tex_upgrades_per_frame", "20"),
    ("texture_streaming_quality", "high"),
    ("ped_max_texture_quality", "ultra"),
    ("ped_prop_max_texture_quality", "ultra"),
    ("pom_quality", "high"),
    ("shadow_alpha_shadow_quality", "high"),
    ("shadow_alpha_tinted_shadows", "on"),
    ("shadow_grass_shadows", "high"),
    ("shadow_long_shadows", "on"),
    ("shadow_particle_shadows", "on"),
    ("vehicle_max_texture_quality", "ultra"),
    ("vehicle_hd_count", "2"),
    ("volumetrics_lighting_quality", "medium"),
    ("volumetrics_raymarch_resolution_unclamped", "on"),
    ("water_lighting_quality", "high"),
    ("water_simulation_quality", "high"),
    ("water_surface_wave_sim_quality", "high"),
    ("weapon_max_texture_quality", "high"),
    ("map_msaa", "on"),
    ("vrs_enabled", "off"),
    ("timecycle_quality", "medium"),
    ("bvh_quality", "ultra"),
    ("rt_directional_shadows", "low"),
    ("rt_lod_light_shadows", "on"),
    ("rt_dynamic_shadows", "on"),
    ("global_illumination_quality", "high"),
    ("reflection_quality", "high"),
    ("mirror_quality", "high"),
    ("directional_shadow_quality", "high"),
    ("local_shadow_quality", "medium"),
    ("shadow_soft_shadows", "high"),
    ("directional_screen_space_shadow_quality", "2"),
];
