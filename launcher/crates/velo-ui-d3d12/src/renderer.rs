use crate::pass::SCRATCH_REST;
use std::array;
use std::cell::Cell;
use std::error;
use std::fmt;
use std::fmt::Formatter;
use std::mem;
use std::mem::ManuallyDrop;
use std::ptr;
use std::result;
use std::slice;
use velo_ui::raster::Image;

use velo_ui::blur::{BlurPlan, level_sizes};
use velo_ui::primitives::{FramePacket, OutputSpec, Stamp};
use velo_ui::resolve::OutputMode;
use velo_ui::shade::UiParams;
use velo_ui::text::{ATLAS_SIZE, GlyphAtlas};
use windows::Win32::Foundation::{E_INVALIDARG, RECT};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::constants::{GlassConstants, ResolveConstants, UiConstants};
use crate::device::Gpu;
use crate::frame::{FrameCore, FrameError};
use crate::pass::{Exec, FrameSource, Res, St, TargetPass, Transition, plan_for, record};
use crate::ring::{TOTAL_BYTES, UiGate, UploadRing};
use crate::shaders;
use crate::upload::{Footprint, UploadError, copy_rows_in, copy_rows_out};

const GLASS_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;

const SRV_SCRATCH: u32 = 0;
const SRV_A: u32 = 1;
const UAV_A: u32 = 2;
const SRV_B: u32 = 3;
const UAV_B: u32 = 4;
const UAV_C: u32 = 5;
const SRV_ATLAS: u32 = 6;
const SRV_C: u32 = 7;
const SRV_ATLAS_NO_GLASS: u32 = 8;
const SRV_NULL: u32 = 9;
const TARGET_SRVS: usize = 4;
const SRV_TARGET: u32 = 10;
const DESCRIPTORS: u32 = SRV_TARGET + TARGET_SRVS as u32;

pub const RTV_FORMATS: [DXGI_FORMAT; 3] = [
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
    DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
];

#[derive(Debug)]
pub enum RenderError {
    Device(windows::core::Error),
    Frame(FrameError),
    Upload(UploadError),
    UnsupportedFormat(DXGI_FORMAT),
    UnsupportedState(D3D12_RESOURCE_STATES),
    ModeMismatch {
        format: DXGI_FORMAT,
        mode: OutputMode,
    },
    TargetSize {
        expected: (u32, u32),
        got: (u32, u32),
    },
    NoScratch,
}

impl fmt::Display for RenderError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl error::Error for RenderError {}

impl From<windows::core::Error> for RenderError {
    fn from(error: windows::core::Error) -> Self {
        Self::Device(error)
    }
}

impl From<FrameError> for RenderError {
    fn from(frame_error: FrameError) -> Self {
        Self::Frame(frame_error)
    }
}

impl From<UploadError> for RenderError {
    fn from(upload_error: UploadError) -> Self {
        Self::Upload(upload_error)
    }
}

pub type Result<T> = result::Result<T, RenderError>;

pub(crate) fn heap(category: D3D12_HEAP_TYPE) -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES {
        Type: category,
        ..Default::default()
    }
}

pub(crate) fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    }
}

pub(crate) fn texture_desc(
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    flag_bits: D3D12_RESOURCE_FLAGS,
) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width as u64,
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: flag_bits,
        ..Default::default()
    }
}

pub(crate) fn committed(
    device: &ID3D12Device,
    category: D3D12_HEAP_TYPE,
    descriptor: &D3D12_RESOURCE_DESC,
    current_state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let mut created: Option<ID3D12Resource> = None;
    unsafe {
        device.CreateCommittedResource(
            &heap(category),
            D3D12_HEAP_FLAG_NONE,
            descriptor,
            current_state,
            None,
            &mut created,
        )?
    };
    created.ok_or_else(windows::core::Error::empty)
}

pub(crate) fn transition(
    resource: &ID3D12Resource,
    earlier: D3D12_RESOURCE_STATES,
    later: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: earlier,
                StateAfter: later,
            }),
        },
    }
}

pub(crate) fn state(s: St) -> D3D12_RESOURCE_STATES {
    match s {
        St::Present => D3D12_RESOURCE_STATE_COMMON,
        St::CopySource => D3D12_RESOURCE_STATE_COPY_SOURCE,
        St::CopyDest => D3D12_RESOURCE_STATE_COPY_DEST,
        St::RenderTarget => D3D12_RESOURCE_STATE_RENDER_TARGET,
        St::ComputeRead => D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        St::PixelRead => D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        St::Unordered => D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    }
}

fn external_state(states: D3D12_RESOURCE_STATES) -> Result<St> {
    match states {
        D3D12_RESOURCE_STATE_COMMON => Ok(St::Present),
        D3D12_RESOURCE_STATE_COPY_DEST => Ok(St::CopyDest),
        D3D12_RESOURCE_STATE_COPY_SOURCE => Ok(St::CopySource),
        D3D12_RESOURCE_STATE_RENDER_TARGET => Ok(St::RenderTarget),
        another => Err(RenderError::UnsupportedState(another)),
    }
}

fn code(raw_bytes: &[u8]) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE {
        pShaderBytecode: raw_bytes.as_ptr().cast(),
        BytecodeLength: raw_bytes.len(),
    }
}

pub(crate) fn copy_location_sub(resource: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { mem::transmute_copy(resource) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    }
}

