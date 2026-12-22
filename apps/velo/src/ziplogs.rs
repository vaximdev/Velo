//! `velo zip-logs`: bundles the latest logs and settings into a single `.zip`
//! with the Windows username stripped out for safe bug reporting.

use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use velo_core::Config;

use anyhow::{Context, Result};

const PROFILES: &str = r"C:\Users";

fn sanitize_text(input: &str) -> String {
    let mut output = input.to_owned();
    if let Ok(user) = env::var("USERNAME")
        && user.len() >= 2
    {
        for (root, separator) in [(PROFILES, '\\'), (r"c:\users", '\\')] {
            output = output.replace(
                &format!("{root}{separator}{user}"),
                &format!("{root}{separator}<user>"),
            );
        }
        let root = PROFILES.replace('\\', "/");
        output = output.replace(&format!("{root}/{user}"), &format!("{root}/<user>"));
    }
    output
}

fn crc32(raw_bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in raw_bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let bit_mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & bit_mask);
        }
    }
    !crc
}

/// Writes a standard uncompressed (Store) ZIP file containing `(name, bytes)` entries.
/// The text of a log or settings file whatever its encoding: UTF-16 by its
/// byte order mark (LE or BE), UTF-8 without its mark, and anything else as
/// UTF-8 with the bytes that are not UTF-8 replaced, so no file is left out of
/// the zip for its encoding. A UTF-16 file cut off after an odd byte ends
/// in U+FFFD for it.
fn decode_text(raw_bytes: &[u8]) -> String {
    let utf16 = |remainder: &[u8], data_word: fn([u8; 2]) -> u16| {
        let data_words = remainder
            .chunks_exact(2)
            .map(|chunk| data_word([chunk[0], chunk[1]]));
        let mut contents: String = char::decode_utf16(data_words)
            .map(|item| item.unwrap_or('\u{FFFD}'))
            .collect();
        if !remainder.len().is_multiple_of(2) {
            contents.push('\u{FFFD}');
        }
        contents
    };
    match raw_bytes {
        [0xFF, 0xFE, remainder @ ..] => utf16(remainder, u16::from_le_bytes),
        [0xFE, 0xFF, remainder @ ..] => utf16(remainder, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, remainder @ ..] => String::from_utf8_lossy(remainder).into_owned(),
        _ => String::from_utf8_lossy(raw_bytes).into_owned(),
    }
}

/// Adds the file at `path`, decoded ([`decode_text`]) and redacted
/// ([`sanitize_text`]), to `entries` as `zip_name`; a file that cannot be
/// read is left out.
fn add_text_file(entries: &mut Vec<(String, Vec<u8>)>, zip_name: String, file_path: &Path) {
    if let Ok(raw_bytes) = fs::read(file_path) {
        let clean = sanitize_text(&decode_text(&raw_bytes));
        entries.push((zip_name, clean.into_bytes()));
    }
}

fn write_zip(destination: &Path, entries: &[(String, Vec<u8>)]) -> Result<()> {
    let mut with_context_result =
        File::create(destination).with_context(|| format!("creating {}", destination.display()))?;
    let mut central = Vec::new();
    let mut displacement = 0u32;

    for (name, payload) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32(payload);
        let size = payload.len() as u32;

        // Local file header
        let mut local = Vec::with_capacity(30 + name_bytes.len());
        local.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        local.extend_from_slice(&20u16.to_le_bytes()); // version needed
        const UTF8_NAMES: u16 = 1 << 11;
        local.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes()); // method = Store
        local.extend_from_slice(&0u16.to_le_bytes()); // mod time
        local.extend_from_slice(&0u16.to_le_bytes()); // mod date
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes()); // extra len
        local.extend_from_slice(name_bytes);

        with_context_result.write_all(&local)?;
        with_context_result.write_all(payload)?;

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&UTF8_NAMES.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // method = Store
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&displacement.to_le_bytes());
        central.extend_from_slice(name_bytes);

        displacement = displacement.wrapping_add((local.len() + payload.len()) as u32);
    }

    let cd_offset = displacement;
    let cd_size = central.len() as u32;
    with_context_result.write_all(&central)?;

    // End of central directory record
    let total = entries.len() as u16;
    with_context_result.write_all(&0x0605_4B50u32.to_le_bytes())?;
    with_context_result.write_all(&0u16.to_le_bytes())?;
    with_context_result.write_all(&0u16.to_le_bytes())?;
    with_context_result.write_all(&total.to_le_bytes())?;
    with_context_result.write_all(&total.to_le_bytes())?;
    with_context_result.write_all(&cd_size.to_le_bytes())?;
    with_context_result.write_all(&cd_offset.to_le_bytes())?;
    with_context_result.write_all(&0u16.to_le_bytes())?;
    Ok(())
}

