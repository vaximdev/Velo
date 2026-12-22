//! Safe save discovery, NTFS junction/symlink deduplication, automatic timestamped backups,
//! and folder / `.zip` save import without clobbering `velo.toml`.

use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::Component;
use std::time::UNIX_EPOCH;

const PICK_GAME_FIRST: &str = "Select your game folder first, then import saves";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSource {
    pub path: PathBuf,
    pub label: String,
    pub slot_count: usize,
    pub total_bytes: u64,
    pub modified_unix: u64,
    pub is_zip: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportResult {
    pub backup_dir: Option<PathBuf>,
    pub copied_files: usize,
    pub skipped_existing: usize,
    pub total_bytes: u64,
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

/// Compute a canonical filesystem identity string to deduplicate NTFS junctions,
/// symlinks, and duplicate paths pointing to the same real directory (GTAHub PR #12).
pub fn canonical_identity(file_path: &Path) -> Result<String> {
    let canon = file_path.canonicalize()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let md = fs::metadata(&canon)?;
        Ok(format!("unix:{}:{}", md.dev(), md.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::*};
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let mut opts = fs::OpenOptions::new();
        opts.read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        if let Ok(f) = opts.open(&canon) {
            let mut details = BY_HANDLE_FILE_INFORMATION::default();
            if unsafe {
                GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut details).is_ok()
            } {
                return Ok(format!(
                    "win:{}:{}:{}",
                    details.dwVolumeSerialNumber, details.nFileIndexHigh, details.nFileIndexLow
                ));
            }
        }
        Ok(canon.to_string_lossy().to_ascii_lowercase())
    }
}

fn summarize_dir(folder: &Path) -> (usize, u64, u64) {
    let mut total = 0usize;
    let mut raw_bytes = 0u64;
    let mut newest = 0u64;
    let mut stack = vec![folder.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for record in entries.flatten() {
            let path_result = record.path();
            let Ok(ft) = record.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(path_result);
            } else if ft.is_file()
                && let Ok(md) = record.metadata()
            {
                total += 1;
                raw_bytes = raw_bytes.saturating_add(md.len());
                if let Ok(mtime) = md.modified()
                    && let Ok(d) = mtime.duration_since(UNIX_EPOCH)
                {
                    newest = newest.max(d.as_secs());
                }
            }
        }
    }
    (total, raw_bytes, newest)
}

fn summarize_zip(file_path: &Path) -> Option<(usize, u64, u64)> {
    let file = fs::File::open(file_path).ok()?;
    let md = file.metadata().ok()?;
    let modified = md
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |value| value.as_secs());
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let mut total = 0usize;
    let mut raw_bytes = 0u64;
    for index in 0..archive.len() {
        let Ok(record) = archive.by_index(index) else {
            continue;
        };
        if record.is_file() {
            total += 1;
            raw_bytes = raw_bytes.saturating_add(record.size());
        }
    }
    (total > 0).then_some((total, raw_bytes, modified))
}

fn push_candidate(
    file_path: PathBuf,
    label: String,
    visited: &mut BTreeSet<String>,
    save_sources: &mut Vec<SaveSource>,
) {
    let Ok(ident) = canonical_identity(&file_path) else {
        return;
    };
    if !visited.insert(ident) {
        return;
    }
    if file_path.is_file()
        && file_path
            .extension()
            .is_some_and(|value| value.eq_ignore_ascii_case("zip"))
    {
        if let Some((slot_count, total_bytes, modified_unix)) = summarize_zip(&file_path) {
            save_sources.push(SaveSource {
                path: file_path,
                label,
                slot_count,
                total_bytes,
                modified_unix,
                is_zip: true,
            });
        }
    } else if file_path.is_dir() {
        let (slot_count, total_bytes, modified_unix) = summarize_dir(&file_path);
        if slot_count > 0 {
            save_sources.push(SaveSource {
                path: file_path,
                label,
                slot_count,
                total_bytes,
                modified_unix,
                is_zip: false,
            });
        }
    }
}

/// Discover save sources across sibling Velo/runner installs (`../velo-*`, etc.),
/// `%LOCALAPPDATA%`, and caller-supplied extra folders or `.zip` archives.
/// Strictly deduplicates NTFS junctions and symlinks and excludes `root`'s own active saves.
pub fn discover_save_sources(
    root: &Path,
    title_id: &str,
    extra_roots: &[PathBuf],
) -> Result<Vec<SaveSource>> {
    let local = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    discover_save_sources_in(root, title_id, extra_roots, local.as_deref())
}