pub(crate) fn copy_location_buffer(
    resource: &ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { mem::transmute_copy(resource) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: footprint,
        },
    }
}

pub(crate) fn bytes_per_pixel(format: DXGI_FORMAT) -> Result<u32> {
    match format {
        DXGI_FORMAT_R8_UNORM => Ok(1),
        DXGI_FORMAT_R8G8B8A8_UNORM
        | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        | DXGI_FORMAT_R8G8B8A8_TYPELESS
        | DXGI_FORMAT_B8G8R8A8_UNORM
        | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
        | DXGI_FORMAT_B8G8R8A8_TYPELESS
        | DXGI_FORMAT_R10G10B10A2_UNORM => Ok(4),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Ok(8),
        DXGI_FORMAT_R32G32B32A32_FLOAT => Ok(16),
        another => Err(RenderError::UnsupportedFormat(another)),
    }
}

pub(crate) fn footprint_of(
    device: &ID3D12Device,
    descriptor: &D3D12_RESOURCE_DESC,
) -> Result<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, Footprint)> {
    let mut positioned = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut table_rows = 0u32;
    let mut total = 0u64;
    unsafe {
        device.GetCopyableFootprints(
            descriptor,
            0,
            1,
            0,
            Some(&mut positioned),
            Some(&mut table_rows),
            None,
            Some(&mut total),
        );
    }
    let footprint = Footprint {
        offset: positioned.Offset,
        row_pitch: positioned.Footprint.RowPitch,
        width: positioned.Footprint.Width,
        height: table_rows,
        bytes_per_pixel: bytes_per_pixel(descriptor.Format)?,
        total,
    };
    if total == u64::MAX
        || footprint.width as u64 != descriptor.Width
        || table_rows != descriptor.Height
    {
        return Err(RenderError::Device(windows::core::Error::new(
            E_INVALIDARG,
            "copyable footprint does not cover the resource",
        )));
    }
    Ok((positioned, footprint))
}

pub(crate) struct MappedBuffer {
    res: ID3D12Resource,
    ptr: *mut u8,
    len: usize,
}

impl MappedBuffer {
    pub(crate) fn new(
        device: &ID3D12Device,
        category: D3D12_HEAP_TYPE,
        length: u64,
    ) -> Result<Self> {
        let current_state = if category == D3D12_HEAP_TYPE_READBACK {
            D3D12_RESOURCE_STATE_COPY_DEST
        } else {
            D3D12_RESOURCE_STATE_GENERIC_READ
        };
        let resource = committed(device, category, &buffer_desc(length), current_state)?;
        let mut null_mut_result = ptr::null_mut();
        unsafe { resource.Map(0, None, Some(&mut null_mut_result))? };
        if null_mut_result.is_null() {
            return Err(RenderError::Device(windows::core::Error::empty()));
        }
        Ok(Self {
            res: resource,
            ptr: null_mut_result.cast(),
            len: usize::try_from(length).map_err(|_| UploadError::Overflow)?,
        })
    }

    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.res
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(self.ptr, self.len) }
    }

    pub(crate) fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    pub(crate) fn gpu_va(&self) -> u64 {
        unsafe { self.res.GetGPUVirtualAddress() }
    }
}

impl Drop for MappedBuffer {
    fn drop(&mut self) {
        unsafe { self.res.Unmap(0, None) };
    }
}

pub struct OneShot {
    pub allocator: ID3D12CommandAllocator,
    pub list: ID3D12GraphicsCommandList,
}

impl OneShot {
    pub fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        unsafe {
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            Ok(Self { allocator, list })
        }
    }

    pub fn reset(&self) -> windows::core::Result<()> {
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)
        }
    }

    pub fn run(&self, gpu: &mut Gpu) -> windows::core::Result<()> {
        unsafe { self.list.Close()? };
        let fence = gpu.execute(&self.list)?;
        gpu.wait(fence)
    }
}

