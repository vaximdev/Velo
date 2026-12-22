//! AMD's FidelityFX runtime on the host: the loader
//! `amd_fidelityfx_loader_dx12.dll` and the effect libraries beside it
//! (`amd_fidelityfx_upscaler_dx12.dll`, `amd_fidelityfx_framegeneration_dx12.dll`),
//! from the folder `VELO_FSR_PATH` names. FSR upscaling ([`crate::dlss`])
//! and FSR frame generation ([`crate::dlssfg`]) call it through [`api`].
//!
//! The runtime is loaded and called by function pointer, not linked:
//! nothing of AMD's is part of this program. Its API is the public one of
//! the SDK's headers (`ffx_api.h`, `dx12/ffx_api_dx12.h`, `ffx_upscale.h`,
//! `ffx_framegeneration.h`): five calls taking chains of descriptions, each
//! headed by its type and the next in the chain. The loader picks, for each
//! effect, the newest version the device has (FSR 4 on the AMD cards that
//! have it, else FSR 3.1); [`prepare`] says which versions it offers.
//!
//! A second runtime of the same API is DittoSR ([`Library::Ditto`]): one
//! DLL, `amd_fidelityfx_dx12.dll` of its build, from the folder
//! `VELO_DITTOSR_PATH` names, else `dittosr\` beside `velo.exe`. It answers
//! the upscaler itself and, with `frame_gen=1` in the `dittosr.ini` beside
//! it, frame generation with a context of its own (prepare and dispatch
//! alone, as [`crate::fsrfg`] drives it). Without AMD's DLL beside it (as
//! `amd_fidelityfx_dx12.orig.dll`) it is DittoSR alone. Its menu and its
//! keys are left off in that ini (`menu_key=0`: no hook of the swap chain or
//! the queues; `reload_key=0`, `toggle_key=0`: F9 and F10 are the layer's).

use crate::host;
use std::env;
use std::ffi::CStr;
use std::ffi::c_void;
use std::mem;
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;
use windows::Win32;

use windows::core::Interface;

/// `ffxReturnCode_t` values (`FfxApiReturnCodes`).
pub const OK: u32 = 0;
pub const ERROR: u32 = 1;
pub const UNKNOWN_DESCTYPE: u32 = 2;
pub const PARAMETER: u32 = 6;

/// Description types (`ffx_api.h`, `ffx_api_dx12.h`, `ffx_upscale.h`,
/// `ffx_framegeneration.h`).
pub const QUERY_GET_VERSIONS: u64 = 4;
pub const OVERRIDE_VERSION: u64 = 5;

/// `ffxOverrideVersion`: forces a FidelityFX provider version ID.
#[repr(C)]
pub struct OverrideVersion {
    pub header: Header,
    pub version_id: u64,
}
pub const QUERY_GET_PROVIDER_VERSION: u64 = 6;
pub const CREATE_BACKEND_DX12: u64 = 0x0000_0002;
pub const CREATE_UPSCALE: u64 = 0x0001_0000;
pub const DISPATCH_UPSCALE: u64 = 0x0001_0001;
pub const QUERY_UPSCALE_JITTER_PHASE_COUNT: u64 = 0x0001_0004;
pub const QUERY_UPSCALE_JITTER_OFFSET: u64 = 0x0001_0005;
pub const QUERY_UPSCALE_GPU_MEMORY: u64 = 0x0001_0008;
pub const CREATE_UPSCALE_VERSION: u64 = 0x0001_000B;
pub const CREATE_FRAMEGENERATION: u64 = 0x0002_0001;
pub const CONFIGURE_FRAMEGENERATION: u64 = 0x0002_0002;
pub const DISPATCH_FRAMEGENERATION: u64 = 0x0002_0003;
pub const DISPATCH_FRAMEGENERATION_PREPARE: u64 = 0x0002_0004;
pub const DISPATCH_FRAMEGENERATION_PREPARE_CAMERAINFO: u64 = 0x0002_000A;
pub const QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE: u64 = 0x0002_0007;
pub const DISPATCH_FRAMEGENERATION_PREPARE_V2: u64 = 0x0002_000C;
pub const CREATE_FRAMEGENERATION_VERSION: u64 = 0x0002_000E;

