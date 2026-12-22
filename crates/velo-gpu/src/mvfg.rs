//! The layer's own frame generation from the title's motion vectors and depth: the third of [`crate::dlssfg`]'s
//! generators, beside NVIDIA's and AMD's. It needs neither vendor's runtime, so it runs on any card, and it generates
//! one to five frames to each of the title's (2x to 6x).
//!
//! Ported from the frame generator written for the PS5 version of the same title (`mvfg.hlsl` says where from). Its
//! rules were tuned there against real frames: B's texels are carried to the time being generated (the nearest wins a
//! place), the gaps that leaves get their motion from a pyramid fill checked against A's own motion, and each pixel of
//! the generated frame is taken from A and B where both see it, from the one that does where only one does, and from
//! the same place in both where the title's motion does not describe what is shown (shading that stays in place on
//! screen, text outside the interface plane).
//!
//! It is given what FSR's generation is given ([`Frame`]) and keeps the rest itself: the frame before's picture,
//! depth and motion vectors, copied at the end of each generation into textures of its own. The first frame after it
//! is made, or after a reset, has no frame before: the generated frames are the title's picture.
//!
//! The passes are recorded on [`crate::dlssfg`]'s list, with a root signature, pipelines and a shader-visible heap of
//! their own; the shaders are compiled by `D3DCompile` when the first context is made (`crate::host::compile`,
//! cs_5_1). A failure there makes no context, and [`crate::dlssfg`] says why.
//!
//! [`interface`] is a pass of the same shader for any generator given the title's picture without its interface
//! ([`crate::hudless`]): it puts the interface back, unmoved, over the frames generated from such pictures.

use crate::host;
use crate::hostmem;
use crate::hostmem::Pool;
use crate::residency;
use crate::residency::Priority;
use std::env;
use std::mem;
use std::mem::ManuallyDrop;
use std::slice;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use windows::Win32;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::transition;

const SOURCE: &str = include_str!("mvfg.hlsl");

/// The most frames generated to one of the title's.
pub(crate) const MOST: u32 = 5;

/// Pyramid levels below the render size (7 textures in all).
const LEVELS: usize = 6;

/// Descriptors in one generated frame's table: t0-t5, then u0 (dilated motion), u1 (keys), u2-u8 (the levels),
/// u9 (the output).
const TABLE: u32 = 16;
const SRVS: u32 = 6;

/// Tables in our heap, used as a ring: each lasts until its list has run.
const TABLES: u32 = 96;

/// The constants' 32-bit values (`Constants` in the shader).
const CONSTANTS: u32 = 16;

/// The passes, by the shader's PASS number.
const CLEAR: usize = 0;
const PREP: usize = 1;
const KEYS: usize = 2;
const SCATTER: usize = 3;
const DOWN: usize = 4;
const UP: usize = 5;
const RESOLVE: usize = 6;
const INTERFACE: usize = 7;
const PASSES: usize = 8;

// The shader's flags.
const F_DEPTH_INVERTED: u32 = 1;
const F_HDR: u32 = 2;
const F_SHOW_B: u32 = 4;

/// The rules turned off for comparing, as the shader's flag bits: `VELO_MVFG_OFF`, names separated by commas
/// (nogap, noedge, noshade, nocore, noboth, nofringe), and `mvflip` for vectors that point the other way.
fn switches() -> u32 {
    static FLAGS: OnceLock<u32> = OnceLock::new();
    *FLAGS.get_or_init(|| {
        let Ok(list) = env::var("VELO_MVFG_OFF") else {
            return 0;
        };
        let mut flags = 0;
        for name in list.split(',').map(str::trim) {
            flags |= match name {
                "nogap" => 8,
                "noedge" => 16,
                "noshade" => 32,
                "nocore" => 64,
                "noboth" => 128,
                "mvflip" => 256,
                "nofringe" => 0x8000_0000,
                _ => 0,
            };
        }
        if flags != 0 {
            tracing::info!(
                flags = format_args!("{flags:#x}"),
                "MVFG frame generation: rules off by VELO_MVFG_OFF={list}"
            );
        }
        flags
    })
}

