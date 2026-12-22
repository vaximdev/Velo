//! Host D3D12 checks for emitted shaders: pipeline creation.

use super::FLAT_TABLE_SPACE;
use super::MAX_STATIC_SRVS_CS;
use super::MAX_STATIC_SRVS_PS;
use super::MAX_STATIC_UAVS;
use super::PROMO_CBV_SPACE;
use super::ROOT_CBV_SPACE;
use super::SAMPLER_SPACE;
use super::STATIC_VIEW_SPACE;
use super::StoreProvenance;
use super::USER_DATA_SPACE;
use super::host_signature;
use super::shader::Shader;
use crate::native::HwStage;
use std::env;
use std::ffi::CString;
use std::mem;
use std::ptr;
use std::slice;

use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, PCSTR};

use super::HostShader;
use super::container::SigElement;
use crate::dxbc::{Container, FourCC};

pub struct Host {
    pub device: ID3D12Device,
}

/// Serialises GPU/WARP shader tests across modules (concurrent WARP devices
/// can crash the test process).
#[cfg(test)]
pub(crate) static GPU_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What the stage declares that a pipeline must match.
fn sig(dxil: &[u8], fourcc: FourCC) -> Result<Vec<SigElement>, String> {
    let map_error_result = Container::parse(dxil).map_err(|error| error.to_string())?;
    match map_error_result.part(fourcc) {
        Some(p) => host_signature(p.data).map_err(|error| error.to_string()),
        None => Ok(Vec::new()),
    }
}

fn format(signature_element: &SigElement) -> DXGI_FORMAT {
    let i = usize::from(signature_element.cols.clamp(1, 4)) - 1;
    match signature_element.comp {
        9 => [
            DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_R32G32_FLOAT,
            DXGI_FORMAT_R32G32B32_FLOAT,
            DXGI_FORMAT_R32G32B32A32_FLOAT,
        ][i],
        8 => [
            DXGI_FORMAT_R16_FLOAT,
            DXGI_FORMAT_R16G16_FLOAT,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
        ][i],
        4 => [
            DXGI_FORMAT_R32_SINT,
            DXGI_FORMAT_R32G32_SINT,
            DXGI_FORMAT_R32G32B32_SINT,
            DXGI_FORMAT_R32G32B32A32_SINT,
        ][i],
        2 => [
            DXGI_FORMAT_R16_SINT,
            DXGI_FORMAT_R16G16_SINT,
            DXGI_FORMAT_R16G16B16A16_SINT,
            DXGI_FORMAT_R16G16B16A16_SINT,
        ][i],
        3 => [
            DXGI_FORMAT_R16_UINT,
            DXGI_FORMAT_R16G16_UINT,
            DXGI_FORMAT_R16G16B16A16_UINT,
            DXGI_FORMAT_R16G16B16A16_UINT,
        ][i],
        _ => [
            DXGI_FORMAT_R32_UINT,
            DXGI_FORMAT_R32G32_UINT,
            DXGI_FORMAT_R32G32B32_UINT,
            DXGI_FORMAT_R32G32B32A32_UINT,
        ][i],
    }
}

fn target_format(signature_element: &SigElement) -> DXGI_FORMAT {
    match signature_element.comp {
        9 => DXGI_FORMAT_R32G32B32A32_FLOAT,
        4 => DXGI_FORMAT_R32G32B32A32_SINT,
        _ => DXGI_FORMAT_R32G32B32A32_UINT,
    }
}

fn err(error: windows::core::Error) -> String {
    error.message().to_string()
}