pub(crate) fn upload_texture(
    gpu: &mut Gpu,
    target: &ID3D12Resource,
    table_rows: &[u8],
    earlier: D3D12_RESOURCE_STATES,
    later: D3D12_RESOURCE_STATES,
) -> Result<()> {
    let device = gpu.device.clone();
    let descriptor = unsafe { target.GetDesc() };
    let (positioned, fp) = footprint_of(&device, &descriptor)?;
    let mut staging = MappedBuffer::new(&device, D3D12_HEAP_TYPE_UPLOAD, fp.total)?;
    copy_rows_in(staging.bytes_mut(), &fp, table_rows)?;
    let shot = OneShot::new(&device)?;
    unsafe {
        if earlier != D3D12_RESOURCE_STATE_COPY_DEST {
            shot.list.ResourceBarrier(&[transition(
                target,
                earlier,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
        }
        shot.list.CopyTextureRegion(
            &copy_location_sub(target),
            0,
            0,
            0,
            &copy_location_buffer(staging.resource(), positioned),
            None,
        );
        if later != D3D12_RESOURCE_STATE_COPY_DEST {
            shot.list
                .ResourceBarrier(&[transition(target, D3D12_RESOURCE_STATE_COPY_DEST, later)]);
        }
    }
    shot.run(gpu)?;
    Ok(())
}

pub(crate) fn read_texture(
    gpu: &mut Gpu,
    source: &ID3D12Resource,
    states: D3D12_RESOURCE_STATES,
    output: &mut [u8],
) -> Result<()> {
    let device = gpu.device.clone();
    let descriptor = unsafe { source.GetDesc() };
    let (positioned, fp) = footprint_of(&device, &descriptor)?;
    let back = MappedBuffer::new(&device, D3D12_HEAP_TYPE_READBACK, fp.total)?;
    let shot = OneShot::new(&device)?;
    unsafe {
        if states != D3D12_RESOURCE_STATE_COPY_SOURCE {
            shot.list.ResourceBarrier(&[transition(
                source,
                states,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
        }
        shot.list.CopyTextureRegion(
            &copy_location_buffer(back.resource(), positioned),
            0,
            0,
            0,
            &copy_location_sub(source),
            None,
        );
        if states != D3D12_RESOURCE_STATE_COPY_SOURCE {
            shot.list.ResourceBarrier(&[transition(
                source,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                states,
            )]);
        }
    }
    shot.run(gpu)?;
    copy_rows_out(back.bytes(), &fp, output)?;
    Ok(())
}

fn scratch_formats(rtv: DXGI_FORMAT) -> Result<(DXGI_FORMAT, DXGI_FORMAT)> {
    match rtv {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => Ok((
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
        )),
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => Ok((
            DXGI_FORMAT_B8G8R8A8_TYPELESS,
            DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
        )),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Ok((
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
        )),
        another => Err(RenderError::UnsupportedFormat(another)),
    }
}

fn check_target(
    d: &D3D12_RESOURCE_DESC,
    w: u32,
    number: u32,
    f: DXGI_FORMAT,
    srv: bool,
) -> Result<()> {
    let (typeless, _) = scratch_formats(f)?;
    let compatible = d.Format == typeless
        || d.Format == f
        || matches!(
            (d.Format, f),
            (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB)
                | (DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB)
        );
    if !compatible
        || d.Width != w as u64
        || d.Height != number
        || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.SampleDesc.Count != 1
        || d.DepthOrArraySize != 1
        || d.MipLevels != 1
        || !d.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)
        || srv
            && (d.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
                || d.Format != typeless && d.Format != f)
    {
        return Err(windows::core::Error::from(E_INVALIDARG).into());
    }
    Ok(())
}
#[test]
fn rejects_incompatible_view() {
    let mut texture_desc_result = texture_desc(
        90,
        40,
        DXGI_FORMAT_R8G8B8A8_UNORM,
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    );
    let succeeded = |descriptor: &D3D12_RESOURCE_DESC| {
        check_target(descriptor, 90, 40, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, false).is_ok()
    };
    assert!(succeeded(&texture_desc_result));
    texture_desc_result.Height = 41;
    assert!(!succeeded(&texture_desc_result));
    texture_desc_result.Height = 40;
    texture_desc_result.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    assert!(!succeeded(&texture_desc_result));
}
fn pso_index(rtv: DXGI_FORMAT) -> Result<usize> {
    RTV_FORMATS
        .iter()
        .position(|rtv_format| *rtv_format == rtv)
        .ok_or(RenderError::UnsupportedFormat(rtv))
}

fn check_mode(rtv: DXGI_FORMAT, mode: OutputMode) -> Result<()> {
    let succeeded = match rtv {
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            matches!(mode, OutputMode::LinearSdr | OutputMode::Scrgb { .. })
        }
        _ => mode == OutputMode::SdrUnorm,
    };
    if succeeded {
        Ok(())
    } else {
        Err(RenderError::ModeMismatch { format: rtv, mode })
    }
}

/// A caller-owned render target the UI is composited into, such as a swapchain
/// backbuffer; it is left in `final_state` when the recorded commands finish.
#[derive(Clone, Copy)]
pub struct ExternalTarget<'a> {
    pub resource: &'a ID3D12Resource,
    pub rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    pub rtv_format: DXGI_FORMAT,
    pub width: u32,
    pub height: u32,
    pub initial_state: D3D12_RESOURCE_STATES,
    pub final_state: D3D12_RESOURCE_STATES,
    pub supports_srv: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recorded {
    pub commands: u32,
    pub draws: u32,
    pub slot: Option<usize>,
    pub replay: bool,
    pub stamp: Option<Stamp>,
}

struct Scratch {
    res: ID3D12Resource,
    rtv_format: DXGI_FORMAT,
    #[cfg(feature = "probe-hooks")]
    clear_rtv: ID3D12DescriptorHeap,
}

struct Views {
    heap: ID3D12DescriptorHeap,
    cpu_uavs: ID3D12DescriptorHeap,
    step: u32,
}

impl Views {
    fn cpu(&self, number: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: unsafe { self.heap.GetCPUDescriptorHandleForHeapStart() }.ptr
                + (number * self.step) as usize,
        }
    }

    fn gpu(&self, number: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: unsafe { self.heap.GetGPUDescriptorHandleForHeapStart() }.ptr
                + (number * self.step) as u64,
        }
    }

    fn cpu_only_uav(&self, level: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: unsafe { self.cpu_uavs.GetCPUDescriptorHandleForHeapStart() }.ptr
                + (level * self.step) as usize,
        }
    }
}

fn srv_desc(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    }
}

fn uav_desc(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV::default(),
        },
    }
}

