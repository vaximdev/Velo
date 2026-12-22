use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::env;
use std::io;
use std::sync::LazyLock;
use std::time::SystemTime;
use velo_settings::{
    Catalog, Conflicts, Manifest, Preset,
    legacy::{self, EngineCompat},
};

/// Sony vendor ID and DualSense / PSVR2 Sense product IDs (GitHub #140).
pub const SONY_VID: u16 = 0x054C;
pub const DUALSENSE_PID: u16 = 0x0CE6;
pub const DUALSENSE_EDGE_PID: u16 = 0x0DF2;
pub const PSVR2_SENSE_PIDS: [u16; 2] = [0x0E45, 0x0E46];

/// Returns true only for real DualSense / DualSense Edge controllers, explicitly
/// filtering out PSVR2 Sense controllers (`0x0E45`, `0x0E46`) to avoid Bluetooth false positives.
pub fn is_dualsense_hid(vid: u16, pid: u16) -> bool {
    if vid != SONY_VID || PSVR2_SENSE_PIDS.contains(&pid) {
        return false;
    }
    matches!(pid, DUALSENSE_PID | DUALSENSE_EDGE_PID)
}

/// Parse `(vid, pid)` from a Windows USB or Bluetooth HID device path, e.g.
/// `\\?\HID#VID_054C&PID_0CE6...` or `\\?\HID#{...}_VID&0002054C_PID&0CE6...`.
pub fn parse_hid_vid_pid(device_path: &str) -> Option<(u16, u16)> {
    let upper = device_path.to_ascii_uppercase();
    let extract_hex = |prefixes: &[&str]| -> Option<u16> {
        for prefix in prefixes {
            if let Some(position) = upper.find(prefix) {
                let tail = &upper[position + prefix.len()..];
                let hex: String = tail
                    .chars()
                    .take_while(|character| character.is_ascii_hexdigit())
                    .collect();
                if hex.len() >= 4 {
                    let last4 = &hex[hex.len() - 4..];
                    if let Ok(v) = u16::from_str_radix(last4, 16) {
                        return Some(v);
                    }
                }
            }
        }
        None
    };
    let vid = extract_hex(&["VID_", "VID&"])?;
    let pid = extract_hex(&["PID_", "PID&"])?;
    Some((vid, pid))
}

/// Returns true only when `device_path` belongs to a real DualSense / DualSense Edge HID device,
/// filtering out PSVR2 Sense Bluetooth controllers (`0x0E45` / `0x0E46`, GitHub #140).
pub fn is_dualsense_hid_path(device_path: &str) -> bool {
    parse_hid_vid_pid(device_path).is_some_and(|(vid, pid)| is_dualsense_hid(vid, pid))
}

#[cfg(windows)]
fn query_dualsense_connected() -> bool {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct RawInputDeviceList {
        device: *mut core::ffi::c_void,
        ty: u32,
    }
    const RIM_TYPEHID: u32 = 2;
    const RIDI_DEVICENAME: u32 = 0x2000_0007;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetRawInputDeviceList(
            devices: *mut RawInputDeviceList,
            num_devices: *mut u32,
            cb_size: u32,
        ) -> u32;
        fn GetRawInputDeviceInfoW(
            device: *mut core::ffi::c_void,
            command: u32,
            data: *mut core::ffi::c_void,
            size: *mut u32,
        ) -> u32;
    }

    unsafe {
        let entry_size = core::mem::size_of::<RawInputDeviceList>() as u32;
        let mut total: u32 = 0;
        if GetRawInputDeviceList(core::ptr::null_mut(), &mut total, entry_size) == u32::MAX
            || total == 0
        {
            return false;
        }
        let mut list = vec![RawInputDeviceList::default(); total as usize];
        let stored = GetRawInputDeviceList(list.as_mut_ptr(), &mut total, entry_size);
        if stored == u32::MAX {
            return false;
        }
        for dev in list.into_iter().take(stored as usize) {
            if dev.ty != RIM_TYPEHID {
                continue;
            }
            let mut chars: u32 = 0;
            if GetRawInputDeviceInfoW(
                dev.device,
                RIDI_DEVICENAME,
                core::ptr::null_mut(),
                &mut chars,
            ) == u32::MAX
                || chars == 0
                || chars > 4096
            {
                continue;
            }
            let mut buffer = vec![0u16; chars as usize];
            let actual = GetRawInputDeviceInfoW(
                dev.device,
                RIDI_DEVICENAME,
                buffer.as_mut_ptr().cast(),
                &mut chars,
            );
            if actual == u32::MAX {
                continue;
            }
            let finish = buffer
                .iter()
                .position(|&this_buffer| this_buffer == 0)
                .unwrap_or(buffer.len());
            let file_path = String::from_utf16_lossy(&buffer[..finish]);
            if is_dualsense_hid_path(&file_path) {
                return true;
            }
        }
        false
    }
}

#[cfg(not(windows))]
#[allow(dead_code)]
fn query_dualsense_connected() -> bool {
    false
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VersionManifest {
    pub version: String,
    #[serde(default)]
    pub min_launcher: Option<String>,
    #[serde(default)]
    pub config_schema: Option<u32>,
    #[serde(default)]
    pub release_api: Option<String>,
    #[serde(default)]
    pub fallback_release_api: Option<String>,
    #[serde(default)]
    pub cache_epoch: Option<String>,
    #[serde(default)]
    pub shader_hash: Option<String>,
}

pub fn read_version_manifest(root: &Path) -> Result<VersionManifest> {
    let raw_value =
        read(&root.join("bin/version.json"), 8192).context("Cannot read bin/version.json")?;
    let value: serde_json::Value = parse(&raw_value)?;
    let version = value["version"]
        .as_str()
        .context("missing version")?
        .to_string();
    Ok(VersionManifest {
        version,
        min_launcher: value
            .get("min_launcher")
            .and_then(|x| x.as_str())
            .map(Into::into),
        config_schema: value
            .get("config_schema")
            .and_then(|x| x.as_u64())
            .and_then(|this_value| u32::try_from(this_value).ok()),
        release_api: value
            .get("release_api")
            .and_then(|x| x.as_str())
            .map(Into::into),
        fallback_release_api: value
            .get("fallback_release_api")
            .and_then(|x| x.as_str())
            .map(Into::into),
        cache_epoch: value
            .get("cache_epoch")
            .and_then(|x| x.as_str())
            .map(Into::into),
        shader_hash: value
            .get("shader_hash")
            .and_then(|x| x.as_str())
            .map(Into::into),
    })
}

fn is_runtime_exe(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("velo")
}

fn is_target_exe(file_path: &Path) -> bool {
    file_path.is_absolute()
        && clean(file_path).is_ok()
        && file_path.is_file()
        && file_path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("exe"))
        && file_path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| !is_runtime_exe(value))
}

pub const GAME_FILES: [&str; 5] = [
    "Bink2Scarlett.dll",
    "libHttpClient.GDK.dll",
    "XboxBvhBuilder.dll",
    "amd_fidelityfx_loader_xbox.dll",
    "MicrosoftGame.Config",
];
pub const TTPF: &str = "data/ttdb/graphics/ttdb_graphics.ttpf";
pub const TTPF_BYTES: u64 = 34_411_776;
pub const APPDATA_RPF: &str = "appdata0.rpf";

/// What a game folder holds of the files the title cannot start without, and of its build markers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameFiles {
    pub missing: Vec<&'static str>,
    pub ttpf_bytes: Option<u64>,
    pub appdata: bool,
}

/// Inspects `dir`, matching the required file names without regard to case.
pub fn game_files(folder: &Path) -> GameFiles {
    let present: HashSet<String> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|record| record.path().is_file())
        .filter_map(|record| record.file_name().to_str().map(str::to_ascii_lowercase))
        .collect();
    GameFiles {
        missing: GAME_FILES
            .into_iter()
            .filter(|name| !present.contains(&name.to_ascii_lowercase()))
            .collect(),
        ttpf_bytes: fs::metadata(folder.join(TTPF))
            .ok()
            .filter(|meta| meta.is_file())
            .map(|meta| meta.len()),
        appdata: folder.join(APPDATA_RPF).is_file(),
    }
}

fn manifest_text(folder: &Path) -> Option<String> {
    let config = folder.join("MicrosoftGame.config");
    let raw_value = read(&config, 256 << 10).ok()?;
    let contents = String::from_utf8_lossy(&raw_value);
    static COMMENTS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?s)<!--.*?(?:-->|$)").unwrap());
    Some(COMMENTS.replace_all(&contents, "").into_owned())
}