fn discover_save_sources_in(
    root: &Path,
    title_id: &str,
    extra_roots: &[PathBuf],
    local: Option<&Path>,
) -> Result<Vec<SaveSource>> {
    let mut visited = BTreeSet::new();
    // Exclude active save folder (and its canonical target) from discovery results
    let active_saves = root.join(format!("data/{title_id}/saves"));
    if active_saves.exists()
        && let Ok(identifier) = canonical_identity(&active_saves)
    {
        visited.insert(identifier);
    }
    let active_slot = root.join(discover::saves_rel(title_id));
    if active_slot.exists()
        && let Ok(identifier) = canonical_identity(&active_slot)
    {
        visited.insert(identifier);
    }

    let mut output = Vec::new();

    let collect_runner_saves = |runner_root: &Path,
                                label: String,
                                visited: &mut BTreeSet<String>,
                                save_sources: &mut Vec<SaveSource>| {
        if title_id != discover::UNSET_TITLE_ID {
            let option = runner_root.join(format!("data/{title_id}/saves"));
            if option.is_dir() {
                push_candidate(option, label, visited, save_sources);
                return;
            }
        }
        let data_folder = runner_root.join("data");
        if data_folder.is_dir() {
            for (thread_id, saves_folder) in titled_saves(&data_folder) {
                if (title_id == discover::UNSET_TITLE_ID && thread_id != discover::UNSET_TITLE_ID)
                    || thread_id.eq_ignore_ascii_case(title_id)
                {
                    push_candidate(saves_folder, label.clone(), visited, save_sources);
                }
            }
        }
    };

    // 1. Sibling installs under root.parent()
    if let Some(parent) = root.parent()
        && let Ok(entries) = fs::read_dir(parent)
    {
        for record in entries.flatten() {
            let path_result = record.path();
            if path_result == root || !path_result.is_dir() {
                continue;
            }
            let folder_name = record.file_name().to_string_lossy().into_owned();
            collect_runner_saves(
                &path_result,
                format!("Sibling install ({folder_name})"),
                &mut visited,
                &mut output,
            );
        }
    }

    // 2. %LOCALAPPDATA% known runner locations
    if let Some(local) = local {
        for sub in [
            "velo",
            "larp",
            "larp-more-better",
            "LarpMoreBetter",
            "larp-epoch3-frontier",
            "larp-vodka",
            "Dilih",
        ] {
            collect_runner_saves(
                &local.join(sub),
                format!("AppData ({sub})"),
                &mut visited,
                &mut output,
            );
        }
    }

    // 3. Explicit user-chosen folders or .zip archives
    for extra in extra_roots {
        let label = extra
            .file_name()
            .map(|item| item.to_string_lossy().into_owned())
            .unwrap_or_else(|| extra.display().to_string());
        if extra.is_dir() {
            let nested = extra.join(format!("data/{title_id}/saves"));
            if nested.is_dir() {
                push_candidate(nested, label, &mut visited, &mut output);
                continue;
            }
        }
        push_candidate(extra.clone(), label, &mut visited, &mut output);
    }

    output.sort_by(|first, second| {
        second
            .modified_unix
            .cmp(&first.modified_unix)
            .then_with(|| first.path.cmp(&second.path))
    });
    Ok(output)
}

fn copy_tree_no_links(
    source: &Path,
    target: &Path,
    merge: bool,
    copied: &mut usize,
    skipped: &mut usize,
    raw_bytes: &mut u64,
) -> Result<()> {
    fs::create_dir_all(target)?;
    for record in fs::read_dir(source)? {
        let record = record?;
        let name = record.file_name();
        let name_text = name.to_string_lossy();
        // Never copy or clobber velo.toml or cache folders!
        if name_text.eq_ignore_ascii_case("velo.toml") || name_text.eq_ignore_ascii_case("cache") {
            continue;
        }
        let sp = record.path();
        let ft = record.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let dp = target.join(&name);
        if ft.is_dir() {
            copy_tree_no_links(&sp, &dp, merge, copied, skipped, raw_bytes)?;
        } else if ft.is_file() {
            if merge && dp.exists() {
                *skipped += 1;
                continue;
            }
            *raw_bytes = raw_bytes.saturating_add(fs::copy(&sp, &dp)?);
            *copied += 1;
        }
    }
    Ok(())
}

/// Create an automatic timestamped backup under `data/<title_id>/save-backups/<YYYYMMDD-HHMMSS>/`
/// before any save import or merge.
pub fn backup_saves(root: &Path, title_id: &str) -> Result<Option<PathBuf>> {
    backup_saves_with_prefix(root, title_id, "")
}

/// Create a timestamped backup under `data/<title_id>/save-backups/<prefix><YYYYMMDD-HHMMSS>/`.
pub fn backup_saves_with_prefix(
    root: &Path,
    title_id: &str,
    prefix: &str,
) -> Result<Option<PathBuf>> {
    ensure!(discover::valid_title_id(title_id), "Invalid title ID");
    let saves_folder = inside(root, Path::new(&format!("data/{title_id}/saves")))?;
    if !saves_folder.try_exists()? || !saves_folder.is_dir() {
        return Ok(None);
    }
    let (total, _, _) = summarize_dir(&saves_folder);
    if total == 0 {
        return Ok(None);
    }
    let backups_root = inside(root, Path::new(&format!("data/{title_id}/save-backups")))?;
    fs::create_dir_all(&backups_root)?;
    let slug = format!("{prefix}{}", timestamp_slug());
    let mut target = backups_root.join(&slug);
    let mut n = 1u32;
    while target.exists() {
        target = backups_root.join(format!("{slug}-{n}"));
        n += 1;
    }
    let (mut copied, mut skipped, mut raw_bytes) = (0, 0, 0);
    copy_tree_no_links(
        &saves_folder,
        &target,
        false,
        &mut copied,
        &mut skipped,
        &mut raw_bytes,
    )?;
    Ok(Some(target))
}

/// Returns `true` if a backup directory starting with `prefix` already exists for `title_id`.
pub fn has_backup_with_prefix(root: &Path, title_id: &str, prefix: &str) -> bool {
    list_backups(root, title_id).is_ok_and(|folders| {
        folders.iter().any(|folder| {
            folder
                .file_name()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.starts_with(prefix))
        })
    })
}

