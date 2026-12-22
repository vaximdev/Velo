//! Host pipelines for title pipelines (decision 0007, step 3): the
//! title's graphics state with the translated shaders, under a root
//! signature of our own that the translated shaders' bindings define
//! (`velo_shader::emit`): per stage one block of root constants for the
//! user data, root views for the title's root views, static samplers for
//! the immediate samplers, and directly indexed heaps.

use super::blobs;
use super::cs_canon;
use super::cs_canon::CsCanonKey;
use super::cs_canon::CsCanonRootKey;
use super::dual;
use super::dual::Twin;
use super::gfx_canon;
use super::quad_mask_stage;
use super::roots;
use super::rr_rt_blend;
use super::samplers;
use crate::dlss;
use crate::host::HostList;
use crate::host::PROMO_CBV_STATS;
use crate::indirect;
use crate::indirect::RECT_MESH_RECORD_BYTES;
use crate::nvapi;
use crate::nvapi::NVAPI_EXTN_REGISTER;
use crate::nvapi::NVAPI_EXTN_SPACE;
use crate::perf_flags;
use crate::resource;
use crate::rrhit;
use crate::rrraw::SIBLING_ABSENT;
use crate::rrraw::state;
use crate::rrraw::state::BootFrame;
use crate::rrraw::state::SiblingResult;
use crate::rrraw::state::Taint;
use crate::rt;
use crate::shader_replace;
use crate::tonemap;
use crate::tonemap::LAYER_CONSTANTS_REGISTER;
use crate::tonemap::LAYER_CONSTANTS_SPACE;
use crate::tonemap::VignetteCbTarget;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::{CStr, CString};
use std::mem;
use std::mem::ManuallyDrop;
use std::ptr;
use std::slice;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, RwLock, Weak};
use velo_shader::ResourceType;
use velo_shader::UsedResource;
use velo_shader::emit;
use velo_shader::emit::EVERY_ENTRY;
use velo_shader::emit::FLAT_TABLE_SPACE;
use velo_shader::emit::PROMO_CBV_SPACE;
use velo_shader::emit::PromoCbv;
use velo_shader::emit::RECT_DRAW_DWORDS;
use velo_shader::emit::RECT_DRAW_REGISTER;
use velo_shader::emit::RECT_DRAW_SPACE;
use velo_shader::emit::RectTransform;
use velo_shader::emit::SLOT_FAULTS;
use velo_shader::emit::SLOT_SHIFTS;
use velo_shader::emit::SLOT_STRIDES;
use velo_shader::emit::StaticView;
use velo_shader::emit::StoreProvenance;
use velo_shader::emit::UserData;
use velo_shader::emit::hdr_join;
use velo_shader::emit::sites::RTAS_VIEWS;
use velo_shader::emit::sites::SLOT_RT_COUNTS;
use velo_shader::resource::RootIndexedView;
use windows::Win32;

use velo_shader::emit::{ROOT_CBV_SPACE, SAMPLER_SPACE, USER_DATA_SPACE};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR};

use super::{Shader, Translated};
use crate::host::host;

/// A stream's graphics state, owned (the title's stream lives only for the
/// creation call). Subobjects the stream leaves out keep D3D12's defaults.
pub(crate) struct GraphicsState {
    blend: D3D12_BLEND_DESC,
    sample_mask: u32,
    rasterizer: D3D12_RASTERIZER_DESC,
    title_bias: i32,
    d16: bool,
    depth: D3D12_DEPTH_STENCIL_DESC,
    depth_bounds: bool,
    /// Input elements, their names pointing into `names`.
    inputs: Vec<D3D12_INPUT_ELEMENT_DESC>,
    names: Vec<CString>,
    strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE,
    pub(crate) topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE,
    pub(crate) targets: D3D12_RT_FORMAT_ARRAY,
    depth_format: DXGI_FORMAT,
    samples: DXGI_SAMPLE_DESC,
}

// SAFETY: the only raw pointers are input semantic names in owned CString
// allocations. Moving the state does not move those allocations.
unsafe impl Send for GraphicsState {}
// SAFETY: shared access cannot mutate the descriptors or their owned names.
// Replacing an input layout requires an exclusive borrow of the state.
unsafe impl Sync for GraphicsState {}

impl Default for GraphicsState {
    fn default() -> Self {
        let target = D3D12_RENDER_TARGET_BLEND_DESC {
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ZERO,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_ZERO,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let keep = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
            StencilPassOp: D3D12_STENCIL_OP_KEEP,
            StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        };
        GraphicsState {
            blend: D3D12_BLEND_DESC {
                RenderTarget: [target; 8],
                ..Default::default()
            },
            sample_mask: u32::MAX,
            rasterizer: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_BACK,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            title_bias: 0,
            d16: false,
            depth: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                StencilReadMask: 0xff,
                StencilWriteMask: 0xff,
                FrontFace: keep,
                BackFace: keep,
                ..Default::default()
            },
            depth_bounds: false,
            inputs: Vec::new(),
            names: Vec::new(),
            strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE_UNDEFINED,
            targets: D3D12_RT_FORMAT_ARRAY::default(),
            depth_format: DXGI_FORMAT_UNKNOWN,
            samples: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
        }
    }
}

/// Integer render target formats: D3D12 cannot blend into them.
fn integer_format(f: DXGI_FORMAT) -> bool {
    matches!(
        f,
        DXGI_FORMAT_R32G32B32A32_UINT
            | DXGI_FORMAT_R32G32B32A32_SINT
            | DXGI_FORMAT_R32G32B32_UINT
            | DXGI_FORMAT_R32G32B32_SINT
            | DXGI_FORMAT_R16G16B16A16_UINT
            | DXGI_FORMAT_R16G16B16A16_SINT
            | DXGI_FORMAT_R32G32_UINT
            | DXGI_FORMAT_R32G32_SINT
            | DXGI_FORMAT_R10G10B10A2_UINT
            | DXGI_FORMAT_R8G8B8A8_UINT
            | DXGI_FORMAT_R8G8B8A8_SINT
            | DXGI_FORMAT_R16G16_UINT
            | DXGI_FORMAT_R16G16_SINT
            | DXGI_FORMAT_R32_UINT
            | DXGI_FORMAT_R32_SINT
            | DXGI_FORMAT_R8G8_UINT
            | DXGI_FORMAT_R8G8_SINT
            | DXGI_FORMAT_R16_UINT
            | DXGI_FORMAT_R16_SINT
            | DXGI_FORMAT_R8_UINT
            | DXGI_FORMAT_R8_SINT
    )
}

/// The title's blend state as the host takes it: blending off on integer
/// render targets. The console ignores blending there, and titles leave it
/// on (the world sets it on an `R8_UINT` target), but D3D12 does not allow
/// it: vkd3d-proton refuses such a pipeline with `E_INVALIDARG` ("using
/// integer format is not supported"), and its draws are lost. With one
/// description for every target, each target gets its own copy so the
/// others keep theirs.
fn host_blend(blend: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY) -> D3D12_BLEND_DESC {
    let total = (targets.NumRenderTargets as usize).min(8);
    let per_target = blend.IndependentBlendEnable.as_bool();
    let blends = |number: usize| {
        blend.RenderTarget[if per_target { number } else { 0 }]
            .BlendEnable
            .as_bool()
    };
    if !(0..total).any(|index| integer_format(targets.RTFormats[index]) && blends(index)) {
        return *blend;
    }
    let mut host = *blend;
    if !per_target {
        host.IndependentBlendEnable = true.into();
        host.RenderTarget = [blend.RenderTarget[0]; 8];
    }
    for index in 0..total {
        if integer_format(targets.RTFormats[index]) {
            host.RenderTarget[index].BlendEnable = false.into();
        }
    }
    host
}

/// The title's 16-bit depth with stencil is hosted as D24_UNORM_S8_UINT.
const D16_S8: u32 = 118;

/// A title bias step is 256 host steps when 16-bit depth is hosted as 24-bit depth.
fn d16_bias(bias: i32) -> i32 {
    bias.saturating_mul(256)
}

fn d16_bias_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VELO_D16_BIAS")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "off")
        )
    })
}

impl GraphicsState {
    /// Either the rasterizer or the depth format may appear first in the stream.
    fn scale_bias(&mut self) {
        self.rasterizer.DepthBias = if self.d16 && d16_bias_on() {
            d16_bias(self.title_bias)
        } else {
            self.title_bias
        };
    }

    /// Whether render target 0 enables blending (used by runtime DoF skip safety, #108).
    pub(crate) fn rt0_blend_enabled(&self) -> bool {
        self.blend.RenderTarget[0].BlendEnable.as_bool()
    }
    #[cfg(test)]
    pub(super) fn shed_test_state() -> Self {
        let mut graphics = Self {
            topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ..Default::default()
        };
        graphics.depth.DepthEnable = false.into();
        graphics.targets.NumRenderTargets = 1;
        graphics.targets.RTFormats[0] = DXGI_FORMAT_R32G32B32A32_FLOAT;
        graphics
    }

    /// Takes in one subobject of a stream: its type, then its data at +4
    /// (+8 for those holding pointers). Whether it took anything from it.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`.
    pub(crate) unsafe fn read(&mut self, category: u32, location: *const u8) -> bool {
        // SAFETY: the caller passes a whole subobject.
        unsafe {
            let payload = location.add(4);
            match category {
                8 => self.blend = payload.cast::<D3D12_BLEND_DESC>().read_unaligned(),
                9 => self.sample_mask = payload.cast::<u32>().read_unaligned(),
                10 => {
                    self.rasterizer = payload.cast::<D3D12_RASTERIZER_DESC>().read_unaligned();
                    self.title_bias = self.rasterizer.DepthBias;
                    self.scale_bias();
                }
                11 => {
                    self.depth = payload.cast::<D3D12_DEPTH_STENCIL_DESC>().read_unaligned();
                    self.depth_bounds = false;
                }
                21 => {
                    let unaligned = payload.cast::<D3D12_DEPTH_STENCIL_DESC1>().read_unaligned();
                    self.depth_bounds = unaligned.DepthBoundsTestEnable.as_bool();
                    self.depth = D3D12_DEPTH_STENCIL_DESC {
                        DepthEnable: unaligned.DepthEnable,
                        DepthWriteMask: unaligned.DepthWriteMask,
                        DepthFunc: unaligned.DepthFunc,
                        StencilEnable: unaligned.StencilEnable,
                        StencilReadMask: unaligned.StencilReadMask,
                        StencilWriteMask: unaligned.StencilWriteMask,
                        FrontFace: unaligned.FrontFace,
                        BackFace: unaligned.BackFace,
                    };
                }
                12 => {
                    let layout = location
                        .add(8)
                        .cast::<D3D12_INPUT_LAYOUT_DESC>()
                        .read_unaligned();
                    if layout.pInputElementDescs.is_null() {
                        return false;
                    }
                    let elements = slice::from_raw_parts(
                        layout.pInputElementDescs,
                        layout.NumElements as usize,
                    );
                    self.names = elements
                        .iter()
                        .map(|element| CStr::from_ptr(element.SemanticName.0.cast()).to_owned())
                        .collect();
                    self.inputs =
                        elements
                            .iter()
                            .zip(&self.names)
                            .map(|(element, name)| D3D12_INPUT_ELEMENT_DESC {
                                SemanticName: PCSTR(name.as_ptr().cast()),
                                Format: DXGI_FORMAT(
                                    resource::pc_format(element.Format.0 as u32) as i32
                                ),
                                ..*element
                            })
                            .collect();
                }
                13 => {
                    self.strip_cut =
                        D3D12_INDEX_BUFFER_STRIP_CUT_VALUE(payload.cast::<i32>().read_unaligned())
                }
                14 => {
                    self.topology =
                        D3D12_PRIMITIVE_TOPOLOGY_TYPE(payload.cast::<i32>().read_unaligned())
                }
                15 => {
                    self.targets = payload.cast::<D3D12_RT_FORMAT_ARRAY>().read_unaligned();
                    for item in &mut self.targets.RTFormats {
                        item.0 = resource::target_format(resource::pc_format(item.0 as u32)) as i32;
                    }
                }
                16 => {
                    let unaligned = payload.cast::<u32>().read_unaligned();
                    self.depth_format = DXGI_FORMAT(resource::pc_format(unaligned) as i32);
                    self.d16 = unaligned == D16_S8;
                    self.scale_bias();
                }
                17 => self.samples = payload.cast::<DXGI_SAMPLE_DESC>().read_unaligned(),
                _ => return false,
            }
        }
        true
    }

    /// Collapses depth-biased shadow PSOs in verified depth formats to a single
    /// shared dynamic-depth-bias host PSO; zero-bias pipelines keep their existing cache entry.
    fn host_raster(&self, dynamic_bias: bool) -> (D3D12_RASTERIZER_DESC, Option<[f32; 3]>) {
        let this_rasterizer = self.rasterizer;
        let bias = [
            this_rasterizer.DepthBias as f32,
            this_rasterizer.DepthBiasClamp,
            this_rasterizer.SlopeScaledDepthBias,
        ];
        if dynamic_bias
            && matches!(
                self.depth_format,
                DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
            )
            && this_rasterizer.DepthBias.unsigned_abs() <= 1 << 24
            && bias.iter().all(|bia| bia.is_finite())
            && bias != [0.0; 3]
        {
            (
                D3D12_RASTERIZER_DESC {
                    DepthBias: 0,
                    DepthBiasClamp: 0.0,
                    SlopeScaledDepthBias: 0.0,
                    ..this_rasterizer
                },
                Some(bias),
            )
        } else {
            (this_rasterizer, None)
        }
    }

    /// Everything the state holds, as text: part of a pipeline's name in
    /// its blob on disk and of the key a title pipeline has across runs.
    pub(crate) fn describe(&self) -> String {
        self.describe_raster(self.rasterizer)
    }

    fn describe_raster(&self, raster: D3D12_RASTERIZER_DESC) -> String {
        let inputs: Vec<String> = self
            .inputs
            .iter()
            .zip(&self.names)
            .map(|(input, name)| {
                format!(
                    "{name:?} {} {} {} {} {} {}",
                    input.SemanticIndex,
                    input.Format.0,
                    input.InputSlot,
                    input.AlignedByteOffset,
                    input.InputSlotClass.0,
                    input.InstanceDataStepRate
                )
            })
            .collect();
        let bounds = if self.depth_bounds {
            " depth-bounds"
        } else {
            ""
        };
        format!(
            "{:?} {} {:?} {:?}{bounds} {inputs:?} {} {} {:?} {} {:?}",
            self.blend,
            self.sample_mask,
            raster,
            self.depth,
            self.strip_cut.0,
            self.topology.0,
            self.targets,
            self.depth_format.0,
            self.samples
        )
    }

    fn depth1(&self) -> D3D12_DEPTH_STENCIL_DESC1 {
        let this_depth = &self.depth;
        D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: this_depth.DepthEnable,
            DepthWriteMask: this_depth.DepthWriteMask,
            DepthFunc: this_depth.DepthFunc,
            StencilEnable: this_depth.StencilEnable,
            StencilReadMask: this_depth.StencilReadMask,
            StencilWriteMask: this_depth.StencilWriteMask,
            FrontFace: this_depth.FrontFace,
            BackFace: this_depth.BackFace,
            DepthBoundsTestEnable: self.depth_bounds.into(),
        }
    }

    /// The vertex buffer slots the input layout reads.
    fn slots(&self) -> u32 {
        self.inputs
            .iter()
            .fold(0, |m, e| m | 1 << e.InputSlot.min(31))
    }

    /// The input elements with their byte offsets worked out.
    fn elements(&self) -> Vec<Input> {
        let mut following = [0u32; 32];
        self.inputs
            .iter()
            .map(|input| {
                let slot = input.InputSlot.min(31) as usize;
                let format = input.Format.0 as u32;
                let displacement = if input.AlignedByteOffset == D3D12_APPEND_ALIGNED_ELEMENT {
                    following[slot]
                } else {
                    input.AlignedByteOffset
                };
                let raw_bytes = resource::element(format).map_or(0, |(b, _)| b as u32);
                following[slot] = displacement.saturating_add(raw_bytes);
                Input {
                    slot: slot as u32,
                    offset: displacement,
                    format,
                    per_instance: input.InputSlotClass
                        == D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                }
            })
            .collect()
    }
}

/// One input element: vertex buffer slot, byte offset, format.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Input {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
    pub(crate) format: u32,
    pub(crate) per_instance: bool,
}

/// The console's own primitive topology types.
const RECTANGLES: i32 = 19;

/// How a `RECTANGLES` (`TOPO(19)`) pipeline turns each 3-vertex console
/// rectangle into two triangles on the host.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RectMode {
    /// Not a rectangle pipeline, or falls back to CPU vertex-buffer expansion.
    None,
    /// Completed in a host geometry stage (`velo_shader::emit::rect_list_gs`):
    /// draws go out as 3 vertices per rectangle.
    GeometryShader,
    /// Completed directly in a pure-native `ms_6_6` mesh shader
    /// (`velo_shader::emit::RectTransform::MeshShader`): 32-thread 1-wave
    /// group (`10` rects/group) with NaN-tile pre-raster compaction.
    MeshShader,
    /// Completed directly in a pure-native `vs_6_6` vertex shader
    /// (`velo_shader::emit::RectTransform::ExpandTriangles`): `3 -> 6` vertex
    /// expansion into native `TRIANGLELIST`.
    ExpandTriangles,
}

/// Configured zero-GS `TOPO(19)` policy (`VELO_ZERO_GS_RECT=vs|ms|off`, default `vs`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ZeroGsRectPolicy {
    Off,
    MeshShader,
    ExpandTriangles,
}

pub(crate) fn parse_zero_gs_rect_policy(contents: Option<&str>) -> ZeroGsRectPolicy {
    match contents
        .map(|this_text| this_text.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("0" | "off" | "false" | "no" | "gs") => ZeroGsRectPolicy::Off,
        Some("ms" | "mesh") => ZeroGsRectPolicy::MeshShader,
        _ => ZeroGsRectPolicy::ExpandTriangles,
    }
}

pub(crate) fn zero_gs_rect_policy() -> ZeroGsRectPolicy {
    static POLICY: OnceLock<ZeroGsRectPolicy> = OnceLock::new();
    *POLICY.get_or_init(|| parse_zero_gs_rect_policy(env::var("VELO_ZERO_GS_RECT").ok().as_deref()))
}

fn create_rect_mesh_signature(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    rect_draw_param: u32,
) -> Option<ID3D12CommandSignature> {
    let arguments = [
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                Constant: D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
                    RootParameterIndex: rect_draw_param,
                    DestOffsetIn32BitValues: 0,
                    Num32BitValuesToSet: RECT_DRAW_DWORDS,
                },
            },
        },
        D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,
            ..Default::default()
        },
    ];
    let descriptor = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: RECT_MESH_RECORD_BYTES,
        NumArgumentDescs: arguments.len() as u32,
        pArgumentDescs: arguments.as_ptr(),
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: `args` outlives the call and `root` matches `rect_draw_param`.
    match unsafe { device.CreateCommandSignature(&descriptor, root, &mut signature) } {
        Ok(()) => signature,
        Err(e) => {
            tracing::warn!(error = %e, rect_draw_param, "rect_list_ms command signature: refused");
            None
        }
    }
}
const QUADS: i32 = 32;

/// One stage of a host pipeline and where its bindings go.
pub(crate) struct Stage {
    pub(crate) shader: Arc<Shader>,
    /// The root parameter of its user data, and its size in dwords.
    pub(crate) user_data: Option<(u32, u32)>,
    /// Pre-filtered `(user_data_index, root_slot, dword)` for `RootType::Constants`
    /// entries, used by `draw::State`'s constant-only fast-bind path.
    pub(crate) const_user_data: Vec<(u32, u8, u32)>,
    /// Root parameters of its root views: (title root parameter, ours).
    pub(crate) root_cbvs: Vec<(u8, u32)>,
    /// `W11-FLAT-TABLE-ULDC` `space3` flat-table Root CBVs: `(title_table_slot, host_root_param)`.
    pub(crate) flat_tables: Vec<(u8, u32)>,
    /// `W11-PROMO-CBV-ULDC` `space2` promoted constant-buffer Root CBVs: `(PromoCbv, host_root_param)`.
    pub(crate) promo_cbvs: Vec<(PromoCbv, u32)>,
    /// Promoted `space4` static SRV/UAV descriptor-table views + root parameter index.
    pub(crate) static_views: Vec<StaticView>,
    pub(crate) static_views_param: Option<u32>,
    pub(crate) promo_window: bool,
    pub(crate) canon_unused_cbvs: Vec<u32>,
    pub(crate) root_srvs: Vec<(u8, u32)>,
    /// Root UAVs: one-view tables.
    pub(crate) root_uavs: Vec<(u8, u32)>,
    /// The program walks structures by the sites table
    /// (`velo_shader::emit::sites::listed`) and binds no host structure
    /// view: what `crate::rt::walks_bound` is told of at each bind.
    pub(crate) walks_listed: bool,
    /// Its replacement picks structures from the view heap
    /// (`crate::shader_replace::heap_structures`): each bind keeps what the
    /// heap's structure slots show (`crate::rt::heap_structures`).
    pub(crate) heap_structures: bool,
    /// The stage runs its program's quad mask variant (`Shader::quad_translated`).
    pub(crate) quad: bool,
    /// Root parameter of the layer's constants (`b13 space50`, `crate::tonemap`) when bound.
    pub(crate) layer_constants: Option<u32>,
    pub(crate) nvapi_extn_param: Option<u32>,
    /// The stage fell back to the unreplaced translation after D3D12 refused
    /// a pipeline using a shader replacement (`Shader::unreplaced_translated`).
    pub(crate) fallback: bool,
    /// Optional specialized fallback translation (e.g. 64-DW root-sig ULDC fallback).
    pub(crate) specialized: Option<Arc<Translated>>,
    /// What a bind reads of the stage's program ([`Plan`]).
    pub(crate) plan: Plan,
}

/// Remaining non-`Constants`, non-`Table`, non-`Other` `RootType` variants,
/// kept compact so [`UserDataStep`] stays within 12 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum UnlistedRootType {
    Descriptor,
    ImmediateSampler,
    ResourceHeap,
    SamplerHeap,
}