/// The controls file velo reads, the first of its places that is a file,
/// in the order `gameinput::mouse` tries them: `VELO_CONTROLS_INI`
/// (`explicit`, trimmed), `<root>\controls.ini`,
/// `<root>\data\<title_id>\controls.ini`, `<bin>\controls.ini`, then the working folder's (`cwd`).
fn controls_file(
    explicit: Option<&str>,
    root: &Path,
    bin_folder: &Path,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    let explicit = explicit
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(PathBuf::from);
    let mut title_controls = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("data")) {
        let mut folders: Vec<PathBuf> = entries
            .flatten()
            .map(|item| item.path())
            .filter(|item| {
                item.is_dir()
                    && item
                        .file_name()
                        .and_then(|value| value.to_str())
                        .is_some_and(|value| {
                            value.len() == 8 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
            })
            .collect();
        folders.sort();
        for folder in folders {
            title_controls.push(folder.join("controls.ini"));
        }
    }
    explicit
        .into_iter()
        .chain([root.join("controls.ini")])
        .chain(title_controls)
        .chain([bin_folder.join("controls.ini")])
        .chain(cwd.map(|this_cwd| this_cwd.join("controls.ini")))
        .find(|item| item.is_file())
}

/// The data folders to take each title's `crashes.log` and `settings.ini`
/// from, with the folder name they get in the zip: the one velo uses
/// (`configured`, `velo_core::Config`'s: `VELO_DATA_DIR`, else the user's
/// folder) as `data`, and without the variable (`env_set`) the folder beside
/// velo as well, which the launchers point the variable at.
fn data_dirs(
    configured: Option<PathBuf>,
    environment_set: bool,
    root: &Path,
) -> Vec<(&'static str, PathBuf)> {
    let beside = root.join("data");
    match configured {
        Some(folder) if environment_set || folder == beside => vec![("data", folder)],
        Some(folder) => vec![("data", folder), ("data-beside-velo", beside)],
        None => vec![("data", beside)],
    }
}

pub fn run() -> Result<()> {
    let executable = env::current_exe().context("locating velo.exe")?;
    let bin_folder = executable.parent().unwrap_or_else(|| Path::new("."));
    let root = bin_folder.parent().unwrap_or(bin_folder);

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut add_file =
        |zip_name: String, file_path: &Path| add_text_file(&mut entries, zip_name, file_path);

    // 1. logs\*.log beside velo
    for folder in [root.join("logs"), bin_folder.join("logs")] {
        if let Ok(rd) = fs::read_dir(&folder) {
            for ent in rd.flatten() {
                let path_result = ent.path();
                if path_result.is_file()
                    && path_result
                        .extension()
                        .is_some_and(|value| value.eq_ignore_ascii_case("log"))
                {
                    if let Some(name) = path_result
                        .file_name()
                        .map(|item| item.to_string_lossy().into_owned())
                    {
                        add_file(format!("logs/{name}"), &path_result);
                    }
                }
            }
        }
    }

    // 2. options.ini & controls.ini
    let options = root.join("options.ini");
    if options.is_file() {
        add_file("options.ini".to_owned(), &options);
    }
    let explicit = env::var("VELO_CONTROLS_INI").ok();
    if let Some(controls) = controls_file(
        explicit.as_deref(),
        root,
        bin_folder,
        env::current_dir().ok().as_deref(),
    ) {
        add_file("controls.ini".to_owned(), &controls);
    }

    // 3. data\*\crashes.log & settings.ini
    let configured = Config::load().ok().map(|item| item.data_dir);
    let environment_set = env::var_os("VELO_DATA_DIR").is_some_and(|value| !value.is_empty());
    for (prefix, data_folder) in data_dirs(configured, environment_set, root) {
        if let Ok(folder) = fs::read_dir(&data_folder) {
            for ent in folder.flatten() {
                let sub = ent.path();
                if sub.is_dir() {
                    let title_id = sub.file_name().unwrap_or_default().to_string_lossy();
                    for fname in ["crashes.log", "settings.ini"] {
                        let join_result = sub.join(fname);
                        if join_result.is_file() {
                            add_file(format!("{prefix}/{title_id}/{fname}"), &join_result);
                        }
                    }
                }
            }
        }
    }

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_secs());
    let out_folder = if root.join("logs").is_dir() {
        root.join("logs")
    } else {
        root.to_path_buf()
    };
    let zip_path = out_folder.join(format!("velo-logs-{timestamp}.zip"));
    write_zip(&zip_path, &entries)?;

    for (name, _) in &entries {
        println!("in the zip: {name}");
    }
    if entries.is_empty() {
        println!("No log files found yet.");
    }
    let kb = fs::metadata(&zip_path)
        .map_or(0, |value| value.len())
        .div_ceil(1024);
    println!(
        "Logs zipped ({kb} KB, Windows username stripped): {}",
        zip_path.display()
    );
    Ok(())
}