/// `FfxApiResourceState`: the state a resource named in a description is
/// in, and is left in, around the call that records with it.
pub const STATE_UNORDERED_ACCESS: u32 = 1 << 1;
pub const STATE_COMPUTE_READ: u32 = 1 << 2;
pub const STATE_PIXEL_COMPUTE_READ: u32 = (1 << 3) | (1 << 2);

/// `FfxApiResourceState` bits as the legacy D3D12 states the runtime's
/// barriers give them (`ffxGetDX12StateFromResourceState`). FSR historically
/// uses the known bits. Optional inputs need a checked source layout.
pub(crate) fn legacy_state(current_state: u32) -> u32 {
    const MAP: [(u32, u32); 9] = [
        (STATE_UNORDERED_ACCESS, 0x8),
        (STATE_COMPUTE_READ, 0x40),
        (1 << 3, 0x80),  // pixel read
        (1 << 4, 0x800), // copy source
        (1 << 5, 0x400), // copy destination
        (1 << 6, 0x200), // indirect argument
        (1 << 8, 0x4),   // render target
        (1 << 9, 0x10),  // depth attachment
        (1 << 0, 0),     // common
    ];
    MAP.iter()
        .filter(|(bit, _)| current_state & bit != 0)
        .fold(0, |s, (_, legacy)| s | legacy)
}

/// A texture may combine read states, but a write layout stands alone.
/// Neither an unsupported bit nor an empty state means COMMON (bit 0).
pub(crate) fn texture_legacy_state(current_state: u32) -> Option<u32> {
    const READS: u32 = STATE_PIXEL_COMPUTE_READ | (1 << 4);
    const SINGLE: u32 = (1 << 0) | STATE_UNORDERED_ACCESS | (1 << 5) | (1 << 8) | (1 << 9);
    let readable = current_state != 0 && current_state & !READS == 0;
    (readable || (current_state.is_power_of_two() && current_state & SINGLE != 0))
        .then(|| legacy_state(current_state))
}

/// `FfxApiResourceDescription`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ResourceDescription {
    pub kind: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_count: u32,
    pub flags: u32,
    pub usage: u32,
}

/// `FfxApiResource`: a resource named in a description.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Resource {
    pub resource: *mut c_void,
    pub description: ResourceDescription,
    pub state: u32,
}

impl Resource {
    /// None named.
    pub const NONE: Resource = Resource {
        resource: ptr::null_mut(),
        description: ResourceDescription {
            kind: 0,
            format: 0,
            width: 0,
            height: 0,
            depth: 0,
            mip_count: 0,
            flags: 0,
            usage: 0,
        },
        state: 0,
    };
}