fn descriptor_heap(
    device: &ID3D12Device,
    category: D3D12_DESCRIPTOR_HEAP_TYPE,
    total: u32,
    visible: bool,
) -> windows::core::Result<ID3D12DescriptorHeap> {
    unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: category,
            NumDescriptors: total,
            Flags: if visible {
                D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
            } else {
                D3D12_DESCRIPTOR_HEAP_FLAG_NONE
            },
            NodeMask: 0,
        })
    }
}

#[cfg(feature = "probe-hooks")]
fn clear_view(
    device: &ID3D12Device,
    resource: &ID3D12Resource,
    format: DXGI_FORMAT,
) -> Result<ID3D12DescriptorHeap> {
    let heap = descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1, false)?;
    unsafe {
        device.CreateRenderTargetView(
            resource,
            Some(&D3D12_RENDER_TARGET_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                ..Default::default()
            }),
            heap.GetCPUDescriptorHandleForHeapStart(),
        );
    }
    Ok(heap)
}

/// Records the glass and UI passes for one output; the output size is fixed
/// until `resize`, and every packet must be built for `spec()`.
pub struct UiRenderer {
    core: FrameCore,
    params: UiParams,
    mode: OutputMode,
    gate: UiGate,
    plan: BlurPlan,
    ui_root: ID3D12RootSignature,
    glass_root: ID3D12RootSignature,
    ui_psos: [ID3D12PipelineState; 3],
    down_pso: ID3D12PipelineState,
    up_pso: ID3D12PipelineState,
    ring: MappedBuffer,
    glass: [ID3D12Resource; 3],
    scratch: Option<Scratch>,
    atlas: ID3D12Resource,
    atlas_state: D3D12_RESOURCE_STATES,
    views: Views,
    target_srv_fences: [u64; TARGET_SRVS],
    next_target_srv: usize,
    pending_target_srv: Option<usize>,
}

