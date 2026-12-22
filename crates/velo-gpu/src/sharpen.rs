//! Sharpening of the upscaled picture, one strength for whichever upscaler
//! answers the title's (the layer's settings, [`ask`]): FSR sharpens with
//! its own RCAS, given the strength in its dispatch (`crate::fsr`); DLSS
//! has no sharpening of its own, so an NVIDIA Image Scaling pass of ours in
//! its sharpen-only mode runs on DLSS's output, in the title's list where
//! the dispatch stands. With the title's own upscaler nothing is sharpened.
//!
//! The title sharpens neither: its FidelityFX dispatch asks for none (the
//! FSR object's sharpness, 0 from its constructor), and its own sharpening
//! pass runs only below upscaler mode 2, so never with TAA2 (6) or
//! FidelityFX (7). Off
//! by default, as on the console.
//!
//! # The pass ([`record`])
//!
//! NVIDIA's sources (Image Scaling SDK 1.0.3, MIT: `nis/LICENSE.txt`),
//! unchanged, `NVSharpen` with the options NVIDIA's `NISOptimizer` gives
//! sharpening alone on its own cards (DLSS runs on no other), compiled by
//! `D3DCompile` at the first pass (`crate::host::compile`, cs_5_1; NIS's
//! HLSL 5 path takes both compilers it may be, Microsoft's and Wine's
//! vkd3d-shader). NIS reads one texture and writes another; DLSS wrote the
//! title's output, so the output's first subresource is copied into a
//! texture of ours (made for its size and format, again when they change)
//! and NIS writes from that back into the output. The output stands in the
//! unordered access layout the title hands it in (`crate::dlss` `output`):
//! it is taken to the copy's layout and back around the copy, and NIS
//! writes it there. Our texture rests in the common layout, which holds
//! the shader's read, and is taken to the copy's layout and back around
//! the copy; those barriers order the copy after the previous pass's read
//! and before this one's. Root
//! signature, pipeline and the shader-visible heap of the two views are
//! ours; the title's next draw or dispatch sets its own again
//! (`crate::draw::State::after_foreign`, as after NGX).
//!
//! The mode follows the context's FFX_HDR. With it the upscaler's output
//! is linear and scene-referred (the title's tone mapping comes after it):
//! NIS's linear HDR mode, which sharpens the square root of the luminance
//! and scales the colour by the change, never below 0, and with no clamp
//! (its clamp, at 12.5, would cut the highlights the tone mapping has yet
//! to compress). Without it the input is in [0, 1], as FSR takes it: the
//! SDR mode, which adds the change to each channel, clamped to [0, 1].
//! Not known: where the title's unexposed values lie against the scale
//! NIS's linear mode is tuned for (1.0 is 80 nits, 12.5 is 1000); its edge
//! threshold and its luminance ramp are absolute, its correction relative.
//!
//! A failure (the compiler, the host's objects, a format the host cannot
//! sample or store) is said once and gives the pass up for the run: the
//! picture stays as DLSS made it.

use crate::barriers;
use crate::cardzones;
use crate::dlss;
use crate::dlss::DLSS;
use crate::dlss::FSR;
use crate::draw::State;
use crate::frame;
use crate::host;
use crate::hostmem;
use crate::hostmem::Pool;
use crate::residency;
use crate::residency::Priority;
use crate::shows;
use crate::tonemap;
use std::env;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::thread::Builder;
use std::time::Instant;
use velo_core::i18n;
use windows::Win32;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::barriers::{
    ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS,
};
use crate::host::HostList;

/// The strength asked for, 0 (off) to 1, as an `f32`'s bits.
static ASKED: AtomicU32 = AtomicU32::new(0);

/// Asks for a strength, 0 (off) to 1; taken at the next dispatch.
pub fn ask(strength: f64) {
    let s = if strength.is_finite() {
        strength.clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    ASKED.store(s.to_bits(), Relaxed);
}

/// The strength asked for, 0 (off) to 1.
pub fn strength() -> f32 {
    f32::from_bits(ASKED.load(Relaxed))
}

/// Which post-DLSS compute sharpener runs when `strength() > 0.0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    /// NVIDIA Image Scaling sharpen-only pass, selectable via `VELO_SHARPEN_MODE=nis`.
    Nis = 0,
    /// AMD FidelityFX Contrast Adaptive Sharpening (CAS; default).
    Cas = 1,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Nis => "NVIDIA Image Scaling",
            Mode::Cas => "FidelityFX CAS",
        }
    }
}

/// Sentinel for `MODE_STATE` before startup environment variables are resolved.
const MODE_UNSET: u8 = u8::MAX;
static MODE_STATE: AtomicU8 = AtomicU8::new(MODE_UNSET);
static DEFAULT_MODE: OnceLock<Mode> = OnceLock::new();

fn parse_mode_name(value: &str) -> Option<Mode> {
    match value.trim().to_ascii_lowercase().as_str() {
        "cas" | "fidelityfx" | "ffx" | "default" | "auto" => Some(Mode::Cas),
        "nis" | "nvidia" => Some(Mode::Nis),
        _ => None,
    }
}

fn parse_cas_flag(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

#[doc(hidden)]
pub fn resolve_mode(sharpen_mode: Option<&str>, cas_sharpen: Option<&str>) -> Mode {
    if let Some(chosen_mode) = sharpen_mode.and_then(parse_mode_name) {
        return chosen_mode;
    }
    if let Some(cas) = cas_sharpen.and_then(parse_cas_flag) {
        return if cas { Mode::Cas } else { Mode::Nis };
    }
    Mode::Cas
}

fn default_mode() -> Mode {
    *DEFAULT_MODE.get_or_init(|| {
        let chosen_mode = resolve_mode(
            env::var("VELO_SHARPEN_MODE").ok().as_deref(),
            env::var("VELO_CAS_SHARPEN").ok().as_deref(),
        );
        if chosen_mode == Mode::Cas {
            tracing::info!("sharpening: FidelityFX CAS enabled for DLSS post-upscale pass");
        }
        chosen_mode
    })
}

/// Current post-DLSS sharpening mode (`Mode::Cas` by default unless `VELO_SHARPEN_MODE=nis`
/// or `VELO_CAS_SHARPEN=0` is set, or switched via [`set_mode`]).
pub fn mode() -> Mode {
    let raw_value = MODE_STATE.load(Relaxed);
    match raw_value {
        0 => Mode::Nis,
        1 => Mode::Cas,
        _ => {
            let definition = default_mode();
            let _ = MODE_STATE.compare_exchange(MODE_UNSET, definition as u8, Relaxed, Relaxed);
            definition
        }
    }
}

/// Switches the post-DLSS sharpening backend at runtime; taken at the next dispatch.
pub fn set_mode(chosen_mode: Mode) {
    let _ = default_mode();
    MODE_STATE.store(chosen_mode as u8, Relaxed);
}

/// Sets the post-DLSS sharpening backend by name (`"cas"`, `"nis"`), or resets to startup default on `None`.
pub fn ask_mode(name: Option<&str>) {
    let definition = default_mode();
    let following = match name {
        Some(this_name) => parse_mode_name(this_name).unwrap_or(definition),
        None => definition,
    };
    MODE_STATE.store(following as u8, Relaxed);
}

const NIS_MAIN: &str = include_str!("nis/NIS_Main.hlsl");
const NIS_SCALER: &str = include_str!("nis/NIS_Scaler.h");
const CAS_MAIN: &str = include_str!("cas/CAS_Main.hlsl");

/// `NISOptimizer` (`NIS_Config.h`) for sharpening alone on NVIDIA's cards:
/// 32 by 32 pixels to a group of 128 threads.
const BLOCK: u32 = 32;
const THREADS: u32 = 128;

/// FidelityFX CAS compute thread-group size (`[numthreads(8, 8, 1)]`).
const CAS_BLOCK: u32 = 8;

/// Views in our heap, used as a ring: a pass writes two (our texture's
/// shader view, the output's unordered access view), which last until its
/// list has run.
const VIEWS: u32 = 64;

/// The first subresource, as a barrier's range.
const FIRST: [u32; 6] = [0; 6];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Shared,
    Backend(Mode),
}