fn manifest_executable(folder: &Path) -> Option<PathBuf> {
    let contents = manifest_text(folder)?;
    let re = regex::Regex::new(r#"(?i)<Executable\b[^>]*\bName\s*=\s*"([^"]+\.exe)""#).ok()?;
    for limit in re.captures_iter(&contents) {
        let relative = Path::new(limit[1].trim());
        if let Ok(option) = inside(folder, relative)
            && is_target_exe(&option)
        {
            return Some(option);
        }
    }
    None
}

pub fn resolve_executable(file_path: &Path) -> Option<PathBuf> {
    if !file_path.is_absolute() || clean(file_path).is_err() {
        return None;
    }
    if is_target_exe(file_path) {
        return Some(file_path.to_path_buf());
    }
    if !file_path.is_dir() {
        return None;
    }
    if let Some(executable) = manifest_executable(file_path) {
        return Some(executable);
    }
    let mut located = Vec::new();
    for record in fs::read_dir(file_path).ok()?.flatten() {
        let path_result = record.path();
        if is_target_exe(&path_result) {
            located.push(path_result);
        }
    }
    (located.len() == 1).then(|| located.pop().unwrap())
}

pub fn steam_roots() -> Vec<PathBuf> {
    let mut roots = vec![];
    #[cfg(windows)]
    unsafe {
        use windows::{Win32::System::Registry::*, core::w};
        let mut buffer = [0u16; 32768];
        let mut size = std::mem::size_of_val(&buffer) as u32;
        if RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Valve\\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .is_ok()
        {
            roots.push(PathBuf::from(String::from_utf16_lossy(
                &buffer[..(size as usize / 2).saturating_sub(1)],
            )))
        }
    }
    #[cfg(not(windows))]
    if let Some(home) = env::var_os("HOME") {
        for sub in [
            ".local/share/Steam",
            ".steam/steam",
            ".var/app/com.valvesoftware.Steam/.local/share/Steam",
        ] {
            roots.push(PathBuf::from(&home).join(sub))
        }
    }
    roots.retain(|root| root.is_dir());
    roots
}

pub fn xbox_roots() -> Vec<PathBuf> {
    if cfg!(windows) {
        ('C'..='G')
            .map(|drive| PathBuf::from(format!("{drive}:\\XboxGames")))
            .collect()
    } else {
        Vec::new()
    }
}

fn parse_steam_library_folders(steam_root: &Path) -> Vec<PathBuf> {
    let mut libs = vec![steam_root.to_path_buf()];
    let vdf = steam_root.join("steamapps/libraryfolders.vdf");
    if let Ok(raw_bytes) = read(&vdf, 1 << 20)
        && let Ok(contents) = std::str::from_utf8(&raw_bytes)
    {
        static PATH_RE: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r#"(?i)"path"\s+"([^"]+)""#).unwrap());
        for limit in PATH_RE.captures_iter(contents) {
            let path_buffer = PathBuf::from(limit[1].replace("\\\\", "\\"));
            if path_buffer.is_dir() && !libs.contains(&path_buffer) {
                libs.push(path_buffer);
            }
        }
    }
    libs
}

fn hints(root: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![];
    // 1. velo.toml [meta] game_dir takes top priority
    if let Ok(config) = store::load_velo(root)
        && !config.meta.game_dir.trim().is_empty()
    {
        let path_buffer = PathBuf::from(config.meta.game_dir.trim());
        if path_buffer.is_absolute() {
            candidates.push(path_buffer);
        }
    }
    // 2. Legacy game-dir.txt in root or parent
    for base in [root, root.parent().unwrap_or(root)] {
        if let Ok(b) = read(&base.join("game-dir.txt"), 65536)
            && let Some(text_line) = b.split(|b| matches!(b, 10 | 13)).next()
            && let Ok(t) = std::str::from_utf8(text_line)
        {
            let path_buffer =
                PathBuf::from(t.trim_start_matches('\u{feff}').trim().trim_matches('"'));
            if path_buffer.is_absolute() && !candidates.contains(&path_buffer) {
                candidates.push(path_buffer)
            }
        }
    }
    candidates
}

fn scan_xbox_games_root(base: &Path, paths: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for record in entries.flatten() {
        let path_result = record.path();
        if !path_result.is_dir() {
            continue;
        }
        let content = path_result.join("Content");
        let folder = if content.is_dir() {
            content
        } else {
            path_result
        };
        if folder.join("MicrosoftGame.config").is_file()
            && manifest_executable(&folder).is_some()
            && !paths.contains(&folder)
        {
            paths.push(folder);
        }
    }
}

fn push_valid_title_dir(folder: PathBuf, located: &mut Vec<PathBuf>) {
    if folder.is_dir()
        && folder.join("MicrosoftGame.config").is_file()
        && manifest_executable(&folder).is_some()
        && !located.contains(&folder)
    {
        located.push(folder);
    }
}

/// Auto-discover GDK title directories containing `MicrosoftGame.config` across:
/// 1. Configured `velo.toml` `meta.game_dir` and `game-dir.txt`
/// 2. `root` and sibling folders under `root.parent()`
/// 3. `XboxGames\*\Content` on common drives (`C:`..`G:` on Windows) + `root/XboxGames`
/// 4. Steam library `steamapps/common/*` folders
pub fn auto_discover_titles(root: &Path, steam: &[PathBuf], xbox: &[PathBuf]) -> Vec<PathBuf> {
    let mut located = Vec::new();

    for item in hints(root) {
        let folder = if item.is_file() {
            item.parent().unwrap_or(&item).to_path_buf()
        } else {
            item
        };
        push_valid_title_dir(folder, &mut located);
    }
    push_valid_title_dir(root.to_path_buf(), &mut located);

    // Sibling folders next to launcher root
    if let Some(parent) = root.parent()
        && let Ok(entries) = fs::read_dir(parent)
    {
        for record in entries.flatten() {
            let path_result = record.path();
            if path_result == root || !path_result.is_dir() {
                continue;
            }
            if path_result.join("MicrosoftGame.config").is_file() {
                push_valid_title_dir(path_result, &mut located);
            } else if path_result.join("Content/MicrosoftGame.config").is_file() {
                push_valid_title_dir(path_result.join("Content"), &mut located);
            } else if path_result
                .file_name()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case("XboxGames"))
            {
                scan_xbox_games_root(&path_result, &mut located);
            }
        }
    }

    for base in xbox {
        scan_xbox_games_root(base, &mut located);
    }

    // Steam libraries
    for sroot in steam {
        for lib in parse_steam_library_folders(sroot) {
            let common = lib.join("steamapps/common");
            if let Ok(entries) = fs::read_dir(common) {
                for record in entries.flatten() {
                    let path_result = record.path();
                    if path_result.is_dir() {
                        if path_result.join("MicrosoftGame.config").is_file() {
                            push_valid_title_dir(path_result, &mut located);
                        } else if path_result.join("Content/MicrosoftGame.config").is_file() {
                            push_valid_title_dir(path_result.join("Content"), &mut located);
                        }
                    }
                }
            }
        }
    }

    located
}

pub fn game(root: &Path, steam: &[PathBuf], xbox: &[PathBuf]) -> Option<PathBuf> {
    let mut candidates = hints(root);
    candidates.push(root.into());
    if let Some(located) = candidates
        .into_iter()
        .find_map(|option| resolve_executable(&option))
    {
        return Some(located);
    }
    auto_discover_titles(root, steam, xbox)
        .into_iter()
        .find_map(|folder| resolve_executable(&folder))
}

pub(crate) const UNSET_TITLE_ID: &str = "00000000";

pub(crate) fn valid_title_id(contents: &str) -> bool {
    contents.len() == 8 && contents.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn title_id(root: &Path, game_folder: Option<&Path>) -> String {
    let hint = game_folder
        .map(Path::to_owned)
        .or_else(|| hints(root).into_iter().find(|item| item.exists()));
    let file_path = hint.as_deref().unwrap_or(root);
    let folder = if file_path.is_file() {
        file_path.parent().unwrap_or(root)
    } else {
        file_path
    };
    if let Some(contents) = manifest_text(folder)
        && let Some(identifier) = regex::Regex::new(r"(?i)<TitleId>\s*([0-9a-f]{8})\s*</TitleId>")
            .unwrap()
            .captures(&contents)
    {
        return identifier[1].to_ascii_uppercase();
    }
    inside(root, Path::new("data"))
        .ok()
        .and_then(|payload| fs::read_dir(payload).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|record| {
            let name = record.file_name().into_string().ok()?;
            (valid_title_id(&name)
                && !name.eq_ignore_ascii_case(UNSET_TITLE_ID)
                && record.file_type().ok()?.is_dir())
            .then_some(name)
        })
        .min()
        .map(|identifier| identifier.to_ascii_uppercase())
        .unwrap_or_else(|| UNSET_TITLE_ID.into())
}

pub fn settings_rel(title_id: &str) -> String {
    format!("data/{title_id}/settings.ini")
}

pub fn profile_applied_rel(title_id: &str) -> String {
    format!("data/{title_id}/profile-applied.txt")
}

pub fn saves_rel(title_id: &str) -> String {
    format!("data/{title_id}/saves/0009000000000001")
}

pub fn scid(title_id: &str) -> String {
    format!(
        "00000000-0000-0000-0000-{:0>12}",
        title_id.to_ascii_lowercase()
    )
}

pub fn sha(file_path: &Path) -> Result<String> {
    clean(file_path)?;
    ensure!(file_path.is_file());
    let mut file = fs::File::open(file_path)?;
    let mut sha256 = Sha256::new();
    io::copy(&mut file, &mut sha256)?;
    Ok(format!("{:x}", sha256.finalize()))
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    /// 1-based display index (`"1"`, `"2"`, ...).
    pub index: u32,
    /// OS device identifier (e.g. `\\.\DISPLAY1`).
    pub device: String,
    /// Human-readable display label (e.g. `Generic PnP Monitor` or `DISPLAY1`).
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
    pub primary: bool,
    pub hdr_capable: Option<bool>,
}

impl MonitorInfo {
    pub fn resolution_string(&self) -> String {
        format!("{}x{}", self.width, self.height)
    }

    pub fn display_label(&self) -> String {
        let header = if self.hdr_capable == Some(true) {
            " HDR"
        } else {
            ""
        };
        format!(
            "{}: {} ({}x{} @ {}Hz{})",
            self.index, self.name, self.width, self.height, self.refresh, header
        )
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize, Clone)]
pub struct Hardware {
    #[serde(default)]
    pub ram_mib: u64,
    pub gpu: Option<String>,
    pub vendor: Option<u32>,
    pub dedicated_mib: Option<usize>,
    pub monitor: Option<String>,
    pub refresh: Option<u32>,
    pub resolution: Option<String>,
    #[serde(default)]
    pub monitors: Vec<MonitorInfo>,
    #[serde(default)]
    pub driver_version: Option<String>,
    #[serde(default)]
    pub gpu_arch: Option<String>,
    #[serde(default)]
    pub pagefile_mib: Option<u64>,
    #[serde(default)]
    pub hags_enabled: Option<bool>,
    #[serde(default)]
    pub is_windows_11_or_newer: bool,
    #[serde(default)]
    pub vrr_supported: Option<bool>,
    #[serde(default)]
    pub developer_mode: Option<bool>,
    #[serde(default)]
    pub hvci_enabled: Option<bool>,
    #[serde(default)]
    pub vbs_enabled: Option<bool>,
    #[serde(default)]
    pub power_saver_active: Option<bool>,
    #[serde(default)]
    pub dualsense_connected: bool,
}

impl Hardware {
    /// Resolve the selected monitor from `velo.toml` `[display] monitor` (`"primary"`, `"1"`..`"9"`,
    /// or `"\\.\DISPLAYx"`), falling back to primary or first available monitor.
    pub fn selected_monitor(&self, selector: &str) -> Option<&MonitorInfo> {
        let trim_result = selector.trim();
        if trim_result.is_empty()
            || trim_result.eq_ignore_ascii_case("primary")
            || trim_result.eq_ignore_ascii_case("default")
        {
            return self
                .monitors
                .iter()
                .find(|monitor| monitor.primary)
                .or_else(|| self.monitors.first());
        }
        if let Ok(idx) = trim_result.parse::<u32>()
            && let Some(this_monitors) = self.monitors.iter().find(|monitor| monitor.index == idx)
        {
            return Some(this_monitors);
        }
        self.monitors
            .iter()
            .find(|monitor| monitor.device.eq_ignore_ascii_case(trim_result))
            .or_else(|| self.monitors.iter().find(|monitor| monitor.primary))
            .or_else(|| self.monitors.first())
    }

    pub fn selected_resolution(&self, selector: &str) -> Option<String> {
        self.selected_monitor(selector)
            .map(MonitorInfo::resolution_string)
            .or_else(|| self.resolution.clone())
    }

    pub fn selected_refresh(&self, selector: &str) -> Option<u32> {
        self.selected_monitor(selector)
            .map(|item| item.refresh)
            .or(self.refresh)
    }

    pub fn selected_hdr_capable(&self, selector: &str) -> Option<bool> {
        self.selected_monitor(selector)
            .and_then(|value| value.hdr_capable)
    }

    pub fn vendor_name(&self) -> &'static str {
        gpu_vendor_name(self.vendor, self.gpu.as_deref())
    }

    pub fn arch_name(&self) -> &'static str {
        let gtx = self.gpu.as_deref().is_some_and(is_gtx);
        if let Some(this_gpu_arch) = self.gpu_arch.as_deref().filter(|_| !gtx) {
            match this_gpu_arch {
                "blackwell" => return "blackwell",
                "ada" => return "ada",
                "ampere" => return "ampere",
                "turing" => return "turing",
                "rdna4" => return "rdna4",
                "rdna3" => return "rdna3",
                "rdna2" => return "rdna2",
                "arc" => return "arc",
                _ => {}
            }
        }
        detect_gpu_arch(self.vendor, self.gpu.as_deref()).unwrap_or("unknown")
    }
}

