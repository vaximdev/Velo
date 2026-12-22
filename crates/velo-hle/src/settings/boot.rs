use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::{Mutex, OnceLock};
use velo_gpu::mfg;
use velo_gpu::mfg::Arch;
use velo_gpu::monitor;
use velo_gpu::sysprobe;
use velo_gpu::sysprobe::DisplayFacts;

pub use velo_settings_core::lock::lock_path;
use velo_settings_core::lock::{
    LockMarker, LockProbe, classify_marker, format_marker, parse_marker,
};
use velo_settings_core::pipeline::{
    EffectivePipeline, FeatureStatus, FeatureTruth, PipelineIntent, RawHardwareProbe,
    normalize_caps, probe_install_dlls_with_overrides, resolve_pipeline, resolve_pipeline_intent,
};
pub use velo_settings_core::pipeline::{FgBackend, GpuVendor, NvidiaArch, SystemCaps};
use velo_settings_core::registry::{BlockKind, RAW_BLOCK_REGISTRY, RawBlockDef};
use velo_settings_core::toml::{
    MigrationReport, VeloDoc, VeloValue, migrate_in_place, parse_tolerant_bool,
};

use super::velo_config;

#[cfg(test)]
mod contract;

static LOCK: Mutex<Option<SettingsLock>> = Mutex::new(None);
static PIPELINE_VARS: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
static BOOT: OnceLock<Boot> = OnceLock::new();

#[derive(Clone, Debug, Default)]
struct Boot {
    intent: PipelineIntent,
    effective: Option<EffectivePipeline>,
    caps: SystemCaps,
    overridden: BTreeSet<String>,
    raw: Vec<RawStamp>,
}

/// A saved `[raw_block]` value bound for the game's settings block at every apply.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawStamp {
    pub key: &'static str,
    pub at: usize,
    pub kind: BlockKind,
    pub value: f64,
}

/// The `[raw_block]` entries of `doc` that name a known field with an accepted value.
pub fn raw_stamps(document: &VeloDoc) -> Vec<RawStamp> {
    RAW_BLOCK_REGISTRY
        .iter()
        .filter_map(|raw_block_registry| {
            raw_stamp(
                raw_block_registry,
                &document
                    .get("raw_block", raw_block_registry.key)?
                    .scalar_text()?,
            )
        })
        .collect()
}

fn raw_stamp(raw_block_definition: &'static RawBlockDef, contents: &str) -> Option<RawStamp> {
    let value = if raw_block_definition.kind == BlockKind::Bool {
        f64::from(u8::from(parse_tolerant_bool(contents)?))
    } else {
        let number = contents.trim().parse::<f64>().ok();
        let choice = raw_block_definition.choices.iter().find(|choice| {
            choice.text.eq_ignore_ascii_case(contents.trim())
                || number
                    .is_some_and(|this_number| choice.text.parse::<f64>().ok() == Some(this_number))
        })?;
        choice.value
    };
    Some(RawStamp {
        key: raw_block_definition.key,
        at: raw_block_definition.offset,
        kind: raw_block_definition.kind,
        value,
    })
}

/// Who writes the settings file this session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    Owned,
    HeldBy(u32),
}

#[derive(Debug)]
struct SettingsLock {
    path: PathBuf,
    _file: File,
}

impl Drop for SettingsLock {
    fn drop(&mut self) {
        if cfg!(not(windows)) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Releases this session's settings claim when dropped, so startup errors and panics never
/// leave the launcher looking at a held lock.
#[derive(Debug, Default)]
pub struct ReleaseOnDrop;

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        release_lock();
    }
}

const START_TOLERANCE_SECS: u64 = 120;

/// Claims `velo_path` for this session, or reports the live velo process that already owns it
/// and makes the file read-only here.
pub fn acquire_lock(velo_path: &Path) -> io::Result<Claim> {
    acquire_with(velo_path, &own_marker(), is_live_velo_pid)
}

fn acquire_with(
    velo_path: &Path,
    lock_marker: &LockMarker,
    alive: impl Fn(u32, u64) -> bool,
) -> io::Result<Claim> {
    match claim_with(&lock_path(velo_path), lock_marker, alive)? {
        Ok(lock) => {
            *LOCK.lock().unwrap_or_else(|error| error.into_inner()) = Some(lock);
            Ok(Claim::Owned)
        }
        Err(pid) => {
            velo_config::refuse_writes(velo_path);
            Ok(Claim::HeldBy(pid))
        }
    }
}

fn claim_with(
    file_path: &Path,
    lock_marker: &LockMarker,
    alive: impl Fn(u32, u64) -> bool,
) -> io::Result<Result<SettingsLock, u32>> {
    if let Ok(contents) = fs::read_to_string(file_path)
        && let LockProbe::Held(holder) = classify_marker(&contents, |pid, started| {
            pid != lock_marker.pid && alive(pid, started)
        })
    {
        return Ok(Err(holder.pid));
    }
    if let Some(parent) = file_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let mut file = match open_exclusive(file_path) {
        Ok(file) => file,
        Err(error) if is_sharing_violation(&error) => {
            let holder = fs::read_to_string(file_path)
                .ok()
                .and_then(|contents| parse_marker(&contents))
                .map_or(0, |value| value.pid);
            return Ok(Err(holder));
        }
        Err(error) => return Err(error),
    };
    file.set_len(0)?;
    file.write_all(format_marker(lock_marker).as_bytes())?;
    file.sync_all()?;
    Ok(Ok(SettingsLock {
        path: file_path.to_path_buf(),
        _file: file,
    }))
}

/// Drops this session's claim; the marker is removed with it.
pub fn release_lock() {
    drop(
        LOCK.lock()
            .unwrap_or_else(|error| error.into_inner())
            .take(),
    );
}

fn own_marker() -> LockMarker {
    LockMarker {
        pid: process::id(),
        started_unix: own_start_unix(),
        image_hint: env::current_exe()
            .map(|executable| executable.display().to_string())
            .unwrap_or_default(),
    }
}

