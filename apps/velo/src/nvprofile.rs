//! `velo nv-profile`: NVIDIA's shader heap for the game, through the driver's own profiles.
//!
//! NVIDIA driver profile helper (GPL-3.0-or-later).
//! The driver keeps the compiled code of every pipeline in a heap of 512 MiB by default.
//! Setting `0x001ABC0F` to 1024 or 2048 MiB prevents `0x887A0005` (`-2005270523`) Device Lost
//! crashes without needing NVIDIA Profile Inspector manually.

use std::env;
use std::error;
use std::ffi::{OsString, c_void};
use std::fmt;
use std::fmt::Formatter;
use std::fs;
use std::io;
use std::iter;
use std::mem;
use std::path;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::result;

use anyhow::{Context, Result, bail};

/// The driver setting: the size of the shader heap, in bytes (a DWORD).
pub const SHADER_HEAP_SETTING: u32 = 0x001A_BC0F;
/// The driver setting: the folder of the driver's own shader disk cache (a string).
pub const SHADER_DISK_CACHE_PATH_SETTING: u32 = 0x0019_9FFF;
/// The driver setting: the most the driver's shader disk cache keeps, MiB (a DWORD).
pub const SHADER_DISK_CACHE_MAX_SIZE_SETTING: u32 = 0x00AC_8497;
/// No limit on the driver's shader disk cache.
pub const SHADER_DISK_CACHE_UNLIMITED: u32 = u32::MAX;
/// The smallest and largest finite disk cache sizes accepted, MiB.
pub const MIN_DXCACHE_MB: u32 = 4096;
pub const MAX_DXCACHE_MB: u32 = 1_048_576;
/// The disk cache size set with the folder unless another is asked for, MiB.
pub const DEFAULT_DXCACHE_MB: u32 = 16384;
/// Our profile's name.
pub const PROFILE: &str = "Velo (shader heap)";
/// The sizes offered, MiB.
pub const SIZES_MB: [u32; 2] = [1024, 2048];
/// The minimum NVIDIA shader heap required for stable runtime operation, MiB.
pub const REQUIRED_HEAP_MB: u32 = 2048;
/// Known shipping engine executable file names that share a release `bin\` folder.
const KNOWN_ENGINE_EXES: [&str; 3] = ["velo.exe", "velo-znver5.exe", "velo-alderlake.exe"];

const MAX_DXCACHE_DIR_UTF16: usize = 230;
const NVDRS_DWORD_TYPE: u32 = 0;
const NVDRS_WSTRING_TYPE: u32 = 3;
const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;

const UNICODE_LEN: usize = 2048;
type Unicode = [u16; UNICODE_LEN];

const OK: i32 = 0;
const SETTING_NOT_FOUND: i32 = -160;
const PROFILE_NOT_FOUND: i32 = -163;
const EXECUTABLE_NOT_FOUND: i32 = -166;
const EXECUTABLE_PATH_IS_AMBIGUOUS: i32 = -182;
const INVALID_USER_PRIVILEGE: i32 = -137;

/// Returned when NVIDIA DRS refuses a write because the process is not elevated.
#[derive(Debug)]
pub struct AdminPrivilegeRequired {
    call: String,
    status: i32,
    manual_command: String,
}

impl fmt::Display for AdminPrivilegeRequired {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}: the driver refused the change ({}): run this from an administrator prompt (right-click Terminal or PowerShell, Run as administrator):\n  {}",
            self.call, self.status, self.manual_command
        )
    }
}

impl error::Error for AdminPrivilegeRequired {}

/// True when `err` represents an NvAPI `INVALID_USER_PRIVILEGE` (`-137`) failure.
pub fn is_admin_required_error(error: &anyhow::Error) -> bool {
    error.downcast_ref::<AdminPrivilegeRequired>().is_some()
}

/// Formats an exact, copy-pasteable Administrator PowerShell command targeting
/// `exe_path`'s actual folder and executable filename (never a hardcoded version folder).
fn manual_powershell_command(
    executable_path: Option<&Path>,
    megabytes: u32,
    heap_only: bool,
) -> String {
    manual_powershell_command_from_str(executable_path.and_then(Path::to_str), megabytes, heap_only)
}

fn manual_powershell_command_from_str(
    executable_path: Option<&str>,
    megabytes: u32,
    heap_only: bool,
) -> String {
    let stripped = executable_path
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| item.strip_prefix(r"\\?\").unwrap_or(item));
    let (bin_folder, executable_leaf) = match stripped {
        Some(file_path) => match file_path.rsplit_once(['\\', '/']) {
            Some((folder, leaf)) if !folder.is_empty() && !leaf.is_empty() => (folder, leaf),
            _ => (r"<your-extracted-folder>\bin", file_path),
        },
        None => (r"<your-extracted-folder>\bin", "velo.exe"),
    };
    let quoted_folder = if bin_folder.contains(['"', '$', '`']) {
        format!("'{}'", bin_folder.replace('\'', "''"))
    } else {
        format!("\"{bin_folder}\"")
    };
    let executable_call = if executable_leaf
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        format!(r".\{executable_leaf}")
    } else {
        format!("& '.\\{}'", executable_leaf.replace('\'', "''"))
    };
    let heap_flag = if heap_only { " --heap-only" } else { "" };
    format!(
        "Set-Location -LiteralPath {quoted_folder}; {executable_call} nv-profile --mb {megabytes}{heap_flag}"
    )
}

/// What a refused write of the driver's settings says to the user: NvAPI
/// answers [`INVALID_USER_PRIVILEGE`] outside an administrator prompt, and
/// depending on the driver it does so already at the first write (setting,
/// profile, application), not only when the session is saved.
fn write_failed(call: &str, status: i32) -> anyhow::Error {
    if status == INVALID_USER_PRIVILEGE {
        let running = env::current_exe().ok();
        anyhow::Error::new(AdminPrivilegeRequired {
            call: call.to_owned(),
            status,
            manual_command: manual_powershell_command(running.as_deref(), REQUIRED_HEAP_MB, true),
        })
    } else {
        anyhow::anyhow!("{call} failed ({status})")
    }
}

const fn version<T>(number: u32) -> u32 {
    size_of::<T>() as u32 | (number << 16)
}

#[repr(C)]
struct Profile {
    version: u32,
    name: Unicode,
    gpu_support: u32,
    is_predefined: u32,
    num_apps: u32,
    num_settings: u32,
}

#[repr(C)]
struct Application {
    version: u32,
    is_predefined: u32,
    app_name: Unicode,
    friendly_name: Unicode,
    launcher: Unicode,
}

#[repr(C)]
struct Setting {
    version: u32,
    name: Unicode,
    id: u32,
    kind: u32,
    location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined: [u8; 4100],
    current: [u8; 4100],
}

const _: () = assert!(size_of::<Profile>() == 4116);
const _: () = assert!(size_of::<Application>() == 12296);
const _: () = assert!(size_of::<Setting>() == 12320);

fn unicode(contents: &str) -> Box<Unicode> {
    let mut output = Box::new([0u16; UNICODE_LEN]);
    for (slot, unit) in output
        .iter_mut()
        .take(UNICODE_LEN - 1)
        .zip(contents.encode_utf16())
    {
        *slot = unit;
    }
    output
}

fn from_unicode(unicode: &Unicode) -> String {
    let finish = unicode
        .iter()
        .position(|&this_unicode| this_unicode == 0)
        .unwrap_or(unicode.len());
    String::from_utf16_lossy(&unicode[..finish])
}

fn zeroed<T>() -> Box<T> {
    // SAFETY: every structure here is plain integers and arrays of them; all zero is valid.
    unsafe { Box::new(mem::zeroed()) }
}