impl UnlistedRootType {
    pub(crate) const fn into_root_type(self) -> velo_shader::RootType {
        match self {
            Self::Descriptor => velo_shader::RootType::Descriptor,
            Self::ImmediateSampler => velo_shader::RootType::ImmediateSampler,
            Self::ResourceHeap => velo_shader::RootType::ResourceHeap,
            Self::SamplerHeap => velo_shader::RootType::SamplerHeap,
        }
    }
}

/// One pre-compiled step of `HostShader::user_data`, stored flat on [`Plan`]
/// so `draw::State::bind_stages` never matches `RootType` or resolves `Stage::translated()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UserDataStep {
    /// `RootType::Constants`: dword `dword` of root constant parameter `slot`.
    Constant { index: u32, slot: u8, dword: u32 },
    /// `RootType::Table`: listed table offset from `made`, else heap byte offset of `slot`.
    Table { index: u32, slot: u8 },
    /// `RootType::Other(USER_VIEW_BIAS)`: shadow-buffer byte bias of root view `slot`.
    ViewBias { index: u32, slot: u8 },
    /// `RootType::Other(USER_PROMO_DELTAS)`: packed promoted-CBV deltas.
    PromoDeltas { index: u32 },
    /// `RootType::Other(USER_PROMO_DELTAS_WIDE)`: wide promoted-CBV delta word `dword`.
    PromoDeltasWide { index: u32, dword: u32 },
    /// `RootType::Other(USER_QUAD_MASK)`: active quad sample mask.
    QuadMask { index: u32 },
    /// `RootType::Other(USER_MEMORY_BASE)`: host base index of title-memory directory.
    MemoryBase { index: u32 },
    /// `RootType::Other(USER_VIEW_ADDRESS)`: low 32 bits of view title address.
    ViewAddressLo { index: u32, slot: u8, dword: u32 },
    /// `RootType::Other(USER_VIEW_ADDRESS + 1)`: high 32 bits of view title address.
    ViewAddressHi { index: u32, slot: u8, dword: u32 },
    /// Constant `0` (`USER_GROUP_BASE`, `USER_ZERO`, `USER_RTAS..USER_RTAS+RTAS_VIEWS`).
    Zero { index: u32 },
    /// Any other `RootType::Other(kind)` (delegates to `host_word` warning + `0`).
    UnknownHost { index: u32, kind: u32, slot: u8 },
    /// Any remaining `RootType` (`Descriptor`, `ImmediateSampler`, `ResourceHeap`, `SamplerHeap`).
    UnlistedRoot {
        index: u32,
        slot: u8,
        root: UnlistedRootType,
    },
}

const _: () = assert!(mem::size_of::<UserDataStep>() <= 12);

impl UserDataStep {
    pub(crate) fn from_user_data(user_data: &UserData) -> Self {
        use velo_shader::RootType;
        use velo_shader::emit::{
            USER_GROUP_BASE, USER_MEMORY_BASE, USER_PROMO_DELTAS, USER_PROMO_DELTAS_WIDE,
            USER_QUAD_MASK, USER_VIEW_ADDRESS, USER_VIEW_BIAS, USER_ZERO, sites,
        };
        let index = user_data.index;
        match user_data.root {
            RootType::Constants => Self::Constant {
                index,
                slot: user_data.slot,
                dword: user_data.dword,
            },
            RootType::Table => Self::Table {
                index,
                slot: user_data.slot,
            },
            RootType::Descriptor => Self::UnlistedRoot {
                index,
                slot: user_data.slot,
                root: UnlistedRootType::Descriptor,
            },
            RootType::ImmediateSampler => Self::UnlistedRoot {
                index,
                slot: user_data.slot,
                root: UnlistedRootType::ImmediateSampler,
            },
            RootType::ResourceHeap => Self::UnlistedRoot {
                index,
                slot: user_data.slot,
                root: UnlistedRootType::ResourceHeap,
            },
            RootType::SamplerHeap => Self::UnlistedRoot {
                index,
                slot: user_data.slot,
                root: UnlistedRootType::SamplerHeap,
            },
            RootType::Other(category) => match category {
                USER_VIEW_BIAS => Self::ViewBias {
                    index,
                    slot: user_data.slot,
                },
                USER_PROMO_DELTAS => Self::PromoDeltas { index },
                USER_PROMO_DELTAS_WIDE => Self::PromoDeltasWide {
                    index,
                    dword: user_data.dword,
                },
                USER_QUAD_MASK => Self::QuadMask { index },
                USER_MEMORY_BASE => Self::MemoryBase { index },
                USER_VIEW_ADDRESS => Self::ViewAddressLo {
                    index,
                    slot: user_data.slot,
                    dword: user_data.dword,
                },
                this_kind if this_kind == USER_VIEW_ADDRESS + 1 => Self::ViewAddressHi {
                    index,
                    slot: user_data.slot,
                    dword: user_data.dword,
                },
                USER_GROUP_BASE | USER_ZERO => Self::Zero { index },
                this_kind
                    if this_kind.wrapping_sub(sites::USER_RTAS) < u32::from(sites::RTAS_VIEWS) =>
                {
                    Self::Zero { index }
                }
                another => Self::UnknownHost {
                    index,
                    kind: another,
                    slot: user_data.slot,
                },
            },
        }
    }
}

/// What a bind of a stage reads of its program alone, laid out once when
/// the host pipeline is made (`crate::draw`'s `bind` and `table_lists`).
pub(crate) struct Plan {
    /// It reads its view tables through lists (`t<SLOT_TABLES>` and/or `space3`/`space2`).
    pub(crate) lists: bool,
    /// It binds `t<SLOT_TABLES>` (`SLOT_TABLES` SRV table); false when all table reads use `space3`.
    pub(crate) needs_t252: bool,
    /// Promoted `space3` flat-table Root CBVs: `(title_table_slot, min_entries)`.
    pub(crate) flat_tables: Vec<(u8, u32)>,
    /// Promoted `space2` constant-buffer Root CBVs (`W11-PROMO-CBV-ULDC`).
    pub(crate) promo_cbvs: Vec<PromoCbv>,
    /// It reads title memory by address (`t<SLOT_MEMORY>`); it traces a
    /// host structure (a structure view's root SRV).
    pub(crate) memory: bool,
    pub(crate) structures: bool,
    /// Hoisted from `Translated` / `HostShader` so bind avoids `Stage::translated()`.
    pub(crate) stores: bool,
    pub(crate) stores_by_address: bool,
    pub(crate) replaced: bool,
    pub(crate) packed_shifts: bool,
    pub(crate) has_half_views: bool,
    pub(crate) store_provenance: StoreProvenance,
    /// Pre-compiled `HostShader::user_data` steps in exact source order.
    pub(crate) user_data_steps: Vec<UserDataStep>,
    /// The root SRV slots whose raw view's early bytes the shader adds
    /// (`USER_VIEW_BIAS`), one bit per slot.
    pub(crate) biased: [u64; 4],
    /// The user-data entry that holds structure view k's title address:
    /// (root parameter, dword).
    pub(crate) structure_user: [Option<(u8, u32)>; RTAS_VIEWS as usize],
    /// The used-resource entries in shader order, with their indices in `tables`.
    pub(crate) table_used: Vec<(UsedResource, usize)>,
    /// The tables whose user-data dword the stage reads or whose entries it
    /// names, by root parameter in order.
    pub(crate) tables: Vec<TablePlan>,
}

/// One table of a [`Plan`].
#[derive(Default)]
/// Keep the slot and slot-view tests together at the front.
#[repr(C)]
pub(crate) struct TablePlan {
    pub(crate) slot: u8,
    /// Every entry supplies its slot. Otherwise consult `slot_bits`.
    pub(crate) every_slot: bool,
    /// Entries whose dword supplies the view's slot alone (bit k of the bitset).
    pub(crate) slot_bits: Vec<u64>,
    /// Its used-resource entries.
    pub(crate) used: Vec<UsedResource>,
    /// The kind the stage names entry k as (its first used-resource entry
    /// there), for k up to the highest entry it names.
    pub(crate) named: Vec<Option<ResourceType>>,
    /// The entries it names, a bit each (entry k: bit k % 64 of word
    /// k / 64): what a bind tests a list's owed entries against.
    pub(crate) named_bits: Vec<u64>,
    /// The views it picks by a root constant (`root_indexed_views`).
    pub(crate) indexed: Vec<RootIndexedView>,
    /// The entries the shader moves halves through (`half_views`), in order,
    /// each once; and their dwords as the shader gives them.
    pub(crate) halves: Vec<u32>,
    pub(crate) half_dwords: Vec<u32>,
    /// Half views and unnamed descriptors that receive fixed stores, sorted and unique.
    pub(crate) halves_with_provenance: Vec<u32>,
    pub(crate) writes_any_unknown_buf: bool,
    /// An inline mask for entries 0..64, all ones if buffer writes are unknown.
    pub(crate) written_uav_buf_low_bits: u64,
    /// Fixed buffer stores in entries 64..4096, one bit per entry.
    pub(crate) written_uav_buf_bits: Vec<u64>,
    pub(crate) written_uav_buf_overflow: Vec<u32>,
    /// The constant views in the table the shader reads (`constant_reads`):
    /// dword of the view, end of its reads at fixed offsets, reads at
    /// computed ones. Diagnostics builds.
    #[cfg(feature = "diagnostics")]
    pub(crate) constant_reads: Vec<(u32, u32, u32)>,
}

impl TablePlan {
    pub(crate) fn with_store_provenance(mut self, stores: &StoreProvenance) -> Self {
        use velo_shader::emit::StoreKind;

        const BITSET_ENTRIES: u32 = 4096;
        self.halves_with_provenance.clone_from(&self.halves);
        self.writes_any_unknown_buf = stores.writes_any_unknown_buffer();
        self.written_uav_buf_low_bits = if self.writes_any_unknown_buf {
            u64::MAX
        } else {
            0
        };
        for &(slot, dword, category) in &stores.written_table_uavs {
            if slot != self.slot {
                continue;
            }
            let record = dword / 8;
            if !self.named.get(record as usize).is_some_and(Option::is_some) {
                self.halves_with_provenance.push(record);
            }
            if self.writes_any_unknown_buf || category != StoreKind::Buffer || dword % 8 != 0 {
                continue;
            }
            if record < 64 {
                self.written_uav_buf_low_bits |= 1 << record;
            } else if record < BITSET_ENTRIES {
                let data_word = (record / 64 - 1) as usize;
                if self.written_uav_buf_bits.len() <= data_word {
                    self.written_uav_buf_bits.resize(data_word + 1, 0);
                }
                self.written_uav_buf_bits[data_word] |= 1 << (record % 64);
            } else {
                self.written_uav_buf_overflow.push(record);
            }
        }
        self.halves_with_provenance.sort_unstable();
        self.halves_with_provenance.dedup();
        self.written_uav_buf_overflow.sort_unstable();
        self.written_uav_buf_overflow.dedup();
        self
    }
}

impl Plan {
    pub(crate) fn of(translated: &Translated) -> Plan {
        use velo_shader::RootType;
        use velo_shader::emit::{SLOT_MEMORY, SLOT_TABLES, USER_VIEW_BIAS, sites};
        let host = &translated.host;
        let mut biased = [0u64; 4];
        for item in host
            .user_data
            .iter()
            .filter(|this_user_data| this_user_data.root == RootType::Other(USER_VIEW_BIAS))
        {
            biased[usize::from(item.slot / 64)] |= 1 << (item.slot % 64);
        }
        let mut structure_user = [None; sites::RTAS_VIEWS as usize];
        for (this_index, user) in structure_user.iter_mut().enumerate() {
            *user = host
                .user_data
                .iter()
                .find(|this_user_data| {
                    this_user_data.root == RootType::Other(sites::USER_RTAS + this_index as u32)
                })
                .map(|this_user_data| (this_user_data.slot, this_user_data.dword));
        }
        let table_used: Vec<_> = translated
            .used
            .iter()
            .filter(|this_used| this_used.root == RootType::Table)
            .copied()
            .collect();
        let mut slots: Vec<u8> = host
            .user_data
            .iter()
            .filter(|this_user_data| this_user_data.root == RootType::Table)
            .map(|this_user_data| this_user_data.slot)
            .chain(
                table_used
                    .iter()
                    .map(|this_table_used| this_table_used.slot),
            )
            .chain(host.flat_tables.iter().map(|&(slot, _)| slot))
            .chain(host.promo_cbvs.iter().map(|promo_cbv| promo_cbv.table_slot))
            .chain(
                host.static_views
                    .iter()
                    .map(|static_view| static_view.table_slot),
            )
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let tables: Vec<_> =
            slots
                .into_iter()
                .map(|slot| {
                    let consumed: Vec<_> = table_used
                        .iter()
                        .filter(|this_table_used| this_table_used.slot == slot)
                        .copied()
                        .collect();
                    let mut named = Vec::new();
                    for item in &consumed {
                        let k = (item.table_offset_dwords / 8) as usize;
                        if named.len() <= k {
                            named.resize(k + 1, None);
                        }
                        named[k].get_or_insert(item.kind);
                    }
                    for cbv in host
                        .promo_cbvs
                        .iter()
                        .filter(|promo_cbv| promo_cbv.table_slot == slot)
                    {
                        let k = usize::from(cbv.entry_idx);
                        if named.len() <= k {
                            named.resize(k + 1, None);
                        }
                        named[k].get_or_insert(ResourceType::Cbv);
                    }
                    for static_view in host
                        .static_views
                        .iter()
                        .filter(|static_view| static_view.table_slot == slot)
                    {
                        let k = usize::from(static_view.entry_idx);
                        if named.len() <= k {
                            named.resize(k + 1, None);
                        }
                        named[k].get_or_insert(if static_view.uav {
                            ResourceType::Uav
                        } else {
                            ResourceType::Srv
                        });
                    }
                    let mut named_bits = vec![0u64; named.len().div_ceil(64)];
                    for (this_index, _) in named
                        .iter()
                        .enumerate()
                        .filter(|(_, category)| category.is_some())
                    {
                        named_bits[this_index / 64] |= 1 << (this_index % 64);
                    }
                    let half_dwords: Vec<u32> = host
                        .half_views
                        .iter()
                        .filter(|half_view| half_view.0 == slot)
                        .map(|half_view| half_view.1)
                        .collect();
                    let mut halves: Vec<u32> = half_dwords
                        .iter()
                        .map(|half_dword| half_dword / 8)
                        .collect();
                    halves.sort_unstable();
                    halves.dedup();
                    TablePlan {
                        slot,
                        used: consumed,
                        named,
                        named_bits,
                        indexed: host
                            .root_indexed_views
                            .iter()
                            .filter(|root_indexed_view| root_indexed_view.table_slot == slot)
                            .copied()
                            .collect(),
                        halves,
                        half_dwords,
                        slot_bits: {
                            let mut bit_pattern = Vec::new();
                            for slot_view in host.slot_views.iter().filter(|slot_view| {
                                slot_view.0 == slot && slot_view.1 != EVERY_ENTRY
                            }) {
                                let location = slot_view.1 as usize / 64;
                                if bit_pattern.len() <= location {
                                    bit_pattern.resize(location + 1, 0u64);
                                }
                                bit_pattern[location] |= 1 << (slot_view.1 % 64);
                            }
                            bit_pattern
                        },
                        every_slot: host.slot_views.contains(&(slot, EVERY_ENTRY)),
                        #[cfg(feature = "diagnostics")]
                        constant_reads: host
                            .constant_reads
                            .iter()
                            .filter(|constant_read| constant_read.0 == slot)
                            .map(|&(_, dword, finish, computed)| (dword, finish, computed))
                            .collect(),
                        ..TablePlan::default()
                    }
                    .with_store_provenance(&host.store_provenance)
                })
                .collect();
        let table_used = table_used
            .into_iter()
            .map(|consumed| {
                let index = tables
                    .binary_search_by_key(&consumed.slot, |table| table.slot)
                    .expect("the plan contains all slots named by used resources");
                (consumed, index)
            })
            .collect();
        let needs_t252 = host.root_srvs.contains(&SLOT_TABLES);
        let user_data_steps = host
            .user_data
            .iter()
            .map(UserDataStep::from_user_data)
            .collect();
        Plan {
            lists: needs_t252
                || !host.flat_tables.is_empty()
                || !host.promo_cbvs.is_empty()
                || !host.static_views.is_empty(),
            needs_t252,
            flat_tables: host.flat_tables.clone(),
            promo_cbvs: host.promo_cbvs.clone(),
            memory: host.root_srvs.contains(&SLOT_MEMORY),
            structures: host
                .root_srvs
                .iter()
                .any(|&root_srv| sites::is_rtas_slot(root_srv)),
            stores: translated.stores,
            stores_by_address: translated.stores_by_address,
            replaced: translated.replaced,
            packed_shifts: translated.packed_shifts,
            has_half_views: !host.half_views.is_empty(),
            store_provenance: host.store_provenance.clone(),
            user_data_steps,
            biased,
            structure_user,
            table_used,
            tables,
        }
    }

    /// Whether the shader adds the early bytes of root SRV `slot`'s raw view.
    pub(crate) fn biased(&self, slot: u8) -> bool {
        self.biased[usize::from(slot / 64)] & 1 << (slot % 64) != 0
    }
}

fn uses_heap_structures(digest: &str, replaced: bool, root_srvs: &[u8]) -> bool {
    if replaced {
        return shader_replace::heap_structures(digest);
    }
    root_srvs
        .iter()
        .copied()
        .any(velo_shader::emit::sites::is_rtas_slot)
        && u64::from_str_radix(digest, 16).is_ok_and(velo_shader::emit::sites::heap_views)
}

impl Stage {
    pub(crate) fn translated(&self) -> &Translated {
        if let Some(this_specialized) = &self.specialized {
            return this_specialized;
        }
        if self.quad {
            self.shader.quad_translated()
        } else if self.fallback {
            self.shader.unreplaced_translated()
        } else {
            self.shader.translated()
        }
        .expect("host pipelines are made from translated shaders")
    }
}

// A weak index lets existing warm-and-release policies reclaim driver objects.
type ShadowSlot = Mutex<Option<ID3D12PipelineState>>;
static SHADOWS: LazyLock<Mutex<HashMap<String, Weak<ShadowSlot>>>> =
    LazyLock::new(Default::default);

