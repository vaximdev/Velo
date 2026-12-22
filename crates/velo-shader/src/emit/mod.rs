//! DXIL emission (decision 0003, step 3): a console vertex, pixel, compute
//! or mesh shader as a PC DXIL container (SM 6.6) that host D3D12 accepts.
//! Compute shaders keep the console's thread-group size; one that depends
//! on the lane layout (cross-lane operations) declares the console's wave
//! size (`WaveSize`), so the host device must support it.
//!
//! What the host binds for a translated shader ([`HostShader`]):
//!
//! * **User data** at `b0, space 0` (32-bit root constants or a constant
//!   buffer, per stage): dword `index` holds a root parameter's value, as
//!   [`UserData`] lists. A root-constant dword is the constant. A view
//!   table (CBV/SRV/UAV) is the byte offset of its list in
//!   `t<`[`SLOT_TABLES`]`>` times 8 (below); a sampler table is the byte
//!   offset of its first descriptor in its heap, the descriptor index times
//!   16 (the console's descriptor size). The code adds offsets in the
//!   console's units (32 bytes a view descriptor, 16 a sampler). The heap
//!   bases of dynamic resources are 0 and not listed.
//! * **Descriptors** through SM 6.6 `ResourceDescriptorHeap[]` and
//!   `SamplerDescriptorHeap[]`. The root signature needs
//!   `CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` and `SAMPLER_HEAP_DIRECTLY_INDEXED`.
//!   - A view descriptor loaded through a root parameter of type `Table` is
//!     the view at the heap slot the host wrote in dword (address / 32) of
//!     the raw buffer `t<`[`SLOT_TABLES`]`>` in [`ROOT_CBV_SPACE`] (listed
//!     in [`HostShader::root_srvs`]): the stage's lists of host view slots,
//!     one per view table.
//!   - A table's constant view is no descriptor of its own: the dword of
//!     its list says where its constants lie, in the raw view of the title
//!     memory the card reads in place ([`heap_view_slot`], by offset:
//!     [`CONSTANTS_IN_HEAP`]) or at the start of a raw view the host made
//!     for them, and the scalar loads of the console code read raw bytes
//!     there.
//!   - A sampler descriptor through a table, and any descriptor through the
//!     heap itself (root types `ResourceHeap`, `SamplerHeap`: an index the
//!     program computes), is at the index the console address gives: the
//!     host heaps keep the title's order for the title's own slots. A
//!     computed view index is clamped to [`view_title_limit`], the null
//!     slot that ends the title's slots in the host heap.
//! * **Immediate samplers** as static samplers `s<n>, space 0`, `n` the
//!   position in [`HostShader::samplers`] (the console sampler words) and
//!   [`HostShader::static_samplers`] (the same decoded into a D3D12 static
//!   sampler description). Comparison sampling: an
//!   immediate sampler it uses has a comparison filter there (bit 0x80);
//!   a heap sampler it uses must be a comparison sampler on the host.
//! * **Root CBVs and root SRVs** (raw buffers) as root descriptors
//!   `b<i>` / `t<i>` in [`ROOT_CBV_SPACE`], `i` the title's root parameter
//!   index ([`HostShader::root_cbvs`], [`HostShader::root_srvs`]); the
//!   address the title sets is the buffer's.
//! * **Vertex fetch**. The title's mesh and
//!   vertex programs fetch vertices themselves with typed-format loads
//!   (`tbuffer_load_format_*`): the format (8_8_8_8 unorm, 16_16 snorm,
//!   2_10_10_10 unorm, 8_8_8_8 and 16_16_16_16 uint...) is in the
//!   instruction, so the translation reads raw bytes and converts them
//!   itself. Their descriptors are built around a root SRV (stride 1, no
//!   record limit): the host binds the root SRV `t<slot>` above with the
//!   address the title sets, nothing more. The vertex index, the stride
//!   and the attribute offset are the shader's own arithmetic on data in
//!   that buffer (per-stream headers), not descriptor fields.
//! * **Buffer views in the heap** are declared by how the shader reads
//!   them: raw (ByteAddressBuffer) for dword loads and stores, atomics and
//!   typed-format loads without an index; structured with the used-resource
//!   entry's stride when indexed; typed with four 32-bit float channels for
//!   `buffer_load_format_*` and `buffer_store_format_*`. The host's view at
//!   that index must be of that kind and start at the console descriptor's
//!   base address (raw: `R32_TYPELESS` with the raw flag), whatever kind the
//!   title's view description says. Typed-format loads from heap
//!   descriptors (1,024 world compute programs, ray-tracing material
//!   resolves) read raw views this way.
//!
//! * **Texture atomics** use a scalar integer UAV. The host binds R32_UINT
//!   for 32-bit operations and R32G32_UINT for 64-bit operations. The latter
//!   require SM 6.6 atomic support on typed and descriptor-heap resources.
//!
//! Entry points: [`translate`] (container bytes as the title passes them
//! at pipeline creation → [`HostShader`]), [`emit`] (the same with the
//! earlier stages already run). The root constants of each stage must
//! cover [`HostShader::user_data_dwords`]. Stability: these types and the
//! binding scheme are what pipeline creation builds on; changes are
//! announced.
//! * **Signatures** as the console container has them (same semantics,
//!   registers and masks), so the input layout and stage linking are the
//!   title's; pixel outputs are plain 32-bit values.
//! * **Mesh shaders** ([`HwStage::Ms`], `ms_6_6`): user data and
//!   descriptors as above (the root constants visible to the mesh stage);
//!   the pipeline is a mesh pipeline (pipeline-state stream, no input
//!   layout) with the title's pixel shader. The thread group is the
//!   console's in lanes (`[numthreads]` in the DXIL), the vertex and
//!   primitive maxima its own, triangles only, no wave size required. The
//!   console numbers groups in x only: the draw path passes the title's
//!   count as `DispatchMesh(x, 1, 1)`. Per-primitive outputs (`PSG1`) are
//!   the console's, without `SV_PrimitiveID` and `SV_CullPrimitive` (the
//!   console never exports them).
//! * **Rectangle lists** ([`rect_list_gs`], `gs_6_6`): the console draws a
//!   rectangle from three vertices; the host has no such topology. A
//!   pipeline the title makes for rectangles (topology type 19) gets a
//!   geometry shader of ours between the translated vertex and pixel
//!   shaders and draws triangle lists with the title's own vertex counts.
//!   It binds nothing.

mod alike;
mod bitcode;
/// Typed buffer accesses run on the host GPU (normalized codes, d16 data).
#[cfg(test)]
mod buffer_tests;
pub(crate) mod by_hash;
#[cfg(test)]
mod execz_tests;
#[cfg(test)]
mod partial_wave_tests;
#[cfg(test)]
mod user_zero_rows_tests;
use crate::det::HashMap;
use crate::det::HashSet;
use crate::dxbc;
use crate::native::ComputeIo;
use crate::native::StageIo;
use crate::native_programs;
use crate::resource::RootIndexedView;
use crate::spill;
use crate::with_translation_setting;
pub use by_hash::{RR_RAW, RrRaw, rr_raw, rr_raw as rr_raw_for};
pub use by_hash::{
    RrRtBlend, RrStrip, code_key, parse_rr_rt_blend, rr_rt_blend, rr_strip, rules_for,
    shadow_atlas_layout_hashes, submerged_volume_columns_hash,
};
use std::cell::Cell;
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::ptr;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;
use std::thread::LocalKey;

static HOST_NVIDIA_WINDOWS_STATE: AtomicBool = AtomicBool::new(false);

/// Records whether the host is native Windows NVIDIA (mirrors into `by_hash`).
pub fn set_host_nvidia_windows(enabled: bool) {
    HOST_NVIDIA_WINDOWS_STATE.store(enabled, Ordering::Relaxed);
    by_hash::set_host_nvidia_windows(enabled);
}

/// Returns whether the host is native Windows NVIDIA.
pub fn host_nvidia_windows() -> bool {
    HOST_NVIDIA_WINDOWS_STATE.load(Ordering::Relaxed)
}
mod const_fold;
pub mod sites;
pub use const_fold::{
    ConstAssumption, ConstAssumptions, ConstKind, translate_with_const_assumptions,
};
mod container;
mod counted;
mod f16native;
pub mod hdr_join;
#[cfg(any(feature = "host", all(test, windows)))]
pub mod host;
mod interphigh;
mod join;
mod lower;
mod made;
mod meshexact;
mod own_bits;
mod rect;
mod sampler;
mod shader;
mod threading;
pub(crate) mod tile_balance;
pub mod validator;
mod wave;

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, RootType};
use crate::{ShaderError, io, ir, resource, structure};

pub use interphigh::{
    InterpHigh, interp_high_half, interp_high_half_setting, summary as interp_high_half_summary,
};
pub use lower::{
    bvh_fences_enabled, coherent_views_enabled, heap_first_lane, host_float_bits, host_is_amd,
    host_nvidia, host_uses_wave32, set_host_amd, set_host_max_wave, set_host_nvidia,
};
pub use meshexact::{MeshExact, mesh_exact, mesh_exact_setting, summary as mesh_exact_summary};
pub use rect::{
    PsRectInfo, RECT_MS_GROUP_RECTS, RECT_MS_MAX_GROUPS_X, RectTransform, inspect_ps_for_rect,
    rect_list_gs, vs_dxil_zero_gs_eligible,
};
pub use sampler::{SamplerWords, StaticSampler, TITLE_SAMPLERS};
pub use shader::{
    BYTES_IN_HEAP, CONSTANTS_IN_HEAP, CONSTANTS_REACH, FLAT_TABLE_MAX_ENTRIES, FLAT_TABLE_SPACE,
    MAX_FLAT_TABLES_COMPUTE, MAX_FLAT_TABLES_GRAPHICS, MAX_STATIC_SRVS, MAX_STATIC_SRVS_CS,
    MAX_STATIC_SRVS_MAX, MAX_STATIC_SRVS_PS, MAX_STATIC_UAVS, MEMORY_FAULTS, MEMORY_PAGES,
    PROMO_CBV_MAX_BYTES, PROMO_CBV_SPACE, PromoCbv, ROOT_CBV_SPACE, SAMPLER_SPACE, SHIFT_STRUCTURE,
    SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES, SLOT_STRIDES_COUNT, SLOT_TABLES,
    STATIC_VIEW_SPACE, StaticView, TABLE_SLOT_MASK, USER_DATA_SPACE, USER_GROUP_BASE,
    USER_MEMORY_BASE, USER_PROMO_DELTAS, USER_PROMO_DELTAS_WIDE, USER_QUAD_MASK, USER_VIEW_ADDRESS,
    USER_VIEW_BIAS, USER_ZERO, VIEW_CONSTANT, VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS,
    heap_view_slot, set_view_heap_limit, set_view_title_limit, stage_max_promo,
    stage_max_static_srvs, view_heap_limit, view_title_limit,
};
pub use shader::{LOOP_REPORT_ENTRIES, loop_report_read, loop_report_slot};
pub use shader::{RECT_DRAW_BYTES, RECT_DRAW_DWORDS, RECT_DRAW_REGISTER, RECT_DRAW_SPACE};

/// The loop limit without an override: 2^20.
pub const DEFAULT_LOOP_LIMIT: u32 = lower::LOOP_LIMIT;

/// The iteration count after which a translated loop is left, per lane and
/// per entry into the loop: [`DEFAULT_LOOP_LIMIT`].
///
/// With the `diagnostics` feature, `VELO_SHADER_LOOP_LIMIT` (decimal or
/// `0x` hex, at least 1) sets it instead. A loop that hits the limit in
/// every lane of a full-screen pass still runs for seconds (2^20 times a
/// 4K screen is about 10^13 iterations); a much lower limit shows whether
/// such loops are what makes a frame slow. The value is part of the
/// translation, so the shader cache must key on it (`velo-gpu`'s does).
pub fn loop_limit() -> u32 {
    static LIMIT: OnceLock<u32> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if cfg!(feature = "diagnostics") {
            parse_loop_limit(env::var("VELO_SHADER_LOOP_LIMIT").ok().as_deref())
        } else {
            lower::LOOP_LIMIT
        }
    })
}

/// Whether a lane stopped by the iteration limit ([`loop_limit`]) says so:
/// with the `diagnostics` feature and `VELO_LOOP_REPORT` set (not `0`),
/// the back edge that stops it stores the program's hash and the loop
/// header's console offset into the host's report buffer
/// ([`loop_report_slot`], `shader::Shader::report_loop`), and the host says
/// each loop once (`velo-gpu`'s `loopreport`). So one run names every
/// program whose loop ends at the limit and not by its own test: a
/// translation that does not end (a value two host waves do not share), or
/// a count read from data the host has not got. The store changes the
/// translation, so the switch is part of the shader cache's key
/// ([`crate::SWITCHES`]); a pixel program with it writes a view, which the
/// card may run without early depth tests.
pub fn loop_report() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics")
            && env::var_os("VELO_LOOP_REPORT").is_some_and(|value| value != "0")
    })
}

/// The clean-up passes that run over a translated program before it is
/// written (`bitcode::opt`): a set of that module's pass bits. Every pass
/// is exact, so the switch is for telling a translator fault from a
/// clean-up fault, and for measuring what the clean-up is worth.
/// `VELO_SHADER_OPT`:
/// - unset: every pass.
/// - `0`: none (the module as the lowering made it).
/// - a number (decimal or `0x` hex): those passes; 1 dead code, 2 constants
///   and identities, 4 one instruction for one value, 8 what a branch taken
///   says about its condition, 16 one read for one place within a block,
///   32 a first-lane read of two host waves without the round that asks
///   which half has a lane (where every lane has one).
///   64 one read for one place of a buffer the program cannot change,
///   over the blocks above it.
///
/// Part of the translation: the shader cache keys on it (`velo-gpu`'s
/// does).
/// Whether the host device supports SM 6.2 native 16-bit shader ops
/// (`D3D12_OPTIONS4::Native16BitShaderOpsSupported`).
/// 0 = unknown (offline translator: assumed off unless set), 1 = yes, 2 = no.
static HOST_NATIVE_16BIT: AtomicU8 = AtomicU8::new(0);

/// Records whether the host device supports native 16-bit shader operations.
pub fn set_host_native_16bit(enabled: bool) {
    HOST_NATIVE_16BIT.store(if enabled { 1 } else { 2 }, Ordering::Relaxed);
}

/// Whether the host device reported native 16-bit shader ops support.
pub fn host_native_16bit() -> bool {
    HOST_NATIVE_16BIT.load(Ordering::Relaxed) == 1
}

/// Whether exact native SM 6.2 `half` ALU lowering (`v_add_f16`, `v_sub_f16`,
/// `v_subrev_f16`, `v_mul_f16`, `v_pk_add_f16`, `v_pk_mul_f16`) is active.
/// Default ON when the host device supports `Native16BitShaderOpsSupported`;
/// set `VELO_NATIVE_F16=0` to disable.
pub(crate) fn native_f16() -> bool {
    static ALLOW: OnceLock<bool> = OnceLock::new();
    let allow = *ALLOW.get_or_init(|| {
        !env::var("VELO_NATIVE_F16").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"))
    });
    if !allow {
        return false;
    }
    match by_hash::tune_table::current_tune().and_then(|tv| tv.native_f16) {
        Some(by_hash::tune_table::NativeF16Mode::Off) => false,
        Some(
            by_hash::tune_table::NativeF16Mode::Basic6
            | by_hash::tune_table::NativeF16Mode::ExpandedFma,
        )
        | None => host_native_16bit(),
    }
}

pub(crate) fn native_f16_expanded_fma() -> bool {
    native_f16() && native_f16_ext_on()
}

pub(crate) fn native_f16_ext_on() -> bool {
    match by_hash::tune_table::current_tune().and_then(|tv| tv.native_f16) {
        Some(by_hash::tune_table::NativeF16Mode::ExpandedFma) => true,
        Some(
            by_hash::tune_table::NativeF16Mode::Off | by_hash::tune_table::NativeF16Mode::Basic6,
        ) => false,
        None => e3_native_f16_ext_enabled(),
    }
}

pub(crate) fn mesh_fold_dyn() -> bool {
    match by_hash::tune_table::current_tune().and_then(|tv| tv.mesh_fold) {
        Some(
            by_hash::tune_table::MeshFoldMode::V1DynTrip
            | by_hash::tune_table::MeshFoldMode::V2UniformHoist,
        ) => true,
        Some(by_hash::tune_table::MeshFoldMode::Off | by_hash::tune_table::MeshFoldMode::V1) => {
            false
        }
        None => e3_mesh_fold_dyn_enabled(),
    }
}

pub(crate) fn demand_sink_exit_loads_on() -> bool {
    match by_hash::tune_table::current_tune().and_then(|tv| tv.demand_sink) {
        Some(by_hash::tune_table::DemandSinkMode::ExitLoadsOnly) => true,
        Some(
            by_hash::tune_table::DemandSinkMode::Off
            | by_hash::tune_table::DemandSinkMode::CertainLoads,
        ) => false,
        None => e3_demand_sink_enabled(),
    }
}

/// Whether `FLM3` non-finite taint analysis and post-guard `FMad` fusion for
/// `v_mul_legacy_f32`/`v_mad_legacy_f32`/`v_mac_legacy_f32` are enabled.
/// Suppressed by default when `W14-FINITE-LEGACY-MUL` (Bitwuzla QF_BVFP 0-ULP) is active;
/// set `VELO_FLM3=1` to force LC2's eager pass or `VELO_FLM3=0` to disable.
pub(crate) fn flm3_enabled() -> bool {
    static ENV: OnceLock<Option<bool>> = OnceLock::new();
    match *ENV.get_or_init(|| {
        env::var("VELO_FLM3")
            .ok()
            .filter(|item| !item.trim().is_empty())
            .map(|v| {
                !matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "off" | "false" | "no"
                )
            })
    }) {
        Some(or_initial) => or_initial,
        None => !w14_finite_legacy_mul_enabled(),
    }
}

/// Fast-math bitcode flag mode controlled by `VELO_FAST_FP`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FastFpMode {
    /// Legacy `fmf::ARCP` only (exact pre-Wave-C behavior).
    Off,
    /// NaN/Inf-preserving subset (`NoSignedZeros | AllowReciprocal`, `0x18`, without `nnan`/`ninf`
    /// or `UnsafeAlgebra`) outside `strict_fp_insts()`.
    Safe,
    /// Full LLVM 3.7 `fast` (`0x1f`) outside `strict_fp_insts()` (default ON on NVIDIA, OFF on AMD).
    Full,
}

impl FastFpMode {
    pub(crate) fn fmf_bits(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Safe => bitcode::fmf::SAFE,
            Self::Full => bitcode::fmf::FAST,
        }
    }
}

/// Pure policy helper for [`fast_fp_mode`].
/// Default ON (`Full`) on non-AMD (NVIDIA/offline) and OFF on AMD, matching Vodka `mod.rs:315-328`.
pub(crate) fn parse_fast_fp_mode(value: Option<&str>, is_amd: bool) -> FastFpMode {
    let default = if is_amd {
        FastFpMode::Off
    } else {
        FastFpMode::Full
    };
    let Some(raw_value) = value.map(str::trim).filter(|item| !item.is_empty()) else {
        return default;
    };
    match raw_value.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => FastFpMode::Off,
        "safe" => FastFpMode::Safe,
        "1" | "on" | "full" | "true" | "yes" => FastFpMode::Full,
        _ => default,
    }
}