fn is_live_velo_pid(pid: u32, started_unix: u64) -> bool {
    is_live_pid_of(pid, started_unix, is_velo_image)
}

fn is_live_pid_of(pid: u32, started_unix: u64, image_fits: impl Fn(&str) -> bool) -> bool {
    process_facts(pid).is_some_and(|(picture, started)| {
        image_fits(&picture) && started.abs_diff(started_unix) <= START_TOLERANCE_SECS
    })
}

fn is_velo_image(picture: &str) -> bool {
    let name = picture
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    name.starts_with("velo") && name.ends_with(".exe") && name != "velo-launcher.exe"
}

#[cfg(windows)]
fn open_exclusive(file_path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_READ,
    };
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(file_path)
}

#[cfg(not(windows))]
fn open_exclusive(file_path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(file_path)
}

fn is_sharing_violation(error: &io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    cfg!(windows) && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
}

#[cfg(windows)]
fn own_start_unix() -> u64 {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe { handle_facts(GetCurrentProcess()) }.map_or(0, |(_, started)| started)
}

#[cfg(not(windows))]
fn own_start_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[cfg(windows)]
fn process_facts(pid: u32) -> Option<(String, u64)> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let raw_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if raw_handle.is_null() {
            return None;
        }
        let known_facts = handle_facts(raw_handle);
        CloseHandle(raw_handle);
        known_facts
    }
}

#[cfg(not(windows))]
fn process_facts(_pid: u32) -> Option<(String, u64)> {
    None
}

#[cfg(windows)]
unsafe fn handle_facts(
    raw_handle: windows_sys::Win32::Foundation::HANDLE,
) -> Option<(String, u64)> {
    use windows_sys::Win32::Foundation::{FILETIME, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, PROCESS_NAME_WIN32, QueryFullProcessImageNameW,
    };
    unsafe {
        let mut code = 0u32;
        if GetExitCodeProcess(raw_handle, &mut code) == 0 || code != STILL_ACTIVE as u32 {
            return None;
        }
        let mut name = [0u16; 1024];
        let mut length = name.len() as u32;
        if QueryFullProcessImageNameW(
            raw_handle,
            PROCESS_NAME_WIN32,
            name.as_mut_ptr(),
            &mut length,
        ) == 0
        {
            return None;
        }
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        if GetProcessTimes(
            raw_handle,
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        ) == 0
        {
            return None;
        }
        let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        Some((
            String::from_utf16_lossy(&name[..length as usize]),
            (ticks / 10_000_000).saturating_sub(11_644_473_600),
        ))
    }
}

/// The backup written before the first migration of `velo_path`: `<file name>.bak`.
pub fn backup_path(velo_path: &Path) -> PathBuf {
    let mut name = velo_path
        .file_name()
        .map(|item| item.to_os_string())
        .unwrap_or_default();
    name.push(".bak");
    velo_path.with_file_name(name)
}