fn shadow_pipeline(
    name: &str,
    dynamic: bool,
    create: impl FnOnce() -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<(ID3D12PipelineState, Option<Arc<ShadowSlot>>)> {
    // Idle driver calls must not hold the shared slot across creation.
    // A different title PSO with this exact host state can be requested
    // while the idle driver call is already under way.
    if !dynamic || blobs::is_cached_only() {
        return create().map(|pipeline_state| (pipeline_state, None));
    }
    let slot = {
        let mut shadows = SHADOWS.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(slot) = shadows.get(name).and_then(Weak::upgrade) {
            slot
        } else {
            if shadows.len() == shadows.capacity() {
                shadows.retain(|_, slot| slot.strong_count() != 0);
            }
            let slot = Arc::new(Mutex::new(None));
            shadows.insert(name.to_owned(), Arc::downgrade(&slot));
            slot
        }
    };
    // Only builds for this exact shader code and normalized render state wait on each other.
    let mut record = slot.lock().unwrap_or_else(|error| error.into_inner());
    let pipeline_state = match record.as_ref() {
        Some(pipeline_state) => pipeline_state.clone(),
        None => {
            let pipeline_state = create()?;
            *record = Some(pipeline_state.clone());
            pipeline_state
        }
    };
    drop(record);
    Ok((pipeline_state, Some(slot)))
}

pub(crate) struct HostPipeline {
    pub(crate) depth_bias: Option<[f32; 3]>,
    _shared_shadow: Option<Arc<ShadowSlot>>,
    /// A compute pipeline (else graphics).
    pub(crate) compute: bool,
    /// A mesh pipeline (graphics without vertex input).
    pub(crate) mesh: bool,
    pub(crate) pso: ID3D12PipelineState,
    pub(crate) root: ID3D12RootSignature,
    /// Vertex, then pixel stage, or the compute stage.
    pub(crate) stages: Vec<Stage>,
    pub(crate) uber: Option<Twin>,
    pub(crate) sibling: Option<Sibling>,
    pub(crate) gfx_canon: bool,
    pub(crate) t4_shader_facts: OnceLock<(bool, bool)>,
    /// The vertex buffer slots it reads (bit per slot).
    pub(crate) slots: u32,
    pub(crate) inputs: Vec<Input>,
    /// How this pipeline completes console `RECTANGLES` (`TOPO(19)`):
    /// pure-native `MeshShader`, pure-native `ExpandTriangles`,
    /// `GeometryShader` (`rect_list_gs`), or CPU fallback (`None`).
    pub(crate) rects: RectMode,
    /// Root parameter index for `rect_list_ms` draw-argument constants
    /// (`b0, space 51`: `[total_rects, start_vertex, start_instance]`).
    pub(crate) rect_draw_param: Option<u32>,
    /// 24-byte `[CONSTANT(3 DW), DISPATCH_MESH]` command signature bound to
    /// `self.root` for indirect `RectMode::MeshShader` draws.
    pub(crate) rect_mesh_sig: Option<ID3D12CommandSignature>,
    /// Its shaders, for reports of slow submissions.
    pub(crate) name: Arc<str>,
    /// Its depth, stencil, cull and blend state in short, for the frame
    /// listing (empty for compute).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(crate) state: String,
    /// The title's sample count and sample mask for it (1 and all enabled for
    /// compute): what the quad sample mask is compared with
    /// (`crate::draw::State::quad_class`).
    pub(crate) samples: u32,
    pub(crate) sample_mask: u32,
    /// Cached compute `USER_GROUP_BASE` `(root_param, dword_index)` for indirect
    /// dispatch, and `Some` when this compute shader requires indirect split clamping
    /// (`!indirect::bounded`). Avoids `Shader::translated()` + linear scan on every
    /// `ExecuteIndirect`.
    pub(crate) group_base: Option<(u32, u32)>,
    pub(crate) indirect_split: Option<(u32, u32)>,
    /// True when consecutive binds with only `Root::Constants` changes can
    /// safely skip descriptor table / root view resolution.
    pub(crate) fast_bind_const_only: bool,
    /// A quad mask variant (`super::quad_pipeline`) of a title pipeline with
    /// no pixel stage, which it was given (`super::quad_mask_stage`).
    pub(crate) quad_stage: bool,
    /// True for exposure histogram sums (`214cae4f6e1ef745`), which the title
    /// dispatches right after clearing the histograms without a barrier.
    pub(crate) exposure_wait: bool,
    /// Root parameter indices whose RS 1.1 data volatility is static-while-set
    /// (or data-static), derived from the final root signature layout.
    pub(crate) static_data_params: u64,
    /// Root parameter indices bound to ray-tracing acceleration structure SRVs.
    pub(crate) rtas_params: u64,
    /// Cached CB override target for PostFX composite and local-exposure bilateral grid
    /// shaders when Vignette (Dark Edges) is off (`None` for all other pipelines).
    pub(crate) vignette_cb: Option<VignetteCbTarget>,
    /// What the card's time spent in it goes under (`crate::cardzones::pipeline`): made at its
    /// first mark and kept for the run.
    pub(crate) card_name: OnceLock<&'static str>,
}

#[derive(Default)]
struct ParamMasks {
    data: u64,
    rtas: u64,
}

impl ParamMasks {
    fn mark(&mut self, parameter: u32, rtas: bool) {
        let Some(bit) = 1u64.checked_shl(parameter) else {
            return;
        };
        self.data |= bit;
        if rtas {
            self.rtas |= bit;
        }
    }

    fn mark_rtas(&mut self, parameter: u32) {
        let Some(bit) = 1u64.checked_shl(parameter) else {
            return;
        };
        self.rtas |= bit;
    }

    fn root_descriptor(
        &mut self,
        parameter: u32,
        category: D3D12_ROOT_PARAMETER_TYPE,
        flag_bits: D3D12_ROOT_DESCRIPTOR_FLAGS,
    ) {
        let static_data = match category {
            D3D12_ROOT_PARAMETER_TYPE_CBV | D3D12_ROOT_PARAMETER_TYPE_SRV => {
                flag_bits & D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
                    == D3D12_ROOT_DESCRIPTOR_FLAG_NONE
            }
            D3D12_ROOT_PARAMETER_TYPE_UAV => {
                let explicit = D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC
                    | D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE;
                flag_bits & explicit != D3D12_ROOT_DESCRIPTOR_FLAG_NONE
            }
            _ => false,
        };
        if static_data {
            self.mark(parameter, false);
        }
    }

    fn table(
        &mut self,
        parameter: u32,
        category: D3D12_DESCRIPTOR_RANGE_TYPE,
        flag_bits: D3D12_DESCRIPTOR_RANGE_FLAGS,
    ) {
        let static_data = match category {
            D3D12_DESCRIPTOR_RANGE_TYPE_SRV | D3D12_DESCRIPTOR_RANGE_TYPE_CBV => {
                flag_bits & D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
                    == D3D12_DESCRIPTOR_RANGE_FLAG_NONE
            }
            D3D12_DESCRIPTOR_RANGE_TYPE_UAV => {
                let explicit = D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC
                    | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE;
                flag_bits & explicit != D3D12_DESCRIPTOR_RANGE_FLAG_NONE
            }
            _ => false,
        };
        if static_data {
            self.mark(parameter, false);
        }
    }
}

fn mark_stage_rtas(masks: &mut ParamMasks, stages: &[Stage]) {
    for stage in stages {
        for &(slot, parameter) in &stage.root_srvs {
            if velo_shader::emit::sites::is_rtas_slot(slot) {
                masks.mark_rtas(parameter);
            }
        }
    }
}

fn derive_canonical_param_masks(stages: &[Stage]) -> (u64, u64) {
    let mut masks = ParamMasks::default();
    for stage in stages {
        for &(_, parameter) in &stage.flat_tables {
            masks.mark(parameter, false);
        }
        if let Some(parameter) = stage.layer_constants {
            masks.mark(parameter, false);
        }
    }
    mark_stage_rtas(&mut masks, stages);
    (masks.data, masks.rtas)
}

fn derive_static_param_masks(stages: &[Stage], parameters: &[D3D12_ROOT_PARAMETER1]) -> (u64, u64) {
    let mut masks = ParamMasks::default();
    for (index, parameter) in parameters.iter().enumerate() {
        let param = index as u32;
        match parameter.ParameterType {
            D3D12_ROOT_PARAMETER_TYPE_CBV
            | D3D12_ROOT_PARAMETER_TYPE_SRV
            | D3D12_ROOT_PARAMETER_TYPE_UAV => {
                // SAFETY: union arm matches ParameterType.
                let flag_bits = unsafe { parameter.Anonymous.Descriptor.Flags };
                masks.root_descriptor(param, parameter.ParameterType, flag_bits);
            }
            D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => {
                // SAFETY: union arm matches ParameterType and descriptor range slice is live.
                let dt = unsafe { parameter.Anonymous.DescriptorTable };
                if !dt.pDescriptorRanges.is_null() && dt.NumDescriptorRanges > 0 {
                    let slice = unsafe {
                        slice::from_raw_parts(dt.pDescriptorRanges, dt.NumDescriptorRanges as usize)
                    };
                    for item in slice {
                        masks.table(param, item.RangeType, item.Flags);
                    }
                }
            }
            _ => {}
        }
    }
    mark_stage_rtas(&mut masks, stages);
    (masks.data, masks.rtas)
}

/// Thread-safe negative fallback cache for mesh pipelines whose shader
/// replacement failed `CreatePipelineState` while the unreplaced translation
/// succeeded. Keyed by `(mesh_hash, pixel_hash, quad, dynamic)` so repeated graphics
/// state variants for the same failing shader pair skip the doomed replacement
/// compile directly instead of retrying ~2.5x per pair or mid-window.
type MeshFallbackKey = (String, Option<String>, bool, bool);

static REFUSED_MESH_REPLACEMENTS: LazyLock<RwLock<HashSet<MeshFallbackKey>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

static REFUSED_MESH_COUNT: AtomicUsize = AtomicUsize::new(0);

static REFUSED_MESH_CACHE_HITS: AtomicU64 = AtomicU64::new(0);

fn mesh_fallback_key(
    mesh: Option<&Arc<Shader>>,
    pixel: Option<&Arc<Shader>>,
    quad: bool,
    dynamic: bool,
) -> Option<MeshFallbackKey> {
    let millis = mesh?;
    Some((
        millis.hash.clone(),
        pixel.map(|ps| ps.hash.clone()),
        quad,
        dynamic,
    ))
}

fn is_transient_pso_error(hresult: i32) -> bool {
    const E_OUTOFMEMORY: i32 = 0x8007_000Eu32 as i32;
    const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005u32 as i32;
    const DXGI_ERROR_DEVICE_HUNG: i32 = 0x887A_0006u32 as i32;
    const DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007u32 as i32;
    matches!(
        hresult,
        E_OUTOFMEMORY
            | DXGI_ERROR_DEVICE_REMOVED
            | DXGI_ERROR_DEVICE_HUNG
            | DXGI_ERROR_DEVICE_RESET
    )
}

fn is_mesh_replacement_refused(lookup_key: &MeshFallbackKey) -> bool {
    if REFUSED_MESH_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    let lock_guard = REFUSED_MESH_REPLACEMENTS
        .read()
        .unwrap_or_else(|error| error.into_inner());
    lock_guard.contains(lookup_key)
}

fn record_mesh_replacement_refused(lookup_key: MeshFallbackKey) -> bool {
    let mut lock_guard = REFUSED_MESH_REPLACEMENTS
        .write()
        .unwrap_or_else(|error| error.into_inner());
    let inserted = lock_guard.insert(lookup_key);
    if inserted {
        REFUSED_MESH_COUNT.store(lock_guard.len(), Ordering::Release);
    }
    inserted
}

/// Logs a pipeline that gets no host pipeline, once per reason.
fn refuse(reason: &'static str, shaders: &[Arc<Shader>]) -> Option<HostPipeline> {
    static SEEN: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    let mut visited = SEEN.lock().unwrap_or_else(|error| error.into_inner());
    if !visited.contains(&reason) {
        visited.push(reason);
        tracing::warn!(?shaders, "host pipeline: none for this pipeline, {reason}");
    }
    None
}

pub(crate) const MAX_ROOT_SIGNATURE_DWORDS: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RootDataStatic {
    Off,
    AllReadOnly,
}

pub(crate) fn descriptor_range_flags(
    uav: bool,
    slot: u8,
    chosen_mode: RootDataStatic,
) -> D3D12_DESCRIPTOR_RANGE_FLAGS {
    if !uav && chosen_mode != RootDataStatic::Off && slot == velo_shader::emit::SLOT_TABLES {
        D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
            | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
    } else {
        D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
    }
}

pub(crate) fn root_descriptor_flags(
    category: D3D12_ROOT_PARAMETER_TYPE,
    slot: u8,
    chosen_mode: RootDataStatic,
) -> D3D12_ROOT_DESCRIPTOR_FLAGS {
    if chosen_mode == RootDataStatic::Off || category == D3D12_ROOT_PARAMETER_TYPE_UAV {
        return D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE;
    }
    if category == D3D12_ROOT_PARAMETER_TYPE_CBV {
        return D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE;
    }
    if category == D3D12_ROOT_PARAMETER_TYPE_SRV {
        if slot == velo_shader::emit::SLOT_MEMORY || velo_shader::emit::sites::is_rtas_slot(slot) {
            return D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE;
        }
        if slot == SLOT_SHIFTS || slot == SLOT_STRIDES {
            return D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE;
        }
        if chosen_mode == RootDataStatic::AllReadOnly {
            return D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE;
        }
    }
    D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
}

fn hdr_layer_constants(digest: &str) -> bool {
    shader_replace::layer_constants(digest)
        || u64::from_str_radix(digest, 16).is_ok_and(hdr_join::needs_layer_constants)
}

fn hdr_layer_cbv(visibility: D3D12_SHADER_VISIBILITY) -> D3D12_ROOT_PARAMETER1 {
    D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: LAYER_CONSTANTS_REGISTER,
                RegisterSpace: LAYER_CONSTANTS_SPACE,
                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
            },
        },
        ShaderVisibility: visibility,
    }
}

pub(crate) fn root_signature_dwords(parameters: &[D3D12_ROOT_PARAMETER1]) -> u32 {
    parameters
        .iter()
        .map(|parameter| match parameter.ParameterType {
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => unsafe {
                parameter.Anonymous.Constants.Num32BitValues
            },
            D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => 1,
            D3D12_ROOT_PARAMETER_TYPE_CBV
            | D3D12_ROOT_PARAMETER_TYPE_SRV
            | D3D12_ROOT_PARAMETER_TYPE_UAV => 2,
            _ => 0,
        })
        .sum()
}

