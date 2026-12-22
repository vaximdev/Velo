//! Process-wide state the implementations need.

use crate::achievements;
use std::env;
use std::path;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::Win32;

static MAIN_IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

/// Records where the title's main image is mapped. The title expects
/// `GetModuleHandle(NULL)` and friends to return this, not our own exe.
pub fn set_main_image(base: usize) {
    MAIN_IMAGE_BASE.store(base, Ordering::Release);
}

pub fn main_image() -> Option<usize> {
    match MAIN_IMAGE_BASE.load(Ordering::Acquire) {
        0 => None,
        base => Some(base),
    }
}

/// The `SizeOfImage` of the image mapped at `base`.
pub(crate) fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, and the
    // 64-bit optional header's `SizeOfImage` at NT headers + 0x50.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

/// Original file of each title image we mapped, by base address.
static IMAGE_PATHS: Mutex<Vec<(usize, PathBuf)>> = Mutex::new(Vec::new());

/// Records the file a title image was mapped from: the title asks for its
/// own path (`GetModuleFileName`) to find its data, and must not get our
/// cache copy.
pub fn set_image_path(base: usize, file_path: &Path) {
    let file_path = path::absolute(file_path).unwrap_or_else(|_| file_path.to_owned());
    let mut paths = IMAGE_PATHS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    paths.retain(|(b, _)| *b != base);
    paths.push((base, file_path));
}

/// Forgets a title image that was unmapped again.
pub fn forget_image(base: usize) {
    let mut paths = IMAGE_PATHS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    paths.retain(|(b, _)| *b != base);
}

pub fn image_path(base: usize) -> Option<PathBuf> {
    let paths = IMAGE_PATHS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    paths
        .iter()
        .find(|(b, _)| *b == base)
        .map(|(_, p)| p.clone())
}

/// The title image whose original file is called `file` (any case).
pub fn image_named(file: &str) -> Option<usize> {
    let paths = IMAGE_PATHS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    paths
        .iter()
        .find(|(_, p)| {
            p.file_name()
                .is_some_and(|value| value.eq_ignore_ascii_case(file))
        })
        .map(|(b, _)| *b)
}

/// Maps a title DLL the title loads itself (`LoadLibrary`) and returns its
/// base; `Ok(None)` if `file` is not one of the title's DLLs.
pub type TitleDllLoader = Box<dyn Fn(&str) -> Result<Option<usize>, String> + Send + Sync>;

static TITLE_DLL_LOADER: OnceLock<TitleDllLoader> = OnceLock::new();

/// Set once, by whoever mapped the title (it knows the folders and the
/// resolver); later calls are ignored.
pub fn set_title_dll_loader(loader: TitleDllLoader) {
    let _ = TITLE_DLL_LOADER.set(loader);
}

pub fn load_title_dll(file: &str) -> Result<Option<usize>, String> {
    TITLE_DLL_LOADER.get().map_or(Ok(None), |load| load(file))
}

/// What the title's manifest (`MicrosoftGame.config` beside its executable)
/// says about it, and where its persistent local storage lives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Title {
    pub id: u32,
    /// The store's product id (empty if the manifest has none).
    pub store_id: String,
    /// Persistent local storage: our folder for it and the title's quota.
    /// Game saves live beside it ([`Title::saves`]).
    pub storage: PathBuf,
    pub storage_bytes: u64,
}

impl Title {
    /// Id, store id and storage quota from the manifest (zero or empty
    /// where it has none); the storage folder is left for the caller.
    pub fn from_manifest(contents: &str) -> Title {
        let elements = elements(contents);
        let get = |file_path: &str| {
            elements
                .iter()
                .find(|(p, _)| p == file_path)
                .map(|(_, contents)| contents.as_str())
        };
        let identifier = get("Game/TitleId").and_then(|value| u32::from_str_radix(value, 16).ok());
        let storage_mb =
            get("Game/PersistentLocalStorage/SizeMB").and_then(|value| value.parse().ok());
        Title {
            id: identifier.unwrap_or(0),
            store_id: get("Game/StoreId").unwrap_or_default().to_owned(),
            storage: PathBuf::new(),
            storage_bytes: storage_mb.unwrap_or(0) << 20,
        }
    }

    /// Where game saves live: next to persistent local storage, under the
    /// data directory, never the cache.
    pub fn saves(&self) -> PathBuf {
        self.storage.with_file_name("saves")
    }

    /// The layer's settings file for the title (`crate::settings`): beside
    /// the saves.
    pub fn settings_file(&self) -> PathBuf {
        self.storage.with_file_name("settings.ini")
    }

