use crate::atomic;
use crate::inside;
use crate::mods::pe;
use crate::no_link;
use crate::read;
use crate::updater::HttpClient;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const DIR: &str = "bin/mfg";
const NAMES: [&str; 2] = ["MFGUnlocker.dll", "winmm.dll"];
const MAX_DLL: u64 = 64 << 20;
const PICK_DLL: &str = "Choose a 64-bit winmm.dll or MFGUnlocker.dll, or a ZIP containing one";

pub const RELEASE: MfgRelease<'static> = MfgRelease {
    url: "https://github.com/dashdogy/MFG-Unlocker/releases/download/v1.7.3/MFGUnlocker-v1.7.3.zip",
    archive_sha256: "004a22747fd00aa0ea906b5d9a6f2f7ef35578631b7f3849da73cba811cd1222",
    dll_sha256: "ae31d1d40ad47c017e7a61c94b40ee828475ebc544bf4a84711c70b7fa46db7c",
};
pub const DOWNLOAD_LABEL: &str = "Download MFG-Unlocker 1.7.3";

#[derive(Clone, Copy)]
pub struct MfgRelease<'a> {
    pub url: &'a str,
    pub archive_sha256: &'a str,
    pub dll_sha256: &'a str,
}

#[derive(Debug)]
pub struct DownloadedUnlocker(Vec<u8>);

impl MfgRelease<'_> {
    pub fn download(self, http: &impl HttpClient) -> Result<DownloadedUnlocker> {
        let zip = http
            .get_bytes(self.url, MAX_DLL as usize)
            .context("Could not download the MFG Unlocker. You can also locate a DLL or ZIP")?;
        ensure!(
            zip.len() as u64 <= MAX_DLL,
            "Download exceeds the 64 MiB limit"
        );
        verify_sha256(&zip, self.archive_sha256, "MFG Unlocker ZIP")?;
        let (index, payload) = zip_dll(Cursor::new(zip))?;
        ensure!(index == 0, "The MFG Unlocker ZIP must contain {}", NAMES[0]);
        verify_sha256(&payload, self.dll_sha256, NAMES[0])?;
        validate_dll(&payload)?;
        Ok(DownloadedUnlocker(payload))
    }
}

impl DownloadedUnlocker {
    pub fn install(self, root: &Path) -> Result<&'static str> {
        install_dll(root, 0, &self.0, None)
    }
}

fn verify_sha256(raw_bytes: &[u8], expected: &str, label: &str) -> Result<()> {
    ensure!(
        format!("{:x}", Sha256::digest(raw_bytes)) == expected,
        "{label} failed SHA-256 verification"
    );
    Ok(())
}

fn proxy_index(name: &str) -> Option<usize> {
    NAMES
        .iter()
        .position(|library| library.eq_ignore_ascii_case(name))
}

fn open_picked(picked: &Path) -> Result<File> {
    let file = File::open(picked).context("Could not open the selected file")?;
    ensure!(
        file.metadata()?.is_file(),
        "Choose a regular DLL or ZIP file"
    );
    Ok(file)
}

fn read_dll(reader: impl Read, size: u64) -> Result<Vec<u8>> {
    ensure!(
        (1..=MAX_DLL).contains(&size),
        "The unlocker DLL must be between 1 byte and 64 MiB"
    );
    let mut payload = Vec::new();
    reader.take(size + 1).read_to_end(&mut payload)?;
    ensure!(
        payload.len() as u64 == size,
        "The unlocker DLL size differs from its declared size"
    );
    Ok(payload)
}

fn validate_dll(raw_bytes: &[u8]) -> Result<()> {
    pe::validate_x64_dll_bytes(raw_bytes).context(PICK_DLL)?;
    Ok(())
}

// ZipArchive indexes entries by filename and can hide repeated identical paths.
// Count the central headers without opening their compressed data.
fn check_zip_entry_count(
    mut file: impl Read + Seek,
    mut displacement: u64,
    total: usize,
) -> Result<()> {
    const CENTRAL_HEADER: &[u8; 4] = b"PK\x01\x02";
    for _ in 0..total {
        file.seek(SeekFrom::Start(displacement))?;
        let mut header = [0; 46];
        file.read_exact(&mut header)?;
        ensure!(&header[..4] == CENTRAL_HEADER, "Invalid ZIP directory");
        let field_length =
            |location| u64::from(u16::from_le_bytes([header[location], header[location + 1]]));
        displacement += 46 + field_length(28) + field_length(30) + field_length(32);
    }
    file.seek(SeekFrom::Start(displacement))?;
    let mut signature = [0; 4];
    file.read_exact(&mut signature)?;
    ensure!(
        &signature != CENTRAL_HEADER,
        "Ambiguous ZIP archive: it contains duplicate entry paths"
    );
    Ok(())
}