fn w42_ps_uldc_preserve() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    perf_flags::env_bool_default_off(
        &ON,
        "VELO_W42_PS_ULDC_PRESERVE",
        "preserve pixel flat tables on >64 DWORD graphics roots",
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RootBudgetRetry {
    DropPromo,
    DropNonPixelFlat,
    DropAllFlat,
}

impl RootBudgetRetry {
    fn next(
        parameters: &[D3D12_ROOT_PARAMETER1],
        dwords: u32,
        previous: Option<Self>,
        preserve_pixel_flat: bool,
    ) -> Option<Self> {
        if dwords <= MAX_ROOT_SIGNATURE_DWORDS || previous == Some(Self::DropAllFlat) {
            return None;
        }
        let mut any_promo = false;
        let mut pixel_flat = false;
        let mut non_pixel_flat = false;
        for parameter in parameters {
            if parameter.ParameterType == D3D12_ROOT_PARAMETER_TYPE_CBV {
                // SAFETY: A root CBV uses the Descriptor member.
                let space = unsafe { parameter.Anonymous.Descriptor.RegisterSpace };
                if space == PROMO_CBV_SPACE {
                    any_promo = true;
                } else if space == FLAT_TABLE_SPACE {
                    if parameter.ShaderVisibility == D3D12_SHADER_VISIBILITY_PIXEL {
                        pixel_flat = true;
                    } else {
                        non_pixel_flat = true;
                    }
                }
            }
        }
        if previous.is_none() && any_promo {
            Some(Self::DropPromo)
        } else if preserve_pixel_flat
            && pixel_flat
            && non_pixel_flat
            && previous != Some(Self::DropNonPixelFlat)
        {
            Some(Self::DropNonPixelFlat)
        } else if pixel_flat || non_pixel_flat {
            Some(Self::DropAllFlat)
        } else {
            None
        }
    }

    fn retranslate(self, visibility: D3D12_SHADER_VISIBILITY, flat: bool, promo: bool) -> bool {
        match self {
            Self::DropPromo => promo,
            Self::DropNonPixelFlat => visibility != D3D12_SHADER_VISIBILITY_PIXEL && flat,
            Self::DropAllFlat => flat || promo,
        }
    }
}

pub(crate) fn hash_root_blob(raw_bytes: &[u8]) -> [u64; 2] {
    let hash_result = blake3::hash(raw_bytes);
    let bytes = hash_result.as_bytes();
    [
        u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
        u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
    ]
}

impl HostPipeline {
    #[inline]
    pub(crate) fn bound_pso(&self, token: crate::rrraw::state::Token) -> &ID3D12PipelineState {
        match &self.sibling {
            None => &self.pso,
            Some(Sibling::Raw(raw_value)) => raw_value.bound(token).unwrap_or(&self.pso),
            Some(Sibling::Strip(_)) => self.bound_pso_for(
                rr_rt_blend(),
                dlss::rr_denoising(),
                rrhit::full_res_reflections(),
            ),
        }
    }

    #[inline]
    fn bound_pso_for(
        &self,
        blend: velo_shader::emit::RrRtBlend,
        rr_denoising: bool,
        full_resource: bool,
    ) -> &ID3D12PipelineState {
        match &self.sibling {
            Some(Sibling::Strip(sibling))
                if sibling.strip.engaged(blend, rr_denoising, full_resource) =>
            {
                &sibling.pso
            }
            _ => &self.pso,
        }
    }

    pub(crate) fn prepare_raw_frame(&self) {
        let (Some(Sibling::Raw(raw_value)), Some(stage)) = (&self.sibling, self.stages.first())
        else {
            return;
        };
        if raw_value.deferred && !blobs::is_cached_only() {
            raw_value.make(stage, &self.root, state::boot_keep());
        }
        if raw_value.program == crate::rrraw::state::CULL
            && let Some(keep) = state::keep_asked()
        {
            raw_value.make(stage, &self.root, keep);
        }
    }

    pub(crate) fn raw_executed(
        &self,
        host_list: &HostList,
        program: u64,
        token: crate::rrraw::state::Token,
        boot: Option<BootFrame>,
        pso: usize,
    ) {
        let sibling = matches!(&self.sibling, Some(Sibling::Raw(raw))
            if raw.bound(token).is_some_and(|sibling| sibling.as_raw() as usize == pso));
        if let Some(frame) = boot {
            use crate::rrraw::state::{BootNote, boot_note};
            boot_note(host_list, frame, BootNote::Dispatch { program, sibling });
            return;
        }
        match raw_dispatch(token, sibling) {
            RawDispatch::Sibling => state::note_bound(program, token),
            RawDispatch::Absent => raw_sibling_absent(),
            RawDispatch::Stock => {}
        }
    }

    pub(crate) fn raw_program(&self) -> Option<u64> {
        self.raw_programs().next()
    }

    pub(crate) fn raw_programs(&self) -> impl Iterator<Item = u64> + Clone + '_ {
        self.stages
            .iter()
            .filter_map(|stage| u64::from_str_radix(&stage.shader.hash, 16).ok())
    }

    /// A host pipeline for vertex and pixel shaders with the graphics
    /// state `g`, or for one compute shader. With `quad`, the quad mask
    /// variant of the graphics one (`super::quad_pipeline`).
    pub(crate) fn new(
        shaders: &[Arc<Shader>],
        graphics_state: Option<&GraphicsState>,
        quad: bool,
    ) -> Option<HostPipeline> {
        Self::make_with_zero_gs(shaders, graphics_state, quad, true)
    }

    pub(crate) fn make_with_zero_gs(
        shaders: &[Arc<Shader>],
        graphics_state: Option<&GraphicsState>,
        quad: bool,
        allow_zero_gs: bool,
    ) -> Option<HostPipeline> {
        let policy = if allow_zero_gs {
            Some(zero_gs_rect_policy())
        } else {
            None
        };
        let dynamic = graphics_state
            .is_some_and(|this_graphics_state| this_graphics_state.host_raster(true).1.is_some())
            && host()?.dynamic_depth_bias;
        let created = Self::build(shaders, graphics_state, quad, dynamic, false, true, policy);
        if dynamic && created.is_none() && !blobs::passed_over() && !blobs::is_cached_only() {
            return Self::build(shaders, graphics_state, quad, false, false, true, policy);
        }
        created
    }

    fn build(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
        dynamic: bool,
        fallback: bool,
        try_graphics_canon: bool,
        rect_policy: Option<ZeroGsRectPolicy>,
    ) -> Option<HostPipeline> {
        let _zone = velo_tracy::zone!("host pipeline", "{shaders:?}");
        // For the report when the host device is removed: what this thread
        // has on disk from here on.
        blobs::label(format!("{shaders:?}"));
        let find = |stage| {
            shaders
                .iter()
                .find(|this_shader| this_shader.stage == stage)
        };
        let compute = match shaders {
            [cs] if cs.stage == "compute" => Some(cs),
            _ => None,
        };
        if compute.is_none()
            && shaders
                .iter()
                .any(|s| !matches!(s.stage, "vertex" | "pixel" | "mesh"))
        {
            return refuse(
                "only vertex, mesh, pixel and compute stages are translated",
                shaders,
            );
        }
        let mesh = find("mesh");
        let pixel = find("pixel");
        let mesh_key = if !fallback && mesh.is_some() {
            if REFUSED_MESH_COUNT.load(Ordering::Acquire) > 0 {
                mesh_fallback_key(mesh, pixel, quad, dynamic)
            } else {
                None
            }
        } else {
            None
        };
        let fallback = if !fallback
            && let Some(ref lookup_key) = mesh_key
            && is_mesh_replacement_refused(lookup_key)
        {
            let hits = REFUSED_MESH_CACHE_HITS.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::debug!(
                ?shaders,
                cache_hits = hits,
                "host mesh pipeline: skipping known-refused shader replacement via negative fallback cache"
            );
            true
        } else {
            fallback
        };
        if quad && compute.is_some() {
            return refuse("a quad mask variant of a compute pipeline", shaders);
        }
        // The variant's pixel stage where the pipeline has none.
        let quad_stage = match (quad, find("pixel"), mesh.or(find("vertex"))) {
            (true, None, Some(first)) => Some(quad_mask_stage(first)?),
            _ => None,
        };
        // Each stage, and whether it runs its program's quad mask variant.
        let mut stages = if let Some(cs) = compute {
            vec![(cs, D3D12_SHADER_VISIBILITY_ALL, false)]
        } else {
            let first = match (mesh, find("vertex")) {
                (Some(millis), _) => (millis, D3D12_SHADER_VISIBILITY_MESH, false),
                (None, Some(vs)) => (vs, D3D12_SHADER_VISIBILITY_VERTEX, false),
                (None, None) => return refuse("no vertex or mesh shader", shaders),
            };
            let mut stages = vec![first];
            stages.extend(find("pixel").map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL, quad)));
            stages.extend(
                quad_stage
                    .as_ref()
                    .map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL, false)),
            );
            stages
        };
        if mesh.is_some() && !host()?.mesh_shaders() {
            return refuse(
                "the host GPU has no mesh shaders (or no shader model 6.6)",
                shaders,
            );
        }
        fn translation(this_shader: &Shader, quad: bool, fallback: bool) -> Option<&Translated> {
            if blobs::is_cached_only() {
                return if quad {
                    this_shader.quad.get()?.as_deref()
                } else if fallback {
                    this_shader.unreplaced.get()?.as_deref()
                } else {
                    this_shader.translated.get()?.as_deref()
                };
            }
            if quad {
                this_shader.quad_translated()
            } else if fallback {
                this_shader.unreplaced_translated()
            } else {
                this_shader.translated()
            }
        }
        let mut can_fallback = false;
        for &(item, _, quad) in &stages {
            let translation_result = translation(item, quad, fallback)?;
            if !fallback && !quad && translation_result.replaced {
                can_fallback = true;
            }
        }
        // Pre-PSO inter-stage 16-bit/32-bit signature linkage check: avoids a
        // wasted CreatePipelineState E_INVALIDARG if a replacement ever disagrees
        // with a translated partner stage (e.g. if W6-MESH-F16-INTRINSIC-SRAM=0).
        if !fallback && can_fallback && compute.is_none() && stages.len() >= 2 {
            for pair in stages.windows(2) {
                let prod = translation(pair[0].0, pair[0].2, false)?;
                let cons = translation(pair[1].0, pair[1].2, false)?;
                let matched = prod
                    .dxil_bytes(pair[0].0)
                    .zip(cons.dxil_bytes(pair[1].0))
                    .is_some_and(|(prod, cons)| {
                        shader_replace::stages_link_compatible(&prod, &cons)
                    });
                if !matched {
                    tracing::warn!(
                        ?shaders,
                        "host pipeline: stage signature width mismatch with shader replacement, using translation"
                    );
                    return Self::build(
                        shaders,
                        g,
                        quad,
                        dynamic,
                        true,
                        try_graphics_canon,
                        rect_policy,
                    );
                }
            }
        }
        if compute.is_none() && g.is_none() {
            return refuse("graphics state not kept (plain description)", shaders);
        }
        let host = host()?;
        // System root SRVs bound to the same GPU VA in every stage (the heap's
        // shifts/strides tables and the title-memory directory): when both
        // stages of a graphics pipeline declare one, share a single root
        // parameter (`SHADER_VISIBILITY_ALL`, bounded by the `DENY_*` flags) to
        // shrink the root signature and skip duplicate root-view binds.
        let is_shared_sys_srv = |slot: u8| {
            slot == SLOT_SHIFTS || slot == SLOT_STRIDES || slot == velo_shader::emit::SLOT_MEMORY
        };
        let mut shared_sys_srvs: Vec<(u8, u32)> = Vec::new();

        let bank0 = cs_canon::cs_bank0();
        let cs_canon_on =
            bank0.s23() || bank0.single_root() || cs_canon::cs_canon_root_env_enabled();
        let cs_single_root = bank0.single_root();
        let mut specialized_stages: Vec<Option<Arc<Translated>>> = vec![None; stages.len()];
        let mut rect_target: Option<RectTransform> = None;
        if compute.is_none()
            && mesh.is_none()
            && g.is_some_and(|g| g.topology.0 == RECTANGLES)
            && let Some(policy) = rect_policy
            && policy != ZeroGsRectPolicy::Off
        {
            let (vs_shader, _, _) = stages[0];
            let vs_live = translation(vs_shader, false, fallback);
            let vs_dxil = vs_live
                .filter(|this_vs_live| !this_vs_live.replaced)
                .and_then(|this_vs_live| this_vs_live.dxil_bytes(vs_shader));
            let ps_dxil = stages.get(1).and_then(|&(ps, _, value)| {
                translation(ps, value, fallback).and_then(|this_value| this_value.dxil_bytes(ps))
            });
            if let Some(vs_dxil) = vs_dxil {
                let ps_slice = ps_dxil.as_deref();
                let try_millis = policy == ZeroGsRectPolicy::MeshShader
                    && host.mesh_shaders()
                    && host.wave_lane_count_min() >= 32;
                if try_millis
                    && emit::vs_dxil_zero_gs_eligible(&vs_dxil, ps_slice, RectTransform::MeshShader)
                    && let Some(millis_t) =
                        vs_shader.translated_rect(ps_slice, RectTransform::MeshShader)
                {
                    specialized_stages[0] = Some(millis_t);
                    stages[0].1 = D3D12_SHADER_VISIBILITY_MESH;
                    rect_target = Some(RectTransform::MeshShader);
                } else if emit::vs_dxil_zero_gs_eligible(
                    &vs_dxil,
                    ps_slice,
                    RectTransform::ExpandTriangles,
                ) && let Some(vs_t) =
                    vs_shader.translated_rect(ps_slice, RectTransform::ExpandTriangles)
                {
                    specialized_stages[0] = Some(vs_t);
                    rect_target = Some(RectTransform::ExpandTriangles);
                }
            }
        }
        let next_rect_fallback = match rect_target {
            Some(RectTransform::MeshShader) => Some(ZeroGsRectPolicy::ExpandTriangles),
            Some(RectTransform::ExpandTriangles) => None,
            None => None,
        };
        fn resolve_stage<'a>(
            stages: &'a [(&'a Arc<Shader>, D3D12_SHADER_VISIBILITY, bool)],
            specification: &'a [Option<Arc<Translated>>],
            number: usize,
            fallback: bool,
        ) -> Option<&'a Translated> {
            if let Some(s) = specification.get(number).and_then(|value| value.as_deref()) {
                return Some(s);
            }
            stages
                .get(number)
                .and_then(|&(value, _, this_value)| translation(value, this_value, fallback))
        }

        let uses_nvapi = |shader: &Shader, translated: &Translated| -> Option<bool> {
            if compute.is_none() || !velo_shader::emit::sites::nvapi_op98() {
                return Some(false);
            }
            Some(emit::uses_nvapi_op98(&translated.dxil_bytes(shader)?))
        };
        let mut bound = Vec::with_capacity(stages.len());
        let mut places = Vec::new();
        let mut rect_draw_parameter: Option<u32> = None;
        let mut canon_made: Option<(ID3D12RootSignature, Arc<[u8]>)> = None;
        let aniso16 = samplers::aniso16_enabled();
        let mut graphics_canon = false;
        let has_layer_constants = stages.iter().any(|(s, _, _)| hdr_layer_constants(&s.hash));
        let header_mode = stages.iter().find_map(|(shader, _, _)| {
            u64::from_str_radix(&shader.hash, 16)
                .ok()
                .and_then(hdr_join::cache_tag)
        });
        if try_graphics_canon
            && !has_layer_constants
            && compute.is_none()
            && !quad
            && g.is_some_and(|g| g.topology.0 != RECTANGLES)
            && gfx_canon::unified_root()
        {
            let mut hosts = Vec::with_capacity(stages.len());
            for (this_index, &(_, visibility, _)) in stages.iter().enumerate() {
                let translated = resolve_stage(&stages, &specialized_stages, this_index, fallback)?;
                hosts.push((&translated.host, visibility, translated.replaced));
            }
            if let Ok(mapped) = gfx_canon::try_map(&hosts, true) {
                let (parameters, _ranges) = gfx_canon::desc(mapped.kind, RootDataStatic::Off);
                let flag_bits = root_flags(
                    false,
                    mapped.kind.mesh(),
                    true,
                    !mapped.kind.mesh(),
                    host.mesh_shaders(),
                );
                let samplers = gfx_canon::shared_samplers(aniso16);
                if let Ok(root) = root_signature(&host.device, &parameters, &samplers, flag_bits) {
                    places =
                        samplers::places(&host.device, &cs_canon::title_static_samplers(aniso16));
                    for (this_index, mapped) in mapped.stages.into_iter().enumerate() {
                        let (shader, _, quad) = stages[this_index];
                        let translated =
                            resolve_stage(&stages, &specialized_stages, this_index, fallback)?;
                        let this_host = &translated.host;
                        bound.push(Stage {
                            shader: shader.clone(),
                            user_data: mapped.user_data,
                            const_user_data: this_host
                                .user_data
                                .iter()
                                .filter(|this_user_data| {
                                    this_user_data.root == velo_shader::native::RootType::Constants
                                })
                                .map(|this_user_data| {
                                    (
                                        this_user_data.index,
                                        this_user_data.slot,
                                        this_user_data.dword,
                                    )
                                })
                                .collect(),
                            root_cbvs: Vec::new(),
                            flat_tables: mapped.flat_tables,
                            promo_cbvs: mapped.promo_cbvs,
                            static_views: mapped.static_views,
                            static_views_param: mapped.static_views_param,
                            promo_window: this_host.user_data.iter().any(|this_user_data| {
                                this_user_data.root
                                    == velo_shader::native::RootType::Other(
                                        velo_shader::emit::USER_PROMO_DELTAS_WIDE,
                                    )
                            }),
                            canon_unused_cbvs: mapped.unused_cbv_params,
                            root_srvs: mapped.root_srvs,
                            root_uavs: Vec::new(),
                            walks_listed: u64::from_str_radix(&shader.hash, 16)
                                .is_ok_and(velo_shader::emit::sites::listed),
                            heap_structures: uses_heap_structures(
                                &shader.hash,
                                translated.replaced,
                                &this_host.root_srvs,
                            ),
                            quad,
                            layer_constants: None,
                            nvapi_extn_param: None,
                            fallback,
                            specialized: specialized_stages[this_index].clone(),
                            plan: Plan::of(translated),
                        });
                    }
                    canon_made = Some(root);
                    graphics_canon = true;
                }
            }
        }

        if !has_layer_constants && cs_canon_on && compute.is_some() && stages.len() == 1 {
            let (shader, _, quad) = stages[0];
            let translated = resolve_stage(&stages, &specialized_stages, 0, fallback)?;
            let this_host = &translated.host;
            let native = uses_nvapi(shader, translated)?;
            let global =
                cs_single_root && cs_canon::global_title_eligible(this_host, translated.replaced);
            let (promoted_samplers, mapped) = if global {
                (
                    cs_canon::title_static_samplers(aniso16),
                    cs_canon::map_compute_stage_global(this_host, native),
                )
            } else {
                let (registers, promoted) = cs_canon::declared_static_samplers(this_host, aniso16);
                let mapped = cs_canon::map_compute_stage_with_samplers(
                    this_host, &registers, &promoted, native,
                );
                (promoted, mapped)
            };
            let root_key = |lookup_key: CsCanonKey| {
                if global {
                    CsCanonRootKey::GlobalTitle {
                        kind: lookup_key.kind,
                        nvapi_extn: lookup_key.nvapi_extn,
                        root_data: RootDataStatic::Off,
                        aniso16,
                    }
                } else {
                    CsCanonRootKey::Keyed(lookup_key, RootDataStatic::Off)
                }
            };
            match mapped.map(|mapped| (root_key(mapped.key.clone()), mapped)) {
                Ok((key, mapped)) => match key.blob() {
                    Ok((raw_bytes, _hash)) => match key.root(&host.device, &raw_bytes) {
                        Ok(root) => {
                            places = samplers::places(&host.device, &promoted_samplers);
                            let promo_window = this_host.user_data.iter().any(|this_user_data| {
                                this_user_data.root
                                    == velo_shader::RootType::Other(
                                        velo_shader::emit::USER_PROMO_DELTAS_WIDE,
                                    )
                            });
                            bound.push(Stage {
                                shader: shader.clone(),
                                user_data: mapped.user_data,
                                const_user_data: this_host
                                    .user_data
                                    .iter()
                                    .filter(|this_user_data| {
                                        this_user_data.root
                                            == velo_shader::native::RootType::Constants
                                    })
                                    .map(|this_user_data| {
                                        (
                                            this_user_data.index,
                                            this_user_data.slot,
                                            this_user_data.dword,
                                        )
                                    })
                                    .collect(),
                                root_cbvs: Vec::new(),
                                flat_tables: mapped.flat_tables,
                                promo_cbvs: mapped.promo_cbvs,
                                static_views: mapped.static_views,
                                static_views_param: mapped.static_views_param,
                                promo_window,
                                canon_unused_cbvs: mapped.unused_cbv_params,
                                root_srvs: mapped.root_srvs,
                                root_uavs: mapped.root_uavs,
                                walks_listed: !this_host.root_srvs.iter().any(|&root_srv| {
                                    velo_shader::emit::sites::is_rtas_slot(root_srv)
                                }) && u64::from_str_radix(&shader.hash, 16)
                                    .is_ok_and(velo_shader::emit::sites::listed),
                                heap_structures: uses_heap_structures(
                                    &shader.hash,
                                    translated.replaced,
                                    &this_host.root_srvs,
                                ),
                                quad,
                                layer_constants: None,
                                nvapi_extn_param: mapped.nvapi_extn_param,
                                fallback,
                                specialized: specialized_stages[0].clone(),
                                plan: Plan::of(translated),
                            });
                            cs_canon::record_hit(key.kind());
                            canon_made = Some((root, Arc::<[u8]>::from(raw_bytes)));
                        }
                        Err(e) => {
                            cs_canon::record_fallback();
                            tracing::warn!(error = %e, ?shaders, ?key, "cs_canon root signature: create failed, falling back to bespoke");
                        }
                    },
                    Err(e) => {
                        cs_canon::record_fallback();
                        tracing::warn!(error = %e, ?shaders, ?key, "cs_canon root signature: serialize failed, falling back to bespoke");
                    }
                },
                Err(reason) => {
                    let _ = reason;
                    cs_canon::record_fallback();
                }
            }
        }

        let (root, root_blob, static_data_parameters, rtas_parameters) = if let Some((
            root,
            root_blob,
        )) = canon_made
        {
            let (static_data_parameters, rtas_parameters) = derive_canonical_param_masks(&bound);
            (root, root_blob, static_data_parameters, rtas_parameters)
        } else {
            // The root signature the translated shaders' bindings define.
            let mut parameters: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
            // The ranges table parameters point at, alive until the root
            // signature is made.
            let mut spans: Vec<Box<D3D12_DESCRIPTOR_RANGE1>> = Vec::new();
            let mut samplers = Vec::new();
            // Rebuild once per fallback: promo, non-pixel flat tables, then all flat tables.
            let mut previous_retry = None;
            loop {
                parameters.clear();
                spans.clear();
                samplers.clear();
                bound.clear();
                rect_draw_parameter = None;
                places.clear();
                shared_sys_srvs.clear();
                let both_use_sys_srv = |slot: u8| {
                    compute.is_none()
                        && stages.len() >= 2
                        && is_shared_sys_srv(slot)
                        && (0..stages.len()).all(|this_index| {
                            resolve_stage(&stages, &specialized_stages, this_index, fallback)
                                .is_some_and(|tr| tr.host.root_srvs.contains(&slot))
                        })
                };
                for (this_index, &(shader, visibility, quad)) in stages.iter().enumerate() {
                    let translated =
                        resolve_stage(&stages, &specialized_stages, this_index, fallback)?;
                    let this_host = &translated.host;
                    let promo_window = this_host.user_data.iter().any(|this_user_data| {
                        this_user_data.root
                            == velo_shader::RootType::Other(
                                velo_shader::emit::USER_PROMO_DELTAS_WIDE,
                            )
                    });
                    let mut stage = Stage {
                        shader: shader.clone(),
                        user_data: None,
                        const_user_data: this_host
                            .user_data
                            .iter()
                            .filter(|this_user_data| {
                                this_user_data.root == velo_shader::native::RootType::Constants
                            })
                            .map(|this_user_data| {
                                (
                                    this_user_data.index,
                                    this_user_data.slot,
                                    this_user_data.dword,
                                )
                            })
                            .collect(),
                        root_cbvs: Vec::new(),
                        flat_tables: Vec::new(),
                        promo_cbvs: Vec::new(),
                        static_views: Vec::new(),
                        static_views_param: None,
                        promo_window,
                        canon_unused_cbvs: Vec::new(),
                        root_srvs: Vec::new(),
                        root_uavs: Vec::new(),
                        walks_listed: !this_host
                            .root_srvs
                            .iter()
                            .any(|&root_srv| velo_shader::emit::sites::is_rtas_slot(root_srv))
                            && u64::from_str_radix(&shader.hash, 16)
                                .is_ok_and(velo_shader::emit::sites::listed),
                        heap_structures: uses_heap_structures(
                            &shader.hash,
                            translated.replaced,
                            &this_host.root_srvs,
                        ),
                        quad,
                        layer_constants: None,
                        nvapi_extn_param: None,
                        fallback,
                        specialized: specialized_stages[this_index].clone(),
                        plan: Plan::of(translated),
                    };
                    if uses_nvapi(shader, translated)? {
                        stage.nvapi_extn_param = Some(parameters.len() as u32);
                        cs_canon::push_nvapi_table(&mut parameters, &mut spans, visibility);
                    }
                    if hdr_layer_constants(&shader.hash) {
                        stage.layer_constants = Some(parameters.len() as u32);
                        parameters.push(hdr_layer_cbv(visibility));
                    }
                    if this_index == 0 && rect_target == Some(RectTransform::MeshShader) {
                        rect_draw_parameter = Some(parameters.len() as u32);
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
                    let dwords = this_host.user_data_dwords();
                    if dwords > 0 {
                        stage.user_data = Some((parameters.len() as u32, dwords));
                        parameters.push(D3D12_ROOT_PARAMETER1 {
                            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                                Constants: D3D12_ROOT_CONSTANTS {
                                    ShaderRegister: 0,
                                    RegisterSpace: USER_DATA_SPACE,
                                    Num32BitValues: dwords,
                                },
                            },
                            ShaderVisibility: visibility,
                        });
                    }
                    for (slots, category, output) in [
                        (
                            &this_host.root_cbvs,
                            D3D12_ROOT_PARAMETER_TYPE_CBV,
                            &mut stage.root_cbvs,
                        ),
                        (
                            &this_host.root_srvs,
                            D3D12_ROOT_PARAMETER_TYPE_SRV,
                            &mut stage.root_srvs,
                        ),
                        (
                            &this_host.root_uavs,
                            D3D12_ROOT_PARAMETER_TYPE_UAV,
                            &mut stage.root_uavs,
                        ),
                    ] {
                        for &slot in slots {
                            let uav = category == D3D12_ROOT_PARAMETER_TYPE_UAV;
                            let tabled = if uav {
                                !(slot == SLOT_FAULTS
                                    || slot == SLOT_RT_COUNTS
                                    || rt::is_positions_slot(slot))
                            } else {
                                category == D3D12_ROOT_PARAMETER_TYPE_SRV
                                    && slot == velo_shader::emit::SLOT_TABLES
                            };
                            if tabled {
                                let range_flags = if uav {
                                    D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
                                } else {
                                    D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
                                };
                                spans.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
                                    RangeType: if uav {
                                        D3D12_DESCRIPTOR_RANGE_TYPE_UAV
                                    } else {
                                        D3D12_DESCRIPTOR_RANGE_TYPE_SRV
                                    },
                                    NumDescriptors: 1,
                                    BaseShaderRegister: u32::from(slot),
                                    RegisterSpace: ROOT_CBV_SPACE,
                                    Flags: range_flags,
                                    OffsetInDescriptorsFromTableStart: 0,
                                }));
                                let span: *const D3D12_DESCRIPTOR_RANGE1 = &**spans.last()?;
                                output.push((slot, parameters.len() as u32));
                                parameters.push(D3D12_ROOT_PARAMETER1 {
                                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                                            NumDescriptorRanges: 1,
                                            pDescriptorRanges: span,
                                        },
                                    },
                                    ShaderVisibility: visibility,
                                });
                            } else if category == D3D12_ROOT_PARAMETER_TYPE_SRV
                                && both_use_sys_srv(slot)
                            {
                                let parameter =
                                    match shared_sys_srvs.iter().find(|&&(item, _)| item == slot) {
                                        Some(&(_, p)) => p,
                                        None => {
                                            let p = parameters.len() as u32;
                                            shared_sys_srvs.push((slot, p));
                                            parameters.push(D3D12_ROOT_PARAMETER1 {
                                            ParameterType: category,
                                            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                                                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                                    ShaderRegister: u32::from(slot),
                                                    RegisterSpace: ROOT_CBV_SPACE,
                                                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                                                },
                                            },
                                            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                                        });
                                            p
                                        }
                                    };
                                output.push((slot, parameter));
                            } else {
                                output.push((slot, parameters.len() as u32));
                                let descriptor_flags = if category == D3D12_ROOT_PARAMETER_TYPE_SRV
                                    && velo_shader::emit::sites::is_rtas_slot(slot)
                                {
                                    D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
                                } else {
                                    D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
                                };
                                parameters.push(D3D12_ROOT_PARAMETER1 {
                                    ParameterType: category,
                                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                                        Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                            ShaderRegister: u32::from(slot),
                                            RegisterSpace: ROOT_CBV_SPACE,
                                            Flags: descriptor_flags,
                                        },
                                    },
                                    ShaderVisibility: visibility,
                                });
                            }
                        }
                    }
                    for &(slot, _) in &this_host.flat_tables {
                        stage.flat_tables.push((slot, parameters.len() as u32));
                        parameters.push(D3D12_ROOT_PARAMETER1 {
                            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                    ShaderRegister: u32::from(slot),
                                    RegisterSpace: FLAT_TABLE_SPACE,
                                    Flags:
                                        D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
                                },
                            },
                            ShaderVisibility: visibility,
                        });
                    }
                    let stage_cap = emit::stage_max_promo(this_host.stage);
                    for &cbv in &this_host.promo_cbvs {
                        if usize::from(cbv.reg) >= stage_cap {
                            return refuse("promo CBV register exceeds stage cap", shaders);
                        }
                        stage.promo_cbvs.push((cbv, parameters.len() as u32));
                        parameters.push(D3D12_ROOT_PARAMETER1 {
                            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                    ShaderRegister: u32::from(cbv.reg),
                                    RegisterSpace: PROMO_CBV_SPACE,
                                    // Must stay DATA_VOLATILE (parity with cs_canon.rs): direct promo CBVs
                                    // can bind into shadow.buffer refreshed in place across unchanged VAs.
                                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                                },
                            },
                            ShaderVisibility: visibility,
                        });
                    }
                    if !this_host.static_views.is_empty() {
                        stage.static_views = this_host.static_views.clone();
                        stage.static_views_param = Some(parameters.len() as u32);
                        if visibility == D3D12_SHADER_VISIBILITY_PIXEL {
                            gfx_canon::push_ps_static_views_table(&mut parameters);
                        } else {
                            cs_canon::push_static_views_table(&mut parameters, visibility);
                        }
                    }
                    let (registers, declared_descriptor) =
                        cs_canon::declared_static_samplers(this_host, aniso16);
                    places.extend(samplers::places(&host.device, &declared_descriptor));
                    for (register, s) in registers.into_iter().zip(declared_descriptor) {
                        samplers.push(D3D12_STATIC_SAMPLER_DESC {
                            Filter: D3D12_FILTER(s.filter as i32),
                            AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
                            AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
                            AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
                            MipLODBias: s.mip_lod_bias,
                            MaxAnisotropy: s.max_anisotropy,
                            ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison as i32),
                            BorderColor: D3D12_STATIC_BORDER_COLOR(s.border as i32),
                            MinLOD: s.min_lod,
                            MaxLOD: s.max_lod,
                            ShaderRegister: register,
                            RegisterSpace: SAMPLER_SPACE,
                            ShaderVisibility: visibility,
                        });
                    }
                    bound.push(stage);
                }
                let preserve_ps_flat = w42_ps_uldc_preserve();
                let dwords = root_signature_dwords(&parameters);
                let Some(retry) =
                    RootBudgetRetry::next(&parameters, dwords, previous_retry, preserve_ps_flat)
                else {
                    break;
                };
                previous_retry = Some(retry);
                match retry {
                    RootBudgetRetry::DropPromo => {
                        PROMO_CBV_STATS[2].fetch_add(1, Ordering::Relaxed);
                        tracing::info!(
                            ?shaders,
                            dwords,
                            "promo-cbv ULDC: root signature > 64 DWORDs; retrying without promo CBVs"
                        );
                    }
                    RootBudgetRetry::DropNonPixelFlat => {
                        tracing::info!(
                            ?shaders,
                            dwords,
                            "flat-table ULDC: root signature > 64 DWORDs; retrying with pixel flat tables only"
                        );
                    }
                    RootBudgetRetry::DropAllFlat => {
                        tracing::info!(
                            ?shaders,
                            dwords,
                            "flat-table ULDC: root signature > 64 DWORDs; falling back to t252"
                        );
                    }
                }
                for (this_index, &(shader, visibility, q)) in stages.iter().enumerate() {
                    let resolved =
                        resolve_stage(&stages, &specialized_stages, this_index, fallback)?;
                    let this_host = &resolved.host;
                    if retry.retranslate(
                        visibility,
                        !this_host.flat_tables.is_empty(),
                        !this_host.promo_cbvs.is_empty(),
                    ) {
                        if this_index == 0 && rect_target.is_some() {
                            return Self::build(
                                shaders,
                                g,
                                quad,
                                dynamic,
                                fallback,
                                try_graphics_canon,
                                next_rect_fallback,
                            );
                        }
                        if resolved.replaced {
                            tracing::warn!(
                                hash = %shader.hash,
                                stage = shader.stage,
                                ?retry,
                                dwords,
                                "root budget retry (> 64 DWORDs): dropping shader replacement with retained flat_tables in favor of ULDC-free translation"
                            );
                        }
                        let translated = if retry == RootBudgetRetry::DropPromo {
                            if preserve_ps_flat {
                                shader
                                    .translated_without_uldc(q, false, true, true)
                                    .or_else(|| shader.translated_without_uldc(q, true, true, true))
                            } else {
                                shader.translated_without_uldc(q, false, true, false)
                            }
                        } else {
                            shader.translated_without_uldc(q, true, true, preserve_ps_flat)
                        };
                        let Some(translated) = translated else {
                            if can_fallback {
                                return Self::build(
                                    shaders,
                                    g,
                                    quad,
                                    dynamic,
                                    true,
                                    try_graphics_canon,
                                    rect_policy,
                                );
                            }
                            return None;
                        };
                        specialized_stages[this_index] = Some(translated);
                    }
                }
            }
            if has_layer_constants {
                let dwords = root_signature_dwords(&parameters);
                if dwords > MAX_ROOT_SIGNATURE_DWORDS {
                    if can_fallback {
                        return Self::build(
                            shaders,
                            g,
                            quad,
                            dynamic,
                            true,
                            try_graphics_canon,
                            rect_policy,
                        );
                    }
                    tracing::warn!(
                        ?shaders,
                        dwords,
                        "HDR root signature exceeds the DWORD limit"
                    );
                    return None;
                }
                tracing::debug!(?shaders, dwords, "HDR root signature with layer CBV");
            }
            if rect_target.is_some()
                && root_signature_dwords(&parameters) > MAX_ROOT_SIGNATURE_DWORDS
            {
                tracing::info!(
                    ?shaders,
                    ?rect_target,
                    "zero-GS rect root signature exceeds 64 DWORDs; falling back"
                );
                return Self::build(
                    shaders,
                    g,
                    quad,
                    dynamic,
                    fallback,
                    try_graphics_canon,
                    next_rect_fallback,
                );
            }
            let has_pixel = stages
                .iter()
                .any(|&(_, vis, _)| vis == D3D12_SHADER_VISIBILITY_PIXEL);
            let is_rect_millis = rect_target == Some(RectTransform::MeshShader);
            let has_mesh_stage = mesh.is_some() || is_rect_millis;
            let has_inputs = compute.is_none()
                && !has_mesh_stage
                && rect_target.is_none()
                && g.is_some_and(|g| !g.inputs.is_empty());
            let (static_data_parameters, rtas_parameters) =
                derive_static_param_masks(&bound, &parameters);
            let flag_bits = root_flags(
                compute.is_some(),
                has_mesh_stage,
                has_pixel,
                has_inputs,
                host.mesh_shaders(),
            );
            match root_signature(&host.device, &parameters, &samplers, flag_bits) {
                Ok((root, root_blob)) => (root, root_blob, static_data_parameters, rtas_parameters),
                Err(e) if rect_target.is_some() => {
                    tracing::warn!(error = %e, ?shaders, ?rect_target, "zero-GS rect root signature: refused, falling back");
                    return Self::build(
                        shaders,
                        g,
                        quad,
                        dynamic,
                        fallback,
                        try_graphics_canon,
                        next_rect_fallback,
                    );
                }
                Err(e) if can_fallback => {
                    tracing::warn!(error = %e, ?shaders, "host root signature: refused with a shader replacement, retrying with the translation");
                    return Self::build(
                        shaders,
                        g,
                        quad,
                        dynamic,
                        true,
                        try_graphics_canon,
                        rect_policy,
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host root signature: refused");
                    return None;
                }
            }
        };
        // Only names the cached blobs from here on.
        let root_blob: Cow<'_, [u8]> = if places.is_empty() {
            Cow::Borrowed(&root_blob)
        } else {
            let mut blob = Vec::with_capacity(root_blob.len() + places.len());
            blob.extend_from_slice(&root_blob);
            blob.extend(places);
            Cow::Owned(blob)
        };
        // Lease all present stages through descriptor hashing and the final
        // driver call. Only an absent optional stage gets a null descriptor.
        let mut bytecode = Vec::with_capacity(stages.len());
        for i in 0..stages.len() {
            let stage = resolve_stage(&stages, &specialized_stages, i, fallback)?;
            let Some(raw_bytes) = stage
                .dxil_bytes(stages[i].0)
                .filter(|raw_bytes| !raw_bytes.is_empty())
            else {
                tracing::warn!(
                    ?shaders,
                    stage = stages[i].0.stage,
                    "host pipeline: translated DXIL unavailable"
                );
                if can_fallback {
                    return Self::build(
                        shaders,
                        g,
                        quad,
                        dynamic,
                        true,
                        try_graphics_canon,
                        rect_policy,
                    );
                }
                return None;
            };
            bytecode.push(raw_bytes);
        }
        let code = |number: usize| {
            bytecode
                .get(number)
                .map_or(D3D12_SHADER_BYTECODE::default(), |raw_bytes| {
                    D3D12_SHADER_BYTECODE {
                        pShaderBytecode: raw_bytes.as_ptr().cast(),
                        BytecodeLength: raw_bytes.len(),
                    }
                })
        };
        if compute.is_some() {
            let native = bound[0].nvapi_extn_param.is_some();
            let salt = if native { "nvapi-u127-s99" } else { "" };
            let header_layer = has_layer_constants;
            let compute_name = |raw_bytes: &[u8]| {
                blobs::name_with_hdr_mode(
                    "compute",
                    &root_blob,
                    &[raw_bytes],
                    salt,
                    header_layer,
                    header_mode,
                )
            };
            let name = compute_name(code_bytes(&code(0)));
            // Before the host compiles it: a crash in the driver's compiler
            // leaves this line without the "made" line after it.
            tracing::trace!(?shaders, "host pipeline: creating");
            let created = compute_pipeline(&host.device, &root, code(0), &name, native);
            let pipeline_state = match created {
                Ok(pipeline_state) => pipeline_state,
                Err(_) if blobs::passed_over() => return None,
                Err(e) if can_fallback => {
                    tracing::warn!(error = %e, ?shaders, "host pipeline: refused with a shader replacement, retrying with the translation");
                    host.log_messages();
                    return Self::build(
                        shaders,
                        g,
                        quad,
                        dynamic,
                        true,
                        try_graphics_canon,
                        rect_policy,
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host pipeline: refused");
                    host.log_messages();
                    return None;
                }
            };
            tracing::trace!(?shaders, "host pipeline: made");
            crate::host::name(&pipeline_state, || format!("{shaders:?}"));
            let group_base = bound.first().and_then(|stage| {
                let (parameter, _) = stage.user_data?;
                let base = velo_shader::native::RootType::Other(velo_shader::emit::USER_GROUP_BASE);
                let data_word = stage
                    .translated()
                    .host
                    .user_data
                    .iter()
                    .find(|this_user_data| this_user_data.root == base)?;
                Some((parameter, data_word.index))
            });
            let indirect_split = group_base.filter(|_| {
                bound
                    .first()
                    .and_then(|stage| indirect::bounded(stage.shader.hash.as_str()))
                    .is_none()
            });
            let vignette_cb = bound
                .last()
                .and_then(|value| tonemap::vignette_cb_target(&value.shader.hash));
            let fast_bind_const_only = vignette_cb.is_none()
                && bound.iter().all(|this_bound| {
                    !this_bound.plan.memory
                        && !this_bound.plan.structures
                        && !this_bound.heap_structures
                        && this_bound.layer_constants.is_none()
                        && this_bound.nvapi_extn_param.is_none()
                        && !this_bound.walks_listed
                        && this_bound.flat_tables.is_empty()
                        && this_bound.promo_cbvs.is_empty()
                        && this_bound.static_views.is_empty()
                        && this_bound.canon_unused_cbvs.is_empty()
                        && this_bound
                            .plan
                            .tables
                            .iter()
                            .all(|table| table.indexed.is_empty())
                });
            let uber = bound
                .first()
                .and_then(|stage| dual::load_compute(stage, &bytecode[0], &host.device, &root));
            let raw_program = bound.first().and_then(|stage| stage.shader.rr_raw_wanted());
            let sibling = match (bound.first(), raw_program) {
                (Some(stage), Some(program)) => {
                    let blob = root_blob.to_vec();
                    let name = move |raw_bytes: &[u8]| {
                        blobs::name_with_hdr_mode(
                            "compute",
                            &blob,
                            &[raw_bytes],
                            salt,
                            header_layer,
                            header_mode,
                        )
                    };
                    Some(Sibling::Raw(RawSibling::new(
                        program,
                        stage,
                        &host.device,
                        &root,
                        Box::new(name),
                    )))
                }
                (Some(stage), None) => {
                    rr_strip_sibling(stage, &host.device, &root, compute_name).map(Sibling::Strip)
                }
                (None, _) => None,
            };
            return Some(HostPipeline {
                uber,
                sibling,
                gfx_canon: false,
                t4_shader_facts: Default::default(),
                depth_bias: None,
                _shared_shadow: None,
                compute: true,
                mesh: false,
                pso: pipeline_state,
                root,
                stages: bound,
                name: Arc::from(format!("{shaders:?}")),
                slots: 0,
                inputs: Vec::new(),
                rects: RectMode::None,
                rect_draw_param: None,
                rect_mesh_sig: None,
                state: String::new(),
                samples: 1,
                sample_mask: u32::MAX,
                group_base,
                indirect_split,
                fast_bind_const_only: fast_bind_const_only && rtas_parameters == 0,
                quad_stage: false,
                exposure_wait: shaders
                    .iter()
                    .any(|this_shader| this_shader.hash == "214cae4f6e1ef745"),
                static_data_params: static_data_parameters,
                rtas_params: rtas_parameters,
                vignette_cb,
                card_name: OnceLock::new(),
            });
        }
        let Some(g) = g else {
            return refuse("graphics state not kept (plain description)", shaders);
        };
        let depth_bounds = if g.depth_bounds {
            if host.depth_bounds() {
                true
            } else {
                static SEEN: AtomicU64 = AtomicU64::new(0);
                if SEEN.fetch_add(1, Ordering::Relaxed) < 4 {
                    tracing::warn!(
                        "depth bounds test: a pipeline enables it and the host GPU does not support it, its draws pass \
                         at every depth"
                    );
                }
                false
            }
        } else {
            false
        };
        // The variant's sample mask: all enabled, the quad mask in its place.
        let sample_mask = if quad { u32::MAX } else { g.sample_mask };
        let (raster, depth_bias) = g.host_raster(dynamic);
        let mut current_state = g.describe_raster(raster);
        if quad {
            current_state.push_str(" quad mask");
        }
        let flag_bits = if depth_bias.is_some() {
            current_state.push_str(" dynamic depth bias");
            D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS
        } else {
            D3D12_PIPELINE_STATE_FLAG_NONE
        };
        let header_layer = has_layer_constants;
        if rect_target == Some(RectTransform::MeshShader) {
            let name = blobs::name_with_hdr_mode(
                "graphics rectangles ms",
                &root_blob,
                &[code_bytes(&code(0)), code_bytes(&code(1))],
                &current_state,
                header_layer,
                header_mode,
            );
            let Some(draw_parameter) = rect_draw_parameter else {
                return Self::build(
                    shaders,
                    Some(g),
                    quad,
                    dynamic,
                    fallback,
                    try_graphics_canon,
                    next_rect_fallback,
                );
            };
            let Some(signature) = create_rect_mesh_signature(&host.device, &root, draw_parameter)
            else {
                return Self::build(
                    shaders,
                    Some(g),
                    quad,
                    dynamic,
                    fallback,
                    try_graphics_canon,
                    next_rect_fallback,
                );
            };
            tracing::trace!(?shaders, "host rect mesh pipeline: creating");
            let created = shadow_pipeline(&name, depth_bias.is_some(), || {
                mesh_pipeline(
                    &host.device,
                    &root,
                    code(0),
                    code(1),
                    g,
                    raster,
                    flag_bits,
                    sample_mask,
                    depth_bounds,
                    &name,
                )
            });
            let (pipeline_state, shared) = match created {
                Ok(pipeline_state) => pipeline_state,
                Err(_) if blobs::passed_over() => return None,
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host rect mesh pipeline: refused, falling back");
                    host.log_messages();
                    return Self::build(
                        shaders,
                        Some(g),
                        quad,
                        dynamic,
                        fallback,
                        try_graphics_canon,
                        next_rect_fallback,
                    );
                }
            };
            tracing::trace!(?shaders, "host rect mesh pipeline: made");
            crate::host::name(&pipeline_state, || format!("{shaders:?}"));
            let vignette_cb = bound
                .last()
                .and_then(|value| tonemap::vignette_cb_target(&value.shader.hash));
            let fast_bind_const_only = vignette_cb.is_none()
                && bound.iter().all(|this_bound| {
                    !this_bound.plan.memory
                        && !this_bound.plan.structures
                        && !this_bound.heap_structures
                        && this_bound.layer_constants.is_none()
                        && this_bound.nvapi_extn_param.is_none()
                        && !this_bound.walks_listed
                        && this_bound.flat_tables.is_empty()
                        && this_bound.promo_cbvs.is_empty()
                        && this_bound.static_views.is_empty()
                        && this_bound.canon_unused_cbvs.is_empty()
                        && this_bound
                            .plan
                            .tables
                            .iter()
                            .all(|table| table.indexed.is_empty())
                });
            return Some(HostPipeline {
                uber: None,
                sibling: None,
                gfx_canon: graphics_canon,
                t4_shader_facts: Default::default(),
                depth_bias,
                _shared_shadow: shared,
                compute: false,
                mesh: false,
                pso: pipeline_state,
                root,
                stages: bound,
                name: Arc::from(format!("{shaders:?}")),
                slots: 0,
                inputs: Vec::new(),
                rects: RectMode::MeshShader,
                rect_draw_param: Some(draw_parameter),
                rect_mesh_sig: Some(signature),
                state: String::new(),
                samples: g.samples.Count.max(1),
                sample_mask: g.sample_mask,
                group_base: None,
                indirect_split: None,
                fast_bind_const_only: fast_bind_const_only && rtas_parameters == 0,
                quad_stage: quad_stage.is_some(),
                exposure_wait: false,
                static_data_params: static_data_parameters,
                rtas_params: rtas_parameters,
                vignette_cb,
                card_name: OnceLock::new(),
            });
        }
        if mesh.is_some() {
            // "triangles": the stream names its topology (`mesh_pipeline`).
            let name = blobs::name_with_hdr_mode(
                "mesh triangles",
                &root_blob,
                &[code_bytes(&code(0)), code_bytes(&code(1))],
                &current_state,
                header_layer,
                header_mode,
            );
            // Before the host compiles it: a crash in the driver's compiler
            // leaves this line without the "made" line after it.
            tracing::trace!(?shaders, "host pipeline: creating");
            let created = shadow_pipeline(&name, depth_bias.is_some(), || {
                mesh_pipeline(
                    &host.device,
                    &root,
                    code(0),
                    code(1),
                    g,
                    raster,
                    flag_bits,
                    sample_mask,
                    depth_bounds,
                    &name,
                )
            });
            let (pipeline_state, shared) = match created {
                Ok(pipeline_state) => pipeline_state,
                // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
                Err(_) if blobs::passed_over() => return None,
                Err(_) if graphics_canon => {
                    return Self::build(
                        shaders,
                        Some(g),
                        quad,
                        dynamic,
                        fallback,
                        false,
                        rect_policy,
                    );
                }
                Err(e) if can_fallback => {
                    let transient = is_transient_pso_error(e.code().0);
                    tracing::warn!(error = %e, transient, ?shaders, "host mesh pipeline: refused with a shader replacement, retrying with the translation");
                    host.log_messages();
                    let retried = Self::build(
                        shaders,
                        Some(g),
                        quad,
                        dynamic,
                        true,
                        try_graphics_canon,
                        rect_policy,
                    );
                    if retried.is_some()
                        && !transient
                        && let Some(lookup_key) =
                            mesh_key.or_else(|| mesh_fallback_key(mesh, pixel, quad, dynamic))
                        && record_mesh_replacement_refused(lookup_key)
                    {
                        tracing::info!(
                            ?shaders,
                            "host mesh pipeline: cached refused replacement pair for direct translation fallback"
                        );
                    }
                    return retried;
                }
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host mesh pipeline: refused");
                    host.log_messages();
                    return None;
                }
            };
            tracing::trace!(?shaders, "host mesh pipeline: made");
            crate::host::name(&pipeline_state, || format!("{shaders:?}"));
            let vignette_cb = bound
                .last()
                .and_then(|value| tonemap::vignette_cb_target(&value.shader.hash));
            let fast_bind_const_only = vignette_cb.is_none()
                && bound.iter().all(|this_bound| {
                    !this_bound.plan.memory
                        && !this_bound.plan.structures
                        && !this_bound.heap_structures
                        && this_bound.layer_constants.is_none()
                        && this_bound.nvapi_extn_param.is_none()
                        && !this_bound.walks_listed
                        && this_bound.flat_tables.is_empty()
                        && this_bound.promo_cbvs.is_empty()
                        && this_bound.static_views.is_empty()
                        && this_bound.canon_unused_cbvs.is_empty()
                        && this_bound
                            .plan
                            .tables
                            .iter()
                            .all(|table| table.indexed.is_empty())
                });
            return Some(HostPipeline {
                uber: None,
                sibling: None,
                gfx_canon: graphics_canon,
                t4_shader_facts: Default::default(),
                depth_bias,
                _shared_shadow: shared,
                compute: false,
                mesh: true,
                pso: pipeline_state,
                root,
                stages: bound,
                name: Arc::from(format!("{shaders:?}")),
                slots: 0,
                inputs: Vec::new(),
                rects: RectMode::None,
                rect_draw_param: None,
                rect_mesh_sig: None,
                state: String::new(),
                samples: g.samples.Count.max(1),
                sample_mask: g.sample_mask,
                group_base: None,
                indirect_split: None,
                fast_bind_const_only: fast_bind_const_only && rtas_parameters == 0,
                quad_stage: quad_stage.is_some(),
                exposure_wait: false,
                static_data_params: static_data_parameters,
                rtas_params: rtas_parameters,
                vignette_cb,
                card_name: OnceLock::new(),
            });
        }

        // A pipeline the title makes for rectangles gets a geometry stage
        // that completes each one from the three vertices the vertex
        // shader made. Without it (refused here or by the host) the draws
        // fall back on what `draw` does for rectangles.
        let zero_gs_expand = rect_target == Some(RectTransform::ExpandTriangles);
        let mut rect_gs = None;
        if g.topology.0 == RECTANGLES && !zero_gs_expand {
            match emit::rect_list_gs(&bytecode[0], bytecode.get(1).map(AsRef::as_ref)) {
                Ok(gs) => rect_gs = Some(gs),
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "rectangle geometry stage: not made, the draws fall back")
                }
            }
        }
        let mut descriptor = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { mem::transmute_copy(&root) },
            VS: code(0),
            PS: code(1),
            GS: rect_gs
                .as_ref()
                .map_or(D3D12_SHADER_BYTECODE::default(), |gs| {
                    D3D12_SHADER_BYTECODE {
                        pShaderBytecode: gs.as_ptr().cast(),
                        BytecodeLength: gs.len(),
                    }
                }),
            BlendState: host_blend(&g.blend, &g.targets),
            SampleMask: sample_mask,
            RasterizerState: raster,
            Flags: flag_bits,
            DepthStencilState: g.depth,
            InputLayout: if zero_gs_expand {
                D3D12_INPUT_LAYOUT_DESC::default()
            } else {
                D3D12_INPUT_LAYOUT_DESC {
                    pInputElementDescs: g.inputs.as_ptr(),
                    NumElements: g.inputs.len() as u32,
                }
            },
            IBStripCutValue: g.strip_cut,
            // The console's rectangle and quad types draw as triangles on
            // the host (see `draw`).
            PrimitiveTopologyType: match g.topology.0 {
                RECTANGLES | QUADS => D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                _ => g.topology,
            },
            NumRenderTargets: g.targets.NumRenderTargets,
            RTVFormats: g.targets.RTFormats,
            DSVFormat: g.depth_format,
            SampleDesc: g.samples,
            ..Default::default()
        };
        // A pipeline with the geometry stage has a name of its own on
        // disk; the others keep theirs.
        let name = |bytes: Option<&Vec<u8>>| match bytes {
            Some(gs) => blobs::name_with_hdr_mode(
                "graphics rectangles",
                &root_blob,
                &[code_bytes(&code(0)), code_bytes(&code(1)), &gs[..]],
                &current_state,
                header_layer,
                header_mode,
            ),
            None if zero_gs_expand => blobs::name_with_hdr_mode(
                "graphics rectangles zero-gs",
                &root_blob,
                &[code_bytes(&code(0)), code_bytes(&code(1))],
                &current_state,
                header_layer,
                header_mode,
            ),
            None => blobs::name_with_hdr_mode(
                "graphics",
                &root_blob,
                &[code_bytes(&code(0)), code_bytes(&code(1))],
                &current_state,
                header_layer,
                header_mode,
            ),
        };
        let make = |descriptor: &D3D12_GRAPHICS_PIPELINE_STATE_DESC, name: &str| {
            shadow_pipeline(name, depth_bias.is_some(), || {
                if depth_bounds {
                    return graphics_depth_bounds_pipeline(
                        &host.device,
                        &root,
                        descriptor,
                        g.depth1(),
                        name,
                    );
                }
                blobs::pipeline(
                    name,
                    "graphics",
                    // SAFETY: the description points at live data; the cached
                    // blob outlives the call.
                    |cached| unsafe {
                        host.device.CreateGraphicsPipelineState(&*with_cached(
                            descriptor,
                            cached,
                            |d, c| d.CachedPSO = c,
                        ))
                    },
                )
            })
        };
        // Before the host compiles it: a crash in the driver's compiler
        // leaves this line without the "made" line after it.
        tracing::trace!(?shaders, "host pipeline: creating");
        let mut created = make(&descriptor, &name(rect_gs.as_ref()));
        if created.is_err() && blobs::passed_over() {
            // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
            return None;
        }
        if created.is_err() && rect_gs.is_some() {
            // The host refused the geometry stage: once more without it.
            tracing::warn!(
                ?shaders,
                "host pipeline: refused with the rectangle geometry stage, made again without it"
            );
            host.log_messages();
            descriptor.GS = D3D12_SHADER_BYTECODE::default();
            rect_gs = None;
            created = make(&descriptor, &name(None));
        }
        let (pipeline_state, shared) = match created {
            Ok(pipeline_state) => pipeline_state,
            Err(e) if zero_gs_expand => {
                tracing::warn!(error = %e, ?shaders, "host zero-GS expand rect pipeline: refused, falling back to GS");
                host.log_messages();
                return Self::build(
                    shaders,
                    Some(g),
                    quad,
                    dynamic,
                    fallback,
                    try_graphics_canon,
                    None,
                );
            }
            Err(_) if graphics_canon => {
                return Self::build(
                    shaders,
                    Some(g),
                    quad,
                    dynamic,
                    fallback,
                    false,
                    rect_policy,
                );
            }
            Err(e) if can_fallback => {
                tracing::warn!(error = %e, ?shaders, "host pipeline: refused with a shader replacement, retrying with the translation");
                host.log_messages();
                return Self::build(
                    shaders,
                    Some(g),
                    quad,
                    dynamic,
                    true,
                    try_graphics_canon,
                    rect_policy,
                );
            }
            Err(e) => {
                tracing::warn!(error = %e, ?shaders, "host pipeline: refused");
                host.log_messages();
                return None;
            }
        };
        tracing::trace!(?shaders, "host pipeline: made");
        crate::host::name(&pipeline_state, || format!("{shaders:?}"));
        tracing::trace!(
            ?shaders,
            depth = ?g.depth,
            depth_bounds,
            dsv = g.depth_format.0,
            targets = ?&g.targets.RTFormats[..g.targets.NumRenderTargets.min(8) as usize],
            blend = ?g.blend.RenderTarget[0],
            cull = g.rasterizer.CullMode.0,
            "host pipeline: graphics state"
        );
        let vignette_cb = bound
            .last()
            .and_then(|value| tonemap::vignette_cb_target(&value.shader.hash));
        let fast_bind_const_only = vignette_cb.is_none()
            && bound.iter().all(|this_bound| {
                !this_bound.plan.memory
                    && !this_bound.plan.structures
                    && !this_bound.heap_structures
                    && this_bound.layer_constants.is_none()
                    && this_bound.nvapi_extn_param.is_none()
                    && !this_bound.walks_listed
                    && this_bound.flat_tables.is_empty()
                    && this_bound.promo_cbvs.is_empty()
                    && this_bound.static_views.is_empty()
                    && this_bound.canon_unused_cbvs.is_empty()
                    && this_bound
                        .plan
                        .tables
                        .iter()
                        .all(|table| table.indexed.is_empty())
            });
        let uber = bound
            .iter()
            .enumerate()
            .rev()
            .find_map(|(this_index, stage)| {
                dual::load(stage, &bytecode[this_index]).and_then(|option| {
                    // SAFETY: every pointer in the D3D12 description borrows
                    // state that outlives both PSO creations.
                    let mut twin_descriptor = unsafe { ptr::read(&descriptor) };
                    if this_index == 0 {
                        twin_descriptor.VS = option.bytecode();
                    } else {
                        twin_descriptor.PS = option.bytecode();
                    }
                    let lookup_key = option.pso_key(&name(rect_gs.as_ref()));
                    let (pipeline_state, _) = make(&twin_descriptor, &lookup_key).ok()?;
                    Some(option.finish(pipeline_state))
                })
            });
        Some(HostPipeline {
            uber,
            sibling: None,
            gfx_canon: graphics_canon,
            t4_shader_facts: Default::default(),
            depth_bias,
            _shared_shadow: shared,
            compute: false,
            mesh: false,
            pso: pipeline_state,
            root,
            stages: bound,
            name: Arc::from(format!("{shaders:?}")),
            slots: if zero_gs_expand { 0 } else { g.slots() },
            inputs: if zero_gs_expand {
                Vec::new()
            } else {
                g.elements()
            },
            rects: if zero_gs_expand {
                RectMode::ExpandTriangles
            } else if rect_gs.is_some() {
                RectMode::GeometryShader
            } else {
                RectMode::None
            },
            rect_draw_param: None,
            rect_mesh_sig: None,
            samples: g.samples.Count.max(1),
            sample_mask: g.sample_mask,
            group_base: None,
            indirect_split: None,
            fast_bind_const_only: fast_bind_const_only && rtas_parameters == 0,
            quad_stage: quad_stage.is_some(),
            exposure_wait: false,
            static_data_params: static_data_parameters,
            rtas_params: rtas_parameters,
            vignette_cb,
            card_name: OnceLock::new(),
            state: {
                let (d, r, b) = (&g.depth, &g.rasterizer, &g.blend.RenderTarget[0]);
                let face = |this_descriptor: &D3D12_DEPTH_STENCILOP_DESC| {
                    format!(
                        "fail {} depth-fail {} pass {} func {}",
                        this_descriptor.StencilFailOp.0,
                        this_descriptor.StencilDepthFailOp.0,
                        this_descriptor.StencilPassOp.0,
                        this_descriptor.StencilFunc.0
                    )
                };
                let bounds = if depth_bounds { " bounds true" } else { "" };
                format!(
                    "depth {} write {} func {}{bounds}; stencil {} read {:#x} write {:#x} front [{}] back [{}]; cull {} front-ccw {}; blend {} src {} dst {} op {} mask {:#x}",
                    d.DepthEnable.as_bool(),
                    d.DepthWriteMask.0,
                    d.DepthFunc.0,
                    d.StencilEnable.as_bool(),
                    d.StencilReadMask,
                    d.StencilWriteMask,
                    face(&d.FrontFace),
                    face(&d.BackFace),
                    r.CullMode.0,
                    r.FrontCounterClockwise.as_bool(),
                    b.BlendEnable.as_bool(),
                    b.SrcBlend.0,
                    b.DestBlend.0,
                    b.BlendOp.0,
                    b.RenderTargetWriteMask
                )
            },
        })
    }
}