struct Failures {
    shared: OnceLock<String>,
    backends: [OnceLock<String>; 2],
}

impl Failures {
    const fn new() -> Self {
        Self {
            shared: OnceLock::new(),
            backends: [OnceLock::new(), OnceLock::new()],
        }
    }

    fn give_up(&self, scope: Scope, reason: String) -> bool {
        match scope {
            Scope::Shared => self.shared.set(reason).is_ok(),
            Scope::Backend(chosen_mode) => self.backends[chosen_mode as usize].set(reason).is_ok(),
        }
    }

    fn blocking(&self, chosen_mode: Mode) -> Option<&str> {
        self.shared
            .get()
            .or_else(|| self.backends[chosen_mode as usize].get())
            .map(String::as_str)
    }
}

static FAILURES: Failures = Failures::new();
/// The frame of the last DLSS evaluation ([`record`]; 0: none yet) and
/// whether it was HDR.
static LAST_DLSS: AtomicU64 = AtomicU64::new(0);
static COPY_ONLY: AtomicBool = AtomicBool::new(false);
static DIRECT_PASSES: AtomicU64 = AtomicU64::new(0);
static HDR: AtomicBool = AtomicBool::new(false);
/// Passes recorded since the last report; copies of the output made since
/// the start.
static PASSES: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);

fn give_up(scope: Scope, why: String) {
    if FAILURES.give_up(scope, why.clone()) {
        match scope {
            Scope::Shared => {
                tracing::warn!(
                    "sharpening: given up for the run; DLSS's picture is not sharpened: {why}"
                );
            }
            Scope::Backend(mode) => tracing::warn!(
                "sharpening: {} given up for the run; DLSS's picture is not sharpened by it: {why}",
                mode.label()
            ),
        }
    }
}

/// `NISConfig` (`NIS_Config.h`), the shader's constants in their order
/// (read by the shader alone, from the bytes).
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct Config {
    detect_ratio: f32,
    detect_thres: f32,
    min_contrast_ratio: f32,
    ratio_norm: f32,
    contrast_boost: f32,
    eps: f32,
    sharp_start_y: f32,
    sharp_scale_y: f32,
    sharp_strength_min: f32,
    sharp_strength_scale: f32,
    sharp_limit_min: f32,
    sharp_limit_scale: f32,
    scale: [f32; 2],
    dst_norm: [f32; 2],
    src_norm: [f32; 2],
    input_viewport: [u32; 4],
    output_viewport: [u32; 4],
    reserved: [f32; 2],
}

/// The constants' 32-bit values.
const CONSTANTS: u32 = (size_of::<Config>() / 4) as u32;
const _: () = assert!(CONSTANTS == 28);

/// `NVSharpenUpdateConfig` (`NIS_Config.h`) for the whole of a `width` x
/// `height` texture, sharpness `sharpness`, linear HDR (`hdr`) or SDR.
fn config(sharpness: f32, width: u32, height: u32, header: bool) -> Config {
    let slider = sharpness.clamp(0.0, 1.0) - 0.5;
    // Different scales below and above the middle: 0 sharpens nothing, 1
    // not too much.
    let (maximum_scale, minimum_scale, limit_scale) = if slider >= 0.0 {
        (1.25, 1.25, 1.25)
    } else {
        (1.75, 1.0, 1.0)
    };
    let (detect_thres, minimum_contrast, maximum_contrast, start_y, end_y) = if header {
        (32.0 / 1024.0, 1.5, 5.0, 0.3, 0.5)
    } else {
        (64.0 / 1024.0, 2.0, 10.0, 0.45, 0.9)
    };
    let (strength_minimum, strength_maximum, limit_minimum, limit_maximum) = if header {
        (
            (0.4 + slider * minimum_scale * 1.1f32).max(0.0),
            2.2 + slider * maximum_scale * 1.8,
            (0.10 + slider * limit_scale * 0.28f32).max(0.06),
            0.6 + slider * limit_scale * 0.6,
        )
    } else {
        (
            (0.4 + slider * minimum_scale * 1.2f32).max(0.0),
            1.6 + slider * maximum_scale * 1.8,
            (0.14 + slider * limit_scale * 0.32f32).max(0.1),
            0.5 + slider * limit_scale * 0.6,
        )
    };
    let norm = [1.0 / width as f32, 1.0 / height as f32];
    Config {
        detect_ratio: 2.0 * 1127.0 / 1024.0,
        detect_thres,
        min_contrast_ratio: minimum_contrast,
        ratio_norm: 1.0 / (maximum_contrast - minimum_contrast),
        contrast_boost: 1.0,
        eps: 1.0 / 255.0,
        sharp_start_y: start_y,
        sharp_scale_y: 1.0 / (end_y - start_y),
        sharp_strength_min: strength_minimum,
        sharp_strength_scale: strength_maximum - strength_minimum,
        sharp_limit_min: limit_minimum,
        sharp_limit_scale: limit_maximum - limit_minimum,
        scale: [1.0, 1.0],
        dst_norm: norm,
        src_norm: norm,
        input_viewport: [0, 0, width, height],
        output_viewport: [0, 0, width, height],
        reserved: [0.0; 2],
    }
}