/// Pure policy helper for [`flm3_fast_enabled`].
/// Default ON on non-AMD (NVIDIA/offline) and OFF on AMD, matching Vodka `mod.rs:315-328`.
pub(crate) fn parse_flm3_fast(value: Option<&str>, is_amd: bool) -> bool {
    let default = !is_amd;
    let Some(raw_value) = value.map(str::trim).filter(|item| !item.is_empty()) else {
        return default;
    };
    match raw_value.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => false,
        "1" | "on" | "true" | "yes" => true,
        _ => default,
    }
}

thread_local! {
    static FAST_FP_OVR: std::cell::Cell<Option<FastFpMode>> = const { std::cell::Cell::new(None) };
    static FLM3_FAST_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Active `VELO_FAST_FP` mode (`off`/`0`, `safe`, `on`/`1`/`full`).
/// Default ON (`Full`) on NVIDIA/non-AMD, OFF on AMD.
pub fn fast_fp_mode() -> FastFpMode {
    if let Some(chosen_mode) = FAST_FP_OVR.with(|c| c.get()) {
        return chosen_mode;
    }
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_FAST_FP").ok());
    parse_fast_fp_mode(or_initial.as_deref(), host_is_amd())
}

pub(crate) fn fast_fp_flags() -> u8 {
    fast_fp_mode().fmf_bits()
}

pub fn with_fast_fp<R>(chosen_mode: FastFpMode, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&FAST_FP_OVR, Some(chosen_mode), callback)
}

/// Whether Vodka-style depth-3 finite-taint legacy-mul pruning (`VELO_FLM3_FAST`) is active.
/// `0`/`off` keeps strictly sound `FLM3` (`Log` positive-bound fix + 2048 budget);
/// `1`/`on` enables depth-3 finite-taint while strictly preserving `SOUND_LEGACY_MULS`
/// and `CLASS_CONE_MUL` (`isSpecialFloat`/`ord`/`uno`) protection.
/// Default ON on NVIDIA/non-AMD, OFF on AMD.
pub fn flm3_fast_enabled() -> bool {
    if let Some(v) = FLM3_FAST_OVR.with(|c| c.get()) {
        return v;
    }
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_FLM3_FAST").ok());
    parse_flm3_fast(or_initial.as_deref(), host_is_amd())
}

pub fn with_flm3_fast<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&FLM3_FAST_OVR, Some(enabled), callback)
}

thread_local! {
    static WAVE_FAST_SKIP_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static LOOP_LIGHTING_GATES_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static LIGHTING_GATES_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static PIXEL_WAVE_SKIP_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn parse_nv_default_on(contents: Option<&str>, is_amd: bool) -> bool {
    match contents.map(str::trim).filter(|item| !item.is_empty()) {
        Some(v)
            if matches!(
                v.to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            ) =>
        {
            false
        }
        Some(v) if matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes") => true,
        _ => !is_amd,
    }
}

/// Whether `guarded.rs` dynamic `waveAnyTrue` fast-skip branches (`VELO_WAVE_FAST_SKIP`) are active.
/// Default ON on NVIDIA/non-AMD, OFF on AMD (`=0`/`off` disables).
pub fn wave_fast_skip_enabled() -> bool {
    if let Some(v) = WAVE_FAST_SKIP_OVR.with(|c| c.get()) {
        return v;
    }
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_WAVE_FAST_SKIP").ok());
    parse_nv_default_on(or_initial.as_deref(), host_is_amd())
}

pub fn with_wave_fast_skip<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&WAVE_FAST_SKIP_OVR, Some(enabled), callback)
}

/// Whether `guarded.rs` may place fast-skip gates inside natural loops (`VELO_LOOP_LIGHTING_GATES`).
/// Default ON on NVIDIA/non-AMD, OFF on AMD (`=0`/`off` disables).
pub fn loop_lighting_gates_enabled() -> bool {
    if let Some(v) = LOOP_LIGHTING_GATES_OVR.with(|c| c.get()) {
        return v;
    }
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_LOOP_LIGHTING_GATES").ok());
    parse_nv_default_on(or_initial.as_deref(), host_is_amd())
}

pub fn with_loop_lighting_gates<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&LOOP_LIGHTING_GATES_OVR, Some(enabled), callback)
}

/// Master switch for `guarded.rs` (`VELO_LIGHTING_GATES`).
/// Unset follows `wave_fast_skip_enabled()`; `0`/`off` disables all lighting gates.
pub fn lighting_gates_enabled() -> bool {
    if let Some(v) = LIGHTING_GATES_OVR.with(|c| c.get()) {
        return v;
    }
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_LIGHTING_GATES").ok());
    match or_initial
        .as_deref()
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        Some(v)
            if matches!(
                v.to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            ) =>
        {
            false
        }
        Some(_) => true,
        None => wave_fast_skip_enabled(),
    }
}

pub fn with_lighting_gates<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&LIGHTING_GATES_OVR, Some(enabled), callback)
}

/// Opt-in uniform-only gating on pixel stages (`VELO_PIXEL_WAVE_SKIP=1`, default OFF).
pub fn pixel_wave_skip_enabled() -> bool {
    if let Some(v) = PIXEL_WAVE_SKIP_OVR.with(|c| c.get()) {
        return v;
    }
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_PIXEL_WAVE_SKIP").ok());
    or_initial
        .as_deref()
        .map(str::trim)
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

pub fn with_pixel_wave_skip<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&PIXEL_WAVE_SKIP_OVR, Some(enabled), callback)
}

thread_local! {
    static WAVEC_OPT_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static ABI_WIDE_LOADS_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static NEXTGEN_CODEGEN_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static GFX_REG_OPT_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Master switch for Wave C Lane 4 (Vodka Bucket D) default-ON `opt.rs` passes (`VELO_WAVEC_OPT`).
/// Default ON on NVIDIA/non-AMD, OFF on AMD (`=0`/`off` disables all Bucket D `opt.rs` passes).
pub fn wavec_opt_enabled() -> bool {
    if let Some(v) = WAVEC_OPT_OVR.with(|c| c.get()) {
        return v;
    }
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_WAVEC_OPT").ok());
    parse_nv_default_on(or_initial.as_deref(), host_is_amd())
}

pub fn with_wavec_opt<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&WAVEC_OPT_OVR, Some(enabled), callback)
}

fn parse_sub_opt(contents: Option<&str>) -> bool {
    if !wavec_opt_enabled() {
        return false;
    }
    match contents.map(str::trim).filter(|item| !item.is_empty()) {
        Some(v)
            if matches!(
                v.to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            ) =>
        {
            false
        }
        _ => true,
    }
}

/// `VELO_ABI_WIDE_LOADS`: default-ON when `wavec_opt_enabled()` (`fuse_cbuffer_rows`, `local_heap_values`, `forward_raw_lanes`).
pub fn abi_wide_loads_enabled() -> bool {
    if let Some(v) = ABI_WIDE_LOADS_OVR.with(|c| c.get()) {
        return v;
    }
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_ABI_WIDE_LOADS").ok());
    parse_sub_opt(or_initial.as_deref())
}

pub fn with_abi_wide_loads<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&ABI_WIDE_LOADS_OVR, Some(enabled), callback)
}

/// `VELO_NEXTGEN_CODEGEN`: default-ON when `wavec_opt_enabled()` (`reassociate_aligned_add_or`, `simplify_nextgen_idioms`).
pub fn nextgen_codegen_enabled() -> bool {
    if let Some(v) = NEXTGEN_CODEGEN_OVR.with(|c| c.get()) {
        return v;
    }
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_NEXTGEN_CODEGEN").ok());
    parse_sub_opt(or_initial.as_deref())
}

pub fn with_nextgen_codegen<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&NEXTGEN_CODEGEN_OVR, Some(enabled), callback)
}

/// `VELO_GFX_REG_OPT`: default-ON when `wavec_opt_enabled()` (zero-remat `sink_stage_inputs` on pixel shaders).
pub fn gfx_reg_opt_enabled() -> bool {
    if let Some(v) = GFX_REG_OPT_OVR.with(|c| c.get()) {
        return v;
    }
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_GFX_REG_OPT").ok());
    parse_sub_opt(or_initial.as_deref())
}

pub fn with_gfx_reg_opt<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_translation_setting(&GFX_REG_OPT_OVR, Some(enabled), callback)
}

/// `VELO_EXEC_CLEANUP`: default-ON when `wavec_opt_enabled()` (`fold_exec_masks`).
pub(crate) fn exec_cleanup_enabled() -> bool {
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_EXEC_CLEANUP").ok());
    parse_sub_opt(or_initial.as_deref())
}

/// `VELO_MATERIAL_READS`: default-ON when `wavec_opt_enabled()` (`reuse_material_reads`).
pub(crate) fn material_reads_enabled() -> bool {
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_MATERIAL_READS").ok());
    parse_sub_opt(or_initial.as_deref())
}

pub(crate) fn sink_certain_loads_enabled() -> bool {
    static SETTINGS: [OnceLock<bool>; 2] = [const { OnceLock::new() }; 2];
    let default = bitcode::opt::hot4k::mesh_sink(by_hash::current_hash());
    *SETTINGS[usize::from(default)].get_or_init(|| {
        parse_env_or_opt_flag("VELO_SINK_CERTAIN_LOADS", "SINK-CERTAIN-LOADS", default)
    })
}

pub(crate) fn fold_phi_forwarders_enabled() -> bool {
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_FOLD_PHI_FORWARDERS").ok());
    parse_sub_opt(or_initial.as_deref())
}

/// `VELO_FORWARD_RAW_LANES`: default-ON when `wavec_opt_enabled()` (`forward_raw_lanes`).
pub(crate) fn forward_raw_lanes_enabled() -> bool {
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let or_initial = ENV.get_or_init(|| env::var("VELO_FORWARD_RAW_LANES").ok());
    parse_sub_opt(or_initial.as_deref())
}

thread_local! {
    static W14_MESH_FOLD_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W14_MESH_FOLD_V2_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W14_FINITE_LEGACY_MUL_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub fn w14_mesh_workgroup_fold_enabled() -> bool {
    if let Some(v) = W14_MESH_FOLD_OVR.get() {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_opt_active_flag_default(
            &env::var("VELO_OPT_ACTIVE").unwrap_or_default(),
            "W14-MESH-WORKGROUP-FOLD",
            true,
        )
    })
}

pub fn with_w14_mesh_workgroup_fold<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W14_MESH_FOLD_OVR, enabled, callback)
}

pub fn w14_mesh_workgroup_fold_v2_enabled() -> bool {
    if let Some(v) = W14_MESH_FOLD_V2_OVR.get() {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_opt_active_flag_default(
            &env::var("VELO_OPT_ACTIVE").unwrap_or_default(),
            "W14-MESH-WORKGROUP-FOLD-V2",
            true,
        )
    })
}

pub fn with_w14_mesh_workgroup_fold_v2<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W14_MESH_FOLD_V2_OVR, enabled, callback)
}

/// Whether `W14-FINITE-LEGACY-MUL` is enabled (Epoch 2 opt-in `=1`; default OFF
/// so LC2's proven `VELO_FLM3=1` remains active by default and unprovable
/// load finiteness assumptions stay gated behind explicit opt-in).
pub fn w14_finite_legacy_mul_enabled() -> bool {
    if let Some(v) = W14_FINITE_LEGACY_MUL_OVR.get() {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_opt_active_flag_default(
            &env::var("VELO_OPT_ACTIVE").unwrap_or_default(),
            "W14-FINITE-LEGACY-MUL",
            false,
        )
    })
}

pub fn with_w14_finite_legacy_mul<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W14_FINITE_LEGACY_MUL_OVR, enabled, callback)
}

/// Whether provably bounded single-latch natural loop guard elimination is enabled.
/// Default ON; set `VELO_BOUNDED_LOOPS=0` to disable.
pub(crate) fn bounded_loops_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !env::var("VELO_BOUNDED_LOOPS")
            .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"))
    })
}

/// Whether Wave C pure-native barrier and serial-LDS elimination passes are enabled.
/// Default ON; set `VELO_WAVEC_BARRIERS=0` to disable.
pub(crate) fn wavec_barriers_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !env::var("VELO_WAVEC_BARRIERS")
            .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"))
    })
}

/// Opt-in hook to run `191ecaed` (`CS_ShadowRenderTiledCascades`) in `WaveMode::Default`
/// `(256,1,1)` instead of `Rule::LanePairs`. Default OFF; set `VELO_191ECAED_WAVE32=1` to opt in.
pub(crate) fn shadow_191ecaed_wave32_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        env::var("VELO_191ECAED_WAVE32")
            .is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes"))
    })
}

pub fn shader_opt() -> u32 {
    static PASSES: OnceLock<u32> = OnceLock::new();
    *PASSES.get_or_init(|| parse_shader_opt(env::var("VELO_SHADER_OPT").ok().as_deref()))
}

/// Whether 2-pass dominator-tree LCA sinking runs in `Module::optimise`
/// (`VELO_SHADER_SINK_LCA`, default ON; `0` disables).
pub fn sink_lca() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VELO_SHADER_SINK_LCA")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

/// Whether exact D2 DXIL lifting passes (`BARRIER`, `LDSRANGE`, `WAVESPLIT`,
/// `DESCHOIST`, `MEMFENCE` in `bitcode::d2`) run (`VELO_SHADER_D2`, default ON;
/// `0` disables).
pub(crate) fn shader_d2() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VELO_SHADER_D2")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

/// `VELO_SHADER_OPT`'s value; every pass when it is unset or
/// unreadable.
fn parse_shader_opt(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|this_value| match this_value.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => this_value.parse().ok(),
        });
    parsed.map_or(bitcode::opt::ALL, |this_parsed| {
        this_parsed & bitcode::opt::ALL
    })
}

/// `VELO_SHADER_LOOP_LIMIT`'s value; the default when it is unset,
/// unreadable or 0.
fn parse_loop_limit(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|this_value| match this_value.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => this_value.parse().ok(),
        });
    match parsed {
        Some(this_parsed) if this_parsed > 0 => this_parsed,
        _ => lower::LOOP_LIMIT,
    }
}

/// The digest D3D12 checks in a DXBC container's header (bytes 4..20): the
/// hash of the container's bytes from 20 on, as translations carry it
/// (`container::hash`). For containers made elsewhere (shader replacement).
pub fn container_digest(container: &[u8]) -> [u8; 16] {
    container::hash(container.get(20..).unwrap_or_default())
}

pub use store_provenance::{StoreKind, StoreProvenance};

mod store_provenance;

/// A translated shader and what the host binds for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShader {
    /// Possible GPU memory writes in the assembled shader.
    pub store_provenance: StoreProvenance,
    pub stage: HwStage,
    /// The DXIL container, hashed as D3D12 expects.
    pub dxil: Vec<u8>,
    /// The user-data dwords the shader reads.
    pub user_data: Vec<UserData>,
    /// Immediate samplers: the four sampler words of `s<n>`.
    pub samplers: Vec<[u32; 4]>,
    /// The same samplers decoded, `s<n>` at position n: the static sampler
    /// descriptions the host's root signature declares.
    pub static_samplers: Vec<StaticSampler>,
    /// When true, `static_samplers[n]` binds at its [`TITLE_SAMPLERS`] index instead of `n`.
    pub global_sampler_regs: bool,
    /// Root CBVs the shader reads: root parameter indices, each bound as
    /// `b<index>` in [`ROOT_CBV_SPACE`].
    pub root_cbvs: Vec<u8>,
    /// Root SRVs (raw buffers) the shader reads: `t<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_srvs: Vec<u8>,
    /// Root UAVs (raw buffers) the shader reads or writes: `u<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_uavs: Vec<u8>,
    /// Heap descriptors that can be selected from root state at bind time.
    pub root_indexed_views: Vec<RootIndexedView>,
    /// Table descriptors (root parameter, dword in the table), in order,
    /// whose buffer the shader moves sixteen bits a channel through as
    /// unsigned integers, through an unsigned handle: every access through
    /// the place is a d16
    /// typed access (`buffer_load_format_d16_*`, `buffer_store_format_d16_*`)
    /// or a format load whose result the code reads only as halves, and the
    /// program picks nothing from that table at run time. On the console
    /// those 16 bits move as they are through a 16-bit integer view (the
    /// title's `R16G16B16A16_UINT` and `R16_UINT` buffers) and a 16-bit
    /// float one alike; an unsigned view carries them unchanged, and the
    /// host shows a 16-bit float or signed buffer view at these places as
    /// the unsigned format of the same layout.
    pub half_views: Vec<(u8, u32)>,
    /// The accesses lowered so, for the log.
    pub half_accesses: u32,
    /// A console wave64 compute program run as two host waves of 32 that meet at a group
    /// barrier around its LDS accesses (`lower::Lower::split_lds`): the meetings made, and
    /// those left out where no LDS write can lie since the halves last met
    /// (`lower::lds_left_out`). Zero for every other program.
    pub lds_meetings: [u32; 2],
    /// The tables' constant views the program reads, each one it loads from
    /// a fixed place in a table ([`SLOT_TABLES`]): root parameter, dword of
    /// the view in its table, the end of the bytes it reads there at
    /// offsets fixed in its code, and the number of its reads at offsets
    /// the code computes. For the host's diagnostics: the reads past a
    /// view's size.
    pub constant_reads: Vec<(u8, u32, u32, u32)>,
    /// The table entries (root parameter, entry) whose dword the program
    /// takes as a view's heap slot alone: it reads the view's descriptor as
    /// numbers (its size), or reads or writes the view through a handle that
    /// is no raw shader view's. With
    /// [`EVERY_ENTRY`] for the entry: any entry of the table (it reaches
    /// the table for such a use at a place its code does not fix). At
    /// every other entry the host may name a buffer view's bytes where they
    /// lie in place of a view ([`BYTES_IN_HEAP`]): the program makes only
    /// raw handles of it, which take the dword either way, or none.
    pub slot_views: Vec<(u8, u32)>,
    /// Promoted flat descriptor-table Root CBVs (`W11-FLAT-TABLE-ULDC`):
    /// `(table_root_slot, max_entries_needed)` bound at `b<slot>, space3`.
    pub flat_tables: Vec<(u8, u32)>,
    /// Promoted constant-buffer Root CBVs (`W11-PROMO-CBV-ULDC`):
    /// bound at `b<reg>, space2`.
    pub promo_cbvs: Vec<PromoCbv>,
    /// Static SRV/UAV views promoted to the 1-DW contiguous `space4` table, sorted by `(uav, reg)`.
    pub static_views: Vec<StaticView>,
}

/// The extension marker travels with the selected DXIL (including cache hits
/// and replacements): PSV UAVStructuredWithCounter, u127 space99, StructuredBuffer.
pub fn uses_nvapi_op98(dxil: &[u8]) -> bool {
    fn marker(dxil: &[u8]) -> Option<bool> {
        let container = crate::Container::parse(dxil).ok()?;
        let psv = container.part(crate::FourCC::PSV0)?.data;
        let data_word = |bytes: &[u8]| Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?));
        let table = psv.get(4usize.checked_add(data_word(psv)? as usize)?..)?;
        let total = data_word(table)? as usize;
        if total == 0 {
            return Some(false);
        }
        let stride = data_word(table.get(4..)?)? as usize;
        if stride < 24 {
            return None;
        }
        let records = table.get(8..)?.get(..total.checked_mul(stride)?)?;
        Some(records.chunks_exact(stride).any(|chunk| {
            [
                9,
                sites::NVAPI_SPACE,
                sites::NVAPI_REGISTER,
                sites::NVAPI_REGISTER,
                12,
            ]
            .into_iter()
            .zip(chunk.chunks_exact(4))
            .all(|(n, raw_bytes)| data_word(raw_bytes) == Some(n))
        }))
    }
    marker(dxil).unwrap_or(false)
}