/// The host's cached pipeline in `cached` (none: an empty one), as a
/// description or a stream gives it at creation (`pipeline::blobs`).
fn cached_pso(cached: Option<&[u8]>) -> D3D12_CACHED_PIPELINE_STATE {
    cached.map_or(D3D12_CACHED_PIPELINE_STATE::default(), |raw_bytes| {
        D3D12_CACHED_PIPELINE_STATE {
            pCachedBlob: raw_bytes.as_ptr().cast(),
            CachedBlobSizeInBytes: raw_bytes.len(),
        }
    })
}

/// A copy of `desc` with `cached` set in it by `set` (`pipeline::blobs`).
/// Bit for bit, and never dropped: the description's root signature is a
/// borrowed pointer that neither copy releases.
fn with_cached<D>(
    descriptor: &D,
    cached: Option<&[u8]>,
    set: impl FnOnce(&mut D, D3D12_CACHED_PIPELINE_STATE),
) -> ManuallyDrop<D> {
    // SAFETY: a plain description; the copy is never dropped (above).
    let mut duplicate = ManuallyDrop::new(unsafe { ptr::read(descriptor) });
    set(&mut duplicate, cached_pso(cached));
    duplicate
}

/// A stream subobject: its type, then its description, pointer-aligned.
#[repr(C, align(8))]
struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);

