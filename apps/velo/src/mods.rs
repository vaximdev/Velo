//! Native mod DLL/ASI loader and MFG Unlocker loader for `velo`.
//!
//! - `VELO_MFG_UNLOCKER=1` (or `true`/`on`) or `VELO_MFG_UNLOCKER_DLL=<path>`: enables the
//!   built-in native MFG unlocker (`2x`–`6x` on RTX 40 Ada / RTX 50 Blackwell) and also loads
//!   an external MFG Unlocker DLL (`winmm.dll` or `MFGUnlocker.dll`) before the D3D12 device or
//!   Streamline initializes when present (picking Streamline automatically if external proxy +
//!   Streamline files exist on RTX 30/20-series GPUs via `fg_choice`).
//! - Built-in `mods\` loader: loads every `.dll` / `.asi` in `<velo-root>\mods`, `<exe-dir>\mods`,
//!   and `%LOCALAPPDATA%\velo\mods` (deduplicated by filename). Set `VELO_NO_MODS=1` to disable.
//!   Non-proxy `.dll` and `.asi` plugins load after the title image is ready. When an optional
//!   delegated plugin host (`VELO_PLUGIN_HOST=<dll>`) loads successfully, it owns neighboring
//!   `.asi` plugins; if the host fails to load, velo still tries those plugins itself.
//! - A `winmm.dll` proxy beside `velo.exe`: `winmm.dll` is delay-loaded (`build.rs`), so it is
//!   loaded here, first, by its full path, instead of while Windows starts the process (the
//!   log and the run summary say which `winmm.dll` was loaded and from where).
//! - `VELO_HOST_NAME=<file name>` (`host_name`): the main module goes by that name while all of
//!   the above load, for mods that only start in a host program they know.

use crate::host_name;
use crate::host_name::Guard;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::iter;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use velo_hle::achievements;
use velo_hle::framewarp;
use velo_hle::mfg;
use velo_hle::slfg;
use velo_hle::slfg::MissingFile;

/// Non-system `winmm.dll` proxy loaded beside `velo.exe` by [`load_winmm`].
static WINMM_PROXY: OnceLock<PathBuf> = OnceLock::new();

#[cfg(windows)]
fn without_load_dialogs<T>(load: impl FnOnce() -> Result<T, u32>) -> Result<T, u32> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        GetThreadErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetThreadErrorMode,
    };

    struct RestoreErrorMode(u32);
    impl Drop for RestoreErrorMode {
        fn drop(&mut self) {
            // SAFETY: restore the mode saved on this thread by SetThreadErrorMode.
            unsafe { SetThreadErrorMode(self.0, std::ptr::null_mut()) };
        }
    }

    let mut previous = 0;
    // SAFETY: the flags are valid and the out pointer lives through the call.
    unsafe {
        let chosen_mode = GetThreadErrorMode() | SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX;
        if SetThreadErrorMode(chosen_mode, &mut previous) == 0 {
            return Err(GetLastError());
        }
    }
    let _restore = RestoreErrorMode(previous);
    load()
}

#[cfg(windows)]
fn load_library_wide(file_path: &[u16]) -> Result<windows_sys::Win32::Foundation::HMODULE, u32> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

    assert_eq!(file_path.last(), Some(&0));
    without_load_dialogs(|| {
        // SAFETY: the UTF-16 name or path is NUL-terminated.
        let raw_handle = unsafe { LoadLibraryW(file_path.as_ptr()) };
        if raw_handle.is_null() {
            Err(unsafe { GetLastError() })
        } else {
            Ok(raw_handle)
        }
    })
}

#[cfg(windows)]
fn load_library(file_path: &Path) -> Result<(), u32> {
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = file_path
        .as_os_str()
        .encode_wide()
        .chain(iter::once(0))
        .collect();
    load_library_wide(&wide).map(|_| ())
}

#[cfg(not(windows))]
fn load_library(_path: &Path) -> Result<(), u32> {
    Err(0)
}

