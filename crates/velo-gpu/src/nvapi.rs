//! NVIDIA NVAPI shared loader, CPU-Visible VRAM (CVV) heaps, and D3D12 out-of-band queue helpers.
//!
//! `D3D12_FEATURE_DATA_D3D12_OPTIONS16::GPUUploadHeapSupported` requires WDDM 3.2 (Windows 11 24H2)
//! on Ampere+ (RTX 30/40/50), so Windows 10 and pre-24H2 Windows 11 systems with Resizable BAR
//! (> 256 MiB BAR1) report `GPUUploadHeapSupported = false`. NVAPI CVV (`NvAPI_D3D12_CreateHeap2`
//! with `NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM = 1`, available since driver R465) provides an
//! independent CPU-visible VRAM path once local VRAM placement of `CUSTOM + WRITE_COMBINE + UAV`
//! is verified against BAR1 / DXGI local segment deltas.
//!
//! Opt-in via the F10 menu (`nvapi_cvv = on` in `settings.ini`, takes effect on next start) or
//! `VELO_CVV=1` (off by default).

use crate::descriptor::host::HostHeap;
use crate::host;
use crate::perf_flags;
use std::env;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::mem;
use std::mem::ManuallyDrop;
use std::ptr;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use velo_shader::emit::ROOT_CBV_SPACE;
use velo_shader::emit::sites::SLOT_INSTANCES;
use velo_shader::emit::sites::SLOT_POOL;
use velo_shader::emit::sites::SLOT_RTAS;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

use windows::Win32::Foundation::{CloseHandle, E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{GUID, Interface, PCSTR, w};

pub(crate) use velo_shader::emit::sites::{
    NVAPI_REGISTER as NVAPI_EXTN_REGISTER, NVAPI_SPACE as NVAPI_EXTN_SPACE,
};
pub(crate) const NVAPI_BUILD_FLAG_ALLOW_DATA_ACCESS_EX: u32 = 0x200;

/// Function IDs from NVIDIA's `nvapi_interface.h`.
pub(crate) const ID_INITIALIZE: u32 = 0x0150_E828;
pub(crate) const ID_QUERY_CPU_VISIBLE_VIDMEM: u32 = 0x2632_2BC3;
pub(crate) const ID_CREATE_HEAP2: u32 = 0x924B_E9D6;
pub(crate) const ID_NOTIFY_OUT_OF_BAND_COMMAND_QUEUE: u32 = 0x03D6_E8CB;
pub(crate) const ID_SET_ASYNC_FRAME_MARKER: u32 = 0x13C9_8F73;
pub(crate) const ID_GET_LATENCY: u32 = 0x1A58_7F9C;
pub(crate) const ID_GET_SLEEP_STATUS: u32 = 0xAEF9_6CA1;

/// `NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM` from `nvapi.h`.
const NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM: u32 = 1;

/// Stock non-ReBAR cards report 200-256 MiB of CVV; only treat CVV as a
/// Resizable-BAR-class mapped VRAM pool when the aperture exceeds 256 MiB.
pub(crate) const MIN_EXPANDED_BAR_BYTES: u64 = 256 << 20;

/// Keep at least 32 MiB of BAR1 headroom so `CreateHeap2` falls back cleanly before BAR1 exhaustion.
pub(crate) const MIN_BAR1_RESERVE_BYTES: u64 = 32 << 20;

/// Probe allocation size (4 MiB, matching `directslab` slab size and exceeding 2 MiB UMD page chunks)
/// used to prove `CUSTOM + WRITE_COMBINE + L0 + UAV` actually lands in local VRAM.
pub(crate) const CVV_VERIFY_PROBE_BYTES: u64 = 4 << 20;

/// Remaining tracked BAR1 `free` budget in bytes (decremented on `CreateHeap2`, re-synced on low watermark).
static BAR1_FREE_BYTES: AtomicU64 = AtomicU64::new(0);

/// Whether `BAR1_FREE_BYTES` has been seeded from `NvAPI_D3D12_QueryCpuVisibleVidmem`.
static BAR1_BUDGET_SEEDED: AtomicBool = AtomicBool::new(false);

/// Whether CVV was requested via `settings.ini` / F10 (`nvapi_cvv = on`) at boot.
static ASKED: AtomicBool = AtomicBool::new(false);

/// Live status line for the F10 settings menu.
static STATUS: Mutex<Option<String>> = Mutex::new(None);

/// `NV_OUT_OF_BAND_CQ_TYPE` from `nvapi.h`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum OutOfBandQueue {
    Render = 0,
    Present = 1,
    Ignore = 2,
    RenderPresent = 3,
    ExplicitCopy = 4,
}

/// Sets whether NVAPI CVV is requested for this run (called by `velo-hle::settings::load`
/// before D3D12 device initialization). Off by default.
pub fn ask(enabled: bool) {
    ASKED.store(enabled, Ordering::Relaxed);
}

/// Records the probed mapped-card-memory backend status for the F10 menu.
pub(crate) fn note_status(contents: impl Into<String>) {
    *STATUS.lock().unwrap_or_else(|error| error.into_inner()) = Some(contents.into());
}

/// Current CVV status line shown in the F10 menu.
pub fn status() -> String {
    if let Some(this_status) = STATUS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
    {
        return this_status.clone();
    }
    if cvv_asked() {
        "enabled (awaiting GPU probe)".to_owned()
    } else {
        "off (default)".to_owned()
    }
}

/// `NV_HEAP_PARAMS_V1` from `nvapi.h`.
#[repr(C)]
struct NvHeapParams {
    version: u32,
    nv_heap_flags: u32,
}

/// `MAKE_NVAPI_VERSION(NV_HEAP_PARAMS_V1, 1)`.
const NV_HEAP_PARAMS_VER1: u32 = (size_of::<NvHeapParams>() as u32) | (1 << 16);

const _: () = assert!(size_of::<NvHeapParams>() == 8);
const _: () = assert!(NV_HEAP_PARAMS_VER1 == 0x0001_0008);

type QueryInterfaceFn = unsafe extern "C" fn(u32) -> *mut c_void;
type InitializeFn = unsafe extern "C" fn() -> i32;
type QueryCvvFn = unsafe extern "C" fn(*mut c_void, *mut u64, *mut u64) -> i32;
type CreateHeap2Fn = unsafe extern "C" fn(
    *mut c_void,
    *const D3D12_HEAP_DESC,
    *const NvHeapParams,
    *const GUID,
    *mut *mut c_void,
) -> i32;
type NotifyOobQueueFn = unsafe extern "C" fn(*mut c_void, u32) -> i32;

struct Core {
    query_interface: QueryInterfaceFn,
}

struct CvvApi {
    query_cvv: QueryCvvFn,
    create_heap2: CreateHeap2Fn,
}

fn parse_env_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

pub(crate) fn cvv_asked() -> bool {
    if let Ok(v) = env::var("VELO_CVV")
        && let Some(parsed) = parse_env_bool(&v)
    {
        return parsed;
    }
    ASKED.load(Ordering::Relaxed)
}