impl UiRenderer {
    pub fn new(
        gpu: &mut Gpu,
        specification: OutputSpec,
        parameters: UiParams,
        chosen_mode: OutputMode,
    ) -> Result<Self> {
        let device = gpu.device.clone();
        unsafe {
            let ui_root: ID3D12RootSignature = device.CreateRootSignature(0, shaders::UI_VS)?;
            let glass_root: ID3D12RootSignature =
                device.CreateRootSignature(0, shaders::GLASS_DOWN)?;
            let mut blend = D3D12_BLEND_DESC::default();
            blend.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D12_BLEND_ONE,
                DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D12_BLEND_OP_ADD,
                SrcBlendAlpha: D3D12_BLEND_ONE,
                DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D12_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
                ..Default::default()
            };
            let pipeline_state =
                |format: DXGI_FORMAT| -> windows::core::Result<ID3D12PipelineState> {
                    let mut formats = [DXGI_FORMAT(0); 8];
                    formats[0] = format;
                    device.CreateGraphicsPipelineState(&D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                        pRootSignature: mem::transmute_copy(&ui_root),
                        VS: code(shaders::UI_VS),
                        PS: code(shaders::UI_PS),
                        BlendState: blend,
                        SampleMask: u32::MAX,
                        RasterizerState: D3D12_RASTERIZER_DESC {
                            FillMode: D3D12_FILL_MODE_SOLID,
                            CullMode: D3D12_CULL_MODE_NONE,
                            DepthClipEnable: true.into(),
                            ..Default::default()
                        },
                        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                        NumRenderTargets: 1,
                        RTVFormats: formats,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        ..Default::default()
                    })
                };
            let ui_psos = [
                pipeline_state(RTV_FORMATS[0])?,
                pipeline_state(RTV_FORMATS[1])?,
                pipeline_state(RTV_FORMATS[2])?,
            ];
            let compute = |raw_bytes: &[u8]| -> windows::core::Result<ID3D12PipelineState> {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: mem::transmute_copy(&glass_root),
                    CS: code(raw_bytes),
                    ..Default::default()
                })
            };
            let down_pipeline_state = compute(shaders::GLASS_DOWN)?;
            let up_pipeline_state = compute(shaders::GLASS_UP)?;
            let ring = MappedBuffer::new(&device, D3D12_HEAP_TYPE_UPLOAD, TOTAL_BYTES as u64)?;
            let atlas = committed(
                &device,
                D3D12_HEAP_TYPE_DEFAULT,
                &texture_desc(
                    ATLAS_SIZE,
                    ATLAS_SIZE,
                    DXGI_FORMAT_R8_UNORM,
                    D3D12_RESOURCE_FLAG_NONE,
                ),
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;
            let views = Views {
                heap: descriptor_heap(
                    &device,
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    DESCRIPTORS,
                    true,
                )?,
                cpu_uavs: descriptor_heap(
                    &device,
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    3,
                    false,
                )?,
                step: device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
            };
            for item in [SRV_ATLAS, SRV_ATLAS_NO_GLASS] {
                device.CreateShaderResourceView(
                    &atlas,
                    Some(&srv_desc(DXGI_FORMAT_R8_UNORM)),
                    views.cpu(item),
                );
            }
            device.CreateShaderResourceView(
                None::<&ID3D12Resource>,
                Some(&srv_desc(GLASS_FORMAT)),
                views.cpu(SRV_NULL),
            );
            for index in 0..TARGET_SRVS as u32 {
                device.CreateShaderResourceView(
                    None::<&ID3D12Resource>,
                    Some(&srv_desc(GLASS_FORMAT)),
                    views.cpu(SRV_TARGET + index),
                );
            }
            let glass =
                Self::glass_textures(&device, &views, specification.width, specification.height)?;
            Ok(Self {
                core: FrameCore::new(specification),
                params: parameters,
                mode: chosen_mode,
                gate: UiGate::new(),
                plan: BlurPlan::default(),
                ui_root,
                glass_root,
                ui_psos,
                down_pso: down_pipeline_state,
                up_pso: up_pipeline_state,
                ring,
                glass,
                scratch: None,
                atlas,
                atlas_state: D3D12_RESOURCE_STATE_COPY_DEST,
                views,
                target_srv_fences: [0; TARGET_SRVS],
                next_target_srv: 0,
                pending_target_srv: None,
            })
        }
    }

    fn glass_textures(
        device: &ID3D12Device,
        views: &Views,
        width: u32,
        height: u32,
    ) -> Result<[ID3D12Resource; 3]> {
        let sizes = level_sizes(width, height);
        let make = |number: usize| {
            committed(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                &texture_desc(
                    sizes[number].width,
                    sizes[number].height,
                    GLASS_FORMAT,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ),
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )
        };
        let glass = [make(0)?, make(1)?, make(2)?];
        let uav = uav_desc(GLASS_FORMAT);
        let srv = srv_desc(GLASS_FORMAT);
        unsafe {
            for (index, (s, u)) in [
                (Some(SRV_A), UAV_A),
                (Some(SRV_B), UAV_B),
                (Some(SRV_C), UAV_C),
            ]
            .into_iter()
            .enumerate()
            {
                if let Some(s) = s {
                    device.CreateShaderResourceView(&glass[index], Some(&srv), views.cpu(s));
                }
                device.CreateUnorderedAccessView(
                    &glass[index],
                    None::<&ID3D12Resource>,
                    Some(&uav),
                    views.cpu(u),
                );
                device.CreateUnorderedAccessView(
                    &glass[index],
                    None::<&ID3D12Resource>,
                    Some(&uav),
                    views.cpu_only_uav(index as u32),
                );
            }
        }
        Ok(glass)
    }

    pub fn spec(&self) -> OutputSpec {
        self.core.spec()
    }

    pub fn gate(&self) -> &UiGate {
        &self.gate
    }

    pub fn mode(&self) -> OutputMode {
        self.mode
    }

    pub fn frame(&self) -> &FrameCore {
        &self.core
    }

    pub fn displayed(&self) -> Option<Stamp> {
        self.core.shown_stamp()
    }

    pub fn missed_revisions(&self) -> u64 {
        self.core.missed_revisions()
    }

    pub fn rejected_packets(&self) -> u64 {
        self.core.rejected_packets()
    }

    pub fn set_output_mode(&mut self, chosen_mode: OutputMode) {
        self.mode = chosen_mode;
    }

    pub fn prepare_target(&mut self, gpu: &mut Gpu, rtv_format: DXGI_FORMAT) -> Result<()> {
        let (resource_format, view_format) = scratch_formats(rtv_format)?;
        if self
            .scratch
            .as_ref()
            .is_some_and(|this_scratch| this_scratch.rtv_format == rtv_format)
        {
            return Ok(());
        }
        gpu.idle()?;
        let specification = self.core.spec();
        let device = gpu.device.clone();
        let resource = committed(
            &device,
            D3D12_HEAP_TYPE_DEFAULT,
            &texture_desc(
                specification.width,
                specification.height,
                resource_format,
                D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ),
            state(SCRATCH_REST),
        )?;
        unsafe {
            device.CreateShaderResourceView(
                &resource,
                Some(&srv_desc(view_format)),
                self.views.cpu(SRV_SCRATCH),
            );
        }
        self.scratch = Some(Scratch {
            #[cfg(feature = "probe-hooks")]
            clear_rtv: clear_view(&device, &resource, view_format)?,
            res: resource,
            rtv_format,
        });
        Ok(())
    }

    pub fn resize(&mut self, gpu: &mut Gpu, width: u32, height: u32) -> Result<OutputSpec> {
        if self.core.has_pending() {
            return Err(FrameError::PendingFrame.into());
        }
        if width == 0 || height == 0 {
            return Err(windows::core::Error::from(E_INVALIDARG).into());
        }
        let specification = self.spec().resized(width, height);
        // Stage independent descriptors as well as surfaces. The host uploads
        // the atlas again before its first packet in the new epoch.
        let mut following = Self::new(gpu, specification, self.params, self.mode)?;
        if let Some(this_scratch) = &self.scratch {
            following.prepare_target(gpu, this_scratch.rtv_format)?;
        }
        gpu.idle()?;
        following.gate.publish(self.gate.open());
        *self = following;
        Ok(specification)
    }

    pub fn upload_atlas(&mut self, gpu: &mut Gpu, atlas: &GlyphAtlas) -> Result<()> {
        if self.core.has_pending() {
            return Err(RenderError::Frame(FrameError::PendingFrame));
        }
        let target = self.atlas.clone();
        upload_texture(
            gpu,
            &target,
            atlas.pixels(),
            self.atlas_state,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        )?;
        self.atlas_state = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        self.core.uploaded(atlas.generation(), atlas.revision())?;
        Ok(())
    }

    fn pick_target_srv(&mut self, completed: u64) -> Option<usize> {
        (0..TARGET_SRVS)
            .map(|index| (self.next_target_srv + index) % TARGET_SRVS)
            .find(|&item| self.target_srv_fences[item] <= completed)
    }

    /// Terminal pass. The host rebinds descriptors, root signatures, pipeline,
    /// render targets, topology, viewport and scissor before further drawing.
    /// Records the UI for `packet` into `target`; on success the caller must
    /// call `submitted` with the fence that follows the command list, or
    /// `abandon` if the list is never executed.
    pub fn record_into_target(
        &mut self,
        gpu: &Gpu,
        list: &ID3D12GraphicsCommandList,
        packet: &FramePacket,
        target: &ExternalTarget,
        completed_fence: u64,
    ) -> Result<Recorded> {
        let gate = self.gate.open();
        if gate == 0 {
            return Ok(Recorded::default());
        }
        let descriptor = unsafe { target.resource.GetDesc() };
        check_target(
            &descriptor,
            target.width,
            target.height,
            target.rtv_format,
            target.supports_srv,
        )?;
        let specification = self.core.spec();
        if (target.width, target.height) != (specification.width, specification.height) {
            return Err(RenderError::TargetSize {
                expected: (specification.width, specification.height),
                got: (target.width, target.height),
            });
        }
        let pipeline_state = pso_index(target.rtv_format)?;
        check_mode(target.rtv_format, self.mode)?;
        let initial = external_state(target.initial_state)?;
        let final_state = external_state(target.final_state)?;
        let Some(frame) = self
            .core
            .begin(packet, gate, completed_fence, self.ring.bytes_mut())?
        else {
            if initial == final_state {
                return Ok(Recorded::default());
            }
            unsafe {
                list.ResourceBarrier(&[transition(
                    target.resource,
                    target.initial_state,
                    target.final_state,
                )]);
            }
            return Ok(Recorded {
                commands: 1,
                ..Recorded::default()
            });
        };
        let mut chosen_plan = self.plan;
        plan_for(
            &frame,
            specification.width,
            specification.height,
            &mut chosen_plan,
        );
        self.plan = chosen_plan;
        let mut source = FrameSource::ScratchCopy;
        let mut frame_view = SRV_SCRATCH;
        if !chosen_plan.is_empty()
            && target.supports_srv
            && let Some(i) = self.pick_target_srv(completed_fence)
        {
            let (_, resource_view) = match scratch_formats(target.rtv_format) {
                Ok(v) => v,
                Err(error) => {
                    self.core.cancel()?;
                    return Err(error);
                }
            };
            unsafe {
                gpu.device.CreateShaderResourceView(
                    target.resource,
                    Some(&srv_desc(resource_view)),
                    self.views.cpu(SRV_TARGET + i as u32),
                );
            }
            self.pending_target_srv = Some(i);
            source = FrameSource::TargetSrv;
            frame_view = SRV_TARGET + i as u32;
        }
        if !chosen_plan.is_empty() && source == FrameSource::ScratchCopy {
            let succeeded = self.scratch.as_ref().is_some_and(|this_scratch| {
                scratch_formats(this_scratch.rtv_format).ok()
                    == scratch_formats(target.rtv_format).ok()
            });
            if !succeeded {
                self.core.cancel()?;
                return Err(RenderError::NoScratch);
            }
        }
        let slot = frame.shown.slot;
        let pass = TargetPass {
            width: specification.width,
            height: specification.height,
            initial,
            final_state,
            source,
            output_scale: self.mode.ui_scale(),
        };
        let mut exec = D3dExec {
            r: self,
            list,
            target,
            slot,
            pso: &self.ui_psos[pipeline_state],
            frame_view,
            glass: !chosen_plan.is_empty(),
            commands: 0,
            heaps_set: false,
            compute_bound: false,
            graphics_bound: false,
        };
        let draws = record(&frame, &chosen_plan, pass, self.params, &mut exec);
        let commands = exec.commands;
        Ok(Recorded {
            commands,
            draws,
            slot: Some(slot),
            replay: frame.replay,
            stamp: Some(frame.shown.stamp),
        })
    }

    pub fn submitted(&mut self, fence: u64) -> Result<()> {
        self.core.commit(fence)?;
        if let Some(this_pending_target_srv) = self.pending_target_srv.take() {
            self.target_srv_fences[this_pending_target_srv] = fence;
            self.next_target_srv = (this_pending_target_srv + 1) % TARGET_SRVS;
        }
        Ok(())
    }

    pub fn abandon(&mut self) -> Result<()> {
        self.pending_target_srv = None;
        self.core.cancel()?;
        Ok(())
    }

    #[cfg(feature = "probe-hooks")]
    pub fn poison_scratch(
        &self,
        list: &ID3D12GraphicsCommandList,
        frame: [f32; 4],
        glass: [f32; 4],
    ) {
        unsafe {
            list.SetDescriptorHeaps(&[Some(self.views.heap.clone())]);
            if let Some(this_scratch) = &self.scratch {
                let remainder = state(SCRATCH_REST);
                list.ResourceBarrier(&[transition(
                    &this_scratch.res,
                    remainder,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                )]);
                list.ClearRenderTargetView(
                    this_scratch.clear_rtv.GetCPUDescriptorHandleForHeapStart(),
                    &frame,
                    None,
                );
                list.ResourceBarrier(&[transition(
                    &this_scratch.res,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    remainder,
                )]);
            }
            for (index, uav) in [UAV_A, UAV_B, UAV_C].into_iter().enumerate() {
                list.ClearUnorderedAccessViewFloat(
                    self.views.gpu(uav),
                    self.views.cpu_only_uav(index as u32),
                    &self.glass[index],
                    &glass,
                    &[],
                );
            }
        }
    }
}

