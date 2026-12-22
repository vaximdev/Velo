mod save;
use super::*;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::env;
use std::env::consts::ARCH;
use std::env::consts::OS;
use std::io::ErrorKind;
use std::io::{Cursor, Seek, SeekFrom};
use std::sync::LazyLock;
use std::thread;
use velo_settings::velo_config::VeloConfig;

const LOG: u64 = 2 << 20;
const ZIP: usize = 16 << 20;
const MAX_CACHE_WALK: usize = 20_000;

pub fn decode(code: u32) -> &'static str {
    match code {
        0x887a0005 => "Graphics device removed. Check GPU driver and NVIDIA shader heap size.",
        0x887a0006 => "Graphics device hung. Try a clean session without frame generation or mods.",
        0xc0000005 => "Access violation. Try the last working settings.",
        1 => "Generic exit 1. Verify signed files and check Windows Security for matching events.",
        0 => "Clean exit",
        _ => "Unclassified exit",
    }
}

fn code(contents: &str) -> Option<u32> {
    if let Some(v) = contents
        .strip_prefix("0x")
        .or_else(|| contents.strip_prefix("0X"))
    {
        u32::from_str_radix(v, 16).ok()
    } else {
        contents
            .parse::<i32>()
            .map(|item| item as u32)
            .ok()
            .or_else(|| contents.parse().ok())
    }
}

pub fn issue_url(build: &str, crash: u32) -> Result<String> {
    ensure!(
        !build.is_empty()
            && build.len() <= 48
            && build
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
    );
    let title = format!("Launch problem {build}");
    let content = format!("Build {build}\nExit 0x{crash:08X}\n{}", decode(crash));
    let s = format!(
        "https://updates.velo.invalid/issues/new?title={}&body={}",
        utf8_percent_encode(&title, NON_ALPHANUMERIC),
        utf8_percent_encode(&content, NON_ALPHANUMERIC)
    );
    ensure!(s.len() <= 1800);
    Ok(s)
}

const GENERIC_USERNAMES: &[&str] = &[
    "user",
    "users",
    "admin",
    "administrator",
    "root",
    "player",
    "gamer",
    "owner",
    "default",
    "system",
    "desktop",
    "public",
    "windows",
    "guest",
];

fn generic_username(contents: &str) -> bool {
    GENERIC_USERNAMES
        .iter()
        .any(|this_generic_username| this_generic_username.eq_ignore_ascii_case(contents.trim()))
}

fn replace_ci(hay: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return hay.to_owned();
    }
    if !needle.is_ascii() {
        return hay.replace(needle, with);
    }
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    let mut output = String::with_capacity(hay.len());
    let (mut i, mut copied) = (0, 0);
    while i + n.len() <= h.len() {
        if h[i..i + n.len()].eq_ignore_ascii_case(n) {
            output.push_str(&hay[copied..i]);
            output.push_str(with);
            i += n.len();
            copied = i;
        } else {
            i += 1;
        }
    }
    output.push_str(&hay[copied..]);
    output
}

fn push_path_variants(texts: &mut Vec<String>, contents: &str) {
    let trimmed = contents.trim().trim_end_matches(['\\', '/']);
    if trimmed.len() < 3 {
        return;
    }
    for form in [
        trimmed.to_owned(),
        trimmed.replace('\\', "/"),
        trimmed.replace('/', "\\"),
        trimmed.replace(['/', '\\'], "\\\\"),
    ] {
        if !texts
            .iter()
            .any(|this_text| this_text.eq_ignore_ascii_case(&form))
        {
            texts.push(form);
        }
    }
}

fn strip_ansi(contents: &str) -> String {
    static ANSI_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?:\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\))")
            .unwrap()
    });
    ANSI_RE.replace_all(contents, "").into_owned()
}

struct Redactor {
    roots: Vec<String>,
    homes: Vec<String>,
    host: Option<String>,
    user: Option<String>,
}

impl Redactor {
    fn for_root(root: &Path) -> Self {
        let mut roots = Vec::new();
        push_path_variants(&mut roots, &root.to_string_lossy());
        if let Ok(canon) = root.canonicalize() {
            push_path_variants(&mut roots, &canon.to_string_lossy());
        }
        roots.sort_by_key(|this_root| Reverse(this_root.len()));

        let mut homes = Vec::new();
        for lookup_key in [
            "USERPROFILE",
            "HOME",
            "HOMEPATH",
            "LOCALAPPDATA",
            "APPDATA",
            "PROGRAMDATA",
        ] {
            if let Ok(v) = env::var(lookup_key) {
                push_path_variants(&mut homes, &v);
            }
        }
        homes.sort_by_key(|home| Reverse(home.len()));

        let host = env::var("COMPUTERNAME")
            .ok()
            .map(|item| item.trim().to_owned())
            .filter(|item| item.len() >= 2);
        let user = ["USERNAME", "USER"]
            .into_iter()
            .filter_map(|item| env::var(item).ok())
            .map(|item| item.trim().to_owned())
            .find(|item| include_canary("USERNAME", item) && !generic_username(item));

        Self {
            roots,
            homes,
            host,
            user,
        }
    }

