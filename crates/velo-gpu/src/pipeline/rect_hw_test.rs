//! Native GB202 D3D12 hardware equivalence + GBV validation test for
//! pure-native zero-GS `TOPO(19)` (`rect_list_ms` and `rect_expand_vs`) vs
//! `rect_list_gs` (`RectMode::GeometryShader`).

use std::ffi::CStr;
use std::ffi::c_void;
use std::fs;
use std::mem;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::ptr;
use std::slice;
use velo_shader::emit::RECT_DRAW_DWORDS;
use velo_shader::emit::RECT_DRAW_REGISTER;
use velo_shader::emit::RECT_DRAW_SPACE;
use velo_shader::emit::ROOT_CBV_SPACE;
use windows::Win32;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D::{
    D3D_FEATURE_LEVEL_12_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIFactory4,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::{Interface, s};

use super::{Sub, create_rect_mesh_signature};

const RT_W: u32 = 64;
const RT_H: u32 = 64;
const RT_PIXELS: usize = (RT_W * RT_H) as usize;
const RT_ROW_PITCH: u32 = RT_W * 16; // 1024 bytes (multiple of 256)
const BG_SENTINEL: [f32; 4] = [-999.0, -999.0, -999.0, -999.0];
const VERT_STRIDE_INST: usize = 128;

#[repr(C)]
#[derive(Clone, Copy)]
struct SynthVertex {
    pos: [f32; 4],
    uv: [f32; 2],
    flat_f: f32,
    flat_u: u32,
}

impl Default for SynthVertex {
    fn default() -> Self {
        Self {
            pos: [f32::NAN; 4],
            uv: [0.0; 2],
            flat_f: 0.0,
            flat_u: 0,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn make_rect_verts(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    corner_slot: usize,
    ccw: bool,
    uv_base: [f32; 2],
    flat_f_base: f32,
    flat_u_base: u32,
) -> [SynthVertex; 3] {
    let synth_vertex = SynthVertex {
        pos: [x0, y0, 0.5, 1.0],
        uv: [uv_base[0], uv_base[1]],
        flat_f: flat_f_base,
        flat_u: flat_u_base,
    };
    let this_synth_vertex = SynthVertex {
        pos: [x0, y1, 0.5, 1.0],
        uv: [uv_base[0], uv_base[1] + 0.5],
        flat_f: flat_f_base + 10.0,
        flat_u: flat_u_base + 100,
    };
    let second = SynthVertex {
        pos: [x1, y0, 0.5, 1.0],
        uv: [uv_base[0] + 0.5, uv_base[1]],
        flat_f: flat_f_base + 20.0,
        flat_u: flat_u_base + 200,
    };
    let (p_a, p_b) = if ccw {
        (second, this_synth_vertex)
    } else {
        (this_synth_vertex, second)
    };
    let mut output = match corner_slot {
        0 => [synth_vertex, p_a, p_b],
        1 => [p_b, synth_vertex, p_a],
        2 => [p_a, p_b, synth_vertex],
        _ => unreachable!(),
    };
    output[0].flat_f = flat_f_base;
    output[0].flat_u = flat_u_base;
    output[1].flat_f = flat_f_base + 11.25;
    output[1].flat_u = flat_u_base + 101;
    output[2].flat_f = flat_f_base + 22.5;
    output[2].flat_u = flat_u_base + 202;
    output
}

fn make_nan_rect() -> [SynthVertex; 3] {
    let nan = f32::from_bits(0xffff_ffff);
    let synth_vertex = SynthVertex {
        pos: [nan, nan, nan, nan],
        uv: [0.0, 0.0],
        flat_f: 0.0,
        flat_u: 0,
    };
    [synth_vertex, synth_vertex, synth_vertex]
}

fn make_behind_camera_rect(x0: f32, y0: f32, x1: f32, y1: f32) -> [SynthVertex; 3] {
    let mut rect_verts = make_rect_verts(x0, y0, x1, y1, 0, false, [0.1, 0.2], 5.0, 7);
    rect_verts[0].pos[3] = 0.0;
    rect_verts[1].pos[3] = -1.0;
    rect_verts[2].pos[3] = -2.0;
    rect_verts
}

fn blackwell_agility_gbv_device() -> (ID3D12Device, bool, bool, &'static str) {
    // SAFETY: loads Agility SDK 1.620.2 (`.\D3D12\`) with Debug Layer + GBV on GB202.
    unsafe {
        let dxgi: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let mut i = 0;
        while let Ok(adapter) = dxgi.EnumAdapters1(i) {
            i += 1;
            let descriptor = adapter.GetDesc1().unwrap();
            let name = String::from_utf16_lossy(&descriptor.Description)
                .trim_end_matches('\0')
                .to_owned();
            if descriptor.VendorId == 0x10de
                && ((name.contains("RTX PRO 6000") && name.contains("Blackwell"))
                    || (name.contains("NVIDIA GeForce RTX 5090") && !name.contains("Laptop")))
            {
                println!(
                    "GB202 adapter: {name} ({:04x}:{:04x})",
                    descriptor.VendorId, descriptor.DeviceId
                );
                let mut config: Option<ID3D12SDKConfiguration1> = None;
                if D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut config).is_ok()
                    && let Some(config) = config
                    && let Ok(factory) =
                        config.CreateDeviceFactory::<_, ID3D12DeviceFactory>(620, s!(".\\D3D12\\"))
                {
                    let (debug_on, gbv_on) =
                        match factory.GetConfigurationInterface::<ID3D12Debug>(&CLSID_D3D12Debug) {
                            Ok(debug) => {
                                debug.EnableDebugLayer();
                                let gbv = if let Ok(d1) = debug.cast::<ID3D12Debug1>() {
                                    d1.SetEnableGPUBasedValidation(true);
                                    true
                                } else {
                                    false
                                };
                                (true, gbv)
                            }
                            Err(error) => {
                                println!("Agility ID3D12Debug unavailable: {error:?}");
                                (false, false)
                            }
                        };
                    let mut device: Option<ID3D12Device> = None;
                    factory
                        .CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)
                        .expect("Agility 1.620.2 CreateDevice on GB202");
                    return (device.unwrap(), debug_on, gbv_on, "agility-1.620.2");
                }
                let mut debug: Option<ID3D12Debug> = None;
                let (debug_on, gbv_on) = if D3D12GetDebugInterface(&mut debug).is_ok()
                    && let Some(debug) = debug
                {
                    debug.EnableDebugLayer();
                    let gbv = if let Ok(d1) = debug.cast::<ID3D12Debug1>() {
                        d1.SetEnableGPUBasedValidation(true);
                        true
                    } else {
                        false
                    };
                    (true, gbv)
                } else {
                    (false, false)
                };
                let mut device = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
                return (device.unwrap(), debug_on, gbv_on, "system");
            }
        }
    }
    panic!("GB202 hardware test requires NVIDIA RTX PRO 6000 Blackwell or NVIDIA GeForce RTX 5090");
}

fn drain_info_queue(device: &ID3D12Device, context: &str) -> (bool, usize) {
    let Ok(details) = device.cast::<ID3D12InfoQueue>() else {
        return (false, 0);
    };
    let mut bad = 0usize;
    // SAFETY: valid D3D12InfoQueue attached to live device.
    unsafe {
        let total = details.GetNumStoredMessages();
        for index in 0..total {
            let mut length = 0usize;
            if details.GetMessage(index, None, &mut length).is_ok() && length > 0 {
                let mut buffer = vec![0u8; length];
                let notice = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if details.GetMessage(index, Some(notice), &mut length).is_ok() {
                    let sev = (*notice).Severity;
                    if matches!(
                        sev,
                        D3D12_MESSAGE_SEVERITY_CORRUPTION
                            | D3D12_MESSAGE_SEVERITY_ERROR
                            | D3D12_MESSAGE_SEVERITY_WARNING
                    ) {
                        let contents =
                            CStr::from_ptr((*notice).pDescription.cast()).to_string_lossy();
                        eprintln!("D3D12 [{context}] ({sev:?}): {contents}");
                        bad += 1;
                    }
                }
            }
        }
        details.ClearStoredMessages();
    }
    (true, bad)
}

fn create_buffer(
    device: &ID3D12Device,
    heap_type: D3D12_HEAP_TYPE,
    size: u64,
    flag_bits: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: heap_type,
        ..Default::default()
    };
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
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
        ..Default::default()
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: valid device and resource descriptor.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                initial_state,
                None,
                &mut resource,
            )
            .expect("CreateCommittedResource(buffer)");
    }
    resource.unwrap()
}

fn upload_bytes<T: Copy>(resource: &ID3D12Resource, slice: &[T]) {
    // SAFETY: upload heap buffer sized >= slice byte length.
    unsafe {
        let mut pointer: *mut c_void = ptr::null_mut();
        resource
            .Map(0, None, Some(&mut pointer))
            .expect("Map(upload)");
        ptr::copy_nonoverlapping(
            slice.as_ptr().cast::<u8>(),
            pointer.cast::<u8>(),
            mem::size_of_val(slice),
        );
        resource.Unmap(0, None);
    }
}

fn create_root_sig(device: &ID3D12Device, with_rect_consts: bool) -> ID3D12RootSignature {
    let mut parameters = vec![D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: 0,
                RegisterSpace: ROOT_CBV_SPACE,
                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
            },
        },
        ShaderVisibility: if with_rect_consts {
            D3D12_SHADER_VISIBILITY_MESH
        } else {
            D3D12_SHADER_VISIBILITY_VERTEX
        },
    }];
    if with_rect_consts {
        parameters.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: RECT_DRAW_REGISTER,
                    RegisterSpace: RECT_DRAW_SPACE,
                    Num32BitValues: RECT_DRAW_DWORDS,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_MESH,
        });
    }
    let descriptor = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
                ..Default::default()
            },
        },
    };
    let mut blob = None;
    let mut error = None;
    // SAFETY: `params` outlives serialization.
    unsafe {
        D3D12SerializeVersionedRootSignature(&descriptor, &mut blob, Some(&mut error))
            .unwrap_or_else(|this_error| {
                let notice = error
                    .map(|item| {
                        let from_raw_parts_result = slice::from_raw_parts(
                            item.GetBufferPointer().cast::<u8>(),
                            item.GetBufferSize(),
                        );
                        String::from_utf8_lossy(from_raw_parts_result).into_owned()
                    })
                    .unwrap_or_default();
                panic!("SerializeVersionedRootSignature failed: {this_error:?}: {notice}");
            });
        let blob = blob.unwrap();
        let raw_bytes =
            slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device
            .CreateRootSignature(0, raw_bytes)
            .expect("CreateRootSignature")
    }
}

