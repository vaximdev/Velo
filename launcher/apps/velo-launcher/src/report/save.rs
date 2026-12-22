use super::*;
use std::env;
use std::iter;
use std::sync::LazyLock;
use std::time::SystemTime;

const MAX_SAVE: u64 = 8 << 20;
const COMPANION: u64 = 128 << 10;

fn container_folder(name: &str) -> String {
    let digest = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    const SAFE: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_');
    let readable: String = utf8_percent_encode(name, SAFE)
        .flat_map(str::chars)
        .take(100)
        .collect();
    format!("{readable}~{digest:016x}")
}

fn manifest_blobs(mut raw_bytes: &[u8], folder: &str) -> Option<usize> {
    let mut total = 0usize;
    while !raw_bytes.is_empty() {
        let (length, tail) = raw_bytes.split_first_chunk::<4>()?;
        let (value, remainder) = tail.split_at_checked(u32::from_le_bytes(*length) as usize)?;
        let contents = std::str::from_utf8(value).ok()?;
        if total == 0 && !container_folder(contents).eq_ignore_ascii_case(folder) {
            return None;
        }
        total += 1;
        raw_bytes = remainder;
    }
    total.checked_sub(2)
}

fn version_number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix('v')?;
    if digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

#[cfg(unix)]
fn open_plain(root: &Path, relative: &Path) -> Result<fs::File> {
    use rustix::fs::{Mode, OFlags, openat};
    let mut raw_handle = fs::File::open(root)?;
    for piece in relative {
        raw_handle = openat(
            &raw_handle,
            piece,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?
        .into();
    }
    Ok(raw_handle)
}

#[cfg(windows)]
fn open_plain(root: &Path, relative: &Path) -> Result<fs::File> {
    use std::os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    };
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW,
        },
    };
    let file_path = root.join(relative);
    let file = fs::File::options()
        .read(true)
        .share_mode(1)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&file_path)?;
    ensure!(
        file.metadata()?.file_attributes() & 0x400 == 0,
        "Save is a reparse point"
    );
    let mut buffer = vec![0; 32768];
    let n = unsafe {
        GetFinalPathNameByHandleW(
            HANDLE(file.as_raw_handle()),
            &mut buffer,
            FILE_NAME_NORMALIZED,
        )
    } as usize;
    ensure!(
        n > 0
            && n < buffer.len()
            && std::ffi::OsString::from_wide(&buffer[..n]) == file_path.canonicalize()?.as_os_str(),
        "Save path changed"
    );
    Ok(file)
}

#[derive(PartialEq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
}

fn checked_file(root: &Path, relative: &Path) -> Result<Option<(fs::File, Stamp)>> {
    let file_path = inside(root, relative)?;
    if !file_path.try_exists()? || file_path.is_dir() {
        return Ok(None);
    }
    ensure!(file_path.is_file(), "Expected a plain save file");
    let file = open_plain(root, relative)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "Expected a plain save file");
    inside(root, relative)?;
    Ok(Some((
        file,
        Stamp {
            len: meta.len(),
            modified: meta.modified()?,
        },
    )))
}

fn read_file(file: fs::File, timestamp: &Stamp) -> Result<Vec<u8>> {
    ensure!(timestamp.len <= MAX_SAVE, "Save snapshot exceeds 8 MiB");
    let mut payload = Vec::new();
    (&file).take(timestamp.len + 1).read_to_end(&mut payload)?;
    ensure!(
        payload.len() as u64 == timestamp.len && file.metadata()?.modified()? == timestamp.modified,
        "Save changed while reading"
    );
    Ok(payload)
}

struct Committed {
    config: String,
    folder: String,
    version: u64,
    modified: SystemTime,
    size: u64,
    manifest_hash: String,
    files: Vec<Stamp>,
}