/// Dynamically load `nvapi64.dll` strictly from `System32` (`LOAD_LIBRARY_SEARCH_SYSTEM32`)
/// and invoke `NvAPI_Initialize` once per process. The module handle stays loaded for the
/// lifetime of the process.
fn core() -> Result<&'static Core, &'static str> {
    static CORE: OnceLock<Result<Core, String>> = OnceLock::new();
    CORE.get_or_init(|| {
        // SAFETY: `LoadLibraryExW` with `LOAD_LIBRARY_SEARCH_SYSTEM32` and a static wide literal;
        // `GetProcAddress` with a NUL-terminated C literal. Function pointers are checked for null
        // before transmuting to NVIDIA's published C ABI signatures.
        unsafe {
            let Ok(library) = LoadLibraryExW(w!("nvapi64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            else {
                return Err("no nvapi64.dll: the card's driver is not NVIDIA's".to_owned());
            };
            let Some(qi_raw) = GetProcAddress(
                library,
                PCSTR::from_raw(c"nvapi_QueryInterface".as_ptr().cast()),
            ) else {
                return Err("nvapi64.dll has no nvapi_QueryInterface".to_owned());
            };
            let query_interface =
                mem::transmute::<unsafe extern "system" fn() -> isize, QueryInterfaceFn>(qi_raw);
            let initial_raw = query_interface(ID_INITIALIZE);
            if initial_raw.is_null() {
                return Err("NVAPI has no NvAPI_Initialize".to_owned());
            }
            let initial = mem::transmute::<*mut c_void, InitializeFn>(initial_raw);
            let status = initial();
            if status != 0 {
                return Err(format!("NvAPI_Initialize: status {status}"));
            }
            Ok(Core { query_interface })
        }
    })
    .as_ref()
    .map_err(String::as_str)
}

/// Ensures `nvapi64.dll` is loaded from `System32` and `NvAPI_Initialize` succeeded.
pub(crate) fn ensure_initialized() -> Result<(), String> {
    core().map(|_| ()).map_err(str::to_owned)
}

/// Shared `LOAD_LIBRARY_SEARCH_SYSTEM32`-pinned `nvapi_QueryInterface` resolver with
/// `NvAPI_Initialize` cached once in a `OnceLock`.
pub fn query_interface(identifier: u32) -> Option<*const c_void> {
    let core = core().ok()?;
    // SAFETY: `nvapi_QueryInterface` takes a 32-bit interface ID and returns a static function pointer or null.
    let pointer = unsafe { (core.query_interface)(identifier) };
    (!pointer.is_null()).then_some(pointer.cast_const())
}

/// Tags a D3D12 command queue via `NvAPI_D3D12_NotifyOutOfBandCommandQueue` (`0x03d6e8cb`).
/// Returns `Some(status)` when NVAPI is present and exports the entry point, or `None` on
/// non-NVIDIA / pre-R520 / Wine configurations without the entry point.
pub fn notify_out_of_band_queue(queue: &ID3D12CommandQueue, kind: OutOfBandQueue) -> Option<i32> {
    static NOTIFY: OnceLock<Option<NotifyOobQueueFn>> = OnceLock::new();
    let notify = (*NOTIFY.get_or_init(|| {
        let pointer = query_interface(ID_NOTIFY_OUT_OF_BAND_COMMAND_QUEUE)?;
        // SAFETY: `0x03d6e8cb` is `NvAPI_D3D12_NotifyOutOfBandCommandQueue(ID3D12CommandQueue*, NV_OUT_OF_BAND_CQ_TYPE)`.
        Some(unsafe { mem::transmute::<*const c_void, NotifyOobQueueFn>(pointer) })
    }))?;
    // SAFETY: `queue.as_raw()` is a live `ID3D12CommandQueue` pointer.
    let status = unsafe { notify(queue.as_raw(), kind as u32) };
    if status != 0 {
        tracing::debug!(status, kind = ?kind, "NvAPI_D3D12_NotifyOutOfBandCommandQueue failed");
    }
    Some(status)
}

#[repr(C)]
#[derive(Clone, Copy)]
union NvGeometryDescExData {
    triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC,
    aabbs: D3D12_RAYTRACING_GEOMETRY_AABBS_DESC,
    raw: [u8; 240],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvGeometryDescEx {
    geom_type: u32,
    flags: u32,
    data: NvGeometryDescExData,
}

const _: () = assert!(size_of::<NvGeometryDescEx>() == 248);

#[repr(C)]
#[derive(Clone, Copy)]
struct NvBuildRtasInputsEx {
    ty: i32,
    flags: u32,
    num_descs: u32,
    descs_layout: i32,
    geometry_desc_stride_in_bytes: u32,
    descs_or_instances: u64,
}

#[repr(C)]
struct NvGetPrebuildExParams {
    version: u32,
    p_desc: *const NvBuildRtasInputsEx,
    p_info: *mut D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
}

const NV_GET_PREBUILD_EX_VER1: u32 = (size_of::<NvGetPrebuildExParams>() as u32) | (1 << 16);

const _: () = assert!(size_of::<NvBuildRtasInputsEx>() == 32);
const _: () = assert!(size_of::<NvGetPrebuildExParams>() == 24);
const _: () = assert!(NV_GET_PREBUILD_EX_VER1 == 0x0001_0018);

#[repr(C)]
#[derive(Clone, Copy)]
struct NvBuildRtasDescEx {
    dest: u64,
    inputs: NvBuildRtasInputsEx,
    source: u64,
    scratch: u64,
}

const _: () = assert!(size_of::<NvBuildRtasDescEx>() == 56);

#[repr(C)]
struct NvBuildRtasExParams {
    version: u32,
    p_desc: *const NvBuildRtasDescEx,
    num_postbuild_info_descs: u32,
    p_postbuild_info_descs: *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC,
}

const NV_BUILD_RTAS_EX_VER1: u32 = (size_of::<NvBuildRtasExParams>() as u32) | (1 << 16);
const _: () = assert!(size_of::<NvBuildRtasExParams>() == 32);
const _: () = assert!(NV_BUILD_RTAS_EX_VER1 == 0x0001_0020);

#[repr(C)]
#[derive(Clone, Copy)]
struct RtInstanceDesc {
    transform: [[f32; 4]; 3],
    id_and_mask: u32,
    contrib_and_flags: u32,
    accel: u64,
}

type IsOpSupportedFn = unsafe extern "C" fn(*mut c_void, u32, *mut u8) -> i32;
type SetSlotSpaceFn = unsafe extern "C" fn(*mut c_void, u32, u32) -> i32;
type GetPrebuildExFn = unsafe extern "C" fn(*mut c_void, *mut NvGetPrebuildExParams) -> i32;
type BuildRtasExFn = unsafe extern "C" fn(*mut c_void, *const NvBuildRtasExParams) -> i32;

struct RtApi {
    local: SetSlotSpaceFn,
    op_supported: Option<IsOpSupportedFn>,
    prebuild: GetPrebuildExFn,
    build: BuildRtasExFn,
}

fn rt_api() -> Option<&'static RtApi> {
    static RT: OnceLock<Option<RtApi>> = OnceLock::new();
    RT.get_or_init(|| {
        // SAFETY: each ID names the published signature, and query_interface
        // retains the supplying module and rejects null functions.
        unsafe {
            Some(RtApi {
                local: mem::transmute::<*const c_void, SetSlotSpaceFn>(query_interface(
                    0x43d8_67c0,
                )?),
                op_supported: query_interface(0x3dfa_cec8)
                    .map(|item| mem::transmute::<*const c_void, IsOpSupportedFn>(item)),
                prebuild: mem::transmute::<*const c_void, GetPrebuildExFn>(query_interface(
                    0x8d02_5b77,
                )?),
                build: mem::transmute::<*const c_void, BuildRtasExFn>(query_interface(
                    0xe24e_ad45,
                )?),
            })
        }
    })
    .as_ref()
}

pub(crate) struct ExtnSlotGuard<'a> {
    device: &'a ID3D12Device,
    local: SetSlotSpaceFn,
    // The slot must be reset on its creating thread.
    _thread: PhantomData<Rc<()>>,
}

impl Drop for ExtnSlotGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: the registration and its device remain live on this thread.
        unsafe { (self.local)(self.device.as_raw(), u32::MAX, 0) };
    }
}

pub(crate) fn enter_extn_slot_space(
    device: &ID3D12Device,
    register: u32,
    space: u32,
) -> windows::core::Result<ExtnSlotGuard<'_>> {
    let local = rt_api().ok_or(E_FAIL)?.local;
    // SAFETY: the caller holds this device for the duration of PSO creation.
    if unsafe { local(device.as_raw(), register, space) } != 0 {
        return Err(E_FAIL.into());
    }
    Ok(ExtnSlotGuard {
        device,
        local,
        _thread: PhantomData,
    })
}

fn convert_geometry_desc(descriptor: &D3D12_RAYTRACING_GEOMETRY_DESC) -> NvGeometryDescEx {
    let mut record = NvGeometryDescEx {
        geom_type: descriptor.Type.0 as u32,
        flags: descriptor.Flags.0 as u32,
        data: NvGeometryDescExData { raw: [0; 240] },
    };
    if descriptor.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
        // SAFETY: checked `g.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES`.
        record.data.triangles = unsafe { descriptor.Anonymous.Triangles };
    } else if descriptor.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS {
        // SAFETY: checked `g.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS`.
        record.data.aabbs = unsafe { descriptor.Anonymous.AABBs };
    }
    record
}

fn with_nv_geometries<R>(
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    callback: impl FnOnce(&[NvGeometryDescEx]) -> R,
) -> R {
    if geometries.len() <= 4 {
        let mut stack = [NvGeometryDescEx {
            geom_type: 0,
            flags: 0,
            data: NvGeometryDescExData { raw: [0; 240] },
        }; 4];
        for (target, source) in stack.iter_mut().zip(geometries) {
            *target = convert_geometry_desc(source);
        }
        callback(&stack[..geometries.len()])
    } else {
        let heap: Vec<NvGeometryDescEx> = geometries.iter().map(convert_geometry_desc).collect();
        callback(&heap)
    }
}