fn encode_wstring(contents: &str, target: &mut [u8; 4100]) -> Result<()> {
    if contents.contains('\0') {
        bail!("string setting contains an interior NUL");
    }
    let units: Vec<u16> = contents.encode_utf16().collect();
    if units.len() >= UNICODE_LEN {
        bail!("string setting exceeds {UNICODE_LEN}-unit NUL-terminated buffer");
    }
    target.fill(0);
    for (index, unit) in units.into_iter().enumerate() {
        target[index * 2..index * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
    Ok(())
}

fn normalize_dxcache_dir(contents: &str) -> Result<(String, char)> {
    use std::path::{Component, Prefix};

    if contents.is_empty() {
        bail!("DXCache directory path cannot be empty");
    }
    if contents.contains('\0') {
        bail!("DXCache directory path cannot contain NUL");
    }
    if contents.starts_with('%') {
        bail!(
            "NVIDIA's NvMemMapStoragex.dll requires a literal local drive path, not an unexpanded %ENVVAR%"
        );
    }
    let replace_result = contents.replace('/', "\\");
    if replace_result.starts_with(r"\\?\")
        && replace_result
            .split('\\')
            .any(|piece| piece.ends_with(['.', ' ']))
    {
        bail!("stripping the verbatim path prefix would change the directory path");
    }
    if replace_result
        .split('\\')
        .any(|piece| piece == "." || piece == "..")
    {
        bail!("NVIDIA DXCache directory path cannot contain '.' or '..' components");
    }
    let file_path = Path::new(&replace_result);
    let mut components = file_path.components();
    let drive = match (components.next(), components.next()) {
        (Some(Component::Prefix(p)), Some(Component::RootDir)) => match p.kind() {
            Prefix::Disk(second) | Prefix::VerbatimDisk(second) => {
                char::from(second).to_ascii_uppercase()
            }
            Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => {
                bail!("NVIDIA DXCache directory must be on a local fixed drive, not a UNC share")
            }
            _ => bail!(
                "NVIDIA DXCache directory must be a local DOS drive path (e.g. C:\\path\\to\\dir)"
            ),
        },
        _ => bail!(
            "NVIDIA DXCache directory must be an absolute local drive path (e.g. C:\\path\\to\\dir)"
        ),
    };
    let mut segments = Vec::new();
    for comp in components {
        match comp {
            Component::Normal(seg) => segments.push(
                seg.to_str()
                    .context("DXCache directory path is not valid Unicode")?,
            ),
            _ => bail!("unexpected path component in DXCache directory"),
        }
    }
    if segments.is_empty() {
        bail!(
            "refusing to place NVIDIA DXCache directly at drive root {drive}:\\; use a dedicated subdirectory"
        );
    }
    let normalized = format!("{drive}:\\{}", segments.join("\\"));
    let utf16_length = normalized.encode_utf16().count();
    if utf16_length > MAX_DXCACHE_DIR_UTF16 {
        bail!(
            "NVIDIA DXCache directory path is {utf16_length} UTF-16 units (max {MAX_DXCACHE_DIR_UTF16} so .nvph paths fit the driver's buffer)"
        );
    }
    Ok((normalized, drive))
}

fn check_fixed_drive(drive: char) -> Result<()> {
    unsafe extern "system" {
        fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
    }
    let root = [drive as u16, u16::from(b':'), u16::from(b'\\'), 0];
    let category = unsafe { GetDriveTypeW(root.as_ptr()) };
    if category != DRIVE_FIXED && category != DRIVE_RAMDISK {
        bail!(
            "drive {drive}:\\ is not a fixed local or RAM disk (GetDriveTypeW={category}); NVIDIA DXCache refuses removable/network drives"
        );
    }
    Ok(())
}

fn dxcache_dir(variable: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if variable("VELO_CACHE_DIR").is_some() {
        return None;
    }
    let local = PathBuf::from(variable("LOCALAPPDATA").filter(|item| !item.is_empty())?);
    Some(
        local
            .join("velo-epoch3-frontier")
            .join("cache-v06")
            .join("dxcache"),
    )
}

fn prepare_dxcache_dir(file_path: &Path) -> Result<String> {
    let abs = path::absolute(file_path)
        .with_context(|| format!("resolving DXCache directory {}", file_path.display()))?;
    let abs = abs
        .to_str()
        .context("resolved DXCache directory path is not valid Unicode")?;
    let (normalized, drive) = normalize_dxcache_dir(abs)?;
    velo_core::ensure_outside_repo(Path::new(&normalized))?;
    check_fixed_drive(drive)?;
    fs::create_dir_all(&normalized)
        .with_context(|| format!("creating NVIDIA DXCache directory {normalized}"))?;
    Ok(normalized)
}

fn default_dxcache_cap(isolated: bool, settings: &[(u32, u32)]) -> Option<(u32, u32)> {
    (isolated
        && !settings
            .iter()
            .any(|&(identifier, _)| identifier == SHADER_DISK_CACHE_MAX_SIZE_SETTING))
    .then_some((SHADER_DISK_CACHE_MAX_SIZE_SETTING, DEFAULT_DXCACHE_MB))
}

fn driver_dwords(run_cache_set: bool, isolated: bool, settings: &[(u32, u32)]) -> Vec<(u32, u32)> {
    settings
        .iter()
        .copied()
        .filter(|&(identifier, _)| {
            !(run_cache_set && identifier == SHADER_DISK_CACHE_MAX_SIZE_SETTING)
        })
        .chain(default_dxcache_cap(isolated, settings))
        .collect()
}

pub fn bytes_of(megabytes: u32) -> u32 {
    megabytes << 20
}

/// Resolves the ordered, case-insensitively deduplicated executable list for
/// `nv-profile`, defaulting first to the actual running executable filename
/// (e.g. `velo-znver5.exe` when invoked as `velo-znver5.exe`), followed by
/// `velo.exe` and any explicit `--exe` additions.
pub fn exe_names(contents: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let candidates = contents
        .into_iter()
        .chain(iter::once("velo.exe"))
        .chain(extra.iter().map(String::as_str));
    for name in candidates {
        let name = name.rsplit(['\\', '/']).next().unwrap_or(name).trim();
        if name.is_empty() {
            continue;
        }
        let name = if name.to_ascii_lowercase().ends_with(".exe") {
            name.to_owned()
        } else {
            format!("{name}.exe")
        };
        if !names
            .iter()
            .any(|this_name| this_name.eq_ignore_ascii_case(&name))
        {
            names.push(name);
        }
    }
    names
}

/// Executable list for `nv-profile --mb <MB>`: starts with [`exe_names`] (actual
/// running exe first, then `velo.exe` and any explicit `--exe` args) and also
/// includes any sibling engine binaries (`velo-znver5.exe`, `velo-alderlake.exe`,
/// `velo.exe`) present beside `running` so one admin run covers the whole install.
pub fn install_exe_names(running: Option<&Path>, extra: &[String]) -> Vec<String> {
    let owned = running
        .and_then(Path::file_name)
        .and_then(|value| value.to_str());
    let mut names = exe_names(owned, extra);
    if let Some(folder) = running.and_then(Path::parent) {
        for cand in KNOWN_ENGINE_EXES {
            if folder.join(cand).is_file()
                && !names.iter().any(|name| name.eq_ignore_ascii_case(cand))
            {
                names.push(cand.to_owned());
            }
        }
    }
    names
}

type Session = *mut c_void;
type Handle = *mut c_void;

struct Api {
    create_session: unsafe extern "C" fn(*mut Session) -> i32,
    destroy_session: unsafe extern "C" fn(Session) -> i32,
    load_settings: unsafe extern "C" fn(Session) -> i32,
    save_settings: unsafe extern "C" fn(Session) -> i32,
    find_profile: unsafe extern "C" fn(Session, *const u16, *mut Handle) -> i32,
    create_profile: unsafe extern "C" fn(Session, *mut Profile, *mut Handle) -> i32,
    delete_profile: unsafe extern "C" fn(Session, Handle) -> i32,
    create_application: unsafe extern "C" fn(Session, Handle, *mut Application) -> i32,
    find_application:
        unsafe extern "C" fn(Session, *const u16, *mut Handle, *mut Application) -> i32,
    set_setting: unsafe extern "C" fn(Session, Handle, *mut Setting) -> i32,
    get_setting: unsafe extern "C" fn(Session, Handle, u32, *mut Setting) -> i32,
    get_base_profile: unsafe extern "C" fn(Session, *mut Handle) -> i32,
    get_profile_info: unsafe extern "C" fn(Session, Handle, *mut Profile) -> i32,
}

impl Api {
    fn load() -> Result<Self> {
        use windows_sys::Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
        let module =
            unsafe { LoadLibraryExW(name.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            bail!("nvapi64.dll is not on this PC: no NVIDIA driver, nothing to do");
        }
        let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
            .context("nvapi64.dll has no nvapi_QueryInterface")?;
        let query: unsafe extern "C" fn(u32) -> *mut c_void = unsafe { mem::transmute(query) };
        let get = |identifier: u32, contents: &str| -> Result<*mut c_void> {
            let query_result = unsafe { query(identifier) };
            if query_result.is_null() {
                bail!("this NVIDIA driver does not give {contents}")
            } else {
                Ok(query_result)
            }
        };
        let initialize = get(0x0150_E828, "NvAPI_Initialize")?;
        let status =
            unsafe { mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(initialize)() };
        if status != OK {
            bail!("NvAPI_Initialize failed ({status}): no NVIDIA card in use?");
        }
        unsafe {
            Ok(Self {
                create_session: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut Session) -> i32,
                >(get(0x0694_D52E, "NvAPI_DRS_CreateSession")?),
                destroy_session: mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(
                    get(0xDAD9_CFF8, "NvAPI_DRS_DestroySession")?,
                ),
                load_settings: mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(
                    get(0x375D_BD6B, "NvAPI_DRS_LoadSettings")?,
                ),
                save_settings: mem::transmute::<*mut c_void, unsafe extern "C" fn(Session) -> i32>(
                    get(0xFCBC_7E14, "NvAPI_DRS_SaveSettings")?,
                ),
                find_profile: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Session, *const u16, *mut Handle) -> i32,
                >(get(0x7E4A_9A0B, "NvAPI_DRS_FindProfileByName")?),
                create_profile: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Session, *mut Profile, *mut Handle) -> i32,
                >(get(0xCC17_6068, "NvAPI_DRS_CreateProfile")?),
                delete_profile: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Session, Handle) -> i32,
                >(get(0x1709_3206, "NvAPI_DRS_DeleteProfile")?),
                create_application: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Session, Handle, *mut Application) -> i32,
                >(get(
                    0x4347_A9DE,
                    "NvAPI_DRS_CreateApplication",
                )?),
                find_application: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Session, *const u16, *mut Handle, *mut Application) -> i32,
                >(get(
                    0xEEE5_66B2,
                    "NvAPI_DRS_FindApplicationByName",
                )?),
                set_setting: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Session, Handle, *mut Setting) -> i32,
                >(get(0x577D_D202, "NvAPI_DRS_SetSetting")?),
                get_setting: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Session, Handle, u32, *mut Setting) -> i32,
                >(get(0x73BF_8338, "NvAPI_DRS_GetSetting")?),
                get_base_profile: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Session, *mut Handle) -> i32,
                >(get(0xDA84_66A0, "NvAPI_DRS_GetBaseProfile")?),
                get_profile_info: mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Session, Handle, *mut Profile) -> i32,
                >(get(0x61CD_6FD6, "NvAPI_DRS_GetProfileInfo")?),
            })
        }
    }
}

struct Drs {
    api: Api,
    session: Session,
}

impl Drs {
    fn open() -> Result<Self> {
        let api = Api::load()?;
        let mut session: Session = ptr::null_mut();
        let status = unsafe { (api.create_session)(&mut session) };
        if status != OK {
            bail!("NvAPI_DRS_CreateSession failed ({status})");
        }
        let drs = Self { api, session };
        let status = unsafe { (drs.api.load_settings)(drs.session) };
        if status != OK {
            bail!("NvAPI_DRS_LoadSettings failed ({status})");
        }
        Ok(drs)
    }