/// `Constants` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    rsz: [u32; 2],
    rsz_a: [u32; 2],
    osz: [u32; 2],
    vscale: [f32; 2],
    vscale_a: [f32; 2],
    t: f32,
    level: u32,
    flags: u32,
    near: f32,
    far: f32,
    pad: u32,
}
const _: () = assert!(size_of::<Constants>() == CONSTANTS as usize * 4);

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// Our copies of the frame's depth and motion vectors, in the state of a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated ones' textures, in the state of unordered access.
    /// Each is left as it was.
    pub picture: &'a ID3D12Resource,
    pub outputs: &'a [ID3D12Resource],
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    /// The part of the depth and motion vectors in use, and the vectors' scale to its pixels.
    pub render: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// The two plane distances, in the title's order.
    pub planes: [f32; 2],
    pub depth_inverted: bool,
    pub reset: bool,
}

/// The root signature, the pipelines and the heap, made once for the run.
struct Shared {
    root: ID3D12RootSignature,
    pipelines: Vec<ID3D12PipelineState>,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    SHARED
        .get_or_init(|| Shared::new(device))
        .as_ref()
        .map_err(Clone::clone)
}

impl Shared {
    fn new(device: &ID3D12Device) -> Result<Shared, String> {
        let span = |category, total, location| D3D12_DESCRIPTOR_RANGE {
            RangeType: category,
            NumDescriptors: total,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: location,
        };
        let spans = [
            span(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, SRVS, 0),
            span(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, TABLE - SRVS, SRVS),
        ];
        let parameters = [
            host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: spans.len() as u32,
                        pDescriptorRanges: spans.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let descriptor = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: parameters.len() as u32,
            pParameters: parameters.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let category = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: the description points at the live parameters, ranges and sampler; the blob's bytes are used
        // before it is dropped; plain heap creation and queries.
        let (root, views) = unsafe {
            let mut blob: Option<Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&descriptor, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|error| format!("its root signature ({error})"))?;
            let blob = blob.ok_or("its root signature (no blob)")?;
            let raw_bytes =
                slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device
                .CreateRootSignature(0, raw_bytes)
                .map_err(|error| format!("its root signature ({error})"))?;
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: category,
                    NumDescriptors: TABLE * TABLES,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|error| format!("its heap ({error})"))?;
            (root, views)
        };
        let started = Instant::now();
        let mut pipelines = Vec::with_capacity(PASSES);
        for pass in 0..PASSES {
            let source = format!("#define PASS {pass}\n{SOURCE}");
            let code = host::compile(
                &source,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
            )
            .map_err(|error| format!("its pass {pass} did not compile ({error})"))?;
            // SAFETY: the description points at the live code and root signature through the call.
            let pipeline_state = unsafe {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
            }
            .map_err(|error| format!("its pass {pass}'s pipeline ({error})"))?;
            pipelines.push(pipeline_state);
        }
        tracing::info!(
            ms = started.elapsed().as_millis() as u64,
            "MVFG frame generation: {PASSES} passes compiled"
        );
        // SAFETY: plain queries of a live heap and device.
        unsafe {
            Ok(Shared {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(category),
                views,
                root,
                pipelines,
                next: AtomicU32::new(0),
            })
        }
    }
}

/// The frame before: our copies of its picture, depth and motion vectors, the part of the latter in use and their
/// scale; `valid` once a generation has copied them.
struct History {
    picture: ID3D12Resource,
    depth: Option<ID3D12Resource>,
    vectors: Option<ID3D12Resource>,
    render: [u32; 2],
    vectors_scale: [f32; 2],
    valid: bool,
}

/// A frame generation context: for pictures of one size and format, and inputs of one render size at most.
pub(crate) struct Context {
    size: [u32; 2],
    format: DXGI_FORMAT,
    render: [u32; 2],
    dilated: ID3D12Resource,
    keys: ID3D12Resource,
    levels: Vec<ID3D12Resource>,
    level_size: Vec<[u32; 2]>,
    history: Mutex<History>,
    /// The card memory it took, in bytes.
    pub(crate) memory: u64,
    history_memory: AtomicU64,
    replaced: Mutex<Vec<ID3D12Resource>>,
}

// SAFETY: D3D12 objects are free-threaded; the history is behind its lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

fn heap_default() -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    }
}

fn make_resource(
    descriptor: &D3D12_RESOURCE_DESC,
    current_state: D3D12_RESOURCE_STATES,
    contents: &str,
) -> Result<ID3D12Resource, String> {
    make_counted(descriptor, current_state, contents).map(|(created, _)| created)
}