/// Queries bottom-level acceleration structure prebuild info via
/// `NvAPI_D3D12_GetRaytracingAccelerationStructurePrebuildInfoEx` with `ALLOW_DATA_ACCESS_EX`.
pub(crate) fn prebuild_blas_ex(
    device: &ID3D12Device5,
    flag_bits: u32,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    details: &mut D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
) -> bool {
    // DXR requires a single geometry type per BLAS. Only homogeneous
    // triangle inputs may use the triangle data-access extension.
    if geometries.is_empty()
        || geometries
            .iter()
            .any(|geometry| geometry.Type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES)
    {
        return false;
    }
    let Some(prebuild_ex) = rt_api().map(|nv| nv.prebuild) else {
        return false;
    };
    with_nv_geometries(geometries, |nv_geoms| {
        let nv_inputs = NvBuildRtasInputsEx {
            ty: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL.0,
            flags: flag_bits | NVAPI_BUILD_FLAG_ALLOW_DATA_ACCESS_EX,
            num_descs: nv_geoms.len() as u32,
            descs_layout: D3D12_ELEMENTS_LAYOUT_ARRAY.0,
            geometry_desc_stride_in_bytes: size_of::<NvGeometryDescEx>() as u32,
            descs_or_instances: if nv_geoms.is_empty() {
                0
            } else {
                nv_geoms.as_ptr() as u64
            },
        };
        let mut parameters = NvGetPrebuildExParams {
            version: NV_GET_PREBUILD_EX_VER1,
            p_desc: &raw const nv_inputs,
            p_info: details as *mut _,
        };
        // SAFETY: `device` is a live `ID3D12Device5` (derived from `ID3D12Device`); `nv_geoms`,
        // `nv_inputs`, `params`, and `info` all outlive the call.
        unsafe { prebuild_ex(device.as_raw(), &raw mut parameters) == 0 }
    })
}

/// Records a bottom-level acceleration structure build via
/// `NvAPI_D3D12_BuildRaytracingAccelerationStructureEx` with `ALLOW_DATA_ACCESS_EX`, reading the
/// geometry descriptors directly from `desc.Inputs` (`ARRAY` or `ARRAY_OF_POINTERS`).
pub(crate) fn build_blas_ex(
    list4: &ID3D12GraphicsCommandList4,
    descriptor: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    postbuild: Option<&D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC>,
) -> bool {
    let Some(build_ex) = rt_api().map(|nv| nv.build) else {
        return false;
    };
    if descriptor.Inputs.Type != D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL {
        return false;
    }
    let total = descriptor.Inputs.NumDescs as usize;
    let invoke = |nv_geoms: &[NvGeometryDescEx]| -> bool {
        if nv_geoms.is_empty()
            || nv_geoms.iter().any(|nv_geom| {
                nv_geom.geom_type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES.0 as u32
            })
        {
            return false;
        }
        let nv_inputs = NvBuildRtasInputsEx {
            ty: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL.0,
            flags: (descriptor.Inputs.Flags.0 as u32) | NVAPI_BUILD_FLAG_ALLOW_DATA_ACCESS_EX,
            num_descs: nv_geoms.len() as u32,
            descs_layout: D3D12_ELEMENTS_LAYOUT_ARRAY.0,
            geometry_desc_stride_in_bytes: size_of::<NvGeometryDescEx>() as u32,
            descs_or_instances: if nv_geoms.is_empty() {
                0
            } else {
                nv_geoms.as_ptr() as u64
            },
        };
        let descriptor_ex = NvBuildRtasDescEx {
            dest: descriptor.DestAccelerationStructureData,
            inputs: nv_inputs,
            source: descriptor.SourceAccelerationStructureData,
            scratch: descriptor.ScratchAccelerationStructureData,
        };
        let (number_post, p_post) = match postbuild {
            Some(this_postbuild) => (1u32, this_postbuild as *const _),
            None => (0u32, null()),
        };
        let parameters = NvBuildRtasExParams {
            version: NV_BUILD_RTAS_EX_VER1,
            p_desc: &raw const descriptor_ex,
            num_postbuild_info_descs: number_post,
            p_postbuild_info_descs: p_post,
        };
        // SAFETY: `list` is an open `ID3D12GraphicsCommandList4` (derived from
        // `ID3D12GraphicsCommandList`); all descriptor arrays and structs outlive the call.
        unsafe { build_ex(list4.as_raw(), &raw const parameters) == 0 }
    };
    if total == 0 {
        return invoke(&[]);
    }
    if descriptor.Inputs.DescsLayout == D3D12_ELEMENTS_LAYOUT_ARRAY {
        // SAFETY: `desc.Inputs` is a valid bottom-level ARRAY description of `count` elements.
        let pointer = unsafe { descriptor.Inputs.Anonymous.pGeometryDescs };
        if pointer.is_null() {
            return false;
        }
        // SAFETY: caller guarantees `pGeometryDescs` points to `count` initialized geometry descs.
        let geoms = unsafe { slice::from_raw_parts(pointer, total) };
        with_nv_geometries(geoms, invoke)
    } else if descriptor.Inputs.DescsLayout == D3D12_ELEMENTS_LAYOUT_ARRAY_OF_POINTERS {
        // SAFETY: `desc.Inputs` is a valid bottom-level ARRAY_OF_POINTERS description.
        let pointers = unsafe { descriptor.Inputs.Anonymous.ppGeometryDescs };
        if pointers.is_null() {
            return false;
        }
        // SAFETY: caller guarantees `ppGeometryDescs` points to `count` valid geometry pointers.
        let slice = unsafe { slice::from_raw_parts(pointers, total) };
        let mut heap = Vec::with_capacity(total);
        for &item in slice {
            if item.is_null() {
                return false;
            }
            // SAFETY: non-null entry in `ppGeometryDescs`.
            heap.push(convert_geometry_desc(unsafe { &*item }));
        }
        invoke(&heap)
    } else {
        false
    }
}

/// Result of one `cs_6_5` NVAPI `op97`/`op98` triangle-vertex probe ray against a live TLAS.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NvapiTriReadback {
    pub(crate) hit: bool,
    pub(crate) primitive_index: u32,
    pub(crate) candidate_seen: bool,
    pub(crate) committed_vertices: [[f32; 3]; 3],
    pub(crate) candidate_vertices: [[f32; 3]; 3],
}

/// Signals `fence` to 1 on `queue` and waits for completion before returning, falling back to
/// polling `GetCompletedValue` if `SetEventOnCompletion` fails so GPU resources are never dropped
/// in flight.
unsafe fn wait_fence(
    queue: &ID3D12CommandQueue,
    fence: &ID3D12Fence,
    event: HANDLE,
) -> Result<(), String> {
    // SAFETY: caller ensures `queue`, `fence`, and `event` are live D3D12/Win32 handles.
    unsafe {
        queue
            .Signal(fence, 1)
            .map_err(|error| format!("Signal: {error}"))?;
        if fence.GetCompletedValue() >= 1 {
            return Ok(());
        }
        if fence.SetEventOnCompletion(1, event).is_ok() {
            WaitForSingleObject(event, INFINITE);
        } else {
            while fence.GetCompletedValue() < 1 {
                thread::yield_now();
            }
        }
        Ok(())
    }
}

struct EventGuard(HANDLE);

impl Drop for EventGuard {
    fn drop(&mut self) {
        // SAFETY: owns a live Win32 event handle returned by `CreateEventW`.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn decode_b64(source: &str) -> Vec<u8> {
    let value = |number: u8| -> u8 {
        match number {
            b'A'..=b'Z' => number - b'A',
            b'a'..=b'z' => number - b'a' + 26,
            b'0'..=b'9' => number - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        }
    };
    let raw_bytes = source.as_bytes();
    let mut output = Vec::with_capacity((raw_bytes.len() * 3) / 4);
    for chunk in raw_bytes.chunks_exact(4) {
        let value_result = value(chunk[0]);
        let result = value(chunk[1]);
        let outcome = value(chunk[2]);
        let d = value(chunk[3]);
        output.push((value_result << 2) | (result >> 4));
        if chunk[2] != b'=' {
            output.push((result << 4) | (outcome >> 2));
        }
        if chunk[3] != b'=' {
            output.push((outcome << 6) | d);
        }
    }
    output
}

const NVAPI_OP98_PROBE_DXIL_B64: &str = concat!(
    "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",
    "tMQ87MQsgYIAAAAAAAAAAA==",
);

fn probe_dxil() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| decode_b64(NVAPI_OP98_PROBE_DXIL_B64))
}