pub fn gpu_vendor_name(vendor: Option<u32>, gpu_name: Option<&str>) -> &'static str {
    match vendor {
        Some(0x10de) => return "nvidia",
        Some(0x1002) => return "amd",
        Some(0x8086) => return "intel",
        _ => {}
    }
    let name = gpu_name.unwrap_or_default().to_ascii_lowercase();
    if name.contains("nvidia") || name.contains("geforce") || name.contains("rtx") {
        "nvidia"
    } else if name.contains("amd") || name.contains("radeon") {
        "amd"
    } else if name.contains("intel") || name.contains("arc") {
        "intel"
    } else {
        "unknown"
    }
}

fn is_gtx(gpu_name: &str) -> bool {
    gpu_name.to_ascii_lowercase().contains("gtx")
}

pub fn detect_gpu_arch(vendor: Option<u32>, gpu_name: Option<&str>) -> Option<&'static str> {
    let name = gpu_name?.to_ascii_lowercase();
    let gpu_vendor_name_result = gpu_vendor_name(vendor, Some(&name));
    if gpu_vendor_name_result == "nvidia" {
        if is_gtx(&name) {
            return None;
        }
        if name.contains("rtx 50")
            || name.contains("rtx50")
            || name.contains("blackwell")
            || name.contains("rtx pro 6000")
            || name.contains("rtx pro 5000")
            || name.contains("rtx pro 4500")
            || name.contains("rtx pro 4000")
        {
            return Some("blackwell");
        }
        if name.contains("rtx 40") || name.contains("rtx40") || name.contains("ada") {
            return Some("ada");
        }
        if name.contains("rtx 30") || name.contains("rtx30") || name.contains("ampere") {
            return Some("ampere");
        }
        if name.contains("rtx 20") || name.contains("rtx20") || name.contains("turing") {
            return Some("turing");
        }
    } else if gpu_vendor_name_result == "amd" {
        if name.contains("rx 90") || name.contains("rdna 4") {
            return Some("rdna4");
        }
        if name.contains("rx 7") || name.contains("rdna 3") {
            return Some("rdna3");
        }
        if name.contains("rx 6") || name.contains("rdna 2") {
            return Some("rdna2");
        }
    } else if gpu_vendor_name_result == "intel" && name.contains("arc") {
        return Some("arc");
    }
    None
}

/// Convert a Windows WDDM driver version string (e.g., `"32.0.15.7242"` or `"32.0.16.2101"`)
/// into the user-facing NVIDIA driver version (`"572.42"` or `"621.01"`).
pub fn parse_wddm_nvidia_driver(contents: &str) -> Option<String> {
    let pieces: Vec<u32> = contents
        .trim()
        .split('.')
        .map(|item| item.parse::<u32>().ok())
        .collect::<Option<Vec<_>>>()?;
    if pieces.len() == 4 {
        let major = (pieces[2] % 10) * 100 + (pieces[3] / 100);
        let minor = pieces[3] % 100;
        if major >= 300 {
            return Some(format!("{major}.{minor:02}"));
        }
    } else if pieces.len() == 2 && pieces[0] >= 300 {
        return Some(format!("{}.{:02}", pieces[0], pieces[1]));
    }
    None
}

/// Parse a dotted driver version like `"621.01"` or `"572.42"` (or raw WDDM `"32.0.15.7242"`)
/// into `(major, minor)` for threshold comparisons.
pub fn parse_driver_version(contents: &str) -> Option<(u32, u32)> {
    let normalized =
        parse_wddm_nvidia_driver(contents).unwrap_or_else(|| contents.trim().to_string());
    let (maj, minimum) = normalized.split_once('.')?;
    let major = maj.parse::<u32>().ok()?;
    let minor = minimum
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect::<String>()
        .parse::<u32>()
        .ok()?;
    Some((major, minor))
}

fn memory_mib() -> u64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.total_memory() >> 20
}

fn pagefile_mib() -> Option<u64> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::SystemInformation::*;
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if GlobalMemoryStatusEx(&mut status).is_ok() {
            return Some(status.ullTotalPageFile >> 20);
        }
        None
    }
    #[cfg(not(windows))]
    {
        let mut sys = sysinfo::System::new();
        sys.refresh_memory();
        Some((sys.total_memory().saturating_add(sys.total_swap())) >> 20)
    }
}

#[cfg(windows)]
fn query_nvidia_driver_version() -> Option<String> {
    use windows::{Win32::System::Registry::*, core::HSTRING};
    const CLASS_KEY: &str =
        "SYSTEM\\CurrentControlSet\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let read_size = |subkey: &str, name: &str| -> Option<String> {
        let mut buffer = [0u16; 512];
        let mut size = std::mem::size_of_val(&buffer) as u32;
        let succeeded = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &HSTRING::from(subkey),
                &HSTRING::from(name),
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut size),
            )
            .is_ok()
        };
        succeeded
            .then(|| String::from_utf16_lossy(&buffer[..(size as usize / 2).saturating_sub(1)]))
    };
    for index in 0..16 {
        let sub = format!("{CLASS_KEY}\\{index:04}");
        let provider = read_size(&sub, "ProviderName").unwrap_or_default();
        let match_id = read_size(&sub, "MatchingDeviceId").unwrap_or_default();
        if provider.to_ascii_lowercase().contains("nvidia")
            || match_id.to_ascii_lowercase().contains("ven_10de")
        {
            if let Some(raw_value) = read_size(&sub, "DriverVersion") {
                return parse_wddm_nvidia_driver(&raw_value).or(Some(raw_value));
            }
        }
    }
    None
}

#[cfg(windows)]
fn query_hags_enabled() -> Option<bool> {
    use windows::{Win32::System::Registry::*, core::w};
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let succeeded = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers"),
            w!("HwSchMode"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
        .is_ok()
    };
    match value {
        2 if succeeded => Some(true),
        0 | 1 if succeeded => Some(false),
        _ => None,
    }
}

#[cfg(windows)]
fn is_windows_11_or_newer() -> bool {
    use windows::{
        Wdk::System::SystemServices::RtlGetVersion,
        Win32::System::SystemInformation::OSVERSIONINFOW,
    };
    let mut osversioninfow = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    unsafe { RtlGetVersion(&mut osversioninfow).is_ok() && osversioninfow.dwBuildNumber >= 22000 }
}

#[cfg(windows)]
fn query_developer_mode() -> Option<bool> {
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
            System::Registry::*,
        },
        core::w,
    };
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\AppModelUnlock"),
            w!("AllowDevelopmentWithoutDevLicense"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    match status {
        ERROR_SUCCESS => Some(value == 1),
        ERROR_FILE_NOT_FOUND => Some(false),
        _ => None,
    }
}

