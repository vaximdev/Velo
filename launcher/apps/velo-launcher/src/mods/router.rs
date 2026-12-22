//! Universal Smart Auto-Router for drag-and-drop and "+ Add Mod..." imports.
//!
//! Routes VISE bundles, `.luau`/`.lua` scripts, `.asi` plugins, RAGE9 stream overrides,
//! `.addon64` ReShade add-ons, ReShade presets, `dxgi.dll` (with `d3d12.dll` alias when
//! occupied), standalone x64 `.dll`s, and multi-mod `.zip`/folder trees safely while
//! rejecting protected engine files, 32-bit DLLs, Zip-Slip, symlinks, installers, and
//! any path inside `game_dir`.

use super::{
    ImportSummary, InstalledItem, ModKind, bin_dir, bin_mods, bin_plugins, bin_reshade_presets,
    bin_scripts, bin_stream, ensure_mods_dirs, pe, remove_path_safe, root_mods, safe_name,
    safe_rel_path, vise,
};
use crate::{atomic, clean, inside, no_link};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};
use velo_settings::velo_config::VeloConfig;

pub const MAX_MOD_ZIP_ENTRIES: usize = 4_000;
pub const MAX_MOD_ZIP_EXTRACTED_BYTES: u64 = 2 << 30; // 2 GiB (large .ztd texture packs)

const STREAM_EXTS: &[&str] = &[
    "zdr", "ztd", "zft", "zcd", "zdd", "zbn", "zmap", "ztyp", "zmt", "mrf", "meta", "ymt", "pso",
];
const COMPANION_EXTS: &[&str] = &["ini", "json", "toml", "cfg", "txt"];
const INSTALLER_EXTS: &[&str] = &["exe", "bat", "cmd", "msi", "ps1", "vbs"];
const VFS_MOUNTS: &[&str] = &["common", "platform", "g", "update"];

pub fn is_stream_ext(ext: &str) -> bool {
    STREAM_EXTS
        .iter()
        .any(|stream_ext| stream_ext.eq_ignore_ascii_case(ext))
}

fn is_installer_ext(ext: &str) -> bool {
    INSTALLER_EXTS
        .iter()
        .any(|installer_ext| installer_ext.eq_ignore_ascii_case(ext))
}

fn is_companion_ext(ext: &str) -> bool {
    COMPANION_EXTS
        .iter()
        .any(|companion_ext| companion_ext.eq_ignore_ascii_case(ext))
}

/// Hard-reject protected engine, runtime, GPU SDK, and proxy filenames.
pub fn protected_engine_reason(file_name: &str) -> Option<&'static str> {
    let lower = file_name.to_ascii_lowercase();
    if (lower.starts_with("velo") && lower.ends_with(".exe"))
        || lower == "play gta vi.exe"
        || lower == "velo-launcher.exe"
    {
        return Some("Cannot replace protected engine or launcher executables");
    }
    if matches!(
        lower.as_str(),
        "sdl3.dll" | "d3d12core.dll" | "d3d12sdklayers.dll"
    ) || lower.starts_with("nvngx_")
        || lower.starts_with("sl.")
        || lower.starts_with("amd_ags")
    {
        return Some("Cannot overwrite protected engine or GPU SDK runtime DLLs");
    }
    if lower == "vise_core.dll" {
        return Some("Drop the full VISE Runner Bundle .zip instead of a loose vise_core.dll");
    }
    if lower == "xinput1_4.dll" {
        return Some(
            "Use the VISE installer on the Mods tab instead of dropping a loose xinput1_4.dll",
        );
    }
    if lower == "winmm.dll" {
        return Some(
            "Blocked loose winmm.dll proxy (conflicts with built-in frame generation and Skodar)",
        );
    }
    None
}

fn reject_if_inside_game_dir(file_path: &Path, config: &VeloConfig) -> Result<()> {
    let raw_value = config.meta.game_dir.trim();
    if raw_value.is_empty() {
        return Ok(());
    }
    let game_folder = Path::new(raw_value);
    let canon_game = game_folder.canonicalize().ok();
    let canon_in = file_path.canonicalize().ok();
    if let (Some(g), Some(p)) = (&canon_game, &canon_in) {
        ensure!(
            !p.starts_with(g),
            "Refusing to touch files inside your game folder ({}). Keep mods inside the launcher folder.",
            game_folder.display()
        );
    } else if file_path.starts_with(game_folder) {
        bail!(
            "Refusing to touch files inside your game folder ({}). Keep mods inside the launcher folder.",
            game_folder.display()
        );
    }
    Ok(())
}

fn vise_is_active(root: &Path) -> bool {
    let xinput = bin_dir(root).join("xinput1_4.dll");
    xinput.is_file()
        && (pe::is_vise_xinput_proxy(&xinput)
            || (bin_dir(root).join("vise_core.dll").is_file()
                && bin_dir(root).join("vise-bundle.json").is_file()))
}

fn is_reshade_preset_bytes(raw_bytes: &[u8]) -> bool {
    let contents = String::from_utf8_lossy(&raw_bytes[..raw_bytes.len().min(65536)]);
    contents.contains("Techniques=") || contents.contains("PreprocessorDefinitions=")
}