fn create_probe_buffer(
    device: &ID3D12Device,
    heap_type: D3D12_HEAP_TYPE,
    size: u64,
    flag_bits: D3D12_RESOURCE_FLAGS,
    current_state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: heap_type,
        ..Default::default()
    };
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: size.max(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flag_bits,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: `heap`, `desc`, and `res` are valid for the duration of the call.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &descriptor,
            current_state,
            None,
            &mut resource,
        )
    }
    .map_err(|error| format!("CreateCommittedResource: {error}"))?;
    resource.ok_or_else(|| "CreateCommittedResource returned null".to_owned())
}

fn create_probe_pso(
    device: &ID3D12Device,
    test_setup: Option<&[u8]>,
    pool: bool,
) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
    let (register, tlas, space) = if test_setup.is_some() {
        (NVAPI_EXTN_REGISTER, u32::from(SLOT_RTAS), ROOT_CBV_SPACE)
    } else {
        (0, 0, 0)
    };
    let span = [D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 1,
        BaseShaderRegister: register,
        RegisterSpace: NVAPI_EXTN_SPACE,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let mut parameters = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: tlas,
                    RegisterSpace: space,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 1,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 0,
                    RegisterSpace: space,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 1,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: span.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    if pool {
        // The matched portable fixture reads the instance offsets and positions from the SM 6.6 root UAVs.
        for (index, slot) in [(1, SLOT_INSTANCES), (3, SLOT_POOL)] {
            parameters[index] = D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: u32::from(slot),
                        RegisterSpace: space,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            };
        }
    }
    let version = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    let mut blob: Option<ID3DBlob> = None;
    // SAFETY: `ver` and all referenced parameter arrays outlive serialization.
    unsafe { D3D12SerializeVersionedRootSignature(&version, &mut blob, None) }
        .map_err(|error| format!("D3D12SerializeVersionedRootSignature: {error}"))?;
    let blob = blob.ok_or_else(|| "serialized root signature blob missing".to_owned())?;
    // SAFETY: `blob` owns the serialized root signature bytes until dropped.
    let rs_bytes = unsafe {
        slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    // SAFETY: `rs_bytes` is a valid serialized root signature.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, rs_bytes) }
        .map_err(|error| format!("CreateRootSignature: {error}"))?;

    let dxil = test_setup.unwrap_or_else(|| probe_dxil());
    let pso_descriptor = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: borrowed COM pointer; `root` outlives `CreateComputePipelineState`.
        pRootSignature: unsafe { mem::transmute_copy(&root) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: dxil.as_ptr().cast(),
            BytecodeLength: dxil.len(),
        },
        ..Default::default()
    };
    let _guard = (!pool)
        .then(|| enter_extn_slot_space(device, register, NVAPI_EXTN_SPACE))
        .transpose()
        .map_err(|error| format!("enter_extn_slot_space: {error}"))?;
    // SAFETY: `pso_desc`, `root`, and `dxil` outlive the call; `_guard` resets the NVAPI slot.
    let pipeline_state: ID3D12PipelineState =
        unsafe { device.CreateComputePipelineState(&pso_descriptor) }
            .map_err(|error| format!("CreateComputePipelineState: {error}"))?;
    Ok((root, pipeline_state))
}

/// Runs the embedded `cs_6_5` NVAPI `op97`/`op98` 1-thread probe against a live TLAS virtual
/// address on `device`, returning hit status and raw IEEE-754 triangle vertex positions.
pub(crate) fn run_op98_probe_on_tlas(
    device: &ID3D12Device,
    tlas_va: u64,
    ray_origin: [f32; 3],
    ray_folder: [f32; 3],
    test_setup: Option<&[u8]>,
    pool_views: Option<[u64; 2]>,
) -> Result<NvapiTriReadback, String> {
    let (root, pipeline_state) = create_probe_pso(device, test_setup, pool_views.is_some())?;

    // SAFETY: self-contained temporary compute queue, allocator, list, heap, buffers, and fence.
    unsafe {
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                ..Default::default()
            })
            .map_err(|error| format!("CreateCommandQueue: {error}"))?;
        let allocation: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)
            .map_err(|error| format!("CreateCommandAllocator: {error}"))?;
        let list4: ID3D12GraphicsCommandList4 = device
            .CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_COMPUTE,
                &allocation,
                None::<&ID3D12PipelineState>,
            )
            .map_err(|error| format!("CreateCommandList: {error}"))?;
        let fence: ID3D12Fence = device
            .CreateFence(0, D3D12_FENCE_FLAG_NONE)
            .map_err(|error| format!("CreateFence: {error}"))?;
        let event = EventGuard(
            CreateEventW(None, false, false, None)
                .map_err(|error| format!("CreateEventW: {error}"))?,
        );

        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .map_err(|error| format!("CreateDescriptorHeap: {error}"))?;
        device.CreateUnorderedAccessView(
            None::<&ID3D12Resource>,
            None::<&ID3D12Resource>,
            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 1,
                        StructureByteStride: 256,
                        CounterOffsetInBytes: 0,
                        Flags: D3D12_BUFFER_UAV_FLAG_NONE,
                    },
                },
            }),
            heap.GetCPUDescriptorHandleForHeapStart(),
        );

        let ray_up = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            256,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let out_uav = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            256,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        let out_rb = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_READBACK,
            256,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;

        let ray_data: [f32; 8] = [
            ray_origin[0],
            ray_origin[1],
            ray_origin[2],
            0.001,
            ray_folder[0],
            ray_folder[1],
            ray_folder[2],
            100.0,
        ];
        let mut null_mut_result = null_mut();
        ray_up
            .Map(0, None, Some(&mut null_mut_result))
            .map_err(|error| format!("Map ray_up: {error}"))?;
        ptr::copy_nonoverlapping(ray_data.as_ptr(), null_mut_result.cast::<f32>(), 8);
        ray_up.Unmap(0, None);

        list4.SetDescriptorHeaps(&[Some(heap.clone())]);
        list4.SetComputeRootSignature(&root);
        list4.SetPipelineState(&pipeline_state);
        list4.SetComputeRootShaderResourceView(0, tlas_va);
        if let Some([instances, pool]) = pool_views {
            list4.SetComputeRootUnorderedAccessView(1, instances);
            list4.SetComputeRootUnorderedAccessView(3, pool);
        } else {
            list4.SetComputeRootShaderResourceView(1, ray_up.GetGPUVirtualAddress());
            let total = 1u32;
            list4.SetComputeRoot32BitConstants(3, 1, (&raw const total).cast(), 0);
        }
        list4.SetComputeRootUnorderedAccessView(2, out_uav.GetGPUVirtualAddress());
        list4.SetComputeRootDescriptorTable(4, heap.GetGPUDescriptorHandleForHeapStart());
        list4.Dispatch(1, 1, 1);

        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: mem::transmute_copy(&out_uav),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
        };
        list4.ResourceBarrier(&[barrier]);
        list4.CopyBufferRegion(&out_rb, 0, &out_uav, 0, 80);
        list4.Close().map_err(|error| format!("Close: {error}"))?;

        let command: ID3D12CommandList = list4
            .cast()
            .map_err(|error| format!("cast CommandList: {error}"))?;
        queue.ExecuteCommandLists(&[Some(command)]);
        wait_fence(&queue, &fence, event.0)?;

        let mut rp = null_mut();
        out_rb
            .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 80 }), Some(&mut rp))
            .map_err(|error| format!("Map out_rb: {error}"))?;
        let data_words = slice::from_raw_parts(rp.cast::<u32>(), 20);
        let data_word = data_words[0];
        let mut comm = [[0.0_f32; 3]; 3];
        let mut cand = [[0.0_f32; 3]; 3];
        for index in 0..3 {
            for this_index in 0..3 {
                comm[index][this_index] = f32::from_bits(data_words[1 + index * 3 + this_index]);
                cand[index][this_index] = f32::from_bits(data_words[10 + index * 3 + this_index]);
            }
        }
        out_rb.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));

        Ok(NvapiTriReadback {
            hit: (data_word & 0x8000_0000) != 0,
            primitive_index: data_word & 0xFFFF,
            candidate_seen: ((data_word >> 16) & 1) != 0,
            committed_vertices: comm,
            candidate_vertices: cand,
        })
    }
}