impl HostShader {
    pub fn sampler_register(&self, number: usize) -> u32 {
        if self.global_sampler_regs {
            self.static_samplers[number].title_index().expect(
                "global_sampler_regs only set when every static sampler is in TITLE_SAMPLERS",
            )
        } else {
            number as u32
        }
    }

    pub fn declared_samplers(&self) -> Vec<(u32, StaticSampler)> {
        if self.global_sampler_regs && !self.static_samplers.is_empty() {
            (0..).zip(StaticSampler::title()).collect()
        } else {
            self.static_samplers
                .iter()
                .enumerate()
                .map(|(index, &static_sampler)| (self.sampler_register(index), static_sampler))
                .collect()
        }
    }
}

/// The entry of [`HostShader::slot_views`] that stands for every entry of
/// its table.
pub const EVERY_ENTRY: u32 = u32::MAX;

impl HostShader {
    /// Size of the user-data buffer the shader declares, in dwords (a
    /// multiple of 4; 0 when it reads none). Root constants must cover it.
    pub fn user_data_dwords(&self) -> u32 {
        let n = self
            .user_data
            .iter()
            .map(|this_user_data| this_user_data.index + 1)
            .max()
            .unwrap_or(0);
        n.next_multiple_of(4)
    }

    /// Moves every user-data dword back to its [`UserData::sparse`] place, the
    /// layout a program compiled against the uncompacted buffer reads.
    pub fn sparse_user_data(&mut self) {
        for item in &mut self.user_data {
            item.index = item.sparse;
        }
        self.user_data
            .sort_by_key(|this_user_data| this_user_data.index);
    }
}

/// One dword of user data and the root parameter that fills it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserData {
    /// Dword in the user-data buffer.
    pub index: u32,
    /// Root parameter index in the title's root signature.
    pub slot: u8,
    /// `Constants` or `Table` (see the module notes for the value).
    pub root: RootType,
    /// Dword within the parameter.
    pub dword: u32,
    /// The dword's place in the user-data buffer before [`dense_user_data`]
    /// packing (`index` when unpacked): the place a replacement compiled
    /// against the unpacked layout reads it from.
    pub sparse: u32,
}

/// Whether graphics translations pack the user-data dwords they read from
/// dword 0 up in the order they first load them (`VELO_SHADER_DENSE_USER_DATA`,
/// default ON; `0` keeps every dword at its [`UserData::sparse`] place).
pub fn dense_user_data() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| dense_user_data_in(env::var_os("VELO_SHADER_DENSE_USER_DATA").as_deref()))
}

/// [`dense_user_data`] for a raw `VELO_SHADER_DENSE_USER_DATA` value: on unless it is `0`, `false`, `off` or `no`.
pub fn dense_user_data_in(os_text: Option<&OsStr>) -> bool {
    !os_text.and_then(OsStr::to_str).is_some_and(|value| {
        let trim_result = value.trim();
        trim_result == "0"
            || trim_result.eq_ignore_ascii_case("false")
            || trim_result.eq_ignore_ascii_case("off")
            || trim_result.eq_ignore_ascii_case("no")
    })
}

/// Translates the vertex, pixel, compute or mesh program of a console
/// shader container.
pub fn translate(container: &[u8]) -> Result<HostShader, ShaderError> {
    let _zone = velo_tracy::zone!("shader: translate");
    let parse_result = Container::parse(container)?;
    let native = translated_program(&parse_result)?;
    let build_result = spill::build(&native)?;
    // Host ray queries in place of listed structure walks ([`sites`]); as before if that
    // form does not translate.
    if let Some(q) = sites::substituted(&parse_result, &native, &build_result) {
        match translate_built(&parse_result, &native, &q) {
            Ok(shader) => return Ok(shader),
            Err(error) => sites::note(
                by_hash::hash(&parse_result),
                &format!("translated with its walks: {error}"),
            ),
        }
    }
    translate_built(&parse_result, &native, &build_result)
}

thread_local! {
    static BLACKWELL_REG_OVERRIDE: std::cell::Cell<Option<bitcode::opt::BlackwellRegConfig>> =
        const { std::cell::Cell::new(None) };
}

/// `VELO_BLACKWELL_REG_OPT` (opt-in, default OFF; `auto`/`1`/`on` consults
/// `BLACKWELL_CLIFF_TABLE` or optional `VELO_BLACKWELL_REG_TABLE=<path.tsv>`
/// override leaving unlisted shaders at `stock`; explicit profiles: `stock`,
/// `no-ur`, `i32-ur`/`all`, `f32-i32-ur`/`v1`, `ur-only`, `sink-remat-high`,
/// `f32-ur-aggr`, `ur-remat-combo`, or comma-separated `sink,deep,cbv,remat,
/// remat-high,ur,f32,ur-aggr`): automated Blackwell (`sm_120`) register-pressure
/// & uniform-register relief passes.
pub use bitcode::opt::{
    blackwell_cliff_table_entries, blackwell_reg_table_digest, with_blackwell_reg_table,
};
pub(crate) fn blackwell_reg_config() -> bitcode::opt::BlackwellRegConfig {
    if let Some(ov) = BLACKWELL_REG_OVERRIDE.get() {
        return ov;
    }
    static CFG: OnceLock<bitcode::opt::BlackwellRegConfig> = OnceLock::new();
    *CFG.get_or_init(|| {
        bitcode::opt::BlackwellRegConfig::parse(env::var("VELO_BLACKWELL_REG_OPT").ok().as_deref())
    })
}

/// Scoped override of `VELO_BLACKWELL_REG_OPT` for offline A/B corpus/SASS runs
/// and unit tests (unwind-safe).
pub fn with_blackwell_reg_opt<R>(chosen_mode: &str, callback: impl FnOnce() -> R) -> R {
    let config = bitcode::opt::BlackwellRegConfig::parse(Some(chosen_mode));
    with_translation_setting(&BLACKWELL_REG_OVERRIDE, Some(config), callback)
}

/// [`translate`] of a pixel program's container, as the variant that takes the
/// quad sample mask: the program begins by killing every pixel whose bit of the
/// [`USER_QUAD_MASK`] dword is clear, and is depth-tested after it runs
/// (`lower::with_quad_mask`). Programs of other stages translate as by [`translate`].
pub fn translate_quad_masked(container: &[u8]) -> Result<HostShader, ShaderError> {
    lower::with_quad_mask(|| translate(container))
}

/// Translates a console vertex shader container directly into a pure-native
/// zero-GS `TOPO(19)` (`RECTANGLES`) host shader (`ms_6_6` for
/// [`RectTransform::MeshShader`] or `vs_6_6` for
/// [`RectTransform::ExpandTriangles`]), matching `ps_dxil` (if present) for
/// `nointerpolation` flat attributes, `SV_PrimitiveID`, and signature linkage.
pub fn translate_rect_list(
    vs_container: &[u8],
    ps_dxil: Option<&[u8]>,
    chosen_mode: RectTransform,
) -> Result<HostShader, ShaderError> {
    let ps_details = rect::inspect_ps_for_rect(ps_dxil)?;
    if ps_details.wants_barycentrics {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "zero-GS rect: pixel shader requires barycentrics or AttributeAtVertex",
        });
    }
    if chosen_mode == RectTransform::ExpandTriangles && ps_details.wants_prim_id {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "zero-GS rect expand-vs: pixel shader requires SV_PrimitiveID",
        });
    }
    let parse_result = Container::parse(vs_container)?;
    let native = translated_program(&parse_result)?;
    if native.stage != HwStage::Vs {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "zero-GS rect: container is not a vertex shader",
        });
    }
    let build_result = spill::build(&native)?;
    lower::with_rect_transform(chosen_mode, ps_details, || {
        translate_built(&parse_result, &native, &build_result)
    })
}

/// [`translate`] with the opaque RT reflection denoiser programs as their stripped siblings under
/// `blend` ([`rr_strip`]); every other program translates as by [`translate`].
pub fn translate_rr_stripped(
    container: &[u8],
    blend: RrRtBlend,
) -> Result<HostShader, ShaderError> {
    by_hash::with_rr_strip(blend, || translate(container))
}

pub fn translate_rr_raw(container: &[u8], rr_raw: RrRaw) -> Result<HostShader, ShaderError> {
    by_hash::with_rr_raw(rr_raw, || translate(container))
}

pub fn rules_for_rr_raw(container: &[u8], rr_raw: RrRaw) -> [u8; 32] {
    by_hash::with_rr_raw(rr_raw, || rules_for(container))
}

/// [`rules_for`] of the translation [`translate_rr_stripped`] makes.
pub fn rules_for_rr_stripped(container: &[u8], blend: RrRtBlend) -> [u8; 32] {
    by_hash::with_rr_strip(blend, || rules_for(container))
}

/// The pixel stage of the quad mask variant of a pipeline that has none (depth or
/// stencil only): it reads the position the first stage writes (`first`, its
/// translation's container, at the same row of its signature), kills the pixels
/// whose bit of the [`USER_QUAD_MASK`] dword is clear and writes no target.
pub fn quad_mask_ps(first: &[u8]) -> Result<HostShader, ShaderError> {
    let parse_result = Container::parse(first)?;
    let outputs = match parse_result.part(FourCC::OSG1) {
        Some(piece) => host_signature(piece.data)?,
        None => Vec::new(),
    };
    let mut position =
        outputs
            .into_iter()
            .find(|output| output.kind == 3)
            .ok_or(ShaderError::Malformed(
                "a first stage that writes no position",
            ))?;
    position.interp = 4;
    position.usage = 0;
    let mut this_shader = shader::Shader::new(true);
    this_shader.inputs = vec![position];
    let this_entry = this_shader.entry;
    let user_data_handle_result = this_shader.user_data_handle();
    let mut user_data = vec![UserData {
        index: 0,
        slot: 0,
        root: RootType::Other(USER_QUAD_MASK),
        dword: 0,
        sparse: 0,
    }];
    let mut table_row = this_shader.m.i32(0);
    if lower::user_zero_wanted(HwStage::Ps) {
        user_data.push(UserData {
            index: 1,
            slot: 0,
            root: RootType::Other(USER_ZERO),
            dword: 0,
            sparse: 1,
        });
        let first_row = this_shader.op(
            this_entry,
            "cbufferLoadLegacy.i32",
            bitcode::Attr::ReadOnly,
            this_shader.t.cbuf_ret,
            59,
            &[user_data_handle_result, table_row],
        );
        let zero = this_shader.m.extract(this_entry, first_row, 1);
        table_row = this_shader
            .m
            .bin(this_entry, bitcode::Bin::Add, table_row, zero);
    }
    this_shader.user_data = user_data.len() as u32;
    let operation_result = this_shader.op(
        this_entry,
        "cbufferLoadLegacy.i32",
        bitcode::Attr::ReadOnly,
        this_shader.t.cbuf_ret,
        59,
        &[user_data_handle_result, table_row],
    );
    let bit_mask = this_shader.m.extract(this_entry, operation_result, 0);
    this_shader.kill_by_quad_mask(this_entry, 0, bit_mask);
    this_shader.m.terminate(this_entry, bitcode::Term::Ret);
    Ok(HostShader {
        stage: HwStage::Ps,
        dxil: this_shader.finish(),
        user_data,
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
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        lds_meetings: [0; 2],
        flat_tables: Vec::new(),
        promo_cbvs: Vec::new(),
        static_views: Vec::new(),
    })
}

/// The program of `c` that [`translate`] translates: its vertex, pixel, compute or mesh
/// program.
fn translated_program(container: &Container) -> Result<NativeProgram, ShaderError> {
    let dxil = container
        .part(FourCC::DXIL)
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    let mut native = native_programs(dxil.data)?
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
            )
        })
        .ok_or(ShaderError::Unsupported {
            offset: 0,
            what: "a container without a vertex, pixel, compute or mesh program",
        })?;
    tile_balance::apply(container.raw, &mut native);
    Ok(native)
}

/// Whether [`translate`] of `container` can differ between builds with and without the
/// `diagnostics` feature: in a diagnostics build, for a program with a site with a candidate body
/// in [`sites`]' table, which such a build counts ([`sites::counted`], for no other program).
/// The translation reads the feature nowhere else but in [`loop_limit`], whose value is a setting
/// of its own. The shader cache keys on it.
pub fn differs_by_diagnostics(container: &[u8]) -> bool {
    sites::counted()
        && Container::parse(container).is_ok_and(|value| sites::has_bodies(by_hash::hash(&value)))
}

/// Pixel programs translated with killed lanes leaving at the kill (`without_live_quads`)
/// on AMD GPUs when `VELO_NO_LIVE_QUADS` is unset or `default`: these three shaders trigger
/// world-entry `DXGI_ERROR_DEVICE_HUNG` (`0x887A0006`) on AMD RDNA drivers when killed lanes
/// stay live in the quad (kept sorted for binary search).
const DEFAULT_NO_LIVE_QUADS: [u64; 3] = [
    0x43fc_2af1_f709_20f1,
    0x59b1_ba49_4f18_c894,
    0xc10e_7d95_d826_6d2a,
];

/// Pixel programs recorded from prior AMD device removals (`no-live-quads-learned.txt`),
/// set once before shader translation via [`set_learned_no_live_quads`].
static LEARNED_NO_LIVE_QUADS: OnceLock<Vec<u64>> = OnceLock::new();

/// Sets the learned pixel program hashes for AMD `no_live_quads` recovery; the first call wins.
pub fn set_learned_no_live_quads(mut programs: Vec<u64>) {
    programs.sort_unstable();
    programs.dedup();
    let _ = LEARNED_NO_LIVE_QUADS.set(programs);
}

fn learned_no_live_quad(digest: u64) -> bool {
    LEARNED_NO_LIVE_QUADS
        .get()
        .is_some_and(|list| list.binary_search(&digest).is_ok())
}

/// Whether `container` is covered only by [`LEARNED_NO_LIVE_QUADS`] (so the shader cache keys
/// learned entries per program without invalidating the rest of the cache).
pub fn learned_no_live_quads_takes(container: &[u8]) -> bool {
    *no_live_quads() == NoLiveQuads::ByHost
        && lower::host_is_amd()
        && Container::parse(container).is_ok_and(|value| {
            let hash_result = by_hash::hash(&value);
            learned_no_live_quad(hash_result)
                && DEFAULT_NO_LIVE_QUADS.binary_search(&hash_result).is_err()
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NoLiveQuads {
    /// Unset / `default`: [`DEFAULT_NO_LIVE_QUADS`] on AMD, none on NVIDIA/Intel.
    ByHost,
    /// `0`, `off`, `none`.
    None,
    /// `1`, `on`, `all`.
    All,
    /// Explicit comma-separated 16-hex-digit program hashes (sorted, deduped).
    Named(Vec<u64>),
}

fn parse_no_live_quads(value: Option<&str>) -> NoLiveQuads {
    let ascii_lowercase = value
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ascii_lowercase.as_str() {
        "" | "default" => NoLiveQuads::ByHost,
        "0" | "off" | "none" => NoLiveQuads::None,
        "1" | "on" | "all" => NoLiveQuads::All,
        list => {
            let parse_hash = |contents: &str| {
                let strip_prefix_result = contents.strip_prefix("0x").unwrap_or(contents);
                (strip_prefix_result.len() == 16)
                    .then(|| u64::from_str_radix(strip_prefix_result, 16).ok())
                    .flatten()
            };
            let named: Option<Vec<u64>> = list
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(parse_hash)
                .collect();
            match named {
                Some(mut hashes) if !hashes.is_empty() => {
                    hashes.sort_unstable();
                    hashes.dedup();
                    NoLiveQuads::Named(hashes)
                }
                _ => NoLiveQuads::ByHost,
            }
        }
    }
}

impl NoLiveQuads {
    fn takes(&self, host_amd: bool, digest: u64) -> bool {
        match self {
            NoLiveQuads::ByHost => host_amd && DEFAULT_NO_LIVE_QUADS.binary_search(&digest).is_ok(),
            NoLiveQuads::None => false,
            NoLiveQuads::All => true,
            NoLiveQuads::Named(named) => named.binary_search(&digest).is_ok(),
        }
    }

    fn key(&self, host_amd: bool) -> Option<String> {
        match self {
            NoLiveQuads::ByHost => host_amd.then(|| {
                DEFAULT_NO_LIVE_QUADS
                    .iter()
                    .map(|default_no_live_quad| format!("{default_no_live_quad:016x}"))
                    .collect::<Vec<_>>()
                    .join(",")
            }),
            NoLiveQuads::None => None,
            NoLiveQuads::All => Some("all".to_owned()),
            NoLiveQuads::Named(named) => Some(
                named
                    .iter()
                    .map(|this_named| format!("{this_named:016x}"))
                    .collect::<Vec<_>>()
                    .join(","),
            ),
        }
    }
}

fn no_live_quads() -> &'static NoLiveQuads {
    static ASKED: OnceLock<NoLiveQuads> = OnceLock::new();
    ASKED.get_or_init(|| parse_no_live_quads(env::var("VELO_NO_LIVE_QUADS").ok().as_deref()))
}

/// Active `VELO_NO_LIVE_QUADS` selection for this host (used for shader cache keying and logs).
/// Returns `None` on NVIDIA when unset/default so non-AMD cache keys stay untouched.
pub fn no_live_quads_key() -> Option<String> {
    no_live_quads().key(lower::host_is_amd())
}

/// [`translate`] with killed pixel lanes leaving immediately at the kill (`without_live_quads`),
/// regardless of `VELO_NO_LIVE_QUADS` (for tools and unit tests).
pub fn translate_leaving_at_kills(container: &[u8]) -> Result<HostShader, ShaderError> {
    let parse_result = Container::parse(container)?;
    let native = translated_program(&parse_result)?;
    let build_result = spill::build(&native)?;
    structure::without_live_quads(|| translate_structured(&parse_result, &native, &build_result))
}

/// [`translate`] of the program built. A pixel program whose killed lanes go on with their
/// quad ([`structure::live_quad_sources`]) and does not translate so is translated with them
/// leaving at the kill ([`structure::without_live_quads`]), as before they went on; so is
/// one `VELO_NO_LIVE_QUADS` takes ([`NoLiveQuads`]), without the first form being tried.
fn translate_built(
    container: &Container,
    native: &NativeProgram,
    program: &ir::Program,
) -> Result<HostShader, ShaderError> {
    FELL_BACK.with(|f| f.set(None));
    if native.stage != HwStage::Ps {
        // Whole-quad mode is a pixel program's: no other stage has a kill that goes on.
        return structure::without_live_quads(|| translate_structured(container, native, program));
    }
    let hash_result = by_hash::hash(container);
    let takes = no_live_quads().takes(lower::host_is_amd(), hash_result)
        || (*no_live_quads() == NoLiveQuads::ByHost
            && lower::host_is_amd()
            && learned_no_live_quad(hash_result));
    if takes && !structure::live_quad_sources(program).is_empty() {
        return structure::without_live_quads(|| translate_structured(container, native, program));
    }
    match translate_structured(container, native, program) {
        Err(error) if !structure::live_quad_sources(program).is_empty() => {
            FELL_BACK.with(|f| f.set(Some(error)));
            structure::without_live_quads(|| translate_structured(container, native, program))
        }
        r => r,
    }
}

thread_local! {
    /// Why the last [`translate_built`] on this thread left its killed lanes leaving at the
    /// kill, if it did ([`live_quads_fell_back`]).
    static FELL_BACK: std::cell::Cell<Option<ShaderError>> = const { std::cell::Cell::new(None) };
}

/// Whether the last translation on this thread fell back to killed lanes leaving at the kill,
/// with the error of the attempt that had them go on; taken once.
pub fn live_quads_fell_back() -> Option<ShaderError> {
    FELL_BACK.take()
}

/// The kills of the last emission on this thread ([`emit`]) whose branch a lane takes by its
/// quad ([`structure::live_quad_sources`]): those where a quad with no live lane leaves, and
/// those where every lane goes on (the kill sits where a quad's lanes may be apart).
pub fn live_quads_lowered() -> [u32; 2] {
    lower::take_live_quads()
}

/// The kills of `container`'s pixel program whose killed lanes go on with their quad
/// ([`structure::live_quad_sources`]): mask operations whose result an `s_wqm` reads and whose
/// SCC a branch reads. Zero for any other program, and for one that does not build.
pub fn live_quad_kills(container: &[u8]) -> usize {
    let Ok(c) = Container::parse(container) else {
        return 0;
    };
    let Ok(native) = translated_program(&c) else {
        return 0;
    };
    if native.stage != HwStage::Ps {
        return 0;
    }
    let Ok(p) = spill::build(&native) else {
        return 0;
    };
    let sources = structure::live_quad_sources(&p);
    let read: HashSet<_> = p
        .blocks
        .iter()
        .flat_map(|block| &block.insts)
        .filter(|item| item.name().starts_with("s_cbranch_scc"))
        .filter_map(|item| item.read(ir::Reg::Scc))
        .collect();
    p.blocks
        .iter()
        .flat_map(|block| &block.insts)
        .filter(|item| {
            item.write(ir::Reg::Scc)
                .is_some_and(|value| read.contains(&value))
        })
        .filter(|item| {
            item.writes
                .iter()
                .any(|&(r, this_item)| matches!(r, ir::Reg::S(_)) && sources.contains(&this_item))
        })
        .count()
}

/// The instructions of `container`'s program that read other lanes as the console's lanes:
/// [pixel reads within a quad, compute samples with implicit derivatives, `ds_bpermute_b32` in a
/// compute wave of 64] ([`lower::lane_reads`]). Zeros for a program that does not build.
pub fn lane_reads(container: &[u8]) -> [usize; 3] {
    let Ok(c) = Container::parse(container) else {
        return [0; 3];
    };
    let Ok(native) = translated_program(&c) else {
        return [0; 3];
    };
    let Ok(p) = spill::build(&native) else {
        return [0; 3];
    };
    lower::lane_reads(&p, native.stage, native.wave64)
}

/// [`translate_built`] of one structurisation.
fn translate_structured(
    container: &Container,
    native: &NativeProgram,
    program: &ir::Program,
) -> Result<HostShader, ShaderError> {
    // Structurisation first: tracing per-lane descriptors needs it (its
    // failure is reported after the earlier stages').
    let current_state = structure::structure(program);
    let res = resource::track(
        program,
        &native.layout,
        native.stage,
        current_state.as_ref().ok(),
    )?;
    let io = io::raise(program, native)?;
    let current_state = current_state?;
    if native.stage == HwStage::Ps
        && quad_branches_on()
        && let Some(together) = quads_together(program, &current_state)
    {
        lower::take_quad_wide();
        if let Ok(shader) = emit(container, native, program, &together, &io, &res) {
            QUADS_TOGETHER.with(|n| n.set(n.get() + lower::take_quad_wide()));
            return Ok(shader);
        }
        lower::take_quad_wide();
    }
    emit(container, native, program, &current_state, &io, &res)
}

fn quad_branches_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        env::var("VELO_QUAD_BRANCHES").is_ok_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "true" | "yes"
            )
        })
    })
}