    fn find_profile(&self, name: &str) -> Result<Option<Handle>> {
        let name = unicode(name);
        let mut raw_handle: Handle = ptr::null_mut();
        match unsafe { (self.api.find_profile)(self.session, name.as_ptr(), &mut raw_handle) } {
            OK => Ok(Some(raw_handle)),
            PROFILE_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_FindProfileByName failed ({status})"),
        }
    }

    fn profile_of(&self, executable: &str) -> Result<Option<(Handle, String)>> {
        let name = unicode(executable);
        let mut raw_handle: Handle = ptr::null_mut();
        let mut app = zeroed::<Application>();
        app.version = version::<Application>(1);
        match unsafe {
            (self.api.find_application)(self.session, name.as_ptr(), &mut raw_handle, &mut *app)
        } {
            OK => Ok(Some((raw_handle, self.profile_name(raw_handle)?))),
            EXECUTABLE_NOT_FOUND | EXECUTABLE_PATH_IS_AMBIGUOUS => Ok(None),
            status => bail!("NvAPI_DRS_FindApplicationByName({executable}) failed ({status})"),
        }
    }

    fn profile_for_exe(&self, executable: &str) -> Result<Option<(Handle, String)>> {
        if let Some(profile) = self.profile_of(executable)? {
            return Ok(Some(profile));
        }
        match exe_path(executable) {
            Some(file_path) => self.profile_of(&file_path),
            None => Ok(None),
        }
    }

    fn base_profile(&self) -> Result<Handle> {
        let mut raw_handle = ptr::null_mut();
        match unsafe { (self.api.get_base_profile)(self.session, &mut raw_handle) } {
            OK => Ok(raw_handle),
            status => bail!("NvAPI_DRS_GetBaseProfile failed ({status})"),
        }
    }

    fn profile_name(&self, raw_handle: Handle) -> Result<String> {
        let mut details = zeroed::<Profile>();
        details.version = version::<Profile>(1);
        let status =
            unsafe { (self.api.get_profile_info)(self.session, raw_handle, &mut *details) };
        if status != OK {
            bail!("NvAPI_DRS_GetProfileInfo failed ({status})");
        }
        Ok(from_unicode(&details.name))
    }

    fn heap(&self, profile: Handle) -> Result<Option<u32>> {
        let mut setting = zeroed::<Setting>();
        setting.version = version::<Setting>(1);
        match unsafe {
            (self.api.get_setting)(self.session, profile, SHADER_HEAP_SETTING, &mut *setting)
        } {
            OK => Ok(Some(u32::from_le_bytes(
                setting.current[..4].try_into().expect("4 bytes"),
            ))),
            SETTING_NOT_FOUND => Ok(None),
            status => bail!("NvAPI_DRS_GetSetting failed ({status})"),
        }
    }

    fn set_dword(&self, profile: Handle, identifier: u32, value: u32) -> Result<()> {
        let mut setting = zeroed::<Setting>();
        setting.version = version::<Setting>(1);
        setting.id = identifier;
        setting.kind = NVDRS_DWORD_TYPE;
        setting.current[..4].copy_from_slice(&value.to_le_bytes());
        let status = unsafe { (self.api.set_setting)(self.session, profile, &mut *setting) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_SetSetting", status));
        }
        Ok(())
    }

    fn set_wstring(&self, profile: Handle, identifier: u32, value: &str) -> Result<()> {
        let mut setting = zeroed::<Setting>();
        setting.version = version::<Setting>(1);
        setting.id = identifier;
        setting.kind = NVDRS_WSTRING_TYPE;
        encode_wstring(value, &mut setting.current)?;
        let status = unsafe { (self.api.set_setting)(self.session, profile, &mut *setting) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_SetSetting", status));
        }
        Ok(())
    }

    fn create_profile(&self, name: &str) -> Result<Handle> {
        let mut profile = zeroed::<Profile>();
        profile.version = version::<Profile>(1);
        profile.name = *unicode(name);
        let mut raw_handle: Handle = ptr::null_mut();
        let status =
            unsafe { (self.api.create_profile)(self.session, &mut *profile, &mut raw_handle) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_CreateProfile", status));
        }
        Ok(raw_handle)
    }

    fn add_app(&self, profile: Handle, executable: &str) -> Result<()> {
        let mut app = zeroed::<Application>();
        app.version = version::<Application>(1);
        app.app_name = *unicode(executable);
        app.friendly_name = *unicode(executable);
        let status = unsafe { (self.api.create_application)(self.session, profile, &mut *app) };
        if status != OK {
            let call = format!("NvAPI_DRS_CreateApplication({executable})");
            return Err(write_failed(&call, status));
        }
        Ok(())
    }

