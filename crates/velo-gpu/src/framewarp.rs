//! Late-latched camera reprojection on the host-paced swap chain.
mod ngx;
mod pose;

use crate::dlssfg;
use crate::dlssfg::PICTURE_REST;
use crate::host;
use crate::hostmem::Pool;
use crate::mvfg;
use std::env;
use std::fs;
use std::mem;
use std::mem::ManuallyDrop;
use std::path::MAIN_SEPARATOR_STR;
use std::path::Path;
use std::path::PathBuf;
use std::ptr;
use std::slice;
use std::sync::Once;
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
use windows::core::s;

use crate::dlssfg::View;
use crate::host::{Host, transition};

pub(crate) use pose::{Motion, Stamp};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Off,
    Native,
    Ngx,
}

fn parse_mode_with_alias(
    value: Option<&str>,
    alias: Option<&str>,
    reflex: Option<&str>,
    backend: Option<&str>,
) -> Mode {
    let chosen = value
        .filter(|this_value| !this_value.trim().is_empty())
        .or_else(|| alias.filter(|alia| !alia.trim().is_empty()))
        .or_else(|| {
            reflex
                .filter(|this_reflex| this_reflex.trim().eq_ignore_ascii_case("frame_warp"))
                .map(|_| "on")
        });
    parse_mode(chosen, backend)
}

fn parse_mode(value: Option<&str>, backend: Option<&str>) -> Mode {
    let value = value.map(|this_value| this_value.trim().to_ascii_lowercase());
    match value.as_deref() {
        Some("ngx") => Mode::Ngx,
        Some("1" | "on" | "true" | "native" | "yes" | "reflex2") => {
            if backend.is_some_and(|this_backend| this_backend.trim().eq_ignore_ascii_case("ngx")) {
                Mode::Ngx
            } else {
                Mode::Native
            }
        }
        _ => Mode::Off,
    }
}