thread_local! {
    static QUADS_TOGETHER: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The branches the translations on this thread since the last call had each quad take
/// together, read once.
pub fn quad_branches_taken() -> u32 {
    QUADS_TOGETHER.take()
}

fn quads_together(
    program: &ir::Program,
    structured: &structure::Structured,
) -> Option<structure::Structured> {
    let mut wide: HashSet<usize> = Default::default();
    let mut created: Option<structure::Structured> = None;
    for _ in 0..32 {
        let location = created.as_ref().unwrap_or(structured);
        let more: Vec<usize> = lower::branches_apart_quads(program, location)?
            .into_iter()
            .filter(|item| !wide.contains(item))
            .collect();
        if more.is_empty() {
            break;
        }
        wide.extend(more);
        created = Some(structure::structure_wide(program, &wide).ok()?);
    }
    created
}

/// Emits a program whose earlier stages already ran.
pub fn emit(
    container: &Container,
    native: &NativeProgram,
    program: &ir::Program,
    structured: &structure::Structured,
    io: &io::Io,
    resources: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let _zone = velo_tracy::zone!("shader: emit");
    if interphigh::interp_high_half() == interphigh::InterpHigh::Report {
        interphigh::scan(by_hash::hash(container), native.stage, program);
    }
    ir::with_gone(by_hash::stripped_gone(container), || {
        ir::with_loops_open(by_hash::loops_open(container), || {
            let met = (native.stage == HwStage::Cs)
                .then(|| met_at_entry_barrier(native, program, structured))
                .flatten();
            let (p, current_state, io, res) = match &met {
                Some((p, current_state, io, res)) => (p, current_state, io, res),
                None => (program, structured, io, resources),
            };
            match emit_forms(container, native, p, current_state, io, res) {
                // A descriptor only measured: once more with eight-dword loads taken for 2D
                // images ([`lower::with_measured_descriptors`]).
                Err(ShaderError::Unsupported { what: subject, .. })
                    if subject == lower::ONLY_DATA =>
                {
                    lower::with_measured_descriptors(|| {
                        emit_forms(container, native, p, current_state, io, res)
                    })
                }
                r => r,
            }
        })
    })
}

fn met_at_entry_barrier(
    native: &NativeProgram,
    program: &ir::Program,
    current_state: &structure::Structured,
) -> Option<(
    ir::Program,
    structure::Structured,
    io::Io,
    resource::Resources,
)> {
    let met = ir::reconverge_entry_barrier(program)?;
    let structured = if lower::escaping_execz_branches(program, current_state).contains(&0) {
        let ir::Exit::Branch { taken: meeting, .. } = met.blocks[0].exit else {
            return None;
        };
        structure::structure_wide(&met, &[0, meeting].into_iter().collect()).ok()?
    } else {
        structure::structure(&met).ok()?
    };
    let res = resource::track(&met, &native.layout, native.stage, Some(&structured)).ok()?;
    let io = io::raise(&met, native).ok()?;
    Some((met, structured, io, res))
}

/// [`emit`]: the forms tried.
fn emit_forms(
    container: &Container,
    native: &NativeProgram,
    program: &ir::Program,
    structured: &structure::Structured,
    io: &io::Io,
    resources: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    // (what an earlier program's lowering on this thread left behind)
    lower::take_needs();
    lower::take_live_quads();
    // the rules of this one program, for every form of it tried below
    let _rules = by_hash::enter(by_hash::rules(container));
    let digest = by_hash::hash(container);
    let _hash = by_hash::enter_hash(digest);
    // and its lowering details by its own hash ([`by_hash::Lowering`])
    let _lowering = by_hash::enter_lowering(by_hash::lowering(container));
    let chosen = choose_form(container, native, program, structured, io, resources)?;
    // Only the winning attempt matters. For instance, 2cc4c197ee29e291
    // discards an earlier attempt with a divergent barrier.
    let need_pairs = chosen.loop_barriers || chosen.split_lds_atomics;
    let paired = need_pairs.then(|| {
        if chosen.stall_guard_off {
            ir::without_stall_guard(|| lane_pairs(container, native, program)).0
        } else {
            lane_pairs(container, native, program)
        }
    });
    let hazard = if chosen.loop_barriers {
        "a group barrier in a loop each lane leaves on its own"
    } else {
        "multiple returning LDS counter atomics"
    };
    paired_or_refused_for(
        Ok(chosen.shader),
        paired,
        digest,
        lower::host_max_wave() == 32,
        hazard,
    )
}

/// Keep the pairing decisions attached to their form through widening and retries.
/// They need not be serialized or carried across translations on a worker.
pub(super) struct Form {
    pub(super) shader: HostShader,
    pub(super) loop_barriers: bool,
    pub(super) split_lds_atomics: bool,
    pub(super) stall_guard_off: bool,
}

impl Form {
    fn resolved(shader: HostShader) -> Self {
        Self {
            shader,
            loop_barriers: false,
            split_lds_atomics: false,
            stall_guard_off: false,
        }
    }
}

fn one_console_wave(native: &NativeProgram) -> bool {
    native.wave64
        && matches!(native.io, crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64)
}

/// Returning LDS counter/exchange/CAS/append/consume operations whose ordering
/// across two 32-lane halves of one 64-lane console wave can interleave when
/// executed more than once.
pub(super) fn is_returning_lds_counter(name: &str) -> bool {
    matches!(
        name,
        "ds_add_rtn_u32"
            | "ds_sub_rtn_u32"
            | "ds_rsub_rtn_u32"
            | "ds_inc_rtn_u32"
            | "ds_dec_rtn_u32"
            | "ds_add_rtn_u64"
            | "ds_sub_rtn_u64"
            | "ds_rsub_rtn_u64"
            | "ds_inc_rtn_u64"
            | "ds_dec_rtn_u64"
            | "ds_wrxchg_rtn_b32"
            | "ds_wrxchg_rtn_b64"
            | "ds_wrxchg2_rtn_b32"
            | "ds_wrxchg2_rtn_b64"
            | "ds_wrxchg2st64_rtn_b32"
            | "ds_wrxchg2st64_rtn_b64"
            | "ds_cmpst_rtn_b32"
            | "ds_cmpst_rtn_b64"
            | "ds_cmpst_rtn_f32"
            | "ds_cmpst_rtn_f64"
            | "ds_condxchg32_rtn_b64"
            | "ds_append"
            | "ds_consume"
            | "ds_ordered_count"
    )
}

fn block_in_loop(program: &ir::Program, begin: usize) -> bool {
    let mut visited = vec![false; program.blocks.len()];
    let mut stack = program.blocks[begin].exit.successors().to_vec();
    while let Some(b) = stack.pop() {
        if b == begin {
            return true;
        }
        if !visited[b] {
            visited[b] = true;
            stack.extend(program.blocks[b].exit.successors());
        }
    }
    false
}

/// Whether `p` can execute two or more returning LDS counter/exchange atomics
/// dynamically (either >= 2 static ops, or a single op in a loop block).
pub(super) fn has_multi_returning_lds_counters(program: &ir::Program) -> bool {
    let mut first_block = None;
    let mut total = 0usize;
    for (index, block) in program.blocks.iter().enumerate() {
        for instruction in &block.insts {
            if is_returning_lds_counter(instruction.name()) {
                total += 1;
                if total >= 2 {
                    return true;
                }
                first_block = Some(index);
            }
        }
    }
    first_block.is_some_and(|this_first_block| block_in_loop(program, this_first_block))
}

/// Adapted from upstream #6131 and #6509. Never use a known unsafe split form on a
/// 32-lane host. Preserve the existing fallback on a 64-lane host trying its 32-lane retry.
#[cfg(test)]
fn paired_or_refused(
    chosen: Result<HostShader, ShaderError>,
    paired: Option<Result<(HostShader, Option<u32>), ShaderError>>,
    digest: u64,
    host_wave32: bool,
) -> Result<HostShader, ShaderError> {
    paired_or_refused_for(
        chosen,
        paired,
        digest,
        host_wave32,
        "a group barrier in a loop each lane leaves on its own",
    )
}

fn paired_or_refused_for(
    chosen: Result<HostShader, ShaderError>,
    paired: Option<Result<(HostShader, Option<u32>), ShaderError>>,
    digest: u64,
    host_wave32: bool,
    hazard: &str,
) -> Result<HostShader, ShaderError> {
    let reason = match paired {
        None => return chosen,
        Some(Ok((shader, wave))) if wave != Some(64) => return Ok(shader),
        Some(_) if !host_wave32 => return chosen,
        Some(Err(
            error @ ShaderError::Unsupported {
                what: lower::ONLY_DATA,
                ..
            },
        )) => return Err(error),
        Some(Ok(_)) => "the paired form asks for 64-lane waves".to_owned(),
        Some(Err(ShaderError::Unsupported { what: subject, .. })) => subject.to_owned(),
        Some(Err(error)) => error.to_string(),
    };
    Err(ShaderError::Unsupported {
        offset: 0,
        what: kept_text(format!(
            "program {digest:016x}: {hazard}, in a console wave run as two 32-lane host waves; lane pairs refused: {reason}"
        )),
    })
}

/// `text` as the `&'static str` a [`ShaderError`] holds: each distinct text is allocated once
/// and kept for the life of the process (one per program [`paired_or_refused_for`] refuses).
fn kept_text(contents: String) -> &'static str {
    static KEPT: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut retained = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&known) = retained.get(contents.as_str()) {
        return known;
    }
    let updated: &'static str = Box::leak(contents.into_boxed_str());
    retained.insert(updated);
    updated
}

/// A descriptor used only as data is the one refusal that `emit` retries with
/// measured descriptors. Preserve its original location across unsuccessful forms.
fn lane_pair_data_refusal(
    paired: &Result<(HostShader, Option<u32>), ShaderError>,
) -> Option<(usize, &'static str)> {
    match paired {
        Err(ShaderError::Unsupported {
            offset: displacement,
            what: subject,
        }) if *subject == lower::ONLY_DATA => Some((*displacement, *subject)),
        _ => None,
    }
}