    fn text(&self, raw_value: &str) -> String {
        static DISPLAY_DEV: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?i)\\\\\.\\(DISPLAY\d+)").unwrap());
        static URL_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r#"(?i)\b(?:https?|ftp|file)://[^\s"'<>|]+"#).unwrap()
        });
        static QUOTED_DQ_PATH: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(
                r#"(?i)"(?:\\\\\?\\)?(?:[a-z]:[\\/]|\\\\|/(?:home|users|var|tmp|mnt|root|private|volumes|opt)/)[^"\r\n]+""#,
            )
            .unwrap()
        });
        static QUOTED_SQ_PATH: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(
                r#"(?i)'(?:\\\\\?\\)?(?:[a-z]:[\\/]|\\\\|/(?:home|users|var|tmp|mnt|root|private|volumes|opt)/)[^'\r\n]+'"#,
            )
            .unwrap()
        });
        static WIN_PATH: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r#"(?i)(?:\\\\\?\\)?(?:[a-z]:[\\/]|\\\\)[^\s"'<>|,;)\]]+"#).unwrap()
        });
        static UNIX_PATH: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(
                r#"(?i)(?:/(?:home|users|var|tmp|mnt|root|private|volumes|opt)/[^\s"'<>|,;)\]]+|\\(?:users|home)\\[^\s"'<>|,;)\]]+)"#,
            )
            .unwrap()
        });
        static STEAM_USERDATA: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?i)userdata[\\/]\d+").unwrap());
        static STEAM3_RE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?i)\[u:1:\d+(?::\d+)?\]").unwrap());
        static STEAM64_RE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"\b7656119\d{10}\b").unwrap());
        static BEARER_RE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r#"(?i)\bbearer\s+[^\s"'<>|,;)\]]+"#).unwrap());
        static TOKEN_RE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r#"(?i)\btoken\s*=\s*[^\s"'<>|,;)\]]+"#).unwrap());
        static SECRET_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(
                r#"(?i)\b(?:password|passwd|secret|api_key|apikey)\s*=\s*[^\s"'<>|,;)\]]+"#,
            )
            .unwrap()
        });
        static REFRESH_AT: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(\d+x\d+)@(\d+(?:\.\d+)?[Hh][Zz])").unwrap());
        static EMAIL_RE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r#"[^\s@"'<>|,;)\]]+@[^\s@"'<>|,;)\]]+"#).unwrap());
        static CI_USERS_SLASH: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?i)/users/").unwrap());
        static CI_HOME_SLASH: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?i)/home/").unwrap());
        static CI_BEARER_SPACE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?i)bearer ").unwrap());
        static CI_TOKEN_EQ: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?i)token=").unwrap());

        let mut strip_ansi_result = strip_ansi(raw_value);

        // Preserve Win32 display identifiers (\\.\DISPLAY1 -> DISPLAY1) before path scrubbing.
        strip_ansi_result = DISPLAY_DEV
            .replace_all(&strip_ansi_result, "$1")
            .into_owned();

        // Replace explicit install root and user home roots first (including paths with spaces).
        for root in &self.roots {
            strip_ansi_result = replace_ci(&strip_ansi_result, root, "<root>");
        }
        for home in &self.homes {
            strip_ansi_result = replace_ci(&strip_ansi_result, home, "<home>");
        }

        // Scrub URLs, quoted paths, generic Windows/UNC/Unix paths, Steam IDs, and credentials.
        strip_ansi_result = URL_RE.replace_all(&strip_ansi_result, "<url>").into_owned();
        strip_ansi_result = QUOTED_DQ_PATH
            .replace_all(&strip_ansi_result, "\"<path>\"")
            .into_owned();
        strip_ansi_result = QUOTED_SQ_PATH
            .replace_all(&strip_ansi_result, "'<path>'")
            .into_owned();
        strip_ansi_result = WIN_PATH
            .replace_all(&strip_ansi_result, "<path>")
            .into_owned();
        strip_ansi_result = UNIX_PATH
            .replace_all(&strip_ansi_result, "<path>")
            .into_owned();
        strip_ansi_result = STEAM_USERDATA
            .replace_all(&strip_ansi_result, "userdata/<id>")
            .into_owned();
        strip_ansi_result = STEAM3_RE
            .replace_all(&strip_ansi_result, "[U:1:<id>]")
            .into_owned();
        strip_ansi_result = STEAM64_RE
            .replace_all(&strip_ansi_result, "<steam64>")
            .into_owned();
        strip_ansi_result = BEARER_RE
            .replace_all(&strip_ansi_result, "bearer:<redacted>")
            .into_owned();
        strip_ansi_result = TOKEN_RE
            .replace_all(&strip_ansi_result, "token:<redacted>")
            .into_owned();
        strip_ansi_result = SECRET_RE
            .replace_all(&strip_ansi_result, "<secret>")
            .into_owned();

        // Normalize refresh-rate '@' (e.g. 2560x1440@144Hz -> 2560x1440 144Hz) before email scrubbing.
        strip_ansi_result = REFRESH_AT
            .replace_all(&strip_ansi_result, "$1 $2")
            .into_owned();
        strip_ansi_result = EMAIL_RE
            .replace_all(&strip_ansi_result, "<email>")
            .into_owned();
        if strip_ansi_result.contains('@') {
            strip_ansi_result = strip_ansi_result.replace('@', " at ");
        }

        if let Some(host) = &self.host {
            strip_ansi_result = replace_ci(&strip_ansi_result, host, "<host>");
        }
        if let Some(user) = &self.user {
            strip_ansi_result = replace_ci(&strip_ansi_result, user, "<user>");
        }

        // Normalize any leftover path/token markers so benign diagnostic lines don't trip `scan()`.
        if strip_ansi_result.contains("\\\\") {
            strip_ansi_result = strip_ansi_result.replace("\\\\", "/");
        }
        if strip_ansi_result.contains(":/") {
            strip_ansi_result = strip_ansi_result.replace(":/", ":");
        }
        strip_ansi_result = CI_USERS_SLASH
            .replace_all(&strip_ansi_result, "/<users>/")
            .into_owned();
        strip_ansi_result = CI_HOME_SLASH
            .replace_all(&strip_ansi_result, "/<home>/")
            .into_owned();
        strip_ansi_result = CI_BEARER_SPACE
            .replace_all(&strip_ansi_result, "bearer:")
            .into_owned();
        strip_ansi_result = CI_TOKEN_EQ
            .replace_all(&strip_ansi_result, "token:")
            .into_owned();
        strip_ansi_result
    }
}