/// `ffxApiGetSurfaceFormatDX12`: a DXGI format as the runtime names it
/// (0, unknown, for the ones it has none for).
pub fn surface_format(format: Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> u32 {
    use windows::Win32::Graphics::Dxgi::Common::*;
    match format {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => 1,
        DXGI_FORMAT_R32G32B32A32_UINT => 2,
        DXGI_FORMAT_R32G32B32A32_FLOAT => 3,
        DXGI_FORMAT_R16G16B16A16_FLOAT => 4,
        DXGI_FORMAT_R32G32_FLOAT => 6,
        DXGI_FORMAT_X32_TYPELESS_G8X24_UINT
        | DXGI_FORMAT_X24_TYPELESS_G8_UINT
        | DXGI_FORMAT_R8_UINT => 7,
        DXGI_FORMAT_R24G8_TYPELESS
        | DXGI_FORMAT_D24_UNORM_S8_UINT
        | DXGI_FORMAT_R24_UNORM_X8_TYPELESS
        | DXGI_FORMAT_R32_UINT => 8,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => 9,
        DXGI_FORMAT_R8G8B8A8_UNORM => 10,
        DXGI_FORMAT_R8G8B8A8_SNORM => 11,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => 12,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => 13,
        DXGI_FORMAT_B8G8R8A8_UNORM => 14,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => 15,
        DXGI_FORMAT_R11G11B10_FLOAT => 16,
        DXGI_FORMAT_R10G10B10A2_UNORM => 17,
        DXGI_FORMAT_R16G16_FLOAT => 18,
        DXGI_FORMAT_R16G16_UINT => 19,
        DXGI_FORMAT_R16_FLOAT => 21,
        DXGI_FORMAT_R16_UINT => 22,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_UNORM => 23,
        DXGI_FORMAT_R16_SNORM => 24,
        DXGI_FORMAT_R8_UNORM | DXGI_FORMAT_A8_UNORM => 25,
        DXGI_FORMAT_R8G8_UNORM => 26,
        DXGI_FORMAT_R8G8_UINT => 27,
        DXGI_FORMAT_R32G8X24_TYPELESS
        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
        | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        | DXGI_FORMAT_D32_FLOAT
        | DXGI_FORMAT_R32_FLOAT => 28,
        DXGI_FORMAT_R9G9B9E5_SHAREDEXP => 29,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => 30,
        DXGI_FORMAT_R32G32_TYPELESS => 31,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => 32,
        DXGI_FORMAT_R16G16_TYPELESS => 33,
        DXGI_FORMAT_R16_TYPELESS => 34,
        DXGI_FORMAT_R8_TYPELESS => 35,
        DXGI_FORMAT_R8G8_TYPELESS => 36,
        DXGI_FORMAT_R32_TYPELESS => 37,
        DXGI_FORMAT_R8_SNORM => 39,
        _ => 0,
    }
}

/// `ffxApiGetResourceDX12`: a texture of the host device in `state`, as a
/// description names it.
pub fn resource(
    texture: &Win32::Graphics::Direct3D12::ID3D12Resource,
    current_state: u32,
) -> Resource {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    use windows::Win32::Graphics::Dxgi::Common::*;
    // SAFETY: a live resource.
    let descriptor = unsafe { texture.GetDesc() };
    /// `FfxApiResourceUsage`.
    const DEPTH_TARGET: u32 = 1 << 2;
    const STENCIL_TARGET: u32 = 1 << 5;
    const UAV: u32 = 1 << 1;
    let mut usage = match descriptor.Format {
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_D32_FLOAT => DEPTH_TARGET,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
            DEPTH_TARGET | STENCIL_TARGET
        }
        _ => 0,
    };
    if descriptor
        .Flags
        .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
    {
        usage |= UAV;
    }
    // `FfxApiResourceType` (`ffxApiGetResourceDX12`): buffer 0, 1D 1, 2D 2,
    // cube 3 (a 2D texture of six layers), 3D 4.
    let category = match (descriptor.Dimension, descriptor.DepthOrArraySize) {
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, _) => 1,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 6) => 3,
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, _) => 2,
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, _) => 4,
        _ => 0,
    };
    Resource {
        resource: texture.as_raw(),
        description: ResourceDescription {
            kind: category,
            format: surface_format(descriptor.Format),
            width: descriptor.Width as u32,
            height: descriptor.Height,
            depth: u32::from(descriptor.DepthOrArraySize),
            mip_count: u32::from(descriptor.MipLevels),
            flags: 0,
            usage,
        },
        state: current_state,
    }
}

/// `ffxApiHeader`: every description starts with one.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub kind: u64,
    pub next: *mut Header,
}

impl Header {
    pub const fn new(category: u64) -> Self {
        Self {
            kind: category,
            next: ptr::null_mut(),
        }
    }
}

/// `ffxCreateBackendDX12Desc`: chained to an effect's creation, the device
/// it runs on.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BackendDx12 {
    pub header: Header,
    pub device: *mut c_void,
}