fn settled<T>(
    r: Result<T, ShaderError>,
    paired_error: Option<(usize, &'static str)>,
) -> Result<T, ShaderError> {
    match (r, paired_error) {
        (Err(ShaderError::Unsupported { .. }), Some((displacement, subject))) => {
            Err(ShaderError::Unsupported {
                offset: displacement,
                what: subject,
            })
        }
        (r, _) => r,
    }
}

fn choose_form(
    container: &Container,
    native: &NativeProgram,
    program: &ir::Program,
    structured: &structure::Structured,
    io: &io::Io,
    resources: &resource::Resources,
) -> Result<Form, ShaderError> {
    let rule = by_hash::rule(container);
    let finished = |r: &Result<(Form, Option<u32>), ShaderError>| matches!(r, Ok((_, wave)) if *wave != Some(64));
    let mut paired_error = None;
    let tried_lane_pairs = pair_lds_counters(container, native, program, rule);
    if tried_lane_pairs {
        let paired = lane_pairs(container, native, program);
        if matches!(&paired, Ok((_, wave)) if *wave != Some(64)) {
            return paired.map(|(shader, _)| Form::resolved(shader));
        }
        paired_error = lane_pair_data_refusal(&paired);
    }
    if let StageIo::Cs(compute) = native.io {
        let mut wide = lower::escaping_execz_branches(program, structured);
        wide.extend(structured.wide.iter().copied());
        if !wide.is_empty() {
            return settled(
                emit_execz_wide(container, native, compute, program, structured, io, &wide),
                paired_error,
            );
        }
        let early = lower::one_wave_lds_early_outs(program, structured, native);
        if !early.is_empty()
            && let Ok(form) =
                emit_execz_wide(container, native, compute, program, structured, io, &early)
        {
            return Ok(form);
        }
    }
    // A program named in [`by_hash`]: each host wave as a wave of its own, where its wave-wide
    // values are the allocation idiom's ([`lower::wave_local`]), before the form that has the
    // two host waves exchange them.
    if rule == Some(by_hash::Rule::LocalWaves)
        && native.stage == HwStage::Cs
        && native.wave64
        && host_uses_wave32()
        && lower::wave_local(program, structured).is_ok()
    {
        let local = lower::with_local_waves(|| {
            emit_program(container, native, program, structured, io, resources)
        });
        if matches!(&local, Ok((_, wave)) if *wave != Some(64)) {
            return local.map(|(form, _)| form);
        }
    }
    lower::take_needs();
    let original = emit_program(container, native, program, structured, io, resources);
    let original_needs = lower::take_needs();
    // A console wave64 compute program on a host of 32-lane waves that
    // still needs 64 lanes, or whose cross-lane code sits where not every
    // lane runs: once more with its early-outs left out
    // ([`ir::without_early_outs`]), which is what usually keeps the whole
    // body from being a block every lane runs.
    let stuck = match &original {
        Ok((_, wave)) => *wave == Some(64),
        Err(ShaderError::Unsupported { what: subject, .. }) => lower::needs_every_lane(subject),
        Err(_) => false,
    };
    // (a mask with lanes elsewhere is only helped by the exact forms: not by each half-wave
    // on its own)
    let exact_only = matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::MASK_ELSEWHERE);
    // The program in two other forms: without its early-outs, and
    // without any branch that only skips code no lane is left for.
    let form = |program: Option<ir::Program>| {
        program.and_then(|this_program| {
            let current_state = structure::structure(&this_program).ok()?;
            let io = io::raise(&this_program, native).ok()?;
            let res = resource::track(
                &this_program,
                &native.layout,
                native.stage,
                Some(&current_state),
            )
            .ok()?;
            Some((this_program, current_state, io, res))
        })
    };
    if stuck && native.stage == HwStage::Cs && native.wave64 && host_uses_wave32() {
        // A program named in [`by_hash`]: as the console runs it, two console lanes to a
        // host thread ([`lane_pairs`]).
        if !tried_lane_pairs && rule == Some(by_hash::Rule::LanePairs) {
            let paired = lane_pairs(container, native, program);
            if matches!(&paired, Ok((_, wave)) if *wave != Some(64)) {
                return paired.map(|(shader, _)| Form::resolved(shader));
            }
            paired_error = lane_pair_data_refusal(&paired);
        }
        // Each host wave as a wave of its own (`lower::with_local_waves`),
        // for programs still stopped where not every lane runs. Where the
        // wave operations are the allocation idiom ([`lower::wave_local`])
        // that is exact. Other programs are taken the same way last of all,
        // each half-wave giving its own results (approximate: a tile-wide
        // result becomes two half-tile ones).
        let idiom =
            |program: &ir::Program, structured: &structure::Structured| match lower::wave_local(
                program, structured,
            ) {
                Ok(()) => true,
                Err(_) => false,
            };
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), and the two host
        // waves exchange there.
        if rule == Some(by_hash::Rule::WaveWide) {
            let again = widen(
                container,
                native,
                program,
                false,
                Some((structured, io, resources)),
            );
            if finished(&again) {
                return again.map(|(form, _)| form);
            }
        }
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), the two host waves
        // exchange there, and first-lane reads of values made of scalars need no exchange
        // ([`lower::with_made`]).
        if rule == Some(by_hash::Rule::WaveWideMade) {
            let again = lower::with_made(|| {
                widen(
                    container,
                    native,
                    program,
                    false,
                    Some((structured, io, resources)),
                )
            });
            if finished(&again) {
                return again.map(|(form, _)| form);
            }
        }
        let mut forms = [None, None];
        for (index, this_form) in forms.iter_mut().enumerate() {
            *this_form = form(if index == 0 {
                ir::without_early_outs(program)
            } else {
                ir::without_skips(program, false)
            });
            if let Some((p, current_state, io, res)) = this_form {
                let again = emit_program(container, native, p, current_state, io, res);
                if finished(&again) {
                    return again.map(|(form, _)| form);
                }
            }
        }
        let mut deep = None;
        // exact first: each host wave on its own where that is exact (the idiom, every
        // form; no barriers), then the other exact forms; then approximate
        for exact in [true, false] {
            if !exact {
                // Before anything approximate, the exact forms that cost group barriers.
                // Every skip left out that the code after it cannot see
                // ([`ir::without_skips`], `deep`): most of the body is then code every
                // lane runs, where the two host waves can exchange.
                let deep = deep.get_or_insert_with(|| form(ir::without_skips(program, true)));
                if let Some((p, current_state, io, res)) = &*deep {
                    let again = emit_program(container, native, p, current_state, io, res);
                    if finished(&again) {
                        return again.map(|(form, _)| form);
                    }
                }
                // A program named in [`by_hash`]: as the console runs it. The branches around
                // its wave-wide values are taken by the whole console wave ([`widen`], on the
                // program as it is: no skip is left out, so a wave with no lane left for a
                // region stays out of it as on the console), and the two host waves exchange
                // those values there.
                if rule == Some(by_hash::Rule::ConsoleBranches) {
                    let again = lower::with_console_branches(|| {
                        widen(container, native, program, true, None)
                    });
                    if finished(&again) {
                        return again.map(|(form, _)| form);
                    }
                }
            }
            if exact_only {
                continue;
            }
            // The program as it is before its other forms: a host wave on
            // its own may leave at an early-out as the console's wave does,
            // so nothing is gained by leaving the early-outs out, and
            // without them the lanes and groups the console drops after a
            // few loads walk every loop on whatever their records hold
            // (CS_Prop_BatchCull and CS_Tree_BatchCull: counts and offsets
            // read from the heap, in loops nested three deep).
            if idiom(program, structured) == exact {
                let local = lower::with_local_waves(|| {
                    emit_program(container, native, program, structured, io, resources)
                });
                if finished(&local) {
                    return local.map(|(form, _)| form);
                }
            }
            for this_form in &forms {
                if let Some((p, current_state, io, res)) = this_form
                    && idiom(p, current_state) == exact
                {
                    let local = lower::with_local_waves(|| {
                        emit_program(container, native, p, current_state, io, res)
                    });
                    if finished(&local) {
                        return local.map(|(form, _)| form);
                    }
                }
            }
        }
        if !exact_only {
            // Last: every mask and lane read per host wave.
            for this_form in &forms {
                if let Some((p, current_state, io, res)) = this_form {
                    let local = lower::with_local_waves_any(|| {
                        emit_program(container, native, p, current_state, io, res)
                    });
                    if finished(&local) {
                        return local.map(|(form, _)| form);
                    }
                }
            }
            let local = lower::with_local_waves_any(|| {
                emit_program(container, native, program, structured, io, resources)
            });
            if finished(&local) {
                return local.map(|(form, _)| form);
            }
        }
        // Last of all: the per-lane branches around the places still stopped taken as the
        // console takes them, by the whole wave at once ([`widen`]), at two group barriers per
        // such branch, for a program every other form left at 64 lanes. It comes after every
        // other form because it puts group barriers inside branches and loops, and four runs
        // lost the card in a submission of two programs that had just moved to it
        // (`ptfx_CS_lightAtlas_Sprite` and `_Trail`); those programs are taken by an earlier
        // form and never get here. A program left at 64 lanes is refused by a host of 32-lane
        // waves (its pipeline fails, E_INVALIDARG on an RTX 5070), so it never runs either
        // way. On an RTX 5070 this brings `CS_Tiling_Generate_Opaque` and `CS_Visibility` to
        // 32 lanes.
        let deep = deep.get_or_insert_with(|| form(ir::without_skips(program, true)));
        let bases = [
            deep.as_ref().map(|this_deep| (&this_deep.0, &this_deep.1)),
            forms[1]
                .as_ref()
                .map(|this_form| (&this_form.0, &this_form.1)),
            forms[0]
                .as_ref()
                .map(|this_form| (&this_form.0, &this_form.1)),
            Some((program, structured)),
        ];
        if let Some((base, base_st)) = bases.into_iter().flatten().next() {
            let first = ptr::eq(base, program).then_some((structured, io, resources));
            let again = widen_with(
                container,
                native,
                base,
                false,
                Vec::new(),
                Vec::new(),
                first,
                Some(base_st.joins()),
            );
            if finished(&again) {
                return again.map(|(form, _)| form);
            }
        }
        // Still at 64 lanes: the host refuses the pipeline (E_INVALIDARG) and the program
        // never runs. Once more without the cautious half of the stall guard of
        // `ir::without_skips` (a skip kept in front of any region that reads lanes and has a
        // loop; one in front of a loop that provably never ends for an empty wave stays): with
        // it CS_CalcRasterClassificationListCounts (eae3498e6553afa8) and its two variants
        // (67353810417f6c19, 4e9b58cc637d9272) keep the skip in front of the thread-0 prefix sum
        // over the group's waves (0xfb8 in eae3...), whose two loops are bounded by scalar
        // counters and end on any wave, and an RTX 4070 refused all three.
        if matches!(&original, Ok((_, Some(64)))) {
            if ir::stall_guard_off() {
                ir::note_still_wide();
            } else {
                // Decide on lane pairing once, after selecting the winning retry.
                // Otherwise a refused pairing here can be hidden by the original
                // wave64 form, even when the refusal would trigger a descriptor retry.
                let (again, wide) = ir::without_stall_guard(|| {
                    lower::take_needs();
                    lower::take_live_quads();
                    choose_form(container, native, program, structured, io, resources)
                });
                if again.is_ok() && !wide {
                    return again;
                }
            }
        }
    }
    if native.stage == HwStage::Cs
        && !host_uses_wave32()
        && matches!(&original, Err(ShaderError::Unsupported { what, .. }) if lower::needs_every_lane(what))
    {
        let retained = ir::with_gone(true, || {
            [
                ir::without_early_outs(program),
                ir::without_skips(program, false),
            ]
            .into_iter()
            .find_map(|again| {
                let (p, current_state, io, res) = form(again)?;
                emit_program(container, native, &p, &current_state, &io, &res).ok()
            })
        });
        if let Some((form, _)) = retained {
            return Ok(form);
        }
    }
    // SCC of a mask operation joined with a scalar test behind a per-lane skip (the 32-lane
    // trace programs), or a scalar descriptor joined there (`lower::Lower::split_join`): right
    // once the wave takes that skip together ([`widen`]; the lowering has named the skipped
    // blocks).
    let mut deferred_split_joins = false;
    let original = match original {
        Err(ShaderError::Unsupported { what: subject, .. })
            if native.stage == HwStage::Cs && subject == lower::LANE_MASK =>
        {
            let (initial_wide, initial_latched) = if original_needs.is_empty() {
                (Vec::new(), Vec::new())
            } else {
                lower::branches_and_latches(program, structured, resources, &original_needs)
                    .unwrap_or_default()
            };
            let again = widen_with(
                container,
                native,
                program,
                false,
                initial_wide,
                initial_latched,
                Some((structured, io, resources)),
                None,
            );
            match again {
                Ok(_) => again,
                Err(ShaderError::Unsupported { what: w, .. })
                    if w != lower::LANE_MASK
                        && !threading::constant_edges(program, structured).is_empty() =>
                {
                    deferred_split_joins = true;
                    again
                }
                // (a descriptor joined after a per-lane skip: each lane's own, non-uniform,
                // rather than no translation)
                Err(_) => lower::with_split_joins(|| {
                    emit_program(container, native, program, structured, io, resources)
                }),
            }
        }
        another => another,
    };
    let original = original.map(|(form, _)| form);
    // Retry unsupported programs only. Threading can separate an unknown
    // register value from its apparent use on a mutually exclusive path.
    if !matches!(original, Err(ShaderError::Unsupported { .. })) {
        return settled(original, paired_error);
    }
    let edges = threading::constant_edges(program, structured);
    if edges.is_empty() {
        return settled(original, paired_error);
    }
    let threaded = (|| -> Result<Form, ShaderError> {
        let tp = ir::thread_edges(program, &edges)?;
        let tst = structure::structure(&tp)?;
        let tio = io::raise(&tp, native)?;
        let tres = resource::track(&tp, &native.layout, native.stage, Some(&tst))?;
        lower::take_needs();
        let attempt = emit_program(container, native, &tp, &tst, &tio, &tres);
        let tneeds = lower::take_needs();
        let output = match attempt {
            // (a descriptor joined after a per-lane skip, as above: widened where possible in a
            // compute program, else each lane's own rather than no translation)
            Err(ShaderError::Unsupported { what: subject, .. }) if subject == lower::LANE_MASK => {
                if native.stage == HwStage::Cs {
                    let (twide, tlatched) = if tneeds.is_empty() {
                        (Vec::new(), Vec::new())
                    } else {
                        lower::branches_and_latches(&tp, &tst, &tres, &tneeds).unwrap_or_default()
                    };
                    widen_with(
                        container,
                        native,
                        &tp,
                        false,
                        twide,
                        tlatched,
                        Some((&tst, &tio, &tres)),
                        None,
                    )
                    .or_else(|_| {
                        lower::with_split_joins(|| {
                            emit_program(container, native, &tp, &tst, &tio, &tres)
                        })
                    })
                } else {
                    lower::with_split_joins(|| {
                        emit_program(container, native, &tp, &tst, &tio, &tres)
                    })
                }
            }
            this_attempt => this_attempt,
        };
        output.map(|(form, _)| form)
    })();
    if threaded.is_err() && deferred_split_joins {
        let split = lower::with_split_joins(|| {
            emit_program(container, native, program, structured, io, resources)
        });
        return settled(split.map(|(form, _)| form), paired_error);
    }
    settled(threaded, paired_error)
}

fn emit_execz_wide(
    container: &Container,
    native: &NativeProgram,
    compute: ComputeIo,
    program: &ir::Program,
    structured: &structure::Structured,
    io: &io::Io,
    wide: &HashSet<usize>,
) -> Result<Form, ShaderError> {
    let threads = compute.threads.iter().product::<u32>();
    let console_wave = if native.wave64 { 64 } else { 32 };
    if threads > console_wave && lower::unsafe_scalar_widening(program, wide) {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: lower::EXECZ_BYPASSES_BARRIER,
        });
    }
    let inside_a_branch = || {
        lower::branch_regions(structured, true).is_none_or(|regions| {
            regions
                .iter()
                .any(|(_, region)| wide.iter().any(|&this_wide| region[this_wide]))
        })
    };
    if native.wave64
        && host_uses_wave32()
        && threads > 64
        && wide.iter().any(|&this_wide| this_wide != 0)
        && inside_a_branch()
    {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: lower::SPLIT_WAVE_VOTE,
        });
    }
    let exact = structure::structure_wide_after(program, wide, structured.joins())?;
    let tracked = resource::track(program, &native.layout, native.stage, Some(&exact))?;
    #[cfg(test)]
    WIDENED.set(wide.len());
    emit_program(container, native, program, &exact, io, &tracked).map(|(form, _)| form)
}

#[cfg(test)]
thread_local! {
    /// How many branches the last [`widen`] on this thread took wave-wide, for tests.
    pub(super) static WIDENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What [`widen`] stops with for a group barrier in a widened branch's region in a thread group
/// of several console waves.
const BARRIER_IN_WIDE: ShaderError = ShaderError::Unsupported {
    offset: 0,
    what: "a group barrier in a wave-wide branch in a thread group of several console waves",
};

/// Whether a group barrier (`s_barrier`) of `p` stands in the region of one of the branches
/// `wide` names (closing those IR blocks); where the regions are not known (an indirect exit),
/// whether `p` has a group barrier at all.
fn barrier_in_wide(
    program: &ir::Program,
    structured: &structure::Structured,
    wide: &HashSet<usize>,
) -> bool {
    let barrier = |block: &ir::Block| {
        block
            .insts
            .iter()
            .any(|instruction| instruction.name() == "s_barrier")
    };
    if wide.is_empty() || !program.blocks.iter().any(barrier) {
        return false;
    }
    let Some(regions) = lower::branch_regions(structured, true) else {
        return true;
    };
    regions
        .iter()
        .filter(|(b, _)| wide.contains(b))
        .any(|(_, region)| {
            region
                .iter()
                .enumerate()
                .any(|(block, &inside)| inside && program.blocks.get(block).is_some_and(barrier))
        })
}

/// `p` (a console wave64 compute program on a host of 32-lane waves) with the per-lane
/// branches around its cross-lane code taken wave-wide ([`structure::structure_wide`]): the
/// lowering names the blocks where the two host waves must meet and could not
/// (`lower::take_needs`), the branches whose regions hold them are widened, and so on until
/// it translates or a branch cannot be widened. Only where a thread group is one console
/// wave: with several, the waves of a group would decide differently and a barrier inside
/// such a branch would wait for threads that never come.
///
/// A program whose console waves are the host's (the first arm below) is taken wave-wide in
/// a group of several waves too: each wave then takes a widened branch on its own, as the
/// console's waves do, and nothing has the waves meet. That holds only while no group
/// barrier (`s_barrier`) of the program stands in a widened branch's region: a wave that does
/// not enter would leave the others waiting there. Such a program is not widened
/// ([`BARRIER_IN_WIDE`]); `choose_form` then goes on with the program's other forms.
///
/// `per_lane_resources`: the resources are tracked on the per-lane form of the program
/// instead of the widened one. A waterfall loop is proven on what a lane knows where it
/// enters the loop ([`resource::track`]); inside a widened branch a lane knows nothing of
/// its own EXEC bit, the proof fails, and the loop's first-lane read would be exchanged
/// between the host waves inside a loop each lane leaves on its own. The loop is the same
/// console code either way: a lane in EXEC is served on the pass that reads its own value,
/// and a lane outside EXEC (which the per-lane form does not bring there) has every
/// instruction of the loop masked off and leaves after one pass.
fn widen(
    container: &Container,
    native: &NativeProgram,
    program: &ir::Program,
    per_lane_resources: bool,
    first: Option<(&structure::Structured, &io::Io, &resource::Resources)>,
) -> Result<(Form, Option<u32>), ShaderError> {
    widen_with(
        container,
        native,
        program,
        per_lane_resources,
        Vec::new(),
        Vec::new(),
        first,
        None,
    )
}

const SCALAR_TEST_ROUNDS: usize = 8;

#[allow(clippy::too_many_arguments)]
fn widen_with(
    container: &Container,
    native: &NativeProgram,
    program: &ir::Program,
    per_lane_resources: bool,
    initial_wide: Vec<usize>,
    initial_latched: Vec<usize>,
    first: Option<(&structure::Structured, &io::Io, &resource::Resources)>,
    earlier: Option<&structure::Joins>,
) -> Result<(Form, Option<u32>), ShaderError> {
    const NOT: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "wave-wide branches in a thread group of several console waves",
    };
    match native.io {
        // (a program whose waves are the host's meets no one: no barrier, any group)
        StageIo::Cs(_) if !(native.wave64 && host_uses_wave32()) => {}
        StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64 => {}
        _ => return Err(NOT),
    }
    // (a thread group of several console waves: see above)
    let several_waves = match native.io {
        StageIo::Cs(cs) => cs.threads.iter().product::<u32>() > if native.wave64 { 64 } else { 32 },
        _ => false,
    };
    let mut wide: HashSet<usize> = initial_wide.into_iter().collect();
    let mut latched: HashSet<usize> = initial_latched.into_iter().collect();
    let mut settled = earlier
        .or(first.map(|this_first| this_first.0.joins()))
        .cloned();
    let per_lane = if per_lane_resources {
        let current_state = structure::structure(program)?;
        settled = Some(current_state.joins().clone());
        Some(resource::track(
            program,
            &native.layout,
            native.stage,
            Some(&current_state),
        )?)
    } else {
        None
    };
    let mut first = first.filter(|_| !per_lane_resources && wide.is_empty());
    let mut raised: Option<io::Io> = None;
    let mut tests: HashSet<usize> = Default::default();
    let mut test_rounds = 0usize;
    loop {
        let (made_st, tracked);
        let (current_state, io, res) = match first.take() {
            Some(this_first) => this_first,
            None => {
                let mut current_state = match &settled {
                    _ if !tests.is_empty() => {
                        structure::structure_wide_tests(program, &wide, &tests)?
                    }
                    Some(joins) => structure::structure_wide_after(program, &wide, joins)?,
                    None => structure::structure_wide(program, &wide)?,
                };
                if several_waves && barrier_in_wide(program, &current_state, &wide) {
                    return Err(BARRIER_IN_WIDE);
                }
                current_state.latched = wide.iter().any(|this_wide| latched.contains(this_wide));
                settled = Some(current_state.joins().clone());
                made_st = current_state;
                if raised.is_none() {
                    raised = Some(io::raise(program, native)?);
                }
                let made_io = raised.as_ref().expect("raised above");
                let res = match &per_lane {
                    Some(res) => res,
                    None => {
                        tracked =
                            resource::track(program, &native.layout, native.stage, Some(&made_st))?;
                        &tracked
                    }
                };
                (&made_st, made_io, res)
            }
        };
        if lower::made_on() && wave_scalar_tests_enabled() && test_rounds <= SCALAR_TEST_ROUNDS {
            let located = lower::scalar_tests(program, current_state);
            if located != tests {
                test_rounds += 1;
                tests = if test_rounds > SCALAR_TEST_ROUNDS {
                    Default::default()
                } else {
                    located
                };
                settled = None;
                continue;
            }
        }
        lower::take_needs();
        let r = emit_program(container, native, program, current_state, io, res);
        let needs = lower::take_needs();
        // (or translated for 64-lane waves still: shared memory read and written where not
        // every lane runs, whose blocks the lowering names too)
        let stuck = matches!(&r, Err(ShaderError::Unsupported { what, .. })
                if lower::needs_every_lane(what) || *what == lower::LANE_MASK && !needs.is_empty())
            || matches!(&r, Ok((_, Some(64)))) && !needs.is_empty();
        if !stuck {
            // The console-wave form ([`lower::with_made`]) gives every thread the console
            // wave's scalars only if none written where some lanes run is read where the
            // others run too (a thread that skipped the writer would hold another value):
            // refused otherwise.
            if lower::made_on() && r.is_ok() {
                let escapes = lower::scalar_escapes(program, current_state);
                if escapes.is_none_or(|this_escapes| !this_escapes.is_empty()) {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a scalar written where some lanes run, read where the others run",
                    });
                }
            }
            #[cfg(test)]
            WIDENED.set(wide.len());
            return r;
        }
        let (more, added) =
            lower::branches_and_latches(program, current_state, res, &needs).unwrap_or_default();
        let more: Vec<usize> = more
            .into_iter()
            .filter(|this_more| !wide.contains(this_more))
            .collect();
        if more.is_empty() {
            #[cfg(test)]
            WIDENED.set(wide.len());
            return r;
        }
        latched.extend(added);
        wide.extend(more);
    }
}

/// The bits of a corner's vertex index in a mesh primitive export. The hardware's export
/// gives each corner ten bits: a 9-bit index and above it the corner's edge flag (bits 9,
/// 19 and 29), which is no part of the index. `VELO_MESH_EDGE_FLAGS=1` reads it so;
/// without it all ten bits are taken as the index, and a primitive with an edge flag set
/// names a vertex past the declared count and is culled.
fn corner_index_mask() -> u32 {
    static ON: OnceLock<bool> = OnceLock::new();
    if *ON.get_or_init(|| env::var_os("VELO_MESH_EDGE_FLAGS").is_some_and(|value| value == "1")) {
        0x1FF
    } else {
        0x3FF
    }
}

fn pair_lds_counters(
    container: &Container,
    native: &NativeProgram,
    program: &ir::Program,
    rule: Option<by_hash::Rule>,
) -> bool {
    by_hash::hash(container) == 0x369c_be90_6ea7_2764
        && rule == Some(by_hash::Rule::LanePairs)
        && host_uses_wave32()
        && native.wave64
        && matches!(native.io, crate::native::StageIo::Cs(cs)
            if cs.threads.iter().product::<u32>() == 64 && by_hash::lds_bytes(&native.code, &cs) > 0)
        && has_multi_returning_lds_counters(program)
}