/// Optional delegated plugin-host DLL filename (`VELO_PLUGIN_HOST=<name.dll>`).
fn configured_plugin_host() -> Option<String> {
    let raw_value = env::var("VELO_PLUGIN_HOST").ok()?;
    let trimmed = raw_value.trim();
    if trimmed.is_empty() || trimmed.contains(['/', '\\']) {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

/// Matches an XInput forwarding proxy that tries to bootstrap a delegated
/// plugin host early, using both UTF-16 marker literals so unrelated XInput
/// proxies keep their startup behavior.
fn is_plugin_host_xinput_proxy(raw_bytes: &[u8], host_library: &str, loader_log: &str) -> bool {
    [loader_log, host_library].into_iter().all(|contents| {
        let marker: Vec<u8> = contents.encode_utf16().flat_map(u16::to_le_bytes).collect();
        raw_bytes
            .windows(marker.len())
            .any(|window| window == marker)
    })
}

/// Select XInput while it is still delay-loaded. If a forwarding proxy would
/// bootstrap a configured plugin host early, load system XInput instead and
/// let the native plugin loader run after the title image is ready.
#[cfg(windows)]
pub(crate) fn load_xinput() -> anyhow::Result<()> {
    use anyhow::Context;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};

    let executable = env::current_exe()?;
    let Some(bin) = executable.parent() else {
        return Ok(());
    };
    let proxy = bin.join("xinput1_4.dll");
    if !proxy.is_file() {
        return Ok(());
    }
    let raw_bytes = fs::read(&proxy)?;
    let skip_proxy = configured_plugin_host().is_some_and(|host| {
        let stem = Path::new(&host)
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or(&host);
        let log = format!("{stem}Loader.log");
        is_plugin_host_xinput_proxy(&raw_bytes, &host, &log)
    });
    if skip_proxy {
        let name: Vec<u16> = "xinput1_4.dll\0".encode_utf16().collect();
        without_load_dialogs(|| {
            // SAFETY: NUL-terminated name; System32 is the only directory searched.
            let raw_handle = unsafe {
                LoadLibraryExW(
                    name.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if raw_handle.is_null() {
                Err(unsafe { GetLastError() })
            } else {
                Ok(())
            }
        })
        .map_err(|code| std::io::Error::from_raw_os_error(code as i32))
        .context("loading system XInput for the native plugin loader")?;
        tracing::info!(path = %proxy.display(), "using system XInput and deferring plugin host to the native mod loader");
    } else if let Err(code) = load_library(&proxy) {
        tracing::warn!(path = %proxy.display(), error = code, "XInput proxy failed to load");
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn load_xinput() -> anyhow::Result<()> {
    Ok(())
}

/// Whether an external MFG Unlocker DLL was loaded.
#[allow(dead_code)]
pub fn winmm_proxy_loaded() -> bool {
    WINMM_PROXY.get().is_some()
}

pub fn mfg_loaded() -> bool {
    mfg::external_loaded()
}

/// Auto can use an available external proxy. On can also use the built-in path.
fn mfg_asked_with(has_external: bool, chosen_mode: velo_hle::mfg::Mode) -> bool {
    use velo_hle::mfg::Mode;
    chosen_mode == Mode::On || (chosen_mode == Mode::Auto && has_external)
}

fn auto_external_mfg_allowed(
    backend: Option<&str>,
    generator: Option<&str>,
    multiplier: Option<&str>,
    runtime_found: bool,
) -> bool {
    fn names(value: Option<&str>, tokens: &[&str]) -> bool {
        value.is_some_and(|value| {
            tokens
                .iter()
                .any(|token| value.trim().eq_ignore_ascii_case(token))
        })
    }

    runtime_found
        && !names(
            backend,
            &[
                "ngx", "dlss_ngx", "native", "mvfg", "fsr", "xess", "off", "0", "false", "no",
            ],
        )
        && !names(generator, &["fsr", "xess", "mvfg"])
        && !names(multiplier, &["off", "0", "1x"])
}

fn unlocker_yields_to_framewarp(framewarp: bool, explicit_library: bool) -> bool {
    framewarp && !explicit_library
}

fn proxy_stands_down_builtin(is_system: bool, external_loaded: bool) -> bool {
    !is_system && !external_loaded
}

fn winmm_beside_exe() -> Option<PathBuf> {
    env::current_exe()
        .ok()
        .and_then(|executable| executable.parent().map(|folder| folder.join("winmm.dll")))
}

/// Where an external MFG Unlocker DLL (`winmm.dll` or `MFGUnlocker.dll`) is
/// looked for, in order: `VELO_MFG_UNLOCKER_DLL` alone when set, else the
/// `mfg` folders, falling back to a `winmm.dll` proxy beside `velo.exe`.
fn mfg_candidates() -> Vec<PathBuf> {
    if let Some(explicit) = env::var_os("VELO_MFG_UNLOCKER_DLL")
        .filter(|item| !item.is_empty())
        .map(PathBuf::from)
    {
        return vec![explicit];
    }
    let mut folders = Vec::new();
    if let Ok(executable) = env::current_exe() {
        if let Some(bin_folder) = executable.parent() {
            folders.push(bin_folder.join("mfg"));
            if let Some(root) = bin_folder.parent() {
                folders.push(root.join("mfg"));
            }
        }
    }
    if let Some(local) = env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        folders.push(local.join("velo").join("mfg"));
        folders.push(local.join("velo").join("mfg-unlocker"));
    }
    let mut candidates: Vec<PathBuf> = folders
        .into_iter()
        .flat_map(|folder| [folder.join("winmm.dll"), folder.join("MFGUnlocker.dll")])
        .collect();
    if let Some(beside) = winmm_beside_exe() {
        candidates.push(beside);
    }
    candidates
}

/// What MFG Unlocker needs that is not there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Missing {
    /// Streamline's files (`velo_hle::slfg::find_runtime`).
    Streamline,
    /// The unlocker's own `winmm.dll`.
    Proxy,
    Both,
}

/// What is done about the frame generation backend at the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FgChoice {
    /// The Streamline backend is picked for the unlocker
    /// (`velo_hle::slfg::prefer`); else the backend is as without it.
    streamline: bool,
    /// What the one warning is of, if there is one.
    warn: Option<Missing>,
}

/// The frame generation backend with MFG Unlocker. The unlocker lets DLSS
/// frame generation through only once Streamline has started; on velo's own
/// NGX path it refuses every creation (`0xBAD00001`). So with the unlocker
/// asked for (`unlocker`), no backend named by the user (`backend_named`:
/// `VELO_FG_BACKEND` is set), Streamline's files found (`streamline`) and
/// the unlocker's `winmm.dll` found (`proxy`), Streamline is picked. A
/// backend the user named stands; without the unlocker nothing is done.
/// Whatever is missing is warned of once and the backend left as it was.
fn fg_choice(unlocker: bool, backend_named: bool, streamline: bool, proxy: bool) -> FgChoice {
    let leave = |warn| FgChoice {
        streamline: false,
        warn,
    };
    if !unlocker {
        return leave(None);
    }
    if backend_named {
        // Streamline's own start says what it misses.
        return leave((!proxy).then_some(Missing::Proxy));
    }
    match (streamline, proxy) {
        (true, true) => FgChoice {
            streamline: true,
            warn: None,
        },
        (false, true) => leave(Some(Missing::Streamline)),
        (true, false) => leave(Some(Missing::Proxy)),
        (false, false) => leave(Some(Missing::Both)),
    }
}

fn folders(paths: &[PathBuf]) -> String {
    let displayed: Vec<String> = paths
        .iter()
        .map(|file_path| file_path.display().to_string())
        .collect();
    if displayed.is_empty() {
        "no folder".to_owned()
    } else {
        displayed.join(", ")
    }
}

/// The one warning of [`fg_choice`]: each file missing, where it was looked
/// for and what follows, then what to do on a line of its own. `streamline` is what
/// `velo_hle::slfg::find_runtime` missed, `proxy` every path tried for the
/// unlocker's `winmm.dll`.
fn fg_warning(missing: Missing, streamline: Option<&MissingFile>, proxy: &[PathBuf]) -> String {
    let mut lines = Vec::new();
    if matches!(missing, Missing::Proxy | Missing::Both) {
        lines.push(format!(
            "MFG Unlocker: its winmm.dll was not found (looked for: {}), so it is not loaded",
            folders(proxy)
        ));
        lines.push(
            "put it in the mfg folder beside velo.exe, or set VELO_MFG_UNLOCKER_DLL to the file"
                .to_owned(),
        );
    }
    if matches!(missing, Missing::Streamline | Missing::Both) {
        let nowhere: &[PathBuf] = &[];
        let (file, searched) = streamline
            .map_or(("sl.interposer.dll", nowhere), |this_streamline| {
                (this_streamline.file, this_streamline.searched.as_slice())
            });
        lines.push(format!(
            "MFG Unlocker: Streamline's {file} was not found (looked in: {}), so frame generation stays on the ngx \
             backend, where the unlocker refuses DLSS frame generation",
            folders(searched)
        ));
        lines.push(
            "put sl.interposer.dll, sl.common.dll, sl.dlss_g.dll, sl.reflex.dll and sl.pcl.dll in the streamline \
             folder beside velo.exe, or set VELO_STREAMLINE_DIR to their folder"
                .to_owned(),
        );
    }
    lines.join("\n  ")
}

fn should_use_builtin_unlocker(
    has_library: bool,
    explicit_library: bool,
    arch: velo_hle::mfg::Arch,
) -> bool {
    !has_library && !explicit_library && arch != velo_hle::mfg::Arch::AmpereTuring
}

fn builtin_mfg_arch(
    has_proxy: bool,
    explicit_library: bool,
    probe: impl FnOnce() -> velo_hle::mfg::Arch,
) -> Option<velo_hle::mfg::Arch> {
    // An external proxy must load before a DXGI architecture probe.
    if has_proxy || explicit_library {
        return None;
    }
    let arch = probe();
    should_use_builtin_unlocker(false, false, arch).then_some(arch)
}

/// Loads MFG Unlocker before D3D12 / Streamline initialization when
/// requested, and picks the frame generation backend it works with
/// ([`fg_choice`]). Returns true when the adjacent winmm candidate must
/// also be skipped by the ordinary WinMM loader.
fn load_mfg() -> bool {
    let explicit_library =
        env::var_os("VELO_MFG_UNLOCKER_DLL").is_some_and(|value| !value.is_empty());
    let chosen_mode = mfg::mode();
    let searched = mfg_candidates();
    let dll = searched
        .iter()
        .find(|this_searched| this_searched.is_file())
        .cloned();
    let beside_proxy = (!explicit_library)
        .then(|| WINMM_PROXY.get().cloned())
        .flatten();
    let has_proxy = dll.is_some() || beside_proxy.is_some();
    let adjacent = winmm_beside_exe().filter(|file_path| file_path.is_file());
    let same_path = |option: &Path, beside: &Path| {
        option
            .to_string_lossy()
            .eq_ignore_ascii_case(&beside.to_string_lossy())
            || (explicit_library
                && fs::canonicalize(option)
                    .ok()
                    .zip(fs::canonicalize(beside).ok())
                    .is_some_and(|(left, right)| left == right))
    };
    let selected_adjacent = dll
        .as_deref()
        .zip(adjacent.as_deref())
        .is_some_and(|(option, beside)| same_path(option, beside));
    if !mfg_asked_with(has_proxy || explicit_library, chosen_mode) {
        return explicit_library && selected_adjacent;
    }
    if unlocker_yields_to_framewarp(framewarp::wanted(), explicit_library) {
        tracing::warn!(
            "MFG Unlocker DLL not loaded because Reflex 2 Frame Warp requires the native host-paced presenter"
        );
        return selected_adjacent
            || (chosen_mode == velo_hle::mfg::Mode::Auto && adjacent.is_some());
    }
    if let Some(arch) = builtin_mfg_arch(has_proxy, explicit_library, mfg::arch) {
        tracing::info!(
            ?arch,
            "VELO_MFG_UNLOCKER=1: built-in native MFG unlocker active (no external mfg\\winmm.dll needed on RTX 40/50)"
        );
        return false;
    }
    let backend = env::var("VELO_FG_BACKEND").ok();
    let backend_named = backend
        .as_deref()
        .is_some_and(|this_backend| !this_backend.trim().is_empty());
    let streamline = slfg::find_runtime();
    if chosen_mode == velo_hle::mfg::Mode::Auto
        && !explicit_library
        && !auto_external_mfg_allowed(
            backend.as_deref(),
            env::var("VELO_FRAME_GENERATOR").ok().as_deref(),
            env::var("VELO_FRAME_GENERATION").ok().as_deref(),
            streamline.is_ok(),
        )
    {
        return adjacent.is_some();
    }
    let choice = fg_choice(true, backend_named, streamline.is_ok(), has_proxy);
    if let Some(missing) = choice.warn {
        tracing::warn!(
            "{}",
            fg_warning(missing, streamline.as_ref().err(), &searched)
        );
    }
    let already_loaded_beside = beside_proxy.as_ref().is_some_and(|proxy| {
        dll.as_ref().is_none_or(|this_library| {
            this_library
                .to_string_lossy()
                .eq_ignore_ascii_case(&proxy.to_string_lossy())
        })
    });
    if already_loaded_beside && let Some(proxy) = beside_proxy {
        mfg::set_external_loaded(true);
        if choice.streamline
            && let Ok(dir) = &streamline
        {
            slfg::prefer();
            tracing::info!(
                streamline = %dir.display(),
                "frame generation: Streamline backend picked for MFG Unlocker (VELO_FG_BACKEND is not set)"
            );
        }
        tracing::info!(
            path = %proxy.display(),
            "MFG Unlocker active via winmm.dll proxy already loaded beside velo.exe (Backspace opens its menu)"
        );
        eprintln!(
            "MFG Unlocker active ({}). Backspace opens its menu.",
            proxy.display()
        );
        warn_ampere_external_unlocker_dlss();
        return false;
    }
    let Some(dll) = dll else { return false };
    match load_library(&dll) {
        Ok(()) => {
            mfg::set_external_loaded(true);
            if choice.streamline
                && let Ok(dir) = &streamline
            {
                slfg::prefer();
                tracing::info!(
                    streamline = %dir.display(),
                    "frame generation: Streamline backend picked for MFG Unlocker (VELO_FG_BACKEND is not set)"
                );
            }
            tracing::info!(path = %dll.display(), "MFG Unlocker loaded (Backspace opens its menu)");
            eprintln!(
                "MFG Unlocker loaded ({}). Backspace opens its menu.",
                dll.display()
            );
            warn_ampere_external_unlocker_dlss();
        }
        Err(code) => {
            tracing::warn!(path = %dll.display(), error = code, "MFG Unlocker failed to load");
            eprintln!("MFG Unlocker did not load (Windows error {code}): running without it.");
        }
    }
    false
}

/// External MFG Unlocker detours NGX; on Ampere/Turing that often breaks velo's
/// direct DLSS SuperSampling init (`0xBAD00004`) while Streamline FG still works
/// (#818, #1080). Ada/Blackwell use the built-in unlocker path above and skip this.
fn warn_ampere_external_unlocker_dlss() {
    if !matches!(velo_hle::mfg::arch(), velo_hle::mfg::Arch::AmpereTuring) {
        return;
    }
    tracing::warn!(
        "MFG Unlocker (external): on RTX 20/30 the unlocker's NGX detours often make velo's DLSS \
         upscaler fail with 0xBAD00004; Streamline frame generation still works. For DLSS \
         SuperSampling, set mfg_unlocker = \"off\" and remove the unlocker's bin\\winmm.dll \
         if installed there (see #818 / #1080)."
    );
}

/// Installed mods in load order after global filename deduplication.
#[derive(Default)]
struct ModPlan {
    early: Vec<PathBuf>,
    late: DeferredMods,
    skipped: Vec<PathBuf>,
}

#[derive(Default)]
pub(crate) struct DeferredMods(Vec<DeferredMod>);

enum DeferredMod {
    Library(PathBuf),
    PluginHost { dll: PathBuf, plugins: Vec<PathBuf> },
}

fn has_ext(file_path: &Path, ext: &str) -> bool {
    file_path
        .extension()
        .is_some_and(|value| value.eq_ignore_ascii_case(ext))
}

const XINPUT_PROXIES: [&str; 6] = [
    "xinput1_1.dll",
    "xinput1_2.dll",
    "xinput1_3.dll",
    "xinput1_4.dll",
    "xinput9_1_0.dll",
    "xinputuap.dll",
];

const OTHER_PROXIES: [&str; 14] = [
    "dxgi.dll",
    "d3d9.dll",
    "d3d11.dll",
    "d3d12.dll",
    "dinput8.dll",
    "winmm.dll",
    "version.dll",
    "winhttp.dll",
    "dsound.dll",
    "mfgunlocker.dll",
    "nvngx.dll",
    "nvngx_dlss.dll",
    "nvngx_dlssd.dll",
    "nvngx_dlssg.dll",
];

fn is_xinput_proxy(name: &str) -> bool {
    XINPUT_PROXIES.contains(&name)
}

fn is_proxy_dll(name: &str) -> bool {
    is_xinput_proxy(name) || OTHER_PROXIES.contains(&name)
}

fn is_plugin_host_forwarder(file_path: &Path, host_library: Option<&str>) -> bool {
    let Some(host) = host_library else {
        return false;
    };
    let stem = Path::new(host)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(host);
    let log = format!("{stem}Loader.log");
    fs::read(file_path).is_ok_and(|raw_bytes| is_plugin_host_xinput_proxy(&raw_bytes, host, &log))
}

fn plan_mods(folders: impl IntoIterator<Item = Vec<PathBuf>>) -> ModPlan {
    let host = configured_plugin_host();
    plan_mods_with(folders, host.as_deref(), |p| {
        is_plugin_host_forwarder(p, host.as_deref())
    })
}

fn plan_mods_with(
    folders: impl IntoIterator<Item = Vec<PathBuf>>,
    plugin_host: Option<&str>,
    forwards_host: impl Fn(&Path) -> bool,
) -> ModPlan {
    let mut chosen_plan = ModPlan::default();
    let mut visited = HashSet::new();
    for mut files in folders {
        files.sort();
        let unique: Vec<_> = files
            .into_iter()
            .filter_map(|file_path| {
                let name = file_path
                    .file_name()?
                    .to_string_lossy()
                    .to_ascii_lowercase();
                if is_xinput_proxy(&name) && forwards_host(&file_path) {
                    chosen_plan.skipped.push(file_path);
                    return None;
                }
                visited.insert(name.clone()).then_some((file_path, name))
            })
            .collect();
        let has_host = plugin_host.is_some_and(|this_plugin_host| {
            unique.iter().any(|(_, name)| name == this_plugin_host)
        });
        let mut plugins: Vec<_> = if has_host {
            unique
                .iter()
                .filter(|(file_path, _)| has_ext(file_path, "asi"))
                .map(|(file_path, _)| file_path.clone())
                .collect()
        } else {
            Vec::new()
        };
        for (file_path, name) in unique {
            if plugin_host.is_some_and(|this_plugin_host| name == this_plugin_host) {
                chosen_plan.late.0.push(DeferredMod::PluginHost {
                    dll: file_path,
                    plugins: mem::take(&mut plugins),
                });
            } else if has_host && has_ext(&file_path, "asi") {
                // Delegated to the sibling plugin host DLL.
            } else if is_proxy_dll(&name) {
                chosen_plan.early.push(file_path);
            } else {
                chosen_plan.late.0.push(DeferredMod::Library(file_path));
            }
        }
    }
    chosen_plan
}

/// Skip macOS AppleDouble sidecars before looking at the extension.
fn is_mod_file(file_path: &Path) -> bool {
    file_path
        .file_name()
        .is_some_and(|name| !name.as_encoded_bytes().starts_with(b"._"))
        && file_path.is_file()
}

/// Only include the native plugins that the mod loader can load.
fn read_dir_mods(folder: PathBuf) -> Option<Vec<PathBuf>> {
    let entries = fs::read_dir(folder).ok()?;
    Some(
        entries
            .flatten()
            .map(|record| record.path())
            .filter(|item| is_mod_file(item) && (has_ext(item, "dll") || has_ext(item, "asi")))
            .collect(),
    )
}

/// If the exe folder itself holds a configured plugin host, only scan it and adjacent ASIs.
fn bin_plugin_host_files(bin_folder: &Path, host_library: &str) -> Option<Vec<PathBuf>> {
    let entries: Vec<PathBuf> = fs::read_dir(bin_folder)
        .ok()?
        .flatten()
        .map(|record| record.path())
        .filter(|item| is_mod_file(item))
        .collect();
    let has_host = entries.iter().any(|entry| {
        entry
            .file_name()
            .is_some_and(|value| value.eq_ignore_ascii_case(host_library))
    });
    if !has_host {
        return None;
    }
    Some(
        entries
            .into_iter()
            .filter(|entry| {
                entry
                    .file_name()
                    .is_some_and(|value| value.eq_ignore_ascii_case(host_library))
                    || has_ext(entry, "asi")
            })
            .collect(),
    )
}

fn load_mod(path: &Path) -> bool {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    match load_library(path) {
        Ok(()) => {
            tracing::info!(mod_name = %name, path = %path.display(), "mod loaded");
            eprintln!("Mod {name} loaded ({}).", path.display());
            true
        }
        Err(code) => {
            tracing::warn!(mod_name = %name, path = %path.display(), error = code, "mod failed to load");
            eprintln!("Mod {name} did not load (Windows error {code}): running without it.");
            false
        }
    }
}

const EXTERNAL_ACHIEVEMENT_DLLS: &[&str] = &[
    "achievements.dll",
    "achievements-with-graphics.dll",
    "local_achievements.dll",
    "vicetrack.dll",
    "rage9_ach_notifier.dll",
    "meritline.dll",
];

fn is_external_achievement_dll(file_path: &Path) -> bool {
    file_path.file_name().is_some_and(|name| {
        EXTERNAL_ACHIEVEMENT_DLLS
            .iter()
            .any(|known| name.eq_ignore_ascii_case(known))
    })
}

fn detect_external_achievement_mod(chosen_plan: &ModPlan) -> Option<String> {
    for file_path in &chosen_plan.early {
        if is_external_achievement_dll(file_path) {
            return file_path
                .file_name()
                .map(|item| item.to_string_lossy().into_owned());
        }
    }
    for module in &chosen_plan.late.0 {
        match module {
            DeferredMod::Library(file_path) => {
                if is_external_achievement_dll(file_path) {
                    return file_path
                        .file_name()
                        .map(|item| item.to_string_lossy().into_owned());
                }
            }
            DeferredMod::PluginHost {
                dll: library,
                plugins,
            } => {
                for file_path in iter::once(library).chain(plugins.iter()) {
                    if is_external_achievement_dll(file_path) {
                        return file_path
                            .file_name()
                            .map(|item| item.to_string_lossy().into_owned());
                    }
                }
            }
        }
    }
    None
}

impl DeferredMods {
    pub(crate) fn contains_library(&self, name: &str) -> bool {
        self.0.iter().any(|module| {
            let file_path = match module {
                DeferredMod::Library(file_path)
                | DeferredMod::PluginHost { dll: file_path, .. } => file_path,
            };
            file_path
                .file_name()
                .is_some_and(|filename| filename.eq_ignore_ascii_case(name))
        })
    }

    fn load_with(self, mut load: impl FnMut(&Path) -> bool) {
        for module in self.0 {
            match module {
                DeferredMod::Library(file_path) => {
                    load(&file_path);
                }
                DeferredMod::PluginHost { dll, plugins } => {
                    let loaded = load(&dll);
                    for plugin in plugins {
                        if loaded {
                            tracing::info!(path = %plugin.display(), host = %dll.display(), "plugin left to delegated host");
                        } else {
                            load(&plugin);
                        }
                    }
                }
            }
        }
    }

    /// Load title patching mods after image writes, while preserving the optional host alias.
    pub(crate) fn load(self) {
        if !self.0.is_empty() {
            let _host = host_name::apply();
            self.load_with(load_mod);
        }
    }
}

fn plan_installed_mods() -> ModPlan {
    if env::var("VELO_NO_MODS").is_ok_and(|value| value.trim() == "1") {
        return ModPlan::default();
    }
    let mut folders: Vec<Vec<PathBuf>> = Vec::new();
    if let Ok(executable) = env::current_exe()
        && let Some(bin_folder) = executable.parent()
    {
        if let Some(root) = bin_folder.parent()
            && let Some(files) = read_dir_mods(root.join("mods"))
        {
            folders.push(files);
        }
        if let Some(files) = read_dir_mods(bin_folder.join("mods")) {
            folders.push(files);
        }
        if let Some(host_library) = configured_plugin_host() {
            let already_has_host = folders.iter().flatten().any(|item| {
                item.file_name()
                    .is_some_and(|value| value.eq_ignore_ascii_case(&host_library))
            });
            if !already_has_host
                && let Some(beside) = bin_plugin_host_files(bin_folder, &host_library)
            {
                folders.push(beside);
            }
        }
    }
    if let Some(local) = env::var_os("LOCALAPPDATA")
        && let Some(files) = read_dir_mods(PathBuf::from(local).join("velo").join("mods"))
    {
        folders.push(files);
    }
    plan_mods(folders)
}

/// Load early proxies and mods under the host alias. Return title patching mods
/// for the post-map phase, then restore the real host name.
pub(crate) fn load_early(host: Guard) -> DeferredMods {
    let skip_adjacent_winmm = load_mfg();
    load_winmm(host.shown_as(), skip_adjacent_winmm);
    let chosen_plan = plan_installed_mods();
    if let Some(mod_dll) = detect_external_achievement_mod(&chosen_plan) {
        tracing::info!(
            mod_dll = %mod_dll,
            "external achievement mod detected; built-in toasts and chime yield under toasts=auto while local tracking stays active"
        );
        achievements::set_external_mod_detected(Some(mod_dll));
    } else {
        achievements::set_external_mod_detected(None);
    }
    for path in &chosen_plan.skipped {
        tracing::info!(path = %path.display(), "skipping the plugin-host XInput forwarder; the native plugin loader starts it");
    }
    for file_path in &chosen_plan.early {
        load_mod(file_path);
    }
    drop(host);
    chosen_plan.late
}

/// Loads (or finds) `winmm.dll` and says which one it is: the proxy beside
/// `velo.exe`, loaded by its full path, or Windows' own. Skips loading if
/// an external MFG Unlocker already loaded.
#[cfg(windows)]
fn load_winmm(host_name: Option<&str>, skip_adjacent: bool) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleW, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    if mfg::external_loaded() {
        let name: Vec<u16> = "winmm.dll\0".encode_utf16().collect();
        // SAFETY: NUL-terminated name.
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if !module.is_null() {
            let mut path = [0u16; 520];
            // SAFETY: our own buffer and its length.
            let n = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
            let path = String::from_utf16_lossy(&path[..n as usize]);
            let host = host_name.map_or("real name".to_owned(), |this_host_name| {
                format!("shown as {this_host_name}")
            });
            tracing::info!(path = %path, host = %host, "winmm.dll already loaded by MFG Unlocker");
            println!(
                "mods           winmm.dll: {path} (MFG Unlocker, already loaded); program {host} while it loaded"
            );
        } else {
            tracing::debug!("mods: skipping load_winmm (external MFG Unlocker already active)");
        }
        return;
    }

    fn wide(os_text: &std::ffi::OsStr) -> Vec<u16> {
        os_text.encode_wide().chain(Some(0)).collect()
    }
    let beside = winmm_beside_exe().filter(|item| item.is_file());
    let name = wide("winmm.dll".as_ref());
    // SAFETY: NUL-terminated name.
    let mut module = unsafe { GetModuleHandleW(name.as_ptr()) };
    let already = !module.is_null();
    if module.is_null() {
        if skip_adjacent {
            // SAFETY: NUL-terminated name; System32 is the only directory searched.
            module = unsafe {
                LoadLibraryExW(
                    name.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
        } else {
            let target = beside
                .as_ref()
                .map_or(name.clone(), |this_beside| wide(this_beside.as_os_str()));
            module = load_library_wide(&target).unwrap_or(std::ptr::null_mut());
        }
    }
    if module.is_null() {
        tracing::warn!("winmm.dll did not load");
        eprintln!("mods: winmm.dll did not load.");
        return;
    }
    let mut path = [0u16; 520];
    // SAFETY: our own buffer and its length.
    let n = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
    let path = String::from_utf16_lossy(&path[..n as usize]);
    let mut system = [0u16; 260];
    // SAFETY: our own buffer and its length.
    let n = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) };
    let system = String::from_utf16_lossy(&system[..n as usize]).to_ascii_lowercase();
    let is_system = path.to_ascii_lowercase().starts_with(&system);
    if !is_system {
        let _ = WINMM_PROXY.set(PathBuf::from(&path));
    }
    if proxy_stands_down_builtin(is_system, mfg::external_loaded()) {
        mfg::set_winmm_proxy_loaded(true);
    }
    let kind = if is_system {
        "Windows' own"
    } else {
        "proxy beside velo"
    };
    let when = if already {
        "already loaded at startup"
    } else {
        "loaded now"
    };
    let host = host_name.map_or("real name".to_owned(), |this_host_name| {
        format!("shown as {this_host_name}")
    });
    tracing::info!(path = %path, kind, when, host = %host, "winmm.dll");
    println!("mods           winmm.dll: {path} ({kind}, {when}); program {host} while it loaded");
    if !is_system && !mfg_asked_with(true, mfg::mode()) {
        tracing::info!(
            "if this winmm.dll is MFG Unlocker, enable F10 -> Start -> MFG Unlocker (or VELO_MFG_UNLOCKER=1) and place Streamline DLLs in bin\\streamline\\; the built-in RTX 40 unlocker stays off beside it"
        );
    }
    if skip_adjacent && is_system {
        tracing::info!(
            "using system winmm.dll after declining the adjacent MFG Unlocker candidate"
        );
    } else if skip_adjacent {
        tracing::warn!(
            "a non-system winmm.dll was already loaded when the adjacent MFG Unlocker candidate was declined"
        );
    } else if is_system && beside.is_some() {
        tracing::warn!("a winmm.dll beside velo.exe exists, but Windows' own is the one loaded");
        println!(
            "mods           winmm.dll beside velo.exe NOT in use: Windows' own was loaded first"
        );
    }
}

#[cfg(not(windows))]
fn load_winmm(_host_name: Option<&str>, _skip_adjacent: bool) {}

#[cfg(test)]
mod mod_phase_tests {
    use super::*;

    fn folder(dir: &str, files: &[&str]) -> Vec<PathBuf> {
        files.iter().map(|name| Path::new(dir).join(name)).collect()
    }

    #[test]
    fn only_the_plugin_host_xinput_proxy_is_recognised() {
        let wide = |contents: &str| {
            contents
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        assert!(!is_plugin_host_xinput_proxy(
            &wide("other-proxy"),
            "PluginHost.dll",
            "PluginHostLoader.log"
        ));
        assert!(!is_plugin_host_xinput_proxy(
            &wide("PluginHost.dll"),
            "PluginHost.dll",
            "PluginHostLoader.log"
        ));
        assert!(!is_plugin_host_xinput_proxy(
            &wide("PluginHostLoader.log"),
            "PluginHost.dll",
            "PluginHostLoader.log"
        ));
        assert!(is_plugin_host_xinput_proxy(
            &wide("PluginHost.dll\0path\\PluginHostLoader.log\0"),
            "PluginHost.dll",
            "PluginHostLoader.log",
        ));
    }

    #[test]
    fn plugin_host_owns_neighboring_asi_after_the_title_is_ready() {
        let chosen_plan = plan_mods_with(
            [folder(
                "mods",
                &[
                    "SampleMenu.asi",
                    "pluginhost.DLL",
                    "SampleMod.asi",
                    "helper.dll",
                ],
            )],
            Some("pluginhost.dll"),
            |_| false,
        );
        assert!(chosen_plan.early.is_empty());
        let mut called = Vec::new();
        chosen_plan.late.load_with(|file_path| {
            called.push(file_path.to_owned());
            true
        });
        assert_eq!(called, folder("mods", &["helper.dll", "pluginhost.DLL"]));
    }

    #[test]
    fn standalone_mods_wait_for_the_title_and_only_proxies_load_early() {
        let chosen_plan = plan_mods([folder(
            "mods",
            &[
                "Trainer.asi",
                "dinput8.dll",
                "ModMee.dll",
                "XInput1_3.dll",
                "nvngx_dlss.dll",
                "winmm.dll.bak.asi",
            ],
        )]);
        assert_eq!(
            chosen_plan.early,
            folder("mods", &["XInput1_3.dll", "dinput8.dll", "nvngx_dlss.dll"])
        );
        let mut called = Vec::new();
        chosen_plan.late.load_with(|file_path| {
            called.push(file_path.to_owned());
            true
        });
        assert_eq!(
            called,
            folder("mods", &["ModMee.dll", "Trainer.asi", "winmm.dll.bak.asi"])
        );
    }

    #[test]
    fn standalone_spawn_spot_is_present_in_deferred_mods() {
        let chosen_plan = plan_mods([folder("mods", &["Spawn_Spot.DLL", "winmm.dll"])]);
        assert!(chosen_plan.late.contains_library("spawn_spot.dll"));
        assert!(!chosen_plan.late.contains_library("winmm.dll"));
    }

    fn late_paths(chosen_plan: ModPlan) -> Vec<PathBuf> {
        let mut called = Vec::new();
        chosen_plan.late.load_with(|file_path| {
            called.push(file_path.to_owned());
            true
        });
        called
    }

    #[test]
    fn only_exact_proxy_names_load_early_and_lookalike_plugins_wait_for_the_title() {
        let chosen_plan = plan_mods([folder(
            "mods",
            &[
                "XInputMapper.dll",
                "xinput1_4.dll",
                "XInput9_1_0.dll",
                "xinputplus.dll",
                "nvngx_dlss.dll",
                "nvngx_helper.dll",
                "dxgi.dll",
                "dxgi_wrapper.dll",
            ],
        )]);
        assert_eq!(
            chosen_plan.early,
            folder(
                "mods",
                &[
                    "XInput9_1_0.dll",
                    "dxgi.dll",
                    "nvngx_dlss.dll",
                    "xinput1_4.dll"
                ]
            )
        );
        assert!(chosen_plan.skipped.is_empty());
        assert_eq!(
            late_paths(chosen_plan),
            folder(
                "mods",
                &[
                    "XInputMapper.dll",
                    "dxgi_wrapper.dll",
                    "nvngx_helper.dll",
                    "xinputplus.dll"
                ]
            )
        );
        for name in XINPUT_PROXIES.iter().chain(&OTHER_PROXIES) {
            assert!(is_proxy_dll(name), "{name}");
            assert!(!is_proxy_dll(&name.replace(".dll", "x.dll")), "{name}");
        }
    }

    #[test]
    fn a_plugin_host_xinput_forwarder_in_mods_is_skipped_and_other_proxies_still_load_early() {
        let forwarder = Path::new("mods").join("xinput1_4.dll");
        let chosen_plan = plan_mods_with(
            [folder(
                "mods",
                &[
                    "xinput1_4.dll",
                    "dinput8.dll",
                    "PluginHost.dll",
                    "SampleMod.asi",
                ],
            )],
            Some("pluginhost.dll"),
            |file_path| file_path == forwarder,
        );
        assert_eq!(chosen_plan.skipped, vec![forwarder.clone()]);
        assert_eq!(chosen_plan.early, folder("mods", &["dinput8.dll"]));
        assert_eq!(late_paths(chosen_plan), folder("mods", &["PluginHost.dll"]));

        let dinput_lookalike = plan_mods_with(
            [folder("mods", &["dinput8.dll"])],
            Some("pluginhost.dll"),
            |_| true,
        );
        assert!(
            dinput_lookalike.skipped.is_empty(),
            "only an XInput name can be the forwarder"
        );
        assert_eq!(dinput_lookalike.early, folder("mods", &["dinput8.dll"]));
    }

    #[test]
    fn a_skipped_forwarder_leaves_its_name_free_for_a_real_proxy_in_a_later_folder() {
        let forwarder = Path::new("mods").join("xinput1_4.dll");
        let real = Path::new("bin").join("mods").join("XInput1_4.dll");
        let chosen_plan = plan_mods_with(
            [
                folder("mods", &["xinput1_4.dll", "PluginHost.dll"]),
                vec![real.clone()],
            ],
            Some("pluginhost.dll"),
            |file_path| file_path == forwarder,
        );
        assert_eq!(chosen_plan.skipped, vec![forwarder]);
        assert_eq!(chosen_plan.early, vec![real]);
        assert_eq!(late_paths(chosen_plan), folder("mods", &["PluginHost.dll"]));
    }

    #[test]
    fn the_forwarder_check_reads_the_dll_on_disk() {
        let folder = std::env::temp_dir().join(format!("velo-mods-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let wide = |contents: &str| {
            contents
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        let forwarder = folder.join("xinput1_3.dll");
        let plain = folder.join("xinput1_4.dll");
        std::fs::write(
            &forwarder,
            [wide("PluginHost.dll"), wide("PluginHostLoader.log")].concat(),
        )
        .unwrap();
        std::fs::write(&plain, wide("XInputGetState")).unwrap();
        let chosen_plan = plan_mods_with(
            [vec![forwarder.clone(), plain.clone()]],
            Some("PluginHost.dll"),
            |p| is_plugin_host_forwarder(p, Some("PluginHost.dll")),
        );
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(chosen_plan.skipped, vec![forwarder]);
        assert_eq!(chosen_plan.early, vec![plain]);
    }

    #[test]
    fn failed_plugin_host_falls_back_to_velo_for_its_plugins() {
        let chosen_plan = plan_mods_with(
            [folder(
                "mods",
                &["SampleMenu.asi", "PluginHost.dll", "SampleMod.ASI"],
            )],
            Some("pluginhost.dll"),
            |_| false,
        );
        assert!(chosen_plan.early.is_empty());
        let mut called = Vec::new();
        chosen_plan.late.load_with(|file_path| {
            called.push(file_path.to_owned());
            !file_path.ends_with("PluginHost.dll")
        });
        assert_eq!(
            called,
            folder(
                "mods",
                &["PluginHost.dll", "SampleMenu.asi", "SampleMod.ASI"]
            )
        );
    }

    #[test]
    fn earliest_folder_wins_and_its_plugin_host_only_owns_that_folders_plugins() {
        let chosen_plan = plan_mods_with(
            [
                folder(
                    "root",
                    &["PluginHost.dll", "SampleMod.asi", "script_loader.dll"],
                ),
                folder(
                    "bin",
                    &[
                        "pluginhost.DLL",
                        "SAMPLEMOD.ASI",
                        "script_loader.dll",
                        "Standalone.asi",
                    ],
                ),
            ],
            Some("pluginhost.dll"),
            |_| false,
        );
        assert!(chosen_plan.early.is_empty());
        let mut called = Vec::new();
        chosen_plan.late.load_with(|file_path| {
            called.push(file_path.to_owned());
            true
        });
        let mut expected = folder("root", &["PluginHost.dll", "script_loader.dll"]);
        expected.extend(folder("bin", &["Standalone.asi"]));
        assert_eq!(called, expected);
    }
}

#[cfg(test)]
mod fg_choice_tests {
    use super::*;
    use velo_hle::slfg::MissingFile;

    const LEFT: FgChoice = FgChoice {
        streamline: false,
        warn: None,
    };

    #[test]
    fn without_the_unlocker_nothing_is_picked_or_warned_of() {
        for backend_named in [false, true] {
            for streamline in [false, true] {
                for proxy in [false, true] {
                    assert_eq!(
                        fg_choice(false, backend_named, streamline, proxy),
                        LEFT,
                        "backend named {backend_named}, Streamline {streamline}, proxy {proxy}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_backend_the_user_named_is_never_replaced() {
        for streamline in [false, true] {
            assert_eq!(
                fg_choice(true, true, streamline, true),
                LEFT,
                "Streamline {streamline}"
            );
            assert_eq!(
                fg_choice(true, true, streamline, false),
                FgChoice {
                    streamline: false,
                    warn: Some(Missing::Proxy)
                },
                "Streamline {streamline}"
            );
        }
    }

    #[test]
    fn streamline_is_picked_with_the_unlocker_when_both_are_found() {
        assert_eq!(
            fg_choice(true, false, true, true),
            FgChoice {
                streamline: true,
                warn: None
            }
        );
    }

    #[test]
    fn what_is_missing_is_warned_of_and_the_backend_left() {
        assert_eq!(
            fg_choice(true, false, false, true),
            FgChoice {
                streamline: false,
                warn: Some(Missing::Streamline)
            }
        );
        assert_eq!(
            fg_choice(true, false, true, false),
            FgChoice {
                streamline: false,
                warn: Some(Missing::Proxy)
            }
        );
        assert_eq!(
            fg_choice(true, false, false, false),
            FgChoice {
                streamline: false,
                warn: Some(Missing::Both)
            }
        );
    }

    #[test]
    fn streamline_is_picked_in_one_combination_of_sixteen() {
        let mut picked = 0;
        for bit_pattern in 0..16u32 {
            let enabled = |bit: u32| bit_pattern & (1 << bit) != 0;
            let choice = fg_choice(enabled(0), enabled(1), enabled(2), enabled(3));
            // Never both a pick and a warning.
            assert!(
                !(choice.streamline && choice.warn.is_some()),
                "{bit_pattern:04b}"
            );
            picked += u32::from(choice.streamline);
        }
        assert_eq!(picked, 1);
    }

    fn missed(file: &'static str, searched: &[&str]) -> MissingFile {
        MissingFile {
            file,
            searched: searched.iter().map(PathBuf::from).collect(),
        }
    }

    #[test]
    fn the_warning_names_the_missing_streamline_file_and_its_folders() {
        let streamline = missed(
            "sl.interposer.dll",
            &[r"C:\velo\bin\streamline", r"C:\velo\bin\dlss"],
        );
        let contents = fg_warning(Missing::Streamline, Some(&streamline), &[]);
        assert!(
            contents.contains("Streamline's sl.interposer.dll was not found"),
            "{contents}"
        );
        assert!(
            contents.contains(r"C:\velo\bin\streamline, C:\velo\bin\dlss"),
            "{contents}"
        );
        assert!(contents.contains("VELO_STREAMLINE_DIR"), "{contents}");
        assert!(!contents.contains("winmm.dll"), "{contents}");
        assert_eq!(contents.lines().count(), 2, "{contents}");
    }

    #[test]
    fn the_warning_names_a_missing_plugin_in_the_folder_found() {
        let streamline = missed("sl.dlss_g.dll", &[r"D:\sl"]);
        let contents = fg_warning(Missing::Streamline, Some(&streamline), &[]);
        assert!(
            contents.contains(r"Streamline's sl.dlss_g.dll was not found (looked in: D:\sl)"),
            "{contents}"
        );
    }

    #[test]
    fn the_warning_names_the_missing_proxy_and_where_it_was_looked_for() {
        let proxy = [
            PathBuf::from(r"C:\velo\bin\mfg\winmm.dll"),
            PathBuf::from(r"C:\velo\mfg\winmm.dll"),
        ];
        let contents = fg_warning(Missing::Proxy, None, &proxy);
        assert!(
            contents.contains(r"looked for: C:\velo\bin\mfg\winmm.dll, C:\velo\mfg\winmm.dll"),
            "{contents}"
        );
        assert!(contents.contains("VELO_MFG_UNLOCKER_DLL"), "{contents}");
        assert!(!contents.contains("Streamline"), "{contents}");
        assert_eq!(contents.lines().count(), 2, "{contents}");
    }

    #[test]
    fn the_warning_of_both_says_each_and_what_to_do_on_indented_lines() {
        let streamline = missed("sl.interposer.dll", &[r"C:\velo\bin\streamline"]);
        let proxy = [PathBuf::from(r"C:\velo\bin\mfg\winmm.dll")];
        let contents = fg_warning(Missing::Both, Some(&streamline), &proxy);
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(lines.len(), 4, "{contents}");
        assert!(
            lines[0].contains("winmm.dll") && lines[2].contains("Streamline's sl.interposer.dll"),
            "{contents}"
        );
        assert!(
            !lines[0].starts_with(' ')
                && lines[1..]
                    .iter()
                    .all(|text_line| text_line.starts_with("  ")),
            "{contents}"
        );
    }

    #[test]
    fn auto_accepts_an_external_proxy_without_probing_dxgi() {
        use velo_hle::mfg::Mode;
        assert!(mfg_asked_with(true, Mode::Auto));
        assert!(mfg_asked_with(true, Mode::On));
        assert!(!mfg_asked_with(true, Mode::Off));
        assert!(!mfg_asked_with(false, Mode::Auto));
        assert!(mfg_asked_with(false, Mode::On));
        assert!(builtin_mfg_arch(true, false, || panic!("DXGI must wait for the proxy")).is_none());
        assert!(auto_external_mfg_allowed(None, None, None, true));
        assert!(auto_external_mfg_allowed(
            Some("streamline"),
            Some("dlss"),
            Some("2x"),
            true
        ));
        for backend in [
            "ngx", "dlss_ngx", " NATIVE ", "mvfg", "fsr", "xess", "off", "0", "false", "no",
        ] {
            assert!(
                !auto_external_mfg_allowed(Some(backend), None, None, true),
                "{backend}"
            );
        }
        for generator in ["fsr", "xess", "mvfg"] {
            assert!(
                !auto_external_mfg_allowed(None, Some(generator), Some("2x"), true),
                "{generator}"
            );
        }
        for multiplier in ["off", "0", "1x"] {
            assert!(
                !auto_external_mfg_allowed(None, None, Some(multiplier), true),
                "{multiplier}"
            );
        }
        assert!(!auto_external_mfg_allowed(None, None, None, false));
        // An explicit path opts in even when discovery finds no file.
        let explicit_library = true;
        assert!(mfg_asked_with(explicit_library, Mode::Auto));
        assert!(!mfg_asked_with(explicit_library, Mode::Off));
    }

    #[test]
    fn a_found_unlocker_yields_to_framewarp_unless_its_dll_is_named() {
        assert!(unlocker_yields_to_framewarp(true, false));
        assert!(!unlocker_yields_to_framewarp(true, true));
        assert!(!unlocker_yields_to_framewarp(false, false));
        assert!(!unlocker_yields_to_framewarp(false, true));
    }

    #[test]
    fn a_proxy_beside_velo_stands_the_builtin_down_unless_an_external_unlocker_loaded() {
        assert!(proxy_stands_down_builtin(false, false));
        assert!(!proxy_stands_down_builtin(false, true));
        assert!(!proxy_stands_down_builtin(true, false));
        assert!(!proxy_stands_down_builtin(true, true));
    }

    #[test]
    fn builtin_short_circuit_respects_explicit_dll_and_ampere_turing() {
        use velo_hle::mfg::Arch;
        assert!(should_use_builtin_unlocker(false, false, Arch::Ada));
        assert!(should_use_builtin_unlocker(false, false, Arch::Blackwell));
        assert!(!should_use_builtin_unlocker(
            false,
            false,
            Arch::AmpereTuring
        ));
        assert!(!should_use_builtin_unlocker(false, true, Arch::Ada));
        assert!(!should_use_builtin_unlocker(false, true, Arch::Blackwell));
        assert!(!should_use_builtin_unlocker(true, false, Arch::Ada));
    }

    #[test]
    fn bin_plugin_host_files_picks_only_host_and_asi_plugins() {
        let folder = std::env::temp_dir().join(format!("velo-bin-ph-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        for item in [
            "SDL3.dll",
            "PluginHost.dll",
            "SampleMod.asi",
            "._foo.dll",
            "._foo.asi",
            "velo.exe",
        ] {
            std::fs::write(folder.join(item), b"x").unwrap();
        }
        let mut actual = bin_plugin_host_files(&folder, "pluginhost.dll")
            .expect("should detect beside-exe plugin host");
        actual.sort();
        let names: Vec<String> = actual
            .iter()
            .map(|this_actual| {
                this_actual
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, vec!["PluginHost.dll", "SampleMod.asi"]);
        let mut folder_mods = read_dir_mods(folder.clone()).unwrap();
        folder_mods.sort();
        let names: Vec<_> = folder_mods
            .iter()
            .map(|folder_mod| folder_mod.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(names, ["PluginHost.dll", "SDL3.dll", "SampleMod.asi"]);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[cfg(windows)]
    #[test]
    fn invalid_dll_load_restores_thread_error_mode() {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            GetThreadErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX,
        };

        let folder = std::env::temp_dir().join(format!("velo-invalid-dll-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file_path = folder.join("invalid.dll");
        std::fs::write(&file_path, b"not a PE image").unwrap();

        let chosen_mode = unsafe { GetThreadErrorMode() };
        let during = without_load_dialogs(|| Ok(unsafe { GetThreadErrorMode() })).unwrap();
        assert_eq!(
            during,
            chosen_mode | SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX
        );
        assert!(load_library(&file_path).is_err());
        assert_eq!(unsafe { GetThreadErrorMode() }, chosen_mode);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn beside_exe_plugin_host_defers_host_and_delegates_adjacent_asi() {
        let chosen_plan = plan_mods_with(
            [
                vec![PathBuf::from(r"bin\mods\script_loader.dll")],
                vec![
                    PathBuf::from(r"bin\PluginHost.dll"),
                    PathBuf::from(r"bin\SampleMod.asi"),
                ],
            ],
            Some("pluginhost.dll"),
            |_| false,
        );
        assert!(
            chosen_plan.early.is_empty(),
            "beside-exe SampleMod.asi must not load early: {:?}",
            chosen_plan.early
        );
        let mut loaded = Vec::new();
        chosen_plan.late.load_with(|p| {
            loaded.push(p.to_path_buf());
            true
        });
        assert_eq!(
            loaded,
            vec![
                PathBuf::from(r"bin\mods\script_loader.dll"),
                PathBuf::from(r"bin\PluginHost.dll")
            ]
        );
    }

    #[test]
    fn mfg_candidates_falls_back_to_winmm_beside_exe() {
        if std::env::var_os("VELO_MFG_UNLOCKER_DLL").is_some_and(|value| !value.is_empty()) {
            return;
        }
        let cands = mfg_candidates();
        if let Ok(executable) = std::env::current_exe()
            && let Some(bin_folder) = executable.parent()
        {
            assert_eq!(cands.last(), Some(&bin_folder.join("winmm.dll")));
        }
    }

    #[test]
    fn detects_known_external_achievement_dlls_case_insensitively() {
        for library in [
            "Achievements.dll",
            "achievements-with-graphics.DLL",
            "LOCAL_ACHIEVEMENTS.dll",
            "ViceTrack.dll",
            "rage9_ach_notifier.dll",
            "Meritline.dll",
        ] {
            let chosen_plan = plan_mods_with(
                vec![vec![PathBuf::from(format!(r"mods\{library}"))]],
                None,
                |_| false,
            );
            assert_eq!(
                detect_external_achievement_mod(&chosen_plan).as_deref(),
                Some(library),
                "expected detection for {library}"
            );
        }

        let unrelated = plan_mods_with(
            vec![vec![
                PathBuf::from(r"mods\spawn_spot.dll"),
                PathBuf::from(r"mods\trainer.asi"),
            ]],
            None,
            |_| false,
        );
        assert_eq!(detect_external_achievement_mod(&unrelated), None);
    }
}