impl Host {
    /// The default adapter, or WARP with `VELO_WARP=1`.
    pub fn new() -> Result<Self, String> {
        let warp = env::var("VELO_WARP").is_ok_and(|value| value == "1");
        // SAFETY: plain D3D12/DXGI calls with valid out pointers.
        unsafe {
            // `VELO_D3D12_DEBUG`: the debug layer, whose messages a
            // refused pipeline's error then carries.
            if env::var_os("VELO_D3D12_DEBUG").is_some() {
                let mut debug: Option<ID3D12Debug> = None;
                if D3D12GetDebugInterface(&mut debug).is_ok()
                    && let Some(debug) = debug
                {
                    debug.EnableDebugLayer();
                }
            }
            let mut device: Option<ID3D12Device> = None;
            if warp {
                let factory: IDXGIFactory4 =
                    CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().map_err(err)?;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
            } else {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                // A machine without a graphics card gives the software
                // adapter as its default device: that is no hardware
                // device, and is refused as where there is none.
                if let Some(created) = &device {
                    let factory: IDXGIFactory4 =
                        CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
                    if let Ok(adapter) =
                        factory.EnumAdapterByLuid::<IDXGIAdapter1>(created.GetAdapterLuid())
                        && let Ok(descriptor) = adapter.GetDesc1()
                        && (descriptor.Flags & 2 != 0
                            || (descriptor.VendorId == 0x1414 && descriptor.DeviceId == 0x8c))
                    {
                        return Err("the default device is the software adapter".to_owned());
                    }
                }
            }
            let device = device.ok_or("no device")?;
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_SHADER_MODEL,
                    (&raw mut sm).cast(),
                    size_of_val(&sm) as u32,
                )
                .map_err(err)?;
            if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                return Err(format!(
                    "the device supports SM {:#x} only",
                    sm.HighestShaderModel.0
                ));
            }
            Ok(Host { device })
        }
    }

    /// The root signature translated shaders expect: user data per stage
    /// at `b0`, immediate samplers per stage at `s<n>`, heaps directly
    /// indexed.
    pub fn root_signature(
        &self,
        host_shader: &HostShader,
        ps: &HostShader,
    ) -> Result<ID3D12RootSignature, String> {
        self.root_signature_for(&[
            (host_shader, D3D12_SHADER_VISIBILITY_VERTEX),
            (ps, D3D12_SHADER_VISIBILITY_PIXEL),
        ])
    }

    /// The root signature for these stages: user data of stage k is root
    /// parameter k, root views follow.
    pub fn root_signature_for(
        &self,
        stages: &[(&HostShader, D3D12_SHADER_VISIBILITY)],
    ) -> Result<ID3D12RootSignature, String> {
        let mut static_view_ranges: Vec<[D3D12_DESCRIPTOR_RANGE1; 2]> = Vec::new();
        let mut parameters: Vec<D3D12_ROOT_PARAMETER1> = stages
            .iter()
            .map(|&(item, vis)| D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: USER_DATA_SPACE,
                        Num32BitValues: item.user_data_dwords().max(1),
                    },
                },
                ShaderVisibility: vis,
            })
            .collect();
        // By slot, then kind: 0 CBV, 1 SRV, 2 UAV.
        let mut views: Vec<(u8, u8)> = stages
            .iter()
            .flat_map(|(s, _)| {
                let cbvs = s.root_cbvs.iter().map(|&root_cbv| (root_cbv, 0));
                let srvs = s.root_srvs.iter().map(|&root_srv| (root_srv, 1));
                cbvs.chain(srvs)
                    .chain(s.root_uavs.iter().map(|&root_uav| (root_uav, 2)))
            })
            .collect();
        views.sort_unstable();
        views.dedup();
        for (slot, category) in views {
            parameters.push(D3D12_ROOT_PARAMETER1 {
                ParameterType: match category {
                    1 => D3D12_ROOT_PARAMETER_TYPE_SRV,
                    2 => D3D12_ROOT_PARAMETER_TYPE_UAV,
                    _ => D3D12_ROOT_PARAMETER_TYPE_CBV,
                },
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: u32::from(slot),
                        RegisterSpace: ROOT_CBV_SPACE,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            });
        }
        for &(item, vis) in stages {
            for &(slot, _) in &item.flat_tables {
                parameters.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                            ShaderRegister: u32::from(slot),
                            RegisterSpace: FLAT_TABLE_SPACE,
                            Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
                        },
                    },
                    ShaderVisibility: vis,
                });
            }
            for &cbv in &item.promo_cbvs {
                parameters.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                            ShaderRegister: u32::from(cbv.reg),
                            RegisterSpace: PROMO_CBV_SPACE,
                            Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                        },
                    },
                    ShaderVisibility: vis,
                });
            }
            if !item.static_views.is_empty() {
                let srv_cap = if vis == D3D12_SHADER_VISIBILITY_PIXEL {
                    MAX_STATIC_SRVS_PS as u32
                } else {
                    MAX_STATIC_SRVS_CS as u32
                };
                static_view_ranges.push([
                    D3D12_DESCRIPTOR_RANGE1 {
                        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                        NumDescriptors: srv_cap,
                        BaseShaderRegister: 0,
                        RegisterSpace: STATIC_VIEW_SPACE,
                        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                            | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                        OffsetInDescriptorsFromTableStart: 0,
                    },
                    D3D12_DESCRIPTOR_RANGE1 {
                        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                        NumDescriptors: MAX_STATIC_UAVS as u32,
                        BaseShaderRegister: 0,
                        RegisterSpace: STATIC_VIEW_SPACE,
                        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                            | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                        OffsetInDescriptorsFromTableStart: srv_cap,
                    },
                ]);
                parameters.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                            NumDescriptorRanges: 2,
                            pDescriptorRanges: ptr::null(),
                        },
                    },
                    ShaderVisibility: vis,
                });
            }
        }
        let mut sv_index = 0usize;
        for parameter in &mut parameters {
            if parameter.ParameterType == D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE
                && unsafe {
                    parameter
                        .Anonymous
                        .DescriptorTable
                        .pDescriptorRanges
                        .is_null()
                }
            {
                parameter.Anonymous.DescriptorTable.pDescriptorRanges =
                    static_view_ranges[sv_index].as_ptr();
                sv_index += 1;
            }
        }
        let samplers = static_samplers(stages);
        let descriptor = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: parameters.len() as u32,
                    pParameters: parameters.as_ptr(),
                    NumStaticSamplers: samplers.len() as u32,
                    pStaticSamplers: samplers.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
                        | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
                },
            },
        };
        // SAFETY: the description points at live arrays.
        unsafe {
            let mut blob = None;
            let mut error = None;
            D3D12SerializeVersionedRootSignature(&descriptor, &mut blob, Some(&mut error))
                .map_err(err)?;
            let blob: ID3DBlob = blob.ok_or("no root signature blob")?;
            let raw_bytes =
                slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature =
                self.device.CreateRootSignature(0, raw_bytes).map_err(err)?;
            Ok(root)
        }
    }

    /// A compute pipeline; user data is root parameter 0.
    pub fn compute_pipeline(
        &self,
        host_shader: &HostShader,
    ) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        let root = self.root_signature_for(&[(host_shader, D3D12_SHADER_VISIBILITY_ALL)])?;
        let pipeline_state = self.compute_pipeline_with(&root, &host_shader.dxil)?;
        Ok((root, pipeline_state))
    }

    pub fn compute_pipeline_with(
        &self,
        root: &ID3D12RootSignature,
        raw_bytes: &[u8],
    ) -> Result<ID3D12PipelineState, String> {
        let descriptor = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the descriptor never releases.
            pRootSignature: unsafe { mem::transmute_copy(root) },
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: raw_bytes.as_ptr().cast(),
                BytecodeLength: raw_bytes.len(),
            },
            ..Default::default()
        };
        let _zone = velo_tracy::zone!("pipeline: create (compute)");
        // SAFETY: the description points at live data.
        unsafe { self.device.CreateComputePipelineState(&descriptor) }
            .map_err(|error| self.explained(error))
    }

    /// The error with the debug layer's messages since the last call, if
    /// the layer is on (`VELO_D3D12_DEBUG`).
    fn explained(&self, error: windows::core::Error) -> String {
        let mut contents = err(error);
        let Ok(queue) = self.device.cast::<ID3D12InfoQueue>() else {
            return contents;
        };
        // SAFETY: each message is read into a buffer of the size the queue
        // asks for, aligned for the message header.
        unsafe {
            for index in 0..queue.GetNumStoredMessages() {
                let mut length = 0usize;
                let _ = queue.GetMessage(index, None, &mut length);
                let mut buffer = vec![0u64; length.div_ceil(8)];
                let notice = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(index, Some(notice), &mut length).is_ok() {
                    let this_message = &*notice;
                    let raw_bytes = slice::from_raw_parts(
                        this_message.pDescription,
                        this_message.DescriptionByteLength.saturating_sub(1),
                    );
                    contents.push_str(" | ");
                    contents.push_str(&String::from_utf8_lossy(raw_bytes));
                }
            }
            queue.ClearStoredMessages();
        }
        contents
    }

    /// A graphics pipeline from a vertex and a pixel shader, with float or
    /// integer 32-bit targets as the pixel shader writes them.
    pub fn pipeline(
        &self,
        host_shader: &HostShader,
        ps: &HostShader,
    ) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        let root = self.root_signature(host_shader, ps)?;
        let pipeline_state = self.pipeline_with(&root, &host_shader.dxil, &ps.dxil)?;
        Ok((root, pipeline_state))
    }

    /// A graphics pipeline with the given root signature; vertex inputs
    /// packed in register order.
    pub fn pipeline_with(
        &self,
        root: &ID3D12RootSignature,
        raw_bytes: &[u8],
        bytes: &[u8],
    ) -> Result<ID3D12PipelineState, String> {
        let inputs = sig(raw_bytes, FourCC::ISG1)?;
        let names: Vec<CString> = inputs
            .iter()
            .map(|input| CString::new(input.name.clone()).unwrap())
            .collect();
        let layout: Vec<D3D12_INPUT_ELEMENT_DESC> = inputs
            .iter()
            .zip(&names)
            .filter(|(input, _)| input.kind == 0)
            .map(|(input, this_name)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(this_name.as_ptr().cast()),
                SemanticIndex: input.index,
                Format: format(input),
                InputSlot: 0,
                AlignedByteOffset: D3D12_APPEND_ALIGNED_ELEMENT,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            })
            .collect();
        let outputs = sig(bytes, FourCC::OSG1)?;
        let mut descriptor = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the descriptor never releases.
            pRootSignature: unsafe { mem::transmute_copy(root) },
            VS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: raw_bytes.as_ptr().cast(),
                BytecodeLength: raw_bytes.len(),
            },
            PS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: layout.as_ptr(),
                NumElements: layout.len() as u32,
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        for rt in &mut descriptor.BlendState.RenderTarget {
            rt.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        }
        for output in outputs.iter().filter(|output| output.kind == 16) {
            let n = output.row.unwrap_or(0) as usize;
            descriptor.RTVFormats[n] = target_format(output);
            descriptor.NumRenderTargets = descriptor.NumRenderTargets.max(n as u32 + 1);
        }
        if outputs.iter().any(|o| matches!(o.kind, 17..=19)) {
            descriptor.DSVFormat = DXGI_FORMAT_D32_FLOAT;
            descriptor.DepthStencilState.DepthEnable = true.into();
            descriptor.DepthStencilState.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
            descriptor.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
        }
        if outputs.iter().any(|output| output.kind == 20) {
            descriptor.DSVFormat = DXGI_FORMAT_D32_FLOAT_S8X24_UINT;
            descriptor.DepthStencilState.StencilEnable = true.into();
        }
        let _zone = velo_tracy::zone!("pipeline: create (graphics)");
        // SAFETY: the description points at live data.
        let pipeline_state = unsafe { self.device.CreateGraphicsPipelineState(&descriptor) };
        pipeline_state.map_err(err)
    }

    /// A mesh pipeline from a mesh and a pixel shader (user data of the mesh
    /// stage is root parameter 0, the pixel stage's 1).
    pub fn mesh_pipeline(
        &self,
        host_shader: &HostShader,
        ps: &HostShader,
    ) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
        let root = self.root_signature_for(&[
            (host_shader, D3D12_SHADER_VISIBILITY_MESH),
            (ps, D3D12_SHADER_VISIBILITY_PIXEL),
        ])?;
        let pipeline_state = self.mesh_pipeline_with(&root, &host_shader.dxil, &ps.dxil)?;
        Ok((root, pipeline_state))
    }

    /// A mesh pipeline with the given root signature: the pipeline-state
    /// stream form, with the targets [`Host::pipeline_with`] would use.
    pub fn mesh_pipeline_with(
        &self,
        root: &ID3D12RootSignature,
        raw_bytes: &[u8],
        bytes: &[u8],
    ) -> Result<ID3D12PipelineState, String> {
        /// A stream subobject: its type, then its description, pointer-aligned.
        #[repr(C, align(8))]
        struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);
        #[repr(C)]
        struct Stream {
            root: Sub<*mut std::ffi::c_void>,
            ms: Sub<D3D12_SHADER_BYTECODE>,
            ps: Sub<D3D12_SHADER_BYTECODE>,
            blend: Sub<D3D12_BLEND_DESC>,
            mask: Sub<u32>,
            raster: Sub<D3D12_RASTERIZER_DESC>,
            depth: Sub<D3D12_DEPTH_STENCIL_DESC>,
            targets: Sub<D3D12_RT_FORMAT_ARRAY>,
            dsv: Sub<DXGI_FORMAT>,
            samples: Sub<DXGI_SAMPLE_DESC>,
        }
        let outputs = sig(bytes, FourCC::OSG1)?;
        let mut blend = D3D12_BLEND_DESC::default();
        for rt in &mut blend.RenderTarget {
            rt.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        }
        let mut targets = D3D12_RT_FORMAT_ARRAY::default();
        for output in outputs.iter().filter(|output| output.kind == 16) {
            let n = output.row.unwrap_or(0) as usize;
            targets.RTFormats[n] = target_format(output);
            targets.NumRenderTargets = targets.NumRenderTargets.max(n as u32 + 1);
        }
        let mut depth = D3D12_DEPTH_STENCIL_DESC::default();
        let mut dsv = DXGI_FORMAT_UNKNOWN;
        if outputs.iter().any(|o| matches!(o.kind, 17..=19)) {
            dsv = DXGI_FORMAT_D32_FLOAT;
            depth.DepthEnable = true.into();
            depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
            depth.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
        }
        if outputs.iter().any(|output| output.kind == 20) {
            dsv = DXGI_FORMAT_D32_FLOAT_S8X24_UINT;
            depth.StencilEnable = true.into();
        }
        let code = |this_bytes: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: this_bytes.as_ptr().cast(),
            BytecodeLength: this_bytes.len(),
        };
        let mut stream = Stream {
            root: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
                root.as_raw(),
            ),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, code(raw_bytes)),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, code(bytes)),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, blend),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, u32::MAX),
            raster: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
                D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
            ),
            depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, depth),
            targets: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
                targets,
            ),
            dsv: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
                dsv,
            ),
            samples: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
                DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
            ),
        };
        let descriptor = D3D12_PIPELINE_STATE_STREAM_DESC {
            SizeInBytes: size_of::<Stream>(),
            pPipelineStateSubobjectStream: (&raw mut stream).cast(),
        };
        let device: ID3D12Device2 = self.device.cast().map_err(err)?;
        let _zone = velo_tracy::zone!("pipeline: create (mesh)");
        // SAFETY: the stream points at live data and outlives the call.
        unsafe { device.CreatePipelineState(&descriptor) }.map_err(err)
    }
}