fn stream_pipeline<S>(
    device: &ID3D12Device,
    stream: &mut S,
    name: &str,
    category: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    /// The stream with a cached pipeline after its subobjects
    /// (`pipeline::blobs`).
    #[repr(C)]
    struct Cached<S> {
        stream: ManuallyDrop<S>,
        cached: Sub<D3D12_CACHED_PIPELINE_STATE>,
    }
    let descriptor = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: size_of::<S>(),
        pPipelineStateSubobjectStream: ptr::from_mut(stream).cast(),
    };
    let device = device.cast::<ID3D12Device2>()?;
    blobs::pipeline(name, category, |cached| match cached {
        // SAFETY: the stream holds whole subobjects pointing at live data.
        None => unsafe { device.CreatePipelineState(&descriptor) },
        Some(_) => {
            let mut with = Cached {
                // SAFETY: subobjects of plain data and borrowed
                // pointers, copied bit for bit and never dropped.
                stream: ManuallyDrop::new(unsafe { ptr::read(&*stream) }),
                cached: Sub(
                    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO,
                    cached_pso(cached),
                ),
            };
            let descriptor = D3D12_PIPELINE_STATE_STREAM_DESC {
                SizeInBytes: size_of::<Cached<S>>(),
                pPipelineStateSubobjectStream: ptr::from_mut(&mut with).cast(),
            };
            // SAFETY: as above; the cached blob outlives the call.
            unsafe { device.CreatePipelineState(&descriptor) }
        }
    })
}

/// A graphics pipeline enabling the depth bounds test: `D3D12_GRAPHICS_PIPELINE_STATE_DESC`
/// has no field for `DepthBoundsTestEnable`, so it is created and loaded as a
/// pipeline-state stream with `DEPTH_STENCIL1`.
fn graphics_depth_bounds_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    descriptor: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC1,
    name: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream {
        flags: Sub<D3D12_PIPELINE_STATE_FLAGS>,
        root: Sub<*mut std::ffi::c_void>,
        vs: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D3D12_DEPTH_STENCIL_DESC1>,
        input: Sub<D3D12_INPUT_LAYOUT_DESC>,
        strip_cut: Sub<D3D12_INDEX_BUFFER_STRIP_CUT_VALUE>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
    }
    #[repr(C)]
    struct StreamGs {
        base: Stream,
        gs: Sub<D3D12_SHADER_BYTECODE>,
    }
    let targets = D3D12_RT_FORMAT_ARRAY {
        RTFormats: descriptor.RTVFormats,
        NumRenderTargets: descriptor.NumRenderTargets,
    };
    let base = Stream {
        flags: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS, descriptor.Flags),
        root: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
            root.as_raw(),
        ),
        vs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, descriptor.VS),
        ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, descriptor.PS),
        blend: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND,
            descriptor.BlendState,
        ),
        mask: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK,
            descriptor.SampleMask,
        ),
        raster: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
            descriptor.RasterizerState,
        ),
        depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth),
        input: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT,
            descriptor.InputLayout,
        ),
        strip_cut: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE,
            descriptor.IBStripCutValue,
        ),
        topology: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
            descriptor.PrimitiveTopologyType,
        ),
        targets: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
            targets,
        ),
        dsv: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
            descriptor.DSVFormat,
        ),
        samples: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
            descriptor.SampleDesc,
        ),
    };
    if descriptor.GS.pShaderBytecode.is_null() {
        let mut stream = base;
        stream_pipeline(device, &mut stream, name, "graphics")
    } else {
        let mut stream = StreamGs {
            base,
            gs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, descriptor.GS),
        };
        stream_pipeline(device, &mut stream, name, "graphics")
    }
}

/// A mesh pipeline from the title's graphics state: the pipeline-state
/// stream form (no input layout).
///
/// The stream names a triangle topology, which D3D12 does not need for a
/// mesh shader but the debug layer wants to agree with the shader (1323).
/// The translation makes triangle mesh shaders only (`mesh_prologue`
/// refuses others).
#[allow(clippy::too_many_arguments)]
fn mesh_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    bytecode: D3D12_SHADER_BYTECODE,
    ps: D3D12_SHADER_BYTECODE,
    graphics_state: &GraphicsState,
    raster: D3D12_RASTERIZER_DESC,
    flag_bits: D3D12_PIPELINE_STATE_FLAGS,
    sample_mask: u32,
    depth_bounds: bool,
    name: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream<D> {
        flags: Sub<D3D12_PIPELINE_STATE_FLAGS>,
        root: Sub<*mut std::ffi::c_void>,
        ms: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
    }
    let build = |depth: Sub<_>| {
        let mut stream = Stream {
            flags: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS, flag_bits),
            root: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
                root.as_raw(),
            ),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, bytecode),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND,
                host_blend(&graphics_state.blend, &graphics_state.targets),
            ),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, raster),
            depth,
            targets: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
                graphics_state.targets,
            ),
            dsv: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
                graphics_state.depth_format,
            ),
            samples: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
                graphics_state.samples,
            ),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        stream_pipeline(device, &mut stream, name, "mesh")
    };
    if depth_bounds {
        let mut stream = Stream {
            flags: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS, flag_bits),
            root: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
                root.as_raw(),
            ),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, bytecode),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND,
                host_blend(&graphics_state.blend, &graphics_state.targets),
            ),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, raster),
            depth: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1,
                graphics_state.depth1(),
            ),
            targets: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
                graphics_state.targets,
            ),
            dsv: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
                graphics_state.depth_format,
            ),
            samples: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
                graphics_state.samples,
            ),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        stream_pipeline(device, &mut stream, name, "mesh")
    } else {
        build(Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
            graphics_state.depth,
        ))
    }
}

fn compute_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    bytecode: D3D12_SHADER_BYTECODE,
    name: &str,
    native: bool,
) -> windows::core::Result<ID3D12PipelineState> {
    let descriptor = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: a borrowed pointer the description never releases.
        pRootSignature: unsafe { mem::transmute_copy(root) },
        CS: bytecode,
        ..Default::default()
    };
    blobs::pipeline(
        name,
        "compute",
        // SAFETY: the description points at live data; the cached
        // blob outlives the call.
        |cached| unsafe {
            let _slot = native
                .then(|| {
                    nvapi::enter_extn_slot_space(device, NVAPI_EXTN_REGISTER, NVAPI_EXTN_SPACE)
                })
                .transpose()?;
            device.CreateComputePipelineState(&*with_cached(&descriptor, cached, |d, c| {
                d.CachedPSO = c
            }))
        },
    )
}

pub(crate) struct RrStripSibling {
    strip: velo_shader::emit::RrStrip,
    pso: ID3D12PipelineState,
}

pub(crate) enum Sibling {
    Strip(RrStripSibling),
    Raw(RawSibling),
}

const RAW_KEEP_SLOTS: usize = 4;

type RawName = Box<dyn Fn(&[u8]) -> String + Send + Sync>;

struct KeepSlot<T> {
    key: u16,
    made: OnceLock<Option<T>>,
}

struct KeepSlots<T>([OnceLock<KeepSlot<T>>; RAW_KEEP_SLOTS]);

impl<T> KeepSlots<T> {
    fn new() -> Self {
        Self(Default::default())
    }

    fn made(&self, lookup_key: u16) -> Option<&T> {
        self.0
            .iter()
            .filter_map(OnceLock::get)
            .find(|slot| slot.key == lookup_key)?
            .made
            .get()?
            .as_ref()
    }

    fn reserve(&self, lookup_key: u16) -> Option<&KeepSlot<T>> {
        self.0
            .iter()
            .map(|slot| {
                slot.get_or_init(|| KeepSlot {
                    key: lookup_key,
                    made: OnceLock::new(),
                })
            })
            .find(|slot| slot.key == lookup_key)
    }

    fn fill(
        &self,
        lookup_key: u16,
        make: impl FnOnce() -> Result<T, crate::rrraw::state::Refusal>,
    ) -> Option<SiblingResult> {
        let Some(slot) = self.reserve(lookup_key) else {
            return Some(Err(crate::rrraw::state::Refusal::NoSlot));
        };
        let mut published = None;
        slot.made.get_or_init(|| {
            let created = make();
            published = Some(created.as_ref().map(|_| ()).map_err(|refusal| *refusal));
            created.ok()
        });
        published
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawDispatch {
    Sibling,
    Absent,
    Stock,
}

fn raw_dispatch(token: crate::rrraw::state::Token, sibling_bound: bool) -> RawDispatch {
    match (sibling_bound, token.raw) {
        (true, _) => RawDispatch::Sibling,
        (false, true) => RawDispatch::Absent,
        (false, false) => RawDispatch::Stock,
    }
}

fn raw_key(program: u64, keep: u16) -> u16 {
    if program == crate::rrraw::state::CULL {
        keep
    } else {
        0
    }
}

fn raw_bound_key(program: u64, token: crate::rrraw::state::Token) -> Option<u16> {
    token.raw.then(|| raw_key(program, token.knobs.keep))
}

pub(crate) struct RawSibling {
    program: u64,
    device: ID3D12Device,
    name: RawName,
    made: KeepSlots<ID3D12PipelineState>,
    deferred: bool,
}

impl RawSibling {
    fn new(
        program: u64,
        stage: &Stage,
        device: &ID3D12Device,
        root: &ID3D12RootSignature,
        name: RawName,
    ) -> Self {
        let deferred = blobs::is_cached_only();
        let sibling = Self {
            program,
            device: device.clone(),
            name,
            made: KeepSlots::new(),
            deferred,
        };
        if !deferred {
            sibling.make(stage, root, state::boot_keep());
        }
        sibling
    }

    #[inline]
    fn bound(&self, token: crate::rrraw::state::Token) -> Option<&ID3D12PipelineState> {
        self.made.made(raw_bound_key(self.program, token)?)
    }

    fn make(&self, stage: &Stage, root: &ID3D12RootSignature, keep: u16) {
        let filled = self.made.fill(raw_key(self.program, keep), || {
            rr_raw_sibling(stage, &self.device, root, &self.name, keep)
        });
        if let Some(result) = filled {
            state::note_sibling(self.program, keep, result);
        }
    }
}

#[cold]
fn raw_sibling_absent() {
    state::taint(Taint::Refused(SIBLING_ABSENT));
}

fn rr_raw_sibling(
    stage: &Stage,
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    name: &dyn Fn(&[u8]) -> String,
    keep: u16,
) -> Result<ID3D12PipelineState, crate::rrraw::state::Refusal> {
    use crate::rrraw::state::Refusal;
    let hash = &stage.shader.hash;
    let stock = stage.translated();
    if stage.quad || stage.fallback || stage.specialized.is_some() || stock.replaced {
        return Err(Refusal::BoundOther);
    }
    if blobs::is_cached_only() {
        return Err(Refusal::CachedOnly);
    }
    let other_keep;
    let variant = if keep == state::boot_keep() {
        stage.shader.rr_raw_translated()
    } else {
        other_keep = stage.shader.rr_raw_translated_for(keep);
        other_keep.as_deref()
    }
    .ok_or(Refusal::NoDxil)?;
    if let Some(field) = dual::abi_difference(&stock.host, &variant.host) {
        return Err(Refusal::Abi(field));
    }
    if stock.host.samplers != variant.host.samplers {
        return Err(Refusal::Abi("samplers"));
    }
    let code = variant
        .dxil_bytes(&stage.shader)
        .filter(|raw_bytes| !raw_bytes.is_empty())
        .ok_or(Refusal::NoDxil)?;
    if stock
        .dxil_bytes(&stage.shader)
        .is_some_and(|stock_code| stock_code == code)
    {
        return Err(Refusal::SameAsStock);
    }
    let variant_native = velo_shader::emit::sites::nvapi_op98() && emit::uses_nvapi_op98(&code);
    if variant_native != stage.nvapi_extn_param.is_some() {
        return Err(Refusal::Abi("nvapi_extn"));
    }
    let d3_d12_shader_bytecode = D3D12_SHADER_BYTECODE {
        pShaderBytecode: code.as_ptr().cast(),
        BytecodeLength: code.len(),
    };
    match compute_pipeline(
        device,
        root,
        d3_d12_shader_bytecode,
        &name(&code),
        variant_native,
    ) {
        Ok(pipeline_state) => {
            crate::host::name(&pipeline_state, || format!("{hash} rr raw {keep:03x}"));
            Ok(pipeline_state)
        }
        Err(error) => {
            tracing::warn!(%hash, keep, %error, "rr raw variant: refused, the stock program stays bound");
            Err(Refusal::PsoRefused)
        }
    }
}

fn rr_strip_sibling(
    stage: &Stage,
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    name: impl FnOnce(&[u8]) -> String,
) -> Option<RrStripSibling> {
    let strip = stage.shader.rr_strip()?;
    let hash = &stage.shader.hash;
    let stock = stage.translated();
    if stage.quad || stage.fallback || stage.specialized.is_some() || stock.replaced {
        tracing::info!(%hash, "rr strip variant: the program binds as other than its translation, the stock program stays bound");
        return None;
    }
    if blobs::is_cached_only() {
        return None;
    }
    let variant = stage.shader.rr_strip_translated()?;
    if !dual::abi_matches(&stock.host, &variant.host)
        || stock.host.samplers != variant.host.samplers
    {
        tracing::warn!(%hash, "rr strip variant: binds other than the program, the stock program stays bound");
        return None;
    }
    let Some(code) = variant
        .dxil_bytes(&stage.shader)
        .filter(|raw_bytes| !raw_bytes.is_empty())
    else {
        tracing::warn!(%hash, "rr strip variant: translated DXIL unavailable, the stock program stays bound");
        return None;
    };
    let variant_native = velo_shader::emit::sites::nvapi_op98() && emit::uses_nvapi_op98(&code);
    if variant_native != stage.nvapi_extn_param.is_some() {
        tracing::warn!(%hash, "rr strip variant: native NVAPI extension binding differs from stock, the stock program stays bound");
        return None;
    }
    let d3_d12_shader_bytecode = D3D12_SHADER_BYTECODE {
        pShaderBytecode: code.as_ptr().cast(),
        BytecodeLength: code.len(),
    };
    match compute_pipeline(
        device,
        root,
        d3_d12_shader_bytecode,
        &name(&code),
        variant_native,
    ) {
        Ok(pipeline_state) => {
            tracing::info!(%hash, ?strip, "rr strip variant: made");
            crate::host::name(&pipeline_state, || format!("{hash} rr strip"));
            Some(RrStripSibling {
                strip,
                pso: pipeline_state,
            })
        }
        Err(error) => {
            tracing::warn!(%hash, %error, "rr strip variant: refused, the stock program stays bound");
            None
        }
    }
}

/// The bytes of shader code (none for an absent stage).
fn code_bytes<'a>(code: &'a D3D12_SHADER_BYTECODE) -> &'a [u8] {
    if code.pShaderBytecode.is_null() {
        return &[];
    }
    // SAFETY: a translation's own bytes, alive while its shader is.
    unsafe { slice::from_raw_parts(code.pShaderBytecode.cast::<u8>(), code.BytecodeLength) }
}