#[cfg(any(windows, test))]
fn hvci_from_code_integrity_options(options: u32) -> bool {
    const CODEINTEGRITY_OPTION_HVCI_KMCI_ENABLED: u32 = 0x0000_0400;
    options & CODEINTEGRITY_OPTION_HVCI_KMCI_ENABLED != 0
}

#[cfg(windows)]
fn read_hklm_dword(subkey: windows::core::PCWSTR, name: windows::core::PCWSTR) -> Option<u32> {
    use windows::Win32::System::Registry::*;

    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok().then_some(value)
}

#[cfg(windows)]
fn query_hvci_enabled() -> Option<bool> {
    use windows::{
        Wdk::System::SystemInformation::{
            NtQuerySystemInformation, SystemCodeIntegrityInformation,
        },
        core::w,
    };

    #[repr(C)]
    struct SystemCodeIntegrityInfo {
        length: u32,
        code_integrity_options: u32,
    }

    let mut details = SystemCodeIntegrityInfo {
        length: std::mem::size_of::<SystemCodeIntegrityInfo>() as u32,
        code_integrity_options: 0,
    };
    let status = unsafe {
        NtQuerySystemInformation(
            SystemCodeIntegrityInformation,
            (&mut details as *mut SystemCodeIntegrityInfo).cast(),
            details.length,
            std::ptr::null_mut(),
        )
    };
    if status.0 >= 0 {
        return Some(hvci_from_code_integrity_options(
            details.code_integrity_options,
        ));
    }
    read_hklm_dword(
        w!(r"SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity"),
        w!("Enabled"),
    )
    .map(|value| value == 1)
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn hypervisor_present() -> bool {
    const CPUID_1_ECX_HYPERVISOR_PRESENT: u32 = 1 << 31;
    core::arch::x86_64::__cpuid(1).ecx & CPUID_1_ECX_HYPERVISOR_PRESENT != 0
}

#[cfg(all(windows, not(target_arch = "x86_64")))]
fn hypervisor_present() -> bool {
    true
}

#[cfg(any(windows, test))]
fn resolve_vbs_state(
    hvci: Option<bool>,
    register_vbs: Option<bool>,
    hypervisor_present: bool,
) -> Option<bool> {
    if hvci == Some(true) {
        Some(true)
    } else if !hypervisor_present {
        Some(false)
    } else {
        register_vbs
    }
}

#[cfg(windows)]
fn query_vbs_enabled(hvci_enabled: Option<bool>) -> Option<bool> {
    use windows::core::w;

    let register_vbs = read_hklm_dword(
        w!(r"SYSTEM\CurrentControlSet\Control\DeviceGuard"),
        w!("EnableVirtualizationBasedSecurity"),
    )
    .map(|value| value == 1);
    resolve_vbs_state(hvci_enabled, register_vbs, hypervisor_present())
}

#[cfg(any(windows, test))]
fn is_power_saver_guid(guid: u128) -> bool {
    const GUID_MAX_POWER_SAVINGS: u128 = 0xa1841308_3541_4fab_bc81_f71556f20b4a;
    guid == GUID_MAX_POWER_SAVINGS
}

#[cfg(windows)]
fn query_power_saver_active() -> Option<bool> {
    use windows::{
        Win32::{
            Foundation::{HLOCAL, LocalFree},
            System::Power::PowerGetActiveScheme,
        },
        core::GUID,
    };

    struct ActiveScheme(*mut GUID);
    impl Drop for ActiveScheme {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(self.0.cast())));
                }
            }
        }
    }

    let mut scheme = ActiveScheme(std::ptr::null_mut());
    let status = unsafe { PowerGetActiveScheme(None, &mut scheme.0) };
    if !status.is_ok() {
        return None;
    }
    // On success, a non-null pointer refers to a GUID that the guard will free.
    unsafe { scheme.0.as_ref() }.map(|guid| is_power_saver_guid(guid.to_u128()))
}

#[cfg(windows)]
pub fn hardware() -> Hardware {
    use windows::{
        Win32::{
            Foundation::{LPARAM, RECT},
            Graphics::{Dxgi::Common::*, Dxgi::*, Gdi::*},
        },
        core::{BOOL, Interface, PCWSTR},
    };
    fn name(w: &[u16]) -> String {
        String::from_utf16_lossy(&w[..w.iter().position(|item| *item == 0).unwrap_or(w.len())])
    }
    let hvci_enabled = query_hvci_enabled();
    let mut hw = Hardware {
        ram_mib: memory_mib(),
        pagefile_mib: pagefile_mib(),
        hags_enabled: query_hags_enabled(),
        is_windows_11_or_newer: is_windows_11_or_newer(),
        developer_mode: query_developer_mode(),
        hvci_enabled,
        vbs_enabled: query_vbs_enabled(hvci_enabled),
        power_saver_active: query_power_saver_active(),
        dualsense_connected: query_dualsense_connected(),
        ..Default::default()
    };

    // Map device name (e.g. \\.\DISPLAY1) -> HDR capability from DXGI Output6
    let mut header_by_device: Map<bool> = Map::new();
    unsafe {
        if let Ok(f) = CreateDXGIFactory1::<IDXGIFactory6>() {
            // Platform support for variable-refresh presentation. DXGI does not
            // expose a per-monitor VRR range through the output descriptor.
            let mut tearing = BOOL(0);
            hw.vrr_supported = f
                .CheckFeatureSupport(
                    DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                    (&mut tearing as *mut BOOL).cast(),
                    std::mem::size_of::<BOOL>() as u32,
                )
                .ok()
                .map(|()| tearing.as_bool());
            if let Ok(first) = f.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                0,
                DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
            ) && let Ok(d) = first.GetDesc1()
                && d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0
            {
                let gpu_name = name(&d.Description);
                hw.vendor = Some(d.VendorId);
                hw.dedicated_mib = Some(d.DedicatedVideoMemory >> 20);
                hw.gpu_arch = detect_gpu_arch(Some(d.VendorId), Some(&gpu_name)).map(Into::into);
                hw.gpu = Some(gpu_name);
            }
            for this_index in 0..16 {
                let Ok(first) = f.EnumAdapters1(this_index) else {
                    break;
                };
                for item in 0..16 {
                    let Ok(o) = first.EnumOutputs(item) else {
                        break;
                    };
                    if let Ok(d) = o.GetDesc()
                        && d.AttachedToDesktop.as_bool()
                    {
                        let dev = name(&d.DeviceName).to_ascii_uppercase();
                        let header = o
                            .cast::<IDXGIOutput6>()
                            .ok()
                            .and_then(|o6| o6.GetDesc1().ok())
                            .map(|d1| d1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
                        if let Some(header) = header {
                            header_by_device.insert(dev, header);
                        }
                    }
                }
            }
        }
    }
    if hw.vendor == Some(0x10de) {
        hw.driver_version = query_nvidia_driver_version();
    }

    // Enumerate ALL monitors via EnumDisplayMonitors + EnumDisplaySettingsW
    unsafe extern "system" fn enum_proc(
        hmon: HMONITOR,
        _: HDC,
        _: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<(String, String, bool, u32, u32, u32)>) };
        let mut monitorinfoexw = MONITORINFOEXW::default();
        monitorinfoexw.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe {
            GetMonitorInfoW(hmon, &mut monitorinfoexw.monitorInfo as *mut MONITORINFO).as_bool()
        } {
            let device_length = monitorinfoexw
                .szDevice
                .iter()
                .position(|item| *item == 0)
                .unwrap_or(monitorinfoexw.szDevice.len());
            let device = String::from_utf16_lossy(&monitorinfoexw.szDevice[..device_length]);
            let primary = (monitorinfoexw.monitorInfo.dwFlags & 1) != 0; // MONITORINFOF_PRIMARY
            let mut chosen_mode = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u32 as u16,
                ..Default::default()
            };
            if unsafe {
                EnumDisplaySettingsW(
                    PCWSTR(monitorinfoexw.szDevice.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut chosen_mode,
                )
                .as_bool()
            } && chosen_mode.dmPelsWidth > 0
                && chosen_mode.dmPelsHeight > 0
            {
                let mut disp = DISPLAY_DEVICEW {
                    cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                let friendly = if unsafe {
                    EnumDisplayDevicesW(PCWSTR(monitorinfoexw.szDevice.as_ptr()), 0, &mut disp, 0)
                        .as_bool()
                } {
                    let length = disp
                        .DeviceString
                        .iter()
                        .position(|item| *item == 0)
                        .unwrap_or(disp.DeviceString.len());
                    let from_utf16_lossy_result =
                        String::from_utf16_lossy(&disp.DeviceString[..length]);
                    if from_utf16_lossy_result.trim().is_empty() {
                        device.clone()
                    } else {
                        from_utf16_lossy_result
                    }
                } else {
                    device.clone()
                };
                list.push((
                    device,
                    friendly,
                    primary,
                    chosen_mode.dmPelsWidth,
                    chosen_mode.dmPelsHeight,
                    chosen_mode.dmDisplayFrequency.max(1),
                ));
            }
        }
        BOOL(1)
    }

    let mut raw_monitors: Vec<(String, String, bool, u32, u32, u32)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM((&mut raw_monitors as *mut Vec<_>) as isize),
        );
    }
    // Sort primary first, then by device name for deterministic 1..N indexing.
    raw_monitors
        .sort_by(|first, second| second.2.cmp(&first.2).then_with(|| first.0.cmp(&second.0)));
    for (idx, (device, friendly, primary, width, height, refresh)) in
        raw_monitors.into_iter().enumerate()
    {
        let header_capable = header_by_device.get(&device.to_ascii_uppercase()).copied();
        let mon = MonitorInfo {
            index: (idx + 1) as u32,
            device: device.clone(),
            name: friendly,
            width,
            height,
            refresh,
            primary,
            hdr_capable: header_capable,
        };
        if primary || hw.monitor.is_none() {
            hw.monitor = Some(device);
            hw.resolution = Some(mon.resolution_string());
            if refresh > 1 {
                hw.refresh = Some(refresh);
            }
        }
        hw.monitors.push(mon);
    }
    hw
}