pub fn static_samplers(
    stages: &[(&HostShader, D3D12_SHADER_VISIBILITY)],
) -> Vec<D3D12_STATIC_SAMPLER_DESC> {
    let mut samplers = Vec::new();
    for &(item, vis) in stages {
        for (register, d) in item.declared_samplers() {
            let [u, v, w] = d
                .address
                .map(|this_address| D3D12_TEXTURE_ADDRESS_MODE(this_address as i32));
            samplers.push(D3D12_STATIC_SAMPLER_DESC {
                Filter: D3D12_FILTER(d.filter as i32),
                AddressU: u,
                AddressV: v,
                AddressW: w,
                MipLODBias: d.mip_lod_bias,
                MaxAnisotropy: d.max_anisotropy,
                ComparisonFunc: D3D12_COMPARISON_FUNC(d.comparison as i32),
                BorderColor: D3D12_STATIC_BORDER_COLOR(d.border as i32),
                MinLOD: d.min_lod,
                MaxLOD: d.max_lod,
                ShaderRegister: register,
                RegisterSpace: SAMPLER_SPACE,
                ShaderVisibility: vis,
            });
        }
    }
    samplers
}

/// A vertex shader that feeds `ps`'s inputs (zeros) and a position.
pub fn stub_vs(host_shader: &HostShader) -> Result<HostShader, String> {
    let inputs = sig(&host_shader.dxil, FourCC::ISG1)?;
    let mut outputs: Vec<SigElement> = inputs
        .into_iter()
        .filter(|e| matches!(e.kind, 0 | 3 | 6 | 7))
        .collect();
    if !outputs.iter().any(|output| output.kind == 3) {
        let table_row = outputs
            .iter()
            .filter_map(|output| output.row)
            .map(|item| item + 1)
            .max()
            .unwrap_or(0);
        outputs.push(SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(table_row),
            col: 0,
            cols: 4,
            usage: 0,
            half: false,
        });
    }
    Ok(stub(false, outputs))
}