/// Safely import saves from either a directory or a `.zip` archive into `data/<title_id>/saves/`.
/// Always creates an automatic timestamped backup first and NEVER touches `velo.toml`.
pub fn import_saves(
    root: &Path,
    title_id: &str,
    source: &Path,
    merge: bool,
) -> Result<ImportResult> {
    let saves_relative = import_destination(title_id)?;
    let target_saves = inside(root, &saves_relative)?;
    if !is_zip(source) {
        ensure!(
            source.is_dir(),
            "Save source must be a directory or .zip archive"
        );
        let picked = source.canonicalize()?;
        let layout = dir_layout(&picked, title_id)?;
        let origin = layout.from.canonicalize()?;
        ensure!(
            origin.starts_with(&picked),
            "Saves in this folder link outside it. Select the real saves folder"
        );
        let target = match &layout.keep {
            Some(name) => inside(root, &saves_relative.join(name))?,
            None => target_saves,
        };
        return import_dir(root, title_id, &origin, &target, merge);
    }
    let backup_folder = backup_saves(root, title_id)?;
    fs::create_dir_all(&target_saves)?;

    let mut copied_files = 0usize;
    let mut skipped_existing = 0usize;
    let mut total_bytes = 0u64;

    let file = fs::File::open(source)?;
    let mut archive = zip::ZipArchive::new(file)?;
    for index in 0..archive.len() {
        let record = archive.by_index(index)?;
        if !record.is_file() {
            continue;
        }
        let Some(relative) = record.enclosed_name() else {
            bail!("Refusing unsafe zip entry path");
        };
        // Never allow velo.toml or cache components in save archive
        if relative.components().any(|item| {
            let string_lossy = item.as_os_str().to_string_lossy();
            string_lossy.eq_ignore_ascii_case("velo.toml")
                || string_lossy.eq_ignore_ascii_case("cache")
        }) {
            continue;
        }
        // If zip entries have leading data/<id>/saves/ or saves/, strip it cleanly
        let stripped = strip_save_prefix(&relative, title_id);
        let target = inside(&target_saves, &stripped)?;
        if merge && target.exists() {
            skipped_existing += 1;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut buffer = Vec::new();
        record.take(64 << 20).read_to_end(&mut buffer)?;
        atomic(&target, &buffer)?;
        total_bytes = total_bytes.saturating_add(buffer.len() as u64);
        copied_files += 1;
    }

    Ok(ImportResult {
        backup_dir: backup_folder,
        copied_files,
        skipped_existing,
        total_bytes,
    })
}

fn import_destination(title_id: &str) -> Result<PathBuf> {
    ensure!(discover::valid_title_id(title_id), "Invalid title ID");
    ensure!(title_id != discover::UNSET_TITLE_ID, PICK_GAME_FIRST);
    Ok(PathBuf::from(format!("data/{title_id}/saves")))
}

fn import_dir(
    root: &Path,
    title_id: &str,
    file_path: &Path,
    target: &Path,
    merge: bool,
) -> Result<ImportResult> {
    ensure_apart(file_path, target)?;
    let mut result = ImportResult {
        backup_dir: backup_saves(root, title_id)?,
        ..Default::default()
    };
    copy_tree_no_links(
        file_path,
        target,
        merge,
        &mut result.copied_files,
        &mut result.skipped_existing,
        &mut result.total_bytes,
    )?;
    Ok(result)
}

fn ensure_apart(file_path: &Path, target: &Path) -> Result<()> {
    let existing = target
        .ancestors()
        .find(|item| item.exists())
        .context("Save destination is unavailable")?;
    let anchor = existing.canonicalize()?;
    let target_exists = existing == target;
    ensure!(
        !(target_exists && canonical_identity(&anchor)? == canonical_identity(file_path)?),
        "Source and destination save folders are the same directory"
    );
    ensure!(
        !anchor.starts_with(file_path),
        "This folder contains the launcher's own saves. Select the folder that holds the saves to import"
    );
    ensure!(
        !(target_exists && file_path.starts_with(&anchor)),
        "These saves are already in the launcher's save folder"
    );
    Ok(())
}

struct DirLayout {
    from: PathBuf,
    keep: Option<OsString>,
    title: Option<String>,
}

fn is_zip(file_path: &Path) -> bool {
    file_path.is_file()
        && file_path
            .extension()
            .is_some_and(|value| value.eq_ignore_ascii_case("zip"))
}

fn named(file_path: &Path, name: &str) -> bool {
    file_path
        .file_name()
        .is_some_and(|value| value.eq_ignore_ascii_case(name))
}

fn hex_name(file_path: &Path, length: usize) -> Option<String> {
    let name = file_path.file_name()?.to_str()?;
    (name.len() == length && name.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| name.to_ascii_uppercase())
}

fn child_dirs(folder: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<_> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|record| record.path())
        .filter(|file_path| file_path.is_dir())
        .collect();
    folders.sort();
    folders
}

fn child_dir(folder: &Path, name: &str) -> Option<PathBuf> {
    child_dirs(folder)
        .into_iter()
        .find(|file_path| named(file_path, name))
}