fn zip_dll(reader: impl Read + Seek) -> Result<(usize, Vec<u8>)> {
    let mut archive = zip::ZipArchive::new(reader).context("Could not open the ZIP archive")?;
    let mut candidates = [Vec::new(), Vec::new()];
    for this_index in 0..archive.len() {
        let record = archive.by_index_raw(this_index)?;
        let name = record.name();
        let mut pieces = name.rsplit(['/', '\\']);
        let leaf = pieces.next().unwrap_or_default();
        ensure!(
            record.enclosed_name().is_some()
                && !name.starts_with(['/', '\\'])
                && !name.contains(':')
                && leaf != ".."
                && !pieces.any(|piece| piece == ".."),
            "Unsafe ZIP entry path {name:?}"
        );
        ensure!(
            record.size() <= MAX_DLL,
            "ZIP entry {name:?} exceeds the 64 MiB uncompressed limit"
        );
        if !record.is_dir()
            && let Some(index) = proxy_index(leaf)
        {
            ensure!(
                !record.is_symlink(),
                "ZIP entry {name:?} is a symbolic link"
            );
            candidates[index].push(this_index);
        }
    }

    // Prefer the dedicated unlocker when both supported names are present.
    let Some((index, entries)) = candidates
        .iter()
        .enumerate()
        .find(|(_, option)| !option.is_empty())
    else {
        bail!("{PICK_DLL}");
    };
    ensure!(
        entries.len() == 1,
        "Ambiguous ZIP archive: it contains more than one {}",
        NAMES[index]
    );
    let record = archive.by_index(entries[0])?;
    let size = record.size();
    let library = read_dll(record, size)?;
    let (displacement, total) = (archive.central_directory_start(), archive.len());
    check_zip_entry_count(archive.into_inner(), displacement, total)?;
    Ok((index, library))
}

fn local_paths(root: &Path) -> Result<[PathBuf; 2]> {
    let folder = inside(root, Path::new(DIR)).context("Could not access bin\\mfg")?;
    let paths = NAMES.map(|name| folder.join(name));
    for file_path in &paths {
        no_link(file_path).with_context(|| format!("Could not access {}", file_path.display()))?;
        ensure!(
            !file_path.try_exists()? || file_path.is_file(),
            "{} must be a regular DLL file",
            file_path.display()
        );
    }
    Ok(paths)
}

pub fn installed_mfg_unlockers(root: &Path) -> impl Iterator<Item = &'static str> {
    NAMES.into_iter().filter(|name| {
        inside(root, &Path::new(DIR).join(name)).is_ok_and(|file_path| file_path.is_file())
    })
}

/// Install a user-supplied DLL and return its canonical filename.
pub fn install_mfg_unlocker(root: &Path, picked: &Path) -> Result<&'static str> {
    let is_zip = picked
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
    let (index, payload) = if is_zip {
        zip_dll(open_picked(picked)?)?
    } else {
        let index = picked
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(proxy_index)
            .context(PICK_DLL)?;
        let file = open_picked(picked)?;
        let size = file.metadata()?.len();
        (index, read_dll(file, size)?)
    };

    validate_dll(&payload)?;
    install_dll(root, index, &payload, (!is_zip).then_some(picked))
}

fn install_dll(
    root: &Path,
    index: usize,
    raw_bytes: &[u8],
    source: Option<&Path>,
) -> Result<&'static str> {
    let paths = local_paths(root)?;
    let destination = &paths[index];
    let alternate = &paths[1 - index];
    let folder = destination.parent().unwrap();
    fs::create_dir_all(folder).context("Could not create bin\\mfg")?;
    let same_path = match source {
        Some(file_path) if destination.is_file() => {
            file_path.canonicalize()? == destination.canonicalize()?
        }
        _ => false,
    };
    let replacement = if same_path {
        None
    } else {
        let mut temporary = tempfile::NamedTempFile::new_in(folder)?;
        temporary.write_all(raw_bytes)?;
        temporary.as_file().sync_all()?;
        Some(temporary)
    };

    mark_menu_seen(root).context("Could not update RTX40MFG-UI.ini")?;

    // Set the alternate aside before publishing so there is only one active proxy.
    let previous = if alternate.is_file() && replacement.is_some() {
        let backup = tempfile::tempdir_in(folder)?;
        fs::rename(
            alternate,
            backup.path().join(alternate.file_name().unwrap()),
        )
        .with_context(|| format!("Could not remove the previous {}", NAMES[1 - index]))?;
        Some(backup)
    } else {
        None
    };

    if let Some(temporary) = replacement {
        // persist overwrites atomically, including on Windows.
        if let Err(error) = temporary.persist(destination) {
            if let Some(backup) = previous {
                let stored = backup.path().join(alternate.file_name().unwrap());
                if let Err(restore) = fs::rename(stored, alternate) {
                    let file_path = backup.keep();
                    bail!(
                        "Could not install {} ({error}); restore the previous DLL from {} ({restore})",
                        NAMES[index],
                        file_path.display()
                    );
                }
            }
            return Err(error).with_context(|| format!("Could not install {}", NAMES[index]));
        }
    } else {
        delete_if_present(alternate)?;
    }
    Ok(NAMES[index])
}