/// `ffxQueryDescGetVersions`.
#[repr(C)]
struct GetVersions {
    header: Header,
    create_desc_type: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const u8,
}

/// `ffxQueryGetProviderVersion`.
#[repr(C)]
pub struct ProviderVersion {
    pub header: Header,
    pub id: u64,
    pub name: *const u8,
}

pub type Context = *mut c_void;
type Create = unsafe extern "C" fn(*mut Context, *mut Header, *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(*mut Context, *const c_void) -> u32;
type Configure = unsafe extern "C" fn(*mut Context, *const Header) -> u32;
type Query = unsafe extern "C" fn(*mut Context, *mut Header) -> u32;
type Dispatch = unsafe extern "C" fn(*mut Context, *const Header) -> u32;

/// The runtime's five calls. A context is not thread-safe
/// (`frame-interpolation-api.md`, "Thread safety"): each is used under a
/// lock of its own.
pub struct Api {
    pub create: Create,
    pub destroy: Destroy,
    pub configure: Configure,
    pub query: Query,
    pub dispatch: Dispatch,
}

/// The FidelityFX runtimes the layer can load: AMD's, and DittoSR's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Library {
    Amd,
    Ditto,
}

impl Library {
    fn index(self) -> usize {
        self as usize
    }

    /// The upscaler's name in lines and the menu.
    pub fn name(self) -> &'static str {
        match self {
            Library::Amd => "FSR",
            Library::Ditto => "DittoSR",
        }
    }
}

static API: [OnceLock<Api>; 2] = [const { OnceLock::new() }; 2];

/// The runtime, once [`prepare`] loaded it.
pub fn api(library: Library) -> Option<&'static Api> {
    API[library.index()].get()
}

/// Whether the host device is removed. The runtime is then not called: its
/// frame generation makes objects of the device, which a removed device
/// does not make, and calls them through the null it was given.
pub fn device_removed() -> bool {
    crate::descriptor::host::device_removed().is_some()
}

/// A [`BackendDx12`] for the host device; `None` before the device is made.
pub fn backend() -> Option<BackendDx12> {
    let host = host::host()?;
    Some(BackendDx12 {
        header: Header::new(CREATE_BACKEND_DX12),
        device: host.device.as_raw(),
    })
}

fn wide(contents: &str) -> Vec<u16> {
    contents.encode_utf16().chain(Some(0)).collect()
}

fn export(module: usize, name: &CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!(
            "the FidelityFX loader has no {}",
            name.to_string_lossy()
        )),
    }
}

/// The versions the runtime offers on the host device for an effect,
/// newest first as the runtime lists them: (id, name).
pub fn versions(library: Library, create_descriptor_type: u64) -> Vec<(u64, String)> {
    let (Some(api), Some(host)) = (api(library), host::host()) else {
        return Vec::new();
    };
    let mut total = 0u64;
    let mut get_versions = GetVersions {
        header: Header::new(QUERY_GET_VERSIONS),
        create_desc_type: create_descriptor_type,
        device: host.device.as_raw(),
        count: &mut total,
        ids: ptr::null_mut(),
        names: ptr::null_mut(),
    };
    // SAFETY: the runtime's query with no context; it writes the count.
    if unsafe { (api.query)(ptr::null_mut(), &mut get_versions.header) } != OK || total == 0 {
        return Vec::new();
    }
    let mut ids = vec![0u64; total as usize];
    let mut names = vec![std::ptr::null::<u8>(); total as usize];
    get_versions.ids = ids.as_mut_ptr();
    get_versions.names = names.as_mut_ptr();
    // SAFETY: arrays of `count` entries, as the first call said.
    if unsafe { (api.query)(ptr::null_mut(), &mut get_versions.header) } != OK {
        return Vec::new();
    }
    ids.iter()
        .zip(&names)
        .take(total as usize)
        .map(|(&identifier, &name)| {
            let contents = if name.is_null() {
                String::from("?")
            } else {
                // SAFETY: a terminated string the runtime keeps.
                unsafe { CStr::from_ptr(name.cast()) }
                    .to_string_lossy()
                    .into_owned()
            };
            (identifier, contents)
        })
        .collect()
}