    fn delete_profile(&self, profile: Handle) -> Result<()> {
        let status = unsafe { (self.api.delete_profile)(self.session, profile) };
        if status != OK {
            return Err(write_failed("NvAPI_DRS_DeleteProfile", status));
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        match unsafe { (self.api.save_settings)(self.session) } {
            OK => Ok(()),
            status => Err(write_failed("NvAPI_DRS_SaveSettings", status)),
        }
    }
}

impl Drop for Drs {
    fn drop(&mut self) {
        unsafe { (self.api.destroy_session)(self.session) };
    }
}

fn describe(value: Option<u32>) -> String {
    match value {
        Some(raw_bytes) => format!("{} MiB (0x{raw_bytes:08X})", raw_bytes >> 20),
        None => "not set (the driver's 512 MiB)".to_owned(),
    }
}

/// Status can be requested for another executable in the same install.
fn exe_path(executable: &str) -> Option<String> {
    let running = env::current_exe().ok()?;
    let file_path = if running
        .file_name()?
        .to_str()?
        .eq_ignore_ascii_case(executable)
    {
        running
    } else {
        running.with_file_name(executable)
    };
    let file_path = file_path.to_str()?;
    Some(
        file_path
            .strip_prefix(r"\\?\")
            .unwrap_or(file_path)
            .replace('\\', "/"),
    )
}

fn effective_heap(drs: &Drs, executable: &str) -> Result<(Option<u32>, Option<String>)> {
    if let Some((raw_handle, name)) = drs.profile_of(executable)?
        && let Some(raw_bytes) = drs.heap(raw_handle)?
    {
        return Ok((Some(raw_bytes), Some(name)));
    }
    if let Some(file_path) = exe_path(executable)
        && let Some((raw_handle, name)) = drs.profile_of(&file_path)?
        && let Some(raw_bytes) = drs.heap(raw_handle)?
    {
        return Ok((Some(raw_bytes), Some(name)));
    }
    let raw_bytes = drs.heap(drs.base_profile()?)?;
    Ok((raw_bytes, raw_bytes.map(|_| "Base Profile".to_owned())))
}

pub fn status(exes: &[String]) -> Result<()> {
    let drs = Drs::open()?;
    for executable in exes {
        let (raw_bytes, name) = effective_heap(&drs, executable)?;
        if let Some(name) = name {
            println!(
                "{executable}: profile \"{name}\", shader heap {}",
                describe(raw_bytes)
            );
        } else {
            println!("{executable}: shader heap {}", describe(raw_bytes));
        }
    }
    Ok(())
}

/// Read-only query for the startup advisor: returns Some(Some(mb)) for a
/// configured heap, Some(None) for the driver default, and None if unavailable.
fn heap_mb_in(drs: &Drs, executable: &str) -> Option<Option<u32>> {
    let (raw_bytes, _) = effective_heap(drs, executable).ok()?;
    Some(raw_bytes.map(|byte| byte >> 20))
}

pub fn query_heap_mb(executable: &str) -> Option<Option<u32>> {
    let drs = Drs::open().ok()?;
    heap_mb_in(&drs, executable)
}

pub fn running_heap_mb() -> Option<Option<u32>> {
    let executable = env::current_exe().ok()?;
    query_heap_mb(executable.file_name()?.to_str()?)
}

fn query_startup_heaps(executable: &str) -> (Option<Option<u32>>, Option<Option<u32>>) {
    let Ok(drs) = Drs::open() else {
        return (None, None);
    };
    let owned = heap_mb_in(&drs, executable);
    let velo = if !executable.eq_ignore_ascii_case("velo.exe") && owned == Some(None) {
        heap_mb_in(&drs, "velo.exe")
    } else {
        owned
    };
    (owned, velo)
}

pub fn startup_shader_heap() -> Option<Option<u32>> {
    let running = env::current_exe().ok();
    let executable = running
        .as_deref()
        .and_then(Path::file_name)
        .and_then(|value| value.to_str())
        .unwrap_or("velo.exe")
        .to_owned();
    let agility_core = running
        .as_deref()
        .and_then(Path::parent)
        .is_some_and(|value| value.join("D3D12").join("D3D12Core.dll").is_file());
    let (owned, velo) = query_startup_heaps(&executable);
    let (warn, line) = shader_heap_report(&executable, owned, velo, agility_core);
    if warn {
        tracing::warn!("{line}");
    } else {
        tracing::info!("{line}");
    }
    owned
}

pub fn shader_heap_report(
    executable: &str,
    owned: Option<Option<u32>>,
    velo: Option<Option<u32>>,
    agility_core: bool,
) -> (bool, String) {
    let renamed = !executable.eq_ignore_ascii_case("velo.exe");
    let (mut warn, mut text_line) = match owned {
        None => (
            false,
            format!(
                "NVIDIA shader heap (DRS 0x001ABC0F) for {executable}: no NVIDIA profile store"
            ),
        ),
        Some(Some(megabytes)) if megabytes >= 2048 => (
            false,
            format!("NVIDIA shader heap (DRS 0x001ABC0F) for {executable}: {megabytes} MiB"),
        ),
        Some(Some(megabytes)) => (
            true,
            format!(
                "NVIDIA shader heap (DRS 0x001ABC0F) for {executable}: {megabytes} MiB, under 2048 MiB"
            ),
        ),
        Some(None) => (
            true,
            format!(
                "NVIDIA shader heap (DRS 0x001ABC0F) for {executable}: not set, the driver default 512 MiB"
            ),
        ),
    };
    if renamed && let (Some(None), Some(Some(megabytes))) = (owned, velo) {
        text_line.push_str(&format!(
            "; velo.exe has {megabytes} MiB but the driver matches by file name, so run `{executable} nv-profile --mb 2048` as admin"
        ));
    }
    if !agility_core {
        warn = true;
        text_line.push_str(&format!(
            "; no D3D12\\D3D12Core.dll beside {executable}: the Agility SDK runtime is not used"
        ));
    }
    (warn, text_line)
}

pub fn parse_driver_setting(contents: &str) -> result::Result<(u32, u32), String> {
    fn dword(this_text: &str) -> Option<u32> {
        match this_text
            .strip_prefix("0x")
            .or_else(|| this_text.strip_prefix("0X"))
        {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => this_text.parse().ok(),
        }
    }

    let (identifier, value) = contents
        .split_once('=')
        .ok_or_else(|| "expected ID=VALUE".to_owned())?;
    let identifier = dword(identifier)
        .ok_or_else(|| "expected a decimal or hexadecimal setting ID".to_owned())?;
    let value =
        dword(value).ok_or_else(|| "expected a decimal or hexadecimal DWORD value".to_owned())?;
    let valid = match identifier {
        0x1057_EB71 => matches!(value, 0 | 1 | 5), // power
        0x007B_A09E | 0x1083_5000 => value <= 1,   // low latency
        0x0005_F543 => value <= 2,
        0x00A8_79CF => matches!(value, 0x6092_5292 | 0x0841_6747 | 0x4781_4940 | 0x1888_8888), // v-sync
        SHADER_DISK_CACHE_MAX_SIZE_SETTING => {
            (MIN_DXCACHE_MB..=MAX_DXCACHE_MB).contains(&value)
                || value == SHADER_DISK_CACHE_UNLIMITED
        }
        0xB0D3_84C0 | 0xB0CC_0875 => value <= 1, // smooth motion
        _ => false,
    };
    if valid {
        Ok((identifier, value))
    } else {
        Err(format!(
            "unsupported driver setting {identifier:#010x}={value:#010x}"
        ))
    }
}

fn prepare_extra_settings(
    heap_only: bool,
    settings: &[(u32, u32)],
    variable: impl Fn(&str) -> Option<OsString>,
    prepare_folder: impl FnOnce(&Path) -> Result<String>,
) -> (Option<String>, Vec<(u32, u32)>) {
    if heap_only {
        return (None, Vec::new());
    }

    let dxcache = match dxcache_dir(&variable) {
        Some(folder) => match prepare_folder(&folder) {
            Ok(file_path) => Some(file_path),
            Err(error) => {
                println!("NVIDIA DXCache: left as it is ({error:#})");
                None
            }
        },
        None => {
            println!(
                "NVIDIA DXCache: left as it is (VELO_CACHE_DIR is set, or there is no LOCALAPPDATA)"
            );
            None
        }
    };
    let run_cache_set = variable("VELO_CACHE_DIR").is_some();
    let dwords = driver_dwords(run_cache_set, dxcache.is_some(), settings);
    if run_cache_set
        && settings
            .iter()
            .any(|&(identifier, _)| identifier == SHADER_DISK_CACHE_MAX_SIZE_SETTING)
    {
        println!("NVIDIA DXCache size: left as it is (VELO_CACHE_DIR is set)");
    }
    (dxcache, dwords)
}

fn install(
    megabytes: u32,
    exes: &[String],
    settings: &[(u32, u32)],
    heap_only: bool,
) -> Result<()> {
    if !SIZES_MB.contains(&megabytes) {
        bail!("--mb {megabytes}: use 1024 or 2048");
    }
    let raw_bytes = bytes_of(megabytes);
    let drs = Drs::open()?;
    let ours = match drs.find_profile(PROFILE)? {
        Some(raw_handle) => raw_handle,
        None => drs.create_profile(PROFILE)?,
    };
    let (dxcache, dwords) = prepare_extra_settings(
        heap_only,
        settings,
        |name| env::var_os(name),
        prepare_dxcache_dir,
    );
    let write = |profile| {
        drs.set_dword(profile, SHADER_HEAP_SETTING, raw_bytes)?;
        for &(identifier, value) in &dwords {
            drs.set_dword(profile, identifier, value)?;
        }
        if let Some(file_path) = &dxcache {
            drs.set_wstring(profile, SHADER_DISK_CACHE_PATH_SETTING, file_path)?;
        }
        Ok::<_, anyhow::Error>(())
    };
    write(ours)?;
    for executable in exes {
        match drs.profile_for_exe(executable)? {
            Some((_, name)) if name == PROFILE => {
                println!("{executable}: already in \"{PROFILE}\"")
            }
            Some((raw_handle, name)) => {
                write(raw_handle)?;
                println!(
                    "{executable}: is in the profile \"{name}\"; the requested settings are set there (remove will not undo that one)"
                );
            }
            None => {
                drs.add_app(ours, executable)?;
                println!("{executable}: added to \"{PROFILE}\"");
            }
        }
    }
    drs.save()?;
    let own_executable = exes.first().map(String::as_str).unwrap_or("velo.exe");
    let targets = exes.join(", ");
    println!(
        "NVIDIA shader heap set to {megabytes} MiB for {targets}. Start the game again for it to apply; `.\\{own_executable} nv-profile --remove` takes it away."
    );
    if let Some(file_path) = &dxcache {
        let megabytes = default_dxcache_cap(true, settings).map_or_else(
            || "the size asked for".to_owned(),
            |(_, megabytes)| format!("{megabytes} MiB"),
        );
        println!("NVIDIA DXCache: {file_path}, up to {megabytes}");
    }
    Ok(())
}

pub fn remove(force: bool) -> Result<()> {
    if let Some(refusal) = remove_refusal(|name| env::var_os(name), force) {
        bail!(refusal);
    }
    let drs = Drs::open()?;
    match drs.find_profile(PROFILE)? {
        Some(raw_handle) => {
            drs.delete_profile(raw_handle)?;
            drs.save()?;
            println!("removed the profile \"{PROFILE}\"; the driver's own settings apply again");
        }
        None => println!("there is no profile \"{PROFILE}\": nothing to remove"),
    }
    Ok(())
}

fn remove_refusal(variable: impl Fn(&str) -> Option<OsString>, force: bool) -> Option<String> {
    let preset = variable("VELO_CACHE_DIR").filter(|item| !item.is_empty())?;
    (!force).then(|| {
        format!(
            "VELO_CACHE_DIR is set ({}), so this run belongs to a preset cache; removing the profile \"{PROFILE}\" \
             would change the driver settings every run of this executable uses. Pass --force to remove it anyway",
            preset.to_string_lossy()
        )
    })
}

// --------------------------------------------------------- startup guard & UAC

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptBypassReason {
    SkipEnv,
    AllowLowHeapEnv,
    AlreadyRelaunched,
    BenchEnv,
    BenchArg,
    CiOrTestEnv,
    NonInteractiveSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardChoice {
    ApplyNow,
    ContinueAnyway,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupGuardOutcome {
    Continue,
    Relaunch,
    Exit(i32),
}

fn env_truthy(val: &str) -> bool {
    matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Returns `Some(current_mb)` when an NVIDIA DRS store is active and the
/// configured heap is below [`REQUIRED_HEAP_MB`] (2048 MiB). Returns `None` on
/// non-NVIDIA systems or when `>= 2048 MiB` is already active.
pub fn missing_required_heap(startup_heap: Option<Option<u32>>) -> Option<Option<u32>> {
    match startup_heap {
        Some(Some(megabytes)) if megabytes >= REQUIRED_HEAP_MB => None,
        Some(current) => Some(current),
        None => None,
    }
}

/// Pure policy check deciding whether interactive NVIDIA shader-heap dialogs
/// must be bypassed (benchmarks, automated QA/CI, explicit env opt-out, or
/// non-interactive Windows sessions).
pub fn prompt_bypass_reason<'a>(
    variables: impl IntoIterator<Item = (&'a str, &'a str)>,
    arguments: impl IntoIterator<Item = &'a str>,
    interactive_session: bool,
) -> Option<PromptBypassReason> {
    let mut saw_skip = false;
    let mut saw_allow_low = false;
    let mut saw_relaunched = false;
    let mut saw_bench_environment = false;
    let mut saw_ci_environment = false;

    for (k, v) in variables {
        if k.eq_ignore_ascii_case("VELO_SKIP_NV_PROFILE_PROMPT") && env_truthy(v) {
            saw_skip = true;
        } else if k.eq_ignore_ascii_case("VELO_ALLOW_LOW_NV_HEAP") && env_truthy(v) {
            saw_allow_low = true;
        } else if k.eq_ignore_ascii_case("VELO_NV_PROFILE_RELAUNCHED") && env_truthy(v) {
            saw_relaunched = true;
        } else if (k
            .as_bytes()
            .get(..11)
            .is_some_and(|byte| byte.eq_ignore_ascii_case(b"VELO_BENCH_"))
            && !v.trim().is_empty())
            || (k.eq_ignore_ascii_case("VELO_INPUT_SCRIPT") && !v.trim().is_empty())
        {
            saw_bench_environment = true;
        } else if (k.eq_ignore_ascii_case("CI") && env_truthy(v))
            || ((k.eq_ignore_ascii_case("GITHUB_ACTIONS")
                || k.eq_ignore_ascii_case("TF_BUILD")
                || k.eq_ignore_ascii_case("JENKINS_URL")
                || k.eq_ignore_ascii_case("BUILDKITE")
                || k.eq_ignore_ascii_case("GITLAB_CI")
                || k.eq_ignore_ascii_case("RUST_TEST_THREADS"))
                && !v.trim().is_empty())
        {
            saw_ci_environment = true;
        }
    }

    if saw_skip {
        return Some(PromptBypassReason::SkipEnv);
    }
    if saw_allow_low {
        return Some(PromptBypassReason::AllowLowHeapEnv);
    }
    if saw_relaunched {
        return Some(PromptBypassReason::AlreadyRelaunched);
    }
    if saw_bench_environment {
        return Some(PromptBypassReason::BenchEnv);
    }
    for argument in arguments {
        let trim_result = argument.trim();
        if trim_result.eq_ignore_ascii_case("--bench")
            || trim_result
                .as_bytes()
                .get(..8)
                .is_some_and(|byte| byte.eq_ignore_ascii_case(b"--bench="))
        {
            return Some(PromptBypassReason::BenchArg);
        }
    }
    if saw_ci_environment {
        return Some(PromptBypassReason::CiOrTestEnv);
    }
    if !interactive_session {
        return Some(PromptBypassReason::NonInteractiveSession);
    }
    None
}

fn describe_current_mb(current_mb: Option<u32>) -> String {
    match current_mb {
        Some(megabytes) => format!("{megabytes} MiB"),
        None => "512 MiB (NVIDIA driver default)".to_owned(),
    }
}

/// Formats the loud stderr/log warning box for a missing 2048 MiB NVIDIA shader heap.
/// Deliberately avoids harness-fatal log prefixes (`ERROR:`, `panic`, etc.) while
/// remaining unmistakable to users.
pub fn format_low_heap_banner(
    executable_name: &str,
    current_mb: Option<u32>,
    manual_command: &str,
) -> String {
    let current = describe_current_mb(current_mb);
    format!(
        "\
================================================================================
!!! REQUIRED NVIDIA SETUP MISSING -- BUILD WILL NOT WORK PROPERLY WITHOUT THIS !!!
NVIDIA Shader Heap is NOT set to {REQUIRED_HEAP_MB} MiB for {executable_name} (currently {current}).
THIS BUILD WILL BE UNSTABLE (crashes, 0x887A0005 Device Lost, broken rendering,
or pipeline failures) WITHOUT `nv-profile --mb {REQUIRED_HEAP_MB}`.

Fix once in an Administrator PowerShell:
  {manual_command}
================================================================================"
    )
}

/// Formats the native Windows `MessageBoxW` prompt body for interactive launches.
pub fn format_low_heap_dialog(
    executable_name: &str,
    current_mb: Option<u32>,
    manual_command: &str,
    retry_note: Option<&str>,
) -> String {
    let current = describe_current_mb(current_mb);
    let prefix = match retry_note {
        Some(note) if !note.is_empty() => format!("{note}\n\n"),
        _ => String::new(),
    };
    format!(
        "{prefix}REQUIRED NVIDIA SETUP MISSING:\n\
NVIDIA Shader Heap is NOT set to {REQUIRED_HEAP_MB} MiB for {executable_name} (currently {current}).\n\n\
THIS BUILD WILL NOT WORK PROPERLY WITHOUT IT -- expect crashes (0x887A0005 Device Lost), broken rendering, or pipeline failures.\n\n\
Choose how to proceed:\n\n\
- YES (Recommended): Apply {REQUIRED_HEAP_MB} MiB NVIDIA Shader Heap now (1 Windows Admin prompt) and relaunch cleanly.\n\n\
- NO: Continue Anyway (Acknowledge Risk) -- launch knowing this build will be unstable (crashes / broken rendering / pipeline failures) without `nv-profile --mb {REQUIRED_HEAP_MB}`.\n\n\
- CANCEL: Exit now so you can run it manually in an Administrator PowerShell:\n\n\
{manual_command}"
    )
}

/// Formats the explicit warning logged when a user chooses to continue anyway.
pub fn format_continue_anyway_warning(
    executable_name: &str,
    current_mb: Option<u32>,
    manual_command: &str,
) -> String {
    let current = describe_current_mb(current_mb);
    format!(
        "WARNING: Continuing without {REQUIRED_HEAP_MB} MiB NVIDIA Shader Heap for {executable_name} (currently {current}) after explicit user risk acknowledgment. This build will be unstable (crashes, broken rendering, or pipeline failures) until applied: {manual_command}"
    )
}

/// Pure interaction state machine for the startup guard so all paths are unit-tested.
fn run_startup_guard_loop(
    mut current_mb: Option<u32>,
    mut prompt: impl FnMut(Option<u32>, Option<&str>) -> GuardChoice,
    mut apply: impl FnMut() -> bool,
    mut requery: impl FnMut() -> Option<Option<u32>>,
) -> StartupGuardOutcome {
    let mut retry_note: Option<&str> = None;
    loop {
        match prompt(current_mb, retry_note) {
            GuardChoice::ApplyNow => {
                let applied = apply();
                let updated = requery().flatten();
                if (applied || updated.is_some())
                    && updated.is_some_and(|megabytes| megabytes >= REQUIRED_HEAP_MB)
                {
                    return StartupGuardOutcome::Relaunch;
                }
                current_mb = updated.or(current_mb);
                retry_note = Some(
                    "Admin setup was cancelled or did not apply 2048 MiB. Click YES to retry, NO to acknowledge instability risk and continue anyway, or CANCEL to exit and run it manually.",
                );
            }
            GuardChoice::ContinueAnyway => return StartupGuardOutcome::Continue,
            GuardChoice::Cancel => return StartupGuardOutcome::Exit(0),
        }
    }
}

#[repr(C)]
struct UserObjectFlags {
    inherit: i32,
    reserved: i32,
    flags: u32,
}

// Keep Win32 UI/Shell bindings local so enabling extra `windows-sys` features
// does not perturb other crates' symbol hashes or release profiles.
#[repr(C)]
struct ShellExecuteInfo {
    size: u32,
    mask: u32,
    window: *mut c_void,
    verb: *const u16,
    file: *const u16,
    parameters: *const u16,
    directory: *const u16,
    show: i32,
    instance: *mut c_void,
    id_list: *mut c_void,
    class: *const u16,
    class_key: *mut c_void,
    hot_key: u32,
    icon_or_monitor: *mut c_void,
    process: *mut c_void,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<ShellExecuteInfo>() == 112);

#[link(name = "user32")]
unsafe extern "system" {
    fn GetProcessWindowStation() -> *mut c_void;
    fn GetUserObjectInformationW(
        obj: *mut c_void,
        index: i32,
        info: *mut c_void,
        len: u32,
        needed: *mut u32,
    ) -> i32;
    fn MessageBoxW(owner: *mut c_void, text: *const u16, caption: *const u16, flags: u32) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteExW(info: *mut ShellExecuteInfo) -> i32;
}

fn is_interactive_window_station() -> bool {
    const UOI_FLAGS: i32 = 1;
    const WSF_VISIBLE: u32 = 0x0001;
    // SAFETY: read-only query against the current process's window station.
    unsafe {
        let winsta = GetProcessWindowStation();
        if winsta.is_null() {
            return false;
        }
        let mut uof = UserObjectFlags {
            inherit: 0,
            reserved: 0,
            flags: 0,
        };
        let mut needed = 0u32;
        if GetUserObjectInformationW(
            winsta,
            UOI_FLAGS,
            (&mut uof as *mut UserObjectFlags).cast(),
            size_of::<UserObjectFlags>() as u32,
            &mut needed,
        ) == 0
        {
            return false;
        }
        (uof.flags & WSF_VISIBLE) != 0
    }
}

fn wide_nul(contents: &str) -> Vec<u16> {
    contents.encode_utf16().chain([0]).collect()
}

fn show_low_heap_dialog(
    executable_name: &str,
    current_mb: Option<u32>,
    manual_command: &str,
    retry_note: Option<&str>,
) -> GuardChoice {
    const MB_YESNOCANCEL: u32 = 0x0000_0003;
    const MB_ICONWARNING: u32 = 0x0000_0030;
    const MB_DEFBUTTON1: u32 = 0x0000_0000;
    const MB_SETFOREGROUND: u32 = 0x0001_0000;
    const MB_TOPMOST: u32 = 0x0004_0000;
    const IDYES: i32 = 6;
    const IDNO: i32 = 7;

    let title = wide_nul("REQUIRED NVIDIA SETUP MISSING -- 2048 MiB Shader Heap");
    let content = wide_nul(&format_low_heap_dialog(
        executable_name,
        current_mb,
        manual_command,
        retry_note,
    ));
    let flag_bits = MB_YESNOCANCEL | MB_ICONWARNING | MB_DEFBUTTON1 | MB_SETFOREGROUND | MB_TOPMOST;
    // SAFETY: both UTF-16 buffers are NUL-terminated and live for the duration of the call.
    match unsafe { MessageBoxW(ptr::null_mut(), content.as_ptr(), title.as_ptr(), flag_bits) } {
        IDYES => GuardChoice::ApplyNow,
        IDNO => GuardChoice::ContinueAnyway,
        _ => GuardChoice::Cancel,
    }
}

fn format_elevated_parameters(
    megabytes: u32,
    exes: &[String],
    settings: &[(u32, u32)],
    heap_only: bool,
) -> String {
    let mut parameters = format!("nv-profile --mb {megabytes} --elevated");
    if heap_only {
        parameters.push_str(" --heap-only");
    }
    for executable in exes {
        let clean = executable.replace(['"', '\0'], "");
        if !clean.is_empty() {
            parameters.push_str(&format!(" --exe \"{clean}\""));
        }
    }
    for &(identifier, value) in settings {
        parameters.push_str(&format!(" --set {identifier:#010x}={value:#010x}"));
    }
    parameters
}

/// Launches `running` elevated (`runas`) to run `nv-profile --mb <mb> --elevated ...`
/// and waits for the elevated helper to exit.
fn run_elevated_install(
    running: Option<&Path>,
    megabytes: u32,
    exes: &[String],
    settings: &[(u32, u32)],
    heap_only: bool,
) -> Result<u32> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, WaitForSingleObject,
    };

    const SW_SHOWNORMAL: i32 = 1;
    const SEE_MASK_NOCLOSEPROCESS: u32 = 0x40;
    const SEE_MASK_NOASYNC: u32 = 0x100;

    let executable_owned;
    let executable = match running {
        Some(file_path) => file_path,
        None => {
            executable_owned = env::current_exe().context("locating current executable")?;
            executable_owned.as_path()
        }
    };
    let file: Vec<u16> = executable.as_os_str().encode_wide().chain([0]).collect();
    let verb = wide_nul("runas");
    let params = wide_nul(&format_elevated_parameters(
        megabytes, exes, settings, heap_only,
    ));
    let mut shell = ShellExecuteInfo {
        size: size_of::<ShellExecuteInfo>() as u32,
        mask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        verb: verb.as_ptr(),
        file: file.as_ptr(),
        parameters: params.as_ptr(),
        show: SW_SHOWNORMAL,
        // SAFETY: remaining optional pointers and integer fields are zero-initialized.
        ..unsafe { mem::zeroed() }
    };
    // SAFETY: `shell` and all UTF-16 string buffers outlive the `ShellExecuteExW` call.
    if unsafe { ShellExecuteExW(&mut shell) } == 0 || shell.process.is_null() {
        bail!("Windows elevation prompt was cancelled or could not start");
    }
    // SAFETY: `SEE_MASK_NOCLOSEPROCESS` transfers ownership of `shell.process`.
    let process = unsafe { OwnedHandle::from_raw_handle(shell.process) };
    let mut exit_code = 1u32;
    // SAFETY: `process` is a valid owned process handle.
    let completed = unsafe {
        WaitForSingleObject(process.as_raw_handle(), INFINITE) == WAIT_OBJECT_0
            && GetExitCodeProcess(process.as_raw_handle(), &mut exit_code) != 0
    };
    if !completed {
        bail!("could not read exit code from elevated nv-profile process");
    }
    Ok(exit_code)
}

fn current_env_pairs() -> Vec<(String, String)> {
    env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

fn should_offer_cli_self_elevation() -> bool {
    use std::io::IsTerminal;
    let environment_pairs = current_env_pairs();
    let environment_refs: Vec<(&str, &str)> = environment_pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let arguments: Vec<String> = env::args().collect();
    let argument_refs: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let interactive_console = io::stdin().is_terminal() || io::stdout().is_terminal();
    interactive_console
        && prompt_bypass_reason(
            environment_refs,
            argument_refs,
            is_interactive_window_station(),
        )
        .is_none()
}

/// Runs `nv-profile --mb <MB>` from the CLI, automatically offering 1-click UAC
/// elevation in interactive terminals when run without Administrator rights and
/// printing the exact dynamic Administrator PowerShell command on failure.
pub fn install_cli(
    running: Option<&Path>,
    megabytes: u32,
    exes: &[String],
    settings: &[(u32, u32)],
    heap_only: bool,
    already_elevated: bool,
) -> Result<()> {
    match install(megabytes, exes, settings, heap_only) {
        Ok(()) => Ok(()),
        Err(error) if is_admin_required_error(&error) => {
            let manual_command = manual_powershell_command(running, megabytes, heap_only);
            if !already_elevated && should_offer_cli_self_elevation() {
                eprintln!(
                    "Administrator rights are required to set the NVIDIA {megabytes} MiB shader heap profile. Opening Windows UAC prompt..."
                );
                if let Ok(0) = run_elevated_install(running, megabytes, exes, settings, heap_only) {
                    let verified = !exes.is_empty()
                        && exes.iter().all(|executable| {
                            query_heap_mb(executable)
                                .flatten()
                                .is_some_and(|current_time| current_time >= megabytes)
                        });
                    if verified {
                        let targets = exes.join(", ");
                        println!(
                            "SUCCESS: NVIDIA shader heap set to {megabytes} MiB for {targets}. Restart the game for it to apply."
                        );
                        return Ok(());
                    }
                }
            }
            eprintln!(
                "NVIDIA shader heap was NOT applied (Administrator rights required).\nRun this in an Administrator PowerShell:\n  {manual_command}"
            );
            Err(error)
        }
        Err(error) => Err(error),
    }
}

/// Startup runtime guard invoked on `velo run --execute` on Windows.
///
/// On NVIDIA GPUs whose active DRS shader heap for the running executable is
/// below 2048 MiB:
/// - Always emits an unmistakable `WARN` banner to logs/stderr.
/// - Automatically bypasses interactive dialogs in benchmark/headless/CI runs
///   (`VELO_BENCH_*`, `VELO_INPUT_SCRIPT`, `--bench`, `CI`,
///   `VELO_SKIP_NV_PROFILE_PROMPT=1`, `VELO_ALLOW_LOW_NV_HEAP=1`, or
///   non-interactive window stations).
/// - For normal interactive launches, shows a 3-choice Windows dialog:
///   YES = apply 2048 MiB via UAC and relaunch cleanly,
///   NO = explicit acknowledge-risk & continue anyway with a loud instability warning,
///   CANCEL = exit and print the exact dynamic Administrator PowerShell command.
pub fn guard_startup_shader_heap(
    running: Option<&Path>,
    startup_heap: Option<Option<u32>>,
    title_arguments: &[String],
) -> StartupGuardOutcome {
    let Some(current_mb) = missing_required_heap(startup_heap) else {
        return StartupGuardOutcome::Continue;
    };

    let exe_name = running
        .and_then(Path::file_name)
        .and_then(|value| value.to_str())
        .unwrap_or("velo.exe")
        .to_owned();
    let manual_command = manual_powershell_command(running, REQUIRED_HEAP_MB, true);
    let banner = format_low_heap_banner(&exe_name, current_mb, &manual_command);
    tracing::warn!("{banner}");
    eprintln!("{banner}");

    let environment_pairs = current_env_pairs();
    let environment_refs: Vec<(&str, &str)> = environment_pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let process_arguments: Vec<String> = env::args().collect();
    let argument_refs: Vec<&str> = process_arguments
        .iter()
        .chain(title_arguments.iter())
        .map(String::as_str)
        .collect();

    if let Some(reason) = prompt_bypass_reason(
        environment_refs,
        argument_refs,
        is_interactive_window_station(),
    ) {
        tracing::warn!(
            ?reason,
            exe = %exe_name,
            current_mb = ?current_mb,
            "NVIDIA shader heap is below 2048 MiB; skipping interactive prompt due to bypass condition"
        );
        return StartupGuardOutcome::Continue;
    }

    let targets = install_exe_names(running, &[]);
    let outcome = run_startup_guard_loop(
        current_mb,
        |current, retry_note| show_low_heap_dialog(&exe_name, current, &manual_command, retry_note),
        || {
            run_elevated_install(running, REQUIRED_HEAP_MB, &targets, &[], true)
                .is_ok_and(|rc| rc == 0)
        },
        || query_heap_mb(&exe_name),
    );

    match outcome {
        StartupGuardOutcome::Relaunch => {
            let msg = format!(
                "NVIDIA Shader Heap set to {REQUIRED_HEAP_MB} MiB for {}. Relaunching cleanly so the driver loads the new profile.",
                targets.join(", ")
            );
            tracing::info!("{msg}");
            eprintln!("{msg}");
        }
        StartupGuardOutcome::Continue => {
            let warn = format_continue_anyway_warning(&exe_name, current_mb, &manual_command);
            tracing::warn!("{warn}");
            eprintln!("{warn}");
        }
        StartupGuardOutcome::Exit(_) => {
            let msg = format!(
                "Launch cancelled because NVIDIA {REQUIRED_HEAP_MB} MiB Shader Heap is missing for {exe_name}.\nRun this in an Administrator PowerShell, then start the game again:\n  {manual_command}"
            );
            tracing::warn!("{msg}");
            eprintln!("{msg}");
            println!("{msg}");
        }
    }
    outcome
}

/// Relaunches `running` with the same arguments and waits for the child to exit
/// so launcher Job Objects (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) stay alive
/// for the full game session.
pub fn relaunch_and_wait(running: Option<&Path>) -> i32 {
    let executable_owned;
    let executable = match running {
        Some(file_path) => file_path,
        None => match env::current_exe() {
            Ok(p) => {
                executable_owned = p;
                executable_owned.as_path()
            }
            Err(_) => return 0,
        },
    };
    let mut command = Command::new(executable);
    command.args(env::args_os().skip(1));
    command.env("VELO_NV_PROFILE_RELAUNCHED", "1");
    velo_hle::settings::remove_menu_env_on(&mut command);
    match command.status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            tracing::warn!("nv-profile relaunch could not start child ({err})");
            eprintln!(
                "NVIDIA 2048 MiB Shader Heap was applied, but automatic relaunch failed ({err}). Please launch the game again."
            );
            const MB_OK: u32 = 0x0000_0000;
            const MB_ICONINFORMATION: u32 = 0x0000_0040;
            const MB_TOPMOST: u32 = 0x0004_0000;
            let title = wide_nul("NVIDIA 2048 MiB Shader Heap Applied");
            let content = wide_nul(
                "NVIDIA 2048 MiB Shader Heap has been applied.\n\nPlease launch the game again now for the new NVIDIA driver profile to take effect.",
            );
            // SAFETY: NUL-terminated UTF-16 buffers live through the call.
            unsafe {
                MessageBoxW(
                    ptr::null_mut(),
                    content.as_ptr(),
                    title.as_ptr(),
                    MB_OK | MB_ICONINFORMATION | MB_TOPMOST,
                );
            }
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_settings_accept_launcher_values_and_reject_other_ids() {
        assert_eq!(
            parse_driver_setting("0x00AC8497=0xFFFFFFFF").unwrap(),
            (0x00AC_8497, u32::MAX)
        );
        assert_eq!(
            parse_driver_setting("0x0005F543=2").unwrap(),
            (0x0005_F543, 2)
        );
        assert!(parse_driver_setting("0x0005F543=3").is_err());
        assert!(parse_driver_setting("0x001ABC0F=0").is_err());
        assert!(parse_driver_setting("0x00AC8497").is_err());
    }

    #[test]
    fn the_disk_cache_size_takes_four_gib_to_a_tib_or_unlimited() {
        for megabytes in [
            MIN_DXCACHE_MB,
            DEFAULT_DXCACHE_MB,
            0x19000,
            MAX_DXCACHE_MB,
            SHADER_DISK_CACHE_UNLIMITED,
        ] {
            assert_eq!(
                parse_driver_setting(&format!("0x00AC8497={megabytes}")),
                Ok((SHADER_DISK_CACHE_MAX_SIZE_SETTING, megabytes))
            );
        }
        for megabytes in [0, 1, MIN_DXCACHE_MB - 1, MAX_DXCACHE_MB + 1, u32::MAX - 1] {
            assert!(
                parse_driver_setting(&format!("0x00AC8497={megabytes}")).is_err(),
                "{megabytes}"
            );
        }
    }

    fn env<'a>(set: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            set.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| OsString::from(v))
        }
    }

    #[test]
    fn a_cache_folder_set_for_the_run_leaves_the_drivers_disk_cache_alone() {
        let local = [("LOCALAPPDATA", r"C:\fixture\AppData\Local")];
        assert_eq!(
            dxcache_dir(env(&local)),
            Some(
                PathBuf::from(r"C:\fixture\AppData\Local")
                    .join("velo-epoch3-frontier")
                    .join("cache-v06")
                    .join("dxcache")
            )
        );
        let bench = [
            ("LOCALAPPDATA", r"C:\fixture\AppData\Local"),
            ("VELO_CACHE_DIR", r"D:\bench\cache"),
        ];
        assert_eq!(dxcache_dir(env(&bench)), None);
        assert_eq!(dxcache_dir(env(&[("VELO_CACHE_DIR", "")])), None);
        assert_eq!(dxcache_dir(env(&[])), None);
        assert_eq!(dxcache_dir(env(&[("LOCALAPPDATA", "")])), None);
    }

    #[test]
    fn heap_only_never_prepares_or_writes_disk_cache_settings() {
        let local = [("LOCALAPPDATA", r"C:\fixture\AppData\Local")];
        let settings = [
            (SHADER_DISK_CACHE_MAX_SIZE_SETTING, DEFAULT_DXCACHE_MB),
            (0x0005_F543, 2),
        ];
        let (file_path, dwords) = prepare_extra_settings(true, &settings, env(&local), |_| {
            panic!("heap-only must not prepare the DXCache directory");
        });
        assert_eq!(file_path, None);
        assert!(dwords.is_empty());
    }

    #[test]
    fn elevation_keeps_the_requested_profile_mode() {
        let exes = ["velo.exe".to_owned()];
        assert_eq!(
            format_elevated_parameters(2048, &exes, &[], true),
            "nv-profile --mb 2048 --elevated --heap-only --exe \"velo.exe\"",
        );
        assert_eq!(
            format_elevated_parameters(2048, &exes, &[(0x0005_F543, 2)], false),
            "nv-profile --mb 2048 --elevated --exe \"velo.exe\" --set 0x0005f543=0x00000002",
        );
    }

    #[test]
    fn removing_the_profile_under_a_preset_cache_needs_force() {
        let bench = [("VELO_CACHE_DIR", r"D:\bench\cache")];
        let refusal = remove_refusal(env(&bench), false).expect("a preset cache refuses removal");
        assert!(
            refusal.contains(r"D:\bench\cache") && refusal.contains("--force"),
            "{refusal}"
        );
        assert_eq!(remove_refusal(env(&bench), true), None);
        assert_eq!(remove_refusal(env(&[("VELO_CACHE_DIR", "")]), false), None);
        assert_eq!(
            remove_refusal(env(&[("LOCALAPPDATA", r"C:\fixture\AppData\Local")]), false),
            None
        );
    }

    #[test]
    fn the_size_comes_with_the_folder_unless_one_is_asked_for() {
        assert_eq!(
            default_dxcache_cap(true, &[]),
            Some((SHADER_DISK_CACHE_MAX_SIZE_SETTING, DEFAULT_DXCACHE_MB))
        );
        assert_eq!(
            default_dxcache_cap(true, &[(0x0005_F543, 2)]),
            Some((SHADER_DISK_CACHE_MAX_SIZE_SETTING, 16384))
        );
        assert_eq!(
            default_dxcache_cap(true, &[(SHADER_DISK_CACHE_MAX_SIZE_SETTING, u32::MAX)]),
            None
        );
        assert_eq!(default_dxcache_cap(false, &[]), None);
    }

    #[test]
    fn a_cache_folder_set_for_the_run_drops_an_asked_for_size_and_keeps_the_rest() {
        let requested = [
            (0x0005_F543, 2),
            (SHADER_DISK_CACHE_MAX_SIZE_SETTING, u32::MAX),
        ];
        assert_eq!(driver_dwords(true, false, &requested), [(0x0005_F543, 2)]);
        assert_eq!(driver_dwords(false, false, &requested), requested);
        assert_eq!(driver_dwords(false, true, &requested), requested);
        assert_eq!(
            driver_dwords(false, true, &[(0x0005_F543, 2)]),
            [
                (0x0005_F543, 2),
                (SHADER_DISK_CACHE_MAX_SIZE_SETTING, DEFAULT_DXCACHE_MB)
            ]
        );
    }

    #[test]
    fn dxcache_folders_are_local_drive_paths_the_driver_can_take() {
        assert_eq!(
            normalize_dxcache_dir("c:/fixture/cache/dxcache").unwrap(),
            (r"C:\fixture\cache\dxcache".to_owned(), 'C')
        );
        assert_eq!(
            normalize_dxcache_dir(r"\\?\D:\velo\dxcache").unwrap(),
            (r"D:\velo\dxcache".to_owned(), 'D')
        );
        assert_eq!(normalize_dxcache_dir(r"E:\x\").unwrap().0, r"E:\x");
        for bad in [
            "",
            r"\\server\share\dxcache",
            r"\\?\UNC\server\share\dxcache",
            r"C:\",
            r"relative\dxcache",
            r"C:dxcache",
            r"%LOCALAPPDATA%\dxcache",
            r"C:\a\..\b",
            r"C:\a\.\b",
            "C:\\a\0b",
        ] {
            assert!(normalize_dxcache_dir(bad).is_err(), "{bad:?}");
        }
        let at_limit = format!(r"C:\{}", "a".repeat(MAX_DXCACHE_DIR_UTF16 - 3));
        assert_eq!(
            normalize_dxcache_dir(&at_limit)
                .unwrap()
                .0
                .encode_utf16()
                .count(),
            MAX_DXCACHE_DIR_UTF16
        );
        assert!(normalize_dxcache_dir(&format!("{at_limit}a")).is_err());
    }

    #[test]
    fn a_dxcache_folder_is_written_as_a_nul_terminated_utf16_string() {
        let mut current = [0xAAu8; 4100];
        encode_wstring(r"C:\é", &mut current).unwrap();
        let units: Vec<u16> = r"C:\é".encode_utf16().collect();
        let raw_bytes: Vec<u8> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
        assert_eq!(&current[..raw_bytes.len()], &raw_bytes[..]);
        assert!(current[raw_bytes.len()..].iter().all(|&item| item == 0));
        assert!(encode_wstring("a\0b", &mut current).is_err());
        assert!(encode_wstring(&"a".repeat(UNICODE_LEN), &mut current).is_err());
        assert!(encode_wstring(&"a".repeat(UNICODE_LEN - 1), &mut current).is_ok());
    }

    #[test]
    fn a_refused_write_asks_for_an_administrator_prompt() {
        let rejected = write_failed("NvAPI_DRS_SetSetting", INVALID_USER_PRIVILEGE).to_string();
        assert!(rejected.contains("administrator prompt"), "{rejected}");
        assert!(rejected.starts_with("NvAPI_DRS_SetSetting"), "{rejected}");
        let another = write_failed("NvAPI_DRS_SetSetting", SETTING_NOT_FOUND).to_string();
        assert_eq!(another, "NvAPI_DRS_SetSetting failed (-160)");
    }

    #[test]
    fn velo_exe_at_2048_with_agility_is_quiet() {
        let (warn, text_line) =
            shader_heap_report("velo.exe", Some(Some(2048)), Some(Some(2048)), true);
        assert!(!warn, "{text_line}");
        assert!(text_line.contains("velo.exe: 2048 MiB"), "{text_line}");
    }

    #[test]
    fn missing_agility_or_default_heap_warns() {
        let (warn, text_line) =
            shader_heap_report("velo.exe", Some(Some(2048)), Some(Some(2048)), false);
        assert!(warn, "{text_line}");
        assert!(text_line.contains("D3D12Core.dll"), "{text_line}");
        let (warn2, line2) = shader_heap_report("velo.exe", Some(None), Some(None), true);
        assert!(warn2, "{line2}");
        assert!(line2.contains("512 MiB"), "{line2}");
    }

    #[test]
    fn exe_names_defaults_to_running_executable_first_and_deduplicates() {
        assert_eq!(
            exe_names(Some("velo-znver5.exe"), &[]),
            vec!["velo-znver5.exe", "velo.exe"]
        );
        assert_eq!(
            exe_names(Some("velo-alderlake.exe"), &["VELO-ZNVER5.EXE".to_owned()]),
            vec!["velo-alderlake.exe", "velo.exe", "VELO-ZNVER5.EXE"]
        );
        assert_eq!(
            exe_names(Some("velo.exe"), &["velo.exe".to_owned()]),
            vec!["velo.exe"]
        );
        assert_eq!(
            exe_names(Some("custom-velo"), &[]),
            vec!["custom-velo.exe", "velo.exe"]
        );
        assert_eq!(exe_names(None, &[]), vec!["velo.exe"]);
    }

    #[test]
    fn install_exe_names_picks_up_sibling_engine_binaries() {
        let folder = std::env::temp_dir().join(format!("velo-nvp-sib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let velo = folder.join("velo.exe");
        let zn5 = folder.join("velo-znver5.exe");
        std::fs::write(&velo, b"").unwrap();
        std::fs::write(&zn5, b"").unwrap();

        let from_v3 = install_exe_names(Some(&velo), &[]);
        assert_eq!(from_v3, vec!["velo.exe", "velo-znver5.exe"]);

        let from_zn5 = install_exe_names(Some(&zn5), &[]);
        assert_eq!(from_zn5, vec!["velo-znver5.exe", "velo.exe"]);

        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn manual_powershell_command_uses_actual_folder_and_exe_and_escapes_specials() {
        assert_eq!(
            manual_powershell_command_from_str(
                Some(r"\\?\D:\Games\Velo v0.7.2\bin\velo-znver5.exe"),
                2048,
                true,
            ),
            r#"Set-Location -LiteralPath "D:\Games\Velo v0.7.2\bin"; .\velo-znver5.exe nv-profile --mb 2048 --heap-only"#
        );
        assert_eq!(
            manual_powershell_command_from_str(Some(r"C:\My $Dir\bin\my velo.exe"), 2048, false,),
            r#"Set-Location -LiteralPath 'C:\My $Dir\bin'; & '.\my velo.exe' nv-profile --mb 2048"#
        );
        assert_eq!(
            manual_powershell_command_from_str(None, 2048, false),
            r#"Set-Location -LiteralPath "<your-extracted-folder>\bin"; .\velo.exe nv-profile --mb 2048"#
        );
    }

    #[test]
    fn prompt_bypass_protects_bench_ci_headless_and_explicit_opt_outs() {
        let none: [(&str, &str); 0] = [];
        let no_arguments: [&str; 0] = [];
        // Normal interactive launch MUST NOT bypass
        assert_eq!(prompt_bypass_reason(none, no_arguments, true), None);
        // Non-interactive Windows session bypasses
        assert_eq!(
            prompt_bypass_reason(none, no_arguments, false),
            Some(PromptBypassReason::NonInteractiveSession)
        );
        // Bench / play / QA env vars bypass
        assert_eq!(
            prompt_bypass_reason([("VELO_BENCH_PROFILE", "bench_mix")], no_arguments, true),
            Some(PromptBypassReason::BenchEnv)
        );
        assert_eq!(
            prompt_bypass_reason(
                [("VELO_BENCH_EVENT_PATH", r"D:\run\frame.json")],
                no_arguments,
                true
            ),
            Some(PromptBypassReason::BenchEnv)
        );
        assert_eq!(
            prompt_bypass_reason(
                [("VELO_INPUT_SCRIPT", r"D:\run\neutral.txt")],
                no_arguments,
                true
            ),
            Some(PromptBypassReason::BenchEnv)
        );
        // --bench CLI arg bypasses
        assert_eq!(
            prompt_bypass_reason(none, ["--bench"], true),
            Some(PromptBypassReason::BenchArg)
        );
        assert_eq!(
            prompt_bypass_reason(none, ["--bench=bench_mix"], true),
            Some(PromptBypassReason::BenchArg)
        );
        // Explicit opt-outs bypass
        assert_eq!(
            prompt_bypass_reason([("VELO_SKIP_NV_PROFILE_PROMPT", "1")], no_arguments, true),
            Some(PromptBypassReason::SkipEnv)
        );
        assert_eq!(
            prompt_bypass_reason([("VELO_ALLOW_LOW_NV_HEAP", "1")], no_arguments, true),
            Some(PromptBypassReason::AllowLowHeapEnv)
        );
        assert_eq!(
            prompt_bypass_reason([("VELO_NV_PROFILE_RELAUNCHED", "1")], no_arguments, true),
            Some(PromptBypassReason::AlreadyRelaunched)
        );
        // CI / test runner env bypasses
        assert_eq!(
            prompt_bypass_reason([("CI", "true")], no_arguments, true),
            Some(PromptBypassReason::CiOrTestEnv)
        );
        assert_eq!(
            prompt_bypass_reason([("RUST_TEST_THREADS", "4")], no_arguments, true),
            Some(PromptBypassReason::CiOrTestEnv)
        );
        // False/0 opt-out values do NOT bypass
        assert_eq!(
            prompt_bypass_reason(
                [
                    ("VELO_SKIP_NV_PROFILE_PROMPT", "0"),
                    ("VELO_ALLOW_LOW_NV_HEAP", "0")
                ],
                no_arguments,
                true
            ),
            None
        );
    }

    #[test]
    fn missing_required_heap_checks_strictly_below_2048_on_nvidia_only() {
        assert_eq!(missing_required_heap(None), None);
        assert_eq!(missing_required_heap(Some(Some(2048))), None);
        assert_eq!(missing_required_heap(Some(Some(4096))), None);
        assert_eq!(missing_required_heap(Some(Some(1024))), Some(Some(1024)));
        assert_eq!(missing_required_heap(Some(None)), Some(None));
    }

    #[test]
    fn warning_banner_and_dialog_are_clear_and_harness_log_safe() {
        let command = manual_powershell_command_from_str(
            Some(r"C:\Velo\bin\velo-znver5.exe"),
            REQUIRED_HEAP_MB,
            true,
        );
        let banner = format_low_heap_banner("velo-znver5.exe", None, &command);
        assert!(banner.contains("REQUIRED NVIDIA SETUP MISSING"), "{banner}");
        assert!(banner.contains("velo-znver5.exe"), "{banner}");
        assert!(banner.contains("2048 MiB"), "{banner}");
        assert!(banner.contains(&command), "{banner}");
        // Must never emit fatal harness log tokens on stderr
        assert!(!banner.contains("ERROR:"), "{banner}");
        assert!(
            !banner.to_ascii_lowercase().contains("device removed"),
            "{banner}"
        );
        assert!(!banner.to_ascii_lowercase().contains("panic"), "{banner}");

        let dialog = format_low_heap_dialog("velo-znver5.exe", Some(1024), &command, None);
        assert!(dialog.contains("YES (Recommended)"), "{dialog}");
        assert!(
            dialog.contains("Continue Anyway (Acknowledge Risk)"),
            "{dialog}"
        );
        assert!(dialog.contains("CANCEL"), "{dialog}");
        assert!(dialog.contains(&command), "{dialog}");
    }

    #[test]
    fn startup_guard_loop_handles_apply_retry_acknowledge_and_cancel() {
        // 1. Immediate YES + successful apply -> Relaunch
        let output = run_startup_guard_loop(
            None,
            |_, _| GuardChoice::ApplyNow,
            || true,
            || Some(Some(2048)),
        );
        assert_eq!(output, StartupGuardOutcome::Relaunch);

        // 2. First YES declined/failed -> loops with retry note -> second YES succeeds -> Relaunch
        let step = std::cell::Cell::new(0u32);
        let output = run_startup_guard_loop(
            Some(1024),
            |current, note| {
                let n = step.get() + 1;
                step.set(n);
                if n == 1 {
                    assert_eq!(current, Some(1024));
                    assert!(note.is_none());
                } else {
                    assert!(note.is_some());
                }
                GuardChoice::ApplyNow
            },
            || step.get() >= 2,
            || {
                if step.get() >= 2 {
                    Some(Some(2048))
                } else {
                    Some(Some(1024))
                }
            },
        );
        assert_eq!(output, StartupGuardOutcome::Relaunch);
        assert_eq!(step.get(), 2);

        // 3. Explicit NO (Continue Anyway / Acknowledge Risk) -> Continue without locking user out
        let output = run_startup_guard_loop(
            None,
            |_, _| GuardChoice::ContinueAnyway,
            || unreachable!(),
            || unreachable!(),
        );
        assert_eq!(output, StartupGuardOutcome::Continue);

        // 4. First YES declined -> user then chooses NO -> Continue
        let mut attempts = 0;
        let output = run_startup_guard_loop(
            None,
            |_, note| {
                attempts += 1;
                if attempts == 1 {
                    assert!(note.is_none());
                    GuardChoice::ApplyNow
                } else {
                    assert!(note.is_some());
                    GuardChoice::ContinueAnyway
                }
            },
            || false,
            || Some(None),
        );
        assert_eq!(output, StartupGuardOutcome::Continue);
        assert_eq!(attempts, 2);

        // 5. CANCEL -> clean Exit(0)
        let output = run_startup_guard_loop(
            None,
            |_, _| GuardChoice::Cancel,
            || unreachable!(),
            || unreachable!(),
        );
        assert_eq!(output, StartupGuardOutcome::Exit(0));
    }

    #[test]
    fn renamed_exe_report_names_mb_2048_in_fix_hint() {
        let (warn, text_line) =
            shader_heap_report("velo-znver5.exe", Some(None), Some(Some(2048)), true);
        assert!(warn, "{text_line}");
        assert!(
            text_line.contains("velo-znver5.exe nv-profile --mb 2048"),
            "{text_line}"
        );
    }

    #[test]
    fn admin_privilege_error_is_typed_and_includes_manual_command() {
        let error = write_failed("NvAPI_DRS_SetSetting", INVALID_USER_PRIVILEGE);
        assert!(is_admin_required_error(&error));
        let notice = error.to_string();
        assert!(notice.contains("Set-Location -LiteralPath"), "{notice}");
        assert!(notice.contains("nv-profile --mb 2048"), "{notice}");
        let another = write_failed("NvAPI_DRS_SetSetting", SETTING_NOT_FOUND);
        assert!(!is_admin_required_error(&another));
    }
}