fn mark_menu_seen(root: &Path) -> Result<()> {
    use velo_settings::store::Ini;
    const SECTION: &str = "Overlay";
    const KEY: &str = "FirstLaunchMenuShown";
    let file_path = inside(root, Path::new("RTX40MFG-UI.ini"))?;
    if !file_path.try_exists()? {
        return atomic(&file_path, b"[Overlay]\r\nFirstLaunchMenuShown=1\r\n");
    }

    let initial = read(&file_path, 4 << 20)?;
    if initial.is_empty() {
        return atomic(&file_path, b"[Overlay]\r\nFirstLaunchMenuShown=1\r\n");
    }
    let (mut ini, single_byte) = match Ini::decode(&initial) {
        Ok(ini) => (ini, false),
        Err(error) => {
            // Round-trip legacy single-byte Windows INIs without changing non-ASCII bytes.
            // Leave malformed Unicode files and binary data intact.
            if initial.contains(&0)
                || [&b"\xff\xfe"[..], b"\xfe\xff", b"\xef\xbb\xbf"]
                    .iter()
                    .any(|bom| initial.starts_with(bom))
            {
                return Err(error.context("Unsupported INI encoding"));
            }
            let contents: String = initial.iter().copied().map(char::from).collect();
            (Ini::decode(contents.as_bytes())?, true)
        }
    };
    ini.set(SECTION, KEY, "1")?;
    let updated = if single_byte {
        ini.text()
            .chars()
            .map(|character| character as u8)
            .collect()
    } else {
        ini.encode()
    };
    if updated != initial {
        atomic(&file_path, &updated)?;
    }
    Ok(())
}

fn delete_if_present(file_path: &Path) -> Result<bool> {
    match fs::remove_file(file_path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => {
            Err(error).with_context(|| format!("Could not remove {}", file_path.display()))
        }
    }
}