struct D3dExec<'a> {
    r: &'a UiRenderer,
    list: &'a ID3D12GraphicsCommandList,
    target: &'a ExternalTarget<'a>,
    slot: usize,
    pso: &'a ID3D12PipelineState,
    frame_view: u32,
    glass: bool,
    commands: u32,
    heaps_set: bool,
    compute_bound: bool,
    graphics_bound: bool,
}

impl D3dExec<'_> {
    fn resource(&self, res: Res) -> Option<&ID3D12Resource> {
        match res {
            Res::Target => Some(self.target.resource),
            Res::Scratch => self
                .r
                .scratch
                .as_ref()
                .map(|this_scratch| &this_scratch.res),
            Res::A => Some(&self.r.glass[0]),
            Res::B => Some(&self.r.glass[1]),
            Res::C => Some(&self.r.glass[2]),
        }
    }

    fn heaps(&mut self) {
        if !self.heaps_set {
            unsafe {
                self.list
                    .SetDescriptorHeaps(&[Some(self.r.views.heap.clone())])
            };
            self.commands += 1;
            self.heaps_set = true;
        }
    }
}

impl Exec for D3dExec<'_> {
    fn transition(&mut self, transitions: &[Transition]) {
        let mut present = [0usize; 4];
        let mut n = 0;
        for (index, &(res, _, _)) in transitions.iter().take(4).enumerate() {
            if self.resource(res).is_some() {
                present[n] = index;
                n += 1;
            }
        }
        if n == 0 {
            return;
        }
        let packed: [D3D12_RESOURCE_BARRIER; 4] = array::from_fn(|k| {
            let (res, origin, destination) = transitions[present[k.min(n - 1)]];
            let resource_result = self.resource(res).unwrap_or(self.target.resource);
            transition(resource_result, state(origin), state(destination))
        });
        unsafe { self.list.ResourceBarrier(&packed[..n]) };
        self.commands += 1;
    }

    fn copy_to_scratch(&mut self, area: [i32; 4]) {
        let Some(scratch) = self.r.scratch.as_ref() else {
            return;
        };
        let d3_d12_box = D3D12_BOX {
            left: area[0].max(0) as u32,
            top: area[1].max(0) as u32,
            front: 0,
            right: (area[2].max(0) as u32).min(self.target.width),
            bottom: (area[3].max(0) as u32).min(self.target.height),
            back: 1,
        };
        if d3_d12_box.right <= d3_d12_box.left || d3_d12_box.bottom <= d3_d12_box.top {
            return;
        }
        unsafe {
            self.list.CopyTextureRegion(
                &copy_location_sub(&scratch.res),
                d3_d12_box.left,
                d3_d12_box.top,
                0,
                &copy_location_sub(self.target.resource),
                Some(&d3_d12_box),
            );
        }
        self.commands += 1;
    }

    fn blur(&mut self, level: usize, constants: &GlassConstants, groups: [u32; 3]) {
        self.heaps();
        let (source, target) = [(self.frame_view, UAV_A), (SRV_A, UAV_B), (SRV_B, UAV_C)][level];
        let pipeline_state = if level == 2 {
            &self.r.up_pso
        } else {
            &self.r.down_pso
        };
        let dw = constants.dwords();
        unsafe {
            if !self.compute_bound {
                self.list.SetComputeRootSignature(&self.r.glass_root);
                self.compute_bound = true;
                self.commands += 1;
            }
            self.list.SetPipelineState(pipeline_state);
            self.list
                .SetComputeRoot32BitConstants(0, dw.len() as u32, dw.as_ptr().cast(), 0);
            self.list
                .SetComputeRootDescriptorTable(1, self.r.views.gpu(source));
            self.list
                .SetComputeRootDescriptorTable(2, self.r.views.gpu(target));
            self.list.Dispatch(groups[0], groups[1], groups[2]);
        }
        self.commands += 5;
    }

    fn draw(&mut self, constants: &UiConstants, instances: u32) {
        self.heaps();
        let dw = constants.dwords();
        unsafe {
            if !self.graphics_bound {
                let viewport = D3D12_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: self.target.width as f32,
                    Height: self.target.height as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                };
                let scissor = RECT {
                    left: 0,
                    top: 0,
                    right: self.target.width as i32,
                    bottom: self.target.height as i32,
                };
                self.list.SetGraphicsRootSignature(&self.r.ui_root);
                self.list.SetPipelineState(self.pso);
                self.list
                    .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                self.list.RSSetViewports(&[viewport]);
                self.list.RSSetScissorRects(&[scissor]);
                self.list
                    .OMSetRenderTargets(1, Some(&self.target.rtv), false, None);
                self.list.SetGraphicsRootShaderResourceView(
                    1,
                    self.r.ring.gpu_va() + UploadRing::quad_offset(self.slot) as u64,
                );
                self.list.SetGraphicsRootShaderResourceView(
                    2,
                    self.r.ring.gpu_va() + UploadRing::clip_offset(self.slot) as u64,
                );
                let table = if self.glass {
                    SRV_ATLAS
                } else {
                    SRV_ATLAS_NO_GLASS
                };
                self.list
                    .SetGraphicsRootDescriptorTable(3, self.r.views.gpu(table));
                self.graphics_bound = true;
                self.commands += 9;
            }
            self.list
                .SetGraphicsRoot32BitConstants(0, dw.len() as u32, dw.as_ptr().cast(), 0);
            self.list.DrawInstanced(4, instances, 0, 0);
        }
        self.commands += 2;
    }
}