#[cfg(test)]
mod particle_visibility_tests {
    use super::*;
    use crate::dxbc;
    use crate::native::ComputeIo;
    use crate::native::StageIo;
    use std::env;
    use std::fs;

    const PAIRED: Option<by_hash::Rule> = Some(by_hash::Rule::LanePairs);

    fn with_host_wave<R>(lanes: u32, callback: impl FnOnce() -> R) -> R {
        struct Restore(Option<u32>);

        impl Drop for Restore {
            fn drop(&mut self) {
                lower::TEST_HOST_WAVE.set(self.0);
            }
        }

        let _restore = Restore(lower::TEST_HOST_WAVE.replace(Some(lanes)));
        callback()
    }

    fn counter_program(code: &[u32]) -> NativeProgram {
        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 12,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: 1 << 15,
                threads: [64, 1, 1],
            }),
            code: code
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect(),
        }
    }

    fn visibility_container() -> Vec<u8> {
        let file_path =
            env::var_os("VELO_TEST_CS_VISIBILITY").expect("CS_Visibility container path");
        fs::read(file_path).unwrap()
    }

    fn compute_group_and_wave_size(shader: &HostShader) -> (u32, u32, u32) {
        let dxil = Container::parse(&shader.dxil).unwrap();
        let psv = dxil.part(FourCC::PSV0).unwrap();
        let location = |displacement: usize| dxbc::u32_at(psv.data, 4 + displacement).unwrap();
        (
            location(36) * location(40) * location(44),
            location(16),
            location(20),
        )
    }

    #[test]
    fn early_counter_pairing_excludes_other_lane_pairs_shaders() {
        let native = counter_program(&[
            0x7E0A_0280,
            0xD880_0008,
            0x0700_0005,
            0xD880_000C,
            0x0800_0005,
            0xBF81_0000,
        ]);
        let build_result = crate::spill::build(&native).unwrap();
        let container = Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };
        with_host_wave(32, || {
            assert!(!pair_lds_counters(
                &container,
                &native,
                &build_result,
                PAIRED
            ));
        });
    }

    #[test]
    #[ignore = "requires the title's CS_Visibility container"]
    fn cs_visibility_translates_with_paired_lds_counters() {
        let raw_bytes = visibility_container();
        let parse_result = Container::parse(&raw_bytes).unwrap();
        assert_eq!(by_hash::hash(&parse_result), 0x369c_be90_6ea7_2764);
        let native = translated_program(&parse_result).unwrap();
        let build_result = crate::spill::build(&native).unwrap();
        let rule = by_hash::rule(&parse_result);
        with_host_wave(64, || {
            assert!(!pair_lds_counters(
                &parse_result,
                &native,
                &build_result,
                rule
            ));
        });
        with_host_wave(32, || {
            assert!(pair_lds_counters(
                &parse_result,
                &native,
                &build_result,
                rule
            ));
            let shader = translate(&raw_bytes).expect("paired CS_Visibility");
            assert_eq!(compute_group_and_wave_size(&shader), (32, 32, 32));
            assert_eq!(shader.lds_meetings, [0, 0]);
            if let Ok(mut validator) =
                validator::Validator::load(validator::Validator::default_path().as_deref())
            {
                validator
                    .validate(&mut shader.dxil.clone())
                    .expect("validate paired visibility shader");
            }
        });
    }

    #[test]
    #[ignore = "requires the title's CS_Visibility container"]
    fn refused_early_counter_pairing_is_refused_on_wave32_and_keeps_wave64_retry() {
        let raw_bytes = visibility_container();
        let parse_result = Container::parse(&raw_bytes).unwrap();
        let native = counter_program(&[
            0x7E0A_0280,
            0xD880_0008,
            0x0700_0005,
            0xD880_000C,
            0x0800_0705,
            0x7D8A_0080,
            0xBE94_246A,
            0xD84C_0010,
            0x0000_0700,
            0x88FE_7E14,
            0xBF81_0000,
        ]);
        let build_result = crate::spill::build(&native).unwrap();
        with_host_wave(32, || {
            assert!(pair_lds_counters(
                &parse_result,
                &native,
                &build_result,
                by_hash::rule(&parse_result)
            ));
            let err = lane_pairs(&parse_result, &native, &build_result)
                .expect_err("pairing must refuse a per-lane compare-exchange loop on LDS");
            assert!(
                matches!(err, ShaderError::Unsupported { what, .. } if what.starts_with("lane pairs:")),
                "{err:?}"
            );
            let refused = translate_built(&parse_result, &native, &build_result)
                .expect_err("wave32 host must refuse unsafe split counters");
            assert!(
                matches!(refused, ShaderError::Unsupported { what, .. }
                    if what.contains("multiple returning LDS counter atomics") && what.contains("lane pairs refused")),
                "{refused:?}"
            );
        });
        with_host_wave(64, || {
            struct RestoreWave32(Option<bool>);
            impl Drop for RestoreWave32 {
                fn drop(&mut self) {
                    lower::TEST_HOST_WAVE32.set(self.0);
                }
            }
            let _guard = RestoreWave32(lower::TEST_HOST_WAVE32.replace(Some(true)));
            let shader = translate_built(&parse_result, &native, &build_result)
                .expect("wave64 host retry preserves fallback");
            assert_eq!(compute_group_and_wave_size(&shader), (64, 32, 32));
        });
    }
}

/// A console wave64 compute program for a host of 32-lane waves, exact and without a group
/// barrier in its body: the program as the console runs it, each host thread running two
/// console lanes.
///
/// Every branch on a lane mask is taken by the whole wave ([`structure::structure_wide`]
/// with all of them), so the lanes of a wave stay together from the first instruction to the
/// last as on the console, EXEC is a guard on each vector instruction, and a scalar register
/// holds the wave's one value. Lowered as for a host of 64-lane waves, that is the console's
/// program lane for lane. [`lower::with_lane_pairs`] then gives each host thread lanes `n` and
/// `n + 32` of a console wave: a host wave of 32 holds all 64, and a ballot, a reduction, a
/// first-lane read is the console wave's without anything crossing between host waves.
///
/// For a thread group of whole 64-lane console waves (`threads % 64 == 0`); multi-wave
/// groups allocate one counter dword in group memory to assign each host wave its console
/// wave index (`shader::Shader::pair_lanes`).
fn lane_pairs(
    container: &Container,
    native: &NativeProgram,
    program: &ir::Program,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    let per_lane = structure::structure(program)?;
    let wide: HashSet<usize> = (0..program.blocks.len())
        .filter(|&index| per_lane.wave_any.get(index).copied().flatten().is_some())
        .collect();
    let current_state = structure::structure_wide_after(program, &wide, per_lane.joins())?;
    let io = io::raise(program, native)?;
    let res = resource::track(program, &native.layout, native.stage, Some(&current_state))?;
    lower::take_needs();
    let with_lane_pairs_result = lower::with_lane_pairs(|| {
        emit_program(container, native, program, &current_state, &io, &res)
    });
    lower::take_needs();
    with_lane_pairs_result.map(|(form, wave)| (form.shader, wave))
}

/// The translated program, and the wave size it requires of the host.
fn emit_program(
    this_container: &Container,
    native: &NativeProgram,
    program: &ir::Program,
    structured: &structure::Structured,
    io: &io::Io,
    resources: &resource::Resources,
) -> Result<(Form, Option<u32>), ShaderError> {
    let signature = |fourcc, native_16bit| -> Result<Vec<container::SigElement>, ShaderError> {
        match this_container.part(fourcc) {
            Some(piece) => signature_with(piece.data, native_16bit),
            None => Ok(Vec::new()),
        }
    };
    let pixel = native.stage == HwStage::Ps;
    let feeds_pixel = matches!(native.stage, HwStage::Vs | HwStage::Ms);
    let fp16_io = mesh_f16_intrinsic_sram_enabled() || mesh_fp16_io_enabled();
    let mut inputs = signature(FourCC::ISG1, pixel && fp16_io)?;
    let mut outputs = signature(FourCC::OSG1, feeds_pixel && fp16_io)?;
    // Interpolation as the console container's PSV0 declares it, falling back
    // to DXC's defaults when no PSV0 is present; pixel inputs that are read
    // also get the mode their barycentrics say.
    let psv_modes = this_container
        .part(FourCC::PSV0)
        .and_then(|value| psv_interps(value.data, pixel));
    let interpolated = if pixel { &mut inputs } else { &mut outputs };
    for item in interpolated {
        let from_psv = psv_modes.as_ref().and_then(|this_psv_modes| {
            let lookup_key = match item.row {
                Some(this_row) => (true, this_row, item.col, 0),
                None => (false, 0, 0, item.kind),
            };
            this_psv_modes
                .get(&lookup_key)
                .copied()
                .filter(|&chosen_mode| chosen_mode != 0)
        });
        item.interp = from_psv.unwrap_or(match (item.kind, item.comp) {
            (3, _) => 4,
            // Constant, as DXC declares it (the AMD compiler crashed on a
            // front face without a mode).
            (13, _) => 1,
            // Until a read says which mode (`lower`).
            (28, _) => 2,
            (0 | 6 | 7, 8 | 9) => 2,
            (0, _) => 1,
            _ => 0,
        });
    }
    // With a conservative depth output (SV_DepthLessEqual, GreaterEqual) DXIL
    // wants the position centroid (or per sample), as DXC declares it then.
    if pixel && outputs.iter().any(|e| matches!(e.kind, 18 | 19)) {
        for e in inputs.iter_mut().filter(|input| input.kind == 3) {
            if !matches!(e.interp, 5 | 7) {
                e.interp = 5;
            }
        }
    }
    // Per-primitive outputs are constant. The console never exports a
    // primitive id or cull flag a mesh shader writes (it culls with the
    // primitive export), so those rows are left out.
    let mut prims = signature(FourCC::PSG1, fp16_io)?;
    prims.retain(|e| !matches!(e.kind, 10 | 30));
    for prim in &mut prims {
        prim.interp = 1;
    }
    // A mesh group's id arrives multiplied by max(threads, vertices,
    // primitives) (the code divides by that); the thread count is in PSV0
    // from runtime info version 2 on.
    // shortcut: older containers fall back to the group's lane count, right
    // when the HLSL group fills its waves (the title's do).
    let mesh_stride = match &native.io {
        StageIo::Ms(millis) => {
            let psv = this_container.part(FourCC::PSV0).map(|item| item.data);
            let threads = psv
                .filter(|this_psv| dxbc::u32_at(this_psv, 0).is_ok_and(|value| value >= 48))
                .and_then(|this_psv| dxbc::u32_at(this_psv, 4 + 36).ok());
            threads.map_or(millis.threads, |this_threads| {
                this_threads
                    .max(millis.max_vertices)
                    .max(millis.max_primitives)
            })
        }
        _ => 0,
    };
    let pieces = lower::Parts {
        native,
        p: program,
        st: structured,
        io,
        res: resources,
        inputs,
        outputs,
        prims,
        mesh_stride,
    };
    let call_result = shader::with_rt_temporal_cap(
        by_hash::rt_temporal_blend_cap(this_container),
        by_hash::rt_spatial_filter_bypass(this_container),
        || {
            lower::with_idle_raw_loads(by_hash::idle_raw_loads(this_container), || {
                with_sound_legacy_muls(by_hash::sound_legacy_muls(this_container), || {
                    lower::lower(&pieces)
                })
            })
        },
    )?;
    let wave_size = call_result.wave_size;
    let static_samplers: Vec<StaticSampler> = call_result
        .samplers
        .iter()
        .enumerate()
        .map(|(index, &sampler)| {
            StaticSampler::from_words_for(sampler, call_result.sampler_compares(index))
        })
        .collect();
    let global_sampler_registers = call_result.title_samplers;
    let shader = HostShader {
        stage: if call_result.rect_mesh {
            HwStage::Ms
        } else {
            native.stage
        },
        dxil: call_result.dxil,
        user_data: call_result.user_data,
        static_samplers,
        global_sampler_regs: global_sampler_registers,
        samplers: call_result.samplers,
        root_cbvs: call_result.root_cbvs,
        root_srvs: call_result.root_srvs,
        root_uavs: call_result.root_uavs,
        store_provenance: call_result.store_provenance,
        root_indexed_views: resources.root_indexed_views.clone(),
        half_views: call_result.half_views,
        half_accesses: call_result.half_accesses,
        lds_meetings: call_result.lds_meetings,
        constant_reads: call_result.constant_reads,
        slot_views: call_result.slot_views,
        flat_tables: call_result.flat_tables,
        promo_cbvs: call_result.promo_cbvs,
        static_views: call_result.static_views,
    };
    Ok((
        Form {
            shader,
            loop_barriers: call_result.loop_barriers,
            split_lds_atomics: call_result.split_lds_atomics,
            stall_guard_off: ir::stall_guard_off(),
        },
        wave_size,
    ))
}

/// Per-element interpolation modes from a console container's `PSV0` part,
/// keyed by `(allocated, row, col, unallocated_kind)`.
fn psv_interps(raw_bytes: &[u8], inputs: bool) -> Option<HashMap<(bool, u32, u8, u8), u8>> {
    use crate::dxbc::u32_at;
    let details_size = u32_at(raw_bytes, 0).ok()? as usize;
    if details_size < 36 || 4 + details_size > raw_bytes.len() {
        return None;
    }
    let in_el = usize::from(*raw_bytes.get(4 + 28)?);
    let out_el = usize::from(*raw_bytes.get(4 + 29)?);
    let mut position = 4 + details_size;
    let resource_count = u32_at(raw_bytes, position).ok()? as usize;
    position += 4;
    if resource_count > 0 {
        let resource_size = u32_at(raw_bytes, position).ok()? as usize;
        position = position
            .checked_add(4)?
            .checked_add(resource_count.checked_mul(resource_size)?)?;
    }
    let text_length = u32_at(raw_bytes, position).ok()? as usize;
    position = position.checked_add(4)?.checked_add(text_length)?;
    let index_count = u32_at(raw_bytes, position).ok()? as usize;
    position = position
        .checked_add(4)?
        .checked_add(index_count.checked_mul(4)?)?;
    if position >= raw_bytes.len() {
        return Some(HashMap::default());
    }
    let el_size = u32_at(raw_bytes, position).ok()? as usize;
    position += 4;
    if el_size < 14 {
        return None;
    }
    let (begin, total) = if inputs { (0, in_el) } else { (in_el, out_el) };
    let finish = begin.checked_add(total)?;
    if position.checked_add(finish.checked_mul(el_size)?)? > raw_bytes.len() {
        return None;
    }
    let mut output = HashMap::with_capacity_and_hasher(total, Default::default());
    for index in begin..finish {
        let byte = &raw_bytes[position + index * el_size..position + (index + 1) * el_size];
        let allocation = byte[10] >> 6 & 1 != 0;
        let lookup_key = if allocation {
            (true, u32::from(byte[9]), (byte[10] >> 4) & 3, 0)
        } else {
            (false, 0, 0, byte[11])
        };
        output.insert(lookup_key, byte[13]);
    }
    Some(output)
}

std::thread_local! {
    static MESH_F16_INTRINSIC_SRAM_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static MESH_FP16_IO_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static LOAD_VECTORIZE_ALIGN_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W5_E2_LDS_PRELOAD_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static RAYQUERY_DEAD_LDS_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static INDIRECT_NOSPLIT_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn parse_opt_active_flag_default(contents: &str, name: &str, default: bool) -> bool {
    let mut output = default;
    for tok in contents.split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace()) {
        let tok = tok.trim();
        let Some((k, v)) = tok.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(name) {
            let vl = v.trim().to_ascii_lowercase();
            if matches!(vl.as_str(), "0" | "off" | "false" | "no") {
                output = false;
            } else if matches!(vl.as_str(), "1" | "on" | "true" | "yes") {
                output = true;
            }
        }
    }
    output
}

fn with_opt_override<R>(
    slot: &'static LocalKey<Cell<Option<bool>>>,
    enabled: bool,
    callback: impl FnOnce() -> R,
) -> R {
    struct Guard(&'static LocalKey<Cell<Option<bool>>>, Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.with(|o| o.set(self.1));
        }
    }
    let previous = slot.with(|o| o.replace(Some(enabled)));
    let _guard = Guard(slot, previous);
    callback()
}

/// Whether `W6-MESH-F16-INTRINSIC-SRAM` is enabled (Epoch 2 default ON when the
/// host GPU does not report missing native 16-bit shader ops; override via
/// `VELO_OPT_ACTIVE=...W6-MESH-F16-INTRINSIC-SRAM=0...`). Replaces software
/// `f16_bits` pack loops with native SM 6.6 `fptrunc` (exact IEEE-754 RNE, plus
/// exact 1-ULP RTZ correction when `rtz`), eliminates redundant `f16 <-> f32`
/// pack/unpack round-trips, and enables native 16-bit inter-stage I/O (`ISG1`/
/// `OSG1`/`PSG1`) matching Pack C3 mesh and pixel replacements.
pub fn mesh_f16_intrinsic_sram_enabled() -> bool {
    static ENV_ENABLED: OnceLock<bool> = OnceLock::new();
    if let Some(v) = MESH_F16_INTRINSIC_SRAM_OVERRIDE.with(|o| o.get()) {
        return v;
    }
    if HOST_NATIVE_16BIT.load(Ordering::Relaxed) == 2 {
        return false;
    }
    *ENV_ENABLED.get_or_init(|| {
        parse_opt_active_flag_default(
            &env::var("VELO_OPT_ACTIVE").unwrap_or_default(),
            "W6-MESH-F16-INTRINSIC-SRAM",
            true,
        )
    })
}

/// Runs `f` with [`mesh_f16_intrinsic_sram_enabled`] temporarily set to `on` on this thread.
pub fn with_mesh_f16_intrinsic_sram<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&MESH_F16_INTRINSIC_SRAM_OVERRIDE, enabled, callback)
}

/// Whether `W4-MESH-FP16-IO` is enabled (default OFF; opt-in via `VELO_OPT_ACTIVE`):
/// native 16-bit inter-stage signature elements (`OSG1`, `PSG1`, `ISG1`) and direct
/// 16-bit attribute loads/stores without `W6-MESH-F16-INTRINSIC-SRAM` `fptrunc`.
pub fn mesh_fp16_io_enabled() -> bool {
    static ENV_ENABLED: OnceLock<bool> = OnceLock::new();
    if let Some(v) = MESH_FP16_IO_OVERRIDE.with(|o| o.get()) {
        return v;
    }
    if HOST_NATIVE_16BIT.load(Ordering::Relaxed) == 2 {
        return false;
    }
    *ENV_ENABLED.get_or_init(|| {
        parse_opt_active_flag_default(
            &env::var("VELO_OPT_ACTIVE").unwrap_or_default(),
            "W4-MESH-FP16-IO",
            false,
        )
    })
}

/// Temporarily overrides [`mesh_fp16_io_enabled`] on the current thread.
pub fn with_mesh_fp16_io<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&MESH_FP16_IO_OVERRIDE, enabled, callback)
}