/// The providers to try making an effect with, in order: the one asked for
/// (`None`: the runtime's own pick), then the runtime's pick, then each 3.x
/// it offers (FSR 3.1 runs on every card: where a newer one is listed and
/// then refused, the effect still comes up).
pub(crate) fn attempts(offered: &[(u64, String)], requested: Option<u64>) -> Vec<Option<u64>> {
    let mut order = vec![requested];
    if requested.is_some() {
        order.push(None);
    }
    order.extend(
        offered
            .iter()
            .filter(|(identifier, name)| name.starts_with("3.") && requested != Some(*identifier))
            .map(|(identifier, _)| Some(*identifier)),
    );
    order
}

/// The version a made context runs, as the runtime names it.
pub fn provider(library: Library, context: &mut Context) -> Option<String> {
    let api = api(library)?;
    let mut provider_version = ProviderVersion {
        header: Header::new(QUERY_GET_PROVIDER_VERSION),
        id: 0,
        name: ptr::null(),
    };
    // SAFETY: a context the runtime made; it writes the name's pointer.
    if unsafe { (api.query)(context, &mut provider_version.header) } != OK
        || provider_version.name.is_null()
    {
        return None;
    }
    // SAFETY: a terminated string the runtime keeps.
    Some(
        unsafe { CStr::from_ptr(provider_version.name.cast()) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// Loads a runtime once the host device is made: AMD's from
/// `VELO_FSR_PATH`, DittoSR's from `VELO_DITTOSR_PATH` (else `dittosr\`
/// beside `velo.exe`). Ok: the line to print, with the versions offered on
/// this device; Err: why it is not there. Calling again returns the first
/// answer.
pub fn prepare(library: Library) -> Result<String, String> {
    static ANSWER: [OnceLock<Result<String, String>>; 2] = [const { OnceLock::new() }; 2];
    ANSWER[library.index()]
        .get_or_init(|| load(library))
        .clone()
}

/// Resolves `<exe_dir>\<dir_name>` as a fallback folder beside `velo.exe`.
fn beside_exe(folder_name: &str) -> Result<String, String> {
    let exe = env::current_exe()
        .map_err(|error| format!("the executable's folder is not known ({error})"))?;
    let beside = exe
        .parent()
        .map(|item| item.join(folder_name))
        .ok_or("the executable has no folder")?;
    Ok(beside.display().to_string())
}

/// The DLL to load for `library`, or why there is none to look for.
fn library_path(library: Library) -> Result<String, String> {
    let named = |variable: &str| {
        env::var(variable)
            .ok()
            .filter(|item| !item.trim().is_empty())
    };
    match library {
        Library::Amd => {
            let folder = match named("VELO_FSR_PATH") {
                Some(folder) => folder,
                None => beside_exe("fsr")?,
            };
            let dll = format!(
                r"{}\amd_fidelityfx_loader_dx12.dll",
                folder.trim_end_matches(['\\', '/'])
            );
            if named("VELO_FSR_PATH").is_none() && !Path::new(&dll).is_file() {
                return Err(
                    "VELO_FSR_PATH unset (and no fsr\\ folder beside the executable)".to_owned(),
                );
            }
            Ok(dll)
        }
        Library::Ditto => {
            let folder = match named("VELO_DITTOSR_PATH") {
                Some(folder) => folder,
                None => beside_exe("dittosr")?,
            };
            Ok(format!(
                r"{}\amd_fidelityfx_dx12.dll",
                folder.trim_end_matches(['\\', '/'])
            ))
        }
    }
}

fn load(library: Library) -> Result<String, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };
    host::host().ok_or("no host D3D12 device")?;
    let file_path = library_path(library)?;
    if !Path::new(&file_path).is_file() {
        return Err(format!("no {file_path}"));
    }
    let w = wide(&file_path);
    // SAFETY: a terminated path. The altered search finds the effect
    // libraries the loader loads from its own folder.
    let module =
        unsafe { LoadLibraryExW(w.as_ptr(), ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    if module.is_null() {
        return Err(format!("{file_path} could not be loaded"));
    }
    let module = module as usize;
    let (create, destroy, configure, query, dispatch) = (
        export(module, c"ffxCreateContext")?,
        export(module, c"ffxDestroyContext")?,
        export(module, c"ffxConfigure")?,
        export(module, c"ffxQuery")?,
        export(module, c"ffxDispatch")?,
    );
    // SAFETY: the loader's exports, of these signatures (`ffx_api.h`).
    let api = unsafe {
        Api {
            create: mem::transmute::<usize, Create>(create),
            destroy: mem::transmute::<usize, Destroy>(destroy),
            configure: mem::transmute::<usize, Configure>(configure),
            query: mem::transmute::<usize, Query>(query),
            dispatch: mem::transmute::<usize, Dispatch>(dispatch),
        }
    };
    let _ = API[library.index()].set(api);
    let names = |category| {
        let texts: Vec<String> = versions(library, category)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        if texts.is_empty() {
            "none".to_owned()
        } else {
            texts.join(", ")
        }
    };
    let upscaler = names(CREATE_UPSCALE);
    match library {
        Library::Amd => {
            let framegeneration = names(CREATE_FRAMEGENERATION);
            Ok(format!(
                "FidelityFX loader {file_path}; upscaler versions {upscaler}; frame generation versions {framegeneration}"
            ))
        }
        // (DittoSR lists no frame generation versions: its own context is
        // made where its ini has `frame_gen=1`.)
        Library::Ditto => Ok(format!("DittoSR {file_path}; upscaler versions {upscaler}")),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        STATE_COMPUTE_READ, STATE_PIXEL_COMPUTE_READ, STATE_UNORDERED_ACCESS, attempts,
        texture_legacy_state,
    };

    #[test]
    fn texture_legacy_state_validates_read_masks_and_single_write_states() {
        assert_eq!(texture_legacy_state(1 << 0), Some(0)); // COMMON
        assert_eq!(texture_legacy_state(STATE_UNORDERED_ACCESS), Some(0x8));
        assert_eq!(texture_legacy_state(STATE_COMPUTE_READ), Some(0x40));
        assert_eq!(texture_legacy_state(STATE_PIXEL_COMPUTE_READ), Some(0xC0));
        assert_eq!(
            texture_legacy_state(STATE_COMPUTE_READ | (1 << 4)),
            Some(0x840)
        );
        assert_eq!(texture_legacy_state(1 << 5), Some(0x400)); // copy dest
        assert_eq!(texture_legacy_state(1 << 8), Some(0x4)); // render target
        assert_eq!(texture_legacy_state(1 << 9), Some(0x10)); // depth

        // Reject empty, unsupported bits (indirect arg, unknown high bit), and mixed write+read.
        for bad in [
            0,
            1 << 6,
            1 << 7,
            0x8000_0004,
            STATE_UNORDERED_ACCESS | STATE_COMPUTE_READ,
            (1 << 0) | STATE_COMPUTE_READ,
        ] {
            assert_eq!(texture_legacy_state(bad), None, "state={bad:#x}");
        }
    }

    #[test]
    fn attempts_falls_back_from_default_or_asked_to_3x_providers() {
        let offered = vec![
            (0x400, "4.0.2".to_owned()),
            (0x314, "3.1.4".to_owned()),
            (0x310, "3.1.0".to_owned()),
        ];
        assert_eq!(
            attempts(&offered, None),
            vec![None, Some(0x314), Some(0x310)]
        );
        assert_eq!(
            attempts(&offered, Some(0x400)),
            vec![Some(0x400), None, Some(0x314), Some(0x310)]
        );
        assert_eq!(
            attempts(&offered, Some(0x314)),
            vec![Some(0x314), None, Some(0x310)]
        );
        assert_eq!(attempts(&[], None), vec![None]);
    }
}