fn parse_with_fg(value: Option<&str>) -> bool {
    value.is_none_or(|v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn parse_parallax(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

/// Whether 1st-person translational 4-pass forward-splat parallax is enabled
/// (`VELO_FRAME_WARP_PARALLAX`, default `0` / pure eye-rotation).
#[inline]
pub(crate) fn parallax_enabled() -> bool {
    static PARALLAX: OnceLock<bool> = OnceLock::new();
    *PARALLAX.get_or_init(|| parse_parallax(env::var("VELO_FRAME_WARP_PARALLAX").ok().as_deref()))
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let chosen_mode = parse_mode_with_alias(
            env::var("VELO_FRAME_WARP").ok().as_deref(),
            env::var("VELO_REFLEX2").ok().as_deref(),
            env::var("VELO_REFLEX").ok().as_deref(),
            env::var("VELO_FRAME_WARP_BACKEND").ok().as_deref(),
        );
        match chosen_mode {
            Mode::Off => {}
            Mode::Native => {
                tracing::info!(
                    with_fg = with_fg(),
                    "Reflex 2 Frame Warp (experimental): native host-paced backend enabled (Streamline/Skodar/XeSS-FG proxies disabled)"
                );
            }
            Mode::Ngx => {
                tracing::info!(
                    with_fg = with_fg(),
                    "Reflex 2 Frame Warp (experimental): NGX latewarp backend requested (falls back to native if nvngx_latewarp.dll is unavailable)"
                );
            }
        }
        chosen_mode
    })
}

/// Whether Frame Warp runs alongside native Frame Generation (`VELO_FRAME_WARP_WITH_FG`, default on).
#[inline]
pub fn with_fg() -> bool {
    static WITH_FG: OnceLock<bool> = OnceLock::new();
    *WITH_FG.get_or_init(|| parse_with_fg(env::var("VELO_FRAME_WARP_WITH_FG").ok().as_deref()))
}

/// Enabled once at startup. The disabled path does not read guest input or create GPU work.
#[inline]
pub fn wanted() -> bool {
    mode() != Mode::Off
}

const NGX_LATEWARP_DLL: &str = "nvngx_latewarp.dll";

fn dir_containing_latewarp(option: &Path) -> Option<PathBuf> {
    if option.is_file()
        && option
            .file_name()
            .is_some_and(|value| value.eq_ignore_ascii_case(NGX_LATEWARP_DLL))
    {
        return option.parent().map(Path::to_path_buf);
    }
    if option.join(NGX_LATEWARP_DLL).is_file() {
        return Some(option.to_path_buf());
    }
    None
}

fn resolve_ngx_dir_from(
    latewarp_environment: Option<&Path>,
    dlss_environment: Option<&Path>,
    executable_folder: Option<&Path>,
    program_data: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(p) = latewarp_environment.and_then(dir_containing_latewarp) {
        return Some(p);
    }
    if let Some(executable) = executable_folder {
        for relative in [
            "reflex2",
            "bin\\reflex2",
            "dlss",
            "bin\\dlss",
            "streamline",
            "bin\\streamline",
        ] {
            let folder = executable.join(relative.replace('\\', MAIN_SEPARATOR_STR));
            if let Some(located) = dir_containing_latewarp(&folder) {
                return Some(located);
            }
        }
        if let Some(p) = dlss_environment.and_then(dir_containing_latewarp) {
            return Some(p);
        }
        if let Some(located) = dir_containing_latewarp(executable) {
            return Some(located);
        }
    } else if let Some(p) = dlss_environment.and_then(dir_containing_latewarp) {
        return Some(p);
    }
    if let Some(pd) = program_data {
        let models = pd
            .join("NVIDIA")
            .join("NGX")
            .join("models")
            .join("latewarp");
        if let Some(located) = dir_containing_latewarp(&models) {
            return Some(located);
        }
        let versions = models.join("versions");
        if let Ok(entries) = fs::read_dir(&versions) {
            let mut folders: Vec<PathBuf> = entries
                .flatten()
                .map(|item| item.path())
                .filter(|item| item.is_dir())
                .collect();
            folders.sort();
            for version in folders.into_iter().rev() {
                for option in [version.join("files"), version] {
                    if let Some(located) = dir_containing_latewarp(&option) {
                        return Some(located);
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn ngx_dir() -> Option<PathBuf> {
    if mode() != Mode::Ngx {
        return None;
    }
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let latewarp_environment = env::var_os("VELO_LATEWARP_PATH")
            .filter(|item| !item.is_empty())
            .map(PathBuf::from);
        let dlss_environment = env::var_os("VELO_DLSS_PATH")
            .filter(|item| !item.is_empty())
            .map(PathBuf::from);
        let executable_folder = env::current_exe()
            .ok()
            .and_then(|value| value.parent().map(Path::to_path_buf));
        let program_data = env::var_os("ProgramData")
            .filter(|item| !item.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(r"C:\ProgramData")));
        let resolved = resolve_ngx_dir_from(
            latewarp_environment.as_deref(),
            dlss_environment.as_deref(),
            executable_folder.as_deref(),
            program_data.as_deref(),
        );
        if resolved.is_none() {
            tracing::warn!(
                "Reflex 2 Frame Warp: nvngx_latewarp.dll not found in VELO_LATEWARP_PATH, bin\\reflex2, bin\\dlss, bin\\streamline, <exe>, or ProgramData\\NVIDIA\\NGX\\models\\latewarp; using native Frame Warp backend"
            );
        }
        resolved
    })
    .clone()
}

#[derive(Clone, Copy, Default)]
pub struct MouseAnchor {
    pub time_us: u64,
    pub counts: [i32; 2],
    pub epoch: u64,
    pub gain: [f64; 2],
}

impl MouseAnchor {
    fn valid(self, current_time: u64) -> bool {
        self.time_us != 0 && current_time.saturating_sub(self.time_us) <= 100_000
    }
}

#[derive(Clone, Copy, Default)]
pub struct Input {
    pub time_us: u64,
    pub mouse_us: u64,
    pub mouse: [i32; 2],
    pub mouse_phase: [f64; 2],
    pub anchor: MouseAnchor,
    pub stick: [f64; 2],
    pub stick_age_us: u64,
    pub gameplay: bool,
    pub first_person: bool,
    pub vehicle: bool,
}

static SOURCE: OnceLock<fn() -> Input> = OnceLock::new();

pub fn set_input_source(source: fn() -> Input) {
    let _ = SOURCE.set(source);
}

pub(crate) fn sample() -> Option<Input> {
    if !wanted() {
        return None;
    }
    Some((SOURCE.get()?)())
}

fn max_degrees() -> f64 {
    static LIMIT: OnceLock<Option<f64>> = OnceLock::new();
    LIMIT
        .get_or_init(|| {
            env::var("VELO_FRAME_WARP_MAX_DEG")
                .ok()
                .and_then(|value| value.parse::<f64>().ok())
                .filter(|item| (0.1..=10.0).contains(item))
        })
        .unwrap_or(1.9)
}

static TELEMETRY: AtomicU64 = AtomicU64::new(0);

pub(crate) fn idle() {
    TELEMETRY.store(0, Relaxed);
}

fn report(ngx: bool, prediction: &pose::Prediction) {
    let active = if !prediction.active {
        0
    } else if ngx {
        2
    } else {
        1
    };
    let age = prediction.aim_us.min(u64::from(u32::MAX));
    let angle = (prediction.degrees * 1_000.0).round() as u64;
    TELEMETRY.store((age << 32) | (angle << 2) | active, Relaxed);
    static TRACE: OnceLock<bool> = OnceLock::new();
    if *TRACE.get_or_init(|| env::var_os("VELO_FRAME_WARP_TRACE").is_some_and(|value| value == "1"))
    {
        tracing::debug!(
            active,
            source = if prediction.used_mouse {
                "mouse"
            } else {
                "stick"
            },
            valid_mouse = prediction.valid_mouse,
            mouse_age_us = prediction.mouse_age_us,
            age_us = age,
            yaw_deg = prediction.yaw_deg,
            pitch_deg = prediction.pitch_deg,
            degrees = prediction.degrees,
            "frame warp present"
        );
    }
}

pub(crate) fn status() -> Option<String> {
    if !wanted() {
        return None;
    }
    let packed = TELEMETRY.load(Relaxed);
    let chosen_mode = match packed & 3 {
        1 => "native",
        2 => "ngx",
        _ => "bypass",
    };
    Some(format!(
        "frame warp: {chosen_mode} | aim age {:.2} ms | {:.2} deg",
        (packed >> 32) as f64 / 1_000.0,
        ((packed as u32) >> 2) as f64 / 1_000.0
    ))
}

const HLSL: &str = include_str!("framewarp.hlsl");
const PASSES: [windows::core::PCSTR; 6] = [
    s!("CS_ExtractHudDelta"),
    s!("CS_WarpPureRotationAndComposite"),
    s!("CS_ClearAndUpdateReservoir"),
    s!("CS_ForwardSplat"),
    s!("CS_SelectSplatSource"),
    s!("CS_ResolveInpaintComposite"),
];

// One preparation plus up to six presents per title frame, with room
// for several title frames in flight on the graphics queue.
const SLOTS: usize = 32;
const SRVS: usize = 8;
const UAVS: usize = 5;
const TABLE: usize = SRVS + UAVS;
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
pub(crate) const OUTPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 | READ.0,
);
const UAV: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
const COPY_DEST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_DEST;
const COPY_SOURCE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;

const INVERTED: u32 = 1;
const HISTORY: u32 = 2;
const ROTATE: u32 = 4;
const RESERVOIR: u32 = 8;
const SCRGB: u32 = 16;
const UPDATE_RESERVOIR: u32 = 32;
const COMPOSITE_ONLY: u32 = 64;
const CLEAR_SPLAT: u32 = 128;

type Resources<'a, const N: usize> = [Option<(&'a ID3D12Resource, DXGI_FORMAT)>; N];

struct Pipelines {
    root: ID3D12RootSignature,
    passes: Vec<ID3D12PipelineState>,
}

fn pipelines(device: &ID3D12Device) -> Result<&'static Pipelines, String> {
    static PIPELINES: OnceLock<Result<Pipelines, String>> = OnceLock::new();
    PIPELINES
        .get_or_init(|| Pipelines::new(device))
        .as_ref()
        .map_err(Clone::clone)
}