fn boot_self_test_rt_positions(device: &ID3D12Device) -> bool {
    let Some(nv) = rt_api() else { return false };
    if let Some(is_operation) = nv.op_supported {
        let mut op86_ok = 0u8;
        // SAFETY: `device.as_raw()` is a live `ID3D12Device`; `op86_ok` is a valid out byte.
        let status = unsafe { is_operation(device.as_raw(), 86, &raw mut op86_ok) };
        if status != 0 || op86_ok == 0 {
            tracing::info!(
                status,
                op86_ok,
                "host device: NVAPI shader extension op86 unavailable"
            );
            return false;
        }
    }
    let mut rt_opts = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: `rt_opts` matches `D3D12_FEATURE_D3D12_OPTIONS5`.
    let has_rt11 = unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS5,
                (&raw mut rt_opts).cast(),
                size_of_val(&rt_opts) as u32,
            )
            .is_ok()
    } && rt_opts.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0;
    if !has_rt11 {
        return false;
    }
    let Ok(device5) = device.cast::<ID3D12Device5>() else {
        return false;
    };

    let triangle: [[f32; 3]; 3] = [
        [2.1234567_f32, 0.11111111_f32, 1.4142135_f32],
        [2.9876542_f32, 0.22222222_f32, 1.7320508_f32],
        [2.5555556_f32, 0.9191919_f32, 1.618034_f32],
    ];

    let ok = (|| -> Result<bool, String> {
        let probe_buffer = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            256,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let instruction_up = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            256,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let blas = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            65536,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        )?;
        let tlas = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            65536,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        )?;
        let scratch = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            131072,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;

        // SAFETY: temporary upload buffers, BLAS/TLAS build, fence sync, and readback probe.
        unsafe {
            let mut null_mut_result = null_mut();
            probe_buffer
                .Map(0, None, Some(&mut null_mut_result))
                .map_err(|this_error| format!("Map vb: {this_error}"))?;
            ptr::copy_nonoverlapping(
                triangle.as_ptr().cast::<f32>(),
                null_mut_result.cast::<f32>(),
                9,
            );
            probe_buffer.Unmap(0, None);

            let instruction = RtInstanceDesc {
                transform: [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                ],
                id_and_mask: 0xFF << 24,
                contrib_and_flags: 0,
                accel: blas.GetGPUVirtualAddress(),
            };
            let mut ip = null_mut();
            instruction_up
                .Map(0, None, Some(&mut ip))
                .map_err(|this_error| format!("Map inst_up: {this_error}"))?;
            ptr::write(ip.cast::<RtInstanceDesc>(), instruction);
            instruction_up.Unmap(0, None);

            let geom = D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        Transform3x4: 0,
                        IndexFormat: DXGI_FORMAT_UNKNOWN,
                        VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                        IndexCount: 0,
                        VertexCount: 3,
                        IndexBuffer: 0,
                        VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                            StartAddress: probe_buffer.GetGPUVirtualAddress(),
                            StrideInBytes: 12,
                        },
                    },
                },
            };
            let build_flags =
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;
            let mut details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            if !prebuild_blas_ex(&device5, build_flags, slice::from_ref(&geom), &mut details)
                || details.ResultDataMaxSizeInBytes > 65536
                || details.ScratchDataSizeInBytes > 65536
            {
                return Ok(false);
            }

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    ..Default::default()
                })
                .map_err(|this_error| format!("CreateCommandQueue: {this_error}"))?;
            let allocation: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)
                .map_err(|this_error| format!("CreateCommandAllocator: {this_error}"))?;
            let list4: ID3D12GraphicsCommandList4 = device
                .CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    &allocation,
                    None::<&ID3D12PipelineState>,
                )
                .map_err(|this_error| format!("CreateCommandList: {this_error}"))?;
            let fence: ID3D12Fence = device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .map_err(|this_error| format!("CreateFence: {this_error}"))?;
            let event = EventGuard(
                CreateEventW(None, false, false, None)
                    .map_err(|this_error| format!("CreateEventW: {this_error}"))?,
            );

            let blas_descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: blas.GetGPUVirtualAddress(),
                Inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                    Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
                    Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
                    NumDescs: 1,
                    DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                    Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                        pGeometryDescs: &raw const geom,
                    },
                },
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
            };
            let tlas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
                Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
                NumDescs: 1,
                DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                    InstanceDescs: instruction_up.GetGPUVirtualAddress(),
                },
            };
            let mut tlas_details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            device5.GetRaytracingAccelerationStructurePrebuildInfo(&tlas_inputs, &mut tlas_details);
            if tlas_details.ResultDataMaxSizeInBytes > 65536
                || tlas_details.ScratchDataSizeInBytes > 65536
            {
                return Ok(false);
            }

            if !build_blas_ex(&list4, &blas_descriptor, None) {
                return Ok(false);
            }

            let uav_bar = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: mem::transmute_copy(&blas),
                    }),
                },
            };
            list4.ResourceBarrier(&[uav_bar]);

            let tdesc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: tlas.GetGPUVirtualAddress(),
                Inputs: tlas_inputs,
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress() + 65536,
            };
            list4.BuildRaytracingAccelerationStructure(&tdesc, None);
            list4
                .Close()
                .map_err(|this_error| format!("Close: {this_error}"))?;

            let command: ID3D12CommandList = list4
                .cast()
                .map_err(|this_error| format!("cast CommandList: {this_error}"))?;
            queue.ExecuteCommandLists(&[Some(command)]);
            wait_fence(&queue, &fence, event.0)?;

            let rb = run_op98_probe_on_tlas(
                device,
                tlas.GetGPUVirtualAddress(),
                [2.55, 0.35, 0.0],
                [0.0, 0.0, 1.0],
                None,
                None,
            )?;
            if !rb.hit || rb.primitive_index != 0 || !rb.candidate_seen {
                return Ok(false);
            }
            for index in 0..3 {
                for this_index in 0..3 {
                    let exp = triangle[index][this_index].to_bits();
                    if rb.committed_vertices[index][this_index].to_bits() != exp
                        || rb.candidate_vertices[index][this_index].to_bits() != exp
                    {
                        return Ok(false);
                    }
                }
            }
            if device.GetDeviceRemovedReason().is_err() {
                return Ok(false);
            }
            Ok(true)
        }
    })()
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, "host device: NVAPI op98 RT self-test failed");
        false
    });

    tracing::info!(
        self_test_0ulp = ok,
        "host device: NVAPI op98 RT triangle-vertex fetch boot probe"
    );
    ok
}

pub(crate) fn native_rt_requested() -> bool {
    perf_flags::rt_nvapi_native()
}

fn can_qualify_rt_positions(
    requested: bool,
    host_ray_queries: bool,
    triangle_positions_6_10: bool,
    on_wine: bool,
    adapter_vendor: Option<u32>,
) -> bool {
    requested
        && host_ray_queries
        && !triangle_positions_6_10
        && !on_wine
        && adapter_vendor == Some(0x10de)
}

/// Publish the qualified shader profile before either a translation key or a
/// triangle BLAS is made. Both entry points use the same device and OnceLock.
pub(crate) fn qualify_rt_positions() {
    static PROFILE: OnceLock<()> = OnceLock::new();
    if !native_rt_requested() {
        return;
    }
    PROFILE.get_or_init(|| {
        use velo_shader::emit::sites;
        let Some(host) = host::host() else {
            return;
        };
        if can_qualify_rt_positions(
            true,
            sites::host_ray_queries(),
            sites::triangle_positions_6_10(),
            host::on_wine(),
            host.adapter_vendor(),
        ) && boot_self_test_rt_positions(&host.device)
        {
            sites::set_host_rt_mode(true, sites::TrianglePositions::NvapiOp98, false);
        }
    });
}

pub(crate) fn null_extn_view(heap: &HostHeap, index: u32) {
    let descriptor = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                NumElements: 1,
                StructureByteStride: 256,
                ..Default::default()
            },
        },
    };
    // SAFETY: the caller allocated this unused descriptor on the host heap.
    unsafe {
        host::host()
            .expect("bound device")
            .device
            .CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&descriptor),
                heap.cpu(index),
            )
    };
    heap.set_shift(index, 0);
}

fn cvv_api() -> Option<&'static CvvApi> {
    static API: OnceLock<Option<CvvApi>> = OnceLock::new();
    API.get_or_init(|| {
        if let Err(why) = core() {
            tracing::warn!(why, "NVAPI unavailable for CVV");
            return None;
        }
        let query_raw = query_interface(ID_QUERY_CPU_VISIBLE_VIDMEM);
        let heap2_raw = query_interface(ID_CREATE_HEAP2);
        let (Some(query_raw), Some(heap2_raw)) = (query_raw, heap2_raw) else {
            tracing::warn!("nvapi64.dll is missing required CVV entry points");
            return None;
        };
        // SAFETY: verified non-null NVAPI entry points for `QueryCpuVisibleVidmem` and `CreateHeap2`.
        unsafe {
            Some(CvvApi {
                query_cvv: mem::transmute::<*const c_void, QueryCvvFn>(query_raw),
                create_heap2: mem::transmute::<*const c_void, CreateHeap2Fn>(heap2_raw),
            })
        }
    })
    .as_ref()
}