/// Ensure `[ADDON]` `LoadFromDllMain=...` in `<root>/bin/ReShade.ini` lists `addon_name`
/// whenever `bin/ReShade.ini` already exists.
pub fn ensure_reshade_addon_entry(root: &Path, addon_name: &str) -> Result<bool> {
    let ini = inside(root, Path::new("bin/ReShade.ini"))?;
    if !ini.is_file() {
        return Ok(false);
    }
    let raw_value = fs::read_to_string(&ini)?;
    let mut lines: Vec<String> = raw_value.lines().map(ToOwned::to_owned).collect();
    let mut in_addon = false;
    let mut addon_header_index: Option<usize> = None;
    let mut load_line_index: Option<usize> = None;

    for (index, text_line) in lines.iter().enumerate() {
        let trimmed = text_line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_addon = trimmed.eq_ignore_ascii_case("[ADDON]");
            if in_addon {
                addon_header_index = Some(index);
            }
            continue;
        }
        if in_addon
            && let Some((k, _)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("LoadFromDllMain")
        {
            load_line_index = Some(index);
            break;
        }
    }

    if let Some(index) = load_line_index {
        let (_, value) = lines[index].split_once('=').unwrap_or(("", ""));
        let mut items: Vec<String> = value
            .split(',')
            .map(|this_item| this_item.trim().to_string())
            .filter(|this_item| !this_item.is_empty())
            .collect();
        if items
            .iter()
            .any(|item| item.eq_ignore_ascii_case(addon_name))
        {
            return Ok(false);
        }
        items.push(addon_name.to_string());
        lines[index] = format!("LoadFromDllMain={}", items.join(","));
    } else if let Some(h_index) = addon_header_index {
        lines.insert(h_index + 1, format!("LoadFromDllMain={addon_name}"));
    } else {
        if !lines.is_empty() && !lines.last().unwrap().is_empty() {
            lines.push(String::new());
        }
        lines.push("[ADDON]".into());
        lines.push(format!("LoadFromDllMain={addon_name}"));
    }

    let mut output = lines.join("\n");
    output.push('\n');
    atomic(&ini, output.as_bytes())?;
    Ok(true)
}