/// The shader's source: NIS's options ahead of its main file, its header
/// in the place the main file includes it.
fn source(header: bool) -> String {
    let options = format!(
        "#define NIS_SCALER 0\n#define NIS_HDR_MODE {}\n#define NIS_CLAMP_OUTPUT {}\n#define NIS_BLOCK_WIDTH {BLOCK}\n\
         #define NIS_BLOCK_HEIGHT {BLOCK}\n#define NIS_THREAD_GROUP_SIZE {THREADS}\n",
        u8::from(header),
        u8::from(!header)
    );
    options + &NIS_MAIN.replacen("#include \"NIS_Scaler.h\"", NIS_SCALER, 1)
}

/// `CasConfig` root constants for `cas/CAS_Main.hlsl` (`register(b0)`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct CasConfig {
    width: u32,
    height: u32,
    sharpness: f32,
    hdr_mode: u32,
}

const CAS_CONSTANTS: u32 = (size_of::<CasConfig>() / 4) as u32;
const _: () = assert!(CAS_CONSTANTS == 4);

fn cas_config(sharpness: f32, width: u32, height: u32, header: bool) -> CasConfig {
    CasConfig {
        width,
        height,
        sharpness: if sharpness.is_finite() {
            sharpness.clamp(0.0, 1.0)
        } else {
            0.0
        },
        hdr_mode: u32::from(header),
    }
}

fn cas_source(header: bool) -> String {
    format!("#define CAS_HDR_MODE {}\n{CAS_MAIN}", u8::from(header))
}

/// What the pass records with: the heap of its views, the root signature,
/// a pipeline for each mode (SDR, linear HDR; made at its first pass, None
/// if it could not be), and our texture.
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    backends: [Backend; 2],
    copy: Mutex<Option<Scratch>>,
}

#[derive(Clone)]
struct Scratch {
    texture: ID3D12Resource,
    requested: bool,
    direct: bool,
}

pub(crate) fn prewarm(header: bool) -> bool {
    let chosen_mode = mode();
    if strength() <= 0.0 || FAILURES.blocking(chosen_mode).is_some() {
        return false;
    }
    let Some(host) = host::host_if_initialized() else {
        return false;
    };
    pass(&host.device)
        .and_then(|value| {
            value.backends[chosen_mode as usize].ready(&host.device, chosen_mode, header)
        })
        .is_some()
}

pub(crate) fn prewarm_in_background(hdr: bool) {
    static STARTED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
    if strength() <= 0.0 || STARTED[usize::from(hdr)].swap(true, Relaxed) {
        return;
    }
    let spawned = Builder::new()
        .name("velo-sharpen-prewarm".into())
        .spawn(move || {
            let began = Instant::now();
            let ready = prewarm(hdr);
            tracing::info!(
                ready,
                hdr,
                ms = began.elapsed().as_millis() as u64,
                "sharpening: pipeline prepared ahead of the first pass"
            );
        });
    if spawned.is_err() {
        STARTED[usize::from(hdr)].store(false, Relaxed);
    }
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        Pass::new(device)
            .map_err(|error| give_up(Scope::Shared, format!("its heap ({error})")))
            .ok()
    })
    .as_ref()
}

struct Backend {
    root: OnceLock<Option<ID3D12RootSignature>>,
    pipelines: [OnceLock<Option<ID3D12PipelineState>>; 2],
}

impl Backend {
    const fn new() -> Self {
        Self {
            root: OnceLock::new(),
            pipelines: [OnceLock::new(), OnceLock::new()],
        }
    }

    fn ready(
        &self,
        device: &ID3D12Device,
        chosen_mode: Mode,
        header: bool,
    ) -> Option<(&ID3D12RootSignature, &ID3D12PipelineState)> {
        let root = self
            .root
            .get_or_init(|| {
                let created = root_signature(device, chosen_mode);
                created
                    .map_err(|error| {
                        give_up(
                            Scope::Backend(chosen_mode),
                            format!("its root signature ({error})"),
                        )
                    })
                    .ok()
            })
            .as_ref()?;
        let pipeline = self.pipelines[usize::from(header)]
            .get_or_init(|| {
                let created = make(device, root, chosen_mode, header);
                created
                    .map_err(|error| {
                        give_up(
                            Scope::Backend(chosen_mode),
                            format!("its pipeline, HDR {header} ({error})"),
                        )
                    })
                    .ok()
            })
            .as_ref()?;
        Some((root, pipeline))
    }
}