/// Rewrites `velo_path` in the canonical layout when migration changes anything, after copying
/// the original text to the backup path unless an earlier migration already left one.
pub fn migrate_file(velo_path: &Path) -> io::Result<Option<MigrationReport>> {
    let contents = match fs::read_to_string(velo_path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let earlier = VeloDoc::parse(&contents);
    let mut later = earlier.clone();
    let summary = migrate_in_place(&mut later);
    if later == earlier {
        return Ok(None);
    }
    let backup = backup_path(velo_path);
    if !backup.try_exists()? {
        velo_config::write_atomic_bytes(&backup, contents.as_bytes())?;
    }
    velo_config::update_atomic(velo_path, |_| {})?;
    Ok(Some(summary))
}

/// What the GPU, Windows and the files beside `velo.exe` allow, read through a standalone DXGI
/// factory so no D3D12 device exists yet. Anything that cannot be read counts as available, so a
/// failed probe never blocks a setting.
pub fn probe_caps(executable_folder: &Path) -> SystemCaps {
    let display = sysprobe::display_facts();
    let streamline_override = env::var_os("VELO_STREAMLINE_DIR")
        .filter(|item| !item.is_empty())
        .map(PathBuf::from);
    let dlss_override = env::var_os("VELO_DLSS_PATH")
        .filter(|item| !item.is_empty())
        .map(PathBuf::from);
    let nr_override = nr_override_dir();
    hardware_probe_caps(
        executable_folder,
        display,
        nvidia_arch,
        velo_gpu::hags_scheduling_requested(),
        streamline_override.as_deref(),
        dlss_override.as_deref(),
        nr_override.as_deref(),
        monitor::chosen_refresh_hz(),
    )
}

fn gen_to_arch(generation: velo_gpu::sysprobe::NvidiaGen) -> NvidiaArch {
    use velo_gpu::sysprobe::NvidiaGen;
    match generation {
        NvidiaGen::Blackwell => NvidiaArch::Blackwell50,
        NvidiaGen::Ada => NvidiaArch::Ada40,
        NvidiaGen::Ampere => NvidiaArch::Ampere30,
        NvidiaGen::Turing => NvidiaArch::Turing20,
        NvidiaGen::Older => NvidiaArch::Older,
    }
}

#[allow(clippy::too_many_arguments)]
fn hardware_probe_caps(
    executable_folder: &Path,
    display: Option<DisplayFacts>,
    fallback_arch: impl FnOnce() -> NvidiaArch,
    hags: bool,
    streamline_override: Option<&Path>,
    dlss_override: Option<&Path>,
    nr_override: Option<&Path>,
    refresh_hz: Option<u32>,
) -> SystemCaps {
    let (vendor_id, nvidia_arch, vram_mib) = match display {
        Some(this_display) => {
            let arch = (this_display.vendor_id == 0x10DE).then(|| {
                this_display
                    .nvidia_gen
                    .map(gen_to_arch)
                    .unwrap_or_else(fallback_arch)
            });
            (
                Some(this_display.vendor_id),
                arch,
                mib(this_display.dedicated_vram),
            )
        }
        None => (None, None, 0),
    };
    normalize_caps(&RawHardwareProbe {
        vendor_id,
        nvidia_arch,
        vram_mib,
        hags_registry_value: Some(hags),
        is_windows_11_or_newer: false,
        dlls: probe_install_dlls_with_overrides(
            executable_folder,
            streamline_override,
            dlss_override,
            nr_override,
        ),
        hdr_capable: display.and_then(|this_display| this_display.hdr_capable),
        vrr_capable: display.and_then(|this_display| this_display.vrr_capable),
        refresh_hz,
    })
}

const NR_DLL: &str = "nvngx_dlssnr.dll";

/// The DLSS 5 NR folder named by `VELO_DLSS_NR_PATH` or `VELO_DLSS_NR_DIR`, which the runtime
/// searches before the bundled builds.
pub fn nr_override_dir() -> Option<PathBuf> {
    ["VELO_DLSS_NR_PATH", "VELO_DLSS_NR_DIR"]
        .into_iter()
        .filter_map(env::var_os)
        .find(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn mib(raw_bytes: u64) -> u32 {
    u32::try_from(raw_bytes / (1024 * 1024)).unwrap_or(u32::MAX)
}

fn nvidia_arch() -> NvidiaArch {
    match mfg::arch() {
        Arch::Blackwell => NvidiaArch::Blackwell50,
        Arch::Ada => NvidiaArch::Ada40,
        Arch::AmpereTuring => NvidiaArch::Ampere30,
        Arch::Other => NvidiaArch::Older,
    }
}

/// The `bin/dlssnr` folder holding the model of `build` (`fp8` or `fp16`).
pub fn nr_model_dir(executable_folder: &Path, build: &str) -> Option<PathBuf> {
    let root = executable_folder.join("dlssnr");
    let folders: &[&str] = if build == "fp16" {
        &["fp16", "standard"]
    } else {
        &[build]
    };
    folders
        .iter()
        .map(|folder| root.join(folder))
        .find(|dir| dir.join(NR_DLL).is_file())
}

/// Environment the startup applies so the runtime starts with what the pipeline resolved: the
/// frame generation backend and multiplier, the XeSS multiplier, the latency mode Reflex runs in
/// and the DLSS 5 NR build and folder. An `nr_override` folder keeps the runtime's own search.
pub fn pipeline_env(
    effective: &EffectivePipeline,
    executable_folder: &Path,
    nr_override: Option<&Path>,
) -> Vec<(&'static str, String)> {
    let mut environment = Vec::new();
    let modified = |truth: &FeatureTruth| {
        matches!(
            truth.status,
            FeatureStatus::Blocked { .. } | FeatureStatus::Adjusted { .. }
        )
    };
    if modified(&effective.upscaler) {
        environment.push(("VELO_UPSCALER", effective.upscaler.effective.clone()));
    }
    let generating = effective.fg_multiplier.factor() > 1;
    let generator = match effective.fg_backend {
        FgBackend::DlssStreamline => Some(("dlss", Some("streamline"))),
        FgBackend::DlssNgx => Some(("dlss", Some("ngx"))),
        FgBackend::Fsr => Some(("fsr", None)),
        FgBackend::Xess => Some(("xess", None)),
        FgBackend::Mvfg => Some(("mvfg", Some("mvfg"))),
        FgBackend::Auto | FgBackend::Off => None,
    };
    if let Some((generator, backend)) = generator.filter(|_| generating) {
        environment.push(("VELO_FRAME_GENERATOR", generator.to_owned()));
        if let Some(backend) = backend {
            environment.push(("VELO_FG_BACKEND", backend.to_owned()));
        }
    }
    environment.push((
        "VELO_FRAME_GENERATION",
        effective.fg_multiplier.as_str().to_owned(),
    ));
    let xess = if generating && effective.fg_backend == FgBackend::Xess {
        effective.fg_multiplier.factor().min(4)
    } else {
        0
    };
    environment.push(("VELO_XESS_FG", xess.to_string()));
    if modified(&effective.mfg_unlocker)
        || (effective.mfg_unlocker.effective == "on"
            && effective.mfg_unlocker.status == FeatureStatus::Active)
    {
        environment.push((
            "VELO_MFG_UNLOCKER",
            if effective.mfg_unlocker.effective == "on" {
                "1"
            } else {
                "0"
            }
            .to_owned(),
        ));
    }
    let reflex = match effective.latency.effective.as_str() {
        "reflex" | "frame_warp" => "on",
        "reflex_boost" => "boost",
        _ => "off",
    };
    environment.push(("VELO_REFLEX", reflex.to_owned()));
    if modified(&effective.frame_warp) && effective.frame_warp.effective == "off" {
        environment.push(("VELO_FRAME_WARP", "off".to_owned()));
    }
    let nr = &effective.dlss5_nr;
    if matches!(nr.status, FeatureStatus::Blocked { .. }) {
        environment.push(("VELO_DLSS_NR", "0".to_owned()));
    } else if nr.effective != "off" && !matches!(nr.status, FeatureStatus::OverriddenByEnv { .. }) {
        environment.push(("VELO_DLSS_NR_BUILD", nr.effective.clone()));
        if nr_override.is_none()
            && let Some(folder) = nr_model_dir(executable_folder, &nr.effective)
        {
            environment.push(("VELO_DLSS_NR_DIR", folder.display().to_string()));
        }
    }
    environment
}

/// Returns the Beer RR startup variables only when DLSS Ray Reconstruction resolved on.
pub fn beer_rr_env(
    doc: &VeloDoc,
    effective: &EffectivePipeline,
) -> impl Iterator<Item = (&'static str, String)> {
    let enabled = matches!(doc.get("graphics", "rr_raw"), Some(VeloValue::Bool(true)))
        && effective.upscaler.effective == "dlss"
        && effective.ray_reconstruction.effective == "on";
    enabled
        .then_some([("VELO_RR_RAW", "1"), ("VELO_RR_RAW_TITLE", "beer")])
        .into_iter()
        .flatten()
        .map(|(lookup_key, value)| (lookup_key, value.to_owned()))
}

/// Resolves the startup pipeline for `doc`. The values of the `overridden` environment variable
/// and `[overrides]` names are read from the environment and replace the saved choices, so the
/// runtime starts with what they ask for.
pub fn resolve(
    document: &VeloDoc,
    capabilities: SystemCaps,
    overridden: BTreeSet<String>,
) -> (PipelineIntent, EffectivePipeline) {
    let environment: Vec<(String, String)> = overridden
        .iter()
        .filter_map(|name| env::var(name).ok().map(|value| (name.clone(), value)))
        .collect();
    let mut intent = pipeline_intent(document, &environment);
    intent.overridden_keys.extend(overridden.iter().cloned());
    let effective = resolve_pipeline(&intent, &capabilities);
    let _ = BOOT.set(Boot {
        intent: intent.clone(),
        effective: Some(effective.clone()),
        caps: capabilities,
        overridden,
        raw: raw_stamps(document),
    });
    (intent, effective)
}

fn env_value(environment: &[(String, String)], name: &str) -> Option<String> {
    environment
        .iter()
        .find(|(lookup_key, _)| lookup_key.trim().eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
}

fn pipeline_intent(document: &VeloDoc, environment: &[(String, String)]) -> PipelineIntent {
    resolve_pipeline_intent(document, |name| env_value(environment, name))
}

/// Records that the startup set `var` to what the pipeline resolved.
pub fn note_pipeline_var(variable: &'static str) {
    PIPELINE_VARS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(variable);
}

/// The value the startup set for `var` from the resolved pipeline, which outranks the saved choice
/// for this run.
pub fn pipeline_value(variable: &str) -> Option<String> {
    let noted = PIPELINE_VARS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .contains(variable);
    noted.then(|| env::var(variable).ok()).flatten()
}

/// What the startup pipeline resolved this session, once the boot pipeline ran.
pub fn boot_effective() -> Option<EffectivePipeline> {
    BOOT.get().and_then(|boot| boot.effective.clone())
}

/// Capabilities probed at startup; a session without a startup probe allows everything.
pub fn boot_caps() -> SystemCaps {
    BOOT.get().map_or_else(fail_open_caps, |boot| boot.caps)
}

/// The startup intent and machine probe this session resolved, once the boot pipeline ran.
pub fn boot_pipeline() -> Option<(PipelineIntent, SystemCaps)> {
    BOOT.get().map(|boot| (boot.intent.clone(), boot.caps))
}

/// The saved raw engine values this session stamps into the settings block.
pub fn boot_raw_stamps() -> &'static [RawStamp] {
    BOOT.get().map_or(&[], |boot| boot.raw.as_slice())
}

/// Environment variable and `[overrides]` names that own pipeline settings this session.
pub fn boot_overrides() -> BTreeSet<String> {
    BOOT.get()
        .map(|boot| boot.overridden.clone())
        .unwrap_or_default()
}

fn fail_open_caps() -> SystemCaps {
    SystemCaps {
        gpu_vendor: GpuVendor::Nvidia,
        nvidia_arch: NvidiaArch::Blackwell50,
        vram_mib: 0,
        hags_enabled: true,
        has_streamline_dll: true,
        has_dlssg_dll: true,
        has_mfg_unlocker_dll: true,
        has_xess_fg_dll: true,
        has_dlss5_fp8: true,
        has_dlss5_fp16: true,
        hdr_capable: true,
        vrr_capable: true,
        refresh_hz: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs;
    use std::process;

    fn temp_dir(name: &str) -> PathBuf {
        let folder = env::temp_dir().join(format!("velo-boot-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("temp dir");
        folder
    }

    fn marker_of(file_path: &Path) -> Option<LockMarker> {
        parse_marker(&fs::read_to_string(file_path).ok()?)
    }

    fn other(pid: u32) -> LockMarker {
        LockMarker {
            pid,
            started_unix: 1,
            image_hint: "other".to_owned(),
        }
    }

    #[test]
    fn a_live_process_counts_only_with_a_velo_image_and_its_own_start_time() {
        let me = own_marker();
        let any_image = |_: &str| true;
        assert!(is_live_pid_of(me.pid, me.started_unix, any_image), "{me:?}");
        assert!(
            !is_live_pid_of(
                me.pid,
                me.started_unix + 10 * START_TOLERANCE_SECS,
                any_image
            ),
            "{me:?}"
        );
        assert!(
            !is_live_pid_of(me.pid, me.started_unix, |_| false),
            "{me:?}"
        );
        assert!(is_velo_image("velo.exe"));
        assert!(is_velo_image("velo-znver5.exe"));
        assert!(is_velo_image(r"C:\Velo\bin\velo-znver5.exe"));
        assert!(!is_velo_image("velo-launcher.exe"));
        assert!(!is_velo_image(r"C:\Velo\velo-launcher.exe"));
        assert!(!is_velo_image(r"C:\Windows\notepad.exe"));
    }

    #[test]
    fn a_live_velo_owner_keeps_the_file_and_this_session_cannot_write_it() {
        let folder = temp_dir("live");
        let lmb = folder.join("velo.toml");
        fs::write(&lmb, "[graphics]\nvignette = true\n").expect("seed lmb");
        let holder = own_marker();
        fs::write(lock_path(&lmb), format_marker(&holder)).expect("seed lock");
        let alive = |pid, started| is_live_pid_of(pid, started, |_| true);
        assert_eq!(
            acquire_with(&lmb, &other(holder.pid + 1), alive).expect("claim"),
            Claim::HeldBy(holder.pid)
        );
        assert_eq!(marker_of(&lock_path(&lmb)), Some(holder));
        let rejected = velo_config::update_atomic(&lmb, |document| {
            document.set("graphics", "vignette", velo_config::VeloValue::Bool(false))
        });
        assert_eq!(
            rejected.map_err(|error| error.kind()),
            Err(io::ErrorKind::PermissionDenied)
        );
        assert_eq!(
            fs::read_to_string(&lmb).expect("lmb"),
            "[graphics]\nvignette = true\n"
        );
    }

    #[test]
    fn a_marker_whose_pid_was_reused_or_died_is_taken_over() {
        let folder = temp_dir("stale");
        let file_path = lock_path(&folder.join("velo.toml"));
        let reused = LockMarker {
            started_unix: own_marker().started_unix + 10 * START_TOLERANCE_SECS,
            ..own_marker()
        };
        fs::write(&file_path, format_marker(&reused)).expect("seed lock");
        let me = other(7);
        let lock = claim_with(&file_path, &me, |pid, started| {
            is_live_pid_of(pid, started, |_| true)
        })
        .expect("claim")
        .expect("stale marker is replaced");
        assert_eq!(marker_of(&file_path), Some(me));
        drop(lock);
        assert!(!file_path.exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_second_claimer_meets_the_open_claim_even_when_the_marker_looks_dead() {
        let folder = temp_dir("exclusive");
        let file_path = lock_path(&folder.join("velo.toml"));
        let first = other(11);
        let lock = claim_with(&file_path, &first, |_, _| false)
            .expect("first")
            .expect("free");
        assert_eq!(
            claim_with(&file_path, &other(12), |_, _| false)
                .expect("second")
                .map(|_| ()),
            Err(11)
        );
        assert_eq!(marker_of(&file_path), Some(first));
        drop(lock);
        assert!(!file_path.exists());
        assert!(
            claim_with(&file_path, &other(12), |_, _| false)
                .expect("third")
                .is_ok()
        );
    }

    #[test]
    fn migration_backs_up_the_original_once_and_rewrites_canonical_keys() {
        let folder = temp_dir("migrate");
        let lmb = folder.join("velo.toml");
        let legacy = "[graphics]\nupscaler = \"dlss-rr\"\nframe_generator = \"dlss\"\nstreamline = \"on\"\nframe_generation = \"3x\"\nreflex = \"boost\"\n";
        fs::write(&lmb, legacy).expect("seed");
        let summary = migrate_file(&lmb).expect("migrate").expect("changed");
        assert!(!summary.moved_keys.is_empty());
        assert_eq!(fs::read_to_string(backup_path(&lmb)).expect("bak"), legacy);
        let document = VeloDoc::parse(&fs::read_to_string(&lmb).expect("migrated"));
        let get = |lookup_key: &str| {
            document
                .get("graphics", lookup_key)
                .and_then(|value| value.scalar_text())
        };
        assert_eq!(get("upscaler").as_deref(), Some("dlss"));
        assert_eq!(get("ray_reconstruction").as_deref(), Some("true"));
        assert_eq!(get("fg_backend").as_deref(), Some("dlss_streamline"));
        assert_eq!(get("fg_multiplier").as_deref(), Some("3x"));
        assert_eq!(get("latency_mode").as_deref(), Some("reflex_boost"));
        for legacy_key in [
            "frame_generator",
            "streamline",
            "frame_generation",
            "reflex",
        ] {
            assert_eq!(get(legacy_key), None, "{legacy_key}");
        }
        fs::write(&lmb, "[graphics]\nreflex = \"on\"\n").expect("second legacy");
        assert!(migrate_file(&lmb).expect("second").is_some());
        assert_eq!(fs::read_to_string(backup_path(&lmb)).expect("bak"), legacy);
    }

    #[test]
    fn blocked_and_adjusted_features_reach_the_runtime_and_the_model_folder_is_found() {
        let folder = temp_dir("feed");
        fs::create_dir_all(folder.join("dlssnr").join("fp16")).expect("nr dir");
        fs::write(
            folder.join("dlssnr").join("fp16").join("nvngx_dlssnr.dll"),
            b"",
        )
        .expect("nr dll");
        let document = VeloDoc::parse(
            "[graphics]\nupscaler = \"dlss\"\nfg_backend = \"dlss_ngx\"\nfg_multiplier = \"4x\"\nlatency_mode = \"off\"\ndlss_nr = true\n",
        );
        let capabilities = SystemCaps {
            nvidia_arch: NvidiaArch::Ada40,
            has_dlss5_fp16: true,
            ..fail_open_caps()
        };
        let intent = PipelineIntent::from_velo(&document);
        let effective = resolve_pipeline(&intent, &capabilities);
        let environment = pipeline_env(&effective, &folder, None);
        let value = |variable: &str| {
            environment
                .iter()
                .find(|(name, _)| *name == variable)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(value("VELO_FRAME_GENERATOR"), Some("dlss"));
        assert_eq!(value("VELO_FG_BACKEND"), Some("ngx"));
        assert_eq!(value("VELO_FRAME_GENERATION"), Some("2x"));
        assert_eq!(value("VELO_XESS_FG"), Some("0"));
        assert_eq!(value("VELO_REFLEX"), Some("on"));
        assert_eq!(value("VELO_DLSS_NR_BUILD"), Some("fp16"));
        let model = folder.join("dlssnr").join("fp16").display().to_string();
        assert_eq!(value("VELO_DLSS_NR_DIR"), Some(model.as_str()));
        assert_eq!(value("VELO_UPSCALER"), None);
        let named = pipeline_env(&effective, &folder, Some(Path::new("elsewhere")));
        assert!(
            named.iter().all(|(name, _)| *name != "VELO_DLSS_NR_DIR"),
            "{named:?}"
        );
        assert!(
            named.contains(&("VELO_DLSS_NR_BUILD", "fp16".to_owned())),
            "{named:?}"
        );
    }

    fn env_of(effective: &EffectivePipeline) -> Vec<(&'static str, String)> {
        pipeline_env(effective, Path::new("."), None)
    }

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn beer_rr_presets_arm_only_with_resolved_dlss_rr() {
        use super::super::velo_config::{StartupEnv, VeloDocument, build_startup_plan};
        use velo_settings_core::presets::{BUILTIN_PRESETS, apply_preset};

        let rtx = SystemCaps {
            nvidia_arch: NvidiaArch::Blackwell50,
            ..fail_open_caps()
        };
        for preset in BUILTIN_PRESETS
            .iter()
            .filter(|p| matches!(p.name.as_str(), "ps5_pro" | "high_end_pc"))
        {
            let mut document = VeloDoc::new();
            apply_preset(&mut document, preset);
            let lmb = VeloDocument::from_file_text(&document.to_toml());
            let chosen_plan = build_startup_plan(&lmb, false).resolve(|_| false);
            assert!(chosen_plan.contains(&StartupEnv::Menu("VELO_RT_ULTRA", "crisp".to_owned())));
            assert!(chosen_plan.contains(&StartupEnv::Menu("VELO_RR_RT_BLEND", "off".to_owned())));

            let effective = resolve_pipeline(&PipelineIntent::from_velo(&document), &rtx);
            assert_eq!(
                beer_rr_env(&document, &effective).collect::<Vec<_>>(),
                [
                    ("VELO_RR_RAW", "1".to_owned()),
                    ("VELO_RR_RAW_TITLE", "beer".to_owned())
                ],
                "{}",
                preset.name,
            );

            for (vendor, arch) in [
                (GpuVendor::Amd, NvidiaArch::None),
                (GpuVendor::Intel, NvidiaArch::None),
                (GpuVendor::Nvidia, NvidiaArch::Older),
            ] {
                let capabilities = SystemCaps {
                    gpu_vendor: vendor,
                    nvidia_arch: arch,
                    ..rtx
                };
                let effective =
                    resolve_pipeline(&PipelineIntent::from_velo(&document), &capabilities);
                assert_eq!(
                    beer_rr_env(&document, &effective).count(),
                    0,
                    "{vendor:?} {arch:?}"
                );
            }
        }

        for contents in [
            "[graphics]\nrr_raw = false\nupscaler = 'dlss'\nray_reconstruction = true\n",
            "[graphics]\nrr_raw = true\nupscaler = 'fsr'\nray_reconstruction = true\n",
            "[graphics]\nrr_raw = true\nupscaler = 'dlss'\nray_reconstruction = false\n",
        ] {
            let document = VeloDoc::parse(contents);
            let effective = resolve_pipeline(&PipelineIntent::from_velo(&document), &rtx);
            assert_eq!(beer_rr_env(&document, &effective).count(), 0, "{contents}");
        }
    }

    #[test]
    fn ampere_2x_arms_the_external_unlocker() {
        let document = VeloDoc::parse("[graphics]\nfg_backend = 'auto'\nfg_multiplier = '2x'\n");
        let capabilities = SystemCaps {
            nvidia_arch: NvidiaArch::Ampere30,
            has_mfg_unlocker_dll: true,
            ..fail_open_caps()
        };
        let effective = resolve_pipeline(&PipelineIntent::from_velo(&document), &capabilities);
        let environment = env_of(&effective);
        assert_eq!(effective.fg_backend, FgBackend::DlssStreamline);
        assert!(environment.contains(&("VELO_FRAME_GENERATION", "2x".to_owned())));
        assert!(environment.contains(&("VELO_MFG_UNLOCKER", "1".to_owned())));
    }

    #[test]
    fn every_resolved_backend_and_multiplier_reaches_the_runtime_variables() {
        let capabilities = SystemCaps {
            nvidia_arch: NvidiaArch::Blackwell50,
            ..fail_open_caps()
        };
        let intel = SystemCaps {
            gpu_vendor: GpuVendor::Intel,
            nvidia_arch: NvidiaArch::None,
            ..fail_open_caps()
        };
        for (contents, capabilities, expected) in [
            (
                "fg_backend = \"dlss_streamline\"\nfg_multiplier = \"4x\"",
                capabilities,
                [
                    Some("dlss"),
                    Some("streamline"),
                    Some("4x"),
                    Some("0"),
                    Some("on"),
                ],
            ),
            (
                "fg_backend = \"dlss_ngx\"\nfg_multiplier = \"2x\"",
                capabilities,
                [Some("dlss"), Some("ngx"), Some("2x"), Some("0"), Some("on")],
            ),
            (
                "fg_backend = \"skodar\"\nfg_multiplier = \"3x\"",
                capabilities,
                [
                    Some("dlss"),
                    Some("streamline"),
                    Some("3x"),
                    Some("0"),
                    Some("on"),
                ],
            ),
            (
                "fg_backend = \"mvfg\"\nfg_multiplier = \"2x\"",
                capabilities,
                [
                    Some("mvfg"),
                    Some("mvfg"),
                    Some("2x"),
                    Some("0"),
                    Some("on"),
                ],
            ),
            (
                "frame_generator = \"mvfg\"\nframe_generation = \"6x\"",
                capabilities,
                [
                    Some("mvfg"),
                    Some("mvfg"),
                    Some("6x"),
                    Some("0"),
                    Some("on"),
                ],
            ),
            (
                "fg_backend = \"fsr\"\nfg_multiplier = \"2x\"\nlatency_mode = \"reflex_boost\"",
                capabilities,
                [Some("fsr"), None, Some("2x"), Some("0"), Some("boost")],
            ),
            (
                "upscaler = \"xess\"\nfg_backend = \"xess\"\nfg_multiplier = \"6x\"",
                intel,
                [Some("xess"), None, Some("4x"), Some("4"), Some("off")],
            ),
            (
                "fg_backend = \"dlss_ngx\"\nfg_multiplier = \"off\"\nlatency_mode = \"off\"",
                capabilities,
                [None, None, Some("off"), Some("0"), Some("off")],
            ),
        ] {
            let document = VeloDoc::parse(&format!("[graphics]\n{contents}\n"));
            let environment = env_of(&resolve_pipeline(
                &PipelineIntent::from_velo(&document),
                &capabilities,
            ));
            let value = |variable: &str| {
                environment
                    .iter()
                    .find(|(name, _)| *name == variable)
                    .map(|(_, v)| v.as_str())
            };
            let actual = [
                "VELO_FRAME_GENERATOR",
                "VELO_FG_BACKEND",
                "VELO_FRAME_GENERATION",
                "VELO_XESS_FG",
                "VELO_REFLEX",
            ]
            .map(value);
            assert_eq!(actual, expected, "{contents}");
            assert_eq!(value("VELO_MFG_UNLOCKER"), None, "{contents}");
        }
    }

    #[test]
    fn an_environment_override_replaces_the_saved_choice_before_resolving() {
        let document = VeloDoc::parse(
            "[graphics]\nupscaler = \"dlss\"\nfg_backend = \"dlss_ngx\"\nfg_multiplier = \"2x\"\nlatency_mode = \"reflex\"\nmfg_unlocker = \"off\"\n",
        );
        let intent = pipeline_intent(
            &document,
            &pairs(&[
                ("VELO_FG_BACKEND", "streamline"),
                ("VELO_FRAME_GENERATION", "4x"),
                ("VELO_FRAME_WARP", "on"),
                ("VELO_UPSCALER", "dlss-rr"),
                ("VELO_MFG_UNLOCKER", "1"),
            ]),
        );
        assert_eq!(
            intent.fg_backend,
            velo_settings_core::pipeline::FgBackend::DlssStreamline
        );
        assert_eq!(intent.fg_multiplier.as_str(), "4x");
        assert_eq!(intent.latency_mode.as_str(), "frame_warp");
        assert!(intent.ray_reconstruction);
        assert_eq!(intent.mfg_unlocker.as_str(), "on");
        for name in [
            "VELO_FG_BACKEND",
            "VELO_FRAME_GENERATION",
            "VELO_FRAME_WARP",
            "VELO_UPSCALER",
            "VELO_MFG_UNLOCKER",
        ] {
            assert!(intent.overridden_keys.contains(name), "{name}");
        }

        let xess = pipeline_intent(&document, &pairs(&[("VELO_XESS_FG", "3")]));
        assert_eq!(
            (xess.fg_backend.as_str(), xess.fg_multiplier.as_str()),
            ("xess", "3x")
        );
        let digits = pipeline_intent(
            &document,
            &pairs(&[("VELO_FRAME_GENERATION", "3"), ("VELO_UPSCALER", "0")]),
        );
        assert_eq!(
            (digits.fg_multiplier.as_str(), digits.upscaler.as_str()),
            ("3x", "off")
        );
        let reflex = pipeline_intent(&document, &pairs(&[("VELO_REFLEX", "boost")]));
        assert_eq!(reflex.latency_mode.as_str(), "reflex_boost");
        let warp_off = pipeline_intent(
            &VeloDoc::parse("[graphics]\nlatency_mode = \"frame_warp\"\n"),
            &pairs(&[("VELO_FRAME_WARP", "off")]),
        );
        assert_ne!(warp_off.latency_mode.as_str(), "frame_warp");
        let untouched = pipeline_intent(&document, &[]);
        assert_eq!(untouched.fg_backend.as_str(), "dlss_ngx");
        assert!(untouched.overridden_keys.is_empty());
    }

    #[test]
    fn the_machine_probe_reads_files_and_display_facts_and_fails_open() {
        let folder = temp_dir("facts");
        for relative in [
            "streamline/sl.interposer.dll",
            "streamline/sl.common.dll",
            "streamline/sl.dlss_g.dll",
            "streamline/sl.reflex.dll",
            "streamline/sl.pcl.dll",
            "streamline/nvngx_dlssg.dll",
            "xess/libxess_fg.dll",
        ] {
            let file_path = folder.join(relative);
            fs::create_dir_all(file_path.parent().unwrap()).expect("dir");
            fs::write(&file_path, b"").expect("dll");
        }
        let override_folder = folder.join("nr-elsewhere");
        fs::create_dir_all(&override_folder).expect("nr dir");
        fs::write(override_folder.join(NR_DLL), b"").expect("nr dll");
        let display = velo_gpu::sysprobe::DisplayFacts {
            vendor_id: 0x10DE,
            dedicated_vram: 16 << 30,
            nvidia_gen: Some(velo_gpu::sysprobe::NvidiaGen::Ada),
            hdr_capable: Some(true),
            vrr_capable: Some(false),
        };
        let capabilities = hardware_probe_caps(
            &folder,
            Some(display),
            || NvidiaArch::Ada40,
            false,
            None,
            None,
            Some(&override_folder),
            Some(144),
        );
        assert_eq!(
            (
                capabilities.gpu_vendor,
                capabilities.nvidia_arch,
                capabilities.vram_mib
            ),
            (GpuVendor::Nvidia, NvidiaArch::Ada40, 16 << 10)
        );
        assert!(
            capabilities.has_streamline_dll
                && capabilities.has_dlssg_dll
                && capabilities.has_xess_fg_dll
        );
        assert!(
            capabilities.has_dlss5_fp8 && capabilities.has_dlss5_fp16,
            "an override folder counts for both builds"
        );
        assert!(
            capabilities.hdr_capable && !capabilities.vrr_capable && !capabilities.hags_enabled
        );
        let unknown = hardware_probe_caps(
            &temp_dir("facts-none"),
            None,
            || unreachable!(),
            true,
            None,
            None,
            None,
            None,
        );
        assert_eq!(
            (unknown.gpu_vendor, unknown.nvidia_arch),
            (GpuVendor::Nvidia, NvidiaArch::Blackwell50)
        );
        assert!(unknown.hdr_capable && unknown.vrr_capable && unknown.hags_enabled);
        assert!(!unknown.has_streamline_dll && !unknown.has_dlss5_fp8);
        assert_eq!(
            (capabilities.refresh_hz, unknown.refresh_hz),
            (Some(144), None)
        );
    }

    #[test]
    fn streamline_layouts_and_the_selected_refresh_resolve_frame_generation_as_the_launcher_does() {
        const STREAMLINE: [&str; 5] = [
            "sl.interposer.dll",
            "sl.common.dll",
            "sl.dlss_g.dll",
            "sl.reflex.dll",
            "sl.pcl.dll",
        ];
        let rtx_5090 = velo_gpu::sysprobe::DisplayFacts {
            vendor_id: 0x10DE,
            dedicated_vram: 32 << 30,
            nvidia_gen: Some(velo_gpu::sysprobe::NvidiaGen::Blackwell),
            hdr_capable: Some(true),
            vrr_capable: Some(true),
        };
        let capabilities_of = |name: &str, files: &[String], refresh_hz: Option<u32>| {
            let folder = temp_dir(name);
            for relative in files {
                let file_path = folder.join(relative);
                fs::create_dir_all(file_path.parent().unwrap()).expect("dir");
                fs::write(&file_path, b"").expect("dll");
            }
            hardware_probe_caps(
                &folder,
                Some(rtx_5090),
                || NvidiaArch::Blackwell50,
                true,
                None,
                None,
                None,
                refresh_hz,
            )
        };
        let layout = |plugins: &str, provider: Option<&str>, skip: &str| {
            STREAMLINE
                .iter()
                .filter(|leaf| **leaf != skip)
                .map(|leaf| format!("{plugins}/{leaf}"))
                .chain(provider.map(|folder| format!("{folder}/nvngx_dlssg.dll")))
                .collect::<Vec<_>>()
        };
        let request = |fg_backend, vsync, frame_rate| PipelineIntent {
            upscaler: velo_settings_core::pipeline::Upscaler::Dlss,
            fg_backend,
            fg_multiplier: velo_settings_core::pipeline::FgMultiplier::X4,
            vsync,
            frame_rate,
            ..PipelineIntent::default()
        };
        for (name, files) in [
            ("sl-split", layout("streamline", Some("dlss"), "")),
            ("sl-together", layout("streamline", Some("streamline"), "")),
        ] {
            let capabilities = capabilities_of(name, &files, Some(144));
            for fg_backend in [FgBackend::DlssStreamline, FgBackend::Auto] {
                let effective = resolve_pipeline(&request(fg_backend, false, 0), &capabilities);
                assert_eq!(
                    (effective.fg_backend, effective.fg_multiplier.as_str()),
                    (FgBackend::DlssStreamline, "4x"),
                    "{name} {fg_backend:?}: {:?}",
                    effective.frame_gen
                );
                assert!(
                    !matches!(effective.frame_gen.status, FeatureStatus::Blocked { .. }),
                    "{name}"
                );
            }
        }
        for (name, files) in [
            (
                "sl-no-dlss-g",
                layout("streamline", Some("dlss"), "sl.dlss_g.dll"),
            ),
            ("sl-no-provider", layout("streamline", None, "")),
        ] {
            let effective = resolve_pipeline(
                &request(FgBackend::DlssStreamline, false, 0),
                &capabilities_of(name, &files, Some(144)),
            );
            assert_eq!(effective.fg_backend, FgBackend::Off, "{name}");
            assert!(
                matches!(effective.frame_gen.status, FeatureStatus::Blocked { .. }),
                "{name}: {:?}",
                effective.frame_gen
            );
        }
        let files = layout("streamline", Some("dlss"), "");
        for (refresh_hz, expected) in [(Some(144), "4x"), (Some(60), "2x")] {
            let capabilities = capabilities_of("sl-refresh", &files, refresh_hz);
            let frame_rate = if refresh_hz == Some(144) { 60 } else { 0 };
            let effective = resolve_pipeline(
                &request(FgBackend::DlssStreamline, true, frame_rate),
                &capabilities,
            );
            assert_eq!(
                effective.fg_multiplier.as_str(),
                expected,
                "{refresh_hz:?} Hz, VSync, cap {frame_rate}"
            );
        }
    }

    #[test]
    fn probing_the_machine_never_starts_the_d3d12_host() {
        const CHILD: &str = "VELO_TEST_PROBE_WITHOUT_HOST";
        const NAME: &str = "settings::boot::tests::probing_the_machine_never_starts_the_d3d12_host";
        if env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(env::current_exe().unwrap())
                .args(["--exact", NAME])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        assert!(
            !velo_gpu::host_started(),
            "nothing in this child starts the host first"
        );
        let _ = probe_caps(Path::new("."));
        assert!(
            !velo_gpu::host_started(),
            "the startup probe must not create the D3D12 host"
        );
    }

    #[test]
    fn an_amd_card_blocks_dlss_and_the_runtime_starts_without_it() {
        let document = VeloDoc::parse("[graphics]\nupscaler = \"dlss\"\ndlss_nr = true\n");
        let capabilities = SystemCaps {
            gpu_vendor: GpuVendor::Amd,
            nvidia_arch: NvidiaArch::None,
            ..fail_open_caps()
        };
        let effective = resolve_pipeline(&PipelineIntent::from_velo(&document), &capabilities);
        let environment = pipeline_env(&effective, Path::new("."), None);
        assert!(
            environment.contains(&("VELO_UPSCALER", "off".to_owned())),
            "{environment:?}"
        );
        assert!(
            environment.contains(&("VELO_DLSS_NR", "0".to_owned())),
            "{environment:?}"
        );
    }

    #[test]
    fn every_raw_choice_becomes_its_engine_number_and_unknown_entries_are_skipped() {
        for raw_value in RAW_BLOCK_REGISTRY {
            let texts: Vec<(String, f64)> = if raw_value.kind == BlockKind::Bool {
                vec![("off".to_owned(), 0.0), ("on".to_owned(), 1.0)]
            } else {
                raw_value
                    .choices
                    .iter()
                    .map(|choice| (choice.text.to_owned(), choice.value))
                    .collect()
            };
            for (contents, value) in texts {
                let document = VeloDoc::parse(&format!(
                    "[raw_block]\n{} = \"{contents}\"\n",
                    raw_value.key
                ));
                let raw_stamp = RawStamp {
                    key: raw_value.key,
                    at: raw_value.offset,
                    kind: raw_value.kind,
                    value,
                };
                assert_eq!(
                    raw_stamps(&document),
                    vec![raw_stamp],
                    "{} {contents}",
                    raw_value.key
                );
            }
        }
        let document = VeloDoc::parse(
            "[raw_block]\nmirror_quality = \"insane\"\nnot_a_field = \"high\"\nasync_compute_enabled = true\n",
        );
        let stamps = raw_stamps(&document);
        assert_eq!(stamps.len(), 1, "{stamps:?}");
        assert_eq!(
            (stamps[0].key, stamps[0].value),
            ("async_compute_enabled", 1.0)
        );
    }
}