/// Root signature flags tailored to the active stages of the pipeline.
/// Denying unused stages lets the driver omit per-stage root-argument
/// state updates and avoid IA setup on mesh or input-less vertex draws.
fn root_flags(
    compute: bool,
    mesh: bool,
    has_pixel: bool,
    has_inputs: bool,
    mesh_shaders: bool,
) -> D3D12_ROOT_SIGNATURE_FLAGS {
    let mut flag_bits = D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED;
    if compute {
        return flag_bits;
    }
    flag_bits |= D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS;
    if mesh {
        flag_bits |= D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS;
    } else {
        if has_inputs {
            flag_bits |= D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT;
        }
        if mesh_shaders {
            flag_bits |= D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS
                | D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS;
        }
    }
    if !has_pixel {
        flag_bits |= D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS;
    }
    flag_bits
}

#[derive(Hash, PartialEq, Eq)]
enum RootParamKey {
    Constants {
        reg: u32,
        space: u32,
        count: u32,
        vis: i32,
    },
    Descriptor {
        kind: i32,
        reg: u32,
        space: u32,
        flags: i32,
        vis: i32,
    },
    Table1 {
        range_type: i32,
        reg: u32,
        space: u32,
        flags: i32,
        vis: i32,
    },
}

#[derive(Hash, PartialEq, Eq)]
struct StaticSamplerKey {
    filter: i32,
    address: [i32; 3],
    mip_lod_bias: u32,
    max_anisotropy: u32,
    comparison: i32,
    border: i32,
    min_lod: u32,
    max_lod: u32,
    reg: u32,
    space: u32,
    vis: i32,
}

#[derive(Hash, PartialEq, Eq)]
struct RootKey {
    device: usize,
    flags: i32,
    params: Vec<RootParamKey>,
    samplers: Vec<StaticSamplerKey>,
}

struct CachedRoot(ID3D12RootSignature, Arc<[u8]>);
// SAFETY: D3D12 root signatures are immutable, free-threaded COM objects.
unsafe impl Send for CachedRoot {}
// SAFETY: as above.
unsafe impl Sync for CachedRoot {}

static ROOT_CACHE: RwLock<Option<HashMap<RootKey, CachedRoot>>> = RwLock::new(None);

fn root_key(
    device: &ID3D12Device,
    parameters: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    flag_bits: D3D12_ROOT_SIGNATURE_FLAGS,
) -> RootKey {
    let parameters = parameters
        .iter()
        .map(|parameter| {
            // SAFETY: union arm matches `p.ParameterType`; single-range tables
            // point to live `D3D12_DESCRIPTOR_RANGE1` owned by our caller.
            unsafe {
                match parameter.ParameterType {
                    D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => {
                        let c = parameter.Anonymous.Constants;
                        RootParamKey::Constants {
                            reg: c.ShaderRegister,
                            space: c.RegisterSpace,
                            count: c.Num32BitValues,
                            vis: parameter.ShaderVisibility.0,
                        }
                    }
                    D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => {
                        let t = parameter.Anonymous.DescriptorTable;
                        let r = *t.pDescriptorRanges;
                        RootParamKey::Table1 {
                            range_type: r.RangeType.0,
                            reg: r.BaseShaderRegister,
                            space: r.RegisterSpace,
                            flags: r.Flags.0,
                            vis: parameter.ShaderVisibility.0,
                        }
                    }
                    category => {
                        let d = parameter.Anonymous.Descriptor;
                        RootParamKey::Descriptor {
                            kind: category.0,
                            reg: d.ShaderRegister,
                            space: d.RegisterSpace,
                            flags: d.Flags.0,
                            vis: parameter.ShaderVisibility.0,
                        }
                    }
                }
            }
        })
        .collect();
    let samplers = samplers
        .iter()
        .map(|sampler| StaticSamplerKey {
            filter: sampler.Filter.0,
            address: [sampler.AddressU.0, sampler.AddressV.0, sampler.AddressW.0],
            mip_lod_bias: sampler.MipLODBias.to_bits(),
            max_anisotropy: sampler.MaxAnisotropy,
            comparison: sampler.ComparisonFunc.0,
            border: sampler.BorderColor.0,
            min_lod: sampler.MinLOD.to_bits(),
            max_lod: sampler.MaxLOD.to_bits(),
            reg: sampler.ShaderRegister,
            space: sampler.RegisterSpace,
            vis: sampler.ShaderVisibility.0,
        })
        .collect();
    RootKey {
        device: device.as_raw() as usize,
        flags: flag_bits.0,
        params: parameters,
        samplers,
    }
}

fn root_signature(
    device: &ID3D12Device,
    parameters: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    flag_bits: D3D12_ROOT_SIGNATURE_FLAGS,
) -> windows::core::Result<(ID3D12RootSignature, Arc<[u8]>)> {
    let lookup_key = root_key(device, parameters, samplers, flag_bits);
    if let Some(cached) = ROOT_CACHE
        .read()
        .unwrap_or_else(|this_error| this_error.into_inner())
        .as_ref()
        .and_then(|root_cache| root_cache.get(&lookup_key))
    {
        return Ok((cached.0.clone(), cached.1.clone()));
    }
    let descriptor = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: Win32::Graphics::Direct3D12::D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: flag_bits,
            },
        },
    };
    // SAFETY: the description points at live arrays; the blob is read in
    // full before it is released.
    let (root, raw_bytes) = unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(this_error) =
            D3D12SerializeVersionedRootSignature(&descriptor, &mut blob, Some(&mut error))
        {
            if let Some(error) = error {
                let text = slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!(
                    "host root signature: not serialized: {}",
                    String::from_utf8_lossy(text)
                );
            }
            return Err(this_error);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let raw_bytes =
            slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        // The run's one object for it, made in the same order in every run
        // (`super::roots`: the driver's shader cache has a pipeline by them).
        (roots::get(device, raw_bytes)?, Arc::<[u8]>::from(raw_bytes))
    };
    let mut cache = ROOT_CACHE
        .write()
        .unwrap_or_else(|this_error| this_error.into_inner());
    let record = cache
        .get_or_insert_with(HashMap::new)
        .entry(lookup_key)
        .or_insert_with(|| CachedRoot(root, raw_bytes));
    Ok((record.0.clone(), record.1.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_16_bit_depth_bias_counts_24_bit_steps() {
        assert_eq!(d16_bias(0), 0);
        assert_eq!(d16_bias(2), 512);
        assert_eq!(d16_bias(-4), -1024);
        assert_eq!(d16_bias(i32::MAX), i32::MAX);
        assert_eq!(d16_bias(i32::MIN), i32::MIN);
    }

    #[test]
    fn d16_bias_uses_the_title_format_in_either_stream_order() {
        #[repr(C)]
        struct Raster {
            kind: u32,
            desc: D3D12_RASTERIZER_DESC,
        }
        let raster = Raster {
            kind: 10,
            desc: D3D12_RASTERIZER_DESC {
                DepthBias: -4,
                DepthBiasClamp: 0.5,
                SlopeScaledDepthBias: 1.5,
                ..Default::default()
            },
        };
        assert_eq!(std::mem::offset_of!(Raster, desc), 4);
        let d16 = [16, D16_S8];
        let d24 = [16, 45]; // The title's native D24_UNORM_S8_UINT.
        let subobjects = [
            (10, std::ptr::from_ref(&raster).cast()),
            (16, d16.as_ptr().cast()),
        ];
        for order in [subobjects, [subobjects[1], subobjects[0]]] {
            let mut graphics_state = GraphicsState::default();
            for (category, payload) in order {
                assert!(unsafe { graphics_state.read(category, payload) });
            }
            assert_eq!(graphics_state.depth_format, DXGI_FORMAT_D24_UNORM_S8_UINT);
            let (host, dynamic) = graphics_state.host_raster(true);
            assert_eq!(host.DepthBias, if d16_bias_on() { -1024 } else { -4 });
            assert_eq!(host.DepthBiasClamp, 0.5);
            assert_eq!(host.SlopeScaledDepthBias, 1.5);
            assert_eq!(dynamic, None);
            assert!(unsafe { graphics_state.read(16, d24.as_ptr().cast()) });
            assert_eq!(graphics_state.depth_format, DXGI_FORMAT_D24_UNORM_S8_UINT);
            assert_eq!(graphics_state.host_raster(true).0.DepthBias, -4);
        }
    }

    #[test]
    fn zero_gs_rect_policy_parses_env_modes() {
        assert_eq!(
            parse_zero_gs_rect_policy(None),
            ZeroGsRectPolicy::ExpandTriangles
        );
        assert_eq!(
            parse_zero_gs_rect_policy(Some("ms")),
            ZeroGsRectPolicy::MeshShader
        );
        assert_eq!(
            parse_zero_gs_rect_policy(Some("mesh")),
            ZeroGsRectPolicy::MeshShader
        );
        assert_eq!(
            parse_zero_gs_rect_policy(Some("vs")),
            ZeroGsRectPolicy::ExpandTriangles
        );
        assert_eq!(
            parse_zero_gs_rect_policy(Some("expand")),
            ZeroGsRectPolicy::ExpandTriangles
        );
        assert_eq!(
            parse_zero_gs_rect_policy(Some("off")),
            ZeroGsRectPolicy::Off
        );
        assert_eq!(parse_zero_gs_rect_policy(Some("0")), ZeroGsRectPolicy::Off);
        assert_eq!(parse_zero_gs_rect_policy(Some("gs")), ZeroGsRectPolicy::Off);
    }

    #[test]
    fn rect_mode_blob_cache_keys_are_distinct() {
        let root = b"root";
        let code = [b"vs".as_slice(), b"ps".as_slice()];
        let k_plain =
            super::super::blobs::name_with_hdr_mode("graphics", root, &code, "state", false, None);
        let k_gs = super::super::blobs::name_with_hdr_mode(
            "graphics rectangles",
            root,
            &[code[0], code[1], b"gs".as_slice()],
            "state",
            false,
            None,
        );
        let k_vs = super::super::blobs::name_with_hdr_mode(
            "graphics rectangles zero-gs",
            root,
            &code,
            "state",
            false,
            None,
        );
        let k_millis = super::super::blobs::name_with_hdr_mode(
            "graphics rectangles ms",
            root,
            &code,
            "state",
            false,
            None,
        );
        assert_ne!(k_plain, k_gs);
        assert_ne!(k_plain, k_vs);
        assert_ne!(k_plain, k_millis);
        assert_ne!(k_gs, k_vs);
        assert_ne!(k_gs, k_millis);
        assert_ne!(k_vs, k_millis);
    }

    #[test]
    fn root_budget_preserves_pixel_flat_tables_when_pre_raster_fallback_fits() {
        fn flat_table(visibility: D3D12_SHADER_VISIBILITY) -> D3D12_ROOT_PARAMETER1 {
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        RegisterSpace: velo_shader::emit::FLAT_TABLE_SPACE,
                        ..Default::default()
                    },
                },
                ShaderVisibility: visibility,
            }
        }
        for pre_raster in [D3D12_SHADER_VISIBILITY_VERTEX, D3D12_SHADER_VISIBILITY_MESH] {
            let mut parameters = [
                D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            Num32BitValues: 61,
                            ..Default::default()
                        },
                    },
                    ..Default::default()
                },
                flat_table(pre_raster),
                flat_table(D3D12_SHADER_VISIBILITY_PIXEL),
            ];
            let dwords = root_signature_dwords(&parameters);
            assert_eq!(dwords, 65);
            let mut promoted = flat_table(D3D12_SHADER_VISIBILITY_PIXEL);
            promoted.Anonymous.Descriptor = D3D12_ROOT_DESCRIPTOR1 {
                RegisterSpace: velo_shader::emit::PROMO_CBV_SPACE,
                ..Default::default()
            };
            let mut with_promo = parameters.to_vec();
            with_promo.push(promoted);
            let preserve_on = crate::perf_flags::with_forced(
                "VELO_W42_PS_ULDC_PRESERVE",
                true,
                w42_ps_uldc_preserve,
            );
            assert!(preserve_on);
            assert_eq!(
                RootBudgetRetry::next(
                    &with_promo,
                    root_signature_dwords(&with_promo),
                    None,
                    preserve_on
                ),
                Some(RootBudgetRetry::DropPromo)
            );
            let retry = RootBudgetRetry::next(
                &parameters,
                dwords,
                Some(RootBudgetRetry::DropPromo),
                preserve_on,
            )
            .unwrap();
            assert_eq!(retry, RootBudgetRetry::DropNonPixelFlat);
            // A cached or otherwise unchanged pre-raster variant must advance to the final retry.
            assert_eq!(
                RootBudgetRetry::next(&parameters, dwords, Some(retry), preserve_on),
                Some(RootBudgetRetry::DropAllFlat)
            );
            assert_eq!(
                RootBudgetRetry::next(
                    &parameters,
                    dwords,
                    Some(RootBudgetRetry::DropAllFlat),
                    preserve_on
                ),
                None
            );
            let fallback_stages: Vec<_> = parameters[1..]
                .iter()
                .filter(|parameter| retry.retranslate(parameter.ShaderVisibility, true, false))
                .map(|parameter| parameter.ShaderVisibility)
                .collect();
            assert_eq!(fallback_stages, [pre_raster]);

            // Moving the pre-raster accesses back to t252 can introduce a table.
            let span = D3D12_DESCRIPTOR_RANGE1 {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                BaseShaderRegister: u32::from(velo_shader::emit::SLOT_TABLES),
                RegisterSpace: ROOT_CBV_SPACE,
                NumDescriptors: 1,
                ..Default::default()
            };
            parameters[1] = D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &span,
                    },
                },
                ShaderVisibility: pre_raster,
            };
            let dwords = root_signature_dwords(&parameters);
            assert_eq!(dwords, 64);
            assert_eq!(
                RootBudgetRetry::next(&parameters, dwords, Some(retry), preserve_on),
                None
            );
            let descriptor = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
                Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
                Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                    Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                        NumParameters: parameters.len() as u32,
                        pParameters: parameters.as_ptr(),
                        Flags: root_flags(
                            false,
                            pre_raster == D3D12_SHADER_VISIBILITY_MESH,
                            true,
                            false,
                            true,
                        ),
                        ..Default::default()
                    },
                },
            };
            let mut blob: Option<ID3DBlob> = None;
            // SAFETY: The root parameters and descriptor range live through serialization.
            unsafe { D3D12SerializeVersionedRootSignature(&descriptor, &mut blob, None) }
                .expect("the PIXEL flat table fits with the pre-raster t252 binding");
            parameters[0].Anonymous.Constants = D3D12_ROOT_CONSTANTS {
                Num32BitValues: 62,
                ..Default::default()
            };
            let dwords = root_signature_dwords(&parameters);
            assert_eq!(dwords, 65);
            let retry =
                RootBudgetRetry::next(&parameters, dwords, Some(retry), preserve_on).unwrap();
            assert_eq!(retry, RootBudgetRetry::DropAllFlat);
            assert!(retry.retranslate(D3D12_SHADER_VISIBILITY_PIXEL, true, false));
        }
    }

    #[test]
    fn canonical_28_32_dw_and_bespoke_sparse_flat_table_roots_serialize_legally() {
        for (category, expected_dw) in [
            (
                super::super::gfx_canon::GfxCanonKind::MeshS23,
                super::super::gfx_canon::MS_S23_DWORDS,
            ),
            (
                super::super::gfx_canon::GfxCanonKind::VertexS23,
                super::super::gfx_canon::VS_S23_DWORDS,
            ),
        ] {
            let (parameters, _ranges) =
                super::super::gfx_canon::desc(category, RootDataStatic::Off);
            assert_eq!(root_signature_dwords(&parameters), expected_dw);
            let samplers = super::super::gfx_canon::shared_samplers(false);
            let descriptor = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
                Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
                Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                    Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                        NumParameters: parameters.len() as u32,
                        pParameters: parameters.as_ptr(),
                        NumStaticSamplers: samplers.len() as u32,
                        pStaticSamplers: samplers.as_ptr(),
                        Flags: root_flags(false, category.mesh(), true, !category.mesh(), true),
                    },
                },
            };
            let mut blob: Option<ID3DBlob> = None;
            // SAFETY: params, ranges, and static samplers live through serialization.
            unsafe { D3D12SerializeVersionedRootSignature(&descriptor, &mut blob, None) }
                .expect("canonical 28/32-DW root signature must serialize cleanly");
            assert!(blob.is_some());
        }

        // Bespoke root signature: dense MS (4 DW) + replaced PS with uncompacted sparse user_data (20 DW)
        // + retained b0 space3 FLAT_TABLE_SPACE CBV (2 DW) = 26 DW <= 64 DW.
        let bespoke_parameters = [
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: USER_DATA_SPACE,
                        Num32BitValues: 4,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_MESH,
            },
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: USER_DATA_SPACE,
                        Num32BitValues: 20,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: 0,
                        RegisterSpace: velo_shader::emit::FLAT_TABLE_SPACE,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        assert_eq!(root_signature_dwords(&bespoke_parameters), 26);
        let bespoke_descriptor = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: bespoke_parameters.len() as u32,
                    pParameters: bespoke_parameters.as_ptr(),
                    Flags: root_flags(false, true, true, false, true),
                    ..Default::default()
                },
            },
        };
        let mut bespoke_blob: Option<ID3DBlob> = None;
        // SAFETY: bespoke_params lives through serialization.
        unsafe { D3D12SerializeVersionedRootSignature(&bespoke_descriptor, &mut bespoke_blob, None) }
            .expect("bespoke dense-MS + sparse-replaced-PS + FLAT_TABLE_SPACE root signature must serialize cleanly");
        assert!(bespoke_blob.is_some());
    }

    #[test]
    fn hdr_layer_uses_two_root_dwords_at_b13_space50() {
        let parameter = hdr_layer_cbv(D3D12_SHADER_VISIBILITY_PIXEL);
        assert_eq!(root_signature_dwords(&[parameter]), 2);
        assert_eq!(parameter.ParameterType, D3D12_ROOT_PARAMETER_TYPE_CBV);
        let descriptor = unsafe { parameter.Anonymous.Descriptor };
        assert_eq!(
            (descriptor.ShaderRegister, descriptor.RegisterSpace),
            (13, 50)
        );
    }

    #[test]
    fn root_budget_default_off_falls_back_to_all_flat_directly() {
        fn flat_table(visibility: D3D12_SHADER_VISIBILITY) -> D3D12_ROOT_PARAMETER1 {
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        RegisterSpace: velo_shader::emit::FLAT_TABLE_SPACE,
                        ..Default::default()
                    },
                },
                ShaderVisibility: visibility,
            }
        }
        let preserve_off = crate::perf_flags::with_forced(
            "VELO_W42_PS_ULDC_PRESERVE",
            false,
            w42_ps_uldc_preserve,
        );
        assert!(!preserve_off);
        for pre_raster in [D3D12_SHADER_VISIBILITY_VERTEX, D3D12_SHADER_VISIBILITY_MESH] {
            let parameters = [
                D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            Num32BitValues: 61,
                            ..Default::default()
                        },
                    },
                    ..Default::default()
                },
                flat_table(pre_raster),
                flat_table(D3D12_SHADER_VISIBILITY_PIXEL),
            ];
            let dwords = root_signature_dwords(&parameters);
            assert_eq!(dwords, 65);
            let mut promoted = flat_table(D3D12_SHADER_VISIBILITY_PIXEL);
            promoted.Anonymous.Descriptor = D3D12_ROOT_DESCRIPTOR1 {
                RegisterSpace: velo_shader::emit::PROMO_CBV_SPACE,
                ..Default::default()
            };
            let mut with_promo = parameters.to_vec();
            with_promo.push(promoted);
            assert_eq!(
                RootBudgetRetry::next(
                    &with_promo,
                    root_signature_dwords(&with_promo),
                    None,
                    preserve_off
                ),
                Some(RootBudgetRetry::DropPromo)
            );
            assert_eq!(
                RootBudgetRetry::next(&parameters, dwords, None, preserve_off),
                Some(RootBudgetRetry::DropAllFlat)
            );
            assert_eq!(
                RootBudgetRetry::next(
                    &parameters,
                    dwords,
                    Some(RootBudgetRetry::DropPromo),
                    preserve_off
                ),
                Some(RootBudgetRetry::DropAllFlat)
            );
            assert_eq!(
                RootBudgetRetry::next(
                    &parameters,
                    dwords,
                    Some(RootBudgetRetry::DropAllFlat),
                    preserve_off
                ),
                None
            );
        }
        // Cache keys for OFF vs ON specialization modes must remain disjoint.
        let k_off = super::super::Shader::translated_without_uldc_cache_key(
            "abc", false, false, true, false,
        );
        let k_on = super::super::Shader::translated_without_uldc_cache_key(
            "abc", false, false, true, true,
        );
        assert_ne!(k_off, k_on);
    }

    #[test]
    fn root_flags_deny_unused_stages() {
        let cs = root_flags(true, false, false, false, true);
        assert_eq!(
            cs,
            D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED
        );

        let millis_ps = root_flags(false, true, true, false, true);
        assert_eq!(
            millis_ps & D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        );
        assert_ne!(
            millis_ps & D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS,
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        );
        assert_ne!(
            millis_ps & D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS,
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        );
        assert_eq!(
            millis_ps & D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS,
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        );
        assert_eq!(
            millis_ps & D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS,
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        );

        let vs_only = root_flags(false, false, false, false, true);
        assert_eq!(
            vs_only & D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        );
        assert_ne!(
            vs_only & D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS,
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        );
        assert_ne!(
            vs_only & D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS,
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        );

        let vs_ia = root_flags(false, false, true, true, true);
        assert_ne!(
            vs_ia & D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        );
        assert_eq!(
            vs_ia & D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS,
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        );
        assert_ne!(
            vs_ia & D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS,
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        );
    }

    #[test]
    fn serialize_mesh_and_shared_sys_srv_root_signature() {
        let span = D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: u32::from(velo_shader::emit::SLOT_TABLES),
            RegisterSpace: ROOT_CBV_SPACE,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let parameters = [
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: USER_DATA_SPACE,
                        Num32BitValues: 8,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_MESH,
            },
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &span,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_MESH,
            },
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: u32::from(velo_shader::emit::SLOT_SHIFTS),
                        RegisterSpace: ROOT_CBV_SPACE,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let flag_bits = root_flags(false, true, true, false, true);
        let descriptor = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: parameters.len() as u32,
                    pParameters: parameters.as_ptr(),
                    NumStaticSamplers: 0,
                    pStaticSamplers: std::ptr::null(),
                    Flags: flag_bits,
                },
            },
        };
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        // SAFETY: live stack description with valid pointers.
        let resource = unsafe {
            D3D12SerializeVersionedRootSignature(&descriptor, &mut blob, Some(&mut error))
        };
        assert!(
            resource.is_ok(),
            "root signature serialization failed: {resource:?}"
        );
        assert!(blob.is_some());
    }
}