fn default_blend() -> D3D12_BLEND_DESC {
    let mut d3_d12_blend_descriptor = D3D12_BLEND_DESC::default();
    d3_d12_blend_descriptor.RenderTarget[0].RenderTargetWriteMask =
        D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
    d3_d12_blend_descriptor
}

fn raster_desc(cull: D3D12_CULL_MODE, ccw: bool) -> D3D12_RASTERIZER_DESC {
    D3D12_RASTERIZER_DESC {
        FillMode: D3D12_FILL_MODE_SOLID,
        CullMode: cull,
        FrontCounterClockwise: ccw.into(),
        DepthClipEnable: true.into(),
        ..Default::default()
    }
}

fn make_gfx_pso(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    raw_bytes: &[u8],
    bytes: Option<&[u8]>,
    ps: &[u8],
    cull: D3D12_CULL_MODE,
    ccw: bool,
) -> ID3D12PipelineState {
    let mut descriptor = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        // SAFETY: borrowed COM pointer not released by desc.
        pRootSignature: unsafe { mem::transmute_copy(root) },
        VS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: raw_bytes.as_ptr().cast(),
            BytecodeLength: raw_bytes.len(),
        },
        PS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: ps.as_ptr().cast(),
            BytecodeLength: ps.len(),
        },
        BlendState: default_blend(),
        SampleMask: u32::MAX,
        RasterizerState: raster_desc(cull, ccw),
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    };
    descriptor.RTVFormats[0] = DXGI_FORMAT_R32G32B32A32_FLOAT;
    if let Some(gs) = bytes {
        descriptor.GS = D3D12_SHADER_BYTECODE {
            pShaderBytecode: gs.as_ptr().cast(),
            BytecodeLength: gs.len(),
        };
    }
    // SAFETY: bytecode slices and root outlive PSO creation.
    let resource = unsafe { device.CreateGraphicsPipelineState(&descriptor) };
    mem::forget(descriptor.pRootSignature);
    resource.expect("CreateGraphicsPipelineState")
}

fn make_ms_pso(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    raw_bytes: &[u8],
    bytes: &[u8],
    cull: D3D12_CULL_MODE,
    ccw: bool,
) -> ID3D12PipelineState {
    #[repr(C)]
    struct MsStream {
        root: Sub<*mut c_void>,
        ms: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D3D12_DEPTH_STENCIL_DESC>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        samples: Sub<DXGI_SAMPLE_DESC>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
    }
    let mut targets = D3D12_RT_FORMAT_ARRAY {
        NumRenderTargets: 1,
        ..Default::default()
    };
    targets.RTFormats[0] = DXGI_FORMAT_R32G32B32A32_FLOAT;
    let mut stream = MsStream {
        root: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
            root.as_raw(),
        ),
        ms: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS,
            D3D12_SHADER_BYTECODE {
                pShaderBytecode: raw_bytes.as_ptr().cast(),
                BytecodeLength: raw_bytes.len(),
            },
        ),
        ps: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS,
            D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
        ),
        blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, default_blend()),
        mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, u32::MAX),
        raster: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
            raster_desc(cull, ccw),
        ),
        depth: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
            D3D12_DEPTH_STENCIL_DESC::default(),
        ),
        targets: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
            targets,
        ),
        samples: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
            DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
        ),
        topology: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
            D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        ),
    };
    let dev2: ID3D12Device2 = device.cast().expect("ID3D12Device2 required");
    let descriptor = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: mem::size_of::<MsStream>(),
        pPipelineStateSubobjectStream: ptr::from_mut(&mut stream).cast(),
    };
    // SAFETY: `stream` and referenced slices outlive `CreatePipelineState`.
    unsafe { dev2.CreatePipelineState(&descriptor) }.expect("CreatePipelineState(MS)")
}

struct GpuRunner {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList7,
    fence: ID3D12Fence,
    fence_val: u64,
    event: HANDLE,
    rt: ID3D12Resource,
    rtv_heap: ID3D12DescriptorHeap,
    rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    readback: ID3D12Resource,
    vbuf: ID3D12Resource,
}

impl Drop for GpuRunner {
    fn drop(&mut self) {
        // SAFETY: valid Win32 event handle created in `new`.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

impl GpuRunner {
    fn new(device: ID3D12Device) -> Self {
        // SAFETY: valid live GB202 D3D12Device.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue");
            let allocation: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("CreateCommandAllocator");
            let list7: ID3D12GraphicsCommandList7 = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
                .expect("CreateCommandList7");
            list7.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();

            let rt_descriptor = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(RT_W),
                Height: RT_H,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let clear = D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                Anonymous: D3D12_CLEAR_VALUE_0 { Color: BG_SENTINEL },
            };
            let mut resource: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &rt_descriptor,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    Some(&clear),
                    &mut resource,
                )
                .expect("CreateCommittedResource(RT)");
            let rt = resource.unwrap();

            let rtv_heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .expect("CreateDescriptorHeap(RTV)");
            let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&rt, None, rtv);

            let readback = create_buffer(
                &device,
                D3D12_HEAP_TYPE_READBACK,
                u64::from(RT_ROW_PITCH * RT_H),
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let vbuf = create_buffer(
                &device,
                D3D12_HEAP_TYPE_UPLOAD,
                (VERT_STRIDE_INST * 8 * mem::size_of::<SynthVertex>()) as u64,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            Self {
                device,
                queue,
                alloc: allocation,
                list: list7,
                fence,
                fence_val: 0,
                event,
                rt,
                rtv_heap,
                rtv,
                readback,
                vbuf,
            }
        }
    }

    fn upload_verts(&self, verts: &[SynthVertex]) {
        upload_bytes(&self.vbuf, verts);
    }

    fn render_and_readback(
        &mut self,
        context: &str,
        record_draw: impl FnOnce(&ID3D12GraphicsCommandList7, u64),
    ) -> Vec<[f32; 4]> {
        // SAFETY: synchronized command allocator/list reuse after GPU fence wait.
        unsafe {
            let _keep_heap = &self.rtv_heap;
            self.alloc.Reset().unwrap();
            self.list.Reset(&self.alloc, None).unwrap();

            let d3_d12_viewport = D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: RT_W as f32,
                Height: RT_H as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let area = Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: RT_W as i32,
                bottom: RT_H as i32,
            };
            self.list.RSSetViewports(&[d3_d12_viewport]);
            self.list.RSSetScissorRects(&[area]);
            self.list
                .OMSetRenderTargets(1, Some(&self.rtv), false, None);
            self.list
                .ClearRenderTargetView(self.rtv, &BG_SENTINEL, None);

            record_draw(&self.list, self.vbuf.GetGPUVirtualAddress());

            let to_copy = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: mem::transmute_copy(&self.rt),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_RENDER_TARGET,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
            };
            self.list.ResourceBarrier(&[to_copy]);

            let target_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: mem::transmute_copy(&self.readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                            Width: RT_W,
                            Height: RT_H,
                            Depth: 1,
                            RowPitch: RT_ROW_PITCH,
                        },
                    },
                },
            };
            let source_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: mem::transmute_copy(&self.rt),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            self.list
                .CopyTextureRegion(&target_loc, 0, 0, 0, &source_loc, None);
            mem::forget(target_loc.pResource);
            mem::forget(source_loc.pResource);

            let to_rt = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: mem::transmute_copy(&self.rt),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_COPY_SOURCE,
                        StateAfter: D3D12_RESOURCE_STATE_RENDER_TARGET,
                    }),
                },
            };
            self.list.ResourceBarrier(&[to_rt]);
            self.list.Close().unwrap();

            let command: ID3D12CommandList = self.list.cast().unwrap();
            self.queue.ExecuteCommandLists(&[Some(command)]);
            self.fence_val += 1;
            self.queue.Signal(&self.fence, self.fence_val).unwrap();
            self.fence
                .SetEventOnCompletion(self.fence_val, self.event)
                .unwrap();
            WaitForSingleObject(self.event, INFINITE);

            self.device
                .GetDeviceRemovedReason()
                .unwrap_or_else(|error| panic!("D3D12 DeviceRemoved after {context}: {error:?}"));
            let (_, bad) = drain_info_queue(&self.device, context);
            assert_eq!(bad, 0, "D3D12 Debug/GBV warnings or errors in {context}");

            let mut pointer: *mut c_void = ptr::null_mut();
            self.readback.Map(0, None, Some(&mut pointer)).unwrap();
            let raw_value = slice::from_raw_parts(pointer.cast::<[f32; 4]>(), RT_PIXELS);
            let output = raw_value.to_vec();
            self.readback.Unmap(0, None);
            output
        }
    }
}

fn compare_pixels(label: &str, reference: &[[f32; 4]], option: &[[f32; 4]]) -> usize {
    assert_eq!(reference.len(), option.len());
    let mut lit = 0usize;
    let mut mismatches = 0usize;
    let mut maximum_abs = 0.0f32;
    for (index, (left, right)) in reference.iter().zip(option.iter()).enumerate() {
        if *left != BG_SENTINEL {
            lit += 1;
        }
        let mut difference = false;
        for this_index in 0..4 {
            let da = left[this_index];
            let db = right[this_index];
            if da.to_bits() != db.to_bits() {
                let abs = (da - db).abs();
                if abs > maximum_abs || abs.is_nan() {
                    maximum_abs = abs;
                }
                difference = true;
            }
        }
        if difference {
            if mismatches < 5 {
                let x = index % RT_W as usize;
                let y = index / RT_W as usize;
                eprintln!("  DIFF [{label}] pixel ({x},{y}): ref={left:?} cand={right:?}");
            }
            mismatches += 1;
        }
    }
    println!(
        "  [{label}] lit={lit}/{RT_PIXELS} mismatches={mismatches} max_abs_diff={maximum_abs:.6}"
    );
    assert_eq!(
        mismatches, 0,
        "{label}: expected 0 pixel mismatches vs GeometryShader (max_abs_diff={maximum_abs})"
    );
    lit
}