/// Composites a premultiplied linear UI tile over an encoded scene and writes
/// the result encoded once for the output mode.
pub struct ResolvePass {
    extents: Cell<[[u64; 2]; 3]>,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    step: u32,
}

pub struct ResolveViews<'a> {
    pub ui_tile: (&'a ID3D12Resource, DXGI_FORMAT),
    pub scene: (&'a ID3D12Resource, DXGI_FORMAT),
    pub output: (&'a ID3D12Resource, DXGI_FORMAT),
}

impl ResolvePass {
    pub fn new(gpu: &Gpu) -> Result<Self> {
        let device = &gpu.device;
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, shaders::RESOLVE)?;
            let pipeline_state =
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: mem::transmute_copy(&root),
                    CS: code(shaders::RESOLVE),
                    ..Default::default()
                })?;
            let heap = descriptor_heap(device, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 3, true)?;
            let step =
                device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            Ok(Self {
                extents: Default::default(),
                root,
                pso: pipeline_state,
                heap,
                step,
            })
        }
    }

    fn cpu(&self, number: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: unsafe { self.heap.GetCPUDescriptorHandleForHeapStart() }.ptr
                + (number * self.step) as usize,
        }
    }

    fn gpu(&self, number: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: unsafe { self.heap.GetGPUDescriptorHandleForHeapStart() }.ptr
                + (number * self.step) as u64,
        }
    }

    pub fn bind(&self, gpu: &Gpu, resolve_views: &ResolveViews) {
        unsafe {
            self.extents.set(
                [
                    resolve_views.ui_tile.0,
                    resolve_views.scene.0,
                    resolve_views.output.0,
                ]
                .map(|item| {
                    let d = item.GetDesc();
                    [d.Width, d.Height as u64]
                }),
            );
            gpu.device.CreateShaderResourceView(
                resolve_views.ui_tile.0,
                Some(&srv_desc(resolve_views.ui_tile.1)),
                self.cpu(0),
            );
            gpu.device.CreateShaderResourceView(
                resolve_views.scene.0,
                Some(&srv_desc(resolve_views.scene.1)),
                self.cpu(1),
            );
            gpu.device.CreateUnorderedAccessView(
                resolve_views.output.0,
                None::<&ID3D12Resource>,
                Some(&uav_desc(resolve_views.output.1)),
                self.cpu(2),
            );
        }
    }

    pub fn record(
        &self,
        list: &ID3D12GraphicsCommandList,
        resolve_constants: &ResolveConstants,
    ) -> Result<()> {
        if !resolve_constants.fits(self.extents.get()) {
            return Err(windows::core::Error::from(E_INVALIDARG).into());
        }
        let dw = resolve_constants.dwords();
        unsafe {
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetComputeRoot32BitConstants(0, dw.len() as u32, dw.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, self.gpu(0));
            list.SetComputeRootDescriptorTable(2, self.gpu(2));
            list.Dispatch(
                resolve_constants.size[0].div_ceil(8),
                resolve_constants.size[1].div_ceil(8),
                1,
            );
        }
        Ok(())
    }
}