fn titled_saves(folder: &Path) -> Vec<(String, PathBuf)> {
    child_dirs(folder)
        .into_iter()
        .filter_map(|file_path| Some((hex_name(&file_path, 8)?, child_dir(&file_path, "saves")?)))
        .collect()
}

fn pick_title(
    mut located: Vec<(String, PathBuf)>,
    desired: &str,
) -> Result<Option<(String, PathBuf)>> {
    if let Some(i) = located
        .iter()
        .position(|(identifier, _)| identifier.eq_ignore_ascii_case(desired))
    {
        return Ok(Some(located.swap_remove(i)));
    }
    ensure!(
        located.len() <= 1,
        "This folder has saves for more than one game. Select one data\\<TitleId> folder"
    );
    Ok(located.pop())
}

fn title_above(saves: &Path) -> Option<String> {
    hex_name(saves.parent()?, 8)
}

fn dir_layout(picked: &Path, desired: &str) -> Result<DirLayout> {
    let payload = child_dir(picked, "data");
    let titled = titled_saves(payload.as_deref().unwrap_or(picked));
    if let Some((identifier, origin)) = pick_title(titled, desired)? {
        return Ok(DirLayout {
            from: origin,
            keep: None,
            title: Some(identifier),
        });
    }
    ensure!(
        payload.is_none(),
        "No saves found under data in this folder"
    );
    if let Some(origin) = child_dir(picked, "saves") {
        return Ok(DirLayout {
            from: origin,
            keep: None,
            title: hex_name(picked, 8).filter(|identifier| identifier != discover::UNSET_TITLE_ID),
        });
    }
    // Unwrap a single outer archive/backup wrapper folder (e.g., `backup/Velo-v0.6.3/data/<ID>/saves/...`)
    // so picking an extracted archive root never double-nests `data/<ID>/saves/...`.
    let folders = child_dirs(picked);
    if folders.len() == 1
        && fs::read_dir(picked)
            .into_iter()
            .flatten()
            .flatten()
            .all(|item| item.file_type().is_ok_and(|ft| ft.is_dir()))
    {
        let only = &folders[0];
        if child_dir(only, "data").is_some()
            || child_dir(only, "saves").is_some()
            || !titled_saves(only).is_empty()
        {
            return dir_layout(only, desired);
        }
    }
    let saves_above = picked.parent().filter(|parent| named(parent, "saves"));
    let holds_slots = child_dirs(picked)
        .iter()
        .any(|file_path| hex_name(file_path, 16).is_some());
    if hex_name(picked, 16).is_some() || (saves_above.is_some() && !holds_slots) {
        return Ok(DirLayout {
            from: picked.to_path_buf(),
            keep: picked.file_name().map(OsStr::to_os_string),
            title: saves_above.and_then(title_above),
        });
    }
    Ok(DirLayout {
        from: picked.to_path_buf(),
        keep: None,
        title: if named(picked, "saves") {
            title_above(picked)
        } else {
            None
        },
    })
}

fn zip_title_ids(file_path: &Path) -> Option<BTreeSet<String>> {
    let mut archive = zip::ZipArchive::new(fs::File::open(file_path).ok()?).ok()?;
    let mut ids = BTreeSet::new();
    for index in 0..archive.len() {
        let record = archive.by_index(index).ok()?;
        let Some(relative) = record.enclosed_name() else {
            continue;
        };
        let pieces = normal_parts(&relative);
        for idx in 0..pieces.len() {
            if idx + 3 < pieces.len()
                && pieces[idx].eq_ignore_ascii_case("data")
                && pieces[idx + 2].eq_ignore_ascii_case("saves")
                && let Some(identifier) = hex_name(Path::new(pieces[idx + 1]), 8)
            {
                ids.insert(identifier);
                break;
            }
            if idx + 2 < pieces.len()
                && pieces[idx + 1].eq_ignore_ascii_case("saves")
                && let Some(identifier) = hex_name(Path::new(pieces[idx]), 8)
            {
                ids.insert(identifier);
                break;
            }
        }
    }
    Some(ids)
}

pub fn infer_title_id(source: &Path) -> Option<String> {
    let title = if is_zip(source) {
        let mut ids = zip_title_ids(source)?;
        (ids.len() == 1).then(|| ids.pop_first()).flatten()
    } else {
        let picked = source.canonicalize().ok()?;
        dir_layout(&picked, discover::UNSET_TITLE_ID).ok()?.title
    };
    title.filter(|identifier| identifier != discover::UNSET_TITLE_ID)
}

pub fn import_title_id(current: &str, source: &Path) -> Result<String> {
    if current != discover::UNSET_TITLE_ID {
        return Ok(current.to_owned());
    }
    infer_title_id(source).context(PICK_GAME_FIRST)
}

fn normal_parts(relative: &Path) -> Vec<&OsStr> {
    relative
        .components()
        .filter_map(|item| match item {
            Component::Normal(normal) => Some(normal),
            _ => None,
        })
        .collect()
}

fn strip_save_prefix(relative: &Path, _title_id: &str) -> PathBuf {
    let pieces = normal_parts(relative);
    // Unwrap `<optional-wrapper>/data/<8-hex>/saves/...`, `<optional-wrapper>/<8-hex>/saves/...`,
    // or `<optional-wrapper>/saves/...` so zip imports never double-nest `data/<ID>/saves/...`.
    for index in (0..pieces.len()).rev() {
        if pieces[index].eq_ignore_ascii_case("saves") && index + 1 < pieces.len() {
            return pieces[index + 1..].iter().collect();
        }
    }
    pieces.iter().collect()
}