    /// Per-title achievements store (`crate::achievements`): beside `settings.ini`
    /// and `saves/`.
    pub fn achievements_file(&self) -> PathBuf {
        self.storage.with_file_name("achievements.json")
    }
}

/// Each element of an XML text as its path from the root (`Game/TitleId`)
/// and its trimmed text up to the first child, the predefined entities
/// decoded; comments, CDATA sections, declarations and attributes are
/// skipped.
fn elements(contents: &str) -> Vec<(String, String)> {
    let mut output = Vec::new();
    let mut file_path: Vec<&str> = Vec::new();
    let mut remainder = contents;
    while let Some(open) = remainder.find('<') {
        remainder = &remainder[open..];
        let finish = if remainder.starts_with("<!--") {
            remainder
                .find("-->")
                .map(|this_remainder| this_remainder + 3)
        } else if remainder.starts_with("<![CDATA[") {
            remainder
                .find("]]>")
                .map(|this_remainder| this_remainder + 3)
        } else {
            remainder.find('>').map(|this_remainder| this_remainder + 1)
        };
        let Some(finish) = finish else { break };
        let marker = &remainder[1..finish - 1];
        remainder = &remainder[finish..];
        if marker.starts_with(['!', '?']) {
            continue;
        }
        if let Some(name) = marker.strip_prefix('/') {
            if let Some(location) = file_path
                .iter()
                .rposition(|this_file_path| *this_file_path == name.trim())
            {
                file_path.truncate(location);
            }
            continue;
        }
        let closed = marker.ends_with('/');
        let name = marker
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        file_path.push(name);
        let content = remainder[..remainder.find('<').unwrap_or(remainder.len())].trim();
        let content = [
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&quot;", "\""),
            ("&apos;", "'"),
            ("&amp;", "&"),
        ]
        .iter()
        .fold(content.to_owned(), |b, (entity, c)| b.replace(entity, c));
        output.push((file_path.join("/"), content));
        if closed {
            file_path.pop();
        }
    }
    output
}

static TITLE: Mutex<Option<Title>> = Mutex::new(None);

pub fn set_title(title: Title) {
    achievements::bind_title(&title);
    *TITLE.lock().unwrap_or_else(|error| error.into_inner()) = Some(title);
}

/// The running title; the default (id 0, no storage) until set.
pub fn title() -> Title {
    TITLE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .unwrap_or_default()
}

fn console_power_policy(
    eco_qos: Option<&str>,
) -> Win32::System::Threading::PROCESS_POWER_THROTTLING_STATE {
    use windows_sys::Win32::System::Threading::{
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
    };

    let mut control = PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
    if !eco_qos.is_some_and(|this_eco_qos| this_eco_qos.trim() == "0") {
        control |= PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    }
    PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: control,
        StateMask: 0,
    }
}

/// Gives the process the console's millisecond timers and keeps EcoQoS
/// execution-speed throttling disabled so audio/XMA/mix threads stay
/// completely unthrottled even when `VELO_UNFOCUSED_FPS` caps background
/// frame pacing. Titles pace themselves with short waits (the title's audio
/// mixer sleeps about 4 ms per 5.3 ms block) and cannot tune the timer on
/// the console; Windows 11 drops both timer resolution and execution speed
/// while the window is unfocused unless the process opts out.
pub fn use_console_timers() {
    use windows_sys::Win32::Media::timeBeginPeriod;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
    };
    let eco_qos = env::var("VELO_DISABLE_ECOQOS").ok();
    let keep = console_power_policy(eco_qos.as_deref());
    // SAFETY: plain process settings; `keep` outlives the call.
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const keep).cast(),
            size_of_val(&keep) as u32,
        );
        timeBeginPeriod(1);
    }
}

#[cfg(test)]
mod power_policy_tests {
    use super::*;

    #[test]
    fn console_timing_and_execution_speed_opt_out() {
        let default = console_power_policy(None);
        assert_eq!(default.ControlMask, 0x4 | 0x1);
        assert_eq!(default.StateMask, 0);
        let explicit_disable = console_power_policy(Some("1"));
        assert_eq!(explicit_disable.ControlMask, 0x4 | 0x1);
        assert_eq!(explicit_disable.StateMask, 0);
        let allow_eco_qos = console_power_policy(Some("0"));
        assert_eq!(allow_eco_qos.ControlMask, 0x4);
        assert_eq!(allow_eco_qos.StateMask, 0);
    }
}