impl Pipelines {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let spans = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: SRVS as u32,
                ..Default::default()
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: UAVS as u32,
                OffsetInDescriptorsFromTableStart: SRVS as u32,
                ..Default::default()
            },
        ];
        let parameters = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR::default(),
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            host::root_param_constants(1, 8),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 2,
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
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        // SAFETY: these descriptions and compiled bytecode live through each call.
        unsafe {
            let descriptor = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: 1,
                pStaticSamplers: &sampler,
                ..Default::default()
            };
            let mut blob = None;
            D3D12SerializeRootSignature(&descriptor, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|error| error.to_string())?;
            let blob = blob.ok_or("missing frame warp root signature blob")?;
            let raw_bytes =
                slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device
                .CreateRootSignature(0, raw_bytes)
                .map_err(|error| error.to_string())?;
            let mut passes = Vec::with_capacity(PASSES.len());
            for record in PASSES {
                let code =
                    host::compile(HLSL, record, s!("cs_5_1")).map_err(|error| error.to_string())?;
                let pipeline_state = device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE {
                            pShaderBytecode: code.as_ptr().cast(),
                            BytecodeLength: code.len(),
                        },
                        ..Default::default()
                    })
                    .map_err(|error| error.to_string())?;
                passes.push(pipeline_state);
            }
            Ok(Self { root, passes })
        }
    }
}

fn texture(
    size: [u32; 2],
    format: DXGI_FORMAT,
    uav: bool,
    current_state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    dlssfg::texture(
        &D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: if uav {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        },
        current_state,
    )
}

fn order_uavs(list: &ID3D12GraphicsCommandList) {
    // SAFETY: a global UAV barrier on the open list orders the splat targets.
    unsafe {
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: ManuallyDrop::new(None),
                }),
            },
        }]);
    };
}

pub(crate) fn typed_store(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: format,
        ..Default::default()
    };
    // SAFETY: the feature query writes one properly sized support structure.
    unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                ptr::from_mut(&mut support).cast(),
                size_of_val(&support) as u32,
            )
            .is_ok()
            && support
                .Support2
                .contains(D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE)
    }
}

/// Each slot owns a base-address upload buffer. NGX takes a resource pointer
/// with no offset, whereas the native shader reads the first three matrices as a CBV.
struct Slot {
    matrix: ID3D12Resource,
    mapped: usize,
    due: Due,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Due {
    pub graphics: u64,
    pub shown: u64,
}

impl Due {
    pub(crate) fn reached_by(self, completed: Self) -> bool {
        self.graphics <= completed.graphics && self.shown <= completed.shown
    }
}

impl Slot {
    fn new(host: &Host) -> Option<Self> {
        if let Some((matrix, pointer)) = host.card_mapped_buffer(Pool::FrameGen, 256) {
            return Some(Self {
                matrix,
                mapped: pointer as usize,
                due: Due::default(),
            });
        }
        let device = &host.device;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut matrix = None;
        // SAFETY: plain upload resource, persistently mapped with an empty CPU read range.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &descriptor,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut matrix,
                )
                .ok()?;
            let matrix: ID3D12Resource = matrix?;
            let mut pointer = ptr::null_mut();
            matrix
                .Map(
                    0,
                    Some(&D3D12_RANGE { Begin: 0, End: 0 }),
                    Some(&mut pointer),
                )
                .ok()?;
            (!pointer.is_null()).then_some(Self {
                matrix,
                mapped: pointer as usize,
                due: Due::default(),
            })
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // SAFETY: the owning presenter waits for the last use before dropping the context.
        unsafe {
            self.matrix
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 192 }))
        }
    }
}