pub fn list_backups(root: &Path, title_id: &str) -> Result<Vec<PathBuf>> {
    ensure!(discover::valid_title_id(title_id), "Invalid title ID");
    let backups_root = inside(root, Path::new(&format!("data/{title_id}/save-backups")))?;
    if !backups_root.try_exists()? {
        return Ok(Vec::new());
    }
    let mut folders = Vec::new();
    for record in fs::read_dir(&backups_root)? {
        let record = record?;
        if record.file_type()?.is_dir() {
            folders.push(record.path());
        }
    }
    folders.sort();
    folders.reverse();
    Ok(folders)
}

pub fn restore_backup(root: &Path, title_id: &str, backup_folder: &Path) -> Result<ImportResult> {
    ensure!(discover::valid_title_id(title_id), "Invalid title ID");
    let backups_root =
        inside(root, Path::new(&format!("data/{title_id}/save-backups")))?.canonicalize()?;
    let canon_b = backup_folder.canonicalize()?;
    ensure!(
        canon_b.parent() == Some(backups_root.as_path()),
        "Backup must reside under data/{title_id}/save-backups"
    );
    let target_saves = inside(root, &import_destination(title_id)?)?;
    import_dir(root, title_id, &canon_b, &target_saves, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const TID: &str = "1234ABCD";
    const XUID: &str = "0009000000000001";

    fn seed(saves: &Path) -> Result<()> {
        fs::create_dir_all(saves.join(XUID).join("default"))?;
        fs::write(saves.join(XUID).join("slot1.sav"), b"slot-one")?;
        fs::write(saves.join(XUID).join("default/blob.bin"), b"blob")?;
        Ok(())
    }

    fn files(folder: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut located = BTreeMap::new();
        let mut waiting = vec![folder.to_path_buf()];
        while let Some(current) = waiting.pop() {
            for record in fs::read_dir(&current)? {
                let file_path = record?.path();
                if file_path.is_dir() {
                    waiting.push(file_path);
                } else {
                    let relative = file_path.strip_prefix(folder)?.components();
                    let name: Vec<_> = relative
                        .map(|this_relative| {
                            this_relative.as_os_str().to_string_lossy().into_owned()
                        })
                        .collect();
                    located.insert(name.join("/"), fs::read(&file_path)?);
                }
            }
        }
        Ok(located)
    }

    fn seeded(title_id: &str) -> BTreeMap<String, Vec<u8>> {
        BTreeMap::from([
            (
                format!("{title_id}/saves/{XUID}/default/blob.bin"),
                b"blob".to_vec(),
            ),
            (
                format!("{title_id}/saves/{XUID}/slot1.sav"),
                b"slot-one".to_vec(),
            ),
        ])
    }

    fn old_install(folder: &Path, title_folder: &str) -> Result<PathBuf> {
        let previous = folder.join("Velo-v0.6.3");
        seed(&previous.join("data").join(title_folder).join("saves"))?;
        fs::create_dir_all(previous.join("bin"))?;
        fs::write(previous.join("bin/velo.exe"), b"runner")?;
        fs::write(previous.join("velo.toml"), "[meta]\n")?;
        fs::write(
            previous
                .join("data")
                .join(title_folder)
                .join("settings.ini"),
            b"[picture]\n",
        )?;
        Ok(previous)
    }

    fn fresh_root(folder: &Path, name: &str) -> Result<PathBuf> {
        let root = folder.join(name);
        fs::create_dir_all(&root)?;
        Ok(root)
    }

    #[test]
    fn folder_import_unwraps_every_parent_shape_into_the_saves_folder() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let previous = old_install(tempdir_result.path(), "1234abcd")?;
        for (shape, picked) in [
            ("install root", previous.clone()),
            ("data", previous.join("data")),
            ("title", previous.join("data/1234abcd")),
            ("saves", previous.join("data/1234abcd/saves")),
            ("xuid", previous.join("data/1234abcd/saves").join(XUID)),
        ] {
            let root = fresh_root(
                tempdir_result.path(),
                &format!("new-{}", shape.replace(' ', "-")),
            )?;
            let resource = import_saves(&root, TID, &picked, true)?;
            assert_eq!(resource.copied_files, 2, "{shape}");
            assert_eq!(files(&root.join("data"))?, seeded(TID), "{shape}");
        }
        Ok(())
    }

    #[test]
    fn folder_import_keeps_a_loose_folder_that_sits_under_saves() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let profile = tempdir_result.path().join("backup/saves/my-profile");
        fs::create_dir_all(&profile)?;
        fs::write(profile.join("slot1.sav"), b"loose")?;
        let root = fresh_root(tempdir_result.path(), "new")?;
        import_saves(&root, TID, &profile, true)?;
        assert_eq!(
            files(&root.join("data"))?,
            BTreeMap::from([(
                format!("{TID}/saves/my-profile/slot1.sav"),
                b"loose".to_vec()
            )])
        );
        Ok(())
    }

    #[test]
    fn folder_import_takes_a_single_other_title_and_refuses_several() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let another = old_install(&tempdir_result.path().join("other"), "AAAA1111")?;
        let root = fresh_root(tempdir_result.path(), "new-other")?;
        import_saves(&root, TID, &another, true)?;
        assert_eq!(files(&root.join("data"))?, seeded(TID));

        let placeholder = old_install(&tempdir_result.path().join("placeholder"), "00000000")?;
        for picked in [placeholder.clone(), placeholder.join("data/00000000")] {
            let root = fresh_root(tempdir_result.path(), "new-placeholder")?;
            import_saves(&root, TID, &picked, true)?;
            assert_eq!(files(&root.join("data"))?, seeded(TID));
            fs::remove_dir_all(&root)?;
        }

        let several = old_install(&tempdir_result.path().join("several"), "AAAA1111")?;
        seed(&several.join("data/BBBB2222/saves"))?;
        for picked in [several.clone(), several.join("data")] {
            let root = fresh_root(tempdir_result.path(), "new-several")?;
            let rejected = import_saves(&root, TID, &picked, true).unwrap_err();
            assert!(format!("{rejected:#}").contains("more than one game"));
            assert!(!root.join("data").exists());
        }

        let mine = several.join("data").join(TID).join("saves").join(XUID);
        fs::create_dir_all(&mine)?;
        fs::write(mine.join("mine.sav"), b"mine")?;
        let root = fresh_root(tempdir_result.path(), "new-matching")?;
        import_saves(&root, TID, &several, true)?;
        assert_eq!(
            files(&root.join("data"))?,
            BTreeMap::from([(format!("{TID}/saves/{XUID}/mine.sav"), b"mine".to_vec())])
        );
        Ok(())
    }

    #[test]
    fn folder_import_refuses_self_copy_overlap_and_folders_without_saves() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = fresh_root(tempdir_result.path(), "velo-v070")?;
        let saves = root.join("data").join(TID).join("saves");
        seed(&saves)?;
        for picked in [
            root.clone(),
            root.join("data"),
            root.join("data").join(TID),
            saves.clone(),
            saves.join(XUID),
            saves.join(XUID).join("default"),
            tempdir_result.path().to_path_buf(),
        ] {
            assert!(
                import_saves(&root, TID, &picked, true).is_err(),
                "{}",
                picked.display()
            );
        }
        assert_eq!(files(&root.join("data"))?, seeded(TID));
        assert!(list_backups(&root, TID)?.is_empty());

        let empty_root = fresh_root(tempdir_result.path(), "velo-empty")?;
        assert!(import_saves(&empty_root, TID, &empty_root, true).is_err());
        let no_saves = tempdir_result.path().join("velo-no-saves");
        fs::create_dir_all(no_saves.join("data"))?;
        fs::create_dir_all(no_saves.join("bin"))?;
        fs::write(no_saves.join("bin/velo.exe"), b"runner")?;
        let rejected = import_saves(&empty_root, TID, &no_saves, true).unwrap_err();
        assert!(format!("{rejected:#}").contains("No saves found"));
        assert!(!empty_root.join("data").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn folder_import_refuses_saves_linked_from_outside_the_selected_folder() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let elsewhere = tempdir_result.path().join("elsewhere");
        seed(&elsewhere.join("data").join(TID).join("saves"))?;
        let picked = tempdir_result.path().join("picked");
        fs::create_dir_all(&picked)?;
        std::os::unix::fs::symlink(elsewhere.join("data"), picked.join("data"))?;
        let root = fresh_root(tempdir_result.path(), "new")?;
        let rejected = import_saves(&root, TID, &picked, true).unwrap_err();
        assert!(format!("{rejected:#}").contains("link outside"));
        assert!(!root.join("data").exists());

        fs::remove_file(picked.join("data"))?;
        seed(&picked.join("data").join(TID).join("saves"))?;
        import_saves(&root, TID, &picked, true)?;
        assert_eq!(files(&root.join("data"))?, seeded(TID));
        Ok(())
    }

    #[test]
    fn restore_brings_a_backup_back_without_reshaping_it() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = fresh_root(tempdir_result.path(), "velo-v070")?;
        let saves = root.join("data").join(TID).join("saves");
        seed(&saves)?;
        fs::create_dir_all(saves.join("saves"))?;
        fs::write(saves.join("saves/nested.sav"), b"nested")?;
        let earlier = files(&saves)?;
        assert_eq!(earlier.len(), 3);
        let backup = backup_saves(&root, TID)?.context("backup")?;
        fs::remove_dir_all(&saves)?;
        let resource = restore_backup(&root, TID, &backup)?;
        assert_eq!(resource.copied_files, 3);
        assert_eq!(files(&saves)?, earlier);
        Ok(())
    }

    #[test]
    fn appdata_velo_saves_from_an_earlier_boot_are_discovered() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = fresh_root(tempdir_result.path(), "velo-v070")?;
        let local = tempdir_result.path().join("AppData/Local");
        seed(&local.join("velo/data").join(TID).join("saves"))?;
        seed(&local.join("unrelated/data").join(TID).join("saves"))?;

        assert!(discover_save_sources_in(&root, TID, &[], None)?.is_empty());
        let located = discover_save_sources_in(&root, TID, &[], Some(&local))?;
        assert_eq!(located.len(), 1);
        assert_eq!(located[0].label, "AppData (velo)");
        assert_eq!(located[0].slot_count, 2);
        assert_eq!(
            located[0].path,
            local.join("velo/data").join(TID).join("saves")
        );

        import_saves(&root, TID, &located[0].path, true)?;
        assert_eq!(files(&root.join("data"))?, seeded(TID));
        Ok(())
    }

    fn zip_with(file_path: &Path, names: &[&str]) -> Result<()> {
        let mut zip_writer = zip::ZipWriter::new(fs::File::create(file_path)?);
        for name in names {
            zip_writer.start_file(*name, zip::write::SimpleFileOptions::default())?;
            zip_writer.write_all(b"zip-save-data")?;
        }
        zip_writer.finish()?;
        Ok(())
    }

    #[test]
    fn unset_title_id_is_inferred_from_the_source_layout() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let previous = old_install(tempdir_result.path(), "1234abcd")?;
        for picked in [
            previous.clone(),
            previous.join("data"),
            previous.join("data/1234abcd"),
            previous.join("data/1234abcd/saves"),
            previous.join("data/1234abcd/saves").join(XUID),
        ] {
            assert_eq!(
                infer_title_id(&picked).as_deref(),
                Some(TID),
                "{}",
                picked.display()
            );
        }

        let loose = tempdir_result.path().join("loose");
        seed(&loose)?;
        let placeholder = old_install(&tempdir_result.path().join("placeholder"), "00000000")?;
        let several = old_install(&tempdir_result.path().join("several"), "AAAA1111")?;
        seed(&several.join("data/BBBB2222/saves"))?;
        for picked in [
            loose.clone(),
            loose.join(XUID),
            placeholder.clone(),
            placeholder.join("data/00000000/saves"),
            several.clone(),
            several.join("data"),
            tempdir_result.path().join("missing"),
        ] {
            assert_eq!(infer_title_id(&picked), None, "{}", picked.display());
        }

        let slot = format!("saves/{XUID}/slot0.sav");
        for (name, entries, expected) in [
            (
                "titled.zip",
                vec![format!("data/1234abcd/{slot}")],
                Some(TID),
            ),
            ("bare.zip", vec![slot.clone()], None),
            (
                "placeholder.zip",
                vec![format!("data/00000000/{slot}")],
                None,
            ),
            (
                "several.zip",
                vec![
                    format!("data/AAAA1111/{slot}"),
                    format!("data/BBBB2222/{slot}"),
                ],
                None,
            ),
            (
                "mixed.zip",
                vec![
                    format!("data/00000000/{slot}"),
                    format!("data/AAAA1111/{slot}"),
                ],
                None,
            ),
        ] {
            let file_path = tempdir_result.path().join(name);
            let entries: Vec<&str> = entries.iter().map(String::as_str).collect();
            zip_with(&file_path, &entries)?;
            assert_eq!(infer_title_id(&file_path).as_deref(), expected, "{name}");
        }
        Ok(())
    }

    #[test]
    fn import_never_writes_under_the_unset_title_id() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let previous = old_install(tempdir_result.path(), "1234abcd")?;
        let loose = tempdir_result.path().join("loose");
        seed(&loose)?;
        let bare_zip = tempdir_result.path().join("bare.zip");
        zip_with(&bare_zip, &[&format!("saves/{XUID}/slot0.sav")])?;
        let root = fresh_root(tempdir_result.path(), "velo-v070")?;
        let unset = discover::UNSET_TITLE_ID;

        for source in [&previous, &loose, &bare_zip] {
            let rejected = import_saves(&root, unset, source, true).unwrap_err();
            assert_eq!(format!("{rejected:#}"), PICK_GAME_FIRST);
        }
        for source in [&loose, &bare_zip] {
            let rejected = import_title_id(unset, source).unwrap_err();
            assert_eq!(format!("{rejected:#}"), PICK_GAME_FIRST);
        }
        assert!(restore_backup(&root, unset, &loose).is_err());
        assert!(!root.join("data").exists());

        assert_eq!(import_title_id("DEADBEEF", &loose)?, "DEADBEEF");
        assert_eq!(import_title_id("DEADBEEF", &previous)?, "DEADBEEF");
        let inferred = import_title_id(unset, &previous)?;
        assert_eq!(inferred, TID);
        import_saves(&root, &inferred, &previous, true)?;
        assert_eq!(files(&root.join("data"))?, seeded(TID));
        Ok(())
    }

    #[test]
    fn backup_import_merge_and_velo_toml_preservation() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("velo-v070");
        let sibling = tempdir_result.path().join("velo-v063");
        let thread_id = "1234ABCD";
        fs::create_dir_all(root.join(format!("data/{thread_id}/saves/0009000000000001")))?;
        fs::write(root.join("velo.toml"), "[meta]\nprofile = \"ps5-pro\"\n")?;
        fs::write(
            root.join(format!(
                "data/{thread_id}/saves/0009000000000001/existing.sav"
            )),
            b"old-save",
        )?;
        fs::create_dir_all(sibling.join(format!("data/{thread_id}/saves/0009000000000001")))?;
        fs::write(
            sibling.join(format!(
                "data/{thread_id}/saves/0009000000000001/existing.sav"
            )),
            b"sibling-override",
        )?;
        fs::write(
            sibling.join(format!("data/{thread_id}/saves/0009000000000001/slot2.sav")),
            b"new-slot",
        )?;

        let located = discover_save_sources(&root, thread_id, &[])?;
        assert_eq!(located.len(), 1);
        assert_eq!(located[0].slot_count, 2);

        // Merge preserves existing.sav, imports slot2.sav, and creates timestamped backup first
        let resource = import_saves(&root, thread_id, &located[0].path, true)?;
        assert!(
            resource
                .backup_dir
                .as_ref()
                .is_some_and(|this_backup_folder| this_backup_folder.is_dir())
        );
        assert_eq!(resource.copied_files, 1);
        assert_eq!(resource.skipped_existing, 1);
        assert_eq!(
            fs::read(root.join(format!(
                "data/{thread_id}/saves/0009000000000001/existing.sav"
            )))?,
            b"old-save"
        );
        assert_eq!(
            fs::read(root.join(format!("data/{thread_id}/saves/0009000000000001/slot2.sav")))?,
            b"new-slot"
        );
        // velo.toml strictly untouched
        assert_eq!(
            fs::read_to_string(root.join("velo.toml"))?,
            "[meta]\nprofile = \"ps5-pro\"\n"
        );
        assert_eq!(list_backups(&root, thread_id)?.len(), 1);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn junction_symlink_dedup_prevents_duplicates() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("velo-v070");
        let real_sib = tempdir_result.path().join("velo-real");
        let link_sib = tempdir_result.path().join("velo-link");
        let thread_id = "AABBCCDD";
        fs::create_dir_all(&root)?;
        fs::create_dir_all(real_sib.join(format!("data/{thread_id}/saves/0009000000000001")))?;
        fs::write(
            real_sib.join(format!("data/{thread_id}/saves/0009000000000001/slot1.sav")),
            b"data",
        )?;
        std::os::unix::fs::symlink(&real_sib, &link_sib)?;

        let located = discover_save_sources(&root, thread_id, &[])?;
        assert_eq!(located.len(), 1, "Symlinked sibling must be deduplicated");
        Ok(())
    }

    #[test]
    fn zip_save_import_strips_prefix_and_ignores_velo_toml() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("velo-v070");
        let thread_id = "DEADBEEF";
        fs::create_dir_all(&root)?;
        fs::write(root.join("velo.toml"), "[meta]\nprofile = \"custom\"\n")?;

        let zip_path = tempdir_result.path().join("my-saves.zip");
        {
            let file = fs::File::create(&zip_path)?;
            let mut zip_writer = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip_writer.start_file("saves/0009000000000001/slot0.sav", opts)?;
            zip_writer.write_all(b"zip-save-data")?;
            zip_writer.start_file("velo.toml", opts)?;
            zip_writer.write_all(b"evil-overwrite")?;
            zip_writer.finish()?;
        }

        let resource = import_saves(&root, thread_id, &zip_path, false)?;
        assert_eq!(resource.copied_files, 1);
        assert_eq!(
            fs::read(root.join(format!("data/{thread_id}/saves/0009000000000001/slot0.sav")))?,
            b"zip-save-data"
        );
        assert_eq!(
            fs::read_to_string(root.join("velo.toml"))?,
            "[meta]\nprofile = \"custom\"\n"
        );
        Ok(())
    }

    #[test]
    fn nested_wrapper_folder_and_zip_never_double_nest_or_pick_zero_title_id() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("install");
        // Stale bogus data/00000000 must never poison title_id or save import
        fs::create_dir_all(root.join("data/00000000/saves"))?;
        fs::create_dir_all(root.join("data/1234ABCD"))?;
        assert_eq!(discover::title_id(&root, None), "1234ABCD");

        // Extracted backup folder with an extra outer wrapper: wrapper/Velo-0.6.3/data/1234ABCD/saves/...
        let wrapper = tempdir_result.path().join("backup-wrapper");
        seed(&wrapper.join("Velo-0.6.3/data/1234ABCD/saves"))?;
        assert_eq!(infer_title_id(&wrapper).as_deref(), Some("1234ABCD"));
        let resource = import_saves(&root, "1234ABCD", &wrapper, false)?;
        assert_eq!(resource.copied_files, 2);
        assert!(
            root.join("data/1234ABCD/saves/0009000000000001/slot1.sav")
                .is_file()
        );
        assert!(!root.join("data/1234ABCD/saves/Velo-0.6.3").exists());
        assert!(!root.join("data/1234ABCD/saves/data").exists());

        // Zip with outer wrapper prefix: my-backup/data/1234ABCD/saves/0009000000000001/slot2.sav
        let zip_path = tempdir_result.path().join("wrapped-saves.zip");
        {
            let file = fs::File::create(&zip_path)?;
            let mut zip_writer = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip_writer.start_file(
                "my-backup/data/1234ABCD/saves/0009000000000001/slot2.sav",
                opts,
            )?;
            zip_writer.write_all(b"wrapped-zip-save")?;
            zip_writer.finish()?;
        }
        assert_eq!(infer_title_id(&zip_path).as_deref(), Some("1234ABCD"));
        let zres = import_saves(&root, "1234ABCD", &zip_path, false)?;
        assert_eq!(zres.copied_files, 1);
        assert_eq!(
            fs::read(root.join("data/1234ABCD/saves/0009000000000001/slot2.sav"))?,
            b"wrapped-zip-save"
        );
        assert!(!root.join("data/1234ABCD/saves/my-backup").exists());
        Ok(())
    }
}