fn root_signature_blob(
    chosen_mode: Mode,
) -> windows::core::Result<Win32::Graphics::Direct3D::ID3DBlob> {
    let span = |category, location| D3D12_DESCRIPTOR_RANGE {
        RangeType: category,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: location,
    };
    // t0, then u0.
    let spans = [
        span(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0),
        span(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1),
    ];
    let constants = match chosen_mode {
        Mode::Nis => CONSTANTS,
        Mode::Cas => CAS_CONSTANTS,
    };
    let parameters = [
        host::root_param_constants(0, constants),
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
    // s0: NIS's `samplerLinearClamp`.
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
    let samplers: &[D3D12_STATIC_SAMPLER_DESC] = match chosen_mode {
        Mode::Nis => slice::from_ref(&sampler),
        Mode::Cas => &[],
    };
    let descriptor = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: parameters.len() as u32,
        pParameters: parameters.as_ptr(),
        NumStaticSamplers: samplers.len() as u32,
        pStaticSamplers: if samplers.is_empty() {
            ptr::null()
        } else {
            samplers.as_ptr()
        },
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut blob: Option<Win32::Graphics::Direct3D::ID3DBlob> = None;
    // SAFETY: the description points at the live parameters, ranges and
    // sampler; the blob's bytes are used before it is dropped; plain
    // heap creation and queries.
    unsafe {
        D3D12SerializeRootSignature(&descriptor, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?
    };
    blob.ok_or_else(windows::core::Error::empty)
}

fn root_signature(
    device: &ID3D12Device,
    chosen_mode: Mode,
) -> windows::core::Result<ID3D12RootSignature> {
    let blob = root_signature_blob(chosen_mode)?;
    unsafe {
        let raw_bytes =
            slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, raw_bytes)
    }
}

fn make(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    chosen_mode: Mode,
    header: bool,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::s;
    let contents = match chosen_mode {
        Mode::Nis => source(header),
        Mode::Cas => cas_source(header),
    };
    let code = host::compile(&contents, s!("main"), s!("cs_5_1"))?;
    // SAFETY: the description points at the live code and root
    // signature through the call.
    unsafe {
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: mem::transmute_copy(root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        })
    }
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let category = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        unsafe {
            let views: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: category,
                    NumDescriptors: VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(category),
                views,
                next: AtomicU32::new(0),
                backends: [Backend::new(), Backend::new()],
                copy: Mutex::new(None),
            })
        }
    }

    fn input(
        &self,
        device: &ID3D12Device,
        desc: &D3D12_RESOURCE_DESC,
        hdr: bool,
        mode: Mode,
        direct: bool,
    ) -> Option<Scratch> {
        let mut duplicate = self.copy.lock().unwrap_or_else(|error| error.into_inner());
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || desc.DepthOrArraySize != 1
            || desc.SampleDesc.Count != 1
        {
            give_up(
                Scope::Shared,
                format!("the output is no plain 2D texture ({desc:?})"),
            );
            return None;
        }
        if let Some(this_duplicate) = duplicate.as_ref() {
            // SAFETY: a live resource.
            let d = unsafe { this_duplicate.texture.GetDesc() };
            if this_duplicate.requested == direct
                && (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, desc.Format)
            {
                return Some(this_duplicate.clone());
            }
        }
        if !usable(device, desc.Format) {
            give_up(
                Scope::Shared,
                format!(
                    "the output's format {} cannot be sampled and stored by shaders on this host",
                    desc.Format.0
                ),
            );
            return None;
        }
        let made_descriptor = D3D12_RESOURCE_DESC {
            MipLevels: 1,
            Alignment: 0,
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..*desc
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let create = |writable: bool| -> windows::core::Result<ID3D12Resource> {
            let mut this_made_descriptor = made_descriptor;
            let initial = if writable {
                this_made_descriptor.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            } else {
                D3D12_RESOURCE_STATE_COMMON
            };
            let mut created: Option<ID3D12Resource> = None;
            unsafe {
                device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &this_made_descriptor,
                    initial,
                    None,
                    &mut created,
                )
            }?;
            created.ok_or_else(windows::core::Error::empty)
        };
        let (made, writable) = match direct.then(|| create(true)) {
            Some(Ok(t)) => (t, true),
            _ => match create(false) {
                Ok(t) => (t, false),
                Err(result) => {
                    give_up(
                        Scope::Shared,
                        format!(
                            "a copy of the output ({}x{}, format {}: {result:?})",
                            desc.Width, desc.Height, desc.Format.0
                        ),
                    );
                    return None;
                }
            },
        };
        hostmem::committed(Pool::Sharpen, &heap, &made);
        residency::set_resource(device, &made, Priority::Critical);
        MADE.fetch_add(1, Relaxed);
        tracing::info!(
            size = format_args!("{}x{}", desc.Width, desc.Height),
            format = desc.Format.0,
            mode = if hdr { "linear HDR" } else { "SDR" },
            strength = strength(),
            direct_ngx_output = writable,
            "sharpening: {} on DLSS's picture; its input made for the output's size and format",
            mode.label()
        );
        let input = Scratch {
            texture: made,
            requested: direct,
            direct: writable,
        };
        *duplicate = Some(input.clone());
        Some(input)
    }
}

/// Whether shaders on the host can sample `format` and store to it through
/// a typed unordered access view.
fn usable(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: format,
        ..Default::default()
    };
    // SAFETY: a plain query into a struct of its size.
    let requested = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            (&raw mut support).cast(),
            size_of_val(&support) as u32,
        )
    };
    requested.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE.0 != 0
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

fn full_output(descriptor: &D3D12_RESOURCE_DESC, upscale: [u32; 2]) -> bool {
    descriptor.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && descriptor.Format == DXGI_FORMAT_R16G16B16A16_FLOAT
        && descriptor.MipLevels == 1
        && descriptor.DepthOrArraySize == 1
        && descriptor.SampleDesc.Count == 1
        && descriptor.SampleDesc.Quality == 0
        && descriptor
            .Flags
            .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        && descriptor.Width == u64::from(upscale[0])
        && descriptor.Height == upscale[1]
}

#[derive(Clone, Copy)]
struct Route {
    allowed: bool,
    hdr: bool,
    renodx: bool,
    copy_only: bool,
    nvidia: bool,
}

fn direct_output(descriptor: &D3D12_RESOURCE_DESC, upscale: [u32; 2], route: Route) -> bool {
    route.allowed
        && !route.hdr
        && !route.renodx
        && !route.copy_only
        && route.nvidia
        && full_output(descriptor, upscale)
}

struct Prepared {
    device: &'static ID3D12Device,
    pass: &'static Pass,
    mode: Mode,
    root: &'static ID3D12RootSignature,
    pipeline: &'static ID3D12PipelineState,
    input: Scratch,
    desc: D3D12_RESOURCE_DESC,
    strength: f32,
}

pub(crate) struct Output {
    title: *mut c_void,
    hdr: bool,
    prepared: Option<Prepared>,
}

pub(crate) fn prepare(
    host_list: &HostList,
    title: *mut c_void,
    upscale: [u32; 2],
    header: bool,
    allow_direct: bool,
) -> Output {
    let strength = strength();
    let chosen_mode = mode();
    let prepared = (|| {
        if strength <= 0.0 || FAILURES.blocking(chosen_mode).is_some() {
            return None;
        }
        let output = unsafe { ID3D12Resource::from_raw_borrowed(&title) }?;
        let host = host::host()?;
        let device = &host.device;
        let pass = pass(device)?;
        let (root, pipeline) =
            pass.backends[chosen_mode as usize].ready(device, chosen_mode, header)?;
        // SAFETY: a live resource.
        let descriptor = unsafe { output.GetDesc() };
        let route = Route {
            allowed: allow_direct,
            hdr: header,
            renodx: tonemap::wanted(),
            copy_only: COPY_ONLY.load(Relaxed),
            nvidia: host.nvidia_driver_version().is_some(),
        };
        let input = pass.input(
            device,
            &descriptor,
            header,
            chosen_mode,
            direct_output(&descriptor, upscale, route),
        )?;
        host_list.keep(&input.texture);
        Some(Prepared {
            device,
            pass,
            mode: chosen_mode,
            root,
            pipeline,
            input,
            desc: descriptor,
            strength,
        })
    })();
    Output {
        title,
        hdr: header,
        prepared,
    }
}

impl Output {
    fn direct(&self) -> Option<&ID3D12Resource> {
        self.prepared
            .as_ref()
            .map(|this_prepared| &this_prepared.input)
            .filter(|item| item.direct)
            .map(|item| &item.texture)
    }

    pub(crate) fn evaluate<R>(
        &self,
        host_list: &HostList,
        eval: impl FnOnce(*mut c_void) -> Option<R>,
    ) -> Option<R> {
        let Some(input) = self.direct() else {
            return eval(self.title);
        };
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        unsafe {
            host_list
                .list
                .ResourceBarrier(&[host::transition(input, read, write)])
        };
        let result = eval(input.as_raw());
        unsafe {
            host_list
                .list
                .ResourceBarrier(&[host::transition(input, write, read)])
        };
        if result.is_none() && !COPY_ONLY.swap(true, Relaxed) {
            tracing::warn!(
                "sharpening: NGX evaluation into the pass input failed; the copy path is used from now on"
            );
        }
        result
    }
}