fn sanitize_device_name(raw_value: &str, redactor: &Redactor) -> String {
    let trimmed = raw_value
        .trim()
        .strip_prefix(r"\\.\")
        .or_else(|| raw_value.trim().strip_prefix(r"\\?\"))
        .unwrap_or(raw_value.trim());
    redactor.text(trimmed)
}

fn is_fatal_hex_code(n: u32) -> bool {
    matches!(
        n,
        0x887a_0005
            | 0x887a_0006
            | 0x887a_0007
            | 0x887a_0020
            | 0xc000_0005
            | 0xc000_001d
            | 0xc000_00fd
            | 0xc000_0409
    )
}

fn trim_token(tok: &str) -> &str {
    tok.trim_matches(|c: char| {
        matches!(
            c,
            '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '"' | '\''
        )
    })
}

fn extract_crash_from_line(clean_line: &str) -> Option<u32> {
    let mut crash = None;
    let tokens: Vec<&str> = clean_line.split_whitespace().collect();
    for (index, &raw_tok) in tokens.iter().enumerate() {
        let tok = trim_token(raw_tok);
        if tok.is_empty() {
            continue;
        }
        if let Some((k, v)) = tok.split_once('=') {
            let ascii_lowercase = k.trim_end_matches(':').to_ascii_lowercase();
            let trim_token_result = trim_token(v);
            match ascii_lowercase.as_str() {
                "exit" | "exit_code" | "exception" | "exception_code" => {
                    if let Some(n) = code(trim_token_result) {
                        crash = Some(n);
                    }
                }
                "hr" | "hresult" => {
                    if let Some(n) = code(trim_token_result).filter(|item| *item >= 0x8000_0000) {
                        crash = Some(n);
                    }
                }
                _ => {}
            }
            continue;
        }
        let lowered = tok.trim_end_matches(':').to_ascii_lowercase();
        if matches!(lowered.as_str(), "exit" | "exit_code" | "exception")
            && let Some(&following) = tokens.get(index + 1)
            && let Some(n) = code(trim_token(following))
        {
            crash = Some(n);
            continue;
        }
        if (tok.starts_with("0x") || tok.starts_with("0X"))
            && let Some(n) = code(tok).filter(|item| is_fatal_hex_code(*item))
        {
            crash = Some(n);
        }
    }
    crash
}

/// Scrub a bounded log tail via PII redaction (preserving diagnostic text) and extract any crash/exit code.
fn sanitize(raw_bytes: &[u8], redactor: &Redactor) -> (String, Option<u32>) {
    let contents = String::from_utf8_lossy(raw_bytes);
    let mut output = String::with_capacity(contents.len().min(LOG as usize));
    let mut crash = None;
    for text_line in contents.lines() {
        let stripped = strip_ansi(text_line);
        if let Some(n) = extract_crash_from_line(&stripped) {
            crash = Some(n);
        }
        let scrubbed = redactor.text(&stripped);
        let cleaned = scrubbed.trim_end_matches('\r');
        if output.len() + cleaned.len() + 1 <= LOG as usize {
            output.push_str(cleaned);
            output.push('\n');
        }
    }
    (output, crash)
}

fn sanitize_mod_token(contents: &str) -> String {
    contents
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(64)
        .collect()
}

/// Scrub `bin/vise.log` or `bin/ViceHook.log` of absolute paths, usernames, and secrets,
/// keeping only diagnostic text that passes `scan()`.
fn sanitize_mod_log(raw_bytes: &[u8], redactor: &Redactor, canaries: &[&str]) -> String {
    let mut output = String::new();
    for text_line in String::from_utf8_lossy(raw_bytes).lines() {
        let scrubbed = redactor.text(text_line);
        let cleaned = scrubbed.trim();
        if cleaned.is_empty() {
            continue;
        }
        if scan(cleaned.as_bytes(), canaries).is_ok()
            && output.len() + cleaned.len() + 1 < (256 << 10)
        {
            output.push_str(cleaned);
            output.push('\n');
        }
    }
    output
}

fn tail(file_path: &Path) -> Result<Vec<u8>> {
    clean(file_path)?;
    let mut file = fs::File::open(file_path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file());
    let begin = meta.len().saturating_sub(LOG);
    file.seek(SeekFrom::Start(begin))?;
    let mut b = vec![];
    file.take(LOG).read_to_end(&mut b)?;
    Ok(b)
}

pub struct ReportPlan<'a> {
    pub include_save: bool,
    pub version: &'a str,
    pub root: &'a Path,
    pub canaries: &'a [&'a str],
    pub hardware: Option<&'a discover::Hardware>,
}

const STEAM_ACCOUNT: &str = "STEAM_ACCOUNT";
fn include_canary(key: &str, value: &str) -> bool {
    !value.is_empty() && (!matches!(key, "USERNAME" | STEAM_ACCOUNT) || value.chars().count() >= 5)
}
fn account_canaries(account: u32) -> Vec<String> {
    let identifier = account.to_string();
    let mut values = vec![
        (76561197960265728u64 + u64::from(account)).to_string(),
        format!("userdata/{identifier}"),
        format!("[U:1:{identifier}]"),
        format!("[U:1:{identifier}:"),
    ];
    if include_canary(STEAM_ACCOUNT, &identifier) {
        values.push(identifier)
    }
    values
}

#[test]
fn short_usernames_keep_path_checks() {
    for name in ["User", "root", "Léa"] {
        assert!(!include_canary("USERNAME", name));
    }
    assert!(include_canary("USERNAME", "Alice"));
    assert!(include_canary("USERPROFILE", r"C:\U"));
    assert!(scan(b"Steam/UserData", &[]).is_ok());
    assert!(scan(b"steam/userdata", &[r"Steam\User"]).is_err());
}

#[test]
fn short_steam_accounts_keep_path_and_steam64_checks() {
    let summary = br#"{"launcher":"0.7.1","logical_cpus":24}"#;
    for account in [0, 7, 42, 9999] {
        let owned = account_canaries(account);
        let canaries: Vec<_> = owned.iter().map(String::as_str).collect();
        assert!(!owned.contains(&account.to_string()));
        assert!(scan(summary, &canaries).is_ok(), "{account}");
        let file_path = format!(r"Steam\UserData\{account}\config");
        assert!(scan(file_path.as_bytes(), &canaries).is_err(), "{account}");
        let steam64 = (76561197960265728u64 + u64::from(account)).to_string();
        assert!(scan(steam64.as_bytes(), &canaries).is_err(), "{account}");
        for steam3 in [
            format!("[U:1:{account}]"),
            format!("[u:1:{account}]"),
            format!("[U:1:{account}:1]"),
        ] {
            assert!(scan(steam3.as_bytes(), &canaries).is_err(), "{steam3}");
        }
    }
    let owned = account_canaries(10000);
    let canaries: Vec<_> = owned.iter().map(String::as_str).collect();
    assert!(scan(summary, &canaries).is_ok());
    assert!(scan(b"known_bytes=4100002", &canaries).is_err());
}

#[test]
fn runtime_canaries_read_only_the_supplied_steam_roots() {
    let tempdir_result = tempfile::tempdir().unwrap();
    let steam = tempdir_result.path().join("steam");
    for account in ["0", "123456789"] {
        fs::create_dir_all(steam.join("userdata").join(account)).unwrap();
    }
    let root = tempdir_result.path().join("root");
    let none = runtime_canaries(&root, &[]);
    assert_eq!(none[0], root.to_string_lossy());
    assert!(
        none.iter()
            .all(|this_none| !this_none.contains("userdata") && !this_none.starts_with("7656119"))
    );
    let located = runtime_canaries(&root, std::slice::from_ref(&steam));
    for expected in [
        steam.to_string_lossy().into_owned(),
        "userdata/0".into(),
        "[U:1:0]".into(),
        "[U:1:0:".into(),
        "76561197960265728".into(),
        "123456789".into(),
        "76561198083722517".into(),
    ] {
        assert!(located.contains(&expected), "{expected}");
    }
}

pub fn runtime_canaries(root: &Path, steam: &[PathBuf]) -> Vec<String> {
    let mut values = vec![root.to_string_lossy().into_owned()];
    for item in ["USERNAME", "USERPROFILE", "COMPUTERNAME"] {
        if let Ok(s) = env::var(item)
            && include_canary(item, &s)
        {
            values.push(s)
        }
    }
    for steam in steam {
        values.push(steam.to_string_lossy().into_owned());
        if let Ok(ids) = steam_shortcut::accounts(steam) {
            values.extend(ids.into_iter().flat_map(account_canaries))
        }
    }
    values
}

fn scan(raw_bytes: &[u8], extra: &[&str]) -> Result<()> {
    let lowercase = std::str::from_utf8(raw_bytes)?.to_lowercase();
    let canonical = lowercase.replace('\\', "/");
    let user_folder = ["", "users", ""].join("/");
    for needle in [
        "privacy_canary",
        "@",
        "\\\\",
        ":/",
        &user_folder,
        "/home/",
        "bearer ",
        "token=",
    ]
    .into_iter()
    .chain(extra.iter().copied())
    {
        ensure!(
            !needle.is_empty()
                && !lowercase.contains(&needle.to_lowercase())
                && !canonical.contains(&needle.to_lowercase().replace('\\', "/")),
            "report blocked by privacy check"
        )
    }
    Ok(())
}

fn metrics(file_path: &Path, fields: &[&str]) -> Result<Option<serde_json::Map<String, Value>>> {
    clean(file_path)?;
    if !file_path.try_exists()? {
        return Ok(None);
    }
    let value: Value = parse(&read(file_path, LOG)?)?;
    let mut mapping = serde_json::Map::new();
    for field in fields {
        let x = &value[field];
        if x.is_u64() || x.is_boolean() {
            mapping.insert((*field).into(), x.clone());
        }
    }
    Ok((!mapping.is_empty()).then_some(mapping))
}

fn is_path_like_override(lookup_key: &str, contents: &str) -> bool {
    let ascii_uppercase = lookup_key.to_ascii_uppercase();
    let key_is_path = [
        "_DIR", "_PATH", "_DLL", "_FILE", "_LOG", "_ROOT", "_EXE", "_BIN", "_HOME", "_SHOTS",
    ]
    .iter()
    .any(|suf| ascii_uppercase.ends_with(suf));
    key_is_path
        || contents.contains('\\')
        || contents.contains('/')
        || contents.contains(":/")
        || contents.contains('@')
}

fn scrub_velo_config(config: &VeloConfig, redactor: &Redactor) -> VeloConfig {
    let mut scrubbed = config.clone();
    if !scrubbed.meta.game_dir.trim().is_empty() {
        scrubbed.meta.game_dir = "<redacted>".into();
    }
    if !scrubbed.meta.cache_dir.trim().is_empty() {
        scrubbed.meta.cache_dir = "<redacted>".into();
    }
    for (k, v) in &mut scrubbed.overrides {
        if is_path_like_override(k, v) {
            *v = "<redacted>".into();
        } else {
            *v = redactor.text(v);
        }
    }
    scrubbed
}

fn parse_flat_toml(contents: &str) -> Map<String> {
    let mut mapping = Map::new();
    let mut section = String::new();
    for raw_value in contents.lines() {
        let text_line = raw_value.trim();
        if text_line.is_empty() || text_line.starts_with('#') {
            continue;
        }
        if text_line.starts_with('[') && text_line.ends_with(']') {
            section = text_line[1..text_line.len() - 1].trim().to_owned();
            continue;
        }
        if let Some((k, v)) = text_line.split_once('=') {
            let lookup_key = k.trim().trim_matches('"');
            let value = v.trim();
            if lookup_key.is_empty() {
                continue;
            }
            let full = if section.is_empty() {
                lookup_key.to_owned()
            } else {
                format!("{section}.{lookup_key}")
            };
            mapping.insert(full, value.to_owned());
        }
    }
    mapping
}

fn parse_toml_scalar(contents: &str) -> Value {
    let trim_result = contents.trim();
    if trim_result == "true" {
        return Value::Bool(true);
    }
    if trim_result == "false" {
        return Value::Bool(false);
    }
    if let Ok(n) = trim_result.parse::<i64>() {
        return Value::Number(n.into());
    }
    if trim_result.starts_with('"')
        && trim_result.ends_with('"')
        && trim_result.len() >= 2
        && let Ok(s) = serde_json::from_str::<String>(trim_result)
    {
        return Value::String(s);
    }
    Value::String(trim_result.trim_matches('"').to_owned())
}

fn synthesize_settings_diff(scrubbed_toml: &str) -> serde_json::Map<String, Value> {
    let definition_map = parse_flat_toml(&VeloConfig::default().serialize());
    let current_map = parse_flat_toml(scrubbed_toml);
    let mut difference = serde_json::Map::new();
    for (k, v) in &current_map {
        if definition_map.get(k) != Some(v) {
            difference.insert(k.clone(), parse_toml_scalar(v));
        }
    }
    for lookup_key in definition_map.keys() {
        if !current_map.contains_key(lookup_key) {
            difference.insert(lookup_key.clone(), Value::Null);
        }
    }
    difference
}

fn scrub_session_json(value: &Value, redactor: &Redactor) -> Value {
    let mut output = serde_json::Map::new();
    for lookup_key in [
        "build",
        "cpu_variant",
        "image",
        "sha256",
        "custom_frame_rate",
        "launch_id",
    ] {
        if let Some(s) = value.get(lookup_key).and_then(Value::as_str) {
            output.insert(lookup_key.into(), Value::String(redactor.text(s)));
        }
    }
    for lookup_key in ["start", "exit_code"] {
        if let Some(n) = value.get(lookup_key).and_then(Value::as_i64) {
            output.insert(lookup_key.into(), Value::Number(n.into()));
        }
    }
    for lookup_key in ["pending", "spawn_failed", "mods_active", "clean_launch"] {
        if let Some(b) = value.get(lookup_key).and_then(Value::as_bool) {
            output.insert(lookup_key.into(), Value::Bool(b));
        }
    }
    if let Some(arr) = value.get("warnings").and_then(Value::as_array) {
        let cleaned: Vec<Value> = arr
            .iter()
            .filter_map(Value::as_str)
            .map(|item| Value::String(redactor.text(item)))
            .collect();
        output.insert("warnings".into(), Value::Array(cleaned));
    }
    Value::Object(output)
}

fn parse_pacing_value(contents: &str) -> Option<Value> {
    let trim_token_result = trim_token(contents);
    if trim_token_result.is_empty() || trim_token_result.len() > 48 {
        return None;
    }
    if trim_token_result == "true" {
        return Some(Value::Bool(true));
    }
    if trim_token_result == "false" {
        return Some(Value::Bool(false));
    }
    if let Ok(n) = trim_token_result.parse::<u64>() {
        return Some(Value::Number(n.into()));
    }
    if trim_token_result
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Some(Value::String(trim_token_result.to_owned()));
    }
    None
}