fn make_counted(
    descriptor: &D3D12_RESOURCE_DESC,
    current_state: D3D12_RESOURCE_STATES,
    contents: &str,
) -> Result<(ID3D12Resource, u64), String> {
    let host = host::host().ok_or("no host device")?;
    let heap = heap_default();
    let mut created: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a resource.
    let raw_bytes = unsafe {
        host.device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                descriptor,
                current_state,
                None,
                &mut created,
            )
            .map_err(|error| format!("{contents} could not be made ({error})"))?;
        host.device
            .GetResourceAllocationInfo(0, &[*descriptor])
            .SizeInBytes
    };
    let created = created.ok_or_else(|| format!("{contents} could not be made"))?;
    hostmem::committed(Pool::FrameGen, &heap, &created);
    residency::set_resource(&host.device, &created, Priority::Critical);
    Ok((created, raw_bytes))
}

fn copied_whole(descriptor: &D3D12_RESOURCE_DESC) -> bool {
    descriptor.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || descriptor.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 != 0
        || descriptor.SampleDesc.Count > 1
        || descriptor.MipLevels != 1
        || descriptor.DepthOrArraySize != 1
}

fn history_depth_desc(mut descriptor: D3D12_RESOURCE_DESC, grid: [u32; 2]) -> D3D12_RESOURCE_DESC {
    if !copied_whole(&descriptor) {
        descriptor.Width = descriptor.Width.min(u64::from(grid[0].max(1)));
        descriptor.Height = descriptor.Height.min(grid[1].max(1));
    }
    descriptor
}

fn same_extent(descriptor: &D3D12_RESOURCE_DESC, this_descriptor: &D3D12_RESOURCE_DESC) -> bool {
    (descriptor.Width, descriptor.Height, descriptor.Format)
        == (
            this_descriptor.Width,
            this_descriptor.Height,
            this_descriptor.Format,
        )
}

fn texture_desc(
    size: [u32; 2],
    format: DXGI_FORMAT,
    flag_bits: D3D12_RESOURCE_FLAGS,
) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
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

/// The state our history copies rest in: a shader's read outside the pixel stage, as the inputs.
const HISTORY_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// A format a shader can read a texture of `format` through: depth formats and typeless ones by their data.
pub(crate) fn read_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS => {
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        }
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS => {
            DXGI_FORMAT_R24_UNORM_X8_TYPELESS
        }
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_UNORM,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        another => another,
    }
}

/// A format the generated pictures can be written through (no sRGB storage).
fn write_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match read_format(format) {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        another => another,
    }
}

