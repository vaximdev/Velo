//! `d3d12_xs.dll`: virtual memory setup, device creation, root signature
//! serialization. The device and everything it creates live in
//! `velo-gpu`.

use super::gameinput;
use super::xgamesave;
use super::xmem::XMemAlloc;
use super::xmem::XMemFree;
use crate::settings;
use crate::settings::boot;
use std::ffi::c_void;
use std::path::PathBuf;
use velo_gpu::dof;
use velo_gpu::pipeline;
use velo_gpu::resource;
use velo_gpu::root;
use velo_gpu::shader_cache;

use velo_gpu::device;
use velo_gpu::object::{HRESULT, Iid, Object};

use crate::{HleExport, HleModule};

/// Device creation; first hands the device the title's general allocator
/// (`XMemAlloc`, which honours the title's hooks) for resource memory.
extern "system" fn create_device(
    adapter: *const c_void,
    parameters: *const u32,
    interface_id: *const Iid,
    object: *mut *const Object,
) -> HRESULT {
    resource::use_allocator(XMemAlloc, XMemFree);
    velo_gpu::on_failure(host_gpu_failed);
    device::create(adapter, parameters, interface_id, object)
}

/// A host GPU failure ends the run like a crash: reported to the crash log,
/// then the process ends as the console ends a title.
fn host_gpu_failed(contents: &str) -> ! {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    gameinput::shutdown();
    xgamesave::drain_on_exit();
    boot::release_lock();
    velo_loader::log_crash(&format!("velo: host GPU failure: {contents}"));
    const DXGI_ERROR_DEVICE_REMOVED: u32 = 0x887A_0005;
    // SAFETY: ends our own process.
    unsafe { TerminateProcess(GetCurrentProcess(), DXGI_ERROR_DEVICE_REMOVED) };
    unreachable!("the process has ended")
}

/// Keeps the host's translations of the title's shaders in `dir` (a
/// folder of the cache) across runs, and its compiled pipelines in
/// `pipelines` (beside it, `<cache>/pipelines`, unless the user names
/// another folder: `VELO_PIPELINE_CACHE_DIR`).
pub fn use_shader_cache(folder: PathBuf, pipelines: PathBuf) {
    pipeline::use_pipeline_cache(pipelines);
    shader_cache::use_shader_cache(folder);
    settings::set_dof_change_hook(dof::set_enabled);
}

pub use velo_gpu::pipeline::{
    configure_graphics_pipeline_residency, save_pipeline_cache, seed_pipelines, stacks_at_stall,
    wait_until_all_made,
};
/// Our own compiled shaders in place of translations, for the run's start and the offline
/// translator.
pub use velo_gpu::shader_replace;

/// Caps implicit swapchain sizing (used when no explicit resolution was requested)
/// so a high-res UI overlay plane does not inflate a default Series S swapchain to 4K.
pub fn set_default_present_cap(width: u32, height: u32) {
    velo_gpu::set_default_present_cap(width, height);
}

/// The title's watchdog heartbeat is at `at`: it is fed while the title's
/// threads wait for pipelines.
pub fn feed_watchdog_at(location: usize) {
    pipeline::feed_watchdog_at(location);
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "d3d12x",
        dlls: &["d3d12_xs.dll"],
        exports: vec![
            HleExport {
                name: "D3D12ConfigureVirtualMemoryX",
                address: device::configure_virtual_memory as *const () as usize,
            },
            HleExport {
                name: "D3D12XboxCreateDevice",
                address: create_device as *const () as usize,
            },
            HleExport {
                name: "D3D12SerializeRootSignature",
                address: root::serialize as *const () as usize,
            },
            HleExport {
                name: "D3D12SerializeVersionedRootSignature",
                address: root::serialize_versioned as *const () as usize,
            },
            // The AMD upscaler's (Series S).
            HleExport {
                name: "D3D12CreateRootSignatureDeserializer",
                address: root::create_deserializer as *const () as usize,
            },
            // A data import: the title reads the id at this address.
            HleExport {
                name: "IID_ID3D12Device",
                address: (&raw const device::IID) as usize,
            },
        ],
    }
}

/// Computes the experimental title-side HUD dimensions selected in settings.
pub use velo_gpu::hud_layout::{
    enable_auto_virtual_hud, enable_live, selected_edges, selected_virtual_size,
    set_active_virtual_size, virtual_hud,
};