fn parse_pacing_kv(tokens: &[&str]) -> serde_json::Map<String, Value> {
    let mut mapping = serde_json::Map::new();
    for &tok in tokens {
        let Some((k, v)) = trim_token(tok).split_once('=') else {
            continue;
        };
        let keep = matches!(
            k,
            "R" | "generator"
                | "backend"
                | "base"
                | "shown"
                | "base_cap"
                | "shown_cap"
                | "interval_us"
                | "on"
                | "tearing"
                | "vrr"
                | "frame"
                | "grace"
                | "untagged_streak"
                | "reason"
                | "target"
                | "multiplier"
                | "mode"
                | "active"
                | "supported"
        );
        if keep && let Some(parsed) = parse_pacing_value(v) {
            mapping.insert(k.to_owned(), parsed);
        }
    }
    mapping
}

fn synthesize_pacing(
    legacy_metrics: Option<serde_json::Map<String, Value>>,
    log_texts: &[&str],
) -> Option<Value> {
    let mut output = legacy_metrics.unwrap_or_default();
    let mut last_boot: Option<serde_json::Map<String, Value>> = None;
    let mut last_cap: Option<serde_json::Map<String, Value>> = None;
    let mut transitions: Vec<Value> = Vec::new();
    let mut transition_count: u64 = 0;

    for contents in log_texts {
        for text_line in contents.lines() {
            let tokens: Vec<&str> = text_line.split_whitespace().collect();
            for (index, &raw_tok) in tokens.iter().enumerate() {
                let event = trim_token(raw_tok).trim_end_matches(':');
                match event {
                    "fg_boot" => {
                        let pacing_kv = parse_pacing_kv(&tokens[index + 1..]);
                        if !pacing_kv.is_empty() {
                            last_boot = Some(pacing_kv);
                        }
                        break;
                    }
                    "fg_cap" => {
                        let pacing_kv = parse_pacing_kv(&tokens[index + 1..]);
                        if !pacing_kv.is_empty() {
                            last_cap = Some(pacing_kv);
                        }
                        break;
                    }
                    "fg_transition" | "fg_transition_failed" => {
                        let mut pacing_kv = parse_pacing_kv(&tokens[index + 1..]);
                        pacing_kv.insert("event".into(), Value::String(event.to_owned()));
                        transition_count += 1;
                        if transitions.len() >= 32 {
                            transitions.remove(0);
                        }
                        transitions.push(Value::Object(pacing_kv));
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(boot) = last_boot {
        output.insert("fg_boot".into(), Value::Object(boot));
    }
    if let Some(limit) = last_cap {
        output.insert("fg_cap".into(), Value::Object(limit));
    }
    if transition_count > 0 {
        output.insert(
            "transition_count".into(),
            Value::Number(transition_count.into()),
        );
        output.insert("recent_transitions".into(), Value::Array(transitions));
    }
    (!output.is_empty()).then_some(Value::Object(output))
}

fn cache_dir_stats(folder: &Path) -> Option<(u64, u64)> {
    if clean(folder).is_err() || !folder.is_dir() {
        return None;
    }
    let mut stack = vec![folder.to_path_buf()];
    let mut files = 0u64;
    let mut raw_bytes = 0u64;
    let mut visited = 0usize;
    while let Some(current) = stack.pop() {
        let Ok(rd) = fs::read_dir(&current) else {
            continue;
        };
        for record in rd.flatten() {
            visited += 1;
            if visited > MAX_CACHE_WALK {
                return Some((files, raw_bytes));
            }
            let Ok(ft) = record.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_file() {
                files += 1;
                if let Ok(m) = record.metadata() {
                    raw_bytes = raw_bytes.saturating_add(m.len());
                }
            } else if ft.is_dir() {
                stack.push(record.path());
            }
        }
    }
    Some((files, raw_bytes))
}

fn build_system_json(hardware: Option<&discover::Hardware>, redactor: &Redactor) -> Value {
    let mut object = serde_json::Map::new();
    object.insert("os".into(), Value::String(OS.into()));
    object.insert("arch".into(), Value::String(ARCH.into()));
    object.insert(
        "logical_cpus".into(),
        match thread::available_parallelism().ok().map(|item| item.get()) {
            Some(n) => Value::Number((n as u64).into()),
            None => Value::Null,
        },
    );
    if let Some(hw) = hardware {
        if let Some(gpu) = hw.gpu.as_deref() {
            object.insert("gpu".into(), Value::String(redactor.text(gpu)));
        }
        object.insert("vendor".into(), Value::String(hw.vendor_name().into()));
        if let Some(vid) = hw.vendor {
            object.insert("vendor_id".into(), Value::Number(u64::from(vid).into()));
        }
        object.insert("gpu_arch".into(), Value::String(hw.arch_name().into()));
        if let Some(vram) = hw.dedicated_mib {
            object.insert("dedicated_mib".into(), Value::Number((vram as u64).into()));
        }
        if let Some(drv) = hw.driver_version.as_deref() {
            object.insert("driver_version".into(), Value::String(redactor.text(drv)));
        }
        object.insert("ram_mib".into(), Value::Number(hw.ram_mib.into()));
        if let Some(pf) = hw.pagefile_mib {
            object.insert("pagefile_mib".into(), Value::Number(pf.into()));
        }
        if let Some(hags) = hw.hags_enabled {
            object.insert("hags_enabled".into(), Value::Bool(hags));
        }
        if let Some(dev) = hw.developer_mode {
            object.insert("developer_mode".into(), Value::Bool(dev));
        }
        for (lookup_key, current_state) in [
            ("vbs_enabled", hw.vbs_enabled),
            ("hvci_enabled", hw.hvci_enabled),
            ("power_saver_active", hw.power_saver_active),
        ] {
            if let Some(enabled) = current_state {
                object.insert(lookup_key.into(), Value::Bool(enabled));
            }
        }
        let monitors: Vec<Value> = hw
            .monitors
            .iter()
            .map(|m| {
                json!({
                    "index": m.index,
                    "device": sanitize_device_name(&m.device, redactor),
                    "name": redactor.text(&m.name),
                    "width": m.width,
                    "height": m.height,
                    "refresh": m.refresh,
                    "primary": m.primary,
                    "hdr_capable": m.hdr_capable,
                })
            })
            .collect();
        object.insert("monitors".into(), Value::Array(monitors));
    }
    Value::Object(object)
}

pub fn build(chosen_plan: ReportPlan<'_>) -> Result<PathBuf> {
    let root = chosen_plan.root;
    clean(root)?;
    let redactor = Redactor::for_root(root);
    let logs = inside(root, Path::new("logs"))?;
    let mut entries = Map::<Vec<u8>>::new();
    let mut crash = None;
    let mut play_log_error_clean = String::new();
    let mut play_log_clean = String::new();

    for name in [
        "play.log",
        "play.log.err",
        "system.log",
        "launcher.log",
        "plugins.log",
        "pipelines-in-flight.txt",
        "session.log",
    ] {
        let join_result = logs.join(name);
        clean(&join_result)?;
        if !join_result.try_exists()? {
            continue;
        }
        let (s, n) = sanitize(&tail(&join_result)?, &redactor);
        crash = n.or(crash);
        if name == "play.log.err" {
            play_log_error_clean = s.clone();
        } else if name == "play.log" {
            play_log_clean = s.clone();
        }
        entries.insert(format!("logs/{name}"), s.into_bytes());
    }

    // Include data/<8-hex-title-id>/crashes.log when present.
    let data_folder = inside(root, Path::new("data"))?;
    if data_folder.try_exists()? && clean(&data_folder).is_ok() && data_folder.is_dir() {
        let mut tids: Vec<String> = fs::read_dir(&data_folder)?
            .flatten()
            .filter_map(|item| {
                let name = item.file_name().to_str()?.to_owned();
                (name.len() == 8 && name.bytes().all(|byte| byte.is_ascii_hexdigit()))
                    .then_some(name)
            })
            .collect();
        tids.sort();
        for thread_id in tids {
            let crashes_path = data_folder.join(&thread_id).join("crashes.log");
            if clean(&crashes_path).is_ok() && crashes_path.try_exists().unwrap_or(false) {
                let (s, n) = sanitize(&tail(&crashes_path)?, &redactor);
                crash = n.or(crash);
                entries.insert(format!("data/{thread_id}/crashes.log"), s.into_bytes());
            }
        }
    }

    // Include scrubbed logs/prewarm-progress.json when present.
    let mut prewarm_obj: Option<serde_json::Map<String, Value>> = None;
    let prewarm_path = logs.join("prewarm-progress.json");
    clean(&prewarm_path)?;
    if prewarm_path.try_exists()?
        && let Ok(v) = parse::<Value>(&read(&prewarm_path, 65536)?)
    {
        let mut scrubbed = serde_json::Map::new();
        if let Some(phase) = v.get("phase").and_then(Value::as_str) {
            scrubbed.insert("phase".into(), Value::String(redactor.text(phase)));
        }
        for lookup_key in ["done", "total", "pid"] {
            if let Some(n) = v.get(lookup_key).and_then(Value::as_u64) {
                scrubbed.insert(lookup_key.into(), Value::Number(n.into()));
            }
        }
        if let Some(notice) = v.get("message").and_then(Value::as_str) {
            scrubbed.insert("message".into(), Value::String(redactor.text(notice)));
        }
        entries.insert(
            "logs/prewarm-progress.json".into(),
            canonical(&Value::Object(scrubbed.clone()))?,
        );
        prewarm_obj = Some(scrubbed);
    }

    // Parse and include scrubbed logs/session.json + build.json version reporting.
    let mut release = json!({"launcher": env!("CARGO_PKG_VERSION")});
    let session = logs.join("session.json");
    clean(&session)?;
    if session.try_exists()? {
        let value: Value = parse(&read(&session, 65536)?)?;
        if let Some(b) = value["build"]
            .as_str()
            .filter(|item| issue_url(item, 1).is_ok())
        {
            release["release"] = b.into();
        }
        if let Some(h) = value["sha256"]
            .as_str()
            .filter(|item| velo_settings::hash(item))
        {
            release["sha256"] = h.into();
        }
        if let Some(n) = value["exit_code"]
            .as_i64()
            .and_then(|i64| code(&i64.to_string()))
        {
            crash = Some(n);
        }
        let scrubbed_session = scrub_session_json(&value, &redactor);
        entries.insert("logs/session.json".into(), canonical(&scrubbed_session)?);
    }
    if release.get("release").is_none() {
        if !chosen_plan.version.is_empty() && issue_url(chosen_plan.version, 1).is_ok() {
            release["release"] = chosen_plan.version.into();
        } else if let Ok(vp) = inside(root, Path::new("bin/version.json"))
            && vp.try_exists().unwrap_or(false)
            && let Ok(v) = parse::<Value>(&read(&vp, 65536)?)
            && let Some(b) = v["version"]
                .as_str()
                .filter(|item| issue_url(item, 1).is_ok())
        {
            release["release"] = b.into();
        }
    }

    // Load velo.toml (if present), emit scrubbed velo.toml + synthesized settings.diff.json.
    let velo_path = inside(root, Path::new("velo.toml"))?;
    let has_velo = velo_path.try_exists()?;
    let config_mods = if has_velo {
        store::load_velo(root).unwrap_or_default()
    } else {
        VeloConfig::default()
    };
    let mut settings_difference: Option<serde_json::Map<String, Value>> = None;
    if has_velo {
        let scrubbed_config = scrub_velo_config(&config_mods, &redactor);
        let scrubbed_toml = redactor.text(&scrubbed_config.serialize());
        settings_difference = Some(synthesize_settings_diff(&scrubbed_toml));
        entries.insert("velo.toml".into(), scrubbed_toml.into_bytes());
    } else if let Some(legacy_difference) = metrics(
        &logs.join("settings.diff.json"),
        &["vsync", "no_tearing", "frame_rate", "sync_interval"],
    )? {
        settings_difference = Some(legacy_difference);
    }

    let mod_inv = mods::inventory::scan(root, &config_mods, None);
    let mut mods_summary = format!(
        "\n[mods]\nvise_state = {}\nvise_version = {}\nclean_launch = {}\nactive_mods = {}\n",
        mod_inv.vise.slug(),
        mod_inv
            .vise
            .version()
            .map(sanitize_mod_token)
            .filter(|item| !item.is_empty())
            .unwrap_or_else(|| "none".into()),
        config_mods.mods.clean_launch,
        mod_inv.active_count(),
    );
    for item in mod_inv.mods.iter().filter(|this_mods| this_mods.enabled) {
        let safe_n = sanitize_mod_token(&item.name);
        if safe_n.is_empty() {
            continue;
        }
        if let Some(sha) = &item.sha256_prefix {
            mods_summary.push_str(&format!(
                "- {} {} sha256={}\n",
                item.kind.slug(),
                safe_n,
                sha
            ));
        } else {
            mods_summary.push_str(&format!("- {} {}\n", item.kind.slug(), safe_n));
        }
    }
    if scan(mods_summary.as_bytes(), chosen_plan.canaries).is_err() {
        mods_summary = format!(
            "\n[mods]\nvise_state = {}\nclean_launch = {}\nactive_mods = {}\n",
            mod_inv.vise.slug(),
            config_mods.mods.clean_launch,
            mod_inv.active_count(),
        );
    }

    // Include scrubbed bin/vise.log and bin/ViceHook.log when present (strictly path/PII-free)
    for mod_log in ["vise.log", "ViceHook.log"] {
        if let Ok(p) = inside(root, &Path::new("bin").join(mod_log))
            && p.is_file()
            && let Ok(raw_value) = tail(&p)
        {
            let scrubbed = sanitize_mod_log(&raw_value, &redactor, chosen_plan.canaries);
            if !scrubbed.is_empty() && scan(scrubbed.as_bytes(), chosen_plan.canaries).is_ok() {
                entries.insert(format!("logs/{mod_log}"), scrubbed.into_bytes());
            }
        }
    }

    entries.insert(
        "summary.md".into(),
        format!(
            "# Launch report\n{}\n{}",
            crash.map_or("No recorded exit code.".into(), |this_crash| format!(
                "0x{this_crash:08X} {}",
                decode(this_crash)
            )),
            mods_summary
        )
        .into_bytes(),
    );
    entries.insert("build.json".into(), canonical(&release)?);
    entries.insert(
        "system.json".into(),
        canonical(&build_system_json(chosen_plan.hardware, &redactor))?,
    );

    // Synthesize cache-summary.json from legacy cache-status.json, prewarm-progress.json, and cache dir stats.
    let mut cache_summary = metrics(
        &logs.join("cache-status.json"),
        &["known_bytes", "prepared", "total", "complete", "elapsed_ms"],
    )?
    .unwrap_or_default();
    if let Some(pw) = &prewarm_obj {
        if let Some(phase) = pw.get("phase").cloned() {
            cache_summary.insert("phase".into(), phase);
        }
        let done = pw.get("done").and_then(Value::as_u64);
        let total = pw.get("total").and_then(Value::as_u64);
        if let Some(this_done) = done {
            cache_summary.insert("prepared".into(), Value::Number(this_done.into()));
        }
        if let Some(this_total) = total {
            cache_summary.insert("total".into(), Value::Number(this_total.into()));
        }
        let phase_done = pw
            .get("phase")
            .and_then(Value::as_str)
            .is_some_and(|p| matches!(p, "ready" | "window_ready" | "complete" | "done"));
        let complete = phase_done || matches!((done, total), (Some(d), Some(t)) if t > 0 && d >= t);
        cache_summary.insert("complete".into(), Value::Bool(complete));
    }
    let cache_folder_candidate = if !config_mods.meta.cache_dir.trim().is_empty() {
        PathBuf::from(config_mods.meta.cache_dir.trim())
    } else {
        root.join("cache")
    };
    if let Some((file_count, total_bytes)) = cache_dir_stats(&cache_folder_candidate) {
        cache_summary.insert("file_count".into(), Value::Number(file_count.into()));
        cache_summary.insert("total_bytes".into(), Value::Number(total_bytes.into()));
    }
    if !cache_summary.is_empty() {
        entries.insert(
            "cache-summary.json".into(),
            canonical(&Value::Object(cache_summary))?,
        );
    }

    // Synthesize pacing.json from legacy logs/pacing.json + fg_boot/fg_cap/fg_transition in logs.
    let legacy_pacing = metrics(&logs.join("pacing.json"), &["base", "shown", "interval_us"])?;
    let pacing_sources = if !play_log_error_clean.is_empty() {
        vec![play_log_error_clean.as_str(), play_log_clean.as_str()]
    } else {
        vec![play_log_clean.as_str()]
    };
    if let Some(pacing_value) = synthesize_pacing(legacy_pacing, &pacing_sources) {
        entries.insert("pacing.json".into(), canonical(&pacing_value)?);
    }

    if let Some(difference) = settings_difference {
        entries.insert(
            "settings.diff.json".into(),
            canonical(&Value::Object(difference))?,
        );
    }

    let blocked = if chosen_plan.include_save {
        save::load(root, &mut entries)?;
        Some(save::patterns(chosen_plan.canaries)?)
    } else {
        None
    };

    ensure!(entries.len() < u16::MAX as usize, "Too many report files");
    ensure!(
        entries.values().map(Vec::len).sum::<usize>() <= ZIP,
        "Report exceeds 16 MiB"
    );

    let check = |name: &str, payload: &[u8]| {
        if name.starts_with("save/") {
            let patterns = blocked.as_ref().context("Unexpected save entry")?;
            save::scan(name.as_bytes(), patterns)?;
            save::scan(payload, patterns)
        } else {
            scan(payload, chosen_plan.canaries)
        }
    };
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, payload) in entries {
        check(&name, &payload)?;
        zip.start_file(
            name,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )?;
        zip.write_all(&payload)?
    }
    let raw_bytes = zip.finish()?.into_inner();
    ensure!(raw_bytes.len() <= ZIP, "Report exceeds 16 MiB");
    let mut archive = zip::ZipArchive::new(Cursor::new(&raw_bytes))?;
    for index in 0..archive.len() {
        let mut b = vec![];
        let mut record = archive.by_index(index)?;
        record.read_to_end(&mut b)?;
        check(record.name(), &b)?
    }
    let folder = root.join("reports");
    clean(&folder)?;
    fs::create_dir_all(&folder)?;
    let current_time = time::OffsetDateTime::now_utc();
    let timestamp = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        current_time.year(),
        current_time.month() as u8,
        current_time.day(),
        current_time.hour(),
        current_time.minute(),
        current_time.second()
    );
    let version = [
        chosen_plan.version,
        release["release"].as_str().unwrap_or(""),
        env!("CARGO_PKG_VERSION"),
    ]
    .into_iter()
    .filter_map(|item| item.split('-').next())
    .map(|item| item.trim_start_matches('v'))
    .find(|item| {
        !item.is_empty()
            && item.len() <= 32
            && item
                .split('.')
                .all(|piece| !piece.is_empty() && piece.bytes().all(|byte| byte.is_ascii_digit()))
    })
    .context("Missing build version")?;
    let mut scratch = tempfile::NamedTempFile::new_in(&folder)?;
    scratch.write_all(&raw_bytes)?;
    scratch.as_file().sync_all()?;
    for index in 0..100 {
        let suffix = if index == 0 {
            String::new()
        } else {
            format!("-{index}")
        };
        let file_path = folder.join(format!(
            "velo-bug-report-v{version}-{timestamp}{suffix}.zip"
        ));
        match scratch.persist_noclobber(&file_path) {
            Ok(_) => return Ok(file_path),
            Err(this_error) if this_error.error.kind() == ErrorKind::AlreadyExists => {
                scratch = this_error.file
            }
            Err(this_error) => return Err(this_error.into()),
        }
    }
    bail!("Too many reports in one second")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        assert!(decode(0x887a0006).contains("hung"));
        assert!(decode(code("-1073741819").unwrap()).contains("Access violation"));
        assert!(decode(1).starts_with("Generic"));
        assert!(issue_url("v0.6.0", 1).unwrap().len() <= 1800);
        assert!(issue_url("v0.7.0-experimental", 1).is_ok());
        assert!(issue_url("v0.7.1_rc1", 1).is_ok());
        assert!(issue_url("", 1).is_err());
        assert!(issue_url("user@host", 1).is_err());
    }

    #[test]
    fn system_json_omits_unknown_windows_preflight_states() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let hardware = discover::Hardware::default();
        let json = build_system_json(Some(&hardware), &Redactor::for_root(tempdir_result.path()));
        for lookup_key in ["vbs_enabled", "hvci_enabled", "power_saver_active"] {
            assert!(json.get(lookup_key).is_none(), "{lookup_key}");
        }
        Ok(())
    }

    #[test]
    fn privacy() {
        let tempdir_result = tempfile::tempdir().unwrap();
        let root = tempdir_result.path();
        fs::create_dir(root.join("logs")).unwrap();
        fs::write(
            root.join("logs/play.log"),
            b"fg_boot base=60 C:\\Users\\PRIVACY_CANARY\\title\nemail=a@b.com\nexit 1",
        )
        .unwrap();
        assert!(
            build(ReportPlan {
                include_save: false,
                version: "",
                root,
                canaries: &["base=60"],
                hardware: None,
            })
            .is_err()
        );
        assert!(!root.join("reports").exists());
        let build_result = build(ReportPlan {
            include_save: false,
            version: "",
            root,
            canaries: &["a@b.com"],
            hardware: None,
        })
        .unwrap();
        assert!(build_result.metadata().unwrap().len() < ZIP as u64);
    }

    #[test]
    fn bounded_tail() {
        let named_temporary_file = tempfile::NamedTempFile::new().unwrap();
        named_temporary_file.as_file().set_len(3 << 20).unwrap();
        assert_eq!(
            tail(named_temporary_file.path()).unwrap().len(),
            LOG as usize
        );
    }

    #[cfg(unix)]
    #[test]
    fn reject_link() {
        let tempdir_result = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/tmp", tempdir_result.path().join("logs")).unwrap();
        assert!(
            build(ReportPlan {
                include_save: false,
                version: "",
                root: tempdir_result.path(),
                canaries: &[],
                hardware: None,
            })
            .is_err()
        );
    }

    #[test]
    fn end_to_end_v070_logs_hardware_metrics_and_prerelease_version() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("logs"))?;
        fs::create_dir_all(root.join("data/1234ABCD"))?;
        fs::create_dir_all(root.join("cache"))?;
        fs::write(root.join("cache/pso0.bin"), vec![0u8; 4096])?;

        let hw = discover::Hardware {
            ram_mib: 32768,
            gpu: Some("NVIDIA GeForce RTX 4080".into()),
            vendor: Some(0x10de),
            dedicated_mib: Some(16048),
            driver_version: Some("621.47".into()),
            gpu_arch: Some("ada".into()),
            pagefile_mib: Some(49152),
            hags_enabled: Some(true),
            developer_mode: Some(true),
            vbs_enabled: Some(true),
            hvci_enabled: Some(false),
            power_saver_active: Some(true),
            monitors: vec![discover::MonitorInfo {
                index: 1,
                device: r"\\.\DISPLAY1".into(),
                name: "ROG PG27AQDM".into(),
                width: 2560,
                height: 1440,
                refresh: 240,
                primary: true,
                hdr_capable: Some(true),
            }],
            ..Default::default()
        };

        let mut config = VeloConfig::default();
        config.apply_profile("high-end")?;
        config.meta.game_dir = r"C:\Users\AliceSecret\Games\GTA6".into();
        config.meta.cache_dir = r"D:\Users\AliceSecret\Cache".into();
        config
            .overrides
            .insert("VELO_DLSS_PATH".into(), r"C:\Users\AliceSecret\dlss".into());
        config
            .overrides
            .insert("VELO_TEXTURE_BIAS".into(), "nvidia".into());
        fs::write(root.join("velo.toml"), config.serialize())?;

        // Produce real preflight logs/system.log.
        preflight::run_health_checks(root, &config, &hw, Some(2048), None)?;

        // Write real engine stdout, ANSI-escaped tracing stderr, launcher.log, prewarm-progress, session.json, crashes.log.
        fs::write(
            root.join("logs/play.log"),
            "settings       velo.toml: loaded from C:\\Users\\AliceSecret\\Velo\\velo.toml\n\
             resolution     2560x1440@240Hz\n",
        )?;
        fs::write(
            root.join("logs/play.log.err"),
            "\x1b[2m2026-12-18T06:38:56.898366Z\x1b[0m \x1b[32m INFO\x1b[0m velo_gpu::pacing: fg_boot R=unknown generator=dlss_sl backend=streamline base_cap=120 shown_cap=240\n\
             \x1b[2m2026-12-18T06:38:57.100000Z\x1b[0m \x1b[32m INFO\x1b[0m velo_gpu::pacing: fg_cap base_cap=116 shown_cap=232 interval_us=4310\n\
             \x1b[2m2026-12-18T06:38:58.200000Z\x1b[0m \x1b[33m WARN\x1b[0m velo_gpu::pacing: fg_transition frame=42 on=true reason=toggle\n\
             \x1b[2m2026-12-18T06:39:10.000000Z\x1b[0m \x1b[31mERROR\x1b[0m velo_gpu: DXGI_ERROR_DEVICE_HUNG 0x887A0006 user=alice@example.com Authorization: Bearer SuperSecretTok99 steam=76561198083722517\n",
        )?;
        fs::write(
            root.join("logs/launcher.log"),
            "2026-12-18T06:38:50Z Opened C:\\Users\\AliceSecret\\Velo\\velo.toml token=xyz987\n",
        )?;
        fs::write(
            root.join("logs/prewarm-progress.json"),
            r#"{"phase":"window_ready","done":120,"total":120,"message":"Done at C:\\Users\\AliceSecret\\cache","pid":4242}"#,
        )?;
        fs::write(
            root.join("logs/session.json"),
            r#"{"build":"v0.7.0-experimental","cpu_variant":"znver5","image":"velo.exe","warnings":["checked C:\\Users\\AliceSecret\\Velo"],"pending":false,"mods_active":false,"clean_launch":false}"#,
        )?;
        fs::write(
            root.join("data/1234ABCD/crashes.log"),
            "2026-12-18T06:39:10Z unhandled exception 0x887A0006 in /home/alicesecret/work\n",
        )?;

        let zip_path = build(ReportPlan {
            include_save: false,
            version: "v0.7.0-experimental",
            root,
            canaries: &[
                "AliceSecret",
                "alice@example.com",
                "SuperSecretTok99",
                "xyz987",
                "76561198083722517",
            ],
            hardware: Some(&hw),
        })?;

        let mut archive = zip::ZipArchive::new(fs::File::open(&zip_path)?)?;
        let read_entry = |arc: &mut zip::ZipArchive<fs::File>, name: &str| -> Result<String> {
            let mut s = String::new();
            arc.by_name(name)?.read_to_string(&mut s)?;
            Ok(s)
        };

        // 1. All logs are non-empty, ANSI-free, and scrubbed.
        let play_log = read_entry(&mut archive, "logs/play.log")?;
        assert!(play_log.contains("settings       velo.toml: loaded from <path>"));
        assert!(play_log.contains("2560x1440 240Hz"));

        let play_error = read_entry(&mut archive, "logs/play.log.err")?;
        assert!(!play_error.contains('\x1b'));
        assert!(play_error.contains("fg_boot R=unknown generator=dlss_sl backend=streamline"));
        assert!(play_error.contains("0x887A0006"));

        let sys_log = read_entry(&mut archive, "logs/system.log")?;
        assert!(sys_log.contains("gpu=NVIDIA GeForce RTX 4080"));
        assert!(sys_log.contains("driver=621.47"));
        assert!(sys_log.contains("monitor[1]=DISPLAY1 2560x1440 240Hz"));

        let launcher_log = read_entry(&mut archive, "logs/launcher.log")?;
        assert!(launcher_log.contains("Opened <path>"));
        assert!(launcher_log.contains("token:<redacted>"));

        let crashes_log = read_entry(&mut archive, "data/1234ABCD/crashes.log")?;
        assert!(crashes_log.contains("unhandled exception 0x887A0006"));

        // 2. Summary extracted timestamped crash code 0x887A0006.
        let summary = read_entry(&mut archive, "summary.md")?;
        assert!(summary.contains("0x887A0006"));

        // 3. build.json has launcher 1.0.0 and prerelease release string.
        let build_json: Value = serde_json::from_str(&read_entry(&mut archive, "build.json")?)?;
        assert_eq!(build_json["launcher"], env!("CARGO_PKG_VERSION"));
        assert_eq!(build_json["launcher"], "1.0.0");
        assert_eq!(build_json["release"], "v0.7.0-experimental");

        // 4. system.json has GPU, VRAM, driver, HAGS, Dev Mode, and sanitized monitor.
        let sys_json: Value = serde_json::from_str(&read_entry(&mut archive, "system.json")?)?;
        assert_eq!(sys_json["gpu"], "NVIDIA GeForce RTX 4080");
        assert_eq!(sys_json["vendor"], "nvidia");
        assert_eq!(sys_json["gpu_arch"], "ada");
        assert_eq!(sys_json["dedicated_mib"], 16048);
        assert_eq!(sys_json["driver_version"], "621.47");
        assert_eq!(sys_json["ram_mib"], 32768);
        assert_eq!(sys_json["pagefile_mib"], 49152);
        assert_eq!(sys_json["hags_enabled"], true);
        assert_eq!(sys_json["developer_mode"], true);
        assert_eq!(sys_json["vbs_enabled"], true);
        assert_eq!(sys_json["hvci_enabled"], false);
        assert_eq!(sys_json["power_saver_active"], true);
        assert_eq!(sys_json["monitors"][0]["device"], "DISPLAY1");
        assert_eq!(sys_json["monitors"][0]["refresh"], 240);

        // 5. Scrubbed velo.toml, session.json, prewarm-progress.json included.
        let velo_toml = read_entry(&mut archive, "velo.toml")?;
        assert!(velo_toml.contains("game_dir = \"<redacted>\""));
        assert!(velo_toml.contains("cache_dir = \"<redacted>\""));
        assert!(velo_toml.contains("VELO_DLSS_PATH = \"<redacted>\""));
        assert!(velo_toml.contains("VELO_TEXTURE_BIAS = \"nvidia\""));

        let session_json: Value =
            serde_json::from_str(&read_entry(&mut archive, "logs/session.json")?)?;
        assert_eq!(session_json["build"], "v0.7.0-experimental");
        assert_eq!(session_json["cpu_variant"], "znver5");

        // 6. Synthesized non-null metrics JSONs.
        let difference_json: Value =
            serde_json::from_str(&read_entry(&mut archive, "settings.diff.json")?)?;
        assert!(difference_json.is_object());
        assert_eq!(difference_json["meta.profile"], "high_end_pc");
        assert_eq!(difference_json["overrides.VELO_TEXTURE_BIAS"], "nvidia");

        let cache_json: Value =
            serde_json::from_str(&read_entry(&mut archive, "cache-summary.json")?)?;
        assert!(cache_json.is_object());
        assert_eq!(cache_json["phase"], "window_ready");
        assert_eq!(cache_json["prepared"], 120);
        assert_eq!(cache_json["total"], 120);
        assert_eq!(cache_json["complete"], true);

        let pacing_json: Value = serde_json::from_str(&read_entry(&mut archive, "pacing.json")?)?;
        assert!(pacing_json.is_object());
        assert_eq!(pacing_json["fg_boot"]["backend"], "streamline");
        assert_eq!(pacing_json["fg_boot"]["base_cap"], 120);
        assert_eq!(pacing_json["fg_boot"]["shown_cap"], 240);
        assert_eq!(pacing_json["fg_cap"]["base_cap"], 116);
        assert_eq!(pacing_json["transition_count"], 1);

        // 7. Zero PII leaks across every entry in the zip.
        for this_index in 0..archive.len() {
            let mut content = String::new();
            let mut record = archive.by_index(this_index)?;
            record.read_to_string(&mut content)?;
            for forbidden in [
                "AliceSecret",
                "alicesecret",
                "alice@example.com",
                "SuperSecretTok99",
                "xyz987",
                "76561198083722517",
            ] {
                assert!(
                    !content.contains(forbidden),
                    "entry {} leaked {}",
                    record.name(),
                    forbidden
                );
            }
        }
        Ok(())
    }

    #[test]
    fn absent_metric_sources_are_omitted_instead_of_null() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("logs"))?;
        let zip_path = build(ReportPlan {
            include_save: false,
            version: "v0.7.1",
            root,
            canaries: &[],
            hardware: None,
        })?;
        let mut archive = zip::ZipArchive::new(fs::File::open(&zip_path)?)?;
        assert!(archive.by_name("cache-summary.json").is_err());
        assert!(archive.by_name("pacing.json").is_err());
        assert!(archive.by_name("settings.diff.json").is_err());
        let mut b = String::new();
        archive.by_name("build.json")?.read_to_string(&mut b)?;
        let value: Value = serde_json::from_str(&b)?;
        assert_eq!(value["release"], "v0.7.1");
        Ok(())
    }
}