fn read_dxil(folder: &Path, name: &str) -> Vec<u8> {
    let join_result = folder.join(name);
    fs::read(&join_result)
        .unwrap_or_else(|error| panic!("missing DXIL fixture {}: {error}", join_result.display()))
}

#[test]
#[ignore = "requires a native GB202 D3D12 adapter and VELO_RECT_HW_DXIL_DIR"]
fn gb202_zero_gs_rect_pixel_exact_and_gbv_clean() {
    let folder = PathBuf::from(
        std::env::var("VELO_RECT_HW_DXIL_DIR")
            .unwrap_or_else(|_| r"C:\velo-ci\v072-zerogs\fixtures".to_string()),
    );
    let (device, debug_on, gbv_on, route) = blackwell_agility_gbv_device();
    let details_queue_active = device.cast::<ID3D12InfoQueue>().is_ok();
    println!("D3D12 route={route} debug={debug_on} gbv={gbv_on} info_queue={details_queue_active}");
    if std::env::var("VELO_REQUIRE_GBV").ok().as_deref() == Some("1") {
        assert!(
            debug_on && gbv_on,
            "D3D12 Debug Layer + GBV required by VELO_REQUIRE_GBV=1"
        );
    }

    let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
    let mut o7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
    // SAFETY: valid device feature queries.
    unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS1,
                ptr::from_mut(&mut o1).cast(),
                mem::size_of_val(&o1) as u32,
            )
            .unwrap();
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS7,
                ptr::from_mut(&mut o7).cast(),
                mem::size_of_val(&o7) as u32,
            )
            .unwrap();
    }
    println!(
        "GB202 WaveLaneCount=[{}, {}] MeshShaderTier={:?}",
        o1.WaveLaneCountMin, o1.WaveLaneCountMax, o7.MeshShaderTier
    );
    assert!(o1.WaveLaneCountMin >= 32);
    assert!(o7.MeshShaderTier.0 >= D3D12_MESH_SHADER_TIER_1.0);

    let vs_dxil = read_dxil(&folder, "synth.vs.dxil");
    let ps_dxil = read_dxil(&folder, "synth.ps.dxil");
    let gs_dxil = read_dxil(&folder, "synth.gs.dxil");
    let millis_dxil = read_dxil(&folder, "synth.ms.dxil");
    let expand_dxil = read_dxil(&folder, "synth.expand.dxil");
    let ps_primid = read_dxil(&folder, "synth_primid.ps.dxil");
    let gs_primid = read_dxil(&folder, "synth_primid.gs.dxil");
    let millis_primid = read_dxil(&folder, "synth_primid.ms.dxil");

    let graphics_root = create_root_sig(&device, false);
    let millis_root = create_root_sig(&device, true);
    let rect_mesh_signature =
        create_rect_mesh_signature(&device, &millis_root, 1).expect("create_rect_mesh_signature");
    let draw_signature: ID3D12CommandSignature = {
        let argument = [D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_DRAW,
            ..Default::default()
        }];
        let descriptor = D3D12_COMMAND_SIGNATURE_DESC {
            ByteStride: 16,
            NumArgumentDescs: 1,
            pArgumentDescs: argument.as_ptr(),
            NodeMask: 0,
        };
        let mut signature = None;
        // SAFETY: `arg` outlives call.
        unsafe { device.CreateCommandSignature(&descriptor, None, &mut signature) }.unwrap();
        signature.unwrap()
    };
    let (clamp_root, clamp_pipeline_state) =
        crate::indirect::test_make_clamp(&device).expect("indirect::test_make_clamp");

    let mut gpu = GpuRunner::new(device.clone());

    let run_direct = |gpu: &mut GpuRunner,
                      pipeline_state_gs: &ID3D12PipelineState,
                      pipeline_state_millis: &ID3D12PipelineState,
                      pipeline_state_exp: Option<&ID3D12PipelineState>,
                      rects: u32,
                      instances: u32,
                      start_v: u32,
                      start_i: u32,
                      label: &str|
     -> (Vec<[f32; 4]>, Vec<[f32; 4]>, Option<Vec<[f32; 4]>>) {
        let ref_px = gpu.render_and_readback(&format!("{label}:GS"), |list, vbuf| unsafe {
            list.SetGraphicsRootSignature(&graphics_root);
            list.SetPipelineState(pipeline_state_gs);
            list.SetGraphicsRootShaderResourceView(0, vbuf);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.DrawInstanced(rects * 3, instances, start_v, start_i);
        });
        let millis_px = gpu.render_and_readback(&format!("{label}:MS"), |list, vbuf| unsafe {
            list.SetGraphicsRootSignature(&millis_root);
            list.SetPipelineState(pipeline_state_millis);
            list.SetGraphicsRootShaderResourceView(0, vbuf);
            // D3D12 DrawInstanced SV_VertexID / SV_InstanceID are 0-based (b0[1..2] chunk offsets, b0[3] total_instances).
            let consts = [rects, 0u32, 0u32, instances];
            list.SetGraphicsRoot32BitConstants(1, 4, consts.as_ptr().cast(), 0);
            let gx = rects.div_ceil(velo_shader::emit::RECT_MS_GROUP_RECTS);
            list.DispatchMesh(gx, instances, 1);
        });
        let exp_px = pipeline_state_exp.map(|pipeline_state| {
            gpu.render_and_readback(&format!("{label}:ExpandVS"), |list, vbuf| unsafe {
                list.SetGraphicsRootSignature(&graphics_root);
                list.SetPipelineState(pipeline_state);
                list.SetGraphicsRootShaderResourceView(0, vbuf);
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                list.DrawInstanced(rects * 6, instances, 0, start_i);
            })
        });
        (ref_px, millis_px, exp_px)
    };

    // === T1: All 3 corner orientations + non-rect triangle + flat float/uint + smooth UV ===
    println!("=== T1: All 3 corners + non-rect triangle + flat/int provoking vertex ===");
    let pipeline_state_gs_none = make_gfx_pso(
        &device,
        &graphics_root,
        &vs_dxil,
        Some(&gs_dxil),
        &ps_dxil,
        D3D12_CULL_MODE_NONE,
        false,
    );
    let pso_ms_none = make_ms_pso(
        &device,
        &millis_root,
        &millis_dxil,
        &ps_dxil,
        D3D12_CULL_MODE_NONE,
        false,
    );
    let pipeline_state_exp_none = make_gfx_pso(
        &device,
        &graphics_root,
        &expand_dxil,
        None,
        &ps_dxil,
        D3D12_CULL_MODE_NONE,
        false,
    );
    {
        let mut verts = vec![SynthVertex::default(); VERT_STRIDE_INST * 4];
        verts[0..3].copy_from_slice(&make_rect_verts(
            -0.9,
            0.1,
            -0.1,
            0.9,
            0,
            false,
            [0.1, 0.2],
            11.25,
            101,
        ));
        verts[3..6].copy_from_slice(&make_rect_verts(
            0.1,
            0.1,
            0.9,
            0.9,
            1,
            false,
            [0.3, 0.4],
            41.25,
            111,
        ));
        verts[6..9].copy_from_slice(&make_rect_verts(
            -0.9,
            -0.9,
            -0.1,
            -0.1,
            2,
            false,
            [0.5, 0.6],
            71.25,
            121,
        ));
        verts[9] = SynthVertex {
            pos: [0.1, -0.85, 0.5, 1.0],
            uv: [0.1, 0.1],
            flat_f: 91.5,
            flat_u: 301,
        };
        verts[10] = SynthVertex {
            pos: [0.45, -0.15, 0.5, 1.0],
            uv: [0.5, 0.9],
            flat_f: 92.5,
            flat_u: 302,
        };
        verts[11] = SynthVertex {
            pos: [0.9, -0.65, 0.5, 1.0],
            uv: [0.9, 0.3],
            flat_f: 93.5,
            flat_u: 303,
        };
        gpu.upload_verts(&verts);
        let (ref_px, millis_px, exp_px) = run_direct(
            &mut gpu,
            &pipeline_state_gs_none,
            &pso_ms_none,
            Some(&pipeline_state_exp_none),
            4,
            1,
            0,
            0,
            "T1",
        );
        let lit = compare_pixels("T1 MS vs GS", &ref_px, &millis_px);
        compare_pixels("T1 ExpandVS vs GS", &ref_px, exp_px.as_ref().unwrap());
        assert!(lit > 1500, "expected >1500 lit pixels in T1, got {lit}");
    }

    // === T2: Full 6-way CullMode x FrontCounterClockwise matrix on CW + CCW rects ===
    println!("=== T2: 6-way CullMode x FrontCounterClockwise (CW + CCW winding parity) ===");
    {
        let mut verts = vec![SynthVertex::default(); VERT_STRIDE_INST * 2];
        verts[0..3].copy_from_slice(&make_rect_verts(
            -0.95,
            0.15,
            -0.4,
            0.85,
            0,
            false,
            [0.1, 0.1],
            1.5,
            10,
        ));
        verts[3..6].copy_from_slice(&make_rect_verts(
            -0.25,
            0.15,
            0.25,
            0.85,
            1,
            false,
            [0.2, 0.1],
            2.5,
            20,
        ));
        verts[6..9].copy_from_slice(&make_rect_verts(
            0.4,
            0.15,
            0.95,
            0.85,
            2,
            false,
            [0.3, 0.1],
            3.5,
            30,
        ));
        verts[9..12].copy_from_slice(&make_rect_verts(
            -0.95,
            -0.85,
            -0.4,
            -0.15,
            0,
            true,
            [0.1, 0.5],
            4.5,
            40,
        ));
        verts[12..15].copy_from_slice(&make_rect_verts(
            -0.25,
            -0.85,
            0.25,
            -0.15,
            1,
            true,
            [0.2, 0.5],
            5.5,
            50,
        ));
        verts[15..18].copy_from_slice(&make_rect_verts(
            0.4,
            -0.85,
            0.95,
            -0.15,
            2,
            true,
            [0.3, 0.5],
            6.5,
            60,
        ));
        gpu.upload_verts(&verts);

        let mut lit_counts = Vec::new();
        for (cull_name, cull) in [
            ("NONE", D3D12_CULL_MODE_NONE),
            ("FRONT", D3D12_CULL_MODE_FRONT),
            ("BACK", D3D12_CULL_MODE_BACK),
        ] {
            for ccw in [false, true] {
                let marker = format!("T2_{cull_name}_ccw{ccw}");
                let p_gs = make_gfx_pso(
                    &device,
                    &graphics_root,
                    &vs_dxil,
                    Some(&gs_dxil),
                    &ps_dxil,
                    cull,
                    ccw,
                );
                let p_millis =
                    make_ms_pso(&device, &millis_root, &millis_dxil, &ps_dxil, cull, ccw);
                let p_exp = make_gfx_pso(
                    &device,
                    &graphics_root,
                    &expand_dxil,
                    None,
                    &ps_dxil,
                    cull,
                    ccw,
                );
                let (ref_px, millis_px, exp_px) = run_direct(
                    &mut gpu,
                    &p_gs,
                    &p_millis,
                    Some(&p_exp),
                    6,
                    1,
                    0,
                    0,
                    &marker,
                );
                let lit = compare_pixels(&format!("{marker} MS vs GS"), &ref_px, &millis_px);
                compare_pixels(
                    &format!("{marker} ExpandVS vs GS"),
                    &ref_px,
                    exp_px.as_ref().unwrap(),
                );
                lit_counts.push((marker, lit));
            }
        }
        let lit_none = lit_counts[0].1;
        let lit_front = lit_counts[2].1;
        let lit_back = lit_counts[4].1;
        assert!(
            lit_front > 300 && lit_back > 300,
            "culling must keep one half live"
        );
        assert_eq!(
            lit_front + lit_back,
            lit_none,
            "FRONT + BACK must partition NONE exactly"
        );
    }

    // === T3 & T4: Instancing (SV_InstanceID + nonzero StartVertex/StartInstance) + MS Chunking ===
    println!("=== T3/T4: Instancing (nonzero StartVertex/StartInstance) + MS Chunking ===");
    {
        let mut verts = vec![SynthVertex::default(); VERT_STRIDE_INST * 6];
        for instruction in 0..4usize {
            let y0 = -0.9 + instruction as f32 * 0.44;
            let y1 = y0 + 0.34;
            let base0 = instruction * VERT_STRIDE_INST;
            verts[base0..base0 + 3].copy_from_slice(&make_rect_verts(
                -0.9,
                y0,
                -0.4,
                y1,
                0,
                false,
                [0.1, 0.1],
                10.0 + instruction as f32,
                100 + instruction as u32,
            ));
            verts[base0 + 3..base0 + 6].copy_from_slice(&make_rect_verts(
                -0.2,
                y0,
                0.3,
                y1,
                1,
                true,
                [0.2, 0.2],
                20.0 + instruction as f32,
                200 + instruction as u32,
            ));
            verts[base0 + 6..base0 + 9].copy_from_slice(&make_rect_verts(
                0.45,
                y0,
                0.9,
                y1,
                2,
                false,
                [0.3, 0.3],
                30.0 + instruction as f32,
                300 + instruction as u32,
            ));
        }
        gpu.upload_verts(&verts);
        // Nonzero StartVertex=7 (% 3 != 0!) and StartInstance=2 verify zero-IA 0-based SV_VertexID / SV_InstanceID parity across GS, MS, ExpandVS!
        let (ref_px, millis_px, exp_px) = run_direct(
            &mut gpu,
            &pipeline_state_gs_none,
            &pso_ms_none,
            Some(&pipeline_state_exp_none),
            3,
            4,
            7,
            2,
            "T3_inst_nonzero_starts",
        );
        let lit3 = compare_pixels("T3 inst+starts MS vs GS", &ref_px, &millis_px);
        compare_pixels(
            "T3 inst+starts ExpandVS vs GS",
            &ref_px,
            exp_px.as_ref().unwrap(),
        );
        assert!(lit3 > 1000);

        // T4: Verify MS multi-chunk dispatch (2 rect chunks x 2 instance chunks) matches single unchunked GS draw bit-for-bit!
        let millis_chunked = gpu.render_and_readback("T4_ms_chunked", |list, vbuf| unsafe {
            list.SetGraphicsRootSignature(&millis_root);
            list.SetPipelineState(&pso_ms_none);
            list.SetGraphicsRootShaderResourceView(0, vbuf);
            for &(rect_n, base_rect) in &[(2u32, 0u32), (1u32, 2u32)] {
                for &(instruction_n, base_instruction) in &[(2u32, 0u32), (2u32, 2u32)] {
                    let consts = [
                        rect_n,
                        base_rect,
                        base_instruction,
                        base_instruction + instruction_n,
                    ];
                    list.SetGraphicsRoot32BitConstants(1, 4, consts.as_ptr().cast(), 0);
                    list.DispatchMesh(1, instruction_n, 1);
                }
            }
        });
        let lit4 = compare_pixels("T4 MS 2x2 chunked vs GS", &ref_px, &millis_chunked);
        assert_eq!(lit4, lit3);
    }

    // === T5 & T6: Pre-raster NaN + w<=0 compaction ===
    println!("=== T5/T6: NaN & w<=0 compaction (all-NaN + mixed 25-rect 3-group wave) ===");
    {
        let mut verts = vec![SynthVertex::default(); VERT_STRIDE_INST * 2];
        for index in 0..10 {
            verts[index * 3..index * 3 + 3].copy_from_slice(&make_nan_rect());
        }
        gpu.upload_verts(&verts);
        let (ref_px, millis_px, exp_px) = run_direct(
            &mut gpu,
            &pipeline_state_gs_none,
            &pso_ms_none,
            Some(&pipeline_state_exp_none),
            10,
            1,
            0,
            0,
            "T5_all_nan",
        );
        let lit5 = compare_pixels("T5 all-NaN MS vs GS", &ref_px, &millis_px);
        compare_pixels(
            "T5 all-NaN ExpandVS vs GS",
            &ref_px,
            exp_px.as_ref().unwrap(),
        );
        assert_eq!(lit5, 0, "all-NaN wave must produce 0 lit pixels");

        let mut verts = vec![SynthVertex::default(); VERT_STRIDE_INST * 2];
        for index in 0..25 {
            verts[index * 3..index * 3 + 3].copy_from_slice(&make_nan_rect());
        }
        verts[2 * 3..2 * 3 + 3].copy_from_slice(&make_behind_camera_rect(-0.8, -0.8, 0.8, 0.8));
        verts[3 * 3..3 * 3 + 3].copy_from_slice(&make_rect_verts(
            -0.9,
            0.1,
            -0.1,
            0.9,
            0,
            false,
            [0.1, 0.1],
            13.0,
            13,
        ));
        verts[8 * 3..8 * 3 + 3].copy_from_slice(&make_rect_verts(
            0.1,
            0.1,
            0.9,
            0.9,
            1,
            true,
            [0.2, 0.2],
            18.0,
            18,
        ));
        verts[21 * 3..21 * 3 + 3].copy_from_slice(&make_rect_verts(
            -0.9,
            -0.9,
            -0.1,
            -0.1,
            2,
            false,
            [0.3, 0.3],
            31.0,
            31,
        ));
        verts[24 * 3..24 * 3 + 3].copy_from_slice(&make_rect_verts(
            0.1,
            -0.9,
            0.9,
            -0.1,
            0,
            true,
            [0.4, 0.4],
            34.0,
            34,
        ));
        gpu.upload_verts(&verts);
        let (ref_px, millis_px, exp_px) = run_direct(
            &mut gpu,
            &pipeline_state_gs_none,
            &pso_ms_none,
            Some(&pipeline_state_exp_none),
            25,
            1,
            0,
            0,
            "T6_mixed_25",
        );
        let lit6 = compare_pixels("T6 mixed-25 MS vs GS", &ref_px, &millis_px);
        compare_pixels(
            "T6 mixed-25 ExpandVS vs GS",
            &ref_px,
            exp_px.as_ref().unwrap(),
        );
        assert!(lit6 > 1500);
    }

    // === T7: SV_PrimitiveID linkage + compaction preservation ===
    println!("=== T7: SV_PrimitiveID PSG1 linkage across NaN compaction ===");
    {
        let p_gs = make_gfx_pso(
            &device,
            &graphics_root,
            &vs_dxil,
            Some(&gs_primid),
            &ps_primid,
            D3D12_CULL_MODE_NONE,
            false,
        );
        let p_millis = make_ms_pso(
            &device,
            &millis_root,
            &millis_primid,
            &ps_primid,
            D3D12_CULL_MODE_NONE,
            false,
        );
        let mut verts = vec![SynthVertex::default(); VERT_STRIDE_INST * 2];
        for index in 0..12 {
            verts[index * 3..index * 3 + 3].copy_from_slice(&make_nan_rect());
        }
        verts[2 * 3..2 * 3 + 3].copy_from_slice(&make_rect_verts(
            -0.9,
            0.1,
            -0.1,
            0.9,
            0,
            false,
            [0.1, 0.1],
            2.0,
            2,
        ));
        verts[4 * 3..4 * 3 + 3].copy_from_slice(&make_rect_verts(
            0.1,
            0.1,
            0.9,
            0.9,
            1,
            false,
            [0.2, 0.2],
            4.0,
            4,
        ));
        verts[5 * 3..5 * 3 + 3].copy_from_slice(&make_rect_verts(
            -0.9,
            -0.9,
            -0.1,
            -0.1,
            2,
            true,
            [0.3, 0.3],
            5.0,
            5,
        ));
        verts[11 * 3..11 * 3 + 3].copy_from_slice(&make_rect_verts(
            0.1,
            -0.9,
            0.9,
            -0.1,
            0,
            true,
            [0.4, 0.4],
            11.0,
            11,
        ));
        gpu.upload_verts(&verts);
        let (ref_px, millis_px, _) =
            run_direct(&mut gpu, &p_gs, &p_millis, None, 12, 1, 0, 0, "T7_primid");
        let lit7 = compare_pixels("T7 SV_PrimitiveID MS vs GS", &ref_px, &millis_px);
        assert!(lit7 > 1500);
        let mut seen_pids = std::collections::BTreeSet::new();
        for px in &millis_px {
            if *px != BG_SENTINEL {
                let pid = (px[3] / 1024.0).floor() as u32;
                seen_pids.insert(pid);
            }
        }
        let expected: std::collections::BTreeSet<u32> = [2, 4, 5, 11].into_iter().collect();
        println!("  [T7] observed SV_PrimitiveID set = {seen_pids:?}");
        assert_eq!(
            seen_pids, expected,
            "SV_PrimitiveID must preserve uncompacted rect indices"
        );
    }

    // === T8: End-to-End ExecuteIndirect with REAL indirect::SOURCE + create_rect_mesh_signature ===
    println!("=== T8: ExecuteIndirect via indirect::SOURCE (MS + ExpandVS vs GS) ===");
    {
        let mut verts = vec![SynthVertex::default(); VERT_STRIDE_INST * 4];
        // Instance 0 (SV_InstanceID == 0), SV_VertexID 0..12: 4 rects (3 live corners + 1 NaN)
        verts[0..3].copy_from_slice(&make_rect_verts(
            -0.9,
            0.4,
            -0.35,
            0.9,
            0,
            false,
            [0.1, 0.1],
            10.5,
            11,
        ));
        verts[3..6].copy_from_slice(&make_nan_rect());
        verts[6..9].copy_from_slice(&make_rect_verts(
            -0.25,
            0.4,
            0.25,
            0.9,
            1,
            true,
            [0.2, 0.2],
            20.5,
            22,
        ));
        verts[9..12].copy_from_slice(&make_rect_verts(
            0.35,
            0.4,
            0.9,
            0.9,
            2,
            false,
            [0.3, 0.3],
            30.5,
            33,
        ));
        // Instance 1 (SV_InstanceID == 1), SV_VertexID 0..12: 4 rects in middle row
        let vert_stride_instruction = VERT_STRIDE_INST;
        verts[vert_stride_instruction..vert_stride_instruction + 3].copy_from_slice(
            &make_rect_verts(-0.9, -0.2, -0.35, 0.3, 1, false, [0.4, 0.1], 40.5, 44),
        );
        verts[vert_stride_instruction + 3..vert_stride_instruction + 6].copy_from_slice(
            &make_rect_verts(-0.25, -0.2, 0.25, 0.3, 2, false, [0.5, 0.2], 50.5, 55),
        );
        verts[vert_stride_instruction + 6..vert_stride_instruction + 9]
            .copy_from_slice(&make_nan_rect());
        verts[vert_stride_instruction + 9..vert_stride_instruction + 12].copy_from_slice(
            &make_rect_verts(0.35, -0.2, 0.9, 0.3, 0, true, [0.6, 0.3], 60.5, 66),
        );
        // Instance 2 (SV_InstanceID == 2), SV_VertexID 0..3: 1 rect in bottom row
        let i2 = 2 * VERT_STRIDE_INST;
        verts[i2..i2 + 3].copy_from_slice(&make_rect_verts(
            -0.7,
            -0.9,
            0.7,
            -0.35,
            0,
            false,
            [0.7, 0.7],
            70.5,
            77,
        ));
        gpu.upload_verts(&verts);

        let source_records_gs: [[u32; 4]; 4] =
            [[0, 1, 0, 0], [0, 0, 0, 0], [12, 2, 7, 1], [3, 3, 15, 2]];
        let source_records_guarded: [[u32; 4]; 4] = [
            [0, 1, 0, 0],
            [0x4000_0000, 1, 0, 0],
            [12, 2, 7, 1],
            [3, 3, 15, 2],
        ];
        let argument_buffer_gs = create_buffer(
            &device,
            D3D12_HEAP_TYPE_UPLOAD,
            256,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        upload_bytes(&argument_buffer_gs, &source_records_gs);
        let argument_buffer_source = create_buffer(
            &device,
            D3D12_HEAP_TYPE_UPLOAD,
            256,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        upload_bytes(&argument_buffer_source, &source_records_guarded);

        let target_buffer_millis = create_buffer(
            &device,
            D3D12_HEAP_TYPE_DEFAULT,
            256,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        );
        let target_buffer_exp = create_buffer(
            &device,
            D3D12_HEAP_TYPE_DEFAULT,
            256,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        );
        let budget_buffer = create_buffer(
            &device,
            D3D12_HEAP_TYPE_DEFAULT,
            64,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        );

        let ref_px = gpu.render_and_readback("T8:GS_indirect", |list, vbuf| unsafe {
            list.SetGraphicsRootSignature(&graphics_root);
            list.SetPipelineState(&pipeline_state_gs_none);
            list.SetGraphicsRootShaderResourceView(0, vbuf);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.ExecuteIndirect(&draw_signature, 4, &argument_buffer_gs, 0, None, 0);
        });

        let millis_px = gpu.render_and_readback("T8:MS_indirect", |list, vbuf| unsafe {
            list.SetComputeRootSignature(&clamp_root);
            list.SetPipelineState(&clamp_pipeline_state);
            let consts: [u32; 6] = [0, 16, 4, 0, 64, 0];
            list.SetComputeRoot32BitConstants(0, 6, consts.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, argument_buffer_source.GetGPUVirtualAddress());
            list.SetComputeRootShaderResourceView(2, argument_buffer_source.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, target_buffer_millis.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, budget_buffer.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);

            let d3_d12_buffer_barrier = D3D12_BUFFER_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                SyncAfter: D3D12_BARRIER_SYNC_EXECUTE_INDIRECT,
                AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                AccessAfter: D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT,
                pResource: mem::transmute_copy(&target_buffer_millis),
                Offset: 0,
                Size: u64::MAX,
            };
            let group = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pBufferBarriers: &d3_d12_buffer_barrier,
                },
            };
            list.Barrier(&[group]);
            mem::forget(d3_d12_buffer_barrier.pResource);

            list.SetGraphicsRootSignature(&millis_root);
            list.SetPipelineState(&pso_ms_none);
            list.SetGraphicsRootShaderResourceView(0, vbuf);
            list.ExecuteIndirect(&rect_mesh_signature, 4, &target_buffer_millis, 0, None, 0);
        });

        let exp_px = gpu.render_and_readback("T8:ExpandVS_indirect", |list, vbuf| unsafe {
            list.SetComputeRootSignature(&clamp_root);
            list.SetPipelineState(&clamp_pipeline_state);
            let consts: [u32; 6] = [0, 16, 4, 0, 16, 0];
            list.SetComputeRoot32BitConstants(0, 6, consts.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, argument_buffer_source.GetGPUVirtualAddress());
            list.SetComputeRootShaderResourceView(2, argument_buffer_source.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, target_buffer_exp.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, budget_buffer.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);

            let d3_d12_buffer_barrier = D3D12_BUFFER_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                SyncAfter: D3D12_BARRIER_SYNC_EXECUTE_INDIRECT,
                AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                AccessAfter: D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT,
                pResource: mem::transmute_copy(&target_buffer_exp),
                Offset: 0,
                Size: u64::MAX,
            };
            let group = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pBufferBarriers: &d3_d12_buffer_barrier,
                },
            };
            list.Barrier(&[group]);
            mem::forget(d3_d12_buffer_barrier.pResource);

            list.SetGraphicsRootSignature(&graphics_root);
            list.SetPipelineState(&pipeline_state_exp_none);
            list.SetGraphicsRootShaderResourceView(0, vbuf);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.ExecuteIndirect(&draw_signature, 4, &target_buffer_exp, 0, None, 0);
        });

        let lit8 = compare_pixels("T8 ExecuteIndirect MS vs GS", &ref_px, &millis_px);
        compare_pixels("T8 ExecuteIndirect ExpandVS vs GS", &ref_px, &exp_px);
        assert!(lit8 > 1500);

        // === T8b: Batched RECT_BATCH_SOURCE table-mode pre-pass (1 Dispatch + 1 Barrier -> MS & ExpandVS vs GS) ===
        println!(
            "=== T8b: Batched RECT_BATCH_SOURCE pre-pass (MS + ExpandVS vs GS, 1 Dispatch + 1 Barrier) ==="
        );
        let (batch_root, batch_pipeline_state) =
            crate::indirect::test_make_rect_batch(&device).expect("indirect::test_make_rect_batch");
        // Table packs all 4 MS records (rec_flags = 2) + all 4 ExpandVS records (rec_flags = 0) into 1 buffer!
        // Layout in dst_batch: [0..112) = 4 x 28B MS records (words 0..28), [112..176) = 4 x 16B ExpandVS records (words 28..44).
        let mut table_words: Vec<u32> = Vec::with_capacity(8 * 6);
        for rec_index in 0..4u32 {
            table_words.extend_from_slice(&[rec_index * 4, rec_index * 7, 4, rec_index, 0, 2]);
        }
        for rec_index in 0..4u32 {
            table_words.extend_from_slice(&[rec_index * 4, 28 + rec_index * 4, 4, rec_index, 0, 0]);
        }
        let batch_table_buffer = create_buffer(
            &device,
            D3D12_HEAP_TYPE_UPLOAD,
            256,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        upload_bytes(&batch_table_buffer, &table_words);
        let target_batch_buffer = create_buffer(
            &device,
            D3D12_HEAP_TYPE_DEFAULT,
            256,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        );

        let batch_millis_px =
            gpu.render_and_readback("T8b:BatchMS_indirect", |list, vbuf| unsafe {
                list.SetComputeRootSignature(&batch_root);
                list.SetPipelineState(&batch_pipeline_state);
                let consts: [u32; 6] = [8, 0, 0, 0, 0, 0];
                list.SetComputeRoot32BitConstants(0, 6, consts.as_ptr().cast(), 0);
                list.SetComputeRootShaderResourceView(
                    1,
                    argument_buffer_source.GetGPUVirtualAddress(),
                );
                list.SetComputeRootShaderResourceView(
                    2,
                    argument_buffer_source.GetGPUVirtualAddress(),
                );
                list.SetComputeRootShaderResourceView(3, batch_table_buffer.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(
                    4,
                    target_batch_buffer.GetGPUVirtualAddress(),
                );
                list.Dispatch(1, 1, 1);

                let d3_d12_buffer_barrier = D3D12_BUFFER_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                    SyncAfter: D3D12_BARRIER_SYNC_EXECUTE_INDIRECT,
                    AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                    AccessAfter: D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT,
                    pResource: mem::transmute_copy(&target_batch_buffer),
                    Offset: 0,
                    Size: u64::MAX,
                };
                let group = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_BUFFER,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 {
                        pBufferBarriers: &d3_d12_buffer_barrier,
                    },
                };
                list.Barrier(&[group]);
                mem::forget(d3_d12_buffer_barrier.pResource);

                list.SetGraphicsRootSignature(&millis_root);
                list.SetPipelineState(&pso_ms_none);
                list.SetGraphicsRootShaderResourceView(0, vbuf);
                list.ExecuteIndirect(&rect_mesh_signature, 4, &target_batch_buffer, 0, None, 0);
            });

        let batch_exp_px =
            gpu.render_and_readback("T8b:BatchExpandVS_indirect", |list, vbuf| unsafe {
                list.SetGraphicsRootSignature(&graphics_root);
                list.SetPipelineState(&pipeline_state_exp_none);
                list.SetGraphicsRootShaderResourceView(0, vbuf);
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                list.ExecuteIndirect(&draw_signature, 4, &target_batch_buffer, 28 * 4, None, 0);
            });

        let lit8b = compare_pixels("T8b Batched Prepass MS vs GS", &ref_px, &batch_millis_px);
        compare_pixels("T8b Batched Prepass ExpandVS vs GS", &ref_px, &batch_exp_px);
        assert!(lit8b > 1500);
    }

    // === T9: High-instance Z-fold mode (word2 bit 31 = 1) + total_instances partial-slice clamping ===
    println!("=== T9: High-instance Z-fold mode (word2 bit 31) + total_instances clamp ===");
    {
        let mut verts = vec![SynthVertex::default(); VERT_STRIDE_INST * 4];
        for instruction in 0..3usize {
            let y0 = -0.85 + instruction as f32 * 0.6;
            let y1 = y0 + 0.45;
            let base = instruction * VERT_STRIDE_INST;
            verts[base..base + 3].copy_from_slice(&make_rect_verts(
                -0.8,
                y0,
                0.8,
                y1,
                instruction,
                instruction == 1,
                [0.1, 0.2],
                50.0 + instruction as f32,
                500 + instruction as u32,
            ));
        }
        let base3 = 3 * VERT_STRIDE_INST;
        verts[base3..base3 + 3].copy_from_slice(&make_rect_verts(
            -0.95,
            -0.95,
            0.95,
            0.95,
            0,
            false,
            [0.9, 0.9],
            999.0,
            999,
        ));
        gpu.upload_verts(&verts);
        let ref_px = gpu.render_and_readback("T9:GS_3inst", |list, vbuf| unsafe {
            list.SetGraphicsRootSignature(&graphics_root);
            list.SetPipelineState(&pipeline_state_gs_none);
            list.SetGraphicsRootShaderResourceView(0, vbuf);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.DrawInstanced(3, 3, 0, 0);
        });
        let millis_zfold = gpu.render_and_readback("T9:MS_zfold_clamp", |list, vbuf| unsafe {
            list.SetGraphicsRootSignature(&millis_root);
            list.SetPipelineState(&pso_ms_none);
            list.SetGraphicsRootShaderResourceView(0, vbuf);
            let consts = [1u32, 0u32, 0x8000_0000u32, 3u32];
            list.SetGraphicsRoot32BitConstants(1, 4, consts.as_ptr().cast(), 0);
            list.DispatchMesh(1, 4, 1);
        });
        let lit9 = compare_pixels("T9 Z-fold clamp MS vs GS", &ref_px, &millis_zfold);
        assert!(lit9 > 1500);
    }

    let (_, final_bad) = drain_info_queue(&device, "final");
    assert_eq!(
        final_bad, 0,
        "final D3D12 InfoQueue check must have 0 warnings/errors"
    );
    println!(
        "ALL 9 GB202 ZERO-GS HARDWARE EQUIVALENCE TESTS PASSED: 0 PIXEL DIFFS, 0 GBV WARNINGS!"
    );
}