/// Launcher-owned, immutable between background changes. No full-frame CPU
/// uploads or readback on the animation path.
pub struct Background(ID3D12Resource);
impl Background {
    pub fn upload(gpu: &mut Gpu, picture: &Image) -> Result<Self> {
        let resource = committed(
            &gpu.device,
            D3D12_HEAP_TYPE_DEFAULT,
            &texture_desc(
                picture.width,
                picture.height,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D12_RESOURCE_FLAG_NONE,
            ),
            D3D12_RESOURCE_STATE_COMMON,
        )?;
        upload_texture(
            gpu,
            &resource,
            &picture.rgba,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )?;
        Ok(Self(resource))
    }
    pub fn restore(&self, list: &ID3D12GraphicsCommandList, target: &ExternalTarget) -> Result<()> {
        unsafe {
            let d = self.0.GetDesc();
            check_target(
                &target.resource.GetDesc(),
                d.Width as u32,
                d.Height,
                DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
                false,
            )?;
            list.ResourceBarrier(&[transition(
                target.resource,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list.CopyResource(target.resource, &self.0);
            list.ResourceBarrier(&[transition(
                target.resource,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PRESENT,
            )]);
        }
        Ok(())
    }
}
impl ExternalTarget<'_> {
    pub fn capture_sdr(&self, gpu: &mut Gpu) -> Result<Image> {
        check_target(
            &unsafe { self.resource.GetDesc() },
            self.width,
            self.height,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            false,
        )?;
        let mut picture = Image::new(self.width, self.height);
        read_texture(gpu, self.resource, self.final_state, &mut picture.rgba)?;
        Ok(picture)
    }
}