/// A pixel shader that reads nothing and writes target 0.
pub fn stub_ps() -> HostShader {
    let target = SigElement {
        name: "SV_Target".into(),
        index: 0,
        kind: 16,
        comp: 9,
        interp: 0,
        row: Some(0),
        col: 0,
        cols: 4,
        usage: 0,
        half: false,
    };
    stub(true, vec![target])
}

fn stub(pixel: bool, outputs: Vec<SigElement>) -> HostShader {
    use super::bitcode::{Attr, Term};
    let mut this_shader = Shader::new(pixel);
    let this_entry = this_shader.entry;
    for (index, output) in outputs.iter().enumerate() {
        for column in 0..output.cols {
            let (suffix, zero) = match output.comp {
                9 => (".f32", this_shader.m.f32(0)),
                8 => (".f16", this_shader.m.f16(0)),
                2 | 3 => (".i16", this_shader.m.i16(0)),
                _ => (".i32", this_shader.m.i32(0)),
            };
            let arguments = [
                this_shader.m.i32(index as u32),
                this_shader.m.i32(0),
                this_shader.m.i8(column),
                zero,
            ];
            this_shader.op(
                this_entry,
                &format!("storeOutput{suffix}"),
                Attr::NoUnwind,
                this_shader.t.void,
                5,
                &arguments,
            );
        }
    }
    this_shader.outputs = outputs
        .into_iter()
        .map(|mut output| {
            output.usage = (1 << output.cols) - 1;
            output
        })
        .collect();
    this_shader.m.terminate(this_entry, Term::Ret);
    HostShader {
        stage: if pixel { HwStage::Ps } else { HwStage::Vs },
        dxil: this_shader.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        global_sampler_regs: false,
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        store_provenance: StoreProvenance::no_stores(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        flat_tables: Vec::new(),
        promo_cbvs: Vec::new(),
        static_views: Vec::new(),
    }
}