#[test]
#[ignore = "requires a native GB202 D3D12 adapter (validates space4 tight slot bounds + CopyDescriptors under GBV)"]
fn gb202_space4_tight_slots_and_cpu_copy_gbv_clean() {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::core::s;

    let (device, debug_on, gbv_on, route) = blackwell_agility_gbv_device();
    println!("space4 GB202 route={route} debug={debug_on} gbv={gbv_on}");
    if std::env::var("VELO_REQUIRE_GBV").ok().as_deref() == Some("1") {
        assert!(
            debug_on && gbv_on,
            "D3D12 Debug Layer + GBV required by VELO_REQUIRE_GBV=1"
        );
    }

    let mut parameters = Vec::new();
    crate::pipeline::cs_canon::push_static_views_table(
        &mut parameters,
        D3D12_SHADER_VISIBILITY_ALL,
    );
    let descriptor = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    let mut blob: Option<ID3DBlob> = None;
    unsafe { D3D12SerializeVersionedRootSignature(&descriptor, &mut blob, None) }.unwrap();
    let blob = blob.unwrap();
    let root: ID3D12RootSignature = unsafe {
        device.CreateRootSignature(
            0,
            slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()),
        )
    }
    .unwrap();

    let compile_cs = |source: &str| -> ID3D12PipelineState {
        let mut code: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        let r = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                None,
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut error),
            )
        };
        if let Err(this_error) = r {
            let notice = error
                .map(|item| unsafe {
                    String::from_utf8_lossy(slice::from_raw_parts(
                        item.GetBufferPointer().cast::<u8>(),
                        item.GetBufferSize(),
                    ))
                    .into_owned()
                })
                .unwrap_or_default();
            panic!("cs_5_1 compile failed: {this_error:?}: {notice}");
        }
        let code = code.unwrap();
        unsafe {
            device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.GetBufferPointer(),
                        BytecodeLength: code.GetBufferSize(),
                    },
                    ..Default::default()
                })
                .unwrap()
        }
    };

    // Shader 1: UAV-only (u0, u1 in space4) -> tight 2-slot alloc with table_base = first - 32.
    let pipeline_state_uav_only = compile_cs(
        r#"
        RWByteAddressBuffer out0 : register(u0, space4);
        RWByteAddressBuffer out1 : register(u1, space4);
        [numthreads(1, 1, 1)]
        void main() {
            out0.Store(0, 0x11223344u);
            out1.Store(0, 0x55667788u);
        }
        "#,
    );

    // Shader 2: Mixed SRV (t0, t2) + UAV (u0, u1) -> tight 34-slot alloc + batched CopyDescriptors.
    let pipeline_state_mixed = compile_cs(
        r#"
        ByteAddressBuffer in0 : register(t0, space4);
        ByteAddressBuffer in2 : register(t2, space4);
        RWByteAddressBuffer out0 : register(u0, space4);
        RWByteAddressBuffer out1 : register(u1, space4);
        [numthreads(1, 1, 1)]
        void main() {
            uint a = in0.Load(0);
            uint b = in2.Load(0);
            out0.Store(0, a + b);
            out1.Store(0, a ^ b);
        }
        "#,
    );

    // Shader 3: SRV-only (t0..t3, with t1 null) -> tight 4-slot alloc with STAGED tail headroom.
    let pipeline_state_srv_only = compile_cs(
        r#"
        ByteAddressBuffer in0 : register(t0, space4);
        ByteAddressBuffer in1 : register(t1, space4);
        ByteAddressBuffer in3 : register(t3, space4);
        [numthreads(1, 1, 1)]
        void main() {
            uint s = in0.Load(0) + in1.Load(0) + in3.Load(0);
            if (s == 0xDEAD0000u) { DeviceMemoryBarrier(); }
        }
        "#,
    );

    let category = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    let step = unsafe { device.GetDescriptorHandleIncrementSize(category) } as usize;
    let cpu_heap: ID3D12DescriptorHeap = unsafe {
        device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: category,
                NumDescriptors: 16,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
            .unwrap()
    };
    let sv_heap: ID3D12DescriptorHeap = unsafe {
        device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: category,
                NumDescriptors: 256,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .unwrap()
    };
    let cpu_start = unsafe { cpu_heap.GetCPUDescriptorHandleForHeapStart().ptr };
    let sv_cpu_start = unsafe { sv_heap.GetCPUDescriptorHandleForHeapStart().ptr };
    let sv_gpu_start = unsafe { sv_heap.GetGPUDescriptorHandleForHeapStart().ptr };
    let cpu_at = |number: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: cpu_start + number as usize * step,
    };
    let sv_cpu = |number: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: sv_cpu_start + number as usize * step,
    };
    let sv_gpu = |number: u32| D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: sv_gpu_start + number as u64 * step as u64,
    };

    let in_a = create_buffer(
        &device,
        D3D12_HEAP_TYPE_UPLOAD,
        256,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    );
    let in_b = create_buffer(
        &device,
        D3D12_HEAP_TYPE_UPLOAD,
        256,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    );
    upload_bytes(&in_a, &[100u32; 4]);
    upload_bytes(&in_b, &[23u32; 4]);
    let out_0 = create_buffer(
        &device,
        D3D12_HEAP_TYPE_DEFAULT,
        256,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COMMON,
    );
    let out_1 = create_buffer(
        &device,
        D3D12_HEAP_TYPE_DEFAULT,
        256,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COMMON,
    );
    let rb_p1_0 = create_buffer(
        &device,
        D3D12_HEAP_TYPE_READBACK,
        256,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let rb_p1_1 = create_buffer(
        &device,
        D3D12_HEAP_TYPE_READBACK,
        256,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let rb_0 = create_buffer(
        &device,
        D3D12_HEAP_TYPE_READBACK,
        256,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let rb_1 = create_buffer(
        &device,
        D3D12_HEAP_TYPE_READBACK,
        256,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );

    let raw_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: 0,
                NumElements: 4,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    };
    let raw_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                FirstElement: 0,
                NumElements: 4,
                StructureByteStride: 0,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            },
        },
    };
    unsafe {
        device.CreateShaderResourceView(&in_a, Some(&raw_srv), cpu_at(0));
        device.CreateShaderResourceView(&in_b, Some(&raw_srv), cpu_at(1));
        device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&raw_srv), cpu_at(2));
        device.CreateUnorderedAccessView(
            &out_0,
            None::<&ID3D12Resource>,
            Some(&raw_uav),
            cpu_at(3),
        );
        device.CreateUnorderedAccessView(
            &out_1,
            None::<&ID3D12Resource>,
            Some(&raw_uav),
            cpu_at(4),
        );
    }

    // 1. UAV-only table: tight 2-slot alloc at first=64, table_base = first - 32 = 32 -> u0 at 64, u1 at 65.
    let uav_dsts = [sv_cpu(64), sv_cpu(65)];
    let uav_srcs = [cpu_at(3), cpu_at(4)];
    unsafe {
        device.CopyDescriptors(
            2,
            uav_dsts.as_ptr(),
            None,
            2,
            uav_srcs.as_ptr(),
            None,
            category,
        )
    };

    // 2. Mixed table: tight 34-slot alloc at first=70 (table_base=70) -> t0=70, t2=72, u0=102, u1=103.
    let mix_dsts = [sv_cpu(70), sv_cpu(72), sv_cpu(102), sv_cpu(103)];
    let mix_srcs = [cpu_at(0), cpu_at(1), cpu_at(3), cpu_at(4)];
    unsafe {
        device.CopyDescriptors(
            4,
            mix_dsts.as_ptr(),
            None,
            4,
            mix_srcs.as_ptr(),
            None,
            category,
        )
    };

    // 3. SRV-only table: tight 4-slot alloc at first=120 (table_base=120; 120+48=168 <= 256).
    let srv_dsts = [sv_cpu(120), sv_cpu(121), sv_cpu(123)];
    let srv_srcs = [cpu_at(0), cpu_at(2), cpu_at(1)];
    unsafe {
        device.CopyDescriptors(
            3,
            srv_dsts.as_ptr(),
            None,
            3,
            srv_srcs.as_ptr(),
            None,
            category,
        )
    };

    let queue: ID3D12CommandQueue = unsafe {
        device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .unwrap()
    };
    let allocation: ID3D12CommandAllocator = unsafe {
        device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap()
    };
    let list: ID3D12GraphicsCommandList = unsafe {
        device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
            .unwrap()
    };
    let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap() };

    let transition = |resource: &ID3D12Resource,
                      earlier: D3D12_RESOURCE_STATES,
                      later: D3D12_RESOURCE_STATES| {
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
    };

    unsafe {
        list.SetDescriptorHeaps(&[Some(sv_heap.clone())]);
        list.SetComputeRootSignature(&root);

        // Pass 1: UAV-only (table_base = 32 = 64 - 32)
        list.ResourceBarrier(&[
            transition(
                &out_0,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ),
            transition(
                &out_1,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ),
        ]);
        list.SetPipelineState(&pipeline_state_uav_only);
        list.SetComputeRootDescriptorTable(0, sv_gpu(32));
        list.Dispatch(1, 1, 1);

        list.ResourceBarrier(&[
            transition(
                &out_0,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            ),
            transition(
                &out_1,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            ),
        ]);
        list.CopyBufferRegion(&rb_p1_0, 0, &out_0, 0, 16);
        list.CopyBufferRegion(&rb_p1_1, 0, &out_1, 0, 16);
        list.ResourceBarrier(&[
            transition(
                &out_0,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ),
            transition(
                &out_1,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ),
        ]);

        // Pass 2: Mixed SRV+UAV (table_base = 70)
        list.SetPipelineState(&pipeline_state_mixed);
        list.SetComputeRootDescriptorTable(0, sv_gpu(70));
        list.Dispatch(1, 1, 1);

        // Pass 3: SRV-only with null t1 (table_base = 120)
        list.SetPipelineState(&pipeline_state_srv_only);
        list.SetComputeRootDescriptorTable(0, sv_gpu(120));
        list.Dispatch(1, 1, 1);

        list.ResourceBarrier(&[
            transition(
                &out_0,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            ),
            transition(
                &out_1,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            ),
        ]);

        list.CopyBufferRegion(&rb_0, 0, &out_0, 0, 16);
        list.CopyBufferRegion(&rb_1, 0, &out_1, 0, 16);
        list.Close().unwrap();

        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        queue.Signal(&fence, 1).unwrap();
        let ev = Win32::System::Threading::CreateEventA(None, false, false, None).unwrap();
        fence.SetEventOnCompletion(1, ev).unwrap();
        Win32::System::Threading::WaitForSingleObject(ev, 10_000);
        let _ = Win32::Foundation::CloseHandle(ev);
        device.GetDeviceRemovedReason().unwrap_or_else(|error| {
            panic!("D3D12 DeviceRemoved in space4_tight_slots_gbv: {error:?}")
        });
    }

    let read_u32 = |resource: &ID3D12Resource| -> u32 {
        unsafe {
            let mut pointer: *mut core::ffi::c_void = ptr::null_mut();
            let span = D3D12_RANGE { Begin: 0, End: 16 };
            resource.Map(0, Some(&span), Some(&mut pointer)).unwrap();
            let v = *pointer.cast::<u32>();
            let empty = D3D12_RANGE { Begin: 0, End: 0 };
            resource.Unmap(0, Some(&empty));
            v
        }
    };
    let (p1_0, p1_1, p2_0, p2_1) = (
        read_u32(&rb_p1_0),
        read_u32(&rb_p1_1),
        read_u32(&rb_0),
        read_u32(&rb_1),
    );
    println!(
        "space4 readbacks: p1=({p1_0:#x}, {p1_1:#x}) p2=({p2_0}, {p2_1}) fence={}",
        unsafe { fence.GetCompletedValue() }
    );
    assert_eq!(p1_0, 0x11223344, "space4 UAV-only table_base=first-32 u0");
    assert_eq!(p1_1, 0x55667788, "space4 UAV-only table_base=first-32 u1");
    assert_eq!(p2_0, 123, "space4 mixed t0(100) + t2(23) == 123");
    assert_eq!(p2_1, 100 ^ 23, "space4 mixed t0(100) ^ t2(23)");
    let (_, bad) = drain_info_queue(&device, "space4_tight_slots_gbv");
    assert_eq!(
        bad, 0,
        "space4 tight slots + batched CopyDescriptors must produce 0 GBV warnings/errors"
    );
    println!("GB202 SPACE4 TIGHT-SLOT + CPU-COPY GBV TEST PASSED: 0 ERRORS, 0 GBV WARNINGS!");
}