/// Align a requested byte size up to D3D12's 64 KiB placement alignment (at least one alignment unit).
fn heap_size_bytes(size: u64) -> Option<u64> {
    let alignment = u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT);
    size.max(1).checked_next_multiple_of(alignment)
}

/// Whether a reported CVV total represents an expanded BAR1 aperture (> 256 MiB).
pub(crate) fn has_expanded_bar(total: u64) -> bool {
    total > MIN_EXPANDED_BAR_BYTES
}

/// Atomically decrements `bytes` from `free_budget` only when at least `bytes + reserve` remains.
pub(crate) fn try_reserve_bar1_budget(
    free_budget: &AtomicU64,
    raw_bytes: u64,
    reserve: u64,
) -> bool {
    let needed = match raw_bytes.checked_add(reserve) {
        Some(n) => n,
        None => return false,
    };
    free_budget
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            (current >= needed).then(|| current - raw_bytes)
        })
        .is_ok()
}

/// Queries live `(total_bytes, free_bytes)` from `NvAPI_D3D12_QueryCpuVisibleVidmem`.
pub fn query_cpu_visible_vidmem_raw(device: &ID3D12Device) -> Option<(u64, u64)> {
    let api = cvv_api()?;
    let mut total = 0u64;
    let mut free = 0u64;
    // SAFETY: `device.as_raw()` is a live `ID3D12Device` pointer and `total`/`free` are valid out-parameters.
    let status = unsafe { (api.query_cvv)(device.as_raw(), &raw mut total, &raw mut free) };
    if status != 0 || total == 0 {
        return None;
    }
    Some((total, free))
}

fn sync_bar1_free_budget(device: &ID3D12Device) -> Option<(u64, u64)> {
    let (total, free) = query_cpu_visible_vidmem_raw(device)?;
    BAR1_FREE_BYTES.store(free, Ordering::Release);
    BAR1_BUDGET_SEEDED.store(true, Ordering::Release);
    Some((total, free))
}

/// Remaining tracked BAR1 free bytes (for diagnostics / tests).
pub fn tracked_bar1_free_bytes() -> u64 {
    BAR1_FREE_BYTES.load(Ordering::Acquire)
}

/// Total bytes of NVAPI CPU-visible video memory reported for `device`, cached once per process.
/// Opt-in via F10 (`nvapi_cvv = on`) or `VELO_CVV=1`.
pub(crate) fn cpu_visible_vidmem(device: &ID3D12Device) -> Option<u64> {
    static TOTAL: OnceLock<Option<u64>> = OnceLock::new();
    *TOTAL.get_or_init(|| {
        if !cvv_asked() {
            return None;
        }
        let Some((total, free)) = sync_bar1_free_budget(device) else {
            tracing::warn!("NvAPI_D3D12_QueryCpuVisibleVidmem unavailable");
            return None;
        };
        tracing::info!(
            total_mib = total >> 20,
            free_mib = free >> 20,
            "NVAPI CPU-visible vidmem"
        );
        Some(total)
    })
}

/// Pure predicate verifying that an NVAPI CVV heap allocation of `alloc_bytes` genuinely landed in
/// local VRAM rather than being silently demoted to system memory (`NON_LOCAL`) by the driver.
pub(crate) fn verify_cvv_local_placement(
    allocation_bytes: u64,
    cvv_free_delta: Option<u64>,
    local_usage_delta: Option<i64>,
    nonlocal_usage_delta: Option<i64>,
) -> bool {
    let threshold =
        (allocation_bytes / 2).max(u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT));
    let threshold_i64 = i64::try_from(threshold).unwrap_or(i64::MAX);
    let sysmem_spill = nonlocal_usage_delta.is_some_and(|nl| nl >= threshold_i64)
        && local_usage_delta.unwrap_or(0) < threshold_i64;
    let proven_local = cvv_free_delta
        .is_some_and(|this_cvv_free_delta| this_cvv_free_delta >= threshold)
        || local_usage_delta
            .is_some_and(|this_local_usage_delta| this_local_usage_delta >= threshold_i64);
    proven_local && !sysmem_spill
}

fn query_adapter_segment_usage(adapter: Option<&IDXGIAdapter3>) -> [Option<u64>; 2] {
    [
        DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
        DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
    ]
    .map(|segment| {
        let adapter = adapter?;
        let mut details = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain DXGI segment memory query on a live adapter.
        unsafe { adapter.QueryVideoMemoryInfo(0, segment, &mut details) }.ok()?;
        Some(details.CurrentUsage)
    })
}

fn create_cpu_visible_heap_inner(
    device: &ID3D12Device,
    bytes: u64,
) -> windows::core::Result<ID3D12Heap> {
    let api = cvv_api().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    let descriptor = D3D12_HEAP_DESC {
        SizeInBytes: bytes,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        },
        Alignment: u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT),
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let parameters = NvHeapParams {
        version: NV_HEAP_PARAMS_VER1,
        nv_heap_flags: NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM,
    };
    let interface_id = ID3D12Heap::IID;
    let mut raw_value: *mut c_void = ptr::null_mut();
    // SAFETY: `device.as_raw()` is a live `ID3D12Device`; `desc`, `params` and `iid` point to valid
    // structures for the duration of the call. On success (`status == 0` and non-null `raw`), NVAPI
    // returns an owning COM reference to `ID3D12Heap`, which `from_raw` adopts.
    let status = unsafe {
        (api.create_heap2)(
            device.as_raw(),
            &raw const descriptor,
            &raw const parameters,
            &raw const interface_id,
            &raw mut raw_value,
        )
    };
    if status != 0 || raw_value.is_null() {
        tracing::warn!(status, bytes, "NvAPI_D3D12_CreateHeap2 failed");
        return Err(windows::core::Error::from(E_FAIL));
    }
    // SAFETY: `raw` is a non-null owning `ID3D12Heap` COM pointer returned by `CreateHeap2`.
    Ok(unsafe { ID3D12Heap::from_raw(raw_value) })
}

/// Create a CPU-visible VRAM heap via `NvAPI_D3D12_CreateHeap2` (`CUSTOM` + `WRITE_COMBINE` + `L0`,
/// which honours `NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM` while permitting UAV + `COMMON`), gated by
/// tracked BAR1 `free` budget so allocation falls back cleanly before BAR1 exhaustion.
pub(crate) fn create_cpu_visible_heap(
    device: &ID3D12Device,
    size: u64,
) -> windows::core::Result<ID3D12Heap> {
    let bytes = heap_size_bytes(size).ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
    if !BAR1_BUDGET_SEEDED.load(Ordering::Acquire) {
        let _ = sync_bar1_free_budget(device);
    }
    if !try_reserve_bar1_budget(&BAR1_FREE_BYTES, bytes, MIN_BAR1_RESERVE_BYTES) {
        // Re-sync live BAR1 free space in case earlier CVV heaps were released by D3D12.
        let _ = sync_bar1_free_budget(device);
        if !try_reserve_bar1_budget(&BAR1_FREE_BYTES, bytes, MIN_BAR1_RESERVE_BYTES) {
            tracing::warn!(
                requested_kib = bytes >> 10,
                remaining_mib = BAR1_FREE_BYTES.load(Ordering::Relaxed) >> 20,
                reserve_mib = MIN_BAR1_RESERVE_BYTES >> 20,
                "NVAPI CVV BAR1 free budget low; falling back cleanly before BAR1 exhaustion"
            );
            return Err(windows::core::Error::from(E_OUTOFMEMORY));
        }
    }
    match create_cpu_visible_heap_inner(device, bytes) {
        Ok(heap) => Ok(heap),
        Err(error) => {
            BAR1_FREE_BYTES.fetch_add(bytes, Ordering::AcqRel);
            let _ = sync_bar1_free_budget(device);
            Err(error)
        }
    }
}