struct Parallax {
    keys: ID3D12Resource,
    scatter: ID3D12Resource,
    background: [ID3D12Resource; 2],
}

pub(crate) enum Output<'a> {
    Back,
    Texture(&'a ID3D12Resource, DXGI_FORMAT),
}

pub(crate) struct Context {
    pub size: [u32; 2],
    format: DXGI_FORMAT,
    render: [u32; 2],
    depth_format: DXGI_FORMAT,
    pipelines: &'static Pipelines,
    heap: ID3D12DescriptorHeap,
    step: usize,
    slots: Vec<Slot>,
    next: usize,
    bare: [ID3D12Resource; 2],
    alpha: ID3D12Resource,
    output: ID3D12Resource,
    output_format: DXGI_FORMAT,
    frame: Option<usize>,
    previous: bool,
    parallax: Option<Parallax>,
    reservoir_ready: bool,
    pose: pose::Conditioning,
    ngx: Option<ngx::NgxLatewarpBackend>,
}

impl Context {
    #[inline(never)]
    pub fn new(
        host: &Host,
        size: [u32; 2],
        format: DXGI_FORMAT,
        render: [u32; 2],
        depth_format: DXGI_FORMAT,
    ) -> Option<Self> {
        let format = host::swap_format(format)?;
        let pipelines = match pipelines(&host.device) {
            Ok(p) => p,
            Err(error) => {
                static ONCE: Once = Once::new();
                ONCE.call_once(|| tracing::warn!(%error, "frame warp shaders unavailable"));
                return None;
            }
        };
        let output_format = if typed_store(&host.device, format) {
            format
        } else {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        };
        let category = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: plain heap creation and a query on the same device.
        let (heap, step) = unsafe {
            let heap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: category,
                    NumDescriptors: (TABLE * SLOTS) as u32,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .ok()?;
            (
                heap,
                host.device.GetDescriptorHandleIncrementSize(category) as usize,
            )
        };
        let slots = (0..SLOTS)
            .map(|_| Slot::new(host))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            size,
            format,
            render,
            depth_format,
            pipelines,
            heap,
            step,
            slots,
            next: 0,
            bare: [
                texture(size, format, false, READ)?,
                texture(size, format, false, READ)?,
            ],
            alpha: texture(size, DXGI_FORMAT_R32_FLOAT, true, READ)?,
            output: texture(size, output_format, true, OUTPUT_REST)?,
            output_format,
            frame: None,
            previous: false,
            parallax: None,
            reservoir_ready: false,
            pose: pose::Conditioning::default(),
            ngx: ngx_dir().and_then(|_| ngx::NgxLatewarpBackend::new(size, output_format)),
        })
    }

    pub fn matches(
        &self,
        size: [u32; 2],
        format: DXGI_FORMAT,
        render: [u32; 2],
        depth: DXGI_FORMAT,
    ) -> bool {
        self.size == size
            && Some(self.format) == host::swap_format(format)
            && self.render == render
            && self.depth_format == depth
    }

    pub fn invalidate(&mut self) {
        self.frame = None;
        self.previous = false;
        self.reservoir_ready = false;
    }

    fn reserve(&mut self, completed: Due, due: Due, matrices: &pose::Matrices) -> Option<usize> {
        let index = (0..SLOTS)
            .map(|this_index| (self.next + this_index) % SLOTS)
            .find(|&item| self.slots[item].due.reached_by(completed))?;
        self.next = (index + 1) % SLOTS;
        let slot = &mut self.slots[index];
        // SAFETY: this mapped slot's previous submission has completed.
        unsafe { (slot.mapped as *mut pose::Matrices).write(*matrices) };
        slot.due = due;
        Some(index)
    }

    fn constants(&self, flag_bits: u32, resource_view: View) -> [u32; 8] {
        [
            self.size[0],
            self.size[1],
            self.render[0],
            self.render[1],
            flag_bits
                | if self.format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                    SCRGB
                } else {
                    0
                },
            (resource_view.to_clip[2][2] as f32).to_bits(),
            (resource_view.to_clip[3][2] as f32).to_bits(),
            0,
        ]
    }

    fn bind(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        slot: usize,
        srvs: Resources<'_, SRVS>,
        uavs: Resources<'_, UAVS>,
    ) {
        // SAFETY: descriptors occupy only this fence-protected table. Descriptions
        // for absent bindings create typed null descriptors.
        unsafe {
            let begin = slot * self.step * TABLE;
            let base = self.heap.GetCPUDescriptorHandleForHeapStart().ptr + begin;
            for (index, binding) in srvs.into_iter().enumerate() {
                let null_format = if index == 4 || index == 5 {
                    DXGI_FORMAT_R32_FLOAT
                } else {
                    DXGI_FORMAT_R16G16B16A16_FLOAT
                };
                let (resource, format) = binding.map_or((None, null_format), |(r, f)| (Some(r), f));
                let descriptor = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            ..Default::default()
                        },
                    },
                };
                host.device.CreateShaderResourceView(
                    resource,
                    Some(&descriptor),
                    D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: base + index * self.step,
                    },
                );
            }
            for (index, binding) in uavs.into_iter().enumerate() {
                let null_format = match index {
                    1 => DXGI_FORMAT_R32_FLOAT,
                    2 | 3 => DXGI_FORMAT_R32_UINT,
                    _ => DXGI_FORMAT_R16G16B16A16_FLOAT,
                };
                let (resource, format) = binding.map_or((None, null_format), |(r, f)| (Some(r), f));
                let descriptor = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                host.device.CreateUnorderedAccessView(
                    resource,
                    None,
                    Some(&descriptor),
                    D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: base + (SRVS + index) * self.step,
                    },
                );
            }
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootSignature(&self.pipelines.root);
            list.SetComputeRootConstantBufferView(
                0,
                self.slots[slot].matrix.GetGPUVirtualAddress(),
            );
            let gpu = self.heap.GetGPUDescriptorHandleForHeapStart().ptr + begin as u64;
            list.SetComputeRootDescriptorTable(2, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu });
        }
    }

    fn dispatch(
        &self,
        list: &ID3D12GraphicsCommandList,
        pass: usize,
        constants: [u32; 8],
        size: [u32; 2],
    ) {
        // SAFETY: this list is open, and bind installed this pipeline's root and descriptors.
        unsafe {
            list.SetPipelineState(&self.pipelines.passes[pass]);
            list.SetComputeRoot32BitConstants(
                1,
                constants.len() as u32,
                constants.as_ptr().cast(),
                0,
            );
            list.Dispatch(size[0].div_ceil(16), size[1].div_ceil(16), 1);
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &mut self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        fence: [Due; 2],
        captured: &ID3D12Resource,
        captured_state: D3D12_RESOURCE_STATES,
        displayed: &ID3D12Resource,
        depth: &ID3D12Resource,
        motion: &Motion,
        inverted: bool,
    ) -> bool {
        let mut matrices = [pose::IDENTITY; 3];
        matrices[2] = dlssfg::single(&motion.current.view.clip_to_clip_of(&motion.earlier.view));
        let Some(slot) = self.reserve(fence[0], fence[1], &matrices) else {
            return false;
        };
        let current = self.frame.map_or(0, |index| 1 - index);
        self.pose.begin_frame(motion);
        self.previous = self.frame.is_some() && !motion.cut;
        self.frame = Some(current);
        let bare = &self.bare[current];
        let one = motion.current.input.first_person && parallax_enabled();
        if one && self.parallax.is_none() {
            self.parallax = (|| {
                let half = self.render.map(|this_render| this_render.div_ceil(2));
                let bg = || texture(half, DXGI_FORMAT_R16G16B16A16_FLOAT, true, READ);
                Some(Parallax {
                    keys: texture(self.render, DXGI_FORMAT_R32_UINT, true, UAV)?,
                    scatter: texture(self.render, DXGI_FORMAT_R32_UINT, true, UAV)?,
                    background: [bg()?, bg()?],
                })
            })();
        }
        let reservoir = self.parallax.as_ref().filter(|_| one);
        let background_format = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let depth_fmt = mvfg::read_format(self.depth_format);
        // SAFETY: captured is in `captured_state` at rest, shown and depth are shader-readable.
        unsafe {
            list.ResourceBarrier(&[
                transition(captured, captured_state, COPY_SOURCE),
                transition(bare, READ, COPY_DEST),
            ]);
            list.CopyResource(bare, captured);
            list.ResourceBarrier(&[
                transition(captured, COPY_SOURCE, captured_state),
                transition(bare, COPY_DEST, READ),
                transition(&self.alpha, READ, UAV),
            ]);
            if let Some(this_reservoir) = reservoir {
                list.ResourceBarrier(&[transition(&this_reservoir.background[current], READ, UAV)]);
            }
        }
        self.bind(
            host,
            list,
            slot,
            [
                None,
                Some((bare, self.format)),
                Some((displayed, self.format)),
                None,
                Some((depth, depth_fmt)),
                None,
                reservoir.map(|this_reservoir| {
                    (&this_reservoir.background[1 - current], background_format)
                }),
                None,
            ],
            [
                None,
                Some((&self.alpha, DXGI_FORMAT_R32_FLOAT)),
                None,
                None,
                reservoir
                    .map(|this_reservoir| (&this_reservoir.background[current], background_format)),
            ],
        );
        let flag_bits = u32::from(inverted) * INVERTED;
        self.dispatch(
            list,
            0,
            self.constants(flag_bits, motion.current.view),
            self.size,
        );
        if let Some(this_reservoir) = reservoir {
            let history = if self.previous && self.reservoir_ready {
                HISTORY
            } else {
                0
            };
            self.dispatch(
                list,
                2,
                self.constants(flag_bits | UPDATE_RESERVOIR | history, motion.current.view),
                self.render.map(|this_render| this_render.div_ceil(2)),
            );
            // SAFETY: restores the write target for subsequent presents.
            unsafe {
                list.ResourceBarrier(&[transition(&this_reservoir.background[current], UAV, READ)])
            };
        }
        self.reservoir_ready = reservoir.is_some();
        // SAFETY: subsequent presents read the coverage texture.
        unsafe { list.ResourceBarrier(&[transition(&self.alpha, UAV, READ)]) };
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        fence: [Due; 2],
        displayed: &ID3D12Resource,
        generated: Option<&ID3D12Resource>,
        depth: &ID3D12Resource,
        motion: &Motion,
        fraction: f64,
        inverted: bool,
        back: Option<&ID3D12Resource>,
    ) -> Option<Output<'_>> {
        let current = self.frame?;
        let prediction = sample().map_or_else(pose::Prediction::default, |current_time| {
            motion.predict(
                current_time,
                fraction,
                inverted,
                self.size,
                &mut self.pose,
                generated.is_none(),
            )
        });
        if !prediction.active && generated.is_none() {
            report(false, &prediction);
            return None;
        }
        let slot = self.reserve(fence[0], fence[1], &prediction.matrices)?;
        let bare = &self.bare[current];
        let source = generated.unwrap_or(bare);
        let mut flag_bits = u32::from(inverted) * INVERTED;
        if prediction.active {
            flag_bits |= ROTATE;
        }
        if self.previous {
            flag_bits |= HISTORY;
        }
        let depth_fmt = mvfg::read_format(self.depth_format);
        let parallax = self.parallax.as_ref().filter(|_| prediction.parallax);
        // SAFETY: the presenter supplies the live, full-size current back buffer in PRESENT.
        let direct = back.filter(|back| unsafe {
            let descriptor = back.GetDesc();
            descriptor.Format == self.output_format
                && descriptor
                    .Flags
                    .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        });
        let output = direct.unwrap_or(&self.output);
        let output_rest = if direct.is_some() {
            D3D12_RESOURCE_STATE_PRESENT
        } else {
            OUTPUT_REST
        };
        if self.previous && self.reservoir_ready && parallax.is_some() {
            flag_bits |= RESERVOIR;
        }
        // SAFETY: the paced list is ordered after prepare and previous presents on the queue.
        unsafe {
            if generated.is_some() {
                list.ResourceBarrier(&[transition(source, PICTURE_REST, READ)]);
            }
            list.ResourceBarrier(&[
                transition(displayed, PICTURE_REST, READ),
                transition(output, output_rest, UAV),
            ]);
        }
        let used_ngx = prediction.active
            && !prediction.parallax
            && self.ngx.as_mut().is_some_and(|ngx| {
                ngx.evaluate(
                    list,
                    source,
                    depth,
                    &prediction.ngx_cameras,
                    self.size,
                    self.render,
                    inverted,
                )
            });
        if used_ngx {
            flag_bits |= COMPOSITE_ONLY;
        }
        let ngx_color = self
            .ngx
            .as_ref()
            .filter(|_| used_ngx)
            .map(|ngx| (ngx.output(), self.output_format));
        // Binding our table here also restores the heaps changed by NGX.
        self.bind(
            host,
            list,
            slot,
            [
                Some((source, self.format)),
                Some((bare, self.format)),
                Some((displayed, self.format)),
                Some((&self.bare[1 - current], self.format)),
                Some((depth, depth_fmt)),
                Some((&self.alpha, DXGI_FORMAT_R32_FLOAT)),
                parallax.map(|this_parallax| {
                    (
                        &this_parallax.background[1 - current],
                        DXGI_FORMAT_R16G16B16A16_FLOAT,
                    )
                }),
                ngx_color,
            ],
            [
                Some((output, self.output_format)),
                None,
                parallax.map(|this_parallax| (&this_parallax.keys, DXGI_FORMAT_R32_UINT)),
                parallax.map(|this_parallax| (&this_parallax.scatter, DXGI_FORMAT_R32_UINT)),
                None,
            ],
        );
        if parallax.is_some() {
            order_uavs(list);
            self.dispatch(
                list,
                2,
                self.constants(flag_bits | CLEAR_SPLAT, motion.current.view),
                self.render,
            );
            for pass in [3, 4, 5] {
                order_uavs(list);
                self.dispatch(
                    list,
                    pass,
                    self.constants(flag_bits, motion.current.view),
                    if pass == 5 { self.size } else { self.render },
                );
            }
        } else {
            self.dispatch(
                list,
                1,
                self.constants(flag_bits, motion.current.view),
                self.size,
            );
        }
        // SAFETY: restore the inputs and output for the caller's copy or draw.
        unsafe {
            list.ResourceBarrier(&[
                transition(displayed, READ, PICTURE_REST),
                transition(output, UAV, output_rest),
            ]);
            if generated.is_some() {
                list.ResourceBarrier(&[transition(source, READ, PICTURE_REST)]);
            }
            if let Some(ngx) = self.ngx.as_ref().filter(|_| used_ngx) {
                list.ResourceBarrier(&[transition(ngx.output(), READ, UAV)]);
            }
        }
        report(used_ngx, &prediction);
        Some(if direct.is_some() {
            Output::Back
        } else {
            Output::Texture(&self.output, self.output_format)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn present_queue_due_waits_for_the_shown_fence_not_graphics() {
        let due = Due {
            graphics: 0,
            shown: 7,
        };
        assert!(!due.reached_by(Due {
            graphics: u64::MAX - 1,
            shown: 6
        }));
        assert!(due.reached_by(Due {
            graphics: 0,
            shown: 7
        }));
        let graphics = Due {
            graphics: 5,
            shown: 0,
        };
        assert!(!graphics.reached_by(Due {
            graphics: 4,
            shown: u64::MAX - 1
        }));
        assert!(graphics.reached_by(Due {
            graphics: 5,
            shown: 0
        }));
        assert!(Due::default().reached_by(Due::default()));
    }

    #[test]
    fn disabled_mode_is_opt_in_even_if_an_ngx_backend_is_installed() {
        assert_eq!(parse_mode(None, Some("ngx")), Mode::Off);
        assert_eq!(parse_mode(Some("off"), Some("ngx")), Mode::Off);
        assert_eq!(parse_mode(Some("on"), None), Mode::Native);
        assert_eq!(parse_mode(Some("native"), Some("ngx")), Mode::Ngx);
    }

    #[test]
    fn mode_aliases_match_case_insensitively() {
        for value in ["On", "TRUE", " Native "] {
            assert_eq!(parse_mode(Some(value), None), Mode::Native);
            assert_eq!(parse_mode(Some(value), Some(" NGX ")), Mode::Ngx);
        }
        assert_eq!(parse_mode(Some("NGX"), None), Mode::Ngx);
        for value in ["Off", "0"] {
            assert_eq!(parse_mode(Some(value), Some("NGX")), Mode::Off);
        }
        assert_eq!(
            parse_mode_with_alias(None, Some("1"), None, None),
            Mode::Native
        );
        assert_eq!(
            parse_mode_with_alias(Some("off"), Some("1"), None, None),
            Mode::Off
        );
        assert_eq!(
            parse_mode_with_alias(Some(""), Some("ngx"), None, None),
            Mode::Ngx
        );
        assert_eq!(
            parse_mode_with_alias(None, None, Some("frame_warp"), None),
            Mode::Native
        );
        assert_eq!(
            parse_mode_with_alias(None, None, Some(" Frame_Warp "), Some("ngx")),
            Mode::Ngx
        );
        assert_eq!(
            parse_mode_with_alias(Some(""), None, Some("FRAME_WARP"), None),
            Mode::Native
        );
        for off in ["0", "off", "false"] {
            assert_eq!(
                parse_mode_with_alias(Some(off), None, Some("frame_warp"), None),
                Mode::Off,
                "{off}"
            );
        }
        for reflex in ["on", "boost", "reflex", "reflex_boost", "off"] {
            assert_eq!(
                parse_mode_with_alias(None, None, Some(reflex), None),
                Mode::Off,
                "{reflex}"
            );
        }
        assert!(parse_with_fg(None));
        assert!(parse_with_fg(Some("1")));
        assert!(!parse_with_fg(Some("0")));
        assert!(!parse_with_fg(Some("off")));
        assert!(!parse_parallax(None));
        assert!(!parse_parallax(Some("0")));
        assert!(!parse_parallax(Some("off")));
        assert!(parse_parallax(Some("1")));
        assert!(parse_parallax(Some("true")));
    }

    #[test]
    fn ngx_dir_searches_override_exe_subdirs_and_programdata_in_priority_order() {
        let base = std::env::temp_dir().join(format!("velo_ngx_search_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let override_folder = base.join("custom");
        let executable_folder = base.join("game").join("bin");
        let reflex2_folder = executable_folder.join("reflex2");
        let dlss_folder = executable_folder.join("dlss");
        let sl_folder = executable_folder.join("streamline");
        let pd_root = base.join("ProgramData");
        let pd_version = pd_root
            .join("NVIDIA")
            .join("NGX")
            .join("models")
            .join("latewarp")
            .join("versions")
            .join("203168")
            .join("files");
        for folder in [
            &override_folder,
            &reflex2_folder,
            &dlss_folder,
            &sl_folder,
            &pd_version,
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        assert_eq!(
            resolve_ngx_dir_from(None, None, Some(&executable_folder), Some(&pd_root)),
            None
        );

        let touch = |folder: &std::path::Path| {
            let library = folder.join(NGX_LATEWARP_DLL);
            std::fs::write(&library, b"stub").unwrap();
            library
        };
        touch(&pd_version);
        assert_eq!(
            resolve_ngx_dir_from(None, None, Some(&executable_folder), Some(&pd_root)),
            Some(pd_version.clone())
        );

        touch(&executable_folder);
        assert_eq!(
            resolve_ngx_dir_from(None, None, Some(&executable_folder), Some(&pd_root)),
            Some(executable_folder.clone())
        );

        touch(&sl_folder);
        assert_eq!(
            resolve_ngx_dir_from(None, None, Some(&executable_folder), Some(&pd_root)),
            Some(sl_folder.clone())
        );

        touch(&dlss_folder);
        assert_eq!(
            resolve_ngx_dir_from(None, None, Some(&executable_folder), Some(&pd_root)),
            Some(dlss_folder.clone())
        );

        touch(&reflex2_folder);
        assert_eq!(
            resolve_ngx_dir_from(None, None, Some(&executable_folder), Some(&pd_root)),
            Some(reflex2_folder.clone())
        );

        let override_library = touch(&override_folder);
        assert_eq!(
            resolve_ngx_dir_from(
                Some(&override_library),
                None,
                Some(&executable_folder),
                Some(&pd_root)
            ),
            Some(override_folder.clone())
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn hud_delta_preserves_identity_and_premultiplication() {
        let composite = |second, h, w, first| second + (1.0_f32 - first) * (w - h);
        let h = 0.25;
        let w = 0.75;
        let color = 0.5;
        for alpha in [0.0, 0.25, 0.5, 1.0] {
            let second = color * alpha + h * (1.0 - alpha);
            assert_eq!(composite(second, h, h, alpha).to_bits(), second.to_bits());
            assert_eq!(
                composite(second, h, w, alpha),
                color * alpha + w * (1.0 - alpha)
            );
        }
    }

    #[test]
    #[ignore = "requires a D3D12 device and the SDK shader compiler"]
    fn d3d12_accepts_all_frame_warp_pipelines() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: default adapter and a live, typed device out-parameter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.unwrap();
        let pipelines = Pipelines::new(&device.unwrap()).unwrap();
        assert_eq!(pipelines.passes.len(), PASSES.len());
    }

    #[test]
    #[ignore = "requires a D3D12 device and the SDK shader compiler"]
    fn d3d12_splat_preserves_rounded_sky_depth_and_subpixel_motion() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::core::Interface;

        let shader = format!(
            r#"{HLSL}
RWByteAddressBuffer Results : register(u0, space1);
[numthreads(1, 1, 1)]
void TestSplat() {{
    uint offset = (Flags & INVERTED) != 0 ? 16 : 0;
    Results.Store4(offset, uint4(SplatKey(-1e-6), SplatKey(0), SplatKey(1.000001),
        uint(SubpixelSplat(float2(0.49, 0))) + 2 * uint(SubpixelSplat(float2(0.5, 0)))));
}}
"#
        );
        let code = crate::host::compile(&shader, s!("TestSplat"), s!("cs_5_1")).unwrap();
        // SAFETY: a private D3D12 device and queue with a bounded fence wait before readback.
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device).unwrap();
            let device = device.unwrap();
            let mut uav = crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0);
            uav.Anonymous.Descriptor.RegisterSpace = 1;
            let parameters = [crate::host::root_param_constants(1, 8), uav];
            let descriptor = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                ..Default::default()
            };
            let mut blob = None;
            D3D12SerializeRootSignature(&descriptor, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .unwrap();
            let blob = blob.unwrap();
            let raw_bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            let root: ID3D12RootSignature = device.CreateRootSignature(0, raw_bytes).unwrap();
            let pipeline: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .unwrap();
            let buffer = |heap, flag_bits, current_state| {
                let heap = D3D12_HEAP_PROPERTIES {
                    Type: heap,
                    ..Default::default()
                };
                let descriptor = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: 32,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: flag_bits,
                    ..Default::default()
                };
                let mut resource: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &descriptor,
                        current_state,
                        None,
                        &mut resource,
                    )
                    .unwrap();
                resource.unwrap()
            };
            let gpu = buffer(
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                UAV,
            );
            let cpu = buffer(
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                COPY_DEST,
            );
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
                .unwrap();
            let allocator: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &pipeline)
                .unwrap();
            list.SetComputeRootSignature(&root);
            list.SetComputeRootUnorderedAccessView(1, gpu.GetGPUVirtualAddress());
            for flag_bits in [0, INVERTED] {
                let constants = [0, 0, 0, 0, flag_bits, 0, 0, 0];
                list.SetComputeRoot32BitConstants(0, 8, constants.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
            }
            list.ResourceBarrier(&[transition(&gpu, UAV, COPY_SOURCE)]);
            list.CopyBufferRegion(&cpu, 0, &gpu, 0, 32);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            let begin = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                assert!(
                    begin.elapsed() < std::time::Duration::from_secs(5),
                    "splat shader did not finish"
                );
                std::thread::yield_now();
            }
            let mut mapped = std::ptr::null_mut();
            cpu.Map(
                0,
                Some(&D3D12_RANGE { Begin: 0, End: 32 }),
                Some(&mut mapped),
            )
            .unwrap();
            let result = mapped.cast::<[u32; 8]>().read();
            cpu.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            let near = 1.0_f32.to_bits() + 1;
            assert_eq!(result, [near, near, 1, 1, 1, 1, near, 1]);
        }
    }

    #[test]
    #[cfg(windows)]
    fn d3dcompile_accepts_every_frame_warp_entry_point() {
        for record in PASSES {
            assert!(
                crate::host::compile(HLSL, record, s!("cs_5_1")).is_ok(),
                "{record:?}"
            );
        }
    }
}