pub(crate) fn record(host_list: &HostList, current_state: &mut State, target: Output) {
    LAST_DLSS.store(frame::current().max(1), Relaxed);
    HDR.store(target.hdr, Relaxed);
    let Output {
        title,
        hdr: header,
        prepared,
    } = target;
    let Some(Prepared {
        device,
        pass,
        mode: chosen_mode,
        root,
        pipeline,
        input,
        desc: descriptor,
        strength,
    }) = prepared
    else {
        return;
    };
    let Some(output) = (unsafe { ID3D12Resource::from_raw_borrowed(&title) }) else {
        return;
    };
    let direct = input.direct;
    let duplicate = input.texture;
    let (width, height) = (descriptor.Width as u32, descriptor.Height);
    let nis_constants = config(strength, width, height, header);
    let cas_constants = cas_config(strength, width, height, header);
    let slot = pass.next.fetch_add(1, Relaxed) % (VIEWS / 2) * 2;
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: pass.cpu + ((slot + at) * pass.step) as usize,
    };
    let read = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: descriptor.Format,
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
    let write = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: descriptor.Format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV {
                MipSlice: 0,
                PlaneSlice: 0,
            },
        },
    };
    let location = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    match chosen_mode {
        Mode::Nis => cardzones::own(host_list, "layer: NIS sharpening of DLSS's picture"),
        Mode::Cas => cardzones::own(
            host_list,
            "layer: FidelityFX CAS sharpening of DLSS's picture",
        ),
    }
    #[cfg(feature = "diagnostics")]
    host_list.note_op(|| match chosen_mode {
        Mode::Nis => format!("NIS sharpening (ours): direct NGX output {direct}"),
        Mode::Cas => format!("FidelityFX CAS sharpening (ours): direct NGX output {direct}"),
    });
    let this_list = &host_list.list;
    // SAFETY: an open list; slots of our heap; the output, live, and our
    // texture, which the list keeps; our heap, root signature and pipeline,
    // live as long as the process; constants of the root signature's count.
    host_list.foreign(|| unsafe {
        device.CreateShaderResourceView(&duplicate, Some(&read), cpu(0));
        shows::wrote(cpu(0), Some(&duplicate), "as sharpener's view of its input");
        device.CreateUnorderedAccessView(output, None::<&ID3D12Resource>, Some(&write), cpu(1));
        shows::wrote(
            cpu(1),
            Some(output),
            "as sharpener's view of the upscaled picture",
        );
        if !direct {
            let [output_there, output_back] =
                barriers::around(output, FIRST, LAYOUT_UNORDERED_ACCESS, ACCESS_COPY_SOURCE);
            let [copy_there, copy_back] =
                barriers::around(&duplicate, FIRST, LAYOUT_COMMON, ACCESS_COPY_DEST);
            barriers::record_textures(this_list, &[output_there, copy_there]);
            this_list.CopyTextureRegion(&location(&duplicate), 0, 0, 0, &location(output), None);
            barriers::record_textures(this_list, &[output_back, copy_back]);
        }
        this_list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        let table = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: pass.gpu + u64::from(slot * pass.step),
        };
        this_list.SetComputeRootSignature(root);
        this_list.SetPipelineState(pipeline);
        match chosen_mode {
            Mode::Nis => {
                this_list.SetComputeRoot32BitConstants(
                    0,
                    CONSTANTS,
                    (&raw const nis_constants).cast(),
                    0,
                );
                this_list.SetComputeRootDescriptorTable(1, table);
                this_list.Dispatch(width.div_ceil(BLOCK), height.div_ceil(BLOCK), 1);
            }
            Mode::Cas => {
                this_list.SetComputeRoot32BitConstants(
                    0,
                    CAS_CONSTANTS,
                    (&raw const cas_constants).cast(),
                    0,
                );
                this_list.SetComputeRootDescriptorTable(1, table);
                this_list.Dispatch(width.div_ceil(CAS_BLOCK), height.div_ceil(CAS_BLOCK), 1);
            }
        }
    });
    current_state.after_foreign(host_list);
    PASSES.fetch_add(1, Relaxed);
    DIRECT_PASSES.fetch_add(u64::from(direct), Relaxed);
}

/// For the settings menu: which sharpener runs, or why none.
pub fn status() -> String {
    if strength() <= 0.0 {
        return i18n::text("status.sharpen_off").to_owned();
    }
    let active_mode = mode();
    if let Some(reason) = FAILURES.blocking(active_mode) {
        return match active_mode {
            Mode::Nis => i18n::format("status.sharpen_nis_failed", &[&reason]),
            Mode::Cas => format!("FidelityFX CAS failed ({reason})"),
        };
    }
    match dlss::upscaler() {
        DLSS if LAST_DLSS.load(Relaxed) != 0 => {
            let span = if HDR.load(Relaxed) {
                i18n::text("status.sharpen_mode_hdr")
            } else {
                "SDR"
            };
            match active_mode {
                Mode::Nis => i18n::format("status.sharpen_nis_mode", &[&span]),
                Mode::Cas => format!("FidelityFX CAS ({span})"),
            }
        }
        DLSS => match active_mode {
            Mode::Nis => i18n::text("status.sharpen_nis").to_owned(),
            Mode::Cas => "FidelityFX CAS (DLSS)".to_owned(),
        },
        FSR => i18n::text("status.sharpen_fsr").to_owned(),
        _ => i18n::text("status.sharpen_title_unsupported").to_owned(),
    }
}

/// The report's line (diagnostics builds), once DLSS has evaluated.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if LAST_DLSS.load(Relaxed) == 0 {
        return;
    }
    tracing::debug!(
        "  sharpening ({} on DLSS's picture) per frame: {:.2} passes, {:.2} on NGX's direct output; strength {:.2}; \
         since the start {} inputs made{}",
        mode().label(),
        PASSES.swap(0, Relaxed) as f64 / frames,
        DIRECT_PASSES.swap(0, Relaxed) as f64 / frames,
        strength(),
        MADE.load(Relaxed),
        FAILURES
            .blocking(mode())
            .map_or(String::new(), |why| format!("; given up: {why}")),
    );
}

#[cfg(test)]
mod tests {
    use windows::core::s;

    use super::{NIS_MAIN, NIS_SCALER, source};

    const FP16_MAX: f32 = 65504.0;
    const HDR_COMPRESSION_FACTOR: f32 = 0.282_842_712;

    fn scaler_source(header: bool) -> String {
        let options = format!(
            "#define NIS_SCALER 1\n#define NIS_HDR_MODE {}\n#define NIS_CLAMP_OUTPUT {}\n",
            u8::from(header),
            u8::from(!header)
        );
        options + &NIS_MAIN.replacen("#include \"NIS_Scaler.h\"", NIS_SCALER, 1)
    }

