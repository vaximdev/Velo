use anyhow::{Context, Result, bail, ensure};
use std::env;
use std::io::ErrorKind;
use std::path::Component;
use std::process;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use velo_settings::{Map, canonical, digest, parse};
pub mod store;
pub fn nonce() -> String {
    format!(
        "{}-{}",
        process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}
pub mod frontier;
pub fn state_dir() -> Result<PathBuf> {
    let base = env::var_os("LOCALAPPDATA")
        .or_else(|| env::var_os("XDG_STATE_HOME"))
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|item| PathBuf::from(item).join(".local/state")))
        .context("local state directory")?;
    ensure!(base.is_absolute());
    Ok(base.join("VeloLauncher"))
}
fn no_cache(this_path: &Path) -> Result<()> {
    ensure!(
        !this_path
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case("cache")
                || matches!(c, std::path::Component::ParentDir)),
        "excluded directory"
    );
    Ok(())
}
// Canonicalization produces extended paths on Windows. Keep the extended
// namespace whenever the ordinary Win32 spelling would change its meaning.
#[cfg(windows)]
fn launch_path(file_path: PathBuf) -> PathBuf {
    let Some(contents) = file_path.to_str() else {
        return file_path;
    };
    let Some(tail) = contents.strip_prefix(r"\\?\") else {
        return file_path;
    };
    let plain = if let Some(unc) = tail.strip_prefix(r"UNC\") {
        format!(r"\\{unc}")
    } else if tail.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && tail.as_bytes().get(1..3) == Some(br":\")
    {
        tail.to_owned()
    } else {
        return file_path;
    };
    if plain.encode_utf16().count() >= 260 {
        return file_path;
    }
    for name in tail.split('\\').skip(1) {
        let stem = name
            .split('.')
            .next()
            .unwrap()
            .trim_end()
            .to_ascii_uppercase();
        if name.ends_with([' ', '.'])
            || name.contains(['/', ':', '?', '*', '"', '<', '>', '|'])
            || name.chars().any(|character| character.is_ascii_control())
            || matches!(
                stem.as_str(),
                "AUX" | "CON" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|value| value.chars().count() == 1 && "123456789¹²³".contains(value))
        {
            return file_path;
        }
    }
    plain.into()
}
#[cfg(windows)]
#[test]
fn windows_launch_paths() {
    for (input, expected) in [
        (r"\\?\C:\Title Folder", r"C:\Title Folder"),
        (
            r"\\?\UNC\server\share\Title Folder",
            r"\\server\share\Title Folder",
        ),
        (r"\\?\Volume{abc}\game", r"\\?\Volume{abc}\game"),
        (r"\\?\C:\aux.txt", r"\\?\C:\aux.txt"),
        (r"\\?\C:\trailing.", r"\\?\C:\trailing."),
    ] {
        assert_eq!(launch_path(input.into()), Path::new(expected));
    }
    for length in [259, 260] {
        let plain = format!(r"C:\a\{}", "é".repeat(length - 5));
        let verbatim = format!(r"\\?\{plain}");
        assert_eq!(
            launch_path(verbatim.clone().into()),
            Path::new(if length < 260 { &plain } else { &verbatim })
        );
    }
}
fn canonical_path(root: &Path) -> Result<PathBuf> {
    no_cache(root)?;
    let canonicalize_result = root.canonicalize()?;
    no_cache(&canonicalize_result)?;
    Ok(canonicalize_result)
}
pub fn resolved_root(root: &Path) -> Result<PathBuf> {
    let p = canonical_path(root)?;
    #[cfg(windows)]
    let p = launch_path(p);
    Ok(p)
}
pub fn no_link(file_path: &Path) -> Result<()> {
    match fs::symlink_metadata(file_path) {
        Ok(md) => {
            ensure!(!md.is_symlink(), "link");
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(md.file_attributes() & 0x400 == 0, "reparse point")
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}
fn is_directory_link(file_path: &Path) -> bool {
    let Ok(sym) = fs::symlink_metadata(file_path) else {
        return false;
    };
    let is_link = sym.is_symlink() || {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            sym.file_attributes() & 0x400 != 0
        }
        #[cfg(not(windows))]
        {
            false
        }
    };
    is_link && fs::metadata(file_path).is_ok_and(|md| md.is_dir())
}

pub fn inside(root: &Path, relative: &Path) -> Result<PathBuf> {
    // Compare canonical paths in the same namespace even when only the
    // child crosses MAX_PATH.
    let base = canonical_path(root)?;
    #[cfg(windows)]
    let mut p = launch_path(base.clone());
    #[cfg(not(windows))]
    let mut p = base.clone();
    no_cache(relative)?;
    let mut pieces = relative.components().peekable();
    let mut boundary = base;
    // Allow a safely symlinked/junctioned top-level `data/` directory (#185)
    // so users can share saves/settings across installs, while still rejecting
    // broken links, file symlinks, cache targets, and any symlinked children
    // inside `data/` or anywhere else under `root`.
    if let Some(Component::Normal(first)) = pieces.peek().copied()
        && first.eq_ignore_ascii_case("data")
    {
        let data_candidate = p.join(first);
        if is_directory_link(&data_candidate) {
            pieces.next();
            let resolved_data = canonical_path(&data_candidate)?;
            ensure!(
                resolved_data.is_dir(),
                "symlinked data target is not a directory"
            );
            boundary = resolved_data.clone();
            #[cfg(windows)]
            {
                p = launch_path(resolved_data);
            }
            #[cfg(not(windows))]
            {
                p = resolved_data;
            }
        }
    }
    for part in pieces {
        ensure!(matches!(part, std::path::Component::Normal(_)));
        p.push(part);
        no_link(&p)?;
    }
    if p.try_exists()? {
        ensure!(
            canonical_path(&p)?.starts_with(&boundary),
            "outside release"
        )
    }
    Ok(p)
}
pub fn clean(file_path: &Path) -> Result<()> {
    no_cache(file_path)?;
    for item in file_path
        .ancestors()
        .filter(|item| !item.as_os_str().is_empty())
    {
        if item.try_exists()? {
            resolved_root(item)?;
            break;
        }
    }
    no_link(file_path)
}
pub fn pinned(file_path: &Path, expected: &str) -> Result<fs::File> {
    use sha2::{Digest, Sha256};
    clean(file_path)?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let mut open_result = options.open(file_path)?;
    let mut sha256 = Sha256::new();
    std::io::copy(&mut open_result, &mut sha256)?;
    ensure!(
        format!("{:x}", sha256.finalize()) == expected,
        "image changed"
    );
    Ok(open_result)
}
#[cfg(all(test, unix))]
#[test]
fn links() {
    let tempdir_result = tempfile::tempdir().unwrap();
    let root = tempdir_result.path().join("root");
    fs::create_dir(&root).unwrap();
    let alias = tempdir_result.path().join("alias");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    assert!(inside(&alias, Path::new("game")).is_ok());
    std::os::unix::fs::symlink(tempdir_result.path(), root.join("bin")).unwrap();
    assert!(inside(&alias, Path::new("bin/game")).is_err());

    // Symlinked top-level `data/` directory is allowed (#185), while symlinked
    // files inside `data/` remain rejected.
    let shared_data = tempdir_result.path().join("shared-data");
    fs::create_dir_all(shared_data.join("1234ABCD")).unwrap();
    fs::write(
        shared_data.join("1234ABCD/settings.ini"),
        b"[picture]
",
    )
    .unwrap();
    std::os::unix::fs::symlink(&shared_data, root.join("data")).unwrap();
    let settings = inside(&root, Path::new("data/1234ABCD/settings.ini")).unwrap();
    assert_eq!(
        read(&settings, 1024).unwrap(),
        b"[picture]
"
    );

    let outside_file = tempdir_result.path().join("secret.ini");
    fs::write(&outside_file, b"nope").unwrap();
    std::os::unix::fs::symlink(&outside_file, shared_data.join("1234ABCD/evil.ini")).unwrap();
    assert!(inside(&root, Path::new("data/1234ABCD/evil.ini")).is_err());
}
pub fn read(file_path: &Path, maximum: u64) -> Result<Vec<u8>> {
    clean(file_path)?;
    let mut b = Vec::new();
    let file = fs::File::open(file_path)?;
    ensure!(file.metadata()?.is_file());
    file.take(maximum + 1).read_to_end(&mut b)?;
    ensure!(b.len() as u64 <= maximum);
    Ok(b)
}
pub fn atomic(file_path: &Path, raw_bytes: &[u8]) -> Result<()> {
    clean(file_path)?;
    let folder = file_path.parent().context("parent")?;
    let mut scratch = tempfile::NamedTempFile::new_in(folder)?;
    scratch.write_all(raw_bytes)?;
    if file_path.try_exists()? {
        let md = file_path.metadata()?;
        ensure!(!md.permissions().readonly());
        scratch.as_file().set_permissions(md.permissions())?
    }
    scratch.as_file().sync_all()?;
    #[cfg(windows)]
    if file_path.try_exists()? {
        let temporary = scratch.into_temp_path();
        return replace_existing(file_path, &temporary, replace_file);
    }
    scratch.persist(file_path)?;
    #[cfg(unix)]
    fs::File::open(folder)?.sync_all()?;
    Ok(())
}
#[cfg(windows)]
fn replace_file(file_path: &Path, temporary: &Path) -> windows::core::Result<()> {
    use windows::{
        Win32::Storage::FileSystem::*,
        core::{HSTRING, PCWSTR},
    };
    unsafe {
        ReplaceFileW(
            &HSTRING::from(file_path),
            &HSTRING::from(temporary),
            PCWSTR::null(),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    }
}
#[cfg(windows)]
fn replace_existing(
    file_path: &Path,
    temporary: &Path,
    replace: impl FnOnce(&Path, &Path) -> windows::core::Result<()>,
) -> Result<()> {
    use windows::{Win32::Storage::FileSystem::*, core::HSTRING};
    if let Err(error) = replace(file_path, temporary) {
        unsafe {
            MoveFileExW(
                &HSTRING::from(temporary),
                &HSTRING::from(file_path),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .with_context(|| format!("ReplaceFileW failed ({error}), then MoveFileExW failed"))?;
    }
    Ok(())
}
#[cfg(all(test, windows))]
#[test]
fn move_file_ex_fallback_replaces_existing_file() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let file_path = tempdir_result.path().join("options.ini");
    let temporary = tempdir_result.path().join("replacement");
    fs::write(&file_path, b"old")?;
    fs::write(&temporary, b"new")?;
    replace_existing(&file_path, &temporary, |_, temporary| {
        replace_file(&tempdir_result.path().join("missing"), temporary)
    })?;
    assert_eq!(fs::read(file_path)?, b"new");
    assert!(!temporary.exists());
    Ok(())
}
pub fn lock(folder: &Path, name: &str) -> Result<fs::File> {
    let join_result = folder.join(name);
    clean(&join_result)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(join_result)?;
    file.try_lock()?;
    Ok(file)
}
pub mod achievements;
pub mod art;
pub mod discover;
pub mod large_pages;
pub mod launch;
pub mod mfg_unlocker;
pub mod migrate;
pub mod mods;
pub mod nv_heap;
pub mod pagefile;
pub mod preflight;
pub mod preset_library;
pub mod report;
pub mod saves;
pub mod steam_shortcut;
pub mod updater;

mod nvidia;

/// Return the active launcher executable path under `root`, supporting renamed binaries
/// (e.g. `Play GTA VI.exe`) while falling back to `root/velo-launcher.exe` when running
/// from a test harness outside `root`.
pub fn current_launcher_exe(root: &Path) -> PathBuf {
    if let Ok(current) = env::current_exe()
        && current.is_file()
        && current
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("exe"))
        && let (Ok(canon_root), Ok(canon_current)) = (root.canonicalize(), current.canonicalize())
        && canon_current.parent() == Some(canon_root.as_path())
    {
        return root.join(current.file_name().unwrap());
    }
    root.join("velo-launcher.exe")
}