/// Whether `W4-LOAD-VECTORIZE-ALIGN` is enabled (Epoch 2 opt-in `=1`; default OFF
/// after Stage B2 caused `b1` replay failures with zero `b4` win).
pub fn load_vectorize_align_enabled() -> bool {
    static ENV_ENABLED: OnceLock<bool> = OnceLock::new();
    LOAD_VECTORIZE_ALIGN_OVERRIDE
        .with(|o| o.get())
        .unwrap_or_else(|| {
            *ENV_ENABLED.get_or_init(|| {
                parse_opt_active_flag_default(
                    &env::var("VELO_OPT_ACTIVE").unwrap_or_default(),
                    "W4-LOAD-VECTORIZE-ALIGN",
                    false,
                )
            })
        })
}

pub fn with_load_vectorize_align<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&LOAD_VECTORIZE_ALIGN_OVERRIDE, enabled, callback)
}

/// Whether `W5-E2-LDS-PRELOAD` is enabled (Epoch 2 opt-in `=1`; default OFF
/// after Stage B2 caused `b1` replay failures with zero `b4` win).
pub fn w5_e2_lds_preload_enabled() -> bool {
    static ENV_ENABLED: OnceLock<bool> = OnceLock::new();
    W5_E2_LDS_PRELOAD_OVERRIDE
        .with(|o| o.get())
        .unwrap_or_else(|| {
            *ENV_ENABLED.get_or_init(|| {
                parse_opt_active_flag_default(
                    &env::var("VELO_OPT_ACTIVE").unwrap_or_default(),
                    "W5-E2-LDS-PRELOAD",
                    false,
                )
            })
        })
}

pub fn with_w5_e2_lds_preload<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W5_E2_LDS_PRELOAD_OVERRIDE, enabled, callback)
}

/// Whether `W5-RAYQUERY-DEAD-LDS` is enabled (Epoch 2 opt-in `=1`; default OFF
/// after Stage B2 caused `b1` replay failures with zero `b4` win).
pub fn rayquery_dead_lds_enabled() -> bool {
    static ENV_ENABLED: OnceLock<bool> = OnceLock::new();
    RAYQUERY_DEAD_LDS_OVERRIDE
        .with(|o| o.get())
        .unwrap_or_else(|| {
            *ENV_ENABLED.get_or_init(|| {
                parse_opt_active_flag_default(
                    &env::var("VELO_OPT_ACTIVE").unwrap_or_default(),
                    "W5-RAYQUERY-DEAD-LDS",
                    false,
                )
            })
        })
}

pub fn with_rayquery_dead_lds<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&RAYQUERY_DEAD_LDS_OVERRIDE, enabled, callback)
}

/// Whether `W7-INDIRECT-NOSPLIT` is enabled (Epoch 2 default ON; `=0` disables).
pub fn indirect_nosplit_enabled() -> bool {
    static ENV_ENABLED: OnceLock<bool> = OnceLock::new();
    INDIRECT_NOSPLIT_OVERRIDE
        .with(|o| o.get())
        .unwrap_or_else(|| {
            *ENV_ENABLED.get_or_init(|| {
                parse_opt_active_flag_default(
                    &env::var("VELO_OPT_ACTIVE").unwrap_or_default(),
                    "W7-INDIRECT-NOSPLIT",
                    true,
                )
            })
        })
}

pub fn with_indirect_nosplit<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&INDIRECT_NOSPLIT_OVERRIDE, enabled, callback)
}

std::thread_local! {
    static E3_MESH_FOLD_DYN_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static E3_FMAD_CONTRACT_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static E3_LOAD_VEC_WIDE_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static E3_NATIVE_F16_EXT_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static E3_DEMAND_SINK_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static E3_UNIFORM_VIEWID_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static E3_GFX_ULDC_S3_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static E3_GFX_ULDC_PS_S2_CAP_OVR: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
    static W32_PRESSURE_HOIST_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static LEGACY_MUL_ZERO_SIGN_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W32_PRESSURE_V2_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static NV_UNIFORM_SIZE_VIEW_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static F16_SSA_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static FLM_FMAD_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W32_CBV_REMAT_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static F1_FAST_SCAN_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static WRITE_ONLY_LDS_STRIP_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static FIXED_LDS_STORES_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static WAVE_SCALAR_TESTS_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static UNREAD_QUERY_STATE_DROP_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static LANE_GUARD_DEMAND_OVR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn parse_env_or_opt_flag(environment_variable: &str, opt_name: &str, default: bool) -> bool {
    if let Ok(v) = env::var(environment_variable) {
        let vl = v.trim().to_ascii_lowercase();
        if matches!(vl.as_str(), "0" | "off" | "false" | "no") {
            return false;
        }
        if matches!(vl.as_str(), "1" | "on" | "true" | "yes") {
            return true;
        }
    }
    parse_opt_active_flag_default(
        &env::var("VELO_OPT_ACTIVE").unwrap_or_default(),
        opt_name,
        default,
    )
}

/// Epoch-3 Lever #1: Dynamic-count uniform-prologue `mesh_fold` reconciliation with
/// `VELO_MESH_EXACT=Live`, dynamic trip-count capping, and `UR*`-budgeted uniform hoisting.
pub fn e3_mesh_fold_dyn_enabled() -> bool {
    if let Some(v) = E3_MESH_FOLD_DYN_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_E3_MESH_FOLD_DYN", "E3-MESH-FOLD-DYN", true))
}

pub fn with_e3_mesh_fold_dyn<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&E3_MESH_FOLD_DYN_OVR, enabled, callback)
}

/// Epoch-3 Lever #2: Monotone exponent-interval lattice + Bitwuzla-verified `FMad` contraction.
pub fn e3_fmad_contract_enabled() -> bool {
    if let Some(v) = E3_FMAD_CONTRACT_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_E3_FMAD_CONTRACT", "E3-FMAD-CONTRACT", true))
}

pub fn with_e3_fmad_contract<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&E3_FMAD_CONTRACT_OVR, enabled, callback)
}

/// Epoch-3 Lever #5: Direct `s_buffer_load` `Load2/4`, widened `shifted_raw` split (`<=4095`),
/// `i32` `load_vec`, uniform span 192, and `pass_guard_in_heap_shifts`.
pub fn e3_load_vec_wide_enabled() -> bool {
    if let Some(v) = E3_LOAD_VEC_WIDE_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_E3_LOAD_VEC_WIDE", "E3-LOAD-VEC-WIDE", false))
}

pub fn with_e3_load_vec_wide<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&E3_LOAD_VEC_WIDE_OVR, enabled, callback)
}

/// Epoch-3 Lever #3: Graphics-stage (`PS`/`MS`/`VS`) `space3` flat-table `ULDC`.
pub fn e3_gfx_uldc_s3_enabled() -> bool {
    if let Some(v) = E3_GFX_ULDC_S3_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_GFX_ULDC_S3", "E3-GFX-ULDC-S3", true))
}

pub fn with_e3_gfx_uldc_s3<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&E3_GFX_ULDC_S3_OVR, enabled, callback)
}

/// Epoch-3 Lever #3: Graphics `PS` `space2` promo-CBV cap (`0..=4`; default `4` on
/// native Windows NVIDIA, `0` otherwise; `VELO_GFX_ULDC_PS_S2_CAP=0` disables).
pub fn e3_gfx_uldc_ps_s2_cap() -> u8 {
    if let Some(v) = E3_GFX_ULDC_PS_S2_CAP_OVR.with(|o| o.get()) {
        return v;
    }
    static ENV: OnceLock<Option<u8>> = OnceLock::new();
    let environment = *ENV.get_or_init(|| {
        env::var("VELO_GFX_ULDC_PS_S2_CAP")
            .ok()
            .and_then(|value| value.trim().parse::<u8>().ok())
            .map(|item| item.min(4))
    });
    environment.unwrap_or_else(|| if host_nvidia_windows() { 4 } else { 0 })
}

pub fn with_e3_gfx_uldc_ps_s2_cap<R>(limit: u8, callback: impl FnOnce() -> R) -> R {
    let previous = E3_GFX_ULDC_PS_S2_CAP_OVR.with(|o| o.replace(Some(limit.min(4))));
    struct Reset(Option<u8>);
    impl Drop for Reset {
        fn drop(&mut self) {
            E3_GFX_ULDC_PS_S2_CAP_OVR.with(|o| o.set(self.0));
        }
    }
    let _g = Reset(previous);
    callback()
}

/// Epoch-3 Lever #4: Expanded native SM 6.2 `half` / `f16x2` (`v_pk_fma_f16` + `retype_half_joins`).
pub fn e3_native_f16_ext_enabled() -> bool {
    if let Some(v) = E3_NATIVE_F16_EXT_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_E3_NATIVE_F16_EXT", "E3-NATIVE-F16-EXT", true))
}

pub fn with_e3_native_f16_ext<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&E3_NATIVE_F16_EXT_OVR, enabled, callback)
}

/// Epoch-3 Lever #7: Pure load-only exit-path `DEMAND-SINK` + de-speculated `licm()`.
pub fn e3_demand_sink_enabled() -> bool {
    if let Some(v) = E3_DEMAND_SINK_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_E3_DEMAND_SINK", "E3-DEMAND-SINK", false))
}

pub fn with_e3_demand_sink<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&E3_DEMAND_SINK_OVR, enabled, callback)
}

/// Epoch-3 Lever #10: `UR*` uniformity expansion + `ReadLaneElimination` + exact `dx.viewIdState` + `u32_range`.
pub fn e3_uniform_viewid_enabled() -> bool {
    if let Some(v) = E3_UNIFORM_VIEWID_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_E3_UNIFORM_VIEWID", "E3-UNIFORM-VIEWID", false))
}

pub fn with_e3_uniform_viewid<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&E3_UNIFORM_VIEWID_OVR, enabled, callback)
}

/// W32 M2 Lever 1: Pressure-budgeted LICM + orphan-offset-free D2 deschoist.
pub fn w32_pressure_hoist_enabled() -> bool {
    if let Some(v) = W32_PRESSURE_HOIST_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_W32_PRESSURE_HOIST", "W32-PRESSURE-HOIST", true))
}

pub fn with_w32_pressure_hoist<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W32_PRESSURE_HOIST_OVR, enabled, callback)
}

pub fn f1_fast_scan_enabled() -> bool {
    if let Some(v) = F1_FAST_SCAN_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_F1_FAST_SCAN", "F1-FAST-SCAN", true))
}

pub fn with_f1_fast_scan<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&F1_FAST_SCAN_OVR, enabled, callback)
}

pub fn write_only_lds_strip_enabled() -> bool {
    if let Some(v) = WRITE_ONLY_LDS_STRIP_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_env_or_opt_flag("VELO_WRITE_ONLY_LDS_STRIP", "WRITE-ONLY-LDS-STRIP", true)
    })
}

pub fn with_write_only_lds_strip<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&WRITE_ONLY_LDS_STRIP_OVR, enabled, callback)
}

pub fn fixed_lds_stores_enabled() -> bool {
    if let Some(v) = FIXED_LDS_STORES_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_FIXED_LDS_STORES", "FIXED-LDS-STORES", true))
}

pub fn with_fixed_lds_stores<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&FIXED_LDS_STORES_OVR, enabled, callback)
}

pub fn wave_scalar_tests_enabled() -> bool {
    if let Some(v) = WAVE_SCALAR_TESTS_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_WAVE_SCALAR_TESTS", "WAVE-SCALAR-TESTS", true))
}

pub fn with_wave_scalar_tests<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&WAVE_SCALAR_TESTS_OVR, enabled, callback)
}

pub fn unread_query_state_drop_enabled() -> bool {
    if let Some(v) = UNREAD_QUERY_STATE_DROP_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_env_or_opt_flag(
            "VELO_UNREAD_QUERY_STATE_DROP",
            "UNREAD-QUERY-STATE-DROP",
            true,
        )
    })
}

pub fn with_unread_query_state_drop<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&UNREAD_QUERY_STATE_DROP_OVR, enabled, callback)
}

pub fn lane_guard_demand_enabled() -> bool {
    if let Some(v) = LANE_GUARD_DEMAND_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_LANE_GUARD_DEMAND", "LANE-GUARD-DEMAND", true))
}

pub fn with_lane_guard_demand<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&LANE_GUARD_DEMAND_OVR, enabled, callback)
}

pub fn w32_pressure_v2_enabled() -> bool {
    if let Some(v) = W32_PRESSURE_V2_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_W32_PRESSURE_V2", "W32-PRESSURE-V2", true))
}

pub fn with_w32_pressure_v2<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W32_PRESSURE_V2_OVR, enabled, callback)
}

pub fn nv_uniform_size_view_enabled() -> bool {
    if let Some(v) = NV_UNIFORM_SIZE_VIEW_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_env_or_opt_flag("VELO_NV_UNIFORM_SIZE_VIEW", "NV-UNIFORM-SIZE-VIEW", false)
    })
}

pub fn with_nv_uniform_size_view<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&NV_UNIFORM_SIZE_VIEW_OVR, enabled, callback)
}

pub fn f16_ssa_enabled() -> bool {
    if let Some(v) = F16_SSA_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_F16_SSA", "F16-SSA", false))
}

pub fn with_f16_ssa<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&F16_SSA_OVR, enabled, callback)
}

pub fn flm_fmad_enabled() -> bool {
    if let Some(v) = FLM_FMAD_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_FLM_FMAD", "FLM-FMAD", false))
}

pub fn with_flm_fmad<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&FLM_FMAD_OVR, enabled, callback)
}

/// Whether a legacy multiply keeps +0 for a zero factor of either sign: a plain product only
/// for two factors that are never zero, a compare for every factor that may be.
pub fn legacy_mul_zero_sign_enabled() -> bool {
    if let Some(v) = LEGACY_MUL_ZERO_SIGN_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_env_or_opt_flag("VELO_LEGACY_MUL_ZERO_SIGN", "LEGACY-MUL-ZERO-SIGN", false)
    })
}

pub fn with_legacy_mul_zero_sign<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&LEGACY_MUL_ZERO_SIGN_OVR, enabled, callback)
}

/// Runs `f` with legacy multiplies translated soundly when `on`: guards stripped only over
/// operands bounded away from overflow, and +0 kept for a zero factor of either sign.
pub fn with_sound_legacy_muls<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    if enabled {
        with_flm_fmad(true, || with_legacy_mul_zero_sign(true, callback))
    } else {
        callback()
    }
}

/// W32 M2 Lever 2: High-pressure (>=120r) constant-bank CBV & const-offset rematerialization.
pub fn w32_cbv_remat_enabled() -> bool {
    if let Some(v) = W32_CBV_REMAT_OVR.with(|o| o.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_env_or_opt_flag("VELO_W32_CBV_REMAT", "W32-CBV-REMAT", false))
}

pub fn with_w32_cbv_remat<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W32_CBV_REMAT_OVR, enabled, callback)
}

/// The rows of an already-emitted host `ISG1`/`OSG1` part, preserving any
/// native 16-bit component types the producer/consumer stage declared.
pub(super) fn host_signature(piece: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    signature_with(
        piece,
        mesh_f16_intrinsic_sram_enabled() || mesh_fp16_io_enabled(),
    )
}

/// The rows of an `ISG1`/`OSG1` part.
fn signature_with(
    piece: &[u8],
    native_16bit: bool,
) -> Result<Vec<container::SigElement>, ShaderError> {
    use crate::dxbc::u32_at;
    let total = u32_at(piece, 0)? as usize;
    let base = u32_at(piece, 4)? as usize;
    let mut output = Vec::with_capacity(total);
    for this_index in 0..total {
        let location = base + 32 * this_index;
        let name_at = u32_at(piece, location + 4)? as usize;
        let name = piece
            .get(name_at..)
            .and_then(|value| value.split(|&b| b == 0).next())
            .ok_or(ShaderError::Malformed("signature name out of bounds"))?;
        let bit_mask = *piece
            .get(location + 24)
            .ok_or(ShaderError::Malformed("truncated"))?;
        if u32_at(piece, location + 28)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a minimum-precision signature element",
            });
        }
        if u32_at(piece, location)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a signature element of another stream",
            });
        }
        let category = match u32_at(piece, location + 12)? {
            0 => 0,
            1 => 3,
            2 => 6,
            3 => 7,
            4 => 4,
            5 => 5,
            6 => 1,
            7 => 10,
            8 => 2,
            9 => 13,
            10 => 12,
            64 => 16,
            65 => 17,
            66 => 14,
            67 => 19,
            68 => 18,
            69 => 20,
            70 => 15,
            23 => 28, // barycentrics
            25 => 30, // cull primitive
            _ => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a system value in the signature",
                });
            }
        };
        // 16-bit elements are declared 32-bit; reading or writing one
        // converts (16-bit values travel packed on the console).
        let raw_value = u32_at(piece, location + 16)?;
        let comp = match (category, raw_value) {
            // DXIL declares the front face a uint (the validator insists).
            (13, _) => 5,
            (0, 4) if native_16bit => 3,
            (0, 5) if native_16bit => 2,
            (0, 6) if native_16bit => 8,
            (_, 1 | 4) => 5,
            (_, 2 | 5) => 4,
            (_, 3 | 6) => 9,
            (_, c) => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: match c {
                        0 => "a signature element of unknown type",
                        _ => "a 64-bit signature element",
                    },
                });
            }
        };
        let register = u32_at(piece, location + 20)?;
        output.push(container::SigElement {
            name: String::from_utf8_lossy(name).into_owned(),
            index: u32_at(piece, location + 8)?,
            kind: category,
            comp,
            interp: 0,
            row: (register != u32::MAX).then_some(register),
            col: bit_mask.trailing_zeros().min(3) as u8,
            cols: bit_mask.count_ones().max(1) as u8,
            usage: 0,
            half: (4..=6).contains(&raw_value),
        });
    }
    Ok(output)
}

thread_local! {
    static W11_FLAT_TABLE_ULDC_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W11_PROMO_CBV_ULDC_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W11_ULDC_SKIP_MESH_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W11_ULDC_COMPUTE_ONLY_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W11_ULDC_NO_PROMO_GFX_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W11_ULDC_CS_S3_ONLY_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W11_ULDC_CS_S2_ONLY_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W11_PROMO_WINDOW_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W11_CS_SINGLE_ROOT_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static CS_BANK0_OVERRIDE: std::cell::Cell<Option<CsBank0>> = const { std::cell::Cell::new(None) };
}

/// Scoped root and descriptor choices that can vary between translations in the
/// same process. An explicit false can override a stage default, so keep it
/// distinct from no override.
fn root_translation_overrides() -> [Option<bool>; 11] {
    let bank = CS_BANK0_OVERRIDE.get();
    [
        bank.map(CsBank0::s23),
        bank.map(CsBank0::single_root),
        W11_FLAT_TABLE_ULDC_OVERRIDE.get(),
        W11_PROMO_CBV_ULDC_OVERRIDE.get(),
        W11_ULDC_SKIP_MESH_OVERRIDE.get(),
        W11_ULDC_COMPUTE_ONLY_OVERRIDE.get(),
        W11_ULDC_NO_PROMO_GFX_OVERRIDE.get(),
        W11_ULDC_CS_S3_ONLY_OVERRIDE.get(),
        W11_ULDC_CS_S2_ONLY_OVERRIDE.get(),
        W11_PROMO_WINDOW_OVERRIDE.get(),
        W11_CS_SINGLE_ROOT_OVERRIDE.get(),
    ]
}

/// The compute-only `space3`/`space2` stack and the single compute root as bank 0 runs them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CsBank0 {
    s23: bool,
    single_root: bool,
}

impl CsBank0 {
    /// Bank 0 takes the single compute root only together with the rest of the stack.
    pub const fn resolve(single_bank: bool, single_root: bool) -> Self {
        Self {
            s23: single_bank,
            single_root: single_bank && single_root,
        }
    }

    pub const fn s23(self) -> bool {
        self.s23
    }