    fn sanitize_finite_non_neg(amount: f32) -> f32 {
        if amount.is_finite() {
            amount.clamp(0.0, FP16_MAX)
        } else {
            0.0
        }
    }

    fn sanitize_finite_linear(amount: f32) -> f32 {
        if amount.is_finite() {
            amount.clamp(-FP16_MAX, FP16_MAX)
        } else {
            0.0
        }
    }

    fn sanitize_finite_gain(amount: f32) -> f32 {
        if amount.is_finite() {
            amount.max(0.0)
        } else {
            1.0
        }
    }

    fn sanitize_linear_rgb(rgb: [f32; 3]) -> [f32; 3] {
        rgb.map(sanitize_finite_linear)
    }

    fn scale_and_clamp_linear_rgb(rgb: [f32; 3], corr: f32) -> [f32; 3] {
        let gain = sanitize_finite_gain(corr);
        sanitize_linear_rgb(rgb.map(|this_rgb| this_rgb * gain))
    }

    fn get_y_linear(rgb: [f32; 3]) -> f32 {
        0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
    }

    fn get_y_linear_hdr(rgb: [f32; 3]) -> f32 {
        let safe = sanitize_linear_rgb(rgb);
        get_y_linear(safe).max(0.0).sqrt() * HDR_COMPRESSION_FACTOR
    }

    fn nvsharpen_linear_hdr(rgb: [f32; 3], old_y: f32, usm_y: f32) -> ([f32; 3], f32) {
        let safe = sanitize_linear_rgb(rgb);
        let k_eps = 1e-4 * HDR_COMPRESSION_FACTOR * HDR_COMPRESSION_FACTOR;
        let new_y = sanitize_finite_non_neg(old_y + usm_y);
        let old_y = sanitize_finite_non_neg(old_y);
        let corr = (new_y * new_y + k_eps) / (old_y * old_y + k_eps);
        (scale_and_clamp_linear_rgb(safe, corr), corr)
    }

    fn nvscaler_linear_hdr(rgb: [f32; 3], operation_y: f32) -> ([f32; 3], f32) {
        let safe = sanitize_linear_rgb(rgb);
        let k_eps = 1e-4;
        let k_norm = 1.0 / HDR_COMPRESSION_FACTOR;
        let operation_yn = sanitize_finite_non_neg(operation_y) * k_norm;
        let corr = (operation_yn * operation_yn + k_eps) / (get_y_linear(safe).max(0.0) + k_eps);
        (scale_and_clamp_linear_rgb(safe, corr), corr)
    }