#[cfg(not(windows))]
pub fn hardware() -> Hardware {
    let mut this_hardware = Hardware {
        ram_mib: memory_mib(),
        pagefile_mib: pagefile_mib(),
        ..Default::default()
    };
    for index in 0..16 {
        let path_buffer = PathBuf::from(format!("/sys/class/drm/card{index}/device"));
        if let Ok(to_string) = fs::read_to_string(path_buffer.join("vendor")) {
            let mib = fs::read_to_string(path_buffer.join("mem_info_vram_total"))
                .ok()
                .and_then(|this_to_string| this_to_string.trim().parse::<usize>().ok())
                .map(|item| item >> 20);
            if this_hardware.vendor.is_none() || mib > this_hardware.dedicated_mib {
                this_hardware.vendor =
                    u32::from_str_radix(to_string.trim().trim_start_matches("0x"), 16).ok();
                this_hardware.dedicated_mib = mib;
                this_hardware.gpu = fs::read_to_string(path_buffer.join("product_name"))
                    .ok()
                    .map(|to_string| to_string.trim().to_owned());
                this_hardware.gpu_arch =
                    detect_gpu_arch(this_hardware.vendor, this_hardware.gpu.as_deref())
                        .map(Into::into);
            }
        }
    }
    if let Ok(nodes) = fs::read_dir("/sys/class/drm") {
        for item in nodes.flatten() {
            if fs::read_to_string(item.path().join("status"))
                .is_ok_and(|to_string| to_string.trim() == "connected")
            {
                this_hardware.monitor = Some(item.file_name().to_string_lossy().into_owned());
                break;
            }
        }
    }
    this_hardware
}