fn committed(
    root: &Path,
    file_path: &Path,
    config: &str,
    folder: &str,
) -> Result<Option<Committed>> {
    let container = file_path.join(config).join(folder);
    let mut versions = Vec::new();
    for record in fs::read_dir(inside(root, &container)?)? {
        if let Some(n) = record?.file_name().to_str().and_then(version_number) {
            versions.push(n);
        }
    }
    versions.sort_unstable_by(|first, second| second.cmp(first));
    'versions: for version in versions {
        let dir = container.join(format!("v{version}"));
        if !inside(root, &dir)?.is_dir() {
            continue;
        }
        let Some((file, timestamp)) = checked_file(root, &dir.join("manifest"))? else {
            continue;
        };
        let raw_bytes = read_file(file, &timestamp)?;
        let Some(blobs) = manifest_blobs(&raw_bytes, folder) else {
            continue;
        };
        ensure!(blobs < u16::MAX as usize, "Too many save files");
        let mut size = timestamp.len;
        let mut modified = timestamp.modified;
        let mut files = vec![timestamp];
        for index in 0..blobs {
            let Some((_, timestamp)) = checked_file(root, &dir.join(index.to_string()))? else {
                continue 'versions;
            };
            modified = modified.max(timestamp.modified);
            size = size
                .checked_add(timestamp.len)
                .context("Save size overflow")?;
            files.push(timestamp);
        }
        return Ok(Some(Committed {
            config: config.to_owned(),
            folder: folder.to_owned(),
            version,
            modified,
            size,
            manifest_hash: digest(&raw_bytes),
            files,
        }));
    }
    Ok(None)
}

pub(super) fn load(root: &Path, entries: &mut Map<Vec<u8>>) -> Result<()> {
    no_cache(root)?;
    for file_path in root.ancestors().filter(|item| !item.as_os_str().is_empty()) {
        no_link(file_path)?;
    }
    let root = resolved_root(root)?;
    let identifier = discover::title_id(&root, None);
    let scid = discover::scid(&identifier);
    let path_buffer = PathBuf::from(discover::saves_rel(&identifier));
    let mut located = Vec::new();
    for record in fs::read_dir(inside(&root, &path_buffer)?).context("No local saves found")? {
        let Ok(config) = record?.file_name().into_string() else {
            continue;
        };
        if !config.eq_ignore_ascii_case(&scid) && !config.eq_ignore_ascii_case("default") {
            continue;
        }
        let dir = path_buffer.join(&config);
        for record in fs::read_dir(inside(&root, &dir)?)? {
            let Ok(folder) = record?.file_name().into_string() else {
                continue;
            };
            if folder.contains('.')
                || !folder.contains('~')
                || !inside(&root, &dir.join(&folder))?.is_dir()
            {
                continue;
            }
            if let Some(v) = committed(&root, &path_buffer, &config, &folder)? {
                located.push(v);
            }
        }
    }
    let active = &located
        .iter()
        .max_by_key(|this_located| {
            (
                this_located.modified,
                this_located.config.eq_ignore_ascii_case(&scid),
                &this_located.config,
            )
        })
        .context("No complete local save found")?
        .config;
    let main = located
        .iter()
        .filter(|this_located| &this_located.config == active && this_located.size > COMPANION)
        .max_by_key(|this_located| (this_located.modified, &this_located.folder))
        .map(|item| &item.folder);
    let mut remaining = MAX_SAVE;
    for item in located.iter().filter(|this_located| {
        &this_located.config == active
            && (this_located.size <= COMPANION || Some(&this_located.folder) == main)
    }) {
        remaining = remaining
            .checked_sub(item.size)
            .context("Save snapshot exceeds 8 MiB")?;
        ensure!(
            entries.len() + item.files.len() < u16::MAX as usize,
            "Too many report files"
        );
        let dir = format!("{}/{}/v{}", item.config, item.folder, item.version);
        let names = iter::once("manifest".to_owned()).chain((0..).map(|index| index.to_string()));
        for (timestamp, name) in item.files.iter().zip(names) {
            let relative = format!("{dir}/{name}");
            let (file, current_time) =
                checked_file(&root, &path_buffer.join(&relative))?.context("Save disappeared")?;
            ensure!(&current_time == timestamp, "Save changed during report");
            let payload = read_file(file, timestamp)?;
            if name == "manifest" {
                ensure!(
                    digest(&payload) == item.manifest_hash,
                    "Save manifest changed"
                );
            }
            entries.insert(format!("save/{relative}"), payload);
        }
    }
    Ok(())
}