/// Remove the managed DLL filenames and return the names that were present.
pub fn remove_mfg_unlocker(root: &Path) -> Result<Vec<&'static str>> {
    let mut removed = Vec::new();
    for (name, file_path) in NAMES.into_iter().zip(local_paths(root)?) {
        if delete_if_present(&file_path)? {
            removed.push(name);
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::pe::synthetic_pe;

    fn archive(entries: &[(&str, &[u8])]) -> Result<Vec<u8>> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, raw_bytes) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())?;
            zip.write_all(raw_bytes)?;
        }
        Ok(zip.finish()?.into_inner())
    }

    #[test]
    fn direct_install_replaces_and_removes_only_managed_dlls() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let source = root.join("WiNmM.DlL");
        let target = root.join(DIR).join("winmm.dll");
        let dedicated = root.join("mfgUNLOCKER.DLL");
        let another = root.join(DIR).join("MFGUnlocker.dll");
        let first = synthetic_pe(0x8664, true, b"first");
        let second = synthetic_pe(0x8664, true, b"second");
        assert!(remove_mfg_unlocker(root)?.is_empty());
        fs::write(&source, &first)?;
        assert_eq!(install_mfg_unlocker(root, &source)?, "winmm.dll");
        assert_eq!(fs::read(&target)?, first);
        let alias = root.join(DIR).join("same-file");
        fs::hard_link(&target, &alias)?;
        assert_eq!(install_mfg_unlocker(root, &target)?, "winmm.dll");
        assert_eq!(fs::read(&target)?, first);
        fs::write(&alias, &second)?;
        assert_eq!(
            fs::read(&target)?,
            second,
            "same path must preserve file identity"
        );
        fs::remove_file(alias)?;

        fs::write(&source, &first)?;
        install_mfg_unlocker(root, &source)?;
        assert_eq!(fs::read(&target)?, first);
        fs::write(&dedicated, &second)?;
        assert_eq!(install_mfg_unlocker(root, &dedicated)?, "MFGUnlocker.dll");
        assert!(!target.exists());
        assert_eq!(fs::read(&another)?, second);
        install_mfg_unlocker(root, &source)?;
        assert!(!another.exists());
        fs::write(&another, &second)?;
        fs::write(root.join("bin/winmm.dll"), b"unmanaged")?;
        fs::write(root.join(DIR).join("notes.txt"), b"unmanaged")?;
        assert_eq!(remove_mfg_unlocker(root)?, ["MFGUnlocker.dll", "winmm.dll"]);
        assert!(remove_mfg_unlocker(root)?.is_empty());
        assert!(!target.exists() && !another.exists());
        assert_eq!(fs::read(root.join("bin/winmm.dll"))?, b"unmanaged");
        assert_eq!(fs::read(root.join(DIR).join("notes.txt"))?, b"unmanaged");
        assert_eq!(fs::read(source)?, first);
        assert_eq!(fs::read(dedicated)?, second);
        Ok(())
    }

    #[test]
    fn zip_supports_nested_names_and_prefers_the_dedicated_dll() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let file_path = tempdir_result.path().join("release.ZIP");
        let winmm = synthetic_pe(0x8664, true, b"winmm");
        let unlocker = synthetic_pe(0x8664, true, b"unlocker");
        fs::write(&file_path, archive(&[("package/bin/WINMM.DLL", &winmm)])?)?;
        assert_eq!(
            install_mfg_unlocker(tempdir_result.path(), &file_path)?,
            "winmm.dll"
        );
        fs::write(
            &file_path,
            archive(&[
                ("package/bin/WINMM.DLL", &winmm),
                (r"amd64\mfgunlocker.dll", &unlocker),
            ])?,
        )?;
        assert_eq!(
            install_mfg_unlocker(tempdir_result.path(), &file_path)?,
            "MFGUnlocker.dll"
        );
        assert_eq!(
            fs::read(tempdir_result.path().join(DIR).join("MFGUnlocker.dll"))?,
            unlocker
        );
        assert!(!tempdir_result.path().join(DIR).join("winmm.dll").exists());
        Ok(())
    }

    #[test]
    fn zip_rejects_ambiguous_names_unsafe_paths_and_oversized_entries() -> Result<()> {
        let library = synthetic_pe(0x8664, true, b"");
        let ambiguous = archive(&[
            ("a/MFGUnlocker.dll", &library),
            ("b/mfgunlocker.DLL", &library),
            ("winmm.dll", &library),
        ])?;
        assert!(
            zip_dll(Cursor::new(ambiguous))
                .unwrap_err()
                .to_string()
                .contains("more than one MFGUnlocker.dll")
        );

        let mut duplicate = archive(&[("winmm.dll", &library), ("zinmm.dll", &library)])?;
        while let Some(location) = duplicate.windows(9).position(|chunk| chunk == b"zinmm.dll") {
            duplicate[location] = b'w';
        }
        assert!(
            zip_dll(Cursor::new(duplicate))
                .unwrap_err()
                .to_string()
                .contains("duplicate entry paths")
        );

        for file_path in [
            "../README",
            r"dir\..\README",
            r"\README",
            "C:/README",
            "/README",
        ] {
            let raw_bytes = archive(&[("winmm.dll", &library), (file_path, b"")])?;
            assert!(
                zip_dll(Cursor::new(raw_bytes))
                    .unwrap_err()
                    .to_string()
                    .contains("Unsafe ZIP entry"),
                "{file_path}"
            );
        }

        let mut oversized = archive(&[("winmm.dll", &library)])?;
        let central = oversized
            .windows(4)
            .position(|pair| pair == b"PK\x01\x02")
            .unwrap();
        oversized[central + 24..central + 28]
            .copy_from_slice(&((MAX_DLL + 1) as u32).to_le_bytes());
        assert!(
            zip_dll(Cursor::new(oversized))
                .unwrap_err()
                .to_string()
                .contains("64 MiB uncompressed")
        );
        Ok(())
    }

    #[test]
    fn direct_rejects_bad_pe_and_file_sizes_without_touching_existing_proxy() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let file_path = root.join("winmm.dll");
        let good = synthetic_pe(0x8664, true, b"old");
        fs::write(&file_path, &good)?;
        install_mfg_unlocker(root, &file_path)?;
        let mut bad_offset = good.clone();
        bad_offset[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut bad_magic = good.clone();
        bad_magic[0] = b'X';
        for (raw_bytes, reason) in [
            (vec![], "between 1 byte and 64 MiB"),
            (bad_magic, "Missing DOS MZ"),
            (bad_offset, "header offset"),
            (synthetic_pe(0x014c, true, b""), "32-bit x86"),
            (synthetic_pe(0x8664, false, b""), "not a DLL"),
        ] {
            fs::write(&file_path, raw_bytes)?;
            let error = install_mfg_unlocker(root, &file_path).unwrap_err();
            assert!(format!("{error:#}").contains(reason), "{error:#}");
        }
        let wrong = install_mfg_unlocker(root, &root.join("dxgi.dll")).unwrap_err();
        assert!(wrong.to_string().contains("winmm.dll or MFGUnlocker.dll"));
        File::create(&file_path)?.set_len(MAX_DLL + 1)?;
        let error = install_mfg_unlocker(root, &file_path).unwrap_err();
        assert!(error.to_string().contains("64 MiB"));
        assert_eq!(fs::read(root.join(DIR).join("winmm.dll"))?, good);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn linked_proxy_directory_cannot_redirect_removal_or_install() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("release");
        let outside = tempdir_result.path().join("outside");
        fs::create_dir_all(root.join("bin"))?;
        fs::create_dir(&outside)?;
        fs::write(outside.join("winmm.dll"), b"outside")?;
        std::os::unix::fs::symlink(&outside, root.join(DIR))?;
        let picked = tempdir_result.path().join("MFGUnlocker.dll");
        fs::write(&picked, synthetic_pe(0x8664, true, b""))?;
        assert!(install_mfg_unlocker(&root, &picked).is_err());
        assert!(remove_mfg_unlocker(&root).is_err());
        assert_eq!(fs::read(outside.join("winmm.dll"))?, b"outside");
        assert!(!outside.join("MFGUnlocker.dll").exists());
        Ok(())
    }

    #[test]
    fn marker_preserves_ansi_and_utf16_settings_at_the_game_working_directory() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let ini = root.join("RTX40MFG-UI.ini");
        let ansi = b"; caf\xe9\r\n[Overlay]\r\nFirstLaunchMenuShown=0\r\nOpacity=0.75\r\n[Other]\r\nKeep=1\r\n";
        let mut expected = ansi.to_vec();
        expected[ansi.windows(4).position(|pair| pair == b"=0\r\n").unwrap() + 1] = b'1';
        fs::write(&ini, ansi)?;
        mark_menu_seen(root)?;
        assert_eq!(fs::read(&ini)?, expected);
        let utf16 = |enabled: u8| {
            std::iter::once(0xfeff)
                .chain(
                    format!("; 日本語\r\n[Overlay]\r\nFirstLaunchMenuShown={enabled}\r\n")
                        .encode_utf16(),
                )
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        fs::write(&ini, utf16(0))?;
        mark_menu_seen(root)?;
        assert_eq!(fs::read(&ini)?, utf16(1));
        Ok(())
    }

    #[test]
    fn download_rejects_either_bad_pin_or_an_invalid_dll() -> Result<()> {
        struct Mock(Vec<u8>);
        impl HttpClient for Mock {
            fn get_bytes(&self, url: &str, limit: usize) -> Result<Vec<u8>> {
                assert_eq!(url, RELEASE.url);
                assert_eq!(limit as u64, MAX_DLL);
                Ok(self.0.clone())
            }
        }
        let library = synthetic_pe(0x8664, false, b"wrong format");
        let mock = Mock(archive(&[(NAMES[0], &library)])?);
        let archive_sha256 = format!("{:x}", Sha256::digest(&mock.0));
        let library_sha256 = format!("{:x}", Sha256::digest(&library));
        let sample = MfgRelease {
            url: RELEASE.url,
            archive_sha256: &archive_sha256,
            dll_sha256: &library_sha256,
        };
        for (release, reason) in [
            (
                MfgRelease {
                    archive_sha256: "bad",
                    ..sample
                },
                "MFG Unlocker ZIP failed SHA-256",
            ),
            (
                MfgRelease {
                    dll_sha256: "bad",
                    ..sample
                },
                "MFGUnlocker.dll failed SHA-256",
            ),
            (sample, "not a DLL"),
        ] {
            let error = release.download(&mock).unwrap_err();
            assert!(format!("{error:#}").contains(reason), "{error:#}");
        }
        Ok(())
    }
}