#[derive(Debug, PartialEq)]
struct MetadataStamp {
    id: (u64, u64),
    size: u64,
    modified: SystemTime,
}
fn stamp(file_path: &Path) -> Result<Option<MetadataStamp>> {
    clean(file_path)?;
    if !file_path.try_exists()? {
        return Ok(None);
    }
    let md = file_path.metadata()?;
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt;
        (md.dev(), md.ino())
    };
    #[cfg(windows)]
    let id = {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::*};
        let file = fs::File::open(file_path)?;
        let mut details = BY_HANDLE_FILE_INFORMATION::default();
        unsafe {
            GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut details)?;
        }
        (
            details.dwVolumeSerialNumber as u64,
            ((details.nFileIndexHigh as u64) << 32) | details.nFileIndexLow as u64,
        )
    };
    Ok(Some(MetadataStamp {
        id,
        size: md.len(),
        modified: md.modified()?,
    }))
}
#[derive(Default)]
pub struct InstallStamp(Vec<(PathBuf, Option<MetadataStamp>)>);
impl InstallStamp {
    fn capture(root: &Path, files: &Map<String>, extra: &[&str]) -> Result<Self> {
        let mut paths = BTreeSet::new();
        for name in files
            .keys()
            .map(String::as_str)
            .chain(extra.iter().copied())
        {
            paths.insert(inside(root, Path::new(name))?);
        }
        let mut files = Vec::new();
        for file_path in paths {
            files.push((file_path.clone(), stamp(&file_path)?));
        }
        Ok(Self(files))
    }
    pub fn unchanged(&self) -> Result<bool> {
        for (p, previous) in &self.0 {
            if stamp(p)? != *previous {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub struct Release {
    pub stamp: InstallStamp,
    pub image: Option<fs::File>,
    pub profile_image: Option<fs::File>,
    pub exe: PathBuf,
    pub hash: String,
    pub version: String,
    pub catalog: Catalog,
    pub rules: Conflicts,
    pub paths: Map<String>,
    pub console: String,
    pub legacy: bool,
    pub is_v07: bool,
    pub cpu_variant: String,
    pub version_info: Option<VersionManifest>,
    pub custom_binary_bypass: bool,
}
pub enum Inventory {
    Verified(Box<Release>),
    ReadOnly(String),
}
pub fn discover(root: &Path) -> Inventory {
    match verify(root) {
        Ok(v) => Inventory::Verified(Box::new(v)),
        Err(error) => Inventory::ReadOnly(format!("{error:#}")),
    }
}

/// Resolve the CPU binary leaf (`velo-znver5.exe`, `velo-alderlake.exe`, or `velo.exe`)
/// and variant name (`"znver5"`, `"alderlake"`, `"x86-64-v3"`).
pub fn resolve_cpu_variant_choice(
    override_value: Option<&str>,
    probed: Option<&str>,
    has_znver5: bool,
    has_alderlake: bool,
    force_v3: bool,
) -> (&'static str, &'static str) {
    if force_v3 {
        return ("velo.exe", "x86-64-v3");
    }
    let choice = override_value
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .or_else(|| probed.map(str::trim).filter(|item| !item.is_empty()))
        .unwrap_or("x86-64-v3")
        .to_ascii_lowercase();
    match choice.as_str() {
        "znver5" if has_znver5 => ("velo-znver5.exe", "znver5"),
        "alderlake" if has_alderlake => ("velo-alderlake.exe", "alderlake"),
        _ => ("velo.exe", "x86-64-v3"),
    }
}

/// Probe `bin/velo.exe cpu-variant` (bounded timeout) to pick among `znver5`, `alderlake`, `x86-64-v3`.
/// Safely returns `None` on non-Windows or if the probe fails/times out (falling back to `velo.exe`).
pub fn probe_cpu_variant_from_binary(root: &Path) -> Option<String> {
    let tool = root.join("bin/velo.exe");
    if !tool.is_file() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new(&tool);
        command
            .current_dir(root)
            .arg("cpu-variant")
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let Ok(mut child) = command.spawn() else {
            return None;
        };
        let Ok(status) = crate::nv_heap::bounded(&mut child, std::time::Duration::from_secs(5))
        else {
            return None;
        };
        if !status.success() {
            return None;
        }
        let mut contents = String::new();
        if let Some(output) = child.stdout.take() {
            let _ = output.take(1024).read_to_string(&mut contents);
        }
        parse_cpu_variant_output(&contents)
    }
    #[cfg(not(windows))]
    {
        let _ = (root, tool);
        None
    }
}

pub fn parse_cpu_variant_output(output: &str) -> Option<String> {
    let token = output.lines().find_map(|text_line| {
        let ascii_lowercase = text_line.trim().to_ascii_lowercase();
        (!ascii_lowercase.is_empty()).then_some(ascii_lowercase)
    })?;
    match token.as_str() {
        "znver5" | "alderlake" | "x86-64-v3" => Some(token),
        _ => None,
    }
}

fn cpu_variant_override(root: &Path) -> Option<String> {
    if let Ok(config) = store::load_velo(root)
        && let Some(v) = config
            .overrides
            .get("VELO_CPU_VARIANT")
            .filter(|item| !item.trim().is_empty())
    {
        return Some(v.trim().to_string());
    }
    if let Ok(environment) = frontier::env_file(root)
        && let Some(v) = environment
            .get("VELO_CPU_VARIANT")
            .filter(|item| !item.trim().is_empty())
    {
        return Some(v.trim().to_string());
    }
    env::var("VELO_CPU_VARIANT")
        .ok()
        .filter(|item| !item.trim().is_empty())
}

/// Pure CPUID check matching `cpu_guard.rs`: requires `AuthenticAMD`, Family >= 0x1A (Zen 5+),
/// and full AVX-512 feature + OS ZMM state support so Intel CPUs can never match `zen()`.
pub fn is_amd_zen5_signature(vendor: &[u8; 12], leaf1_eax: u32, avx512_supported: bool) -> bool {
    if vendor != b"AuthenticAMD" || !avx512_supported {
        return false;
    }
    let base = (leaf1_eax >> 8) & 0xF;
    let family = if base == 0xF {
        base + ((leaf1_eax >> 20) & 0xFF)
    } else {
        base
    };
    family >= 0x1A
}

/// Host CPUID Zen 5 check guarded by `AuthenticAMD` (matches `apps/velo/src/cpu_guard.rs`).
#[cfg(target_arch = "x86_64")]
pub fn zen() -> bool {
    use core::arch::x86_64::{__cpuid, __cpuid_count, _xgetbv};
    let leaf0 = __cpuid(0);
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&leaf0.ecx.to_le_bytes());
    if &vendor != b"AuthenticAMD" || leaf0.eax < 7 {
        return false;
    }
    let leaf1 = __cpuid(1);
    let osxsave = (leaf1.ecx & (1 << 27)) != 0;
    if !osxsave {
        return false;
    }
    // SAFETY: OSXSAVE (CPUID.1:ECX[27]) is set above.
    let xcr0 = unsafe { _xgetbv(0) };
    let zmm_os = (xcr0 & 0xE6) == 0xE6;
    let leaf7 = __cpuid_count(7, 0);
    // AVX512F (16), AVX512DQ (17), AVX512BW (30), AVX512VL (31)
    let avx512_hw = (leaf7.ebx & ((1 << 16) | (1 << 17) | (1 << 30) | (1 << 31)))
        == ((1 << 16) | (1 << 17) | (1 << 30) | (1 << 31));
    is_amd_zen5_signature(&vendor, leaf1.eax, zmm_os && avx512_hw)
}

#[cfg(not(target_arch = "x86_64"))]
pub fn zen() -> bool {
    false
}

pub fn select_cpu_binary(root: &Path, force_v3: bool) -> (PathBuf, &'static str, &'static str) {
    let has_znver5 = root.join("bin/velo-znver5.exe").is_file();
    let has_alderlake = root.join("bin/velo-alderlake.exe").is_file();
    let ovr = cpu_variant_override(root);
    let probed = if force_v3 || ovr.is_some() || (!has_znver5 && !has_alderlake) {
        None
    } else {
        probe_cpu_variant_from_binary(root)
            .or_else(|| (has_znver5 && zen()).then(|| "znver5".into()))
    };
    let (leaf, variant) = resolve_cpu_variant_choice(
        ovr.as_deref(),
        probed.as_deref(),
        has_znver5,
        has_alderlake,
        force_v3,
    );
    (root.join("bin").join(leaf), leaf, variant)
}

#[cfg(test)]
fn prefer_zen(ini: &Map<String>, process: Option<String>, detected: bool) -> bool {
    let ovr = ini.get("VELO_CPU_VARIANT").cloned().or(process);
    let probed = if detected { Some("znver5") } else { None };
    resolve_cpu_variant_choice(ovr.as_deref(), probed, true, false, false).1 == "znver5"
}

fn open_read_guard(file_path: &Path) -> Result<(fs::File, String)> {
    clean(file_path)?;
    ensure!(file_path.is_file(), "Missing {}", file_path.display());
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let mut open_result = options.open(file_path)?;
    let mut sha256 = Sha256::new();
    io::copy(&mut open_result, &mut sha256)?;
    Ok((open_result, format!("{:x}", sha256.finalize())))
}

pub fn verify(root: &Path) -> Result<Release> {
    verify_with_options(root, false)
}

pub fn verify_with_options(root: &Path, force_v3: bool) -> Result<Release> {
    let mut call_result = verify_for_launch_with_options(root, force_v3)?;
    call_result.image.take();
    call_result.profile_image.take();
    Ok(call_result)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn verify_for_launch(root: &Path) -> Result<Release> {
    verify_for_launch_with_options(root, false)
}

fn parse_env_truthy(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "on" | "yes"
    )
}

/// Returns `true` ONLY when the user explicitly opted into custom/patched `velo.exe` bypass
/// via `VELO_ALLOW_CUSTOM_EXE=1` or `[launcher] allow_custom_binary = true` in `velo.toml`.
pub fn allow_custom_binary(root: &Path) -> bool {
    if env::var("VELO_ALLOW_CUSTOM_EXE")
        .ok()
        .is_some_and(|value| parse_env_truthy(&value))
    {
        return true;
    }
    if let Ok(config) = store::load_velo(root) {
        if config.launcher.allow_custom_binary {
            return true;
        }
        if config
            .overrides
            .get("VELO_ALLOW_CUSTOM_EXE")
            .is_some_and(|value| parse_env_truthy(value))
        {
            return true;
        }
    }
    false
}

pub(crate) fn verify_for_launch_with_options(root: &Path, force_v3: bool) -> Result<Release> {
    let base = resolved_root(root)?;
    let root = base.as_path();
    inside(root, Path::new("bin"))?;
    let allow_custom = allow_custom_binary(root);
    let mut custom_binary_bypass = false;
    let manifest = root.join("launcher-manifest.json");
    if manifest.try_exists()? {
        let signed = option_env!("VELO_RELEASE_KEY_HEX").and_then(|lookup_key| {
            if !velo_settings::hash(lookup_key) {
                return None;
            }
            let mut pin = [0u8; 32];
            for (index, k) in pin.iter_mut().enumerate() {
                *k = u8::from_str_radix(&lookup_key[2 * index..2 * index + 2], 16).ok()?;
            }
            Some(verify_signed(root, &pin))
        });
        match signed {
            Some(Ok(relative)) => return Ok(relative),
            Some(Err(_)) | None if allow_custom => {
                custom_binary_bypass = true;
            }
            Some(Err(error)) => return Err(error),
            None => bail!("no production release key configured"),
        }
    }
    let version_details = match read_version_manifest(root) {
        Ok(version_manifest) => version_manifest,
        Err(_) if allow_custom => {
            custom_binary_bypass = true;
            VersionManifest {
                version: "v0.8.0-custom".into(),
                ..Default::default()
            }
        }
        Err(error) => return Err(error),
    };
    let compat = legacy::check_engine_version(&version_details.version);
    let is_v07 = match compat {
        EngineCompat::V08(_) | EngineCompat::V07(_) => true,
        EngineCompat::V06Legacy(_) => false,
        EngineCompat::Unsupported(_) if allow_custom => {
            custom_binary_bypass = true;
            true
        }
        EngineCompat::Unsupported(_) => bail!("{}", legacy::REQUIREMENT),
    };
    let load_for_result = legacy::load_for(&version_details.version)?;
    let (executable, leaf, variant) = select_cpu_binary(root, force_v3);
    let timestamp = InstallStamp::capture(
        root,
        &Map::new(),
        &[
            "launcher-manifest.json",
            "bin/version.json",
            "bin/velo.exe",
            "bin/velo-znver5.exe",
            "bin/velo-alderlake.exe",
            "velo.toml",
            "env.ini",
        ],
    )?;
    let (image_file, digest) =
        open_read_guard(&executable).with_context(|| format!("Cannot verify bin/{leaf}"))?;
    let profile_image = if leaf != "velo.exe" && root.join("bin/velo.exe").is_file() {
        Some(open_read_guard(&root.join("bin/velo.exe"))?.0)
    } else {
        None
    };
    ensure!(timestamp.unchanged()?, "Build changed during verification");
    Ok(Release {
        stamp: timestamp,
        image: Some(image_file),
        profile_image,
        exe: executable,
        hash: digest,
        version: version_details.version.clone(),
        catalog: load_for_result.catalog,
        rules: load_for_result.rules,
        paths: load_for_result.plan.paths,
        console: "series-x".into(),
        legacy: true,
        is_v07,
        cpu_variant: variant.into(),
        version_info: Some(version_details),
        custom_binary_bypass,
    })
}

pub fn verify_signed(root: &Path, pin: &[u8; 32]) -> Result<Release> {
    let signed_result = Manifest::signed(
        &read(&root.join("launcher-manifest.json"), 4 << 20)?,
        &read(&root.join("launcher-manifest.json.sig"), 64)?,
        pin,
        &["run-v1"],
    )?;
    let is_v07 = match legacy::check_engine_version(&signed_result.release) {
        EngineCompat::V08(_) | EngineCompat::V07(_) => true,
        EngineCompat::V06Legacy(_) => false,
        EngineCompat::Unsupported(_) => bail!("{}", legacy::REQUIREMENT),
    };
    let timestamp = InstallStamp::capture(
        root,
        &signed_result.files,
        &[
            "launcher-manifest.json",
            "launcher-manifest.json.sig",
            "velo.toml",
            "env.ini",
        ],
    )?;
    let (_, _, detected_variant) = select_cpu_binary(root, false);
    let variant = if signed_result.binaries.contains_key(detected_variant) {
        detected_variant
    } else {
        "x86-64-v3"
    };
    let context_result = signed_result
        .binaries
        .get(variant)
        .context("unsupported CPU")?;
    ensure!(
        signed_result.files.get(&context_result.path) == Some(&context_result.sha256),
        "missing binary pin"
    );
    let picture = Some(pinned(
        &inside(root, Path::new(&context_result.path))?,
        &context_result.sha256,
    )?);
    for (p, h) in &signed_result.files {
        if p != &context_result.path {
            ensure!(sha(&inside(root, Path::new(p))?)? == *h, "changed {p}")
        }
    }
    let sidecar = |contents: &str| read(&inside(root, Path::new(contents))?, 4 << 20);
    let catalog: Catalog = parse(&sidecar(&signed_result.catalog.schema)?)?;
    let rules: Conflicts = parse(&sidecar(&signed_result.catalog.conflicts)?)?;
    ensure!(catalog.release == signed_result.release && catalog.commit == signed_result.commit);
    catalog.validate()?;
    catalog.rules(&rules)?;
    for this_preset in signed_result.catalog.presets {
        catalog.preset(&parse::<Preset>(&sidecar(&this_preset)?)?)?
    }
    ensure!(timestamp.unchanged()?, "Build changed during verification");
    let mut paths = legacy::load()?.plan.paths;
    paths.remove("VELO_SCREENSHOTS");
    paths.insert("VELO_DATA_DIR".into(), signed_result.paths.data);
    paths.insert("VELO_CACHE_DIR".into(), signed_result.paths.cache_default);
    Ok(Release {
        stamp: timestamp,
        image: picture,
        profile_image: None,
        exe: root.join(&context_result.path),
        hash: context_result.sha256.clone(),
        version: signed_result.release,
        catalog,
        rules,
        paths,
        console: signed_result.launch.console,
        legacy: false,
        is_v07,
        cpu_variant: variant.into(),
        version_info: None,
        custom_binary_bypass: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gtx_16_series_is_never_classified_as_an_rtx_architecture() {
        for gpu in [
            "NVIDIA GeForce GTX 1650",
            "NVIDIA GeForce GTX 1650 Ti with Max-Q Design",
            "NVIDIA GeForce GTX 1650 SUPER",
            "NVIDIA GeForce GTX 1660",
            "NVIDIA GeForce GTX 1660 Ti",
            "NVIDIA GeForce GTX 1660 SUPER",
            "NVIDIA GeForce GTX 1080 Ti",
        ] {
            assert_eq!(detect_gpu_arch(Some(0x10de), Some(gpu)), None, "{gpu}");
            let hardware = Hardware {
                vendor: Some(0x10de),
                gpu: Some(gpu.into()),
                ..Default::default()
            };
            assert_eq!(hardware.vendor_name(), "nvidia", "{gpu}");
            assert_eq!(hardware.arch_name(), "unknown", "{gpu}");
            for stale in ["turing", "ampere", "ada", "blackwell"] {
                let recorded = Hardware {
                    gpu_arch: Some(stale.into()),
                    ..hardware.clone()
                };
                assert_eq!(recorded.arch_name(), "unknown", "{gpu} {stale}");
            }
        }
        assert_eq!(
            detect_gpu_arch(Some(0x10de), Some("NVIDIA GeForce GTX 1650 (Turing)")),
            None
        );
        let nameless = Hardware {
            vendor: Some(0x10de),
            gpu_arch: Some("turing".into()),
            ..Default::default()
        };
        assert_eq!(nameless.arch_name(), "turing");
        for (gpu, arch) in [
            ("NVIDIA GeForce RTX 2060", "turing"),
            ("NVIDIA GeForce RTX 2080 Ti", "turing"),
            ("NVIDIA GeForce RTX 3080", "ampere"),
            ("NVIDIA GeForce RTX 4070", "ada"),
            ("NVIDIA GeForce RTX 5090", "blackwell"),
        ] {
            assert_eq!(
                detect_gpu_arch(Some(0x10de), Some(gpu)),
                Some(arch),
                "{gpu}"
            );
        }
    }

    #[test]
    fn hvci_code_integrity_options_require_the_kernel_enforcement_bit() {
        assert!(hvci_from_code_integrity_options(0x0400));
        assert!(hvci_from_code_integrity_options(0x0c01));
        assert!(!hvci_from_code_integrity_options(0));
        assert!(!hvci_from_code_integrity_options(0x0801));
    }

    #[test]
    fn vbs_registry_policy_is_ignored_while_no_hypervisor_is_running() {
        assert_eq!(
            resolve_vbs_state(Some(false), Some(true), false),
            Some(false)
        );
        assert_eq!(resolve_vbs_state(None, Some(true), false), Some(false));
        assert_eq!(resolve_vbs_state(None, None, false), Some(false));
    }

    #[test]
    fn vbs_follows_the_registry_policy_under_a_running_hypervisor() {
        assert_eq!(resolve_vbs_state(Some(false), Some(true), true), Some(true));
        assert_eq!(resolve_vbs_state(None, Some(true), true), Some(true));
        assert_eq!(
            resolve_vbs_state(Some(false), Some(false), true),
            Some(false)
        );
        assert_eq!(resolve_vbs_state(Some(false), None, true), None);
    }

    #[test]
    fn running_hvci_reports_vbs_whatever_the_registry_and_cpuid_say() {
        for register_vbs in [None, Some(false), Some(true)] {
            for hypervisor_present in [false, true] {
                assert_eq!(
                    resolve_vbs_state(Some(true), register_vbs, hypervisor_present),
                    Some(true),
                    "reg_vbs={register_vbs:?} hypervisor_present={hypervisor_present}"
                );
            }
        }
    }

    #[test]
    fn only_the_power_saver_scheme_guid_matches() {
        assert!(is_power_saver_guid(0xa1841308_3541_4fab_bc81_f71556f20b4a));
        assert!(!is_power_saver_guid(0x381b4222_f694_41f0_9685_ff5bb260df2e));
        assert!(!is_power_saver_guid(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c));
    }

    #[test]
    fn title_manifest_beats_existing_data_and_accepts_exe_hints() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("install");
        let game = tempdir_result.path().join("title");
        fs::create_dir_all(root.join("data/1234ABCD"))?;
        fs::create_dir(&game)?;
        let executable = game.join("title.exe");
        fs::write(&executable, [])?;
        let config = game.join("MicrosoftGame.config");
        fs::write(&config, "<Game><TitleId>1a2b3c4d</TitleId></Game>")?;
        assert_eq!(title_id(&root, Some(&game)), "1A2B3C4D");
        fs::write(
            tempdir_result.path().join("game-dir.txt"),
            executable.to_string_lossy().as_bytes(),
        )?;
        assert_eq!(title_id(&root, None), "1A2B3C4D");
        fs::write(&config, "<TITLEID>  abcd1234\n</titleid>")?;
        fs::write(root.join("game-dir.txt"), game.to_string_lossy().as_bytes())?;
        assert_eq!(title_id(&root, None), "ABCD1234");
        fs::write(config, "<TitleId>123456789</TitleId>")?;
        assert_eq!(title_id(&root, Some(&executable)), "1234ABCD");
        Ok(())
    }

    #[test]
    fn data_fallback_only_considers_eight_hex_directories() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let payload = tempdir_result.path().join("data");
        for name in ["cache", "logs", "1234567", "123456789", "GGGGGGGG"] {
            fs::create_dir_all(payload.join(name))?;
        }
        fs::write(payload.join("00000001"), [])?;
        assert_eq!(title_id(tempdir_result.path(), None), "00000000");
        fs::create_dir(payload.join("deadbeef"))?;
        assert_eq!(title_id(tempdir_result.path(), None), "DEADBEEF");
        fs::create_dir(payload.join("1234abcd"))?;
        assert_eq!(title_id(tempdir_result.path(), None), "1234ABCD");
        Ok(())
    }

    #[test]
    fn target_selection() {
        let tempdir_result = tempfile::tempdir().unwrap();
        let path_result = tempdir_result.path();
        let folder = path_result.join("gdk-title");
        let executable = folder.join("title.exe");
        fs::create_dir_all(&folder).unwrap();
        fs::write(&executable, b"x").unwrap();
        fs::write(
            path_result.join("game-dir.txt"),
            executable.to_string_lossy().as_bytes(),
        )
        .unwrap();
        assert_eq!(game(path_result, &[], &[]), Some(executable.clone()));

        fs::write(folder.join("VeloHelper.exe"), []).unwrap();
        assert_eq!(resolve_executable(&folder), Some(executable.clone()));
        fs::write(folder.join("helper.exe"), b"y").unwrap();
        assert_eq!(resolve_executable(&folder), None);
        fs::write(
            folder.join("MicrosoftGame.config"),
            r#"<Game><ExecutableList><Executable Name="title.exe"/></ExecutableList></Game>"#,
        )
        .unwrap();
        fs::write(
            path_result.join("game-dir.txt"),
            folder.to_string_lossy().as_bytes(),
        )
        .unwrap();
        assert_eq!(game(path_result, &[], &[]), Some(executable));
    }

    #[test]
    fn auto_discovers_sibling_xbox_and_steam_gdk_titles() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let launcher_root = tempdir_result.path().join("velo-v070");
        let xbox_content = tempdir_result.path().join("XboxGames/MyGame/Content");
        fs::create_dir_all(&launcher_root)?;
        fs::create_dir_all(&xbox_content)?;
        let executable = xbox_content.join("MyGame.exe");
        fs::write(&executable, b"pe")?;
        fs::write(
            xbox_content.join("MicrosoftGame.config"),
            r#"<Game><TitleId>AABBCCDD</TitleId><ExecutableList><Executable Name="MyGame.exe"/></ExecutableList></Game>"#,
        )?;
        let discovered = auto_discover_titles(&launcher_root, &[], &[]);
        assert_eq!(discovered, vec![xbox_content.clone()]);
        assert_eq!(game(&launcher_root, &[], &[]), Some(executable));
        Ok(())
    }

    #[test]
    fn discovers_titles_under_supplied_xbox_roots_only() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let launcher_root = tempdir_result.path().join("install/velo-v070");
        fs::create_dir_all(&launcher_root)?;
        let title = |contents: &str| -> Result<PathBuf> {
            let content = tempdir_result
                .path()
                .join(contents)
                .join("XboxGames/Title/Content");
            fs::create_dir_all(&content)?;
            fs::write(content.join("Title.exe"), b"pe")?;
            fs::write(
                content.join("MicrosoftGame.config"),
                r#"<Game><ExecutableList><Executable Name="Title.exe"/></ExecutableList></Game>"#,
            )?;
            Ok(content)
        };
        let listed = title("drive-d")?;
        title("drive-e")?;
        let xbox = [
            tempdir_result.path().join("drive-d/XboxGames"),
            tempdir_result.path().join("drive-missing/XboxGames"),
        ];
        assert_eq!(
            auto_discover_titles(&launcher_root, &[], &[]),
            Vec::<PathBuf>::new()
        );
        assert_eq!(game(&launcher_root, &[], &[]), None);
        assert_eq!(
            auto_discover_titles(&launcher_root, &[], &xbox),
            vec![listed.clone()]
        );
        assert_eq!(
            game(&launcher_root, &[], &xbox),
            Some(listed.join("Title.exe"))
        );
        Ok(())
    }