pub(super) fn patterns(canaries: &[&str]) -> Result<regex::bytes::RegexSet> {
    let mut patterns = Vec::new();
    let user = env::var("USERNAME")
        .ok()
        .filter(|item| include_canary("USERNAME", item));
    let user_folder = ["", "users", ""].join("/");
    for needle in [
        "privacy_canary",
        &user_folder,
        "/home/",
        "bearer ",
        "token=",
        "/unattend/",
    ]
    .into_iter()
    .chain(canaries.iter().copied())
    .chain(user.as_deref())
    .filter(|item| !item.is_empty())
    {
        for form in [needle.replace('\\', "/"), needle.replace('/', r"\")] {
            for contents in [form.to_lowercase(), form.to_uppercase()] {
                patterns.push(regex::escape(&contents));
                patterns.push(
                    contents
                        .encode_utf16()
                        .flat_map(u16::to_le_bytes)
                        .map(|item| format!(r"\x{item:02x}"))
                        .collect(),
                );
            }
        }
    }
    patterns.push(r"(?:[\w.+-]\x00)+@\x00(?:[\w.-]\x00)+\.\x00(?:[a-z]\x00){2,}".into());
    let blocked = regex::bytes::RegexSetBuilder::new(patterns)
        .unicode(false)
        .case_insensitive(true)
        .build()?;
    Ok(blocked)
}

fn contains_email(payload: &[u8]) -> bool {
    static EMAIL: LazyLock<regex::bytes::Regex> =
        LazyLock::new(|| regex::bytes::Regex::new(r"(?i-u)[\w.+-]+@[\w.-]+\.[a-z]{2,}").unwrap());
    fn text_edge(mut edge: &[u8], earlier: bool) -> bool {
        if earlier {
            while edge.first().is_some_and(|value| value & 0xc0 == 0x80) {
                edge = &edge[1..];
            }
        } else if let Err(error) = std::str::from_utf8(edge)
            && error.error_len().is_none()
        {
            edge = &edge[..error.valid_up_to()];
        }
        std::str::from_utf8(edge).is_ok_and(|contents| {
            contents.chars().all(|character| {
                !character.is_control() || character.is_whitespace() || character == '\0'
            })
        })
    }
    EMAIL.find_iter(payload).any(|address| {
        let earlier = &payload[..address.start()];
        let later = &payload[address.end()..];
        let length = address.len();
        length >= 11
            || earlier.ends_with(&[0])
            || later.starts_with(&[0])
            || earlier.ends_with(&[length as u8])
            || (text_edge(&earlier[earlier.len().saturating_sub(4)..], true)
                && text_edge(&later[..later.len().min(4)], false))
    })
}

pub(super) fn scan(payload: &[u8], blocked: &regex::bytes::RegexSet) -> Result<()> {
    ensure!(
        !blocked.is_match(payload) && !contains_email(payload),
        "Save blocked by privacy check. Turn off Include latest save and try again."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    const SCID: &str = "00000000-0000-0000-0000-00001234abcd";
    const SLOT: &str = "slot~6a771618f6fe31d1";

    fn plan(root: &Path, include_save: bool) -> ReportPlan<'_> {
        ReportPlan {
            root,
            include_save,
            version: "v0.6.0",
            canaries: &["PersonalName", "OfficeHost"],
            hardware: None,
        }
    }

    fn config(root: &Path) -> PathBuf {
        root.join("data/1234ABCD/saves/0009000000000001").join(SCID)
    }

    fn manifest(name: &str, display: &str, total: usize) -> Vec<u8> {
        let mut output = Vec::new();
        for item in [name.to_owned(), display.to_owned()]
            .into_iter()
            .chain((0..total).map(|index| format!("blob{index}")))
        {
            output.extend_from_slice(&(item.len() as u32).to_le_bytes());
            output.extend_from_slice(item.as_bytes());
        }
        output
    }

    fn version(
        config: &Path,
        name: &str,
        contents: &str,
        blobs: &[&[u8]],
        time: u64,
    ) -> Result<PathBuf> {
        let file_path = config.join(container_folder(name)).join(contents);
        fs::create_dir_all(&file_path)?;
        fs::write(file_path.join("manifest"), manifest(name, "", blobs.len()))?;
        for (index, blob) in blobs.iter().enumerate() {
            fs::write(file_path.join(index.to_string()), blob)?;
        }
        for record in fs::read_dir(&file_path)? {
            fs::File::options()
                .write(true)
                .open(record?.path())?
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_600_000_000 + time))?;
        }
        Ok(file_path)
    }

    fn read_snapshot(root: &Path, enabled: bool) -> Result<Map<Vec<u8>>> {
        let file = build(plan(root, enabled))?;
        assert!(
            file.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("velo-bug-report-v0.6.0-")
        );
        let mut zip = zip::ZipArchive::new(fs::File::open(file)?)?;
        let mut files = Map::new();
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index)?;
            let mut raw_bytes = vec![];
            entry.read_to_end(&mut raw_bytes)?;
            if entry.name().starts_with("save/") {
                assert!(files.insert(entry.name().to_owned(), raw_bytes).is_none());
            } else if matches!(entry.name(), "logs/play.log" | "logs/system.log") {
                let contents = std::str::from_utf8(&raw_bytes)?;
                assert!(contents.contains("fg_boot base=60"), "{contents}");
                assert!(
                    !contents.contains("PersonalName") && !contents.contains("OfficeHost"),
                    "{contents}"
                );
            }
        }
        if root.join("logs").exists() {
            zip.by_name("logs/system.log")?;
            zip.by_name("logs/play.log")?;
        }
        Ok(files)
    }

    #[test]
    fn complete_drop_in_snapshot_is_opt_in_and_preserves_companions() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let cfg = config(root);
        let small = vec![1; 2048];
        let settings = vec![2; 8192];
        let slot = vec![3; 220 * 1024];
        version(&cfg, "Profile", "v1", &[&small], 50)?;
        version(&cfg, "Settings", "v3", &[&settings], 30)?;
        version(&cfg, "older", "v2", &[&vec![4; 200 * 1024]], 10)?;
        version(&cfg, "slot", "v10", &[&slot, b"metadata"], 20)?;
        for item in ["v9", "v11.new", "v0", "v012", "v+13", "v-14"] {
            version(&cfg, "slot", item, &[b"PersonalName"], 60)?;
        }
        let deleted = version(&cfg, "deleted", "v2", &[b"OfficeHost"], 70)?;
        let folder = deleted.parent().unwrap();
        fs::rename(folder, folder.with_extension("gone"))?;
        version(
            &cfg.with_file_name("default"),
            "previous",
            "v2",
            &[b"OfficeHost"],
            40,
        )?;
        version(
            &cfg.with_file_name("unrelated"),
            "other",
            "v9",
            &[b"OfficeHost"],
            100,
        )?;
        fs::create_dir(root.join("logs"))?;
        for log in ["play.log", "system.log"] {
            fs::write(
                root.join("logs").join(log),
                b"fg_boot base=60 path=C:\\Users\\PersonalName\\game\n\\\\OfficeHost\\share\\log",
            )?;
        }
        assert!(read_snapshot(root, false)?.is_empty());
        let files = read_snapshot(root, true)?;
        assert_eq!(files.len(), 7);
        for (name, v, payload) in [
            ("Profile", "v1", small),
            ("Settings", "v3", settings),
            ("slot", "v10", slot),
        ] {
            let dir = format!("save/{SCID}/{}/{v}", container_folder(name));
            assert_eq!(files[&format!("{dir}/0")], payload);
            assert_eq!(
                files[&format!("{dir}/manifest")],
                manifest(name, "", if name == "slot" { 2 } else { 1 })
            );
        }
        assert_eq!(files[&format!("save/{SCID}/{SLOT}/v10/1")], b"metadata");
        Ok(())
    }

    #[test]
    fn dynamic_title_and_newest_config_select_only_complete_versions() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        version(&config(root), "wrong-title", "v1", &[b"PersonalName"], 100)?;
        fs::write(
            root.join("MicrosoftGame.config"),
            "<TitleId>deadc0de</TitleId>",
        )?;
        let cfg = root.join("data/DEADC0DE/saves/0009000000000001/default");
        version(
            &cfg.with_file_name("00000000-0000-0000-0000-0000deadc0de"),
            "old",
            "v1",
            &[b"OfficeHost"],
            1,
        )?;
        version(&cfg, "slot", "v2", &[b"complete"], 2)?;
        let torn = version(&cfg, "slot", "v3", &[b"OfficeHost", b"missing"], 3)?;
        fs::remove_file(torn.join("1"))?;
        let bad = version(&cfg, "slot", "v4", &[b"OfficeHost"], 4)?;
        fs::write(bad.join("manifest"), manifest("other", "", 1))?;
        let broken = version(&cfg, "slot", "v5", &[b"OfficeHost"], 5)?;
        fs::write(broken.join("manifest"), b"\xff\xff\xff\xff")?;
        let files = read_snapshot(root, true)?;
        assert_eq!(files.len(), 2);
        assert_eq!(files[&format!("save/default/{SLOT}/v2/0")], b"complete");
        Ok(())
    }

    #[test]
    fn engine_manifest_and_folder_rules() {
        assert_eq!(
            container_folder("a b/c.d"),
            "a%20b%2Fc%2Ed~4d6e6b9eb7a610c6"
        );
        assert_eq!(container_folder("ç-_").split('~').next(), Some("%C3%A7-_"));
        assert_eq!(container_folder(&".".repeat(90)).find('~'), Some(100));
        assert_eq!(
            manifest_blobs(&manifest("slot", "", 0), &SLOT.to_uppercase()),
            Some(0)
        );
        let mut bad = manifest("slot", "", 1);
        *bad.last_mut().unwrap() = 255;
        for payload in [&bad[..], &bad[..8], &bad[..bad.len() - 1], &[]] {
            assert_eq!(manifest_blobs(payload, SLOT), None);
        }
        for bad in ["v0", "v01", "v+1", "v-1", "v1.new", "v18446744073709551616"] {
            assert_eq!(version_number(bad), None);
        }
    }
    fn binary_save(length: usize) -> Vec<u8> {
        let mut random_seed = 0x1234_abcd_u32;
        (0..length)
            .map(|_| {
                random_seed ^= random_seed << 13;
                random_seed ^= random_seed >> 17;
                random_seed ^= random_seed << 5;
                random_seed as u8
            })
            .collect()
    }

    #[test]
    fn email_checks_distinguish_text_from_binary_noise() -> Result<()> {
        let blocked = patterns(&[])?;
        let mut raw_bytes = binary_save(7 << 20);
        scan(&raw_bytes, &blocked)?;
        let displacement = raw_bytes.len() / 2 + 1;
        let fragment = b"\xe1UXS@n.WX\x04";
        raw_bytes[displacement..displacement + fragment.len()].copy_from_slice(fragment);
        scan(&raw_bytes, &blocked)?;
        for contents in ["alice@example.com", "Alice+test@Sub.Example.ORG"] {
            for encoded in [
                contents.as_bytes().to_vec(),
                contents.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            ] {
                let mut payload = raw_bytes.clone();
                payload[displacement..displacement + encoded.len()].copy_from_slice(&encoded);
                assert!(scan(&payload, &blocked).is_err());
            }
        }
        for short in [
            "x@y.co",
            "contact <x@y.io>",
            "\0x@y.co\0",
            "“li@qq.com”",
            "für:jo@gmx.de\n",
            "Grüße:jo@gmx.de ",
            "邮箱:li@qq.com。",
            "用户：li@qq.com。谢谢",
            "\x09\0\0\0jo@gmx.de\x01",
            "\x09\0jo@gmx.de\x01",
            "\x09jo@gmx.de\x01",
            "\x01tom@me.com\0",
            "\0tom@me.com\x01",
        ] {
            assert!(scan(short.as_bytes(), &blocked).is_err(), "{short:?}");
        }
        Ok(())
    }

    #[test]
    fn binary_save_round_trips_in_report() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let payload = binary_save(512 * 1024);
        assert!((0..=255).all(|index| payload.contains(&index)));
        assert!(payload.windows(2).any(|pair| pair == b":/"));
        assert!(payload.windows(2).any(|pair| pair == br":\"));
        version(&config(tempdir_result.path()), "slot", "v1", &[&payload], 1)?;
        assert_eq!(
            read_snapshot(tempdir_result.path(), true)?[&format!("save/{SCID}/{SLOT}/v1/0")],
            payload
        );
        Ok(())
    }

    #[test]
    fn private_bytes_anywhere_block_the_entire_report() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let cfg = config(root);
        let small = version(&cfg, "profile", "v1", &[b"ok", b"ok"], 1)?;
        let large = version(&cfg, "slot", "v1", &[&binary_save(512 * 1024), b"ok"], 2)?;
        for folder in [&small, &large] {
            for leaf in ["0", "1"] {
                let file_path = folder.join(leaf);
                let initial = fs::read(&file_path)?;
                let secret = r"C:\Users\alice\";
                for marker in [
                    secret.as_bytes().to_vec(),
                    secret.encode_utf16().flat_map(u16::to_le_bytes).collect(),
                ] {
                    fs::write(&file_path, [b"x".as_slice(), &marker, &initial].concat())?;
                    assert!(
                        build(plan(root, true))
                            .unwrap_err()
                            .to_string()
                            .contains("privacy")
                    );
                    assert!(!root.join("reports").exists());
                }
                fs::write(&file_path, &initial)?;
            }
        }
        for secret in [
            "OfficeHost",
            "PersonalName",
            "privacy_canary",
            "/home/alice/",
            "/unattend/",
        ] {
            fs::write(small.join("manifest"), manifest("profile", secret, 2))?;
            assert!(
                build(plan(root, true))
                    .unwrap_err()
                    .to_string()
                    .contains("privacy")
            );
        }
        fs::write(small.join("manifest"), manifest("profile", "", 2))?;
        let mut summary = plan(root, true);
        let path_only = format!("{SLOT}/v1/1");
        let canaries = [path_only.as_str()];
        summary.canaries = &canaries;
        assert!(build(summary).unwrap_err().to_string().contains("privacy"));
        assert!(!root.join("reports").exists());
        Ok(())
    }

    #[test]
    fn steam_id3_in_a_save_blocks_the_report_for_short_and_long_accounts() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("root");
        let clean = binary_save(64 * 1024);
        let blob = version(&config(&root), "slot", "v1", &[&clean], 1)?.join("0");
        let record = format!("save/{SCID}/{SLOT}/v1/0");
        for account in [0, 7, 42, 9999, 123456789] {
            let steam = tempdir_result.path().join(format!("steam-{account}"));
            fs::create_dir_all(steam.join("userdata").join(account.to_string()))?;
            let owned = runtime_canaries(&root, std::slice::from_ref(&steam));
            let canaries: Vec<_> = owned.iter().map(String::as_str).collect();
            let blocked = patterns(&canaries)?;
            for identifier in [
                format!("[U:1:{account}]"),
                format!("[u:1:{account}]"),
                format!("[U:1:{account}:1]"),
            ] {
                for marker in [
                    identifier.as_bytes().to_vec(),
                    identifier
                        .encode_utf16()
                        .flat_map(u16::to_le_bytes)
                        .collect(),
                ] {
                    let leaked = [&clean[..1001], &marker, &clean[1001..]].concat();
                    assert!(scan(&leaked, &blocked).is_err(), "{identifier}");
                    fs::write(&blob, &leaked)?;
                    let mut summary = plan(&root, true);
                    summary.canaries = &canaries;
                    let rejected = build(summary).unwrap_err().to_string();
                    assert!(rejected.contains("privacy"), "{identifier}: {rejected}");
                    assert!(!root.join("reports").exists(), "{identifier}");
                }
            }
            fs::write(&blob, &clean)?;
            scan(&clean, &blocked)?;
            for include_save in [false, true] {
                let mut summary = plan(&root, include_save);
                summary.canaries = &canaries;
                let mut zip = zip::ZipArchive::new(fs::File::open(build(summary)?)?)?;
                let mut stored = vec![];
                if include_save {
                    zip.by_name(&record)?.read_to_end(&mut stored)?;
                    assert_eq!(stored, clean, "{account}");
                } else {
                    assert!(zip.by_name(&record).is_err(), "{account}");
                }
            }
            fs::remove_dir_all(root.join("reports"))?;
        }
        Ok(())
    }

    #[test]
    fn combined_snapshot_and_classic_zip_limits_are_enforced() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let cfg = config(root);
        let slot = version(&cfg, "slot", "v1", &[b"ok"], 1)?;
        version(&cfg, "profile", "v1", &[&[1; 2048]], 2)?;
        fs::File::create(slot.join("0"))?.set_len(MAX_SAVE - 1024)?;
        assert!(
            build(plan(root, true))
                .unwrap_err()
                .to_string()
                .contains("8 MiB")
        );
        fs::write(
            slot.join("manifest"),
            manifest("slot", "", u16::MAX as usize),
        )?;
        assert!(
            build(plan(root, true))
                .unwrap_err()
                .to_string()
                .contains("Too many")
        );
        assert!(!root.join("reports").exists());
        Ok(())
    }

    #[test]
    fn exact_companion_boundary_and_report_cap() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let cfg = config(root);
        for (time, name) in [(1, "boundary"), (2, "over"), (3, "main")] {
            let folder = version(&cfg, name, "v1", &[b""], time)?;
            let size = if time == 3 {
                7 << 20
            } else {
                COMPANION + time - 1
            };
            fs::File::create(folder.join("0"))?
                .set_len(size - folder.join("manifest").metadata()?.len())?;
            fs::File::options()
                .write(true)
                .open(folder.join("0"))?
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_600_000_000 + time))?;
        }
        let mut entries = Map::new();
        load(root, &mut entries)?;
        assert_eq!(entries.len(), 4);
        assert!(
            entries.keys().all(
                |lookup_key| lookup_key.contains("/boundary~") || lookup_key.contains("/main~")
            )
        );
        let logs = root.join("logs");
        fs::create_dir(&logs)?;
        let sample = "game_ready\n".repeat(LOG as usize / 11);
        for name in [
            "play.log",
            "play.log.err",
            "system.log",
            "plugins.log",
            "session.log",
        ] {
            fs::write(logs.join(name), &sample)?;
        }
        assert!(
            build(plan(root, true))
                .unwrap_err()
                .to_string()
                .contains("16 MiB")
        );
        assert!(!root.join("reports").exists());
        Ok(())
    }

    #[test]
    fn linked_save_refused() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let folder = version(&config(root), "slot", "v1", &[b"ok"], 1)?;
        let outside = tempfile::tempdir()?;
        let payload = outside.path().join("0");
        fs::write(&payload, "private")?;
        fs::copy(folder.join("manifest"), outside.path().join("manifest"))?;
        fs::remove_file(folder.join("0"))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&payload, folder.join("0"))?;
        #[cfg(windows)]
        {
            let junction = resolved_root(&folder)?;
            fs::remove_file(folder.join("manifest"))?;
            fs::remove_dir(&folder)?;
            ensure!(
                std::process::Command::new("cmd")
                    .args(["/c", "mklink", "/J"])
                    .arg(&junction)
                    .arg(outside.path())
                    .status()?
                    .success()
            );
        }
        assert!(build(plan(root, true)).is_err());
        assert!(!root.join("reports").exists());
        assert!(build(plan(root, false)).is_ok());
        #[cfg(windows)]
        fs::remove_dir(&folder)?;
        assert_eq!(fs::read_to_string(payload)?, "private");
        Ok(())
    }
}