impl Context {
    /// A context for pictures of `size` and `format`, from inputs of `render` at most.
    pub(crate) fn make(
        size: [u32; 2],
        format: DXGI_FORMAT,
        render: [u32; 2],
    ) -> Result<Context, String> {
        let host = host::host().ok_or("no host device")?;
        shared(&host.device)?;
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let current_state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dilated = make_resource(
            &texture_desc(render, DXGI_FORMAT_R16G16B16A16_FLOAT, uav),
            current_state,
            "the dilated motion",
        )?;
        let elements = u64::from(render[0].max(1)) * u64::from(render[1].max(1));
        let keys_descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: elements * 4,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: uav,
            ..Default::default()
        };
        let keys = make_resource(&keys_descriptor, current_state, "the scatter keys")?;
        let mut levels = Vec::with_capacity(LEVELS + 1);
        let mut level_size = Vec::with_capacity(LEVELS + 1);
        let mut this_render = render;
        for index in 0..=LEVELS {
            if index > 0 {
                this_render = [
                    this_render[0].div_ceil(2).max(1),
                    this_render[1].div_ceil(2).max(1),
                ];
            }
            levels.push(make_resource(
                &texture_desc(this_render, DXGI_FORMAT_R16G16B16A16_FLOAT, uav),
                current_state,
                "a motion level",
            )?);
            level_size.push(this_render);
        }
        let picture = make_resource(
            &texture_desc(size, format, D3D12_RESOURCE_FLAG_NONE),
            HISTORY_REST,
            "the picture before",
        )?;
        let memory = 8 * u64::from(render[0]) * u64::from(render[1]) * 2
            + elements * 4
            + 4 * u64::from(size[0]) * u64::from(size[1]);
        Ok(Context {
            size,
            format,
            render,
            dilated,
            keys,
            levels,
            level_size,
            history: Mutex::new(History {
                picture,
                depth: None,
                vectors: None,
                render: [0, 0],
                vectors_scale: [0.0, 0.0],
                valid: false,
            }),
            memory,
            history_memory: AtomicU64::new(0),
            replaced: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn history_memory(&self) -> u64 {
        self.history_memory.load(Relaxed)
    }

    pub(crate) fn take_replaced(&self) -> Vec<ID3D12Resource> {
        mem::take(
            &mut *self
                .replaced
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }

    /// Records the generation of `f.outputs.len()` frames between the frame before and `f`'s picture on `list`,
    /// at even steps; Err: what failed.
    pub(crate) fn generate(
        &self,
        list: &ID3D12GraphicsCommandList,
        this_frame: &Frame,
    ) -> Result<(), String> {
        let host = host::host().ok_or("no host device")?;
        let device = &host.device;
        let shared = shared(device)?;
        if this_frame.size != self.size
            || this_frame.format != self.format
            || this_frame.render[0] > self.render[0]
            || this_frame.render[1] > self.render[1]
        {
            return Err(format!(
                "the frame ({}x{} format {}, render {}x{}) does not fit the context",
                this_frame.size[0],
                this_frame.size[1],
                this_frame.format.0,
                this_frame.render[0],
                this_frame.render[1]
            ));
        }
        let total = this_frame.outputs.len().min(MOST as usize);
        if total == 0 {
            return Ok(());
        }
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // Our copies of the frame's depth and motion vectors for the next generation: like the inputs, made again
        // when theirs change.
        let like = |this_resource: &ID3D12Resource| {
            // SAFETY: a live resource.
            let mut d = unsafe { this_resource.GetDesc() };
            d.Alignment = 0;
            d.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
            d
        };
        let fits = |ours: &Option<ID3D12Resource>, descriptor: &D3D12_RESOURCE_DESC| {
            ours.as_ref().is_some_and(|this_ours| {
                // SAFETY: live resources.
                let a = unsafe { this_ours.GetDesc() };
                same_extent(&a, descriptor)
            })
        };
        let depth_want = history_depth_desc(like(this_frame.depth), self.render);
        let vectors_want = like(this_frame.vectors);
        if !fits(&history.depth, &depth_want) || !fits(&history.vectors, &vectors_want) {
            let (depth, depth_bytes) = make_counted(&depth_want, HISTORY_REST, "the depth before")?;
            let (vectors, vectors_bytes) =
                make_counted(&vectors_want, HISTORY_REST, "the motion vectors before")?;
            let mut replaced = self
                .replaced
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            replaced.extend(history.depth.replace(depth));
            replaced.extend(history.vectors.replace(vectors));
            drop(replaced);
            self.history_memory
                .store(depth_bytes + vectors_bytes, Relaxed);
            tracing::debug!(
                width = depth_want.Width,
                height = depth_want.Height,
                cut = !copied_whole(&depth_want),
                history_memory_mb = (depth_bytes + vectors_bytes) / (1 << 20),
                card_memory_mb = (self.memory + depth_bytes + vectors_bytes) / (1 << 20),
                "frame generation: history copies made again"
            );
            history.valid = false;
        }
        let (Some(depth_a), Some(vectors_a)) = (history.depth.clone(), history.vectors.clone())
        else {
            return Err("no copies of the frame before".to_owned());
        };
        let show_b = !history.valid || this_frame.reset;
        let mut flag_bits = switches();
        if this_frame.depth_inverted {
            flag_bits |= F_DEPTH_INVERTED;
        }
        if read_format(this_frame.format) == DXGI_FORMAT_R16G16B16A16_FLOAT {
            flag_bits |= F_HDR;
        }
        if show_b {
            flag_bits |= F_SHOW_B;
        }
        let a_render = if history.valid {
            history.render
        } else {
            this_frame.render
        };
        let a_scale = if history.valid {
            history.vectors_scale
        } else {
            this_frame.vectors_scale
        };
        let constants = Constants {
            rsz: [this_frame.render[0].max(1), this_frame.render[1].max(1)],
            rsz_a: [a_render[0].max(1), a_render[1].max(1)],
            osz: this_frame.size,
            vscale: this_frame.vectors_scale,
            vscale_a: a_scale,
            t: 0.5,
            level: 0,
            flags: flag_bits,
            near: this_frame.planes[0],
            far: this_frame.planes[1],
            pad: 0,
        };

        // The tables: one per generated frame, alike but for the output.
        let first = shared.next.fetch_add(total as u32, Relaxed);
        let srv = |resource: &ID3D12Resource,
                   format: DXGI_FORMAT,
                   raw_handle: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let descriptor = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: read_format(format),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe { device.CreateShaderResourceView(resource, Some(&descriptor), raw_handle) };
        };
        let uav_texture = |resource: &ID3D12Resource,
                           format: DXGI_FORMAT,
                           raw_handle: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let descriptor = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV {
                        MipSlice: 0,
                        PlaneSlice: 0,
                    },
                },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe {
                device.CreateUnorderedAccessView(
                    resource,
                    None::<&ID3D12Resource>,
                    Some(&descriptor),
                    raw_handle,
                )
            };
        };
        let format_of = |this_resource: &ID3D12Resource| {
            // SAFETY: a live resource.
            unsafe { this_resource.GetDesc() }.Format
        };
        let mut tables = Vec::with_capacity(total);
        for index in 0..total {
            let slot = (first + index as u32) % TABLES * TABLE;
            let cpu = |location: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: shared.cpu + ((slot + location) * shared.step) as usize,
            };
            srv(&history.picture, this_frame.format, cpu(0));
            srv(this_frame.picture, this_frame.format, cpu(1));
            srv(this_frame.depth, format_of(this_frame.depth), cpu(2));
            srv(this_frame.vectors, format_of(this_frame.vectors), cpu(3));
            srv(&depth_a, format_of(&depth_a), cpu(4));
            srv(&vectors_a, format_of(&vectors_a), cpu(5));
            uav_texture(&self.dilated, DXGI_FORMAT_R16G16B16A16_FLOAT, cpu(6));
            let keys = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_UINT,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: self.render[0].max(1) * self.render[1].max(1),
                        ..Default::default()
                    },
                },
            };
            // SAFETY: a live buffer and a slot of our heap.
            unsafe {
                device.CreateUnorderedAccessView(
                    &self.keys,
                    None::<&ID3D12Resource>,
                    Some(&keys),
                    cpu(7),
                )
            };
            for (this_index, level) in self.levels.iter().enumerate() {
                uav_texture(
                    level,
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    cpu(8 + this_index as u32),
                );
            }
            uav_texture(
                &this_frame.outputs[index],
                write_format(this_frame.format),
                cpu(15),
            );
            tables.push(D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: shared.gpu + u64::from(slot * shared.step),
            });
        }

        let groups = |s: [u32; 2]| (s[0].div_ceil(8), s[1].div_ceil(8));
        let all_uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: ManuallyDrop::new(None),
                }),
            },
        };
        // SAFETY: an open list; our heap, root signature and pipelines, live for the run; tables written above;
        // resources that live at least as long as the list (the context's, kept by the caller until its lists have
        // run; the caller's inputs and pictures, likewise).
        unsafe {
            let dispatch = |pass: usize,
                            table: D3D12_GPU_DESCRIPTOR_HANDLE,
                            this_constants: &Constants,
                            size: [u32; 2]| {
                list.SetPipelineState(&shared.pipelines[pass]);
                list.SetComputeRoot32BitConstants(
                    0,
                    CONSTANTS,
                    (this_constants as *const Constants).cast(),
                    0,
                );
                list.SetComputeRootDescriptorTable(1, table);
                let (x, y) = groups(size);
                list.Dispatch(x, y, 1);
                list.ResourceBarrier(slice::from_ref(&all_uav));
            };
            list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
            list.SetComputeRootSignature(&shared.root);
            if !show_b {
                dispatch(PREP, tables[0], &constants, this_frame.render);
            }
            for (index, &table) in tables.iter().enumerate() {
                let mut this_constants = constants;
                this_constants.t = (index + 1) as f32 / (total + 1) as f32;
                if !show_b {
                    dispatch(CLEAR, table, &this_constants, this_frame.render);
                    dispatch(KEYS, table, &this_constants, this_frame.render);
                    dispatch(SCATTER, table, &this_constants, this_frame.render);
                    for this_index in 0..LEVELS {
                        this_constants.level = this_index as u32;
                        dispatch(
                            DOWN,
                            table,
                            &this_constants,
                            self.level_size[this_index + 1],
                        );
                    }
                    for this_index in (0..LEVELS).rev() {
                        this_constants.level = this_index as u32;
                        dispatch(UP, table, &this_constants, self.level_size[this_index]);
                    }
                    this_constants.level = 0;
                }
                dispatch(RESOLVE, table, &this_constants, this_frame.size);
            }
            // This frame becomes the frame before.
            let duplicate = |origin: &ID3D12Resource, destination: &ID3D12Resource| {
                list.ResourceBarrier(&[
                    transition(
                        origin,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    ),
                    transition(destination, HISTORY_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                list.CopyResource(destination, origin);
                list.ResourceBarrier(&[
                    transition(
                        origin,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    ),
                    transition(destination, D3D12_RESOURCE_STATE_COPY_DEST, HISTORY_REST),
                ]);
            };
            duplicate(this_frame.picture, &history.picture);
            if same_extent(&this_frame.depth.GetDesc(), &depth_want) {
                duplicate(this_frame.depth, &depth_a);
            } else {
                list.ResourceBarrier(&[
                    transition(
                        this_frame.depth,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    ),
                    transition(&depth_a, HISTORY_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                let destination = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: mem::transmute_copy(&depth_a),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                let origin = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: mem::transmute_copy(this_frame.depth),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                let grid = D3D12_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: depth_want.Width as u32,
                    bottom: depth_want.Height,
                    back: 1,
                };
                list.CopyTextureRegion(&destination, 0, 0, 0, &origin, Some(&grid));
                list.ResourceBarrier(&[
                    transition(
                        this_frame.depth,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    ),
                    transition(&depth_a, D3D12_RESOURCE_STATE_COPY_DEST, HISTORY_REST),
                ]);
            }
            duplicate(this_frame.vectors, &vectors_a);
        }
        history.render = this_frame.render;
        history.vectors_scale = this_frame.vectors_scale;
        history.valid = true;
        Ok(())
    }
}

/// Whether [`interface`] can run: its shader compiled (the first call compiles it).
pub(crate) fn interface_ready() -> bool {
    host::host().is_some_and(|host| shared(&host.device).is_ok())
}

/// Records on `list` the title's interface put back over `outputs`, frames generated from its pictures without it:
/// where `picture` (the title's) and `hudless` (the same before the interface was drawn, [`crate::hudless`]) differ,
/// `picture`'s, unmoved, so the interface does not move with the scene. `picture` and `hudless` of `size` and
/// `format`, in the state of a shader's read outside the pixel stage; the outputs in that of unordered access; each
/// left as it was. Err: what failed.
pub(crate) fn interface(
    list: &ID3D12GraphicsCommandList,
    picture: &ID3D12Resource,
    hudless: &ID3D12Resource,
    outputs: &[ID3D12Resource],
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> Result<(), String> {
    let host = host::host().ok_or("no host device")?;
    let device = &host.device;
    let shared = shared(device)?;
    // SAFETY: live resources.
    let (left, right) = unsafe { (picture.GetDesc(), hudless.GetDesc()) };
    if (left.Width, left.Height) != (right.Width, right.Height)
        || read_format(left.Format) != read_format(right.Format)
    {
        return Err(format!(
            "the picture ({}x{} format {}) and the one without the interface ({}x{} format {}) differ",
            left.Width, left.Height, left.Format.0, right.Width, right.Height, right.Format.0
        ));
    }
    if outputs.is_empty() {
        return Ok(());
    }
    let mut flag_bits = 0;
    if read_format(format) == DXGI_FORMAT_R16G16B16A16_FLOAT {
        flag_bits |= F_HDR;
    }
    let constants = Constants {
        osz: size,
        flags: flag_bits,
        ..Default::default()
    };
    // One table a frame: t0 the picture, t1 the one without the interface, u9 the frame; the pass reads no other.
    let first = shared.next.fetch_add(outputs.len() as u32, Relaxed);
    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: read_format(format),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                ..Default::default()
            },
        },
    };
    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: write_format(format),
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV {
                MipSlice: 0,
                PlaneSlice: 0,
            },
        },
    };
    let mut tables = Vec::with_capacity(outputs.len());
    for (index, output) in outputs.iter().enumerate() {
        let slot = (first + index as u32) % TABLES * TABLE;
        let cpu = |location: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: shared.cpu + ((slot + location) * shared.step) as usize,
        };
        // SAFETY: live resources and slots of our heap.
        unsafe {
            device.CreateShaderResourceView(picture, Some(&srv), cpu(0));
            device.CreateShaderResourceView(hudless, Some(&srv), cpu(1));
            device.CreateUnorderedAccessView(output, None::<&ID3D12Resource>, Some(&uav), cpu(15));
        }
        tables.push(D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: shared.gpu + u64::from(slot * shared.step),
        });
    }
    let all_uav = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: ManuallyDrop::new(None),
            }),
        },
    };
    // SAFETY: an open list; our heap, root signature and pipeline, live for the run; tables written above; the
    // caller's resources live until the list has run.
    unsafe {
        // (the generator's writes to the frames finished before they are read here)
        list.ResourceBarrier(slice::from_ref(&all_uav));
        list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
        list.SetComputeRootSignature(&shared.root);
        list.SetPipelineState(&shared.pipelines[INTERFACE]);
        list.SetComputeRoot32BitConstants(0, CONSTANTS, (&constants as *const Constants).cast(), 0);
        for table in tables {
            list.SetComputeRootDescriptorTable(1, table);
            list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        }
        list.ResourceBarrier(slice::from_ref(&all_uav));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_passes_compile() {
        for pass in 0..PASSES {
            let source = format!("#define PASS {pass}\n{SOURCE}");
            let code = crate::host::compile(
                &source,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
            )
            .unwrap_or_else(|error| panic!("mvfg pass {pass} failed to compile: {error}"));
            assert!(
                !code.is_empty(),
                "mvfg pass {pass} compiled to empty bytecode"
            );
        }
    }

    fn depth(width: u64, height: u32) -> D3D12_RESOURCE_DESC {
        texture_desc(
            [width as u32, height],
            DXGI_FORMAT_R32_FLOAT,
            D3D12_RESOURCE_FLAG_NONE,
        )
    }

    #[test]
    fn history_depth_is_cut_to_the_vector_grid() {
        let call_result = history_depth_desc(depth(3840, 2160), [1920, 1080]);
        assert_eq!(
            (call_result.Width, call_result.Height, call_result.Format),
            (1920, 1080, DXGI_FORMAT_R32_FLOAT)
        );
        let call_result = history_depth_desc(depth(3840, 2160), [3840, 1080]);
        assert_eq!((call_result.Width, call_result.Height), (3840, 1080));
    }

    #[test]
    fn history_depth_never_grows_past_its_source() {
        let call_result = history_depth_desc(depth(1280, 720), [1920, 1080]);
        assert_eq!((call_result.Width, call_result.Height), (1280, 720));
        let call_result = history_depth_desc(depth(1280, 720), [0, 0]);
        assert_eq!((call_result.Width, call_result.Height), (1, 1));
    }

    #[test]
    fn a_depth_that_must_be_copied_whole_keeps_its_size() {
        let mut stencil = depth(3840, 2160);
        stencil.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        let mut msaa = depth(3840, 2160);
        msaa.SampleDesc.Count = 4;
        let mut mips = depth(3840, 2160);
        mips.MipLevels = 0;
        let mut array = depth(3840, 2160);
        array.DepthOrArraySize = 2;
        for entire in [stencil, msaa, mips, array] {
            assert!(copied_whole(&entire));
            let call_result = history_depth_desc(entire, [1920, 1080]);
            assert_eq!((call_result.Width, call_result.Height), (3840, 2160));
        }
        assert!(!copied_whole(&depth(3840, 2160)));
    }

    #[test]
    fn extents_compare_size_and_format_only() {
        let depth_result = depth(1920, 1080);
        let mut second = depth_result;
        second.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        assert!(same_extent(&depth_result, &second));
        second.Height = 1079;
        assert!(!same_extent(&depth_result, &second));
        let mut this_depth_result = depth_result;
        this_depth_result.Format = DXGI_FORMAT_R16_UNORM;
        assert!(!same_extent(&depth_result, &this_depth_result));
    }
}