#[cfg(test)]
mod mesh_fallback_cache_tests {
    use super::*;

    #[test]
    fn negative_mesh_fallback_cache_records_and_isolates_pairs() {
        let mesh_fallback_key: MeshFallbackKey = (
            "deadbeef00000001".to_owned(),
            Some("cafebabe00000002".to_owned()),
            false,
            false,
        );
        let k2: MeshFallbackKey = (
            "deadbeef00000001".to_owned(),
            Some("cafebabe00000002".to_owned()),
            true,
            false,
        );
        let k3: MeshFallbackKey = ("deadbeef00000001".to_owned(), None, false, false);
        let k4: MeshFallbackKey = (
            "deadbeef00000001".to_owned(),
            Some("cafebabe00000002".to_owned()),
            false,
            true,
        );

        assert!(!is_mesh_replacement_refused(&mesh_fallback_key));
        assert!(!is_mesh_replacement_refused(&k2));
        assert!(!is_mesh_replacement_refused(&k3));
        assert!(!is_mesh_replacement_refused(&k4));

        assert!(record_mesh_replacement_refused(mesh_fallback_key.clone()));
        assert!(!record_mesh_replacement_refused(mesh_fallback_key.clone()));
        assert!(is_mesh_replacement_refused(&mesh_fallback_key));
        assert!(!is_mesh_replacement_refused(&k2));
        assert!(!is_mesh_replacement_refused(&k3));
        assert!(!is_mesh_replacement_refused(&k4));

        assert!(record_mesh_replacement_refused(k3.clone()));
        assert!(is_mesh_replacement_refused(&k3));

        assert!(is_transient_pso_error(0x8007_000Eu32 as i32));
        assert!(is_transient_pso_error(0x887A_0005u32 as i32));
        assert!(!is_transient_pso_error(0x8007_0057u32 as i32));
    }
}

#[cfg(test)]
impl HostPipeline {
    pub(crate) fn test_indirect_split_compute(
        shader: Arc<Shader>,
        chosen_plan: Plan,
        group_base: (u32, u32),
    ) -> Self {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::core::s;

        let device = &crate::host::host().expect("D3D12 host device").device;
        let hlsl = "cbuffer B : register(b0) { uint4 g; }; StructuredBuffer<uint> t : register(t0); [numthreads(1,1,1)] void main() {}";
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: static strings live through the call; out blobs owned.
        unsafe {
            D3DCompile(
                hlsl.as_ptr().cast(),
                hlsl.len(),
                s!("test_split_cs"),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
            .expect("compile test compute shader");
        }
        let code = code.expect("compiled shader blob");
        // bind_stage_root_views sends SLOT_TABLES via SetComputeRootDescriptorTable.
        let table_range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            ..Default::default()
        };
        let parameters = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 4,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &table_range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let descriptor = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: parameters.len() as u32,
            pParameters: parameters.as_ptr(),
            ..Default::default()
        };
        let mut blob: Option<ID3DBlob> = None;
        // SAFETY: valid root signature descriptor and compiled bytecode.
        let (root, pipeline_state) = unsafe {
            D3D12SerializeRootSignature(&descriptor, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .expect("serialize root sig");
            let blob = blob.expect("serialized root sig");
            let root_bytes =
                slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device
                .CreateRootSignature(0, root_bytes)
                .expect("create root sig");
            let cs_bytes =
                slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
            let pipeline_state: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: cs_bytes.as_ptr().cast(),
                        BytecodeLength: cs_bytes.len(),
                    },
                    ..Default::default()
                })
                .expect("create compute PSO");
            (root, pipeline_state)
        };
        let stage = Stage {
            shader: shader.clone(),
            user_data: Some((group_base.0, 4)),
            const_user_data: Vec::new(),
            root_cbvs: Vec::new(),
            flat_tables: Vec::new(),
            promo_cbvs: Vec::new(),
            static_views: Vec::new(),
            static_views_param: None,
            promo_window: false,
            canon_unused_cbvs: Vec::new(),
            root_srvs: vec![(velo_shader::emit::SLOT_TABLES, 1)],
            root_uavs: Vec::new(),
            walks_listed: false,
            heap_structures: false,
            quad: false,
            layer_constants: None,
            nvapi_extn_param: None,
            fallback: false,
            specialized: None,
            plan: chosen_plan,
        };
        HostPipeline {
            uber: None,
            sibling: None,
            gfx_canon: false,
            t4_shader_facts: Default::default(),
            depth_bias: None,
            _shared_shadow: None,
            compute: true,
            mesh: false,
            pso: pipeline_state,
            root,
            stages: vec![stage],
            name: Arc::from(format!("test-{}", shader.hash)),
            slots: 0,
            inputs: Vec::new(),
            rects: RectMode::None,
            rect_draw_param: None,
            rect_mesh_sig: None,
            state: String::new(),
            samples: 1,
            sample_mask: u32::MAX,
            group_base: Some(group_base),
            indirect_split: Some(group_base),
            fast_bind_const_only: true,
            quad_stage: false,
            exposure_wait: false,
            static_data_params: 0,
            rtas_params: 0,
            vignette_cb: None,
            card_name: OnceLock::new(),
        }
    }
}

#[cfg(test)]
mod native_rt_hardware {
    use super::*;

    #[test]
    #[ignore = "requires native NVIDIA D3D12 and VELO_RT_TEST_CORPUS"]
    fn native_rt_position_psos() {
        crate::shader_replace::open().unwrap();
        let host = host().expect("D3D12 host");
        crate::nvapi::qualify_rt_positions();
        assert!(
            velo_shader::emit::sites::nvapi_op98(),
            "candidate and committed boot readbacks must match"
        );
        eprintln!("NVAPI u0 space99 op97/op98 boot readback passed");
        let folder = std::path::PathBuf::from(std::env::var_os("VELO_RT_TEST_CORPUS").unwrap());
        let views: u32 = std::env::var("VELO_RT_TEST_VIEWS")
            .unwrap()
            .parse()
            .unwrap();
        crate::descriptor::host::probe_view_limit();
        velo_shader::emit::set_view_heap_limit(views - 1);
        velo_shader::emit::set_view_title_limit(views - (2 + (1 << 17) + (1 << 18)));
        for digest in [
            "08e50a381bf0a55d",
            "0fa0a1fcb90a8d21",
            "41d9434155880e8a",
            "381ef16494cc782d",
            "6d7fe7745ab9c6d8",
            "8e5d070d8d4793ea",
        ] {
            let raw_bytes = std::fs::read(folder.join(format!("{digest}.dxbc"))).unwrap();
            let shader = super::super::shader("compute", &raw_bytes);
            let pipeline = HostPipeline::new(std::slice::from_ref(&shader), None, false)
                .expect("native compute PSO");
            assert_eq!(velo_shader::emit::view_heap_limit(), views - 1);
            let stage = &pipeline.stages[0];
            let code = stage.translated().dxil_bytes(&shader).unwrap();
            assert!(velo_shader::emit::uses_nvapi_op98(&code));
            assert!(!stage.translated().replaced);
            let parameter = stage.nvapi_extn_param.expect("extension root parameter");
            eprintln!(
                "PSO {digest} views={views} root={parameter} dxil={}",
                blake3::hash(&code)
            );
        }
        unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
    }
}

#[cfg(test)]
mod rr_strip_hardware {
    use super::*;
    use velo_shader::emit::{RrRtBlend, RrStrip};
    use windows::core::Interface;

    #[test]
    #[ignore = "requires native NVIDIA D3D12 and VELO_RR_TEST_CORPUS"]
    fn rr_strip_sibling_psos_and_live_binding() {
        crate::shader_replace::open().unwrap();
        let host = host().expect("D3D12 host");
        let folder = std::path::PathBuf::from(std::env::var_os("VELO_RR_TEST_CORPUS").unwrap());
        let blend = super::super::rr_rt_blend();
        let expect_siblings = blend != RrRtBlend::Off;
        let views: u32 = std::env::var("VELO_RT_TEST_VIEWS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(1_000_000);
        crate::descriptor::host::probe_view_limit();
        velo_shader::emit::set_view_heap_limit(views - 1);
        velo_shader::emit::set_view_title_limit(views - (2 + (1 << 17) + (1 << 18)));

        let cases = [
            ("71883e40620a567a", true, true),   // RT_OPAQUE_TEMPORAL_RESOLVE
            ("63381c3250b287fa", true, false),  // RT_OPAQUE_SPATIAL_FILTER_STD
            ("ff6fdf23ce0b9048", true, false),  // RT_OPAQUE_SPATIAL_FILTER
            ("34992f2b65a789a5", false, false), // Alpha resolve (must stay stock-only)
        ];
        let mut sibling_count = 0usize;
        for (digest, is_target, is_temporal) in cases {
            let raw_bytes = std::fs::read(folder.join(format!("{digest}.dxbc"))).unwrap();
            let shader = super::super::shader("compute", &raw_bytes);
            let pipeline = HostPipeline::new(std::slice::from_ref(&shader), None, false)
                .expect("RR compute PSO");
            let stock_raw = pipeline.pso.as_raw();
            if is_target && expect_siblings {
                let Some(Sibling::Strip(sibling)) = pipeline.sibling.as_ref() else {
                    panic!("{digest}: expected compiled RR strip sibling PSO under {blend:?}");
                };
                let sib_raw = sibling.pso.as_raw();
                assert_ne!(
                    sib_raw, stock_raw,
                    "{digest}: sibling PSO must be distinct from stock PSO"
                );
                if is_temporal {
                    assert!(
                        matches!(sibling.strip, RrStrip::Temporal(_)),
                        "{digest}: expected Temporal strip"
                    );
                } else {
                    assert_eq!(
                        sibling.strip,
                        RrStrip::Spatial,
                        "{digest}: expected Spatial strip"
                    );
                }
                // Live per-dispatch binding matrix:
                assert_eq!(
                    pipeline
                        .bound_pso(crate::rrraw::state::Token::STOCK)
                        .as_raw(),
                    stock_raw,
                    "{digest}: stock bound when RR inactive"
                );
                assert_eq!(
                    pipeline.bound_pso_for(blend, false, false).as_raw(),
                    stock_raw
                );
                assert_eq!(
                    pipeline.bound_pso_for(blend, false, true).as_raw(),
                    stock_raw
                );
                let want_half = if is_temporal || blend == RrRtBlend::Raw {
                    sib_raw
                } else {
                    stock_raw
                };
                assert_eq!(
                    pipeline.bound_pso_for(blend, true, false).as_raw(),
                    want_half
                );
                assert_eq!(pipeline.bound_pso_for(blend, true, true).as_raw(), sib_raw);
                assert_eq!(
                    pipeline.bound_pso_for(RrRtBlend::Off, true, true).as_raw(),
                    stock_raw
                );
                sibling_count += 1;
                eprintln!(
                    "RR_STRIP_PSO {digest} blend={blend:?} strip={:?} stock={stock_raw:?} sibling={sib_raw:?}",
                    sibling.strip
                );
            } else {
                assert!(
                    pipeline.sibling.is_none(),
                    "{digest}: unexpected RR strip sibling under {blend:?}"
                );
                assert_eq!(
                    pipeline.bound_pso_for(blend, true, true).as_raw(),
                    stock_raw
                );
                eprintln!("RR_STRIP_PSO {digest} blend={blend:?} strip=None stock={stock_raw:?}");
            }
        }
        let expected_siblings = if expect_siblings { 3 } else { 0 };
        assert_eq!(sibling_count, expected_siblings);
        eprintln!("RR_STRIP_HW_OK blend={blend:?} siblings={sibling_count}");
        // SAFETY: live device handle.
        unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
    }
}

#[cfg(test)]
mod rr_raw_slot_tests {
    use super::{KeepSlots, RAW_KEEP_SLOTS, RawDispatch, raw_bound_key, raw_dispatch, raw_key};
    use crate::rrraw::state::{CULL, Knobs, MATERIAL, OPAQUE, Refusal, Token, WATER, WATER_SSR};

    fn token(raw_value: bool, keep: u16) -> Token {
        Token {
            title_frame: 7,
            serial: 3,
            raw: raw_value,
            issued: true,
            knobs: Knobs {
                keep,
                ..Knobs::BOOT
            },
        }
    }

    #[test]
    fn rr_raw_only_the_cull_is_keyed_by_the_keep_mask() {
        assert_eq!(raw_key(CULL, 0x444), 0x444);
        assert_eq!(raw_key(CULL, 0x244), 0x244);
        for program in [OPAQUE, WATER, WATER_SSR, MATERIAL] {
            assert_eq!(
                raw_key(program, 0x444),
                raw_key(program, 0x244),
                "{program:016x}"
            );
        }
    }

    #[test]
    fn rr_raw_stock_token_selects_no_sibling() {
        for program in [OPAQUE, WATER, WATER_SSR, CULL, MATERIAL] {
            assert_eq!(raw_bound_key(program, Token::STOCK), None, "{program:016x}");
            assert_eq!(
                raw_bound_key(program, token(false, 0x244)),
                None,
                "{program:016x}"
            );
            assert_eq!(
                raw_bound_key(program, token(true, 0x244)),
                Some(raw_key(program, 0x244)),
                "{program:016x}"
            );
        }
    }

    #[test]
    fn rr_raw_keep_slots_hold_one_program_per_mask_and_make_each_once() {
        let slots = KeepSlots::<u32>::new();
        assert_eq!(slots.made(0x444), None);
        assert_eq!(slots.fill(0x444, || Ok(1)), Some(Ok(())));
        assert_eq!(slots.fill(0x244, || Ok(2)), Some(Ok(())));
        assert_eq!(slots.made(0x444), Some(&1));
        assert_eq!(slots.made(0x244), Some(&2));
        assert_eq!(slots.made(0x144), None);
        assert_eq!(
            slots.fill(0x444, || panic!(
                "a mask that has its program is not made again"
            )),
            None
        );
        assert_eq!(slots.made(0x444), Some(&1));
    }

    #[test]
    fn rr_raw_refused_mask_stays_refused_and_binds_nothing() {
        let slots = KeepSlots::<u32>::new();
        assert_eq!(
            slots.fill(0x744, || Err(Refusal::Abi("user_data"))),
            Some(Err(Refusal::Abi("user_data")))
        );
        assert_eq!(slots.made(0x744), None);
        assert_eq!(
            slots.fill(0x744, || panic!("a refused mask is not tried again")),
            None
        );
        assert_eq!(slots.fill(0x444, || Ok(1)), Some(Ok(())));
        assert_eq!(slots.made(0x444), Some(&1));
    }

    #[test]
    fn rr_raw_keep_slot_is_reserved_before_its_program_is_made_and_only_the_maker_reports() {
        let slots = std::sync::Arc::new(KeepSlots::<u32>::new());
        let (entered, has_entered) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let first = {
            let slots = slots.clone();
            std::thread::spawn(move || {
                slots.fill(0x244, || {
                    entered.send(()).unwrap();
                    released.recv().unwrap();
                    Ok(1)
                })
            })
        };
        has_entered.recv().unwrap();
        assert_eq!(
            slots.made(0x244),
            None,
            "a reserved mask binds nothing until its program is published"
        );
        assert_eq!(
            slots.fill(0x444, || Ok(2)),
            Some(Ok(())),
            "another mask takes the next slot meanwhile"
        );
        let (started, has_started) = std::sync::mpsc::channel();
        let second = {
            let slots = slots.clone();
            std::thread::spawn(move || {
                started.send(()).unwrap();
                slots.fill(0x244, || {
                    panic!("a reserved mask is not made a second time")
                })
            })
        };
        has_started.recv().unwrap();
        release.send(()).unwrap();
        assert_eq!(
            first.join().unwrap(),
            Some(Ok(())),
            "the maker reports what it published"
        );
        assert_eq!(
            second.join().unwrap(),
            None,
            "the caller that found the mask reserved reports nothing"
        );
        assert_eq!((slots.made(0x244), slots.made(0x444)), (Some(&1), Some(&2)));
    }

    #[test]
    fn rr_raw_dispatch_under_a_raw_token_without_a_published_sibling_is_absent() {
        let raw_value = token(true, 0x244);
        let bound = |slots: &KeepSlots<u32>, token: Token| {
            raw_dispatch(
                token,
                raw_bound_key(CULL, token)
                    .and_then(|lookup_key| slots.made(lookup_key))
                    .is_some(),
            )
        };
        let slots = KeepSlots::<u32>::new();
        assert_eq!(
            bound(&slots, raw_value),
            RawDispatch::Absent,
            "a mask nobody made"
        );
        assert_eq!(
            slots.fill(0x244, || Err(Refusal::PsoRefused)),
            Some(Err(Refusal::PsoRefused))
        );
        assert_eq!(
            bound(&slots, raw_value),
            RawDispatch::Absent,
            "a refused mask"
        );
        let full = KeepSlots::<u32>::new();
        for bit_mask in 0..RAW_KEEP_SLOTS as u16 {
            full.fill(bit_mask, || Ok(0));
        }
        assert_eq!(full.fill(0x244, || Ok(1)), Some(Err(Refusal::NoSlot)));
        assert_eq!(
            bound(&full, raw_value),
            RawDispatch::Absent,
            "a mask past the last slot"
        );
        let created = KeepSlots::<u32>::new();
        created.fill(0x244, || Ok(1));
        assert_eq!(
            bound(&created, raw_value),
            RawDispatch::Sibling,
            "the control: a published mask binds"
        );
        assert_eq!(
            bound(&created, token(false, 0x244)),
            RawDispatch::Stock,
            "a stock token is not absent and binds no sibling"
        );
        assert_eq!(bound(&created, Token::STOCK), RawDispatch::Stock);
    }

    #[test]
    fn rr_raw_mask_past_the_last_slot_is_refused_without_being_made() {
        let slots = KeepSlots::<u32>::new();
        for bit_mask in 0..RAW_KEEP_SLOTS as u16 {
            assert_eq!(
                slots.fill(bit_mask, || Ok(u32::from(bit_mask))),
                Some(Ok(()))
            );
        }
        assert_eq!(
            slots.fill(0x444, || panic!("no slot is left to hold it")),
            Some(Err(Refusal::NoSlot))
        );
        assert_eq!(slots.made(0x444), None);
        assert_eq!(slots.made(1), Some(&1));
    }
}

#[cfg(test)]
mod static_param_mask_tests {
    use super::*;

    #[test]
    fn static_param_masks_cover_rs11_range_defaults_and_explicit_flags() {
        let mut masks = ParamMasks::default();
        for category in [
            D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
        ] {
            masks.table(0, category, D3D12_DESCRIPTOR_RANGE_FLAG_NONE);
            masks.table(
                1,
                category,
                D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE,
            );
            masks.table(2, category, D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE);
            masks.table(
                3,
                category,
                D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
            );
            masks.table(4, category, D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC);
            assert_eq!(masks.data, 0b11011);
            masks = ParamMasks::default();
        }
        let uav = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
        masks.table(0, uav, D3D12_DESCRIPTOR_RANGE_FLAG_NONE);
        masks.table(1, uav, D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE);
        masks.table(2, uav, D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC);
        masks.table(
            3,
            uav,
            D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
        );
        masks.table(
            4,
            D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER,
            D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE,
        );
        assert_eq!((masks.data, masks.rtas), (0b01100, 0));
    }

    #[test]
    fn static_param_masks_cover_root_descriptors_and_never_wrap_oversized_indices() {
        let mut masks = ParamMasks::default();
        masks.root_descriptor(
            0,
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
        );
        masks.root_descriptor(
            1,
            D3D12_ROOT_PARAMETER_TYPE_SRV,
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
        );
        masks.root_descriptor(
            2,
            D3D12_ROOT_PARAMETER_TYPE_SRV,
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
        );
        masks.root_descriptor(
            3,
            D3D12_ROOT_PARAMETER_TYPE_UAV,
            D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
        );
        masks.root_descriptor(
            4,
            D3D12_ROOT_PARAMETER_TYPE_UAV,
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC,
        );
        assert_eq!((masks.data, masks.rtas), (0b10101, 0));

        let mut wrap = ParamMasks::default();
        wrap.mark(63, true);
        wrap.mark(64, true);
        wrap.mark_rtas(64);
        wrap.mark(u32::MAX, false);
        assert_eq!((wrap.data, wrap.rtas), (1 << 63, 1 << 63));
    }
}

#[cfg(test)]
#[path = "rect_hw_test.rs"]
mod rect_hw_test;