    #[test]
    fn xbox_roots_cover_common_windows_drives_only() {
        let roots = xbox_roots();
        if cfg!(windows) {
            assert_eq!(roots.len(), 5);
            assert_eq!(roots[0], PathBuf::from(r"C:\XboxGames"));
            assert_eq!(roots[4], PathBuf::from(r"G:\XboxGames"));
        } else {
            assert!(roots.is_empty());
        }
    }

    #[test]
    fn v07_unlocked_without_sha_pins_and_old_v05_rejected() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        fs::create_dir(tempdir_result.path().join("bin"))?;
        fs::write(
            tempdir_result.path().join("bin/version.json"),
            br#"{"version":"v0.5.3"}"#,
        )?;
        let Inventory::ReadOnly(reason) = discover(tempdir_result.path()) else {
            panic!("unsupported runtime accepted")
        };
        assert!(reason.contains(legacy::REQUIREMENT), "{reason}");

        // Any v0.7.* rebuilt binary is accepted without hardcoded SHA-256 pin!
        fs::write(
            tempdir_result.path().join("bin/version.json"),
            br#"{"version":"v0.7.0","config_schema":1}"#,
        )?;
        fs::write(
            tempdir_result.path().join("bin/velo.exe"),
            b"rebuilt-v070-binary",
        )?;
        let Inventory::Verified(relative) = discover(tempdir_result.path()) else {
            panic!("v0.7.0 runtime should verify cleanly");
        };
        assert!(relative.is_v07);
        assert_eq!(relative.version, "v0.7.0");
        assert_eq!(relative.cpu_variant, "x86-64-v3");
        Ok(())
    }

    #[test]
    fn v08_runtimes_verify_natively_and_future_series_are_refused() -> Result<()> {
        for version in ["v0.8.0", "v0.8.1", "v1.0.0"] {
            let tempdir_result = tempfile::tempdir()?;
            fs::create_dir(tempdir_result.path().join("bin"))?;
            let manifest = serde_json::json!({
                "version": version,
                "compat_version": version,
                "min_launcher": "0.8.0",
                "config_schema": 1,
                "cache_epoch": "v080-a",
                "shader_hash": "370024dc",
            });
            fs::write(
                tempdir_result.path().join("bin/version.json"),
                serde_json::to_vec(&manifest)?,
            )?;
            fs::write(
                tempdir_result.path().join("bin/velo.exe"),
                b"rebuilt-v080-binary",
            )?;
            let relative = match discover(tempdir_result.path()) {
                Inventory::Verified(relative) => relative,
                Inventory::ReadOnly(reason) => panic!("{version} refused: {reason}"),
            };
            assert!(relative.is_v07, "{version}");
            assert!(!relative.custom_binary_bypass, "{version}");
            assert_eq!(relative.version, version);
            assert_eq!(relative.cpu_variant, "x86-64-v3");
            assert_eq!(
                relative
                    .version_info
                    .as_ref()
                    .and_then(|version_details| version_details.min_launcher.as_deref()),
                Some("0.8.0")
            );
            assert!(verify_for_launch_with_options(tempdir_result.path(), false)?.is_v07);
        }
        for version in ["v0.9.0", "v1.1.0", "v0.5.0"] {
            let tempdir_result = tempfile::tempdir()?;
            fs::create_dir(tempdir_result.path().join("bin"))?;
            fs::write(
                tempdir_result.path().join("bin/version.json"),
                format!(r#"{{"version":"{version}","config_schema":1}}"#),
            )?;
            fs::write(tempdir_result.path().join("bin/velo.exe"), b"future-binary")?;
            let Inventory::ReadOnly(reason) = discover(tempdir_result.path()) else {
                panic!("{version} runtime accepted")
            };
            assert!(reason.contains(legacy::REQUIREMENT), "{version}: {reason}");
            assert!(reason.contains("v0.8.x"), "{reason}");
        }
        Ok(())
    }

    #[test]
    fn version_manifest_reads_optional_cache_epoch_and_shader_hash() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        fs::create_dir(tempdir_result.path().join("bin"))?;
        fs::write(
            tempdir_result.path().join("bin/version.json"),
            br#"{"version":"v0.7.0","config_schema":1}"#,
        )?;
        let plain = read_version_manifest(tempdir_result.path())?;
        assert_eq!((plain.cache_epoch, plain.shader_hash), (None, None));
        fs::write(
            tempdir_result.path().join("bin/version.json"),
            br#"{"version":"v0.7.0","cache_epoch":"v070-a","shader_hash":"370024dc"}"#,
        )?;
        fs::write(
            tempdir_result.path().join("bin/velo.exe"),
            b"rebuilt-v070-binary",
        )?;
        let Inventory::Verified(relative) = discover(tempdir_result.path()) else {
            panic!("v0.7.0 runtime should verify cleanly");
        };
        let shaders = frontier::ReleaseShaders::of(&relative);
        assert_eq!(shaders.epoch(), "v070-a");
        assert_eq!(shaders.shader_hash, Some("370024dc"));
        assert_eq!(shaders.version, "v0.7.0");
        Ok(())
    }

    #[test]
    fn cpu_variant_supports_alderlake_znver5_and_force_v3() {
        assert_eq!(
            resolve_cpu_variant_choice(None, Some("alderlake"), true, true, false),
            ("velo-alderlake.exe", "alderlake")
        );
        assert_eq!(
            resolve_cpu_variant_choice(None, Some("znver5"), true, true, false),
            ("velo-znver5.exe", "znver5")
        );
        // Force v3 overrides probed znver5/alderlake (e.g. after 0xC000001D crash)
        assert_eq!(
            resolve_cpu_variant_choice(Some("znver5"), Some("znver5"), true, true, true),
            ("velo.exe", "x86-64-v3")
        );
        // Missing optimized binary falls back safely to velo.exe
        assert_eq!(
            resolve_cpu_variant_choice(None, Some("alderlake"), false, false, false),
            ("velo.exe", "x86-64-v3")
        );
    }

    #[test]
    fn custom_binary_bypass_is_opt_in_and_allows_unpinned_custom_exe() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        fs::create_dir_all(root.join("bin"))?;
        fs::write(root.join("bin/velo.exe"), b"custom-dev-build-bytes")?;
        fs::write(root.join("launcher-manifest.json"), b"{}")?;

        assert!(!allow_custom_binary(root));
        assert!(verify(root).is_err());

        let mut config = velo_settings::velo_config::VeloConfig::default();
        config.launcher.allow_custom_binary = true;
        fs::write(root.join("velo.toml"), config.serialize())?;
        assert!(allow_custom_binary(root));
        let relative = verify(root)?;
        assert!(relative.custom_binary_bypass);
        assert!(relative.is_v07);
        assert_eq!(
            relative.exe.file_name().and_then(|value| value.to_str()),
            Some("velo.exe")
        );
        Ok(())
    }

    #[test]
    fn driver_version_and_dualsense_psvr2_filter() {
        assert_eq!(
            parse_wddm_nvidia_driver("32.0.15.7242").as_deref(),
            Some("572.42")
        );
        assert_eq!(
            parse_wddm_nvidia_driver("32.0.16.2101").as_deref(),
            Some("621.01")
        );
        assert_eq!(parse_driver_version("621.01"), Some((621, 1)));
        assert_eq!(parse_driver_version("32.0.15.7242"), Some((572, 42)));

        assert!(is_dualsense_hid(SONY_VID, DUALSENSE_PID));
        assert!(is_dualsense_hid(SONY_VID, DUALSENSE_EDGE_PID));
        assert!(!is_dualsense_hid(SONY_VID, 0x0E45)); // PSVR2 Sense Left
        assert!(!is_dualsense_hid(SONY_VID, 0x0E46)); // PSVR2 Sense Right

        // Real Windows USB & Bluetooth HID device paths (GitHub #140)
        assert!(is_dualsense_hid_path(
            r"\\?\HID#VID_054C&PID_0CE6&MI_03#8&12345678&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        ));
        assert!(is_dualsense_hid_path(
            r"\\?\HID#{00001124-0000-1000-8000-00805f9b34fb}_VID&0002054C_PID&0DF2#9&abcdef&0&0000"
        ));
        assert!(!is_dualsense_hid_path(
            r"\\?\HID#{00001124-0000-1000-8000-00805f9b34fb}_VID&0002054C_PID&0E45#9&abcdef&0&0000"
        ));
        assert!(!is_dualsense_hid_path(
            r"\\?\HID#VID_054C&PID_0E46#8&12345678&0&0000"
        ));
    }

    #[test]
    fn zen_cpuid_check_requires_authentic_amd_vendor() {
        const ZEN5_9800X3D_EAX: u32 = 0x00B4_0F40; // Family 0x1A
        const ZEN4_7800X3D_EAX: u32 = 0x00A6_0F12; // Family 0x19
        assert!(is_amd_zen5_signature(
            b"AuthenticAMD",
            ZEN5_9800X3D_EAX,
            true
        ));
        assert!(!is_amd_zen5_signature(
            b"AuthenticAMD",
            ZEN5_9800X3D_EAX,
            false
        ));
        assert!(!is_amd_zen5_signature(
            b"AuthenticAMD",
            ZEN4_7800X3D_EAX,
            true
        ));
        // Intel / Hygon CPUs must NEVER match even if Family ID collides or is spoofed!
        assert!(!is_amd_zen5_signature(
            b"GenuineIntel",
            ZEN5_9800X3D_EAX,
            true
        ));
        assert!(!is_amd_zen5_signature(
            b"HygonGenuine",
            ZEN5_9800X3D_EAX,
            true
        ));
    }

    #[test]
    fn first_line_and_uncommented_manifest_entries_win() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let folder = root.join("content");
        fs::create_dir(&folder)?;
        fs::write(folder.join("title.exe"), [])?;
        fs::write(folder.join("helper.exe"), [])?;
        fs::write(
            folder.join("MicrosoftGame.config"),
            r#"<Game><!-- <TitleId>87654321</TitleId>
            <Executable Name="helper.exe"/> --><TitleId>1234abcd</TitleId><Executable Name="title.exe"/></Game>"#,
        )?;
        fs::write(
            root.join("game-dir.txt"),
            format!("\u{feff}\"{}\"\r\nignored", folder.display()),
        )?;
        assert_eq!(title_id(root, None), "1234ABCD");
        assert_eq!(game(root, &[], &[]), Some(folder.join("title.exe")));
        Ok(())
    }

    #[test]
    fn fork_readonly() {
        let tempdir_result = tempfile::tempdir().unwrap();
        let r = tempdir_result.path();
        fs::create_dir(r.join("bin")).unwrap();
        fs::write(r.join("bin/version.json"), br#"{"version":"v0.5.1"}"#).unwrap();
        fs::write(r.join("bin/velo.exe"), b"fork").unwrap();
        assert!(matches!(discover(r), Inventory::ReadOnly(_)));
        assert!(!r.join("logs").exists());
    }
}

#[test]
fn cpu_precedence() {
    let mut ini = Map::new();
    assert!(prefer_zen(&ini, None, true));
    assert!(!prefer_zen(&ini, Some("x86-64-v3".into()), true));
    ini.insert("VELO_CPU_VARIANT".into(), "znver5".into());
    assert!(prefer_zen(&ini, Some("x86-64-v3".into()), false));
}
