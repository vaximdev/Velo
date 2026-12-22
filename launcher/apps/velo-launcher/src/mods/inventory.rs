//! Fast mod inventory scanner, conflict guardrail engine, per-mod toggle/delete,
//! 1-click conflict resolution, and crash-safe Clean Session proxy stashing.

use super::{
    ConflictFix, ConflictKind, ConflictSeverity, ModConflict, ModEntry, ModInventory, ModKind,
    ViseStatus, bin_dir, bin_mods, bin_plugins, bin_reshade_presets, bin_scripts, bin_stream,
    clean_stash_dir, ensure_mods_dirs, local_appdata_mods, measure_path, move_no_replace, pe,
    remove_path_safe, root_mods, safe_name, sha256_prefix_12, vise,
};
use crate::{atomic, clean, inside, no_link};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::env;
use std::process;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use velo_settings::velo_config::VeloConfig;

pub const CLEAN_STASH_PROXIES: &[&str] = &["dxgi.dll", "d3d12.dll", "winmm.dll"];

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CleanStashManifest {
    pid: u32,
    files: Vec<String>,
}

fn describe_known_mod(name: &str, category: ModKind, identity: pe::ProxyIdentity) -> String {
    let lower = name.to_ascii_lowercase();
    if lower == "vise-menu.asi" || lower == "vise_menu.asi" {
        return "VISE In-Game Trainer (F4 / Insert)".into();
    }
    if lower == "vise-luau.asi" {
        return "Luau script engine · Toggle off if mouse look feels locked".into();
    }
    if lower == "vise-mnk.asi" {
        return "VISE KB&M plugin · Keep off while Velo native KB&M is enabled".into();
    }
    if lower == "vise-vfs.asi" {
        return "Non-destructive RAGE9 stream asset loader".into();
    }
    if lower.contains("kerosene") {
        return "Kerosene trainer plugin".into();
    }
    if lower.contains("truekeys") {
        return "External KB&M mod (may conflict with Velo built-in KB&M)".into();
    }
    if lower == "dxgi.dll" || lower == "d3d12.dll" {
        return match identity {
            pe::ProxyIdentity::ReShade => {
                "ReShade DX12 overlay · auto-pairs with VISE DX12 mode".into()
            }
            pe::ProxyIdentity::OptiScaler => "OptiScaler DXGI upscaler proxy".into(),
            _ => "DirectX proxy DLL in bin\\".into(),
        };
    }
    if lower == "winmm.dll" {
        return "External winmm.dll proxy (check Skodar / Frame Warp compatibility)".into();
    }
    match category {
        ModKind::Trainer => "In-game trainer plugin".into(),
        ModKind::LuauScript => "VISE Luau script (hot-reloads from bin\\scripts\\)".into(),
        ModKind::AsiPlugin => "ASI plugin loaded via VISE".into(),
        ModKind::StreamAsset => "Non-destructive VFS stream override".into(),
        ModKind::VisualAddon => "ReShade add-on or visual preset".into(),
        ModKind::NativeDll => "Native x64 mod DLL loaded by Velo".into(),
        ModKind::ProxyDll => "System proxy DLL in bin\\".into(),
    }
}

fn read_dir_sorted(folder: &Path) -> Vec<fs::DirEntry> {
    let mut list: Vec<_> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .collect();
    list.sort_by_key(|this_list| this_list.file_name().to_string_lossy().to_ascii_lowercase());
    list
}

fn detect_vise_status(root: &Path) -> ViseStatus {
    let bin = bin_dir(root);
    let active = bin.join("xinput1_4.dll");
    let paused = bin.join("xinput1_4.dll.off");
    let version = vise::installed_vise_version(root).unwrap_or_else(|| "installed".into());
    let has_core_manifest =
        bin.join("vise_core.dll").is_file() && bin.join("vise-bundle.json").is_file();

    if active.is_file() {
        if pe::is_vise_xinput_proxy(&active) || has_core_manifest {
            ViseStatus::Active { version }
        } else {
            ViseStatus::ForeignProxy
        }
    } else if paused.is_file() && (pe::is_vise_xinput_proxy(&paused) || has_core_manifest) {
        ViseStatus::Paused { version }
    } else {
        ViseStatus::NotInstalled
    }
}