fn sanitize_slug(contents: &str) -> String {
    let mut slug = String::new();
    for character in contents.chars() {
        if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
            slug.push(character);
        } else if character.is_whitespace() || character == '.' {
            if !slug.ends_with('-') {
                slug.push('-');
            }
        }
    }
    let trimmed = slug.trim_matches(['-', '_', '.']).to_string();
    if trimmed.is_empty() || safe_name(&trimmed).is_err() {
        "stream-pack".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn check_duplicate_asi_elsewhere(root: &Path, asi_name: &str) -> Result<()> {
    for folder in [root_mods(root), bin_mods(root)] {
        if !folder.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&folder) {
            for item in entries.flatten() {
                if item
                    .file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(asi_name)
                {
                    bail!(
                        "'{asi_name}' is already installed in '{}'. Remove or disable the existing copy first so it is not loaded twice.",
                        folder
                            .file_name()
                            .map(|this_item| this_item.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    );
                }
            }
        }
    }
    Ok(())
}

struct RollbackGuard {
    created: Vec<PathBuf>,
    committed: bool,
}

impl RollbackGuard {
    fn new() -> Self {
        Self {
            created: Vec::new(),
            committed: false,
        }
    }
    fn track(&mut self, file_path: PathBuf) {
        self.created.push(file_path);
    }
    fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for RollbackGuard {
    fn drop(&mut self) {
        if !self.committed {
            for item in self.created.iter().rev() {
                let _ = remove_path_safe(item);
            }
        }
    }
}

fn write_routed_file(
    root: &Path,
    relative_dest: &Path,
    raw_bytes: &[u8],
    lock_guard: &mut RollbackGuard,
) -> Result<String> {
    let clean_relative = safe_rel_path(relative_dest)?;
    let target = inside(root, &clean_relative)?;
    let existed = target.try_exists()?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
        no_link(parent)?;
    }
    atomic(&target, raw_bytes)?;
    if !existed {
        lock_guard.track(target);
    }
    Ok(clean_relative.to_string_lossy().replace('\\', "/"))
}

fn route_dxgi_bytes(
    root: &Path,
    raw_bytes: &[u8],
    lock_guard: &mut RollbackGuard,
    summary: &mut ImportSummary,
) -> Result<()> {
    let details = pe::validate_x64_dll_bytes(raw_bytes)?;
    let dxgi_target = inside(root, Path::new("bin/dxgi.dll"))?;
    let d3d12_target = inside(root, Path::new("bin/d3d12.dll"))?;

    if details.identity == pe::ProxyIdentity::ReShade {
        if !dxgi_target.try_exists()? || pe::is_reshade_dll(&dxgi_target) {
            let relative =
                write_routed_file(root, Path::new("bin/dxgi.dll"), raw_bytes, lock_guard)?;
            summary.installed.push(InstalledItem {
                name: "dxgi.dll".into(),
                kind: ModKind::ProxyDll,
                dest_rel: relative,
                enabled: true,
            });
            return Ok(());
        }
        // bin/dxgi.dll is occupied by a non-ReShade proxy (e.g., OptiScaler):
        // install ReShade cleanly as safe alias `bin/d3d12.dll`!
        ensure!(
            !d3d12_target.try_exists()? || pe::is_reshade_dll(&d3d12_target),
            "Both bin\\dxgi.dll and bin\\d3d12.dll are already occupied by other proxies"
        );
        let relative = write_routed_file(root, Path::new("bin/d3d12.dll"), raw_bytes, lock_guard)?;
        summary.warnings.push(
            "bin\\dxgi.dll is already in use — installed ReShade as safe alias bin\\d3d12.dll"
                .into(),
        );
        summary.installed.push(InstalledItem {
            name: "d3d12.dll".into(),
            kind: ModKind::ProxyDll,
            dest_rel: relative,
            enabled: true,
        });
        return Ok(());
    }

    // Non-ReShade dxgi.dll (e.g., OptiScaler): refuse to silently overwrite an existing proxy
    ensure!(
        !dxgi_target.try_exists()?,
        "bin\\dxgi.dll already exists. Disable or move ReShade to d3d12.dll before installing another dxgi.dll proxy."
    );
    let relative = write_routed_file(root, Path::new("bin/dxgi.dll"), raw_bytes, lock_guard)?;
    summary.installed.push(InstalledItem {
        name: "dxgi.dll".into(),
        kind: ModKind::ProxyDll,
        dest_rel: relative,
        enabled: true,
    });
    Ok(())
}

fn route_single_file_bytes(
    root: &Path,
    file_name: &str,
    raw_bytes: &[u8],
    vise_active: bool,
    from_multi_archive: bool,
    lock_guard: &mut RollbackGuard,
    summary: &mut ImportSummary,
) -> Result<Option<PathBuf>> {
    safe_name(file_name)?;
    let lower = file_name.to_ascii_lowercase();
    let ext = Path::new(file_name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if is_installer_ext(&ext) {
        if from_multi_archive {
            summary.warnings.push(format!(
                "Skipped installer '{file_name}' (never auto-executed for safety)"
            ));
            return Ok(None);
        }
        bail!(
            "Refusing to install executable/script '{file_name}'. Extract or inspect third-party installers manually."
        );
    }

    // Special case: duplicate ViceHook.dll or xinput1_4.dll inside a multi-mod archive when VISE is active
    if from_multi_archive && vise_active && (lower == "vicehook.dll" || lower == "xinput1_4.dll") {
        summary.warnings.push(format!(
            "Skipped bundled '{file_name}' because VISE already provides built-in ViceHook compatibility"
        ));
        return Ok(None);
    }

    if lower == "dxgi.dll" {
        route_dxgi_bytes(root, raw_bytes, lock_guard, summary)?;
        return Ok(Some(PathBuf::from("bin")));
    }

    if lower == "d3d12.dll" {
        let details = pe::validate_x64_dll_bytes(raw_bytes)?;
        ensure!(
            details.identity == pe::ProxyIdentity::ReShade,
            "Only PE-verified ReShade d3d12.dll proxies may be installed to bin\\d3d12.dll"
        );
        let relative = write_routed_file(root, Path::new("bin/d3d12.dll"), raw_bytes, lock_guard)?;
        summary.installed.push(InstalledItem {
            name: "d3d12.dll".into(),
            kind: ModKind::ProxyDll,
            dest_rel: relative,
            enabled: true,
        });
        return Ok(Some(PathBuf::from("bin")));
    }

    if lower == "vicehook.dll" {
        pe::validate_x64_dll_bytes(raw_bytes)?;
        if vise_active {
            bail!(
                "VISE already includes built-in ViceHook compatibility; drop your .asi plugins directly."
            );
        }
        let relative =
            write_routed_file(root, Path::new("mods/ViceHook.dll"), raw_bytes, lock_guard)?;
        summary.warnings.push(
            "Installed standalone ViceHook.dll to mods\\ (installing VISE is recommended for full compatibility)"
                .into(),
        );
        summary.installed.push(InstalledItem {
            name: "ViceHook.dll".into(),
            kind: ModKind::NativeDll,
            dest_rel: relative,
            enabled: true,
        });
        return Ok(Some(PathBuf::from("mods")));
    }

    if let Some(reason) = protected_engine_reason(file_name) {
        bail!("{reason} ('{file_name}')");
    }

    match ext.as_str() {
        "luau" | "lua" => {
            let dest_relative = PathBuf::from("bin/scripts").join(file_name);
            let relative = write_routed_file(root, &dest_relative, raw_bytes, lock_guard)?;
            if !vise_active {
                summary.needs_vise_hint = true;
            }
            summary.installed.push(InstalledItem {
                name: file_name.to_string(),
                kind: ModKind::LuauScript,
                dest_rel: relative,
                enabled: true,
            });
            Ok(Some(PathBuf::from("bin/scripts")))
        }
        "asi" => {
            pe::validate_x64_dll_bytes(raw_bytes)?;
            check_duplicate_asi_elsewhere(root, file_name)?;
            let dest_relative = PathBuf::from("bin/plugins").join(file_name);
            let relative = write_routed_file(root, &dest_relative, raw_bytes, lock_guard)?;
            if !vise_active {
                summary.needs_vise_hint = true;
            }
            summary.installed.push(InstalledItem {
                name: file_name.to_string(),
                kind: ModKind::AsiPlugin,
                dest_rel: relative,
                enabled: true,
            });
            Ok(Some(PathBuf::from("bin/plugins")))
        }
        "addon64" | "addon" => {
            pe::validate_x64_dll_bytes(raw_bytes)?;
            let dest_relative = PathBuf::from("bin").join(file_name);
            let relative = write_routed_file(root, &dest_relative, raw_bytes, lock_guard)?;
            let _ = ensure_reshade_addon_entry(root, file_name);
            summary.installed.push(InstalledItem {
                name: file_name.to_string(),
                kind: ModKind::VisualAddon,
                dest_rel: relative,
                enabled: true,
            });
            Ok(Some(PathBuf::from("bin")))
        }
        "dll" => {
            pe::validate_x64_dll_bytes(raw_bytes)?;
            let dest_relative = PathBuf::from("mods").join(file_name);
            let relative = write_routed_file(root, &dest_relative, raw_bytes, lock_guard)?;
            summary.installed.push(InstalledItem {
                name: file_name.to_string(),
                kind: ModKind::NativeDll,
                dest_rel: relative,
                enabled: true,
            });
            Ok(Some(PathBuf::from("mods")))
        }
        "ini" if is_reshade_preset_bytes(raw_bytes) => {
            let dest_relative = PathBuf::from("bin/reshade-presets").join(file_name);
            let relative = write_routed_file(root, &dest_relative, raw_bytes, lock_guard)?;
            summary.installed.push(InstalledItem {
                name: file_name.to_string(),
                kind: ModKind::VisualAddon,
                dest_rel: relative,
                enabled: true,
            });
            Ok(Some(PathBuf::from("bin/reshade-presets")))
        }
        another if is_stream_ext(another) => {
            let dest_relative = PathBuf::from("bin/mods/stream").join(file_name);
            let relative = write_routed_file(root, &dest_relative, raw_bytes, lock_guard)?;
            if !vise_active {
                summary.needs_vise_hint = true;
            }
            summary.installed.push(InstalledItem {
                name: file_name.to_string(),
                kind: ModKind::StreamAsset,
                dest_rel: relative,
                enabled: true,
            });
            Ok(Some(PathBuf::from("bin/mods/stream")))
        }
        _ => {
            if from_multi_archive {
                Ok(None)
            } else {
                bail!(
                    "Unsupported file type '{file_name}'. Drop .zip, .luau, .lua, .asi, .dll, .addon64, ReShade preset .ini, or RAGE9 stream assets."
                );
            }
        }
    }
}

fn route_structured_entries(
    root: &Path,
    pack_label: &str,
    entries: &[(PathBuf, Vec<u8>)],
    vise_active: bool,
    lock_guard: &mut RollbackGuard,
    summary: &mut ImportSummary,
) -> Result<()> {
    // 1. Optional single wrapper directory unwrap (skip if top dir is a known mod subtree)
    let mut top_folders = BTreeSet::new();
    let mut all_have_top = !entries.is_empty();
    for (relative, _) in entries {
        let mut comps = relative.components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(first)), Some(_)) => {
                top_folders.insert(first.to_string_lossy().into_owned());
            }
            _ => all_have_top = false,
        }
    }
    let strip_top = if all_have_top && top_folders.len() == 1 {
        let cand = top_folders.into_iter().next().unwrap();
        let lower = cand.to_ascii_lowercase();
        let keep = matches!(
            lower.as_str(),
            "scripts"
                | "plugins"
                | "mods"
                | "lib"
                | "reshade-presets"
                | "common"
                | "platform"
                | "g"
                | "update"
        );
        (!keep).then_some(cand)
    } else {
        None
    };

    let mut normalized: Vec<(PathBuf, Vec<u8>)> = Vec::with_capacity(entries.len());
    for (relative, payload) in entries {
        let mut file_path = relative.as_path();
        if let Some(top) = &strip_top
            && let Ok(stripped) = file_path.strip_prefix(top)
        {
            file_path = stripped;
        }
        if let Ok(stripped) = file_path.strip_prefix("bin") {
            file_path = stripped;
        }
        if file_path.as_os_str().is_empty() {
            continue;
        }
        normalized.push((safe_rel_path(file_path)?, payload.clone()));
    }

    // Count loose stream assets to decide whether to group them in `bin/mods/stream/<pack-slug>/`
    let loose_stream_count = normalized
        .iter()
        .filter(|(p, _)| {
            p.components().count() == 1
                && p.extension()
                    .and_then(|value| value.to_str())
                    .is_some_and(is_stream_ext)
        })
        .count();
    let pack_slug = sanitize_slug(pack_label);

    // First pass: route primary files and recognized subtrees, recording stem -> target dir for companions
    let mut stem_folders: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut deferred_companions: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut stream_pack_added = false;

    for (relative, payload) in &normalized {
        let pieces: Vec<String> = relative
            .components()
            .filter_map(|item| match item {
                Component::Normal(normal) => Some(normal.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        if pieces.is_empty() {
            continue;
        }
        let first_lower = pieces[0].to_ascii_lowercase();
        let file_name = pieces.last().unwrap();
        let ext = Path::new(file_name)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if is_installer_ext(&ext) {
            summary.warnings.push(format!(
                "Skipped installer '{file_name}' inside '{pack_label}' (never auto-executed for safety)"
            ));
            continue;
        }

        // Skip duplicate ViceHook.dll / xinput1_4.dll inside multi-file zips when VISE is active
        if vise_active
            && (file_name.eq_ignore_ascii_case("vicehook.dll")
                || file_name.eq_ignore_ascii_case("xinput1_4.dll"))
        {
            summary.warnings.push(format!(
                "Skipped bundled '{file_name}' from '{pack_label}' (VISE provides built-in ViceHook support)"
            ));
            continue;
        }

        // Check protected engine files anywhere inside archive
        if !file_name.eq_ignore_ascii_case("dxgi.dll")
            && !file_name.eq_ignore_ascii_case("d3d12.dll")
            && let Some(reason) = protected_engine_reason(file_name)
        {
            bail!("{reason} ('{file_name}' inside '{pack_label}')");
        }

        // Recognized subtrees
        if first_lower == "scripts" && pieces.len() >= 2 {
            let dest_relative = PathBuf::from("bin").join(relative);
            let positioned = write_routed_file(root, &dest_relative, payload, lock_guard)?;
            if matches!(ext.as_str(), "luau" | "lua") {
                if !vise_active {
                    summary.needs_vise_hint = true;
                }
                summary.installed.push(InstalledItem {
                    name: file_name.clone(),
                    kind: ModKind::LuauScript,
                    dest_rel: positioned,
                    enabled: true,
                });
            }
            continue;
        }
        if first_lower == "lib" && pieces.len() >= 2 && matches!(ext.as_str(), "luau" | "lua") {
            let dest_relative = PathBuf::from("bin/scripts").join(relative);
            let positioned = write_routed_file(root, &dest_relative, payload, lock_guard)?;
            if !vise_active {
                summary.needs_vise_hint = true;
            }
            summary.installed.push(InstalledItem {
                name: format!("lib/{file_name}"),
                kind: ModKind::LuauScript,
                dest_rel: positioned,
                enabled: true,
            });
            continue;
        }
        if first_lower == "plugins" && pieces.len() >= 2 {
            if ext == "asi" {
                pe::validate_x64_dll_bytes(payload)?;
                check_duplicate_asi_elsewhere(root, file_name)?;
            }
            let dest_relative = PathBuf::from("bin").join(relative);
            let positioned = write_routed_file(root, &dest_relative, payload, lock_guard)?;
            if ext == "asi" {
                if !vise_active {
                    summary.needs_vise_hint = true;
                }
                summary.installed.push(InstalledItem {
                    name: file_name.clone(),
                    kind: ModKind::AsiPlugin,
                    dest_rel: positioned,
                    enabled: true,
                });
            }
            continue;
        }
        if first_lower == "reshade-presets" && pieces.len() >= 2 {
            let dest_relative = PathBuf::from("bin").join(relative);
            let positioned = write_routed_file(root, &dest_relative, payload, lock_guard)?;
            summary.installed.push(InstalledItem {
                name: file_name.clone(),
                kind: ModKind::VisualAddon,
                dest_rel: positioned,
                enabled: true,
            });
            continue;
        }
        if VFS_MOUNTS.contains(&first_lower.as_str()) && pieces.len() >= 2 {
            let dest_relative = PathBuf::from("bin/mods").join(relative);
            let positioned = write_routed_file(root, &dest_relative, payload, lock_guard)?;
            if !vise_active {
                summary.needs_vise_hint = true;
            }
            if !stream_pack_added {
                summary.installed.push(InstalledItem {
                    name: pieces[0].clone(),
                    kind: ModKind::StreamAsset,
                    dest_rel: positioned,
                    enabled: true,
                });
                stream_pack_added = true;
            }
            continue;
        }
        if first_lower == "mods" && pieces.len() >= 2 {
            let second_lower = pieces[1].to_ascii_lowercase();
            if second_lower == "stream" || VFS_MOUNTS.contains(&second_lower.as_str()) {
                let dest_relative = PathBuf::from("bin").join(relative);
                let positioned = write_routed_file(root, &dest_relative, payload, lock_guard)?;
                if !vise_active {
                    summary.needs_vise_hint = true;
                }
                if !stream_pack_added {
                    summary.installed.push(InstalledItem {
                        name: pack_slug.clone(),
                        kind: ModKind::StreamAsset,
                        dest_rel: positioned,
                        enabled: true,
                    });
                    stream_pack_added = true;
                }
            } else {
                // `<root>/mods/<rest>` native DLL / mod subtree
                if matches!(ext.as_str(), "dll" | "asi") {
                    pe::validate_x64_dll_bytes(payload)?;
                }
                let positioned = write_routed_file(root, relative, payload, lock_guard)?;
                if matches!(ext.as_str(), "dll" | "asi") {
                    summary.installed.push(InstalledItem {
                        name: file_name.clone(),
                        kind: if ext == "asi" {
                            ModKind::AsiPlugin
                        } else {
                            ModKind::NativeDll
                        },
                        dest_rel: positioned,
                        enabled: true,
                    });
                }
            }
            continue;
        }

        // Flat / root-level files inside the archive or folder
        if pieces.len() == 1 {
            if is_stream_ext(&ext) && loose_stream_count > 1 {
                let dest_relative = PathBuf::from("bin/mods/stream")
                    .join(&pack_slug)
                    .join(file_name);
                let positioned = write_routed_file(root, &dest_relative, payload, lock_guard)?;
                if !vise_active {
                    summary.needs_vise_hint = true;
                }
                if !stream_pack_added {
                    summary.installed.push(InstalledItem {
                        name: pack_slug.clone(),
                        kind: ModKind::StreamAsset,
                        dest_rel: positioned,
                        enabled: true,
                    });
                    stream_pack_added = true;
                }
                continue;
            }
            if is_companion_ext(&ext) && !(ext == "ini" && is_reshade_preset_bytes(payload)) {
                deferred_companions.push((relative.clone(), payload.clone()));
                continue;
            }
            if let Some(folder) = route_single_file_bytes(
                root,
                file_name,
                payload,
                vise_active,
                true,
                lock_guard,
                summary,
            )? && let Some(stem) = Path::new(file_name)
                .file_stem()
                .and_then(|value| value.to_str())
            {
                stem_folders.insert(stem.to_ascii_lowercase(), folder);
            }
            continue;
        }

        // Nested files in an unrecognized folder: if stream assets, route under `bin/mods/stream/<pack-slug>/...`
        if is_stream_ext(&ext) {
            let dest_relative = PathBuf::from("bin/mods/stream")
                .join(&pack_slug)
                .join(relative);
            let positioned = write_routed_file(root, &dest_relative, payload, lock_guard)?;
            if !vise_active {
                summary.needs_vise_hint = true;
            }
            if !stream_pack_added {
                summary.installed.push(InstalledItem {
                    name: pack_slug.clone(),
                    kind: ModKind::StreamAsset,
                    dest_rel: positioned,
                    enabled: true,
                });
                stream_pack_added = true;
            }
        }
    }

    // Co-place companion config files matching an installed mod stem
    for (relative, payload) in deferred_companions {
        let Some(name) = relative.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let stem = Path::new(name)
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if let Some(target_folder) = stem_folders.get(&stem) {
            let _ = write_routed_file(root, &target_folder.join(name), &payload, lock_guard)?;
        }
    }

    Ok(())
}

fn read_zip_entries(zip_path: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let file = fs::File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(file).context("Invalid or corrupt .zip archive")?;
    ensure!(
        archive.len() <= MAX_MOD_ZIP_ENTRIES,
        "Archive contains too many files ({} > {MAX_MOD_ZIP_ENTRIES})",
        archive.len()
    );
    let mut total = 0u64;
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let mut record = archive.by_index(index)?;
        ensure!(
            !record
                .unix_mode()
                .is_some_and(|value| (value & 0o170000) == 0o120000),
            "Refusing symlink inside .zip archive"
        );
        if !record.is_file() {
            continue;
        }
        let relative = record
            .enclosed_name()
            .context("Refusing unsafe path (Zip-Slip) inside .zip archive")?;
        let clean_relative = safe_rel_path(&relative)?;
        let size = record.size();
        total = total.saturating_add(size);
        ensure!(
            total <= MAX_MOD_ZIP_EXTRACTED_BYTES,
            "Archive extracted size exceeds safety limit (2 GiB)"
        );
        let mut buffer = Vec::with_capacity(size.min(4 << 20) as usize);
        let copied = (&mut record).take(size + 1).read_to_end(&mut buffer)?;
        ensure!(
            copied as u64 == size,
            "Corrupt or mismatched entry size in .zip archive"
        );
        entries.push((clean_relative, buffer));
    }
    Ok(entries)
}

fn read_folder_entries(
    folder: &Path,
    base: &Path,
    output: &mut Vec<(PathBuf, Vec<u8>)>,
    total: &mut u64,
) -> Result<()> {
    no_link(folder)?;
    for record in fs::read_dir(folder)? {
        let record = record?;
        let path_result = record.path();
        no_link(&path_result)?;
        let ft = record.file_type()?;
        if ft.is_dir() {
            read_folder_entries(&path_result, base, output, total)?;
        } else if ft.is_file() {
            ensure!(
                output.len() < MAX_MOD_ZIP_ENTRIES,
                "Folder contains too many files"
            );
            let relative = safe_rel_path(path_result.strip_prefix(base)?)?;
            let length = record.metadata()?.len();
            *total = total.saturating_add(length);
            ensure!(
                *total <= MAX_MOD_ZIP_EXTRACTED_BYTES,
                "Folder exceeds safety size limit"
            );
            output.push((relative, fs::read(&path_result)?));
        }
    }
    Ok(())
}

/// Smart Auto-Router entry point for dropped or selected mod files, folders, and `.zip` archives.
pub fn import_paths(root: &Path, paths: &[PathBuf], cfg: &VeloConfig) -> Result<ImportSummary> {
    ensure!(!paths.is_empty(), "No files selected to import");
    ensure_mods_dirs(root)?;

    let mut summary = ImportSummary::default();
    let mut lock_guard = RollbackGuard::new();
    let mut vise_active = vise_is_active(root);

    // Split standalone companion configs so they co-locate with sibling mods in the same drop batch
    let mut primaries = Vec::new();
    let mut batch_companions = Vec::new();
    for file_path in paths {
        reject_if_inside_game_dir(file_path, cfg)?;
        clean(file_path)?;
        no_link(file_path)?;
        let md = fs::symlink_metadata(file_path)
            .with_context(|| format!("Cannot read '{}'", file_path.display()))?;
        if md.is_file()
            && let Some(ext) = file_path.extension().and_then(|value| value.to_str())
            && is_companion_ext(ext)
        {
            // Keep ReShade preset .ini in primaries so standalone preset drop works directly
            if ext.eq_ignore_ascii_case("ini")
                && let Ok(second) = fs::read(file_path)
                && is_reshade_preset_bytes(&second)
            {
                primaries.push(file_path.clone());
                continue;
            }
            batch_companions.push(file_path.clone());
            continue;
        }
        primaries.push(file_path.clone());
    }

    let mut stem_folders: BTreeMap<String, PathBuf> = BTreeMap::new();

    for primary in &primaries {
        let md = fs::symlink_metadata(primary)?;
        if md.is_dir() {
            let label = primary
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("mod-pack");
            safe_name(label)?;
            let mut entries = Vec::new();
            let mut total = 0u64;
            read_folder_entries(primary, primary, &mut entries, &mut total)?;
            route_structured_entries(
                root,
                label,
                &entries,
                vise_active,
                &mut lock_guard,
                &mut summary,
            )?;
            continue;
        }

        let name = primary
            .file_name()
            .and_then(|value| value.to_str())
            .context("Invalid mod filename")?;
        safe_name(name)?;
        let ext = primary
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if ext == "zip" {
            if vise::is_vise_bundle_zip(primary) {
                let resource = vise::install_vise_from_zip(root, primary, cfg)?;
                summary.vise_installed_version = Some(resource.version.clone());
                summary.installed.push(InstalledItem {
                    name: format!("VISE v{}", resource.version),
                    kind: ModKind::Trainer,
                    dest_rel: "bin/xinput1_4.dll".into(),
                    enabled: true,
                });
                vise_active = true;
                continue;
            }
            let pack_label = primary
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("mod-pack");
            let entries = read_zip_entries(primary)?;
            route_structured_entries(
                root,
                pack_label,
                &entries,
                vise_active,
                &mut lock_guard,
                &mut summary,
            )?;
            continue;
        }

        let raw_bytes = fs::read(primary)?;
        if let Some(folder) = route_single_file_bytes(
            root,
            name,
            &raw_bytes,
            vise_active,
            false,
            &mut lock_guard,
            &mut summary,
        )? && let Some(stem) = Path::new(name).file_stem().and_then(|value| value.to_str())
        {
            stem_folders.insert(stem.to_ascii_lowercase(), folder);
        }
    }

    // Co-place companion files from the same drop batch
    for batch_companion in &batch_companions {
        let name = batch_companion
            .file_name()
            .and_then(|value| value.to_str())
            .context("Invalid companion filename")?;
        safe_name(name)?;
        let stem = Path::new(name)
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if let Some(target_folder) = stem_folders.get(&stem) {
            let raw_bytes = fs::read(batch_companion)?;
            write_routed_file(root, &target_folder.join(name), &raw_bytes, &mut lock_guard)?;
        } else if primaries.is_empty() {
            bail!(
                "Standalone config file '{name}' must be dropped together with its mod (or be a ReShade preset .ini)"
            );
        }
    }

    // Touch dirs list helper usage so no unused warnings on platforms
    let _ = (bin_scripts, bin_plugins, bin_stream, bin_reshade_presets);

    ensure!(
        !summary.installed.is_empty() || !summary.warnings.is_empty(),
        "No supported mod files found in the selected items"
    );

    lock_guard.commit();
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    #[test]
    fn router_handles_all_mod_types_and_companions() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("install");
        let drop_folder = tempdir_result.path().join("drop");
        fs::create_dir_all(root.join("bin"))?;
        fs::create_dir_all(&drop_folder)?;
        fs::write(
            root.join("bin/ReShade.ini"),
            "[GENERAL]\nPerformanceMode=0\n",
        )?;

        let config = VeloConfig::default();

        // 1. Luau script + companion .ini
        let luau = drop_folder.join("sprint.luau");
        let luau_ini = drop_folder.join("sprint.ini");
        fs::write(&luau, b"print('sprint')")?;
        fs::write(&luau_ini, b"speed=2\n")?;
        let s1 = import_paths(&root, &[luau, luau_ini], &config)?;
        assert!(root.join("bin/scripts/sprint.luau").is_file());
        assert!(root.join("bin/scripts/sprint.ini").is_file());
        assert!(s1.needs_vise_hint);

        // 2. x64 ASI plugin
        let asi = drop_folder.join("overkill.asi");
        fs::write(&asi, pe::synthetic_pe(0x8664, true, b"overkill"))?;
        import_paths(&root, &[asi], &config)?;
        assert!(root.join("bin/plugins/overkill.asi").is_file());

        // 3. Standalone x64 DLL -> <root>/mods/
        let library = drop_folder.join("villain_fps.dll");
        fs::write(&library, pe::synthetic_pe(0x8664, true, b"fps"))?;
        import_paths(&root, &[library], &config)?;
        assert!(root.join("mods/villain_fps.dll").is_file());

        // 4. ReShade .addon64 -> bin/ + patches ReShade.ini [ADDON]
        let addon = drop_folder.join("hdr-velo.addon64");
        fs::write(&addon, pe::synthetic_pe(0x8664, true, b"renodx"))?;
        import_paths(&root, &[addon], &config)?;
        assert!(root.join("bin/hdr-velo.addon64").is_file());
        let rs_ini = fs::read_to_string(root.join("bin/ReShade.ini"))?;
        assert!(rs_ini.contains("[ADDON]"));
        assert!(rs_ini.contains("LoadFromDllMain=hdr-velo.addon64"));

        // 5. ReShade preset .ini -> bin/reshade-presets/
        let preset = drop_folder.join("lightroom.ini");
        fs::write(&preset, b"Techniques=Lightroom@Lightroom.fx\n")?;
        import_paths(&root, &[preset], &config)?;
        assert!(root.join("bin/reshade-presets/lightroom.ini").is_file());

        // 6. Stream asset -> bin/mods/stream/
        let ztd = drop_folder.join("custom_car.ztd");
        fs::write(&ztd, b"RAGE9STREAM")?;
        import_paths(&root, &[ztd], &config)?;
        assert!(root.join("bin/mods/stream/custom_car.ztd").is_file());

        // 7. ReShade dxgi.dll when dxgi.dll is occupied by OptiScaler -> installs as d3d12.dll alias!
        fs::write(
            root.join("bin/dxgi.dll"),
            pe::synthetic_pe(0x8664, true, b"OptiScaler"),
        )?;
        let rs_dxgi = drop_folder.join("dxgi.dll");
        fs::write(&rs_dxgi, pe::synthetic_reshade_dll())?;
        let s_rs = import_paths(&root, &[rs_dxgi], &config)?;
        assert!(root.join("bin/d3d12.dll").is_file());
        assert!(
            s_rs.warnings
                .iter()
                .any(|warning| warning.contains("d3d12.dll"))
        );

        // 8. VISE Runner Bundle ZIP auto-delegates to vise installer
        let vise_zip = drop_folder.join("VISE-Runner-Bundle-0.8.0-windows-x64.zip");
        fs::write(&vise_zip, vise::build_synthetic_vise_zip("0.8.0", false))?;
        let s_vise = import_paths(&root, &[vise_zip], &config)?;
        assert_eq!(s_vise.vise_installed_version.as_deref(), Some("0.8.0"));
        assert!(root.join("bin/xinput1_4.dll").is_file());
        Ok(())
    }

    #[test]
    fn router_rejects_protected_x86_zipslip_game_dir_and_installers() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("install");
        let game_folder = tempdir_result.path().join("game");
        let drop_folder = tempdir_result.path().join("drop");
        fs::create_dir_all(root.join("bin"))?;
        fs::create_dir_all(&game_folder)?;
        fs::create_dir_all(&drop_folder)?;

        let mut config = VeloConfig::default();
        config.meta.game_dir = game_folder.to_string_lossy().into_owned();

        // Reject path inside game_dir
        let in_game = game_folder.join("cool.luau");
        fs::write(&in_game, b"hi")?;
        assert!(import_paths(&root, &[in_game], &config).is_err());

        // Reject 32-bit x86 DLL
        let x86 = drop_folder.join("old32.dll");
        fs::write(&x86, pe::synthetic_pe(0x014C, true, b"x86"))?;
        assert!(
            format!("{:#}", import_paths(&root, &[x86], &config).unwrap_err()).contains("32-bit")
        );

        // Reject protected engine files
        for name in ["SDL3.dll", "D3D12Core.dll", "nvngx_dlss.dll", "velo.exe"] {
            let join_result = drop_folder.join(name);
            fs::write(&join_result, pe::synthetic_pe(0x8664, true, b"bad"))?;
            assert!(
                import_paths(&root, &[join_result], &config).is_err(),
                "{name} should fail"
            );
        }

        // Reject Zip-Slip archive
        let slip = drop_folder.join("evil.zip");
        {
            let mut buffer = Cursor::new(Vec::new());
            let mut zip_writer = zip::ZipWriter::new(&mut buffer);
            let opts = zip::write::SimpleFileOptions::default();
            zip_writer.start_file("../escape.luau", opts)?;
            zip_writer.write_all(b"evil")?;
            zip_writer.finish()?;
            fs::write(&slip, buffer.into_inner())?;
        }
        assert!(import_paths(&root, &[slip], &config).is_err());

        // Multi-mod ZIP with .bat installer warns & skips .bat while installing valid .luau
        let multi = drop_folder.join("pack.zip");
        {
            let mut buffer = Cursor::new(Vec::new());
            let mut zip_writer = zip::ZipWriter::new(&mut buffer);
            let opts = zip::write::SimpleFileOptions::default();
            zip_writer.start_file("wrapper/Install.bat", opts)?;
            zip_writer.write_all(b"@echo off\n")?;
            zip_writer.start_file("wrapper/scripts/lib/helper.luau", opts)?;
            zip_writer.write_all(b"return {}\n")?;
            zip_writer.finish()?;
            fs::write(&multi, buffer.into_inner())?;
        }
        let import_paths_result = import_paths(&root, &[multi], &config)?;
        assert!(root.join("bin/scripts/lib/helper.luau").is_file());
        assert!(!root.join("Install.bat").exists());
        assert!(
            import_paths_result
                .warnings
                .iter()
                .any(|warning| warning.contains("Install.bat"))
        );

        Ok(())
    }
}