#[test]
#[ignore = "requires a native GB202 D3D12 adapter (validates PS space4 64-SRV + PS_S2 canonical root + CPU-copy under GBV)"]
fn gb202_ps_space4_tight_slots_and_cpu_copy_gbv_clean() {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
    };
    use windows::core::s;

    let (device, debug_on, gbv_on, route) = blackwell_agility_gbv_device();
    println!("ps_space4 GB202 route={route} debug={debug_on} gbv={gbv_on}");
    if std::env::var("VELO_REQUIRE_GBV").ok().as_deref() == Some("1") {
        assert!(
            debug_on && gbv_on,
            "D3D12 Debug Layer + GBV required by VELO_REQUIRE_GBV=1"
        );
    }

    // Build the exact canonical VertexS23 graphics root signature (37 DW: 4 PS_S2 promo CBVs + 1-DW PS space4 table).
    let category = crate::pipeline::gfx_canon::GfxCanonKind::VertexS23;
    let (parameters, _ranges) =
        crate::pipeline::gfx_canon::desc(category, crate::pipeline::host::RootDataStatic::Off);
    assert_eq!(
        crate::pipeline::host::root_signature_dwords(&parameters),
        crate::pipeline::gfx_canon::VS_S23_DWORDS
    );
    let ps_space4_parameter = category
        .ps_static_views_param()
        .expect("VertexS23 exposes PS space4 table");
    let ps_promo_base = category.ps_promo_base();
    let samplers = crate::pipeline::gfx_canon::shared_samplers(false);
    let rs_descriptor = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    let mut rs_blob: Option<ID3DBlob> = None;
    let mut rs_error: Option<ID3DBlob> = None;
    let rs_resource = unsafe {
        D3D12SerializeVersionedRootSignature(&rs_descriptor, &mut rs_blob, Some(&mut rs_error))
    };
    if let Err(error) = rs_resource {
        let notice = rs_error
            .map(|this_rs_error| unsafe {
                String::from_utf8_lossy(slice::from_raw_parts(
                    this_rs_error.GetBufferPointer().cast::<u8>(),
                    this_rs_error.GetBufferSize(),
                ))
                .into_owned()
            })
            .unwrap_or_default();
        panic!("VertexS23 root serialize failed: {error:?}: {notice}");
    }
    let rs_blob = rs_blob.unwrap();
    let root: ID3D12RootSignature = unsafe {
        device.CreateRootSignature(
            0,
            slice::from_raw_parts(
                rs_blob.GetBufferPointer().cast::<u8>(),
                rs_blob.GetBufferSize(),
            ),
        )
    }
    .unwrap();

    let compile = |source: &str, target: windows::core::PCSTR| -> ID3DBlob {
        let mut code: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        let r = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                None,
                None,
                None,
                s!("main"),
                target,
                0,
                0,
                &mut code,
                Some(&mut error),
            )
        };
        if let Err(this_error) = r {
            let notice = error
                .map(|item| unsafe {
                    String::from_utf8_lossy(slice::from_raw_parts(
                        item.GetBufferPointer().cast::<u8>(),
                        item.GetBufferSize(),
                    ))
                    .into_owned()
                })
                .unwrap_or_default();
            panic!("shader compile failed: {this_error:?}: {notice}");
        }
        code.unwrap()
    };

    let vs_code = compile(
        r#"
        float4 main(uint vid : SV_VertexID) : SV_Position {
            float2 p = float2((vid == 1) ? 3.0 : -1.0, (vid == 2) ? 3.0 : -1.0);
            return float4(p, 0.0, 1.0);
        }
        "#,
        s!("vs_5_1"),
    );

    // Build a real Pixel Shader reading 48 SRVs in space4 (t0..t47, exercising t32..t47 beyond CS 32-SRV cap!)
    // plus all 4 PS_S2 promoted root CBVs (b0..b3, space2). Slot t13 is intentionally bound to a null SRV (0).
    let mut ps_source = String::new();
    for reg in 0..4u32 {
        ps_source.push_str(&format!(
            "cbuffer Cb{reg} : register(b{reg}, space2) {{ uint c{reg}; }};\n"
        ));
    }
    for reg in 0..48u32 {
        ps_source.push_str(&format!(
            "ByteAddressBuffer s{reg} : register(t{reg}, space4);\n"
        ));
    }
    ps_source.push_str("uint main() : SV_Target0 {\n    uint acc = c0 + c1 + c2 + c3;\n");
    for reg in 0..48u32 {
        ps_source.push_str(&format!("    acc += s{reg}.Load(0);\n"));
    }
    ps_source.push_str("    return acc;\n}\n");
    let ps_code = compile(&ps_source, s!("ps_5_1"));

    let mut rt_blend = D3D12_RENDER_TARGET_BLEND_DESC::default();
    rt_blend.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
    let mut pso_descriptor = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        pRootSignature: unsafe { mem::transmute_copy(&root) },
        VS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: unsafe { vs_code.GetBufferPointer() },
            BytecodeLength: unsafe { vs_code.GetBufferSize() },
        },
        PS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: unsafe { ps_code.GetBufferPointer() },
            BytecodeLength: unsafe { ps_code.GetBufferSize() },
        },
        BlendState: D3D12_BLEND_DESC {
            AlphaToCoverageEnable: false.into(),
            IndependentBlendEnable: false.into(),
            RenderTarget: [rt_blend; 8],
        },
        SampleMask: u32::MAX,
        RasterizerState: D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE_SOLID,
            CullMode: D3D12_CULL_MODE_NONE,
            DepthClipEnable: false.into(),
            ..Default::default()
        },
        DepthStencilState: D3D12_DEPTH_STENCIL_DESC::default(),
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    };
    pso_descriptor.RTVFormats[0] = DXGI_FORMAT_R32_UINT;
    let pipeline_state: ID3D12PipelineState =
        unsafe { device.CreateGraphicsPipelineState(&pso_descriptor) }.unwrap();

    // Heaps: CPU-only staging heap (64 slots) + shader-visible CBV/SRV/UAV heap (256 slots, 80-slot tail room) + RTV heap.
    let cbv_srv_kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    let step = unsafe { device.GetDescriptorHandleIncrementSize(cbv_srv_kind) } as usize;
    let cpu_heap: ID3D12DescriptorHeap = unsafe {
        device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: cbv_srv_kind,
                NumDescriptors: 64,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
            .unwrap()
    };
    let sv_heap: ID3D12DescriptorHeap = unsafe {
        device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: cbv_srv_kind,
                NumDescriptors: 256,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .unwrap()
    };
    let rtv_heap: ID3D12DescriptorHeap = unsafe {
        device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
            .unwrap()
    };
    let cpu_start = unsafe { cpu_heap.GetCPUDescriptorHandleForHeapStart().ptr };
    let sv_cpu_start = unsafe { sv_heap.GetCPUDescriptorHandleForHeapStart().ptr };
    let sv_gpu_start = unsafe { sv_heap.GetGPUDescriptorHandleForHeapStart().ptr };
    let rtv_handle = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };
    let cpu_at = |number: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: cpu_start + number as usize * step,
    };
    let sv_cpu = |number: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: sv_cpu_start + number as usize * step,
    };
    let sv_gpu = |number: u32| D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: sv_gpu_start + number as u64 * step as u64,
    };

    // Create 4 PS_S2 CBVs (values 1000, 2000, 3000, 4000) and 48 SRV source buffers (t13 is null SRV = 0).
    let cb_buffer = create_buffer(
        &device,
        D3D12_HEAP_TYPE_UPLOAD,
        4 * 256,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    );
    unsafe {
        let mut null_mut_result: *mut core::ffi::c_void = ptr::null_mut();
        cb_buffer.Map(0, None, Some(&mut null_mut_result)).unwrap();
        for index in 0..4usize {
            *null_mut_result.cast::<u8>().add(index * 256).cast::<u32>() =
                ((index + 1) * 1000) as u32;
        }
        cb_buffer.Unmap(0, None);
    }
    let cb_va = unsafe { cb_buffer.GetGPUVirtualAddress() };

    let srv_buffer = create_buffer(
        &device,
        D3D12_HEAP_TYPE_UPLOAD,
        48 * 16,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    );
    let mut expected: u32 = 1000 + 2000 + 3000 + 4000;
    unsafe {
        let mut null_mut_result: *mut core::ffi::c_void = ptr::null_mut();
        srv_buffer.Map(0, None, Some(&mut null_mut_result)).unwrap();
        for index in 0..48u32 {
            let value = (index + 1) * 7;
            *null_mut_result
                .cast::<u8>()
                .add(index as usize * 16)
                .cast::<u32>() = value;
            if index != 13 {
                expected += value;
            }
        }
        srv_buffer.Unmap(0, None);
    }

    // Populate CPU-only staging descriptors (t13 = null raw SRV) and batched-copy tight 48 slots into sv_heap[80..128].
    for index in 0..48u32 {
        let raw_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: if index == 13 { 0 } else { index as u64 * 4 },
                    NumElements: 4,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        unsafe {
            if index == 13 {
                device.CreateShaderResourceView(
                    None::<&ID3D12Resource>,
                    Some(&raw_srv),
                    cpu_at(index),
                );
            } else {
                device.CreateShaderResourceView(&srv_buffer, Some(&raw_srv), cpu_at(index));
            }
        }
    }
    // Tight 48-slot table at table_base = 80 (80 + 80 = 160 <= 256 declared bounds!).
    let table_base = 80u32;
    let dsts: [D3D12_CPU_DESCRIPTOR_HANDLE; 48] =
        std::array::from_fn(|i| sv_cpu(table_base + i as u32));
    let srcs: [D3D12_CPU_DESCRIPTOR_HANDLE; 48] = std::array::from_fn(|i| cpu_at(i as u32));
    unsafe {
        device.CopyDescriptors(
            48,
            dsts.as_ptr(),
            None,
            48,
            srcs.as_ptr(),
            None,
            cbv_srv_kind,
        );
    }

    // 4x4 R32_UINT render target + 256B readback buffer.
    let mut resource: Option<ID3D12Resource> = None;
    let d3_d12_heap_properties = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let rt_descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 4,
        Height: 4,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R32_UINT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    unsafe {
        device
            .CreateCommittedResource(
                &d3_d12_heap_properties,
                D3D12_HEAP_FLAG_NONE,
                &rt_descriptor,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                None,
                &mut resource,
            )
            .unwrap();
    }
    let rt = resource.unwrap();
    unsafe { device.CreateRenderTargetView(&rt, None, rtv_handle) };
    let buffer = create_buffer(
        &device,
        D3D12_HEAP_TYPE_READBACK,
        1024,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );

    let queue: ID3D12CommandQueue = unsafe {
        device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .unwrap()
    };
    let allocation: ID3D12CommandAllocator = unsafe {
        device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap()
    };
    let list: ID3D12GraphicsCommandList = unsafe {
        device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
            .unwrap()
    };
    let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap() };

    let transition =
        |res: &ID3D12Resource, earlier: D3D12_RESOURCE_STATES, later: D3D12_RESOURCE_STATES| {
            D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: unsafe { mem::transmute_copy(res) },
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: earlier,
                        StateAfter: later,
                    }),
                },
            }
        };

    let sampler_heap: ID3D12DescriptorHeap = unsafe {
        device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .unwrap()
    };

    unsafe {
        list.SetDescriptorHeaps(&[Some(sv_heap.clone()), Some(sampler_heap.clone())]);
        list.SetGraphicsRootSignature(&root);
        list.SetPipelineState(&pipeline_state);
        for index in 0..4u32 {
            list.SetGraphicsRootConstantBufferView(
                ps_promo_base + index,
                cb_va + u64::from(index) * 256,
            );
        }
        list.SetGraphicsRootDescriptorTable(ps_space4_parameter, sv_gpu(table_base));
        list.OMSetRenderTargets(1, Some(&rtv_handle), false, None);
        let d3_d12_viewport = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 4.0,
            Height: 4.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let area = Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: 4,
            bottom: 4,
        };
        list.RSSetViewports(&[d3_d12_viewport]);
        list.RSSetScissorRects(&[area]);
        list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        list.DrawInstanced(3, 1, 0, 0);

        list.ResourceBarrier(&[transition(
            &rt,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        let target_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R32_UINT,
                        Width: 4,
                        Height: 4,
                        Depth: 1,
                        RowPitch: 256,
                    },
                },
            },
        };
        let source_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: mem::transmute_copy(&rt),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        list.CopyTextureRegion(&target_loc, 0, 0, 0, &source_loc, None);
        list.Close().unwrap();

        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        queue.Signal(&fence, 1).unwrap();
        let ev = Win32::System::Threading::CreateEventA(None, false, false, None).unwrap();
        fence.SetEventOnCompletion(1, ev).unwrap();
        Win32::System::Threading::WaitForSingleObject(ev, 10_000);
        let _ = Win32::Foundation::CloseHandle(ev);
        device.GetDeviceRemovedReason().unwrap_or_else(|error| {
            panic!("D3D12 DeviceRemoved in ps_space4_tight_slots_gbv: {error:?}")
        });
    }

    let actual = unsafe {
        let mut pointer: *mut core::ffi::c_void = ptr::null_mut();
        let span = D3D12_RANGE { Begin: 0, End: 256 };
        buffer.Map(0, Some(&span), Some(&mut pointer)).unwrap();
        let v = *pointer.cast::<u32>();
        let empty = D3D12_RANGE { Begin: 0, End: 0 };
        buffer.Unmap(0, Some(&empty));
        v
    };
    let _ = DXGI_FORMAT_UNKNOWN;
    println!(
        "ps_space4 readback: got={actual} expected={expected} fence={}",
        unsafe { fence.GetCompletedValue() }
    );
    assert_eq!(
        actual, expected,
        "PS space4 48-SRV (with null t13) + 4 PS_S2 CBVs must sum bit-exact"
    );
    let (_, bad) = drain_info_queue(&device, "ps_space4_tight_slots_gbv");
    assert_eq!(
        bad, 0,
        "PS space4 tight slots + PS_S2 + batched CopyDescriptors must produce 0 GBV warnings/errors"
    );
    println!(
        "GB202 PS SPACE4 TIGHT-SLOT + PS_S2 + CPU-COPY GBV TEST PASSED: 0 ERRORS, 0 GBV WARNINGS!"
    );
}
