use crate::atomic;
use crate::inside;
use crate::nonce;
use crate::read;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};
use velo_settings::velo_config::VeloConfig;
use velo_settings_core::presets::{self, BUILTIN_PRESETS, ImportedPreset, Preset};
use velo_settings_core::registry::Kind;
use velo_settings_core::{
    registry::{RAW_BLOCK_REGISTRY, REGISTRY, SettingId},
    toml::{VeloDoc, VeloValue, migrate_in_place},
};

pub fn display_name(name: &str) -> &str {
    match name {
        "ps5_pro" => "PS5 Pro",
        "series_x" => "Series X",
        "series_s" => "Series S",
        "low_spec_8gb" => "Low-Spec 8GB",
        "high_end_pc" => "High-End PC",
        name => name,
    }
}

fn read_preset(file_path: &Path) -> Result<ImportedPreset> {
    ensure!(is_toml(file_path), "Choose a .toml preset");
    let raw_bytes = read(file_path, 2 << 20).context("Cannot read preset file")?;
    let contents = std::str::from_utf8(&raw_bytes).context("Preset file must be UTF-8 text")?;
    let mut imported = presets::import_preset(contents)?;
    let name = imported.preset.name.trim();
    let path_like = name.contains(['/', '\\', ':']);
    if path_like {
        imported.stripped_keys.push("meta.name".into());
    }
    let name = if name == "Imported" || path_like {
        file_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("Imported preset")
    } else {
        name
    };
    let name: String = name
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, '/' | '\\' | ':'))
        .take(80)
        .collect();
    imported.preset.name = if name.is_empty() {
        "Imported preset".into()
    } else {
        name
    };
    Ok(imported)
}

pub fn is_toml(file_path: &Path) -> bool {
    file_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
}

pub fn discover(root: &Path) -> Vec<Preset> {
    let mut presets = BUILTIN_PRESETS.to_vec();
    let Ok(folder) = inside(root, Path::new("presets")) else {
        return presets;
    };
    let Ok(entries) = fs::read_dir(folder) else {
        return presets;
    };
    let mut paths: Vec<_> = entries
        .filter_map(|record| record.ok().map(|record| record.path()))
        .collect();
    paths.sort();
    for file_path in paths {
        if is_toml(&file_path)
            && let Ok(mut imported) = read_preset(&file_path)
        {
            make_unique(&presets, &mut imported.preset);
            presets.push(imported.preset);
        }
    }
    presets
}

fn make_unique(presets: &[Preset], preset: &mut Preset) {
    let initial = preset.name.clone();
    let mut suffix = 1;
    while preset.name.eq_ignore_ascii_case("Custom")
        || presets.iter().any(|another| {
            another.name.eq_ignore_ascii_case(&preset.name)
                || display_name(&another.name).eq_ignore_ascii_case(display_name(&preset.name))
        })
    {
        suffix += 1;
        preset.name = format!("{initial} ({suffix})");
    }
}

pub fn stage_import(
    root: &Path,
    file_path: &Path,
    library: &[Preset],
) -> Result<(ImportedPreset, PathBuf)> {
    let mut imported = read_preset(file_path)?;
    make_unique(library, &mut imported.preset);
    let folder = inside(root, Path::new("presets"))?;
    fs::create_dir_all(&folder)?;
    let target = folder.join(format!("preset-{}.toml", nonce()));
    let cleaned = presets::export_preset(&imported.preset.settings, &imported.preset.name);
    atomic(&target, cleaned.as_bytes())?;
    Ok((imported, target))
}

pub fn settings_fingerprint(document: &VeloDoc) -> String {
    let values = REGISTRY
        .iter()
        .filter(|definition| definition.id != SettingId::GraphicsPreset)
        .map(|definition| {
            let value = document.get(definition.section, definition.key);
            match value {
                Some(VeloValue::Array(items)) => items
                    .iter()
                    .filter_map(VeloValue::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
                _ => value.and_then(VeloValue::scalar_text).unwrap_or_else(|| {
                    match definition.default {
                        "on" if definition.kind == Kind::Bool => "true",
                        "off" if definition.kind == Kind::Bool => "false",
                        value => value,
                    }
                    .to_owned()
                }),
            }
        })
        .chain(RAW_BLOCK_REGISTRY.iter().map(|definition| {
            document
                .get("raw_block", definition.key)
                .and_then(VeloValue::scalar_text)
                .unwrap_or_else(|| "default".into())
        }))
        .collect::<Vec<_>>();
    let vec = serde_json::to_vec(&values).expect("setting values are strings");
    format!("{:x}", Sha256::digest(vec))
}

pub fn apply(config: &mut VeloConfig, preset: &Preset) {
    config.edit_document(|document| {
        presets::apply_preset(document, preset);
        let detected = presets::detect_active_preset(document, &BUILTIN_PRESETS[..]);
        if detected == "Custom" {
            document.remove("meta", "profile");
        } else {
            document.set("meta", "profile", detected);
        }
        migrate_in_place(document);
        // This launcher metadata only tracks the displayed name. Starting the
        // game always reads the copied settings above from the document.
        document.set("meta", "launcher_preset", preset.name.as_str());
        let fingerprint = settings_fingerprint(document);
        document.set("meta", "launcher_preset_settings", fingerprint.as_str());
    });
}

/// Match the exact template name, display name, or an older CLI spelling.
pub fn find<'a>(presets: &'a [Preset], name: &str) -> Option<&'a Preset> {
    let name = name.trim();
    let normalized = name.replace([' ', '-', '_'], "");
    let equivalent = |label: &str| {
        label
            .replace([' ', '-', '_'], "")
            .eq_ignore_ascii_case(&normalized)
    };
    presets
        .iter()
        .find(|preset| {
            preset.name.eq_ignore_ascii_case(name)
                || display_name(&preset.name).eq_ignore_ascii_case(name)
        })
        .or_else(|| {
            presets
                .iter()
                .find(|preset| equivalent(&preset.name) || equivalent(display_name(&preset.name)))
        })
        .or_else(|| {
            let identifier = match VeloConfig::canonical_profile_name(name)? {
                "low-end" | "low-spec" => "low_spec_8gb",
                "high-end" => "high_end_pc",
                _ => return None,
            };
            presets.iter().find(|preset| preset.name == identifier)
        })
}