/// Allocates a temporary `4 MiB` `CUSTOM + WRITE_COMBINE + L0` CVV heap with a placed
/// `ALLOW_UNORDERED_ACCESS` buffer, maps it, and verifies via `QueryCpuVisibleVidmem` `free`
/// delta and/or `IDXGIAdapter3::QueryVideoMemoryInfo(LOCAL)` `CurrentUsage` delta that the driver
/// placed the allocation in local VRAM rather than system memory.
///
/// Returns `(total_bar1_bytes, cvv_free_delta, local_usage_delta, nonlocal_usage_delta)` on verified
/// local VRAM placement, or `Err(reason)` if unavailable or demoted to system memory.
/// Allocates a temporary `4 MiB` `CUSTOM + WRITE_COMBINE + L0` CVV heap via `NvAPI_D3D12_CreateHeap2`,
/// places an `ALLOW_UNORDERED_ACCESS` buffer on it, maps it, and verifies local-VRAM placement via
/// `QueryCpuVisibleVidmem` `free` delta and/or `IDXGIAdapter3::QueryVideoMemoryInfo(LOCAL)` delta
/// regardless of total BAR1 aperture size (used directly by silicon validation even on 256 MiB BAR VMs).
pub fn verify_cvv_heap_local_vram(
    device: &ID3D12Device,
    adapter: Option<&IDXGIAdapter3>,
) -> Result<(u64, u64, i64, i64), String> {
    let (total, free_before) = sync_bar1_free_budget(device)
        .ok_or_else(|| "NvAPI_D3D12_QueryCpuVisibleVidmem unavailable".to_owned())?;
    let seg_before = query_adapter_segment_usage(adapter);
    let heap = create_cpu_visible_heap(device, CVV_VERIFY_PROBE_BYTES)
        .map_err(|error| format!("NvAPI_D3D12_CreateHeap2 probe failed: {error}"))?;
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: CVV_VERIFY_PROBE_BYTES,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut positioned: Option<ID3D12Resource> = None;
    let mut mapped = ptr::null_mut();
    // SAFETY: valid placed UAV buffer creation and CPU map on our live 4 MiB CVV heap.
    let placed_ok = unsafe {
        device
            .CreatePlacedResource(
                &heap,
                0,
                &descriptor,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut positioned,
            )
            .and_then(|()| {
                let resource = positioned
                    .as_ref()
                    .ok_or_else(windows::core::Error::empty)?;
                resource.Map(0, None, Some(&mut mapped))
            })
    };
    if let Err(error) = placed_ok {
        drop(positioned);
        drop(heap);
        let _ = sync_bar1_free_budget(device);
        return Err(format!(
            "placed UAV buffer on NVAPI CVV heap failed: {error}"
        ));
    }

    let cvv_after = query_cpu_visible_vidmem_raw(device);
    let seg_after = query_adapter_segment_usage(adapter);

    if let Some(resource) = positioned.take() {
        // SAFETY: paired with `Map(0, ...)` above before releasing `res` and `heap`.
        unsafe { resource.Unmap(0, None) };
        drop(resource);
    }
    drop(heap);
    let _ = sync_bar1_free_budget(device);

    let cvv_free_delta = cvv_after.map(|(_, free_after)| free_before.saturating_sub(free_after));
    let signed_delta = |earlier: Option<u64>, later: Option<u64>| -> Option<i64> {
        let (right, left) = (earlier?, later?);
        Some(if left >= right {
            i64::try_from(left - right).unwrap_or(i64::MAX)
        } else {
            -i64::try_from(right - left).unwrap_or(i64::MAX)
        })
    };
    let local_delta = signed_delta(seg_before[0], seg_after[0]);
    let nonlocal_delta = signed_delta(seg_before[1], seg_after[1]);

    if !verify_cvv_local_placement(
        CVV_VERIFY_PROBE_BYTES,
        cvv_free_delta,
        local_delta,
        nonlocal_delta,
    ) {
        return Err(format!(
            "driver did not place CUSTOM+WRITE_COMBINE+UAV CVV heap in local VRAM (cvv_free_delta={:?} B, local_delta={:?} B, nonlocal_delta={:?} B)",
            cvv_free_delta, local_delta, nonlocal_delta
        ));
    }

    Ok((
        total,
        cvv_free_delta.unwrap_or(0),
        local_delta.unwrap_or(0),
        nonlocal_delta.unwrap_or(0),
    ))
}