    pub const fn single_root(self) -> bool {
        self.single_root
    }
}

static CS_BANK0: OnceLock<CsBank0> = OnceLock::new();

/// Settles what bank 0 runs, before the first translation; the first call stands.
pub fn set_cs_bank0(bank0: CsBank0) -> CsBank0 {
    *CS_BANK0.get_or_init(|| bank0)
}

/// What bank 0 runs ([`set_cs_bank0`]), nothing of it until that is settled.
pub fn cs_bank0() -> CsBank0 {
    CS_BANK0_OVERRIDE
        .get()
        .or_else(|| CS_BANK0.get().copied())
        .unwrap_or_default()
}

/// Temporarily overrides [`cs_bank0`] on the current thread.
pub fn with_cs_bank0<R>(bank0: CsBank0, callback: impl FnOnce() -> R) -> R {
    struct Guard(Option<CsBank0>);
    impl Drop for Guard {
        fn drop(&mut self) {
            CS_BANK0_OVERRIDE.set(self.0);
        }
    }
    let _guard = Guard(CS_BANK0_OVERRIDE.replace(Some(bank0)));
    callback()
}

fn read_cs_s23_override(lookup_key: &'static LocalKey<Cell<Option<bool>>>, opt_name: &str) -> bool {
    if let Some(v) = lookup_key.get() {
        return v;
    }
    if let Some(opt_active_flag) = parse_opt_active_flag(opt_name) {
        return opt_active_flag;
    }
    cs_bank0().s23
}

fn parse_opt_active_flag(name: &str) -> Option<bool> {
    let raw_value = env::var("VELO_OPT_ACTIVE").ok()?;
    let mut located = None;
    for record in raw_value.split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace()) {
        let Some((k, v)) = record.trim().split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(name) {
            let ascii_lowercase = v.trim().to_ascii_lowercase();
            located = match ascii_lowercase.as_str() {
                "1" | "true" | "on" | "yes" => Some(true),
                "0" | "false" | "off" | "no" => Some(false),
                _ => located,
            };
        }
    }
    located
}

pub(crate) fn flat_table_uldc_override() -> Option<bool> {
    W11_FLAT_TABLE_ULDC_OVERRIDE.get()
}

pub fn flat_table_uldc_enabled() -> bool {
    read_cs_s23_override(&W11_FLAT_TABLE_ULDC_OVERRIDE, "W11-FLAT-TABLE-ULDC")
}
pub fn with_flat_table_uldc<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W11_FLAT_TABLE_ULDC_OVERRIDE, enabled, callback)
}
pub(crate) fn promo_cbv_uldc_override() -> Option<bool> {
    W11_PROMO_CBV_ULDC_OVERRIDE.get()
}

pub fn promo_cbv_uldc_enabled() -> bool {
    read_cs_s23_override(&W11_PROMO_CBV_ULDC_OVERRIDE, "W11-PROMO-CBV-ULDC")
}
pub fn with_promo_cbv_uldc<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W11_PROMO_CBV_ULDC_OVERRIDE, enabled, callback)
}
pub fn uldc_skip_mesh_enabled() -> bool {
    W11_ULDC_SKIP_MESH_OVERRIDE
        .get()
        .or_else(|| parse_opt_active_flag("W11-ULDC-SKIP-MESH"))
        .unwrap_or(false)
}
pub fn with_uldc_skip_mesh<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W11_ULDC_SKIP_MESH_OVERRIDE, enabled, callback)
}
pub fn uldc_compute_only_enabled() -> bool {
    read_cs_s23_override(&W11_ULDC_COMPUTE_ONLY_OVERRIDE, "W11-ULDC-COMPUTE-ONLY")
}
pub fn with_uldc_compute_only<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W11_ULDC_COMPUTE_ONLY_OVERRIDE, enabled, callback)
}
pub fn uldc_no_promo_gfx_enabled() -> bool {
    W11_ULDC_NO_PROMO_GFX_OVERRIDE
        .get()
        .or_else(|| parse_opt_active_flag("W11-ULDC-NO-PROMO-GFX"))
        .unwrap_or(false)
}
pub fn with_uldc_no_promo_gfx<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W11_ULDC_NO_PROMO_GFX_OVERRIDE, enabled, callback)
}
pub fn uldc_cs_s3_only_enabled() -> bool {
    W11_ULDC_CS_S3_ONLY_OVERRIDE
        .get()
        .or_else(|| parse_opt_active_flag("W11-ULDC-COMPUTE-S3-ONLY"))
        .unwrap_or(false)
}
pub fn with_uldc_cs_s3_only<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W11_ULDC_CS_S3_ONLY_OVERRIDE, enabled, callback)
}
pub fn uldc_cs_s2_only_enabled() -> bool {
    W11_ULDC_CS_S2_ONLY_OVERRIDE
        .get()
        .or_else(|| parse_opt_active_flag("W11-ULDC-COMPUTE-S2-ONLY"))
        .unwrap_or(false)
}
pub fn with_uldc_cs_s2_only<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W11_ULDC_CS_S2_ONLY_OVERRIDE, enabled, callback)
}
pub fn promo_window_enabled() -> bool {
    read_cs_s23_override(&W11_PROMO_WINDOW_OVERRIDE, "W11-PROMO-WINDOW")
}

thread_local! {
    static STATIC_VIEW_PROMO_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static PS_SPACE4_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static PS_SPACE4_MAX_INPUTS_OVERRIDE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static CS_SPACE4_MIN_INSTS_OVERRIDE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Default maximum PS interpolant count (`StageIo::Ps::inputs.len()`) eligible for
/// full-table `space4` promotion. Keeps fullscreen/tiled-lighting/postfx PS (`0..=2`
/// inputs, 1 draw/f) while skipping 3D mesh G-Buffer PS (`>=4` inputs, 50-270 draws/f)
/// whose per-object material tables churn `CopyDescriptors` on every draw.
/// Selected native Blackwell mesh shaders use a separate capped SRV table.
pub const DEFAULT_PS_SPACE4_MAX_INPUTS: usize = 3;

/// Default minimum GFX10 instruction count for compute `space4` promotion.
pub const DEFAULT_CS_SPACE4_MIN_INSTS: usize = 700;

/// Pure-native Tier-3 static SRV/UAV promotion into the 1-DW `space4` descriptor table
/// (CS `t0..t31` + `u0..u15`; PS `t0..t63` + `u0..u15`). Default ON (`VELO_STATIC_VIEW_PROMO=0` disables).
pub fn static_view_promo_enabled() -> bool {
    if let Some(v) = STATIC_VIEW_PROMO_OVERRIDE.get() {
        return v;
    }
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !env::var("VELO_STATIC_VIEW_PROMO").ok().is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
    })
}

pub fn with_static_view_promo<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&STATIC_VIEW_PROMO_OVERRIDE, enabled, callback)
}

/// Pixel-shader `space4` static view promotion (`t0..t63` SRVs + `u0..u15` UAVs).
/// Default ON (`VELO_PS_SPACE4=0` disables).
pub fn ps_space4_enabled() -> bool {
    if let Some(v) = PS_SPACE4_OVERRIDE.get() {
        return v;
    }
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !env::var("VELO_PS_SPACE4").ok().is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
    })
}

pub fn with_ps_space4<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&PS_SPACE4_OVERRIDE, enabled, callback)
}

/// Maximum PS interpolant input count eligible for `space4` static-view promotion
/// (default `3`; override via `VELO_PS_SPACE4_MAX_INPUTS`, e.g. `255` for all PS).
pub fn ps_space4_max_inputs() -> usize {
    if let Some(v) = PS_SPACE4_MAX_INPUTS_OVERRIDE.with(|c| c.get()) {
        return v;
    }
    static MAX_INPUTS: OnceLock<usize> = OnceLock::new();
    *MAX_INPUTS.get_or_init(|| {
        env::var("VELO_PS_SPACE4_MAX_INPUTS")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_PS_SPACE4_MAX_INPUTS)
    })
}

pub fn with_ps_space4_max_inputs<R>(maximum_inputs: usize, callback: impl FnOnce() -> R) -> R {
    let previous = PS_SPACE4_MAX_INPUTS_OVERRIDE.replace(Some(maximum_inputs));
    struct Reset(Option<usize>);
    impl Drop for Reset {
        fn drop(&mut self) {
            PS_SPACE4_MAX_INPUTS_OVERRIDE.set(self.0);
        }
    }
    let _g = Reset(previous);
    callback()
}

/// Minimum GFX10 instruction count for compute `space4` promotion
/// (default `700`; override via `VELO_CS_SPACE4_MIN_INSTS`).
pub fn cs_space4_min_insts() -> usize {
    if let Some(v) = CS_SPACE4_MIN_INSTS_OVERRIDE.get() {
        return v;
    }
    static MIN_INSTS: OnceLock<usize> = OnceLock::new();
    *MIN_INSTS.get_or_init(|| {
        env::var("VELO_CS_SPACE4_MIN_INSTS")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_CS_SPACE4_MIN_INSTS)
    })
}

pub fn with_cs_space4_min_insts<R>(minimum_instructions: usize, callback: impl FnOnce() -> R) -> R {
    let previous = CS_SPACE4_MIN_INSTS_OVERRIDE.replace(Some(minimum_instructions));
    struct Reset(Option<usize>);
    impl Drop for Reset {
        fn drop(&mut self) {
            CS_SPACE4_MIN_INSTS_OVERRIDE.set(self.0);
        }
    }
    let _g = Reset(previous);
    callback()
}
pub fn with_promo_window<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W11_PROMO_WINDOW_OVERRIDE, enabled, callback)
}
/// Selects the dense title-sampler register ABI for graphics translations.
pub fn gfx_static_sampler_root_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        static_sampler_root_from(env::var("VELO_GFX_STATIC_SAMPLER_ROOT").ok().as_deref())
    })
}

fn static_sampler_root_from(contents: Option<&str>) -> bool {
    !contents.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

pub fn cs_single_root_enabled() -> bool {
    W11_CS_SINGLE_ROOT_OVERRIDE
        .get()
        .or_else(|| parse_opt_active_flag("W11-CS-SINGLE-ROOT"))
        .unwrap_or_else(|| cs_bank0().single_root)
}
pub fn with_cs_single_root<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    with_opt_override(&W11_CS_SINGLE_ROOT_OVERRIDE, enabled, callback)
}

#[cfg(test)]
mod static_sampler_root_tests {
    use super::static_sampler_root_from;

    #[test]
    fn static_sampler_root_is_on_unless_turned_off() {
        for enabled in [None, Some(""), Some("1"), Some("on"), Some("yes")] {
            assert!(static_sampler_root_from(enabled), "{enabled:?}");
        }
        for off in ["0", "off", "OFF", " false ", "No"] {
            assert!(!static_sampler_root_from(Some(off)), "{off:?}");
        }
    }
}

// These experiments only apply to native NVIDIA wave32 translations. The host
// checks stay outside OnceLock because a process can translate for both widths.
macro_rules! w4_switch {
    ($name:ident, $key:literal) => {
        pub(crate) fn $name() -> bool {
            static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            host_nvidia()
                && host_uses_wave32()
                && *ON.get_or_init(|| {
                    std::env::var($key).is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true"))
                })
        }
    };
}
w4_switch!(w4_byte_loop, "VELO_W4_BYTE_LOOP");
w4_switch!(w4_early_counts, "VELO_W4_EARLY_COUNTS");
w4_switch!(mesh_guard_merge, "VELO_MESH_GUARD_MERGE");
w4_switch!(w4_table_span, "VELO_W4_TABLE_SPAN");
w4_switch!(w4_cliff_requested, "VELO_W4_CLIFF");

static HOST_BLACKWELL: AtomicBool = AtomicBool::new(false);

/// An unknown adapter must not opt into architecture-specific scheduling.
pub fn set_host_blackwell(available: bool) {
    HOST_BLACKWELL.store(available, Ordering::Relaxed);
}

/// Native Blackwell wave32 profile for capped views and measured schedules.
/// Part of the shader cache key even when the general W4 pass is off.
pub fn native_blackwell_wave32() -> bool {
    host_blackwell() && host_nvidia_windows() && host_uses_wave32()
}

pub fn host_blackwell() -> bool {
    HOST_BLACKWELL.load(Ordering::Relaxed)
}

pub(crate) fn w4_cliff() -> bool {
    w4_cliff_requested()
        && HOST_BLACKWELL.load(Ordering::Relaxed)
        && !w32_cbv_remat_enabled()
        && !env::var("VELO_E3_DEMAND_SINK")
            .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"))
}

#[cfg(test)]
mod dense_user_data_tests {
    use super::*;

    fn pixel_reading(places: &[(u32, u32)]) -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: Vec::new(),
            user_data: places
                .iter()
                .enumerate()
                .map(|(this_index, &(index, sparse))| UserData {
                    index,
                    slot: this_index as u8,
                    root: RootType::Table,
                    dword: 0,
                    sparse,
                })
                .collect(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            global_sampler_regs: false,
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            store_provenance: Default::default(),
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

    #[test]
    fn sparse_user_data_restores_every_uncompacted_place() {
        let mut shader = pixel_reading(&[(0, 17), (1, 9), (2, 12)]);
        assert_eq!(shader.user_data_dwords(), 4);
        let slots_by_sparse: Vec<(u32, u8)> = {
            let mut v: Vec<_> = shader
                .user_data
                .iter()
                .map(|this_user_data| (this_user_data.sparse, this_user_data.slot))
                .collect();
            v.sort_unstable();
            v
        };
        shader.sparse_user_data();
        assert_eq!(
            shader
                .user_data
                .iter()
                .map(|this_user_data| (this_user_data.index, this_user_data.slot))
                .collect::<Vec<_>>(),
            slots_by_sparse
        );
        assert!(
            shader
                .user_data
                .iter()
                .all(|this_user_data| this_user_data.index == this_user_data.sparse)
        );
        assert_eq!(shader.user_data_dwords(), 20);
    }

    #[test]
    fn dense_user_data_is_on_unless_switched_off() {
        let read = |contents: &str| dense_user_data_in(Some(std::ffi::OsStr::new(contents)));
        assert!(dense_user_data_in(None));
        for enabled in ["1", "", "on", "true", "yes", " 1 "] {
            assert!(read(enabled), "{enabled:?}");
        }
        for off in ["0", "false", "OFF", "no", " 0 "] {
            assert!(!read(off), "{off:?}");
        }
    }

    #[test]
    fn sparse_user_data_keeps_an_uncompacted_layout_unchanged() {
        let mut shader = pixel_reading(&[(9, 9), (12, 12), (17, 17)]);
        let earlier = shader.clone();
        shader.sparse_user_data();
        assert_eq!(shader, earlier);
    }
}

#[cfg(test)]
mod w4_tests {
    #[test]
    fn w4_switches_require_nvidia_and_a_wave32_translation() {
        // Tested in a separate process so neither the adapter nor the
        // OnceLock environment can leak into another translation test.
        if std::env::var_os("VELO_W4_TEST_CHILD").is_some() {
            use super::*;
            set_host_max_wave(32);
            set_host_nvidia(true);
            assert!(!w4_cliff());
            set_host_blackwell(true);
            for (nvidia, wave, alive) in [(true, 32, true), (false, 32, false), (true, 64, false)] {
                set_host_max_wave(wave);
                set_host_nvidia(nvidia);
                assert_eq!(
                    [
                        w4_cliff(),
                        w4_byte_loop(),
                        w4_table_span(),
                        w4_early_counts()
                    ],
                    [alive; 4]
                );
            }
            return;
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        for variable in crate::SWITCHES
            .iter()
            .filter(|lookup_key| lookup_key.starts_with("VELO_W4_"))
        {
            command.env(variable, "1");
        }
        let status = command
            .env("VELO_W4_TEST_CHILD", "1")
            .env("VELO_W32_CBV_REMAT", "0")
            .env("VELO_E3_DEMAND_SINK", "1")
            .arg("w4_switches_require_nvidia_and_a_wave32_translation")
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[cfg(test)]
mod no_live_quads_tests {
    use super::{DEFAULT_NO_LIVE_QUADS, NoLiveQuads, parse_no_live_quads};

    const A: u64 = 0x43fc_2af1_f709_20f1;
    const B: u64 = 0xc10e_7d95_d826_6d2a;

    #[test]
    fn default_list_is_sorted_and_amd_only() {
        assert!(
            DEFAULT_NO_LIVE_QUADS.windows(2).all(|w| w[0] < w[1]),
            "DEFAULT_NO_LIVE_QUADS must stay sorted for binary_search"
        );
        for value in [None, Some(""), Some("default"), Some(" DEFAULT ")] {
            let parsed = parse_no_live_quads(value);
            assert_eq!(parsed, NoLiveQuads::ByHost, "{value:?}");
            for default_no_live_quad in DEFAULT_NO_LIVE_QUADS {
                assert!(
                    parsed.takes(true, default_no_live_quad),
                    "AMD must take default hash {default_no_live_quad:016x}"
                );
                assert!(
                    !parsed.takes(false, default_no_live_quad),
                    "NVIDIA must not take default hash {default_no_live_quad:016x}"
                );
            }
            assert!(!parsed.takes(true, 0x1111_2222_3333_4444));
            assert!(parsed.key(false).is_none());
            assert_eq!(
                parsed.key(true).as_deref(),
                Some("43fc2af1f70920f1,59b1ba494f18c894,c10e7d95d8266d2a")
            );
        }
    }

    #[test]
    fn off_all_named_and_invalid_parse_correctly() {
        for off in ["0", "off", "none", " OFF "] {
            let no_live_quads = parse_no_live_quads(Some(off));
            assert_eq!(no_live_quads, NoLiveQuads::None);
            assert!(!no_live_quads.takes(true, A) && !no_live_quads.takes(false, A));
            assert!(no_live_quads.key(true).is_none());
        }
        for everything in ["1", "on", "all", "ALL"] {
            let no_live_quads = parse_no_live_quads(Some(everything));
            assert_eq!(no_live_quads, NoLiveQuads::All);
            assert!(
                no_live_quads.takes(true, A) && no_live_quads.takes(false, 0xdead_beef_cafe_babe)
            );
            assert_eq!(no_live_quads.key(false).as_deref(), Some("all"));
        }
        let named = parse_no_live_quads(Some(
            " C10E7D95D8266D2A , 0x43fc2af1f70920f1, c10e7d95d8266d2a,",
        ));
        assert_eq!(named, NoLiveQuads::Named(vec![A, B]));
        for amd in [false, true] {
            assert!(named.takes(amd, A) && named.takes(amd, B));
            assert!(!named.takes(amd, A + 1));
        }
        for bad in ["yes", "c10e7d95", "c10e7d95d8266d2a,xyz", ","] {
            assert_eq!(
                parse_no_live_quads(Some(bad)),
                NoLiveQuads::ByHost,
                "{bad:?}"
            );
        }
    }
}

// These are profitability choices for the measured wave32 profile. The
// optimizer independently proves every fold from the current module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProbePlan {
    Gather(usize),
    Temporal,
}

pub(super) fn probe_plan() -> Option<ProbePlan> {
    if !host_nvidia()
        || !host_uses_wave32()
        || !cs_bank0().single_root()
        || !static_view_promo_enabled()
        || !wavec_opt_enabled()
    {
        return None;
    }
    match by_hash::current_hash() {
        // Splitting every pair costs an occupancy step on the second gather.
        0x2dc364df5d3278b8 => Some(ProbePlan::Gather(4)),
        0x940c2635dc1312f4 => Some(ProbePlan::Gather(2)),
        0x34fb51b8a0312e82 => Some(ProbePlan::Temporal),
        _ => None,
    }
}