fn scan_pair(
    mods: &mut Vec<ModEntry>,
    dual_disabled_twins: &mut Vec<(String, PathBuf, String)>,
    live_folder: PathBuf,
    disabled_folder: PathBuf,
    display_folder: &str,
    loader: &str,
    exts: &[&str],
    kind_fn: &dyn Fn(&str) -> ModKind,
) {
    let mut live_names = BTreeSet::new();
    for record in read_dir_sorted(&live_folder) {
        let path_result = record.path();
        if !path_result.is_file() || no_link(&path_result).is_err() {
            continue;
        }
        let name = record.file_name().to_string_lossy().into_owned();
        if name.starts_with("._") {
            continue;
        }
        let ext = path_result
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        if !exts
            .iter()
            .any(|this_ext| this_ext.eq_ignore_ascii_case(ext))
        {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        live_names.insert(lower.clone());
        let category = kind_fn(&name);
        let (size_bytes, file_count) = measure_path(&path_result);
        let disabled_twin = disabled_folder.join(&name);
        let dual_copy = disabled_twin.is_file();
        if dual_copy {
            dual_disabled_twins.push((
                name.clone(),
                disabled_twin,
                format!("{display_folder}{name}"),
            ));
        }
        mods.push(ModEntry {
            id: format!("{display_folder}{lower}"),
            name: name.clone(),
            kind: category,
            enabled: true,
            path: path_result,
            display_dir: display_folder.into(),
            loader: loader.into(),
            size_bytes,
            file_count,
            description: describe_known_mod(&name, category, pe::ProxyIdentity::None),
            sha256_prefix: None,
            protected: false,
            shadowed_by: None,
            dual_copy,
            is_dir: false,
        });
    }

    for record in read_dir_sorted(&disabled_folder) {
        let path_result = record.path();
        if !path_result.is_file() || no_link(&path_result).is_err() {
            continue;
        }
        let name = record.file_name().to_string_lossy().into_owned();
        if name.starts_with("._") {
            continue;
        }
        let ext = path_result
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        if !exts
            .iter()
            .any(|this_ext| this_ext.eq_ignore_ascii_case(ext))
        {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if live_names.contains(&lower) {
            continue; // Already represented by live copy + dual_copy badge
        }
        let category = kind_fn(&name);
        let (size_bytes, file_count) = measure_path(&path_result);
        mods.push(ModEntry {
            id: format!("{display_folder}{lower}"),
            name: name.clone(),
            kind: category,
            enabled: false,
            path: path_result,
            display_dir: display_folder.into(),
            loader: loader.into(),
            size_bytes,
            file_count,
            description: describe_known_mod(&name, category, pe::ProxyIdentity::None),
            sha256_prefix: None,
            protected: false,
            shadowed_by: None,
            dual_copy: false,
            is_dir: false,
        });
    }
}

/// Scan `<root>` (and optional `%LOCALAPPDATA%\velo\mods`) to build a complete `ModInventory`
/// with enabled/disabled states, shadowing, dual-copy detection, and Smart Conflict Guardrails.
pub fn scan(root: &Path, config: &VeloConfig, local_app_data: Option<&Path>) -> ModInventory {
    let vise_status = detect_vise_status(root);
    let vise_menu_enabled = vise::find_vise_menu_state(root).map(|(_, on)| on);
    let vise_rollback_version = vise::rollback_available(root);
    let has_stashed_proxies = clean_stash_dir(root).is_dir()
        && CLEAN_STASH_PROXIES
            .iter()
            .any(|clean_stash_proxy| clean_stash_dir(root).join(clean_stash_proxy).is_file());

    let mut mods: Vec<ModEntry> = Vec::new();
    let mut conflicts: Vec<ModConflict> = Vec::new();
    let mut dual_disabled_twins: Vec<(String, PathBuf, String)> = Vec::new();

    // 1. ASI plugins & Trainers (`bin/plugins/` <-> `bin/plugins/.disabled/`)
    scan_pair(
        &mut mods,
        &mut dual_disabled_twins,
        bin_plugins(root),
        bin_plugins(root).join(".disabled"),
        "bin\\plugins\\",
        "VISE Core",
        &["asi"],
        &|name| {
            let ascii_lowercase = name.to_ascii_lowercase();
            if ascii_lowercase == "vise-menu.asi"
                || ascii_lowercase == "vise_menu.asi"
                || ascii_lowercase.contains("kerosene")
                || ascii_lowercase.contains("menyoo")
                || ascii_lowercase.contains("trainer")
            {
                ModKind::Trainer
            } else {
                ModKind::AsiPlugin
            }
        },
    );

    // 2. Luau scripts (`bin/scripts/` <-> `bin/scripts/disabled/`)
    scan_pair(
        &mut mods,
        &mut dual_disabled_twins,
        bin_scripts(root),
        bin_scripts(root).join("disabled"),
        "bin\\scripts\\",
        "VISE Luau",
        &["luau", "lua"],
        &|_| ModKind::LuauScript,
    );

    // 3. Stream assets (`bin/mods/stream/` <-> `bin/mods/stream/.disabled/`)
    {
        let live_folder = bin_stream(root);
        let dis_folder = live_folder.join(".disabled");
        let mut live_names = BTreeSet::new();
        for record in read_dir_sorted(&live_folder) {
            let name = record.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path_result = record.path();
            if no_link(&path_result).is_err() {
                continue;
            }
            let is_folder = path_result.is_dir();
            if !is_folder && !path_result.is_file() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            live_names.insert(lower.clone());
            let (size_bytes, file_count) = measure_path(&path_result);
            let twin = dis_folder.join(&name);
            let dual_copy = twin.exists();
            if dual_copy {
                dual_disabled_twins.push((
                    name.clone(),
                    twin,
                    format!("bin\\mods\\stream\\{name}"),
                ));
            }
            mods.push(ModEntry {
                id: format!("bin\\mods\\stream\\{lower}"),
                name: name.clone(),
                kind: ModKind::StreamAsset,
                enabled: true,
                path: path_result,
                display_dir: "bin\\mods\\stream\\".into(),
                loader: "VISE VFS".into(),
                size_bytes,
                file_count,
                description: if is_folder {
                    format!("Stream override pack ({file_count} files)")
                } else {
                    "RAGE9 stream override".into()
                },
                sha256_prefix: None,
                protected: false,
                shadowed_by: None,
                dual_copy,
                is_dir: is_folder,
            });
        }
        for record in read_dir_sorted(&dis_folder) {
            let name = record.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path_result = record.path();
            if no_link(&path_result).is_err() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if live_names.contains(&lower) {
                continue;
            }
            let is_folder = path_result.is_dir();
            let (size_bytes, file_count) = measure_path(&path_result);
            mods.push(ModEntry {
                id: format!("bin\\mods\\stream\\{lower}"),
                name,
                kind: ModKind::StreamAsset,
                enabled: false,
                path: path_result,
                display_dir: "bin\\mods\\stream\\".into(),
                loader: "VISE VFS".into(),
                size_bytes,
                file_count,
                description: if is_folder {
                    format!("Stream override pack ({file_count} files)")
                } else {
                    "RAGE9 stream override".into()
                },
                sha256_prefix: None,
                protected: false,
                shadowed_by: None,
                dual_copy: false,
                is_dir: is_folder,
            });
        }
    }

    // 4. Visual add-ons (`bin/*.addon64`, `bin/*.addon` + `.disabled`) & ReShade presets
    {
        let bin = bin_dir(root);
        let mut live_addons = BTreeSet::new();
        for record in read_dir_sorted(&bin) {
            let path_result = record.path();
            if !path_result.is_file() || no_link(&path_result).is_err() {
                continue;
            }
            let name = record.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".addon64") || lower.ends_with(".addon") {
                live_addons.insert(lower.clone());
                let (size_bytes, file_count) = measure_path(&path_result);
                let twin = bin.join(format!("{name}.disabled"));
                let dual_copy = twin.is_file();
                if dual_copy {
                    dual_disabled_twins.push((name.clone(), twin, format!("bin\\{name}")));
                }
                mods.push(ModEntry {
                    id: format!("bin\\{lower}"),
                    name: name.clone(),
                    kind: ModKind::VisualAddon,
                    enabled: true,
                    path: path_result,
                    display_dir: "bin\\".into(),
                    loader: "ReShade Add-on".into(),
                    size_bytes,
                    file_count,
                    description: "ReShade / RenoDX visual add-on".into(),
                    sha256_prefix: None,
                    protected: false,
                    shadowed_by: None,
                    dual_copy,
                    is_dir: false,
                });
            }
        }
        for record in read_dir_sorted(&bin) {
            let path_result = record.path();
            if !path_result.is_file() || no_link(&path_result).is_err() {
                continue;
            }
            let name = record.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            if let Some(base) = lower.strip_suffix(".disabled")
                && (base.ends_with(".addon64") || base.ends_with(".addon"))
                && !live_addons.contains(base)
            {
                let initial = name[..name.len() - ".disabled".len()].to_string();
                let (size_bytes, file_count) = measure_path(&path_result);
                mods.push(ModEntry {
                    id: format!("bin\\{base}"),
                    name: initial,
                    kind: ModKind::VisualAddon,
                    enabled: false,
                    path: path_result,
                    display_dir: "bin\\".into(),
                    loader: "ReShade Add-on".into(),
                    size_bytes,
                    file_count,
                    description: "ReShade / RenoDX visual add-on".into(),
                    sha256_prefix: None,
                    protected: false,
                    shadowed_by: None,
                    dual_copy: false,
                    is_dir: false,
                });
            }
        }
    }
    scan_pair(
        &mut mods,
        &mut dual_disabled_twins,
        bin_reshade_presets(root),
        bin_reshade_presets(root).join(".disabled"),
        "bin\\reshade-presets\\",
        "ReShade Preset",
        &["ini"],
        &|_| ModKind::VisualAddon,
    );

    // 5. Proxy DLLs in `bin\` (`dxgi.dll`, `d3d12.dll`, `winmm.dll`, `version.dll`)
    let mut has_reshade = false;
    let mut reshade_on_dxgi = false;
    let mut has_active_dxgi_or_d3d12 = false;
    let mut has_active_winmm = false;
    {
        let bin = bin_dir(root);
        for proxy in ["dxgi.dll", "d3d12.dll", "winmm.dll", "version.dll"] {
            let alive = bin.join(proxy);
            let dis = bin.join(format!("{proxy}.disabled"));
            let (enabled, p, dual_copy) = if alive.is_file() && no_link(&alive).is_ok() {
                if dis.is_file() {
                    dual_disabled_twins.push((proxy.into(), dis.clone(), format!("bin\\{proxy}")));
                }
                (true, alive, dis.is_file())
            } else if dis.is_file() && no_link(&dis).is_ok() {
                (false, dis, false)
            } else {
                continue;
            };
            let identity = pe::inspect_file(&p)
                .map(|item| item.identity)
                .unwrap_or(pe::ProxyIdentity::None);
            if enabled {
                if proxy == "dxgi.dll" || proxy == "d3d12.dll" {
                    has_active_dxgi_or_d3d12 = true;
                    if identity == pe::ProxyIdentity::ReShade || bin.join("ReShade.ini").is_file() {
                        has_reshade = true;
                        if proxy == "dxgi.dll" && identity == pe::ProxyIdentity::ReShade {
                            reshade_on_dxgi = true;
                        }
                    }
                }
                if proxy == "winmm.dll" {
                    has_active_winmm = true;
                }
            }
            let (size_bytes, file_count) = measure_path(&p);
            let sha = sha256_prefix_12(&p);
            mods.push(ModEntry {
                id: format!("bin\\{proxy}"),
                name: proxy.into(),
                kind: ModKind::ProxyDll,
                enabled,
                path: p,
                display_dir: "bin\\".into(),
                loader: "DLL Proxy".into(),
                size_bytes,
                file_count,
                description: describe_known_mod(proxy, ModKind::ProxyDll, identity),
                sha256_prefix: sha,
                protected: false,
                shadowed_by: None,
                dual_copy,
                is_dir: false,
            });
        }
    }

    // 6. Native DLLs / ASIs in engine search order: `<root>\mods\`, `bin\mods\`, `%LOCALAPPDATA%\velo\mods\`
    let mut native_owners: BTreeMap<String, String> = BTreeMap::new();
    let mut native_folders: Vec<(PathBuf, String)> = vec![
        (root_mods(root), "mods\\".into()),
        (bin_mods(root), "bin\\mods\\".into()),
    ];
    if let Some(app_mods) = local_appdata_mods(local_app_data) {
        native_folders.push((app_mods, "%LOCALAPPDATA%\\velo\\mods\\".into()));
    }
    for (folder, label) in native_folders {
        let mut live_names = BTreeSet::new();
        for record in read_dir_sorted(&folder) {
            let path_result = record.path();
            if !path_result.is_file() || no_link(&path_result).is_err() {
                continue;
            }
            let name = record.file_name().to_string_lossy().into_owned();
            if name.starts_with("._") {
                continue;
            }
            let ext = path_result
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            if !(ext.eq_ignore_ascii_case("dll") || ext.eq_ignore_ascii_case("asi")) {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            live_names.insert(lower.clone());
            let shadowed_by = native_owners.get(&lower).cloned();
            native_owners
                .entry(lower.clone())
                .or_insert_with(|| label.clone());
            let twin = folder.join(format!("{name}.disabled"));
            let dual_copy = twin.is_file();
            if dual_copy {
                dual_disabled_twins.push((name.clone(), twin, format!("{label}{name}")));
            }
            let (size_bytes, file_count) = measure_path(&path_result);
            let category = if ext.eq_ignore_ascii_case("asi") {
                ModKind::AsiPlugin
            } else {
                ModKind::NativeDll
            };
            mods.push(ModEntry {
                id: format!("{label}{lower}"),
                name: name.clone(),
                kind: category,
                enabled: true,
                path: path_result,
                display_dir: label.clone(),
                loader: "Velo Native".into(),
                size_bytes,
                file_count,
                description: describe_known_mod(&name, category, pe::ProxyIdentity::None),
                sha256_prefix: None,
                protected: false,
                shadowed_by,
                dual_copy,
                is_dir: false,
            });
        }
        for record in read_dir_sorted(&folder) {
            let path_result = record.path();
            if !path_result.is_file() || no_link(&path_result).is_err() {
                continue;
            }
            let name = record.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            if let Some(base) = lower.strip_suffix(".disabled")
                && (base.ends_with(".dll") || base.ends_with(".asi"))
                && !live_names.contains(base)
            {
                let initial = name[..name.len() - ".disabled".len()].to_string();
                let category = if base.ends_with(".asi") {
                    ModKind::AsiPlugin
                } else {
                    ModKind::NativeDll
                };
                let (size_bytes, file_count) = measure_path(&path_result);
                mods.push(ModEntry {
                    id: format!("{label}{base}"),
                    name: initial.clone(),
                    kind: category,
                    enabled: false,
                    path: path_result,
                    display_dir: label.clone(),
                    loader: "Velo Native".into(),
                    size_bytes,
                    file_count,
                    description: describe_known_mod(&initial, category, pe::ProxyIdentity::None),
                    sha256_prefix: None,
                    protected: false,
                    shadowed_by: None,
                    dual_copy: false,
                    is_dir: false,
                });
            }
        }
    }

    // -----------------------------------------------------------------------
    // Smart Conflict Guardrails (8 rules)
    // -----------------------------------------------------------------------
    let vise_active = matches!(vise_status, ViseStatus::Active { .. });

    // 1. ViseMnkCollision: vise-mnk.asi or TrueKeys active alongside Velo native KB&M
    if config.controls.kbm_enabled {
        if let Some(mnk) = mods.iter().find(|this_mods| {
            this_mods.enabled && this_mods.name.eq_ignore_ascii_case("vise-mnk.asi")
        }) {
            conflicts.push(ModConflict {
                id: "mods.vise_mnk_collision".into(),
                kind: ConflictKind::ViseMnkCollision,
                severity: ConflictSeverity::Warning,
                title: "vise-mnk.asi conflicts with Velo KB&M".into(),
                detail: "Both VISE MnK and Velo built-in KB&M are enabled, which can cause double input or camera locks.".into(),
                fix_label: Some("Disable vise-mnk.asi".into()),
                fix: Some(ConflictFix::DisableViseMnk),
                related_mod_id: Some(mnk.id.clone()),
            });
        }
        if let Some(tk) = mods.iter().find(|this_mods| {
            this_mods.enabled && this_mods.name.to_ascii_lowercase().contains("truekeys")
        }) {
            conflicts.push(ModConflict {
                id: "mods.truekeys_mnk_collision".into(),
                kind: ConflictKind::ViseMnkCollision,
                severity: ConflictSeverity::Warning,
                title: "TrueKeys conflicts with Velo KB&M".into(),
                detail: "Running TrueKeys alongside LMB built-in KB&M causes input smoothing and forced melee.".into(),
                fix_label: Some(format!("Disable {}", tk.name)),
                fix: Some(ConflictFix::DisableMod {
                    path: tk.path.clone(),
                    name: tk.name.clone(),
                }),
                related_mod_id: Some(tk.id.clone()),
            });
        }
    }

    // 2. ExternalViceHook: standalone ViceHook.dll alongside active VISE
    if vise_active {
        for item in mods.iter().filter(|this_mods| {
            this_mods.enabled
                && this_mods.name.eq_ignore_ascii_case("vicehook.dll")
                && this_mods.display_dir != "bin\\"
        }) {
            conflicts.push(ModConflict {
                id: "mods.external_vicehook".into(),
                kind: ConflictKind::ExternalViceHook,
                severity: ConflictSeverity::Error,
                title: "Duplicate ViceHook.dll alongside VISE".into(),
                detail: "VISE already bundles ViceHook compatibility. A second ViceHook.dll can hide menu rows or crash.".into(),
                fix_label: Some("Disable External ViceHook.dll".into()),
                fix: Some(ConflictFix::DisableExternalViceHook(item.path.clone())),
                related_mod_id: Some(item.id.clone()),
            });
        }
    }

    // 3. DuplicatePlugin: same .asi/.dll enabled in multiple folders
    {
        let mut visited: BTreeMap<String, &ModEntry> = BTreeMap::new();
        for item in mods.iter().filter(|m| {
            m.enabled
                && matches!(
                    m.kind,
                    ModKind::AsiPlugin | ModKind::Trainer | ModKind::NativeDll
                )
        }) {
            let lookup_key = item.name.to_ascii_lowercase();
            if lookup_key == "vicehook.dll" {
                continue; // Handled by ExternalViceHook
            }
            if let Some(first) = visited.get(&lookup_key) {
                conflicts.push(ModConflict {
                    id: format!("mods.duplicate_plugin.{lookup_key}"),
                    kind: ConflictKind::DuplicatePlugin,
                    severity: ConflictSeverity::Warning,
                    title: format!("Duplicate mod '{}' in two folders", item.name),
                    detail: format!(
                        "Found in both '{}' and '{}'. Keep only one copy to avoid double-loading.",
                        first.display_dir, item.display_dir
                    ),
                    fix_label: Some("Keep One Copy".into()),
                    fix: Some(ConflictFix::RemoveDuplicatePlugin(item.path.clone())),
                    related_mod_id: Some(item.id.clone()),
                });
            } else {
                visited.insert(lookup_key, item);
            }
        }
    }

    // 4. ProxySlotConflict: ReShade dxgi.dll + PandaMart/OptiScaler, or winmm.dll alongside Skodar/VISE/FG
    {
        let has_pandamart = mods.iter().any(|this_mods| {
            this_mods.enabled && this_mods.name.to_ascii_lowercase().contains("pandamart")
        });
        let has_optiscaler_ini = bin_dir(root).join("OptiScaler.ini").is_file();
        if reshade_on_dxgi && (has_pandamart || has_optiscaler_ini) {
            conflicts.push(ModConflict {
                id: "mods.proxy_slot_dxgi".into(),
                kind: ConflictKind::ProxySlotConflict,
                severity: ConflictSeverity::Warning,
                title: "ReShade dxgi.dll slot conflict".into(),
                detail: "Moving ReShade from bin\\dxgi.dll to bin\\d3d12.dll avoids PandaMart phone freezes and OptiScaler clashes.".into(),
                fix_label: Some("Move ReShade to d3d12.dll".into()),
                fix: Some(ConflictFix::MoveReShadeToD3d12),
                related_mod_id: Some("bin\\dxgi.dll".into()),
            });
        }
        let skodar_or_mfg = config.graphics.frame_generator == "skodar"
            || config.graphics.mfg_unlocker != "off"
            || vise_active;
        if has_active_winmm && skodar_or_mfg {
            conflicts.push(ModConflict {
                id: "mods.proxy_slot_winmm".into(),
                kind: ConflictKind::ProxySlotConflict,
                severity: ConflictSeverity::Warning,
                title: "External bin\\winmm.dll proxy conflict".into(),
                detail: "External winmm.dll hooks conflict with Velo built-in frame generation, Skodar, or VISE.".into(),
                fix_label: Some("Disable winmm.dll".into()),
                fix: Some(ConflictFix::DisableWinmmProxy),
                related_mod_id: Some("bin\\winmm.dll".into()),
            });
        }
    }

    // 5. ForeignXinput
    if matches!(vise_status, ViseStatus::ForeignProxy) {
        conflicts.push(ModConflict {
            id: "mods.foreign_xinput".into(),
            kind: ConflictKind::ForeignXinput,
            severity: ConflictSeverity::Warning,
            title: "Foreign bin\\xinput1_4.dll detected".into(),
            detail: "A non-VISE xinput1_4.dll is in bin\\. Installing VISE will safely back it up to xinput1_4.dll.pre-vise.bak.".into(),
            fix_label: None,
            fix: None,
            related_mod_id: None,
        });
    }

    // 6. DualCopy: live + disabled twin
    for (name, twin_path, display_id) in dual_disabled_twins {
        conflicts.push(ModConflict {
            id: format!("mods.dual_copy.{}", name.to_ascii_lowercase()),
            kind: ConflictKind::DualCopy,
            severity: ConflictSeverity::Warning,
            title: format!("Dual copy of '{name}'"),
            detail: format!(
                "Both an enabled and disabled copy exist for {display_id}. Clean the disabled duplicate before toggling."
            ),
            fix_label: Some("Clean Duplicate".into()),
            fix: Some(ConflictFix::RemoveDisabledTwin(twin_path)),
            related_mod_id: Some(display_id.to_ascii_lowercase()),
        });
    }

    // 7. NeedsVise: scripts / plugins / stream assets installed while VISE is missing or paused
    let has_vise_dependent = mods.iter().any(|m| {
        m.enabled
            && matches!(
                m.kind,
                ModKind::LuauScript | ModKind::StreamAsset | ModKind::AsiPlugin | ModKind::Trainer
            )
            && m.display_dir.starts_with("bin\\")
    });
    if has_vise_dependent && !vise_active {
        let paused = matches!(vise_status, ViseStatus::Paused { .. });
        conflicts.push(ModConflict {
            id: "mods.needs_vise".into(),
            kind: ConflictKind::NeedsVise,
            severity: ConflictSeverity::Info,
            title: if paused {
                "VISE is paused — scripts & plugins won't load".into()
            } else {
                "Installed mods require VISE".into()
            },
            detail: if paused {
                "Turn VISE back ON to load your installed scripts, plugins, and stream assets.".into()
            } else {
                "Install VISE from the top card to activate your .luau scripts, .asi plugins, and stream overrides.".into()
            },
            fix_label: paused.then(|| "Enable VISE".into()),
            fix: paused.then_some(ConflictFix::EnableVise),
            related_mod_id: None,
        });
    }

    // 8. AddonNeedsReShade: bin/*.addon64 present without active dxgi.dll/d3d12.dll
    let has_addon = mods.iter().any(|this_mods| {
        this_mods.enabled
            && this_mods.kind == ModKind::VisualAddon
            && this_mods.display_dir == "bin\\"
            && (this_mods.name.to_ascii_lowercase().ends_with(".addon64")
                || this_mods.name.to_ascii_lowercase().ends_with(".addon"))
    });
    if has_addon && !has_active_dxgi_or_d3d12 {
        conflicts.push(ModConflict {
            id: "mods.addon_needs_reshade".into(),
            kind: ConflictKind::AddonNeedsReShade,
            severity: ConflictSeverity::Info,
            title: "ReShade add-on needs ReShade DX12".into(),
            detail: "Drop ReShade's dxgi.dll (or d3d12.dll) onto the launcher so your .addon64 add-on can load.".into(),
            fix_label: None,
            fix: None,
            related_mod_id: None,
        });
    }

    ModInventory {
        vise: vise_status,
        vise_menu_enabled,
        vise_rollback_version,
        mods,
        conflicts,
        has_reshade,
        has_stashed_proxies,
    }
}

/// Toggle a single mod entry ON/OFF atomically using `move_no_replace`.
pub fn toggle_mod(root: &Path, record: &ModEntry) -> Result<bool> {
    ensure!(
        !record.protected,
        "Protected VISE core file cannot be toggled individually"
    );
    clean(&record.path)?;
    ensure!(record.path.exists(), "Mod file no longer exists on disk");

    let target = match record.display_dir.as_str() {
        "bin\\scripts\\" => {
            let alive = inside(root, &PathBuf::from("bin/scripts").join(&record.name))?;
            let off = inside(
                root,
                &PathBuf::from("bin/scripts/disabled").join(&record.name),
            )?;
            if record.enabled { off } else { alive }
        }
        "bin\\plugins\\" => {
            let alive = inside(root, &PathBuf::from("bin/plugins").join(&record.name))?;
            let off = inside(
                root,
                &PathBuf::from("bin/plugins/.disabled").join(&record.name),
            )?;
            if record.enabled { off } else { alive }
        }
        "bin\\mods\\stream\\" => {
            let alive = inside(root, &PathBuf::from("bin/mods/stream").join(&record.name))?;
            let off = inside(
                root,
                &PathBuf::from("bin/mods/stream/.disabled").join(&record.name),
            )?;
            if record.enabled { off } else { alive }
        }
        "bin\\reshade-presets\\" => {
            let alive = inside(
                root,
                &PathBuf::from("bin/reshade-presets").join(&record.name),
            )?;
            let off = inside(
                root,
                &PathBuf::from("bin/reshade-presets/.disabled").join(&record.name),
            )?;
            if record.enabled { off } else { alive }
        }
        "bin\\" | "mods\\" | "bin\\mods\\" | "%LOCALAPPDATA%\\velo\\mods\\" => {
            let parent = record.path.parent().context("Missing parent directory")?;
            if record.enabled {
                parent.join(format!("{}.disabled", record.name))
            } else {
                parent.join(&record.name)
            }
        }
        display_folder => bail!("Unsupported mod folder '{display_folder}'"),
    };

    move_no_replace(&record.path, &target)?;
    Ok(!record.enabled)
}

/// Safely remove an installed mod file or pack directory (protects VISE core DLLs).
pub fn remove_mod(root: &Path, record: &ModEntry) -> Result<()> {
    ensure!(
        !record.protected,
        "Protected VISE core file cannot be removed individually"
    );
    let lower = record.name.to_ascii_lowercase();
    ensure!(
        !matches!(lower.as_str(), "xinput1_4.dll" | "vise_core.dll")
            && !(lower == "vicehook.dll" && record.display_dir == "bin\\"),
        "Use the VISE Master toggle to disable core VISE files"
    );
    clean(&record.path)?;
    // Verify containment inside root or %LOCALAPPDATA%\velo\mods
    let canon_root = root.canonicalize()?;
    let canon_target = record.path.canonicalize()?;
    let in_root = canon_target.starts_with(&canon_root);
    let in_appdata = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .and_then(|value| value.join("velo").join("mods").canonicalize().ok())
        .is_some_and(|value| canon_target.starts_with(&value));
    ensure!(
        in_root || in_appdata,
        "Refusing to delete file outside managed mod directories"
    );
    remove_path_safe(&record.path)
}

/// Execute a 1-click conflict resolution fix and return a short human-readable status note.
pub fn resolve_conflict(
    root: &Path,
    conflict: &ModConflict,
    _cfg: &mut VeloConfig,
) -> Result<String> {
    let fix = conflict
        .fix
        .as_ref()
        .context("This notice does not have an automatic fix")?;
    match fix {
        ConflictFix::DisableViseMnk => {
            let alive = inside(root, Path::new("bin/plugins/vise-mnk.asi"))?;
            let off = inside(root, Path::new("bin/plugins/.disabled/vise-mnk.asi"))?;
            if off.try_exists()? {
                remove_path_safe(&alive)?;
            } else {
                move_no_replace(&alive, &off)?;
            }
            Ok("Disabled vise-mnk.asi".into())
        }
        ConflictFix::DisableMod {
            path: file_path,
            name,
        } => {
            clean(file_path)?;
            let target = file_path
                .parent()
                .context("Missing parent")?
                .join(format!("{name}.disabled"));
            move_no_replace(file_path, &target)?;
            Ok(format!("Disabled {name}"))
        }
        ConflictFix::DisableExternalViceHook(file_path) => {
            clean(file_path)?;
            let target = file_path
                .parent()
                .context("Missing parent")?
                .join("ViceHook.dll.disabled");
            if target.try_exists()? {
                remove_path_safe(file_path)?;
            } else {
                move_no_replace(file_path, &target)?;
            }
            Ok("Disabled duplicate ViceHook.dll".into())
        }
        ConflictFix::RemoveDuplicatePlugin(file_path) => {
            clean(file_path)?;
            let name = file_path
                .file_name()
                .map(|item| item.to_string_lossy().into_owned())
                .unwrap_or_else(|| "duplicate".into());
            let target = file_path
                .parent()
                .context("Missing parent")?
                .join(format!("{name}.disabled"));
            if target.try_exists()? {
                remove_path_safe(file_path)?;
            } else {
                move_no_replace(file_path, &target)?;
            }
            Ok(format!("Disabled duplicate copy of {name}"))
        }
        ConflictFix::MoveReShadeToD3d12 => {
            let source = inside(root, Path::new("bin/dxgi.dll"))?;
            let target = inside(root, Path::new("bin/d3d12.dll"))?;
            move_no_replace(&source, &target)?;
            Ok("Moved ReShade to bin\\d3d12.dll".into())
        }
        ConflictFix::DisableWinmmProxy => {
            let source = inside(root, Path::new("bin/winmm.dll"))?;
            let target = inside(root, Path::new("bin/winmm.dll.disabled"))?;
            move_no_replace(&source, &target)?;
            Ok("Disabled bin\\winmm.dll".into())
        }
        ConflictFix::RemoveDisabledTwin(twin_path) => {
            clean(twin_path)?;
            remove_path_safe(twin_path)?;
            Ok("Cleaned disabled duplicate copy".into())
        }
        ConflictFix::EnableVise => {
            vise::toggle_vise_master(root, true)?;
            Ok("VISE enabled".into())
        }
    }
}

/// Stash `bin\{dxgi,d3d12,winmm}.dll` into `mods\.clean-session-stash\` for a Clean Launch session.
pub fn stash_proxies_for_clean_launch(root: &Path) -> Result<Vec<String>> {
    let bin = inside(root, Path::new("bin"))?;
    let mut located = Vec::new();
    for &name in CLEAN_STASH_PROXIES {
        let join_result = bin.join(name);
        if join_result.is_file() && no_link(&join_result).is_ok() {
            located.push(name.to_string());
        }
    }
    if located.is_empty() {
        return Ok(Vec::new());
    }

    ensure_mods_dirs(root)?;
    let stash = inside(root, Path::new("mods/.clean-session-stash"))?;
    fs::create_dir_all(&stash)?;
    no_link(&stash)?;

    let mut moved = Vec::new();
    for name in &located {
        safe_name(name)?;
        let source = bin.join(name);
        let target = stash.join(name);
        if let Err(error) = move_no_replace(&source, &target) {
            // Roll back any already-moved proxies on partial failure
            for previous in &moved {
                let _ = move_no_replace(&stash.join(previous), &bin.join(previous));
            }
            return Err(error);
        }
        moved.push(name.clone());
    }

    let manifest = CleanStashManifest {
        pid: process::id(),
        files: moved.clone(),
    };
    atomic(
        &stash.join("manifest.json"),
        &serde_json::to_vec(&manifest)?,
    )?;
    Ok(moved)
}

/// Restore any proxies parked in `mods\.clean-session-stash\` back to `bin\` (idempotent & crash-safe).
pub fn restore_stashed_proxies(root: &Path) -> Result<Vec<String>> {
    let stash = inside(root, Path::new("mods/.clean-session-stash"))?;
    if !stash.try_exists()? || !stash.is_dir() {
        return Ok(Vec::new());
    }
    no_link(&stash)?;
    let bin = inside(root, Path::new("bin"))?;
    fs::create_dir_all(&bin)?;
    no_link(&bin)?;

    let mut restored = Vec::new();
    let mut left_behind = false;
    for &name in CLEAN_STASH_PROXIES {
        let source = stash.join(name);
        if !source.is_file() {
            continue;
        }
        let target = bin.join(name);
        if target.try_exists()? {
            left_behind = true;
            continue;
        }
        move_no_replace(&source, &target)?;
        restored.push(name.to_string());
    }

    if !left_behind {
        let _ = remove_path_safe(&stash.join("manifest.json"));
        let _ = fs::remove_dir(&stash);
    }
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_detects_conflicts_and_resolves_them() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("bin/plugins"))?;
        fs::create_dir_all(root.join("mods"))?;

        // Install VISE
        let zip = vise::build_synthetic_vise_zip("0.8.0", false);
        let mut config = VeloConfig::default();
        config.mods.vise_auto_disable_mnk = false; // keep vise-mnk.asi active to trigger collision
        vise::install_vise_from_zip_bytes(root, &zip, None, &config)?;

        // Drop conflicting duplicate ViceHook.dll in mods/, winmm.dll in bin/, ReShade dxgi.dll + PandaMart.asi
        fs::write(
            root.join("mods/ViceHook.dll"),
            pe::synthetic_pe(0x8664, true, b"vh"),
        )?;
        fs::write(
            root.join("bin/winmm.dll"),
            pe::synthetic_pe(0x8664, true, b"winmm"),
        )?;
        fs::write(root.join("bin/dxgi.dll"), pe::synthetic_reshade_dll())?;
        fs::write(
            root.join("bin/plugins/PandaMart.asi"),
            pe::synthetic_pe(0x8664, true, b"pm"),
        )?;
        // Duplicate plugin in two folders
        fs::write(
            root.join("bin/plugins/overkill.asi"),
            pe::synthetic_pe(0x8664, true, b"ok"),
        )?;
        fs::write(
            root.join("mods/overkill.asi"),
            pe::synthetic_pe(0x8664, true, b"ok"),
        )?;

        let inv = scan(root, &config, None);
        assert!(inv.vise_active());
        assert!(inv.has_reshade);
        assert!(
            inv.conflicts
                .iter()
                .any(|conflict| conflict.kind == ConflictKind::ViseMnkCollision)
        );
        assert!(
            inv.conflicts
                .iter()
                .any(|conflict| conflict.kind == ConflictKind::ExternalViceHook)
        );
        assert!(
            inv.conflicts
                .iter()
                .any(|conflict| conflict.kind == ConflictKind::DuplicatePlugin)
        );
        assert!(
            inv.conflicts
                .iter()
                .any(|conflict| conflict.id == "mods.proxy_slot_dxgi")
        );
        assert!(
            inv.conflicts
                .iter()
                .any(|conflict| conflict.id == "mods.proxy_slot_winmm")
        );

        // Resolve every fixable conflict
        for conflict in &inv.conflicts {
            if conflict.fix.is_some() {
                resolve_conflict(root, conflict, &mut config)?;
            }
        }
        let later = scan(root, &config, None);
        assert!(
            later.conflicts.is_empty(),
            "Expected 0 conflicts after auto-fix, got: {:?}",
            later.conflicts
        );
        assert!(root.join("bin/d3d12.dll").is_file());
        assert!(!root.join("bin/dxgi.dll").exists());
        assert!(root.join("bin/winmm.dll.disabled").is_file());
        Ok(())
    }

    #[test]
    fn clean_launch_stash_and_restore_round_trips_safely() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("bin"))?;
        fs::write(root.join("bin/dxgi.dll"), b"reshade-bytes")?;
        fs::write(root.join("bin/winmm.dll"), b"winmm-bytes")?;

        let moved = stash_proxies_for_clean_launch(root)?;
        assert_eq!(moved, vec!["dxgi.dll", "winmm.dll"]);
        assert!(!root.join("bin/dxgi.dll").exists());
        assert!(!root.join("bin/winmm.dll").exists());
        assert!(root.join("mods/.clean-session-stash/dxgi.dll").is_file());

        let restored = restore_stashed_proxies(root)?;
        assert_eq!(restored, vec!["dxgi.dll", "winmm.dll"]);
        assert_eq!(fs::read(root.join("bin/dxgi.dll"))?, b"reshade-bytes");
        assert_eq!(fs::read(root.join("bin/winmm.dll"))?, b"winmm-bytes");
        assert!(!root.join("mods/.clean-session-stash").exists());
        Ok(())
    }

    #[test]
    fn toggle_and_remove_mod_respect_no_replace_and_protection() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("bin/scripts"))?;
        fs::write(root.join("bin/scripts/test.luau"), b"print(1)")?;

        let config = VeloConfig::default();
        let inv = scan(root, &config, None);
        let record = inv
            .mods
            .iter()
            .find(|this_mods| this_mods.name == "test.luau")
            .unwrap();
        assert!(record.enabled);

        assert!(!toggle_mod(root, record)?);
        assert!(root.join("bin/scripts/disabled/test.luau").is_file());

        let inv2 = scan(root, &config, None);
        let entry2 = inv2
            .mods
            .iter()
            .find(|this_mods| this_mods.name == "test.luau")
            .unwrap();
        assert!(!entry2.enabled);
        assert!(toggle_mod(root, entry2)?);
        assert!(root.join("bin/scripts/test.luau").is_file());

        let inv3 = scan(root, &config, None);
        let entry3 = inv3
            .mods
            .iter()
            .find(|this_mods| this_mods.name == "test.luau")
            .unwrap();
        remove_mod(root, entry3)?;
        assert!(!root.join("bin/scripts/test.luau").exists());
        Ok(())
    }
}