    fn section_between<'a>(contents: &'a str, begin: &str, finish: &str) -> &'a str {
        let (_, tail) = contents
            .split_once(begin)
            .unwrap_or_else(|| panic!("missing start: {begin}"));
        let (content, _) = tail
            .split_once(finish)
            .unwrap_or_else(|| panic!("missing end: {finish}"));
        content
    }

    #[test]
    fn nis_variants_compile_in_sdr_and_linear_hdr_modes() {
        for (name, src) in [
            ("NVSharpen SDR", source(false)),
            ("NVSharpen linear HDR", source(true)),
            ("NVScaler SDR", scaler_source(false)),
            ("NVScaler linear HDR", scaler_source(true)),
        ] {
            let bytecode = crate::host::compile(&src, s!("main"), s!("cs_5_1"))
                .unwrap_or_else(|error| panic!("{name} failed to compile: {error}"));
            assert!(!bytecode.is_empty(), "{name} produced empty DXBC");
        }
    }

    #[test]
    fn nis_linear_hdr_shader_source_contract() {
        assert!(source(false).starts_with(
            "#define NIS_SCALER 0\n#define NIS_HDR_MODE 0\n#define NIS_CLAMP_OUTPUT 1\n"
        ));
        assert!(source(true).starts_with(
            "#define NIS_SCALER 0\n#define NIS_HDR_MODE 1\n#define NIS_CLAMP_OUTPUT 0\n"
        ));

        let is_finite = section_between(
            NIS_SCALER,
            "NVB isFiniteNVF(NVF v)",
            "NVF sanitizeFiniteNonNeg",
        );
        assert!(is_finite.contains("0x7f800000u"));
        assert!(is_finite.contains("!isnan(v) && !isinf(v)"));

        let sanitize_linear = section_between(
            NIS_SCALER,
            "NVF sanitizeFiniteLinear(NVF v)",
            "NVF sanitizeFiniteGain",
        );
        assert!(sanitize_linear.contains("isFiniteNVF(v)"));
        assert!(sanitize_linear.contains("-65504.0f"));
        assert!(sanitize_linear.contains("65504.0f"));

        let sanitize_rgb = section_between(
            NIS_SCALER,
            "NVF3 sanitizeLinearRGB(NVF3 rgba)",
            "NVF3 scaleAndClampLinearRGB",
        );
        assert!(sanitize_rgb.contains("sanitizeFiniteLinear("));
        assert!(!sanitize_rgb.contains("sanitizeFiniteNonNeg("));

        let scale_clamp = section_between(
            NIS_SCALER,
            "NVF3 scaleAndClampLinearRGB(NVF3 rgba, NVF corr)",
            "NVF getY(NVF3 rgba)",
        );
        assert!(scale_clamp.contains("sanitizeLinearRGB(rgba * sanitizeFiniteGain(corr))"));
        assert!(!scale_clamp.contains("NVF3(0.0f, 0.0f, 0.0f)"));

        let get_y = section_between(
            NIS_SCALER,
            "NVF getY(NVF3 rgba)",
            "NVF getYLinear(NVF3 rgba)",
        );
        let get_y_header =
            section_between(get_y, "#elif NIS_HDR_MODE == NIS_HDR_MODE_LINEAR", "#else");
        assert!(get_y_header.contains("rgba = sanitizeLinearRGB(rgba);"));
        assert!(get_y_header.contains("sqrt(max("));

        let nvscaler = section_between(NIS_SCALER, "void NVScaler(", "void NVSharpen(");
        let nvscaler_header =
            section_between(nvscaler, "#if NIS_HDR_MODE == NIS_HDR_MODE_LINEAR", "#else");
        assert!(nvscaler_header.contains("op.xyz = sanitizeLinearRGB(op.xyz);"));
        assert!(nvscaler_header.contains("scaleAndClampLinearRGB(op.xyz, corr);"));
        assert!(!nvscaler_header.contains("4.0f"));

        let (_, nvsharpen) = NIS_SCALER
            .split_once("void NVSharpen(")
            .expect("NVSharpen present");
        let nvsharpen_header = section_between(
            nvsharpen,
            "#if NIS_HDR_MODE == NIS_HDR_MODE_LINEAR",
            "#else",
        );
        assert!(nvsharpen_header.contains("op.xyz = sanitizeLinearRGB(op.xyz);"));
        assert!(nvsharpen_header.contains("scaleAndClampLinearRGB(op.xyz, corr);"));
        assert!(!nvsharpen_header.contains("4.0f"));
    }

    #[test]
    fn preserves_negative_linear_rgb_and_unclamped_hdr_gain_while_sanitizing_nonfinite() {
        // Negative wide-gamut / TAA ringing channels retain their sign in RGB and luma weighting.
        let negative_channel = [-0.25, 0.5, 0.1];
        assert_eq!(sanitize_linear_rgb(negative_channel), negative_channel);
        let expected_y =
            (0.2126 * -0.25_f32 + 0.7152 * 0.5 + 0.0722 * 0.1).sqrt() * HDR_COMPRESSION_FACTOR;
        assert!((get_y_linear_hdr(negative_channel) - expected_y).abs() < 1e-6);

        // Net-negative luminance clamps only inside sqrt() without zeroing the RGB channels.
        let net_negative = [-0.5, 0.05, 0.0];
        assert_eq!(sanitize_linear_rgb(net_negative), net_negative);
        assert_eq!(get_y_linear_hdr(net_negative), 0.0);
        let (scaled_neg, _) = nvsharpen_linear_hdr(net_negative, 0.0, 0.25);
        assert!(
            scaled_neg[0] < -0.5,
            "negative channel lost its sign: {scaled_neg:?}"
        );
        assert!(
            scaled_neg
                .iter()
                .all(|this_scaled_neg| this_scaled_neg.is_finite()
                    && (-FP16_MAX..=FP16_MAX).contains(this_scaled_neg))
        );

        // Dim pixel next to bright edge legitimately needs corr > 4.0.
        let dimension_rgb = [0.001, 0.001, 0.001];
        let old_y = get_y_linear_hdr(dimension_rgb);
        let target_y = get_y_linear_hdr([1.0, 1.0, 1.0]);
        let (sharpened, sharpen_corr) =
            nvsharpen_linear_hdr(dimension_rgb, old_y, target_y - old_y);
        assert!(
            sharpen_corr > 4.0,
            "expected corr > 4.0, got {sharpen_corr}"
        );
        assert!(
            sharpened[0] > 0.5,
            "expected unclipped HDR boost, got {sharpened:?}"
        );

        let (scaled, scaler_corr) = nvscaler_linear_hdr(dimension_rgb, target_y);
        assert!(
            scaler_corr > 4.0,
            "expected scaler corr > 4.0, got {scaler_corr}"
        );
        assert!(
            scaled[0] > 0.5,
            "expected unclipped NVScaler boost, got {scaled:?}"
        );

        // Non-finite inputs become 0.0, and huge finite values clamp within [-65504, 65504].
        assert_eq!(
            sanitize_linear_rgb([f32::NAN, f32::INFINITY, f32::NEG_INFINITY]),
            [0.0; 3]
        );
        assert_eq!(
            sanitize_linear_rgb([100_000.0, -100_000.0, 12.5]),
            [FP16_MAX, -FP16_MAX, 12.5]
        );
        let (clamped, _) = nvsharpen_linear_hdr([100.0, -100.0, 1.0], old_y, target_y - old_y);
        assert_eq!(clamped[0], FP16_MAX);
        assert_eq!(clamped[1], -FP16_MAX);
        assert!((clamped[2] - sharpen_corr).abs() < 1e-2);

        let (nonfinite_sharpen, _) = nvsharpen_linear_hdr(
            [f32::NAN, -0.25, f32::INFINITY],
            f32::NAN,
            f32::NEG_INFINITY,
        );
        assert_eq!(nonfinite_sharpen, [0.0, -0.25, 0.0]);
        let (nonfinite_scaler, _) =
            nvscaler_linear_hdr([f32::NEG_INFINITY, 0.5, f32::NAN], f32::NAN);
        assert!(
            nonfinite_scaler
                .iter()
                .all(|this_nonfinite_scaler| this_nonfinite_scaler.is_finite())
        );
        assert_eq!(nonfinite_scaler[0], 0.0);
        assert_eq!(nonfinite_scaler[2], 0.0);
    }
    #[test]
    fn cas_shaders_compile_for_sdr_and_hdr() {
        for header in [false, true] {
            let source = super::cas_source(header);
            let bytecode =
                crate::host::compile(&source, s!("main"), s!("cs_5_1")).unwrap_or_else(|error| {
                    panic!("CAS cs_5_1 compile failed (hdr={header}): {error}")
                });
            assert!(!bytecode.is_empty(), "empty CAS bytecode (hdr={header})");
        }
    }

    #[test]
    fn a_backend_failure_leaves_the_other_backend_running() {
        use super::{Failures, Mode, Scope};
        let nis_failed = Failures::new();
        assert!(nis_failed.give_up(Scope::Backend(Mode::Nis), "nis pipeline".to_owned()));
        assert_eq!(nis_failed.blocking(Mode::Nis), Some("nis pipeline"));
        assert_eq!(nis_failed.blocking(Mode::Cas), None);

        let cas_failed = Failures::new();
        assert!(cas_failed.give_up(Scope::Backend(Mode::Cas), "cas root signature".to_owned()));
        assert_eq!(cas_failed.blocking(Mode::Cas), Some("cas root signature"));
        assert_eq!(cas_failed.blocking(Mode::Nis), None);
        assert!(!cas_failed.give_up(Scope::Backend(Mode::Cas), "again".to_owned()));
        assert_eq!(cas_failed.blocking(Mode::Cas), Some("cas root signature"));
    }

    #[test]
    fn a_shared_failure_stops_both_backends_and_is_named_first() {
        use super::{Failures, Mode, Scope};
        let failures = Failures::new();
        assert_eq!(
            (failures.blocking(Mode::Nis), failures.blocking(Mode::Cas)),
            (None, None)
        );
        assert!(failures.give_up(Scope::Backend(Mode::Cas), "cas pipeline".to_owned()));
        assert!(failures.give_up(Scope::Shared, "heap".to_owned()));
        assert_eq!(failures.blocking(Mode::Nis), Some("heap"));
        assert_eq!(failures.blocking(Mode::Cas), Some("heap"));
    }

    #[test]
    fn each_backend_serializes_its_own_root_signature() {
        use super::{Mode, root_signature_blob};
        let size = |chosen_mode| {
            let blob = root_signature_blob(chosen_mode)
                .unwrap_or_else(|error| panic!("{chosen_mode:?} root signature: {error}"));
            unsafe { blob.GetBufferSize() }
        };
        let (nis, cas) = (size(Mode::Nis), size(Mode::Cas));
        assert!(cas > 0);
        assert!(
            nis > cas,
            "NIS carries a static sampler CAS does not ({nis} vs {cas})"
        );
    }

    #[test]
    fn ngx_writes_the_pass_input_only_for_a_whole_sdr_rgba16f_uav_on_nvidia_without_renodx() {
        use super::{Route, direct_output, full_output};
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let size = [3440, 1440];
        let d3_d12_resource_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 3440,
            Height: 1440,
            MipLevels: 1,
            DepthOrArraySize: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        assert!(full_output(&d3_d12_resource_desc, size));
        assert!(!full_output(&d3_d12_resource_desc, [3400, 1440]));
        assert!(!full_output(&d3_d12_resource_desc, [3440, 1439]));
        for another in [
            D3D12_RESOURCE_DESC {
                Format: DXGI_FORMAT_R16G16B16A16_TYPELESS,
                ..d3_d12_resource_desc
            },
            D3D12_RESOURCE_DESC {
                Format: DXGI_FORMAT_R11G11B10_FLOAT,
                ..d3_d12_resource_desc
            },
            D3D12_RESOURCE_DESC {
                Format: DXGI_FORMAT_R10G10B10A2_UNORM,
                ..d3_d12_resource_desc
            },
            D3D12_RESOURCE_DESC {
                MipLevels: 2,
                ..d3_d12_resource_desc
            },
            D3D12_RESOURCE_DESC {
                DepthOrArraySize: 2,
                ..d3_d12_resource_desc
            },
            D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
                ..d3_d12_resource_desc
            },
            D3D12_RESOURCE_DESC {
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..d3_d12_resource_desc
            },
            D3D12_RESOURCE_DESC {
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 2,
                    Quality: 0,
                },
                ..d3_d12_resource_desc
            },
            D3D12_RESOURCE_DESC {
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 1,
                },
                ..d3_d12_resource_desc
            },
        ] {
            assert!(!full_output(&another, size), "{another:?}");
            assert!(!direct_output(
                &another,
                size,
                Route {
                    allowed: true,
                    hdr: false,
                    renodx: false,
                    copy_only: false,
                    nvidia: true
                }
            ));
        }
        let open = Route {
            allowed: true,
            hdr: false,
            renodx: false,
            copy_only: false,
            nvidia: true,
        };
        assert!(direct_output(&d3_d12_resource_desc, size, open));
        for closed in [
            Route {
                allowed: false,
                ..open
            },
            Route { hdr: true, ..open },
            Route {
                renodx: true,
                ..open
            },
            Route {
                copy_only: true,
                ..open
            },
            Route {
                nvidia: false,
                ..open
            },
        ] {
            assert!(!direct_output(&d3_d12_resource_desc, size, closed));
        }
    }

    #[test]
    fn copy_and_diagnostic_labels_name_the_active_backend() {
        use super::Mode;
        assert_eq!(Mode::Nis.label(), "NVIDIA Image Scaling");
        assert_eq!(Mode::Cas.label(), "FidelityFX CAS");
    }

    #[test]
    fn cas_mode_env_parsing_defaults_to_cas_and_honors_nis_override() {
        use super::{Mode, resolve_mode};
        assert_eq!(resolve_mode(None, None), Mode::Cas);
        assert_eq!(resolve_mode(Some(""), None), Mode::Cas);
        assert_eq!(resolve_mode(Some("default"), None), Mode::Cas);
        assert_eq!(resolve_mode(Some(""), Some("0")), Mode::Nis);
        assert_eq!(resolve_mode(Some("nis"), None), Mode::Nis);
        assert_eq!(resolve_mode(Some("nis"), Some("1")), Mode::Nis);
        assert_eq!(resolve_mode(Some("CAS"), None), Mode::Cas);
        assert_eq!(resolve_mode(Some("fidelityfx"), None), Mode::Cas);
        assert_eq!(resolve_mode(Some("ffx"), Some("0")), Mode::Cas);
        assert_eq!(resolve_mode(None, Some("1")), Mode::Cas);
        assert_eq!(resolve_mode(None, Some("true")), Mode::Cas);
        assert_eq!(resolve_mode(None, Some("ON")), Mode::Cas);
        assert_eq!(resolve_mode(None, Some("off")), Mode::Nis);
    }

    #[test]
    fn cas_runtime_mode_switch_and_config_packing() {
        use super::{Mode, ask_mode, cas_config, mode, set_mode};
        let previous = mode();
        set_mode(Mode::Cas);
        assert_eq!(mode(), Mode::Cas);
        set_mode(Mode::Nis);
        assert_eq!(mode(), Mode::Nis);
        ask_mode(Some("cas"));
        assert_eq!(mode(), Mode::Cas);
        ask_mode(None);
        assert_eq!(mode(), super::default_mode());
        set_mode(previous);

        let config = cas_config(0.65, 3840, 2160, true);
        assert_eq!(
            (config.width, config.height, config.hdr_mode),
            (3840, 2160, 1)
        );
        assert!((config.sharpness - 0.65).abs() < 1e-6);
        assert_eq!(cas_config(f32::NAN, 1920, 1080, false).sharpness, 0.0);
        assert_eq!(cas_config(2.5, 1920, 1080, false).sharpness, 1.0);
    }

    #[test]
    fn cas_hdr_compress_expand_is_monotonic_finite_and_invertible() {
        const CAS_HDR_U_MAX: f32 = 0.9961081;
        let compress = |amount: f32| -> f32 {
            let sqrt_result = amount.max(0.0).sqrt();
            sqrt_result / (1.0 + sqrt_result)
        };
        let expand = |u: f32| -> f32 {
            let cl = u.clamp(0.0, CAS_HDR_U_MAX);
            let s = cl / (1.0 - cl).max(1e-4);
            (s * s).min(FP16_MAX)
        };
        let mut last_u = -1.0_f32;
        for &item in &[
            0.0_f32, 0.01, 0.18, 1.0, 10.0, 100.0, 1000.0, 10000.0, FP16_MAX,
        ] {
            let u = compress(item);
            assert!(u.is_finite() && (0.0..=1.0).contains(&u), "c={item} u={u}");
            assert!(u > last_u, "non-monotonic at c={item}: {u} <= {last_u}");
            last_u = u;
            let back = expand(u);
            assert!(back.is_finite() && (0.0..=FP16_MAX).contains(&back));
            let relative_error = if item > 1.0 {
                (back - item).abs() / item
            } else {
                (back - item).abs()
            };
            assert!(
                relative_error < 1e-3,
                "round-trip mismatch c={item} -> u={u} -> back={back}"
            );
        }
        assert_eq!(expand(1.5), FP16_MAX);
        assert_eq!(expand(-0.5), 0.0);
    }
}