#[cfg(test)]
mod encoding_tests {
    use super::{PROFILES, add_text_file, decode_text};

    #[test]
    fn unicode_entry_names_are_marked_as_utf8_in_both_headers() {
        let name = "logs/日本語.log";
        let destination =
            std::env::temp_dir().join(format!("velo-zip-utf8-{}.zip", std::process::id()));
        super::write_zip(&destination, &[(name.to_owned(), Vec::new())]).unwrap();
        let zip = std::fs::read(&destination).unwrap();
        std::fs::remove_file(destination).unwrap();
        let central = 30 + name.len();
        for (flag_bits, filename) in [(6, 30), (central + 8, central + 46)] {
            assert_ne!(
                u16::from_le_bytes([zip[flag_bits], zip[flag_bits + 1]]) & (1 << 11),
                0
            );
            assert_eq!(&zip[filename..filename + name.len()], name.as_bytes());
        }
    }

    /// A play.log written as UTF-16 LE (with its byte order mark) goes into
    /// the zip, decoded, with the profile path in it redacted. It was left
    /// out before: `fs::read_to_string` refused it and nothing said so.
    #[test]
    fn a_utf16_play_log_is_included_and_redacted() {
        let user = std::env::var("USERNAME").expect("USERNAME, which the redaction reads");
        assert!(user.len() >= 2, "a USERNAME the redaction acts on");
        let root = PROFILES.replace('\\', "/");
        let contents = format!(
            "INFO mods: {PROFILES}\\{user}\\Velo\\bin\\velo.exe\r\nINFO cache: {root}/{user}/Velo\r\nERROR device removed\r\n"
        );
        let mut raw_bytes = vec![0xFF, 0xFE];
        raw_bytes.extend(contents.encode_utf16().flat_map(u16::to_le_bytes));
        let folder = std::env::temp_dir().join(format!("velo-ziplogs-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        let file_path = folder.join("play.log");
        std::fs::write(&file_path, &raw_bytes).expect("the log written");
        let mut entries = Vec::new();
        add_text_file(&mut entries, "logs/play.log".to_owned(), &file_path);
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(entries.len(), 1, "the log is in the zip");
        let actual = String::from_utf8(entries[0].1.clone()).expect("UTF-8 in the zip");
        assert_eq!(
            actual,
            format!(
                "INFO mods: {PROFILES}\\<user>\\Velo\\bin\\velo.exe\r\nINFO cache: {root}/<user>/Velo\r\nERROR device removed\r\n"
            )
        );
    }

    #[test]
    fn every_encoding_decodes() {
        let raw_bytes: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain("é ok".encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(decode_text(&raw_bytes), "é ok", "UTF-16 BE");
        // Cut off after an odd byte, and a lone surrogate: each a U+FFFD.
        assert_eq!(
            decode_text(&[0xFF, 0xFE, b'o', 0, b'k', 0, b'!']),
            "ok\u{FFFD}"
        );
        assert_eq!(decode_text(&[0xFF, 0xFE, 0x00, 0xD8, b'a', 0]), "\u{FFFD}a");
        assert_eq!(
            decode_text(b"\xEF\xBB\xBFkey = 1"),
            "key = 1",
            "UTF-8 without its mark"
        );
        assert_eq!(decode_text("plain é".as_bytes()), "plain é");
        // A code-page byte (0xE9, é in Windows-1252) is replaced, the rest kept.
        assert_eq!(
            decode_text(b"caf\xE9 crash at +0x19f4f58"),
            "caf\u{FFFD} crash at +0x19f4f58"
        );
    }
}

#[cfg(test)]
mod place_tests {
    use super::{controls_file, data_dirs};
    use std::env;
    use std::path::{Path, PathBuf};
    use std::process;

    fn scratch(name: &str) -> PathBuf {
        let folder = env::temp_dir().join(format!("velo-ziplogs-{name}-{}", process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        folder
    }

    /// The controls file velo loads, in velo's order: `VELO_CONTROLS_INI`,
    /// beside the folder of `bin`, the title's data folder there, then `bin`.
    #[test]
    fn the_controls_file_is_the_one_velo_reads() {
        let root = scratch("controls");
        let bin = root.join("bin");
        let title = root.join("data").join("1234ABCD");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&title).unwrap();
        assert_eq!(controls_file(None, &root, &bin, None), None);
        // The working folder comes last, as in the game's loader.
        let cwd = root.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join("controls.ini"), "w").unwrap();
        assert_eq!(
            controls_file(None, &root, &bin, Some(&cwd)),
            Some(cwd.join("controls.ini"))
        );
        std::fs::write(bin.join("controls.ini"), "a").unwrap();
        assert_eq!(
            controls_file(None, &root, &bin, None),
            Some(bin.join("controls.ini"))
        );
        assert_eq!(
            controls_file(None, &root, &bin, Some(&cwd)),
            Some(bin.join("controls.ini"))
        );
        std::fs::write(title.join("controls.ini"), "b").unwrap();
        assert_eq!(
            controls_file(None, &root, &bin, None),
            Some(title.join("controls.ini"))
        );
        std::fs::write(root.join("controls.ini"), "c").unwrap();
        assert_eq!(
            controls_file(None, &root, &bin, None),
            Some(root.join("controls.ini"))
        );
        let elsewhere = root.join("mine.ini");
        std::fs::write(&elsewhere, "d").unwrap();
        let given = format!(" {} ", elsewhere.display());
        assert_eq!(
            controls_file(Some(&given), &root, &bin, None),
            Some(elsewhere.clone())
        );
        // A path given that is not there: velo goes on to its own places.
        let missing = root.join("missing.ini").display().to_string();
        assert_eq!(
            controls_file(Some(&missing), &root, &bin, None),
            Some(root.join("controls.ini"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Without `VELO_DATA_DIR` velo keeps its data in the user's folder
    /// (`velo_core::Config`): that one is taken, and the folder beside velo
    /// too, as the launchers use it. With the variable, that folder only.
    #[test]
    fn the_data_folders_are_the_ones_velo_writes() {
        let root = Path::new("L:/Velo");
        let user = PathBuf::from("U:/AppData/Local/velo/data");
        assert_eq!(
            data_dirs(Some(user.clone()), false, root),
            vec![
                ("data", user.clone()),
                ("data-beside-velo", root.join("data"))
            ]
        );
        let path_buffer = PathBuf::from("D:/saves");
        assert_eq!(
            data_dirs(Some(path_buffer.clone()), true, root),
            vec![("data", path_buffer)]
        );
        // The launchers point the variable beside velo: one folder, once.
        assert_eq!(
            data_dirs(Some(root.join("data")), false, root),
            vec![("data", root.join("data"))]
        );
        assert_eq!(
            data_dirs(None, false, root),
            vec![("data", root.join("data"))]
        );
    }
}