/// Production `Host` gate for verified NVAPI CVV + `directslab`: requires both an expanded ReBAR
/// aperture (`> 256 MiB`) and a live `4 MiB` local-VRAM placement verification via
/// [`verify_cvv_heap_local_vram`].
pub fn probe_verified_cvv_local_vram(
    device: &ID3D12Device,
    adapter: Option<&IDXGIAdapter3>,
) -> Result<(u64, u64, i64, i64), String> {
    let (total, _) = sync_bar1_free_budget(device)
        .ok_or_else(|| "NvAPI_D3D12_QueryCpuVisibleVidmem unavailable".to_owned())?;
    if !has_expanded_bar(total) {
        return Err(format!(
            "BAR1 aperture is only {} MiB (needs > 256 MiB)",
            total >> 20
        ));
    }
    verify_cvv_heap_local_vram(device, adapter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "run as the sole Wine test with nvapi64.dll absent"]
    fn absent_nvapi_uses_portable_rt_when_requested() {
        assert!(crate::host::on_wine());
        assert!(core().is_err(), "fixture requires an absent NVAPI loader");
        // SAFETY: this ignored test runs alone in a fresh test process.
        unsafe {
            std::env::set_var("VELO_RT_NVAPI_NATIVE", "1");
            std::env::set_var("VELO_SM_6_10", "0");
        }
        crate::host::host().expect("Wine D3D12 device");
        qualify_rt_positions();
        assert!(!velo_shader::emit::sites::nvapi_op98());
        assert!(!velo_shader::emit::sites::triangle_positions_6_10());
        assert!(crate::shader_replace::positions_read());
        eprintln!("NVAPI absent: pool ABI selected, BLAS copies retained");
    }

    #[test]
    fn heap_params_layout_and_version_match_nvapi() {
        assert_eq!(size_of::<NvHeapParams>(), 8);
        assert_eq!(NV_HEAP_PARAMS_VER1, 0x0001_0008);
    }

    #[test]
    fn expanded_bar_requires_more_than_256_mib() {
        assert!(!has_expanded_bar(0));
        assert!(!has_expanded_bar(200 << 20));
        assert!(!has_expanded_bar(256 << 20));
        assert!(has_expanded_bar((256 << 20) + 1));
        assert!(has_expanded_bar(16 << 30));
    }

    #[test]
    fn heap_size_rounds_up_to_placement_alignment() {
        let alignment = u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT);
        assert_eq!(heap_size_bytes(0), Some(alignment));
        assert_eq!(heap_size_bytes(1), Some(alignment));
        assert_eq!(heap_size_bytes(4096), Some(alignment));
        assert_eq!(heap_size_bytes(alignment), Some(alignment));
        assert_eq!(heap_size_bytes(alignment + 1), Some(2 * alignment));
        assert_eq!(heap_size_bytes(u64::MAX), None);
    }

    #[test]
    fn native_rt_defaults_on_and_gates_non_nvidia_or_opt_out() {
        let raw_value = std::env::var(crate::perf_flags::RT_NVAPI_NATIVE).ok();
        assert_eq!(
            native_rt_requested(),
            crate::perf_flags::flag_on_with_default(raw_value.as_deref(), !crate::host::on_wine())
        );
        crate::perf_flags::with_forced(crate::perf_flags::RT_NVAPI_NATIVE, false, || {
            assert!(!native_rt_requested());
        });
        assert!(can_qualify_rt_positions(
            true,
            true,
            false,
            false,
            Some(0x10de)
        ));
        // Opt-out, missing ray queries, SM 6.10, Wine, and non-NVIDIA GPUs all stay on fallback.
        assert!(!can_qualify_rt_positions(
            false,
            true,
            false,
            false,
            Some(0x10de)
        ));
        assert!(!can_qualify_rt_positions(
            true,
            false,
            false,
            false,
            Some(0x10de)
        ));
        assert!(!can_qualify_rt_positions(
            true,
            true,
            true,
            false,
            Some(0x10de)
        ));
        assert!(!can_qualify_rt_positions(
            true,
            true,
            false,
            true,
            Some(0x10de)
        ));
        assert!(!can_qualify_rt_positions(
            true,
            true,
            false,
            false,
            Some(0x1002)
        ));
        assert!(!can_qualify_rt_positions(
            true,
            true,
            false,
            false,
            Some(0x8086)
        ));
        assert!(!can_qualify_rt_positions(true, true, false, false, None));
    }

    #[test]
    fn env_bool_parses_standard_tokens() {
        assert_eq!(parse_env_bool("1"), Some(true));
        assert_eq!(parse_env_bool("on"), Some(true));
        assert_eq!(parse_env_bool("0"), Some(false));
        assert_eq!(parse_env_bool("off"), Some(false));
        assert_eq!(parse_env_bool(""), None);
    }

    #[test]
    fn bar1_budget_reservation_stops_cleanly_before_exhaustion() {
        let reserve = MIN_BAR1_RESERVE_BYTES;
        let slab = 4 << 20;
        let allowance = AtomicU64::new(reserve + 2 * slab + (1 << 20));
        assert!(try_reserve_bar1_budget(&allowance, slab, reserve));
        assert_eq!(
            allowance.load(Ordering::Relaxed),
            reserve + slab + (1 << 20)
        );
        assert!(try_reserve_bar1_budget(&allowance, slab, reserve));
        assert_eq!(allowance.load(Ordering::Relaxed), reserve + (1 << 20));
        // Third 4 MiB allocation would dip into the 32 MiB safety reserve -> cleanly refused!
        assert!(!try_reserve_bar1_budget(&allowance, slab, reserve));
        assert_eq!(allowance.load(Ordering::Relaxed), reserve + (1 << 20));
        assert!(!try_reserve_bar1_budget(&allowance, u64::MAX, reserve));
    }

    #[test]
    fn cvv_placement_verifier_accepts_local_vram_and_rejects_sysmem_demotion() {
        let four_mib = CVV_VERIFY_PROBE_BYTES;
        let four_mib_i64 = four_mib as i64;
        // Both BAR1 free delta and DXGI local segment agree -> verified local VRAM.
        assert!(verify_cvv_local_placement(
            four_mib,
            Some(four_mib),
            Some(four_mib_i64),
            Some(0),
        ));
        // Only BAR1 free delta available (no IDXGIAdapter3) and zero nonlocal spill -> verified.
        assert!(verify_cvv_local_placement(
            four_mib,
            Some(four_mib),
            None,
            None
        ));
        // Only DXGI local segment moved (coarse BAR1 reporting) and zero nonlocal spill -> verified.
        assert!(verify_cvv_local_placement(
            four_mib,
            Some(0),
            Some(four_mib_i64),
            Some(0)
        ));
        // Driver silently demoted CUSTOM+WRITE_COMBINE+UAV to system memory (NON_LOCAL) -> rejected!
        assert!(!verify_cvv_local_placement(
            four_mib,
            Some(0),
            Some(0),
            Some(four_mib_i64),
        ));
        // Even if BAR1 reported a bogus free delta, NON_LOCAL growth without LOCAL growth -> rejected!
        assert!(!verify_cvv_local_placement(
            four_mib,
            Some(four_mib),
            Some(0),
            Some(four_mib_i64),
        ));
        // Zero movement everywhere -> cannot prove local VRAM placement -> rejected!
        assert!(!verify_cvv_local_placement(
            four_mib,
            Some(0),
            Some(0),
            Some(0)
        ));
    }

    #[test]
    #[ignore = "requires real NVIDIA D3D12 + NVAPI silicon (NVIDIA hardware)"]
    fn gb202_silicon_verified_cvv_and_oob_queues() {
        use windows::Win32::Graphics::{
            Direct3D::D3D_FEATURE_LEVEL_12_0,
            Direct3D12::{
                D3D12_COMMAND_LIST_TYPE_COPY, D3D12_COMMAND_LIST_TYPE_DIRECT,
                D3D12_COMMAND_QUEUE_DESC, D3D12CreateDevice,
            },
            Dxgi::{
                CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIAdapter3,
                IDXGIFactory4,
            },
        };
        use windows::core::Interface;

        // SAFETY: standard DXGI factory creation and hardware adapter enumeration.
        let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1() }.expect("CreateDXGIFactory1");
        let mut chosen: Option<IDXGIAdapter1> = None;
        let mut i = 0u32;
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
            i += 1;
            let descriptor = unsafe { adapter.GetDesc1() }.expect("GetDesc1");
            if (descriptor.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) == 0
                && descriptor.VendorId == 0x10DE
            {
                let name = String::from_utf16_lossy(
                    &descriptor.Description[..descriptor
                        .Description
                        .iter()
                        .position(|&item| item == 0)
                        .unwrap_or(descriptor.Description.len())],
                );
                println!(
                    "[nv-cvv-silicon] adapter={name} vendor=0x{:04x} device=0x{:04x} vram_mib={}",
                    descriptor.VendorId,
                    descriptor.DeviceId,
                    descriptor.DedicatedVideoMemory >> 20
                );
                chosen = Some(adapter);
                break;
            }
        }
        let adapter1 = chosen.expect("no hardware NVIDIA adapter (0x10DE) found");
        let adapter3: IDXGIAdapter3 = adapter1.cast().expect("IDXGIAdapter3");
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(&adapter1, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("D3D12CreateDevice");
        let device = device.expect("ID3D12Device");

        ensure_initialized().expect("NvAPI_Initialize must succeed on GB202");
        let (total_before, free_before) =
            query_cpu_visible_vidmem_raw(&device).expect("QueryCpuVisibleVidmem");
        println!(
            "[nv-cvv-silicon] BAR1 total_mib={} free_mib={}",
            total_before >> 20,
            free_before >> 20
        );
        let (probe_total, cvv_free_delta, local_delta, nonlocal_delta) =
            verify_cvv_heap_local_vram(&device, Some(&adapter3))
                .expect("CreateHeap2 CVV local-VRAM delta verification failed on GB202");
        println!(
            "[nv-cvv-silicon] verify_cvv_heap_local_vram=OK total_mib={} cvv_free_delta_bytes={} dxgi_local_delta_bytes={} dxgi_nonlocal_delta_bytes={} tracked_bar1_free_mib={}",
            probe_total >> 20,
            cvv_free_delta,
            local_delta,
            nonlocal_delta,
            tracked_bar1_free_bytes() >> 20
        );
        assert!(
            cvv_free_delta >= CVV_VERIFY_PROBE_BYTES / 2
                || local_delta >= (CVV_VERIFY_PROBE_BYTES / 2) as i64,
            "expected >= 2 MiB local VRAM / BAR1 delta, got cvv_free_delta={cvv_free_delta} local_delta={local_delta}"
        );
        let prod_gate = probe_verified_cvv_local_vram(&device, Some(&adapter3));
        println!(
            "[nv-cvv-silicon] expanded_bar={} prod_directslab_gate={:?}",
            has_expanded_bar(total_before),
            prod_gate
        );
        assert_eq!(prod_gate.is_ok(), has_expanded_bar(total_before));

        // Verify Out-of-Band command queue tagging on COPY (`IGNORE = 2`) and DIRECT (`PRESENT = 1`).
        let copy_q: ID3D12CommandQueue = unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })
        }
        .expect("CreateCommandQueue COPY");
        let present_q: ID3D12CommandQueue = unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
        }
        .expect("CreateCommandQueue DIRECT");

        let render_present_q: ID3D12CommandQueue = unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
        }
        .expect("CreateCommandQueue DIRECT (RENDER_PRESENT)");

        let rc_ignore = notify_out_of_band_queue(&copy_q, OutOfBandQueue::Ignore);
        let rc_present = notify_out_of_band_queue(&present_q, OutOfBandQueue::Present);
        let rc_render_present =
            notify_out_of_band_queue(&render_present_q, OutOfBandQueue::RenderPresent);
        println!(
            "[nv-cvv-silicon] NotifyOutOfBandCommandQueue: ignore={rc_ignore:?} present={rc_present:?} render_present={rc_render_present:?}"
        );
        assert_eq!(
            rc_ignore,
            Some(0),
            "NotifyOutOfBandCommandQueue(IGNORE) must return NVAPI_OK"
        );
        assert_eq!(
            rc_present,
            Some(0),
            "NotifyOutOfBandCommandQueue(PRESENT) must return NVAPI_OK"
        );
        assert_eq!(
            rc_render_present,
            Some(0),
            "NotifyOutOfBandCommandQueue(RENDER_PRESENT) must return NVAPI_OK"
        );

        // Verify Reflex D3D12 async marker, sleep status, and latency report struct versions on GB202.
        let (rc_async, rc_sleep_status, rc_latency) =
            crate::reflex::probe_silicon_interfaces(&device, &present_q);
        println!(
            "[nv-cvv-silicon] reflex_nvapi_structs: SetAsyncFrameMarker={rc_async:?} GetSleepStatus={rc_sleep_status:?} GetLatency={rc_latency:?}"
        );
        assert!(
            rc_async.is_some() && rc_async != Some(-9),
            "SetAsyncFrameMarker struct version rejected: {rc_async:?}"
        );
        assert_eq!(
            rc_sleep_status,
            Some(0),
            "GetSleepStatus must return NVAPI_OK (0)"
        );
        assert_eq!(rc_latency, Some(0), "GetLatency must return NVAPI_OK (0)");
    }
}