#[test]
fn extra_canaries() {
    assert_eq!(code("0X887A0006"), Some(0x887a0006));
    assert!(scan(b"Steam/UserData/42", &[r"STEAM\userdata"]).is_err());
    assert!(scan(br"sTeAm\DATA", &["steam/data"]).is_err());
}

#[test]
fn report_includes_scrubbed_mods_summary_and_vise_log() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    fs::create_dir_all(root.join("logs"))?;
    fs::create_dir_all(root.join("bin/scripts"))?;
    fs::write(root.join("bin/scripts/sprint.luau"), b"print('hi')")?;
    fs::write(root.join("bin/dxgi.dll"), mods::pe::synthetic_reshade_dll())?;
    fs::write(
        root.join("bin/vise.log"),
        b"[VISE] loaded sprint.luau from C:\\Users\\SecretName\\Velo\\bin\\scripts\\sprint.luau\n[VISE] ready\n",
    )?;

    let zip_path = build(ReportPlan {
        include_save: false,
        version: "0.7.0",
        root,
        canaries: &["SecretName"],
        hardware: None,
    })?;
    let mut archive = zip::ZipArchive::new(fs::File::open(&zip_path)?)?;
    let mut summary = String::new();
    archive
        .by_name("summary.md")?
        .read_to_string(&mut summary)?;
    assert!(summary.contains("[mods]"));
    assert!(summary.contains("sprint.luau"));
    assert!(summary.contains("dxgi.dll sha256="));

    let mut vise_log = String::new();
    archive
        .by_name("logs/vise.log")?
        .read_to_string(&mut vise_log)?;
    assert!(vise_log.contains("[VISE] ready"));
    assert!(!vise_log.contains("SecretName"));
    assert!(!vise_log.contains("C:\\"));
    Ok(())
}
