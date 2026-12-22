//! The decode pass of DLSS Ray Reconstruction's guides (`crate::gbuffer`):
//! the title's G-buffer holds its albedo as sRGB, its normal as 24-bit
//! octahedral bytes beside smoothness, and its specular albedo encoded; ray
//! reconstruction takes linear albedo (no sRGB formats), world normals in
//! `[-1, 1]` with roughness in their alpha (packed) and linear specular
//! albedo integrated with the environment BRDF. A compute shader of ours, recorded on the host list just before
//! the evaluation, writes the three into textures of ours (RGBA16F, the
//! G-buffer's size), which are handed over in place of the targets. Ported
//! Ray-reconstruction decode pass: the albedo
//! copy added.
//!
//! The math is here twice: in the shader, and in Rust (test only) to check
//! it against the title's encoding as its pixel shaders do it. Keep the two
//! alike.

use crate::host;
use crate::host::HostList;
use crate::hostmem;
use crate::hostmem::Pool;
use crate::residency;
use crate::residency::Priority;
use crate::rrhit;
use std::env;
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::thread::Builder;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

/// A side of the square of pixels a thread group decodes.
const GROUP: u32 = 8;
/// Descriptor heaps in turn: one per evaluation, none rewritten while a
/// frame in flight may still read it.
const HEAPS: usize = 16;
/// Views in a heap: the three targets, the hit distance snapshot and the depth, then the four outputs.
const VIEWS: u32 = 9;

/// The state the outputs are in between passes and when handed over.
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0,
);

const ROOT: &str = "RootConstants(num32BitConstants=20, b0), DescriptorTable(SRV(t0, numDescriptors=5), UAV(u0, numDescriptors=4))";

const SOURCE: &str = r#"
cbuffer Constants : register(b0)
{
    uint width;
    uint height;
    // bit 0: hit distance snapshot bound; bit 1: depth inverted (1 near); bit 2: depth bound;
    // bits 3..4: hit filter mode (0 = bilateral3, 1 = nearest, 2 = legacy)
    uint flags;
    float near_plane;
    float far_plane;
    uint hit_width;
    uint hit_height;
    uint padding;
    float3 camera_right;
    float projection_x;
    float3 camera_up;
    float projection_y;
    float3 camera_forward;
};
Texture2D<float4> albedo_in : register(t0);
Texture2D<float4> normals_in : register(t1);
Texture2D<float4> specular_in : register(t2);
RWTexture2D<float4> albedo_out : register(u0);
RWTexture2D<float4> normal_roughness_out : register(u1);
RWTexture2D<float4> specular_out : register(u2);
// The reflections' hit distance (`crate::rrhit`): active guide size (half at GI-High, full at GI-Ultra), signed metres in red.
Texture2D<float4> hit_in : register(t3);
Texture2D<float> depth_in : register(t4);
RWTexture2D<float> hit_distance_out : register(u3);

float linear_depth(float d)
{
    float rz = (flags & 2u) != 0u ? d : 1.0 - d;
    if (!(rz > 1e-6) || !isfinite(rz))
        return 0.0;
    return (near_plane * far_plane) / (near_plane + rz * (far_plane - near_plane));
}

// The title's 24-bit octahedral normal: green, blue, alpha bytes; 12 bits
// of u, then 12 of v, low byte first.
float3 oct24(float4 t)
{
    uint3 b = (uint3)round(saturate(t.yzw) * 255.0);
    uint u = b.x | ((b.y & 15u) << 8);
    uint v = (b.y >> 4) | (b.z << 4);
    float2 e = float2(u, v) * (2.0 / 4095.0) - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float f = saturate(-n.z);
    n.x += n.x >= 0.0 ? -f : f;
    n.y += n.y >= 0.0 ? -f : f;
    return normalize(n);
}

float valid_sample(float value, float fallback)
{
    return isfinite(value) && value >= 0.0 ? value : fallback;
}

// Environment BRDF fit used by RR guide conversion. The input is
// the material's F0; NGX needs the view-dependent specular albedo.
float3 environment_brdf(float3 f0, float alpha, float n_dot_v)
{
    float nov = saturate(abs(n_dot_v));
    float3 x = float3(1.0, nov, nov * nov * nov);
    float3 y = float3(1.0, alpha, alpha * alpha * alpha);
    float2x2 bias_num = float2x2(0.99044, -1.28514, 1.29678, -0.755907);
    float3x3 bias_den = float3x3(1.0, 2.92338, 59.4188, 20.3225, -27.0302, 222.592, 121.563, 626.13, 316.627);
    float2x2 scale_num = float2x2(0.0365463, 3.32707, 9.0632, -9.04756);
    float3x3 scale_den = float3x3(1.0, 3.59685, -1.36772, 9.04401, -16.3174, 9.22949, 5.56589, 19.7886, -20.2123);
    float bias = dot(mul(bias_num, x.xy), y.xy) / dot(mul(bias_den, x), y);
    float scale = dot(mul(scale_num, x.xy), y.xy) / dot(mul(scale_den, float3(1.0, nov * nov, x.z)), y);
    bias *= saturate(f0.g * 50.0);
    return f0 * max(0.0, scale) + max(0.0, bias);
}

[RootSignature(VELO_RR_ROOT)]
[numthreads(8, 8, 1)]
void velo_rr_decode(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= width || id.y >= height)
        return;
    float3 alb = albedo_in[id.xy].rgb;
    float4 t = normals_in[id.xy];
    float3 s = specular_in[id.xy].rgb;
    bool with_depth = (flags & 4u) != 0u;
    float sky_rz = with_depth ? ((flags & 2u) != 0u ? depth_in[id.xy] : 1.0 - depth_in[id.xy]) : 1.0;
    bool sky = with_depth ? sky_rz <= 0.0 : (!any(alb) && !any(t) && !any(s));
    if (sky)
    {
        // A clear texel has no surface. Use neutral diffuse albedo and no
        // specular or normal guide, also when these textures were used last frame.
        albedo_out[id.xy] = float4(0.5, 0.5, 0.5, 1.0);
        normal_roughness_out[id.xy] = 0.0;
        specular_out[id.xy] = float4(0.0, 0.0, 0.0, 1.0);
        hit_distance_out[id.xy] = (flags & 1u) != 0u ? 65504.0 : 0.0;
        return;
    }
    alb = float3(valid_sample(alb.x, 0.0), valid_sample(alb.y, 0.0), valid_sample(alb.z, 0.0));
    albedo_out[id.xy] = float4(alb, 1.0);
    if (!all(isfinite(t)) || any(t < 0.0))
        t = float4(0.0, 0.0, 8.0 / 255.0, 128.0 / 255.0); // Rough surface, normal near +Z.
    float3 normal = oct24(t);
    float rough = saturate(1.0 - t.x); // Red holds smoothness.
    normal_roughness_out[id.xy] = float4(normal, rough);
    s = saturate(float3(valid_sample(s.x, 0.0), valid_sample(s.y, 0.0), valid_sample(s.z, 0.0)));
    float3 squared = s * s;
    float3 f0 = squared * (2.0 - squared);
    float2 ndc = ((float2(id.xy) + 0.5) / float2(width, height) * 2.0 - 1.0) * float2(1.0, -1.0);
    float3 ray = normalize(ndc.x / projection_x * camera_right + ndc.y / projection_y * camera_up + camera_forward);
    specular_out[id.xy] = float4(environment_brdf(f0, rough * rough, dot(normal, -ray)), 1.0);

    // Specular hit distance (`DLSSD.SpecularHitDistance`, `VELO_RR_HIT_FILTER`):
    //   0 = bilateral3 (default): 3x3 center-weighted linear filter stopped on BOTH depth (<= max(4%, 0.08 m))
    //       and oct24 normal similarity (dot >= 0.90), rough < 0.85. Sky/far reflection misses
    //       (`abs(raw) >= 9999.0`) map to `max_hit` (`min(far_plane, 1000.0)` or `1000.0` when
    //       `far_plane <= 1.0` / infinite reverse-Z) rather than falling back to `0.0 m`.
    //   1 = nearest: single active-guide sample, rough < 0.85, mapping `abs(raw) >= 9999.0` to `max_hit`.
    //   2 = legacy: prior 5x5 depth-only harmonic mean with rough < 0.48 -> 64.0 m.
    uint filter_mode = (flags >> 3u) & 3u;
    float max_hit = (isfinite(far_plane) && far_plane > 1.0) ? min(far_plane, 1000.0) : 1000.0;
    float hit = (filter_mode == 2u) ? 64.0 : 0.0;
    if ((flags & 1u) != 0u && hit_width > 0u && hit_height > 0u)
    {
        int2 hit_max = int2(int(hit_width) - 1, int(hit_height) - 1);
        int2 full_max = int2(int(width) - 1, int(height) - 1);
        float2 uv = (float2(id.xy) + 0.5) / float2(width, height);
        int2 hc = clamp(int2(floor(uv * float2(hit_width, hit_height))), int2(0, 0), hit_max);
        bool has_depth = (flags & 4u) != 0u;
        float zc = has_depth ? linear_depth(depth_in[id.xy]) : 0.0;
        float eps = zc > 0.0 ? max(zc * 0.04, 0.08) : 1e9;
        if (filter_mode == 2u)
        {
            if (rough < 0.48)
            {
                float inv_sum = 0.0;
                float w_sum = 0.0;
                [unroll] for (int dy = -2; dy <= 2; ++dy)
                {
                    [unroll] for (int dx = -2; dx <= 2; ++dx)
                    {
                        int2 q = clamp(hc + int2(dx, dy), int2(0, 0), hit_max);
                        float raw = hit_in.Load(int3(q, 0)).x;
                        float d = abs(raw);
                        if (!isfinite(raw) || d <= 0.001)
                            continue;
                        float w = (dx == 0 && dy == 0) ? 3.0 : 1.0 / (1.0 + 0.5 * float(dx * dx + dy * dy));
                        if (has_depth && zc > 0.0 && (dx != 0 || dy != 0))
                        {
                            int2 dq = clamp(int2(((2u * uint2(q) + 1u) * uint2(width, height) - 1u) / (2u * uint2(hit_width, hit_height))), int2(0, 0), full_max);
                            float zq = linear_depth(depth_in.Load(int3(dq, 0)));
                            if (zq <= 0.0 || abs(zq - zc) > eps)
                                continue;
                        }
                        inv_sum += w / clamp(d, 0.12, 64.0);
                        w_sum += w;
                    }
                }
                if (inv_sum > 0.0)
                    hit = lerp(64.0, clamp(w_sum / inv_sum, 0.12, 64.0), saturate((0.48 - rough) / 0.12));
            }
        }
        else if (rough < 0.85)
        {
            if (filter_mode == 1u)
            {
                float raw = hit_in.Load(int3(hc, 0)).x;
                float d = abs(raw);
                if (isfinite(raw) && d > 0.001)
                    hit = (d >= 9999.0) ? max_hit : clamp(d, 0.05, max_hit);
            }
            else
            {
                float d_sum = 0.0;
                float w_sum = 0.0;
                bool center_miss = false;
                uint miss_count = 0u;
                [unroll] for (int dy = -1; dy <= 1; ++dy)
                {
                    [unroll] for (int dx = -1; dx <= 1; ++dx)
                    {
                        int2 q = hc + int2(dx, dy);
                        if (q.x < 0 || q.y < 0 || q.x > hit_max.x || q.y > hit_max.y)
                            continue;
                        float raw = hit_in.Load(int3(q, 0)).x;
                        float d = abs(raw);
                        if (!isfinite(raw) || d <= 0.001)
                            continue;
                        if (dx != 0 || dy != 0)
                        {
                            int2 dq = clamp(int2(((2u * uint2(q) + 1u) * uint2(width, height) - 1u) / (2u * uint2(hit_width, hit_height))), int2(0, 0), full_max);
                            if (has_depth && zc > 0.0)
                            {
                                float zq = linear_depth(depth_in.Load(int3(dq, 0)));
                                if (zq <= 0.0 || abs(zq - zc) > eps)
                                    continue;
                            }
                            float4 tq = normals_in.Load(int3(dq, 0));
                            if (!all(isfinite(tq)) || any(tq < 0.0))
                                continue;
                            if (!any(tq) && !any(albedo_in.Load(int3(dq, 0)).rgb) && !any(specular_in.Load(int3(dq, 0)).rgb))
                                continue;
                            if (dot(normal, oct24(tq)) < 0.90)
                                continue;
                        }
                        // Keep sky misses out of the valid-hit average so real reflection hits
                        // near a sky silhouette are never smeared toward max_hit; output max_hit
                        // when the center ray missed to sky or when all surface-matched taps missed.
                        if (d >= 9999.0)
                        {
                            if (dx == 0 && dy == 0)
                                center_miss = true;
                            miss_count += 1u;
                            continue;
                        }
                        float w = (dx == 0 && dy == 0) ? 4.0 : ((dx == 0 || dy == 0) ? 2.0 : 1.0);
                        d_sum += w * clamp(d, 0.05, max_hit);
                        w_sum += w;
                    }
                }
                if (center_miss)
                    hit = max_hit;
                else if (w_sum > 0.0)
                    hit = clamp(d_sum / w_sum, 0.05, max_hit);
                else if (miss_count > 0u)
                    hit = max_hit;
            }
        }
    }
    hit_distance_out[id.xy] = hit;
}
"#;

/// Hit-distance filter mode (`VELO_RR_HIT_FILTER=bilateral3|nearest|legacy`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitFilter {
    Bilateral3 = 0,
    Nearest = 1,
    Legacy = 2,
}

static HIT_FILTER_MODE: AtomicU8 = AtomicU8::new(HitFilter::Bilateral3 as u8);
static HIT_FILTER_INIT: Once = Once::new();

fn hit_filter_from_u8(raw_value: u8) -> HitFilter {
    match raw_value {
        1 => HitFilter::Nearest,
        2 => HitFilter::Legacy,
        _ => HitFilter::Bilateral3,
    }
}

fn ensure_hit_filter_init() {
    HIT_FILTER_INIT.call_once(|| {
        let mode = parse_hit_filter(env::var("VELO_RR_HIT_FILTER").ok().as_deref());
        tracing::info!(
            ?mode,
            "DLSS Ray Reconstruction: specular hit distance filter (VELO_RR_HIT_FILTER)"
        );
        HIT_FILTER_MODE.store(mode as u8, Ordering::Relaxed);
    });
}

pub(crate) fn parse_hit_filter(contents: Option<&str>) -> HitFilter {
    match contents
        .map(|this_text| this_text.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("nearest" | "point" | "vodka") => HitFilter::Nearest,
        Some("legacy" | "harmonic" | "harmonic5") => HitFilter::Legacy,
        _ => HitFilter::Bilateral3,
    }
}

/// Returns the live specular hit-distance filter mode (`VELO_RR_HIT_FILTER`, default `Bilateral3`).
pub fn hit_filter() -> HitFilter {
    ensure_hit_filter_init();
    hit_filter_from_u8(HIT_FILTER_MODE.load(Ordering::Relaxed))
}

/// Live-updates the specular hit-distance filter mode.
pub fn set_hit_filter(chosen_mode: HitFilter) {
    ensure_hit_filter_init();
    HIT_FILTER_MODE.store(chosen_mode as u8, Ordering::Relaxed);
}

/// Canonical string representation of [`HitFilter`].
pub fn hit_filter_name(chosen_mode: HitFilter) -> &'static str {
    match chosen_mode {
        HitFilter::Bilateral3 => "bilateral3",
        HitFilter::Nearest => "nearest",
        HitFilter::Legacy => "legacy",
    }
}

fn source() -> String {
    format!("#define VELO_RR_ROOT \"{ROOT}\"\n{SOURCE}")
}

/// The compiled pass.
struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// The pass once it is made; the first ask starts making it on a thread of
/// its own (until then the upscaling falls back to Super Resolution), and a
/// pass that fails to make stays absent (said once).
static MADE: OnceLock<Option<Pass>> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);

fn pass() -> Option<&'static Pass> {
    if let Some(created) = MADE.get() {
        return created.as_ref();
    }
    if !STARTED.swap(true, Ordering::AcqRel) {
        let spawned = Builder::new()
            .name("velo-rr-decode-compile".into())
            .spawn(|| {
                let _ = MADE.set(make());
            });
        if spawned.is_err() {
            let _ = MADE.set(None);
        }
    }
    None
}

/// Starts making the pass (the upscaler was set to ray reconstruction).
pub(crate) fn prepare() {
    let _ = pass();
}

/// Whether the pass is made.
pub(crate) fn ready() -> bool {
    pass().is_some()
}

/// Whether background compilation finished and permanently failed.
pub(crate) fn failed() -> bool {
    MADE.get().is_some_and(Option::is_none)
}

/// Retires cached RR decode output textures through the host GPU fence when
/// the last upscaler context is destroyed (reclaiming up to ~215 MiB at 4K).
pub(crate) fn clear() {
    if let Some(outputs) = OUTPUTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    {
        host::retire(outputs);
    }
}

fn make() -> Option<Pass> {
    let host = host::host()?;
    make_for_device(&host.device)
}

fn make_for_device(device: &ID3D12Device) -> Option<Pass> {
    let code = match host::compile(&source(), s!("velo_rr_decode"), s!("cs_5_1")) {
        Ok(code) => code,
        Err(e) => {
            tracing::warn!(error = %e, "DLSS Ray Reconstruction: the guide decode shader did not compile");
            return None;
        }
    };
    // SAFETY: the code's own bytes, the root signature inside it; plain creations.
    let created = unsafe {
        device
            .CreateRootSignature::<ID3D12RootSignature>(0, &code)
            .and_then(|root| {
                let descriptor = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                };
                let pipeline_state =
                    device.CreateComputePipelineState::<ID3D12PipelineState>(&descriptor)?;
                Ok(Pass {
                    root,
                    pso: pipeline_state,
                })
            })
    };
    match created {
        Ok(pass) => {
            tracing::info!("DLSS Ray Reconstruction: the guide decode pass is made");
            Some(pass)
        }
        Err(e) => {
            tracing::warn!(error = %e, "DLSS Ray Reconstruction: the guide decode pass was not made");
            None
        }
    }
}

/// Our outputs at a size: albedo, normals with roughness, specular albedo.
/// Every list that names them holds a share until it has run.
pub(crate) struct Outputs {
    pub albedo: ID3D12Resource,
    pub normal_roughness: ID3D12Resource,
    pub specular: ID3D12Resource,
    /// The reflections' hit distance in metres (R16F; `DLSSD.SpecularHitDistance`, `crate::rrhit`).
    pub hit_distance: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Outputs {}
// SAFETY: as above.
unsafe impl Sync for Outputs {}

/// Adapter VRAM threshold (MiB) at or below which we treat VRAM as tight (`<= 16 GiB`).
const TIGHT_VRAM_MIB: u64 = 17_408;
/// Adapter VRAM threshold (MiB) at or below which we keep a single decode output set (`<= 12 GiB`).
const LOW_VRAM_MIB: u64 = 13_312;
/// Render dimension threshold at or above which ring depth is capped for 4K/DLAA VRAM headroom.
const FOUR_K_DIM: u32 = 3840;
/// Cooldown (in `take` calls) before retrying lazy slot growth after a transient allocation failure.
const GROWTH_RETRY_COOLDOWN: u32 = 60;

/// VRAM- and resolution-gated output ring depth for RR guide decode:
/// - `<= 12 GiB`, or `4K` (`width.max(height) >= 3840`) on `<= 16 GiB`: `1` set (~216 MB at 4K; barriers order reuse).
/// - `<= 16 GiB` at `< 4K`, or `> 16 GiB` at `>= 4K`: `2` sets.
/// - `> 16 GiB` (or unknown VRAM `0`) at `< 4K`: `3` sets.
pub(crate) fn ring_depth_for(dedicated_mib: u64, size: [u32; 2]) -> usize {
    let is_4k = size[0].max(size[1]) >= FOUR_K_DIM;
    let low_vram = dedicated_mib > 0 && dedicated_mib <= LOW_VRAM_MIB;
    let tight_vram = dedicated_mib > 0 && dedicated_mib <= TIGHT_VRAM_MIB;
    if low_vram || (tight_vram && is_4k) {
        1
    } else if tight_vram || is_4k {
        2
    } else {
        3
    }
}

fn current_ring_depth(size: [u32; 2]) -> usize {
    let mib = host::host().map_or(0, |value| value.adapter_memory() >> 20);
    ring_depth_for(mib, size)
}

/// Error returned by [`record`], separating transient allocation/readiness failures
/// (which trigger a per-frame SR fallback without setting `RR_BROKEN`) from permanent
/// compile failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecordError {
    Transient(&'static str),
    Permanent(&'static str),
}

#[derive(Debug)]
struct OutputRing<T> {
    size: [u32; 2],
    cap: usize,
    next: usize,
    growth_cooldown: u32,
    slots: Vec<T>,
}

impl<T: Clone> OutputRing<T> {
    fn new(size: [u32; 2], limit: usize, first: T) -> Self {
        let limit = limit.max(1);
        let mut slots = Vec::with_capacity(limit);
        slots.push(first);
        Self {
            size,
            cap: limit,
            next: 0,
            growth_cooldown: 0,
            slots,
        }
    }

    fn take_existing(&mut self) -> T {
        let length = self.slots.len();
        let index = self.next % length;
        self.next = (index + 1) % length;
        self.slots[index].clone()
    }

    fn push_and_take(&mut self, slot: T) -> T {
        let previous_length = self.slots.len();
        self.slots.push(slot);
        self.growth_cooldown = 0;
        if previous_length > 0 {
            self.next %= previous_length;
        } else {
            self.next = 0;
        }
        self.slots[previous_length].clone()
    }
}

/// Lazily acquires one decode output slot (allocating at most 1 slot per call outside `ring_lock`,
/// up to `cap`). On lazy-growth allocation failure when at least one slot for `size` already exists,
/// reuses an existing slot and backs off growth retries instead of failing. Returns any replaced
/// rings and discarded race allocations so the caller retires/drops them strictly outside the mutex.
fn acquire_output_slot<T: Clone, E>(
    ring_lock: &Mutex<Option<OutputRing<T>>>,
    size: [u32; 2],
    limit: usize,
    cooldown_on_fail: u32,
    make: impl FnOnce() -> Result<T, E>,
) -> Result<(T, Vec<OutputRing<T>>, Option<T>), (E, Vec<OutputRing<T>>)> {
    let limit = limit.max(1);
    let mut retired = Vec::new();
    {
        let mut lock_guard = ring_lock.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(ring) = lock_guard.as_mut() {
            if ring.size == size && ring.cap == limit && !ring.slots.is_empty() {
                if ring.slots.len() >= ring.cap {
                    return Ok((ring.take_existing(), retired, None));
                }
                if ring.growth_cooldown > 0 {
                    ring.growth_cooldown -= 1;
                    return Ok((ring.take_existing(), retired, None));
                }
            } else if let Some(previous) = lock_guard.take() {
                retired.push(previous);
            }
        }
    }

    match make() {
        Ok(fresh_slot) => {
            let mut lock_guard = ring_lock.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(ring) = lock_guard.as_mut()
                && ring.size == size
                && ring.cap == limit
                && !ring.slots.is_empty()
            {
                if ring.slots.len() < ring.cap {
                    return Ok((ring.push_and_take(fresh_slot), retired, None));
                }
                return Ok((ring.take_existing(), retired, Some(fresh_slot)));
            }
            let output = fresh_slot.clone();
            if let Some(previous) = lock_guard.replace(OutputRing::new(size, limit, fresh_slot)) {
                retired.push(previous);
            }
            Ok((output, retired, None))
        }
        Err(error) => {
            let mut lock_guard = ring_lock
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner());
            if let Some(ring) = lock_guard.as_mut()
                && ring.size == size
                && !ring.slots.is_empty()
            {
                ring.growth_cooldown = cooldown_on_fail;
                return Ok((ring.take_existing(), retired, None));
            }
            Err((error, retired))
        }
    }
}

static OUTPUTS: Mutex<Option<OutputRing<Arc<Outputs>>>> = Mutex::new(None);
struct Heaps(Vec<ID3D12DescriptorHeap>);
// SAFETY: as above.
unsafe impl Send for Heaps {}
static HEAP_LIST: Mutex<Heaps> = Mutex::new(Heaps(Vec::new()));
static NEXT_HEAP: AtomicUsize = AtomicUsize::new(0);

fn output(device: &ID3D12Device, size: [u32; 2]) -> Result<ID3D12Resource, &'static str> {
    output_as(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT)
}

fn output_as(
    device: &ID3D12Device,
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> Result<ID3D12Resource, &'static str> {
    let descriptor = D3D12_RESOURCE_DESC {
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
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut created: Option<ID3D12Resource> = None;
    // SAFETY: plain creation into our own out value.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &descriptor,
            READ,
            None,
            &mut created,
        )
    }
    .map_err(|_| "no texture for the decoded guides")?;
    let created = created.ok_or("no texture for the decoded guides")?;
    hostmem::committed(Pool::Sharpen, &heap, &created);
    residency::set_resource(device, &created, Priority::Critical);
    Ok(created)
}

/// A G-buffer target's format as the pass views it: its bytes as they are,
/// or decoded from sRGB for `srgb` (the albedo bound sRGB).
fn view_format(format: DXGI_FORMAT, srgb: bool) -> DXGI_FORMAT {
    match format {
        // (A UNORM texture cannot be viewed sRGB, nor bound so.)
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB if srgb => {
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        }
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => {
            DXGI_FORMAT_R8G8B8A8_UNORM
        }
        another => another,
    }
}

/// Records the decode of `inputs` (host textures of the albedo, normals and
/// specular targets, in a state a compute shader reads) into `list` for a
/// `size` scene. Leaves the list's heaps, root signature and pipeline
/// changed: the caller restores the title's state. The outputs are in
/// [`READ`] and held by `list`.
pub(crate) fn record(
    host_list: &HostList,
    inputs: [&ID3D12Resource; 3],
    albedo_srgb: bool,
    size: [u32; 2],
    depth: Option<&ID3D12Resource>,
    planes: [f32; 2],
    depth_inverted: bool,
    camera: &[[[f32; 4]; 4]; 2],
) -> Result<(Arc<Outputs>, bool), RecordError> {
    let pass = pass().ok_or_else(|| {
        if failed() {
            RecordError::Permanent("the guide decode pass failed to compile")
        } else {
            RecordError::Transient("the guide decode pass is not made (yet)")
        }
    })?;
    let host = host::host().ok_or(RecordError::Transient("no host device"))?;
    let device = &host.device;
    let (outputs, retired_rings, discarded) = match acquire_output_slot(
        &OUTPUTS,
        size,
        current_ring_depth(size),
        GROWTH_RETRY_COOLDOWN,
        || {
            Ok(Arc::new(Outputs {
                albedo: output(device, size)?,
                normal_roughness: output(device, size)?,
                specular: output(device, size)?,
                hit_distance: output_as(device, size, DXGI_FORMAT_R16_FLOAT)?,
            }))
        },
    ) {
        Ok(actual) => actual,
        Err((reason, retired_rings)) => {
            for retired_ring in retired_rings {
                host::retire(retired_ring);
            }
            return Err(RecordError::Transient(reason));
        }
    };
    drop(discarded);
    for retired_ring in retired_rings {
        host::retire(retired_ring);
    }
    let heap = {
        let mut heaps = HEAP_LIST.lock().unwrap_or_else(|error| error.into_inner());
        while heaps.0.len() < HEAPS {
            // SAFETY: plain creation.
            let created = unsafe {
                device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
            };
            heaps.0.push(
                created.map_err(|_| {
                    RecordError::Transient("no descriptor heap for the guide decode")
                })?,
            );
        }
        heaps.0[NEXT_HEAP.fetch_add(1, Ordering::Relaxed) % HEAPS].clone()
    };
    // The reflections' hit distance (`crate::rrhit`), Direct-queue serialized single snapshot, and the depth it is filtered by.
    let hit = rrhit::take_for_decode()
        .filter(|for_decode| for_decode.size[0] > 0 && for_decode.size[1] > 0);
    let hit_size = hit.as_ref().map_or([0, 0], |this_hit| this_hit.size);
    let has_hit = hit.is_some();
    let depth_format = depth.and_then(|this_depth| {
        // SAFETY: a live texture's description.
        let descriptor = unsafe { this_depth.GetDesc() };
        if descriptor.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || descriptor.DepthOrArraySize != 1
            || descriptor.SampleDesc.Count != 1
            || (descriptor.Flags & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
                != D3D12_RESOURCE_FLAG_NONE
            || descriptor.Width < u64::from(size[0])
            || descriptor.Height < size[1]
        {
            return None;
        }
        depth_view_format(descriptor.Format)
    });
    let depth = depth.filter(|_| depth_format.is_some());
    let flag_bits = u32::from(has_hit)
        | (u32::from(depth_inverted) << 1)
        | (u32::from(depth.is_some()) << 2)
        | ((hit_filter() as u32) << 3);
    let mut data_words = [0; 20];
    data_words[..7].copy_from_slice(&[
        size[0],
        size[1],
        flag_bits,
        planes[0].to_bits(),
        planes[1].to_bits(),
        hit_size[0],
        hit_size[1],
    ]);
    data_words[8..].copy_from_slice(&camera_constants(camera));
    let outs = [
        &outputs.albedo,
        &outputs.normal_roughness,
        &outputs.specular,
        &outputs.hit_distance,
    ];
    let this_list = &host_list.list;
    // SAFETY: an open list; views of live textures in a heap no frame in
    // flight reads (taken in turn); the outputs go from READ to unordered
    // access and back around the dispatch.
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            as usize;
        let cpu = heap.GetCPUDescriptorHandleForHeapStart();
        let location = |number: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu.ptr + number * step,
        };
        for (index, input) in inputs.iter().enumerate() {
            let descriptor = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: view_format(input.GetDesc().Format, index == 0 && albedo_srgb),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            };
            device.CreateShaderResourceView(Some(*input), Some(&descriptor), location(index));
        }
        // t3 the hit distance snapshot, t4 the depth (null views when absent: they read zero).
        let srv = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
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
        let hit_format = hit
            .as_ref()
            .map_or(DXGI_FORMAT_R16G16B16A16_FLOAT, |this_hit| this_hit.format);
        device.CreateShaderResourceView(
            hit.as_ref().map(|this_hit| &this_hit.texture),
            Some(&srv(hit_format)),
            location(3),
        );
        device.CreateShaderResourceView(
            depth,
            Some(&srv(depth_format.unwrap_or(DXGI_FORMAT_R32_FLOAT))),
            location(4),
        );
        for (index, out) in outs.iter().enumerate() {
            let descriptor = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: if index == 3 {
                    DXGI_FORMAT_R16_FLOAT
                } else {
                    DXGI_FORMAT_R16G16B16A16_FLOAT
                },
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV {
                        MipSlice: 0,
                        PlaneSlice: 0,
                    },
                },
            };
            device.CreateUnorderedAccessView(
                Some(*out),
                None::<&ID3D12Resource>,
                Some(&descriptor),
                location(5 + index),
            );
        }
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        this_list.ResourceBarrier(&outs.map(|this_out| host::transition(this_out, READ, uav)));
        this_list.SetDescriptorHeaps(&[Some(heap.clone())]);
        this_list.SetComputeRootSignature(&pass.root);
        this_list.SetPipelineState(&pass.pso);
        this_list.SetComputeRoot32BitConstants(
            0,
            data_words.len() as u32,
            data_words.as_ptr().cast(),
            0,
        );
        this_list.SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
        this_list.Dispatch(size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1);
        this_list.ResourceBarrier(&outs.map(|this_out| host::transition(this_out, uav, READ)));
    }
    host_list.hold(Box::new(outputs.clone()));
    if let Some(hit) = hit {
        host_list.keep(&hit.texture);
    }
    Ok((outputs, has_hit))
}

/// The rotation of the row-vector world-to-view matrix is orthonormal.
/// Its columns are the camera's right, up and forward vectors in world space.
fn camera_constants([to_view, to_clip]: &[[[f32; 4]; 4]; 2]) -> [u32; 12] {
    [
        to_view[0][0],
        to_view[1][0],
        to_view[2][0],
        to_clip[0][0],
        to_view[0][1],
        to_view[1][1],
        to_view[2][1],
        to_clip[1][1],
        to_view[0][2],
        to_view[1][2],
        to_view[2][2],
        0.0,
    ]
    .map(f32::to_bits)
}

/// A depth texture's format as a compute shader reads its depth.
fn depth_view_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        }
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_FLOAT => {
            DXGI_FORMAT_R32_FLOAT
        }
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => {
            DXGI_FORMAT_R24_UNORM_X8_TYPELESS
        }
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_UNORM => {
            DXGI_FORMAT_R16_UNORM
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The decode shader (the hit distance fill included) compiles as the pass makes it.
    #[test]
    fn the_decode_shader_compiles() {
        if let Err(error) = crate::host::compile(&source(), s!("velo_rr_decode"), s!("cs_5_1")) {
            panic!("{error}");
        }
    }

    #[test]
    fn decode_camera_constants_use_world_axes_and_clip_scale() {
        let to_view = [
            [0.0, 0.0, 1.0, 0.0],
            [-1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [12.0, 34.0, 56.0, 1.0],
        ];
        let mut to_clip = [[0.0; 4]; 4];
        to_clip[0][0] = 1.25;
        to_clip[1][1] = 2.5;
        assert_eq!(
            camera_constants(&[to_view, to_clip]).map(f32::from_bits),
            [0.0, -1.0, 0.0, 1.25, 0.0, 0.0, 1.0, 2.5, 1.0, 0.0, 0.0, 0.0],
        );
    }

    /// The shader's normal decode, in Rust.
    fn oct24(t: [f32; 4]) -> [f32; 3] {
        let byte = |amount: f32| (amount.clamp(0.0, 1.0) * 255.0).round() as u32;
        let (b0, b1, b2) = (byte(t[1]), byte(t[2]), byte(t[3]));
        let u = b0 | ((b1 & 15) << 8);
        let v = (b1 >> 4) | (b2 << 4);
        let (mut x, mut y) = (
            u as f32 * (2.0 / 4095.0) - 1.0,
            v as f32 * (2.0 / 4095.0) - 1.0,
        );
        let z = 1.0 - x.abs() - y.abs();
        let clamp_result = (-z).clamp(0.0, 1.0);
        x += if x >= 0.0 {
            -clamp_result
        } else {
            clamp_result
        };
        y += if y >= 0.0 {
            -clamp_result
        } else {
            clamp_result
        };
        let sqrt_result = (x * x + y * y + z * z).sqrt();
        [x / sqrt_result, y / sqrt_result, z / sqrt_result]
    }

    /// Rust mirror of the shader's active-guide coordinate mapping (`hc`) and depth tap (`dq`).
    fn hit_sample_coord(pixel: [u32; 2], full: [u32; 2], hit: [u32; 2]) -> [u32; 2] {
        let hit_maximum = [hit[0].saturating_sub(1), hit[1].saturating_sub(1)];
        let mapping = |number: u32, this_number: u32, inner_number: u32, m: u32| {
            let uv = (number as f32 + 0.5) / (this_number as f32);
            ((uv * (inner_number as f32)).floor() as i32).clamp(0, m as i32) as u32
        };
        [
            mapping(pixel[0], full[0], hit[0], hit_maximum[0]),
            mapping(pixel[1], full[1], hit[1], hit_maximum[1]),
        ]
    }

    fn depth_tap_coord(q: [u32; 2], full: [u32; 2], hit: [u32; 2]) -> [u32; 2] {
        let full_maximum = [full[0].saturating_sub(1), full[1].saturating_sub(1)];
        let mapping = |qi: u32, number: u32, this_number: u32, inner_number: u32| {
            (((2u64 * u64::from(qi) + 1) * u64::from(number) - 1) / (2 * u64::from(this_number)))
                .min(u64::from(inner_number)) as u32
        };
        [
            mapping(q[0], full[0], hit[0], full_maximum[0]),
            mapping(q[1], full[1], hit[1], full_maximum[1]),
        ]
    }

    #[test]
    fn hit_guide_uv_mapping_covers_half_res_full_res_and_all_four_quadrants() {
        // Legacy half-res (GI-High): matches `id.xy >> 1` and `q * 2` identically across all 4 quadrants.
        let full = [1920, 1080];
        let half = [960, 540];
        for px in [0, 1, 479, 480, 959, 960, 1440, 1918, 1919] {
            for py in [0, 1, 269, 270, 539, 540, 810, 1078, 1079] {
                let hc = hit_sample_coord([px, py], full, half);
                assert_eq!(hc, [px >> 1, py >> 1], "half-res mismatch at ({px},{py})");
                assert_eq!(depth_tap_coord(hc, full, half), [hc[0] * 2, hc[1] * 2]);
            }
        }
        // Full-res (GI-Ultra): exact 1:1 mapping in all four quadrants (TL, TR, BL, BR).
        for &(full_resource, q_points) in &[
            (
                [1920, 1080],
                [
                    (100, 100),
                    (1800, 100),
                    (100, 980),
                    (1800, 980),
                    (1919, 1079),
                ],
            ),
            (
                [2688, 1560],
                [(10, 10), (2600, 10), (10, 1500), (2600, 1500), (2687, 1559)],
            ),
            (
                [3840, 2160],
                [(0, 0), (3839, 0), (0, 2159), (3839, 2159), (2500, 1500)],
            ),
        ] {
            for (px, py) in q_points {
                let hc = hit_sample_coord([px, py], full_resource, full_resource);
                assert_eq!(hc, [px, py], "full-res quadrant mismatch at ({px},{py})");
                assert_eq!(depth_tap_coord(hc, full_resource, full_resource), [px, py]);
            }
        }
        // P1-1 odd-resolution round-trip invariant: every guide texel q must map to a full-res
        // depth pixel dq whose forward hit_sample_coord(dq) maps right back to q (0 mismatches).
        for &(fw, fh, hw, hh) in &[
            (1920u32, 1080u32, 960u32, 540u32),
            (1919, 1079, 959, 539),
            (1919, 1079, 960, 540),
            (2689, 1561, 1344, 780),
            (2688, 1560, 2688, 1560),
            (3840, 2160, 3840, 2160),
        ] {
            for index in 0..hw {
                let dq = depth_tap_coord([index, 0], [fw, fh], [hw, hh]);
                assert_eq!(
                    hit_sample_coord(dq, [fw, fh], [hw, hh])[0],
                    index,
                    "roundtrip X failed for {fw}/{hw} at qx={index}"
                );
            }
            for index in 0..hh {
                let dq = depth_tap_coord([0, index], [fw, fh], [hw, hh]);
                assert_eq!(
                    hit_sample_coord(dq, [fw, fh], [hw, hh])[1],
                    index,
                    "roundtrip Y failed for {fh}/{hh} at qy={index}"
                );
            }
        }
    }

    /// The shader's specular decode of one channel.
    fn specular(amount: f32) -> f32 {
        let clamp_result = amount.clamp(0.0, 1.0);
        let a = 1.0 - clamp_result * clamp_result;
        1.0 - a * a
    }

    /// The title's encoding of a unit normal: octahedral, 12 bits an axis
    /// (`2047.5 * o + 2047.5`, truncated), as UNORM green, blue, alpha.
    fn title_oct24(n: [f32; 3]) -> [f32; 4] {
        let l1 = n[0].abs() + n[1].abs() + n[2].abs();
        let (x, y, z) = (n[0] / l1, n[1] / l1, n[2] / l1);
        let sign = |amount: f32| if amount >= 0.0 { 1.0 } else { -1.0 };
        let (ox, oy) = if z >= 0.0 {
            (x, y)
        } else {
            ((1.0 - y.abs()) * sign(x), (1.0 - x.abs()) * sign(y))
        };
        let bit_pattern = (2047.5 * ox + 2047.5) as u32 | ((2047.5 * oy + 2047.5) as u32) << 12;
        let byte = |shift: u32| ((bit_pattern >> shift) & 255) as f32 / 255.0;
        [0.0, byte(0), byte(8), byte(16)]
    }

    #[test]
    fn the_title_normals_come_back() {
        let n = 4000;
        let mut worst = 0.0f32;
        for index in 0..n {
            let z = 1.0 - 2.0 * (index as f32 + 0.5) / n as f32;
            let sqrt_result = (1.0 - z * z).sqrt();
            let phi = index as f32 * 2.399_963;
            let d = [sqrt_result * phi.cos(), sqrt_result * phi.sin(), z];
            let back = oct24(title_oct24(d));
            let dot = (d[0] * back[0] + d[1] * back[1] + d[2] * back[2]).clamp(-1.0, 1.0);
            worst = worst.max(dot.acos());
        }
        // 12 bits an axis, truncated: within a fifth of a degree.
        assert!(worst < 0.003, "worst {worst} rad");
        assert!(oct24(title_oct24([0.0, 0.0, 1.0]))[2] > 0.9999);
        assert!(oct24(title_oct24([0.0, 0.0, -1.0]))[2] < -0.9999);
        // A cleared target decodes to a unit normal (straight down).
        assert!(oct24([0.0; 4])[2] < -0.9999);
    }

    #[test]
    fn specular_albedo_comes_back() {
        for index in 0..=100 {
            let f0 = index as f32 / 100.0;
            let stored = (1.0 - (1.0 - f0).sqrt()).sqrt();
            assert!((specular(stored) - f0).abs() < 1e-5, "{f0}");
        }
    }

    #[test]
    fn the_shader_matches_and_views_decode_srgb_albedo_only() {
        let source_result = source();
        assert!(source_result.contains(&format!("#define VELO_RR_ROOT \"{ROOT}\"")));
        assert!(
            source_result.contains("2.0 / 4095.0")
                && source_result.contains("(b.y & 15u) << 8")
                && source_result.contains("(b.z << 4)")
        );
        assert!(source_result.contains(&format!("[numthreads({GROUP}, {GROUP}, 1)]")));
        assert_eq!(
            view_format(DXGI_FORMAT_R8G8B8A8_TYPELESS, true),
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        );
        assert_eq!(
            view_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, false),
            DXGI_FORMAT_R8G8B8A8_UNORM
        );
        assert_eq!(
            view_format(DXGI_FORMAT_R8G8B8A8_TYPELESS, false),
            DXGI_FORMAT_R8G8B8A8_UNORM
        );
        assert_eq!(
            view_format(DXGI_FORMAT_R8G8B8A8_UNORM, true),
            DXGI_FORMAT_R8G8B8A8_UNORM
        );
    }

    #[test]
    fn hit_filter_env_parser_defaults_to_bilateral3_and_supports_nearest_and_legacy() {
        assert_eq!(parse_hit_filter(None), HitFilter::Bilateral3);
        assert_eq!(parse_hit_filter(Some("")), HitFilter::Bilateral3);
        assert_eq!(parse_hit_filter(Some("bilateral3")), HitFilter::Bilateral3);
        assert_eq!(parse_hit_filter(Some("nearest")), HitFilter::Nearest);
        assert_eq!(parse_hit_filter(Some("LEGACY")), HitFilter::Legacy);
    }

    fn f16_to_f32(bit_pattern: u16) -> f32 {
        let sign = u32::from(bit_pattern >> 15) << 31;
        let exp = u32::from((bit_pattern >> 10) & 0x1f);
        let frac = u32::from(bit_pattern & 0x3ff);
        if exp == 0 {
            if frac == 0 {
                f32::from_bits(sign)
            } else {
                let mut this_frac = frac;
                let mut e = 127 - 14;
                while (this_frac & 0x400) == 0 {
                    this_frac <<= 1;
                    e -= 1;
                }
                this_frac &= 0x3ff;
                f32::from_bits(sign | (e << 23) | (this_frac << 13))
            }
        } else if exp == 31 {
            f32::from_bits(sign | (0xff << 23) | (frac << 13))
        } else {
            f32::from_bits(sign | ((exp + 112) << 23) | (frac << 13))
        }
    }

    fn f32_to_f16(amount: f32) -> u16 {
        let bit_pattern = amount.to_bits();
        let sign = ((bit_pattern >> 16) & 0x8000) as u16;
        let exp = ((bit_pattern >> 23) & 0xff) as i32;
        let frac = bit_pattern & 0x7fffff;
        if exp == 0xff {
            return sign | 0x7c00 | if frac != 0 { 1 } else { 0 };
        }
        let new_exp = exp - 112;
        if new_exp >= 31 {
            return sign | 0x7c00;
        }
        if new_exp <= 0 {
            return sign;
        }
        sign | ((new_exp as u16) << 10) | ((frac >> 13) as u16)
    }

    #[test]
    fn bilateral3_decode_shader_preserves_mid_roughness_excludes_misses_stops_on_normals_and_sends_sky_to_fp16_max()
     {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;

        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device).unwrap() };
        let device = device.unwrap();
        let pass = make_for_device(&device).expect("rrdecode PSO");

        let w = 4u32;
        let h = 1u32;
        // Pixel layout (4x1, 1:1 hit_width=4, hit_height=1, identical depth z=10 m):
        //   px 1: rough=0.50 (gloss=0.50), normal=+Z, hit=12.0 m;
        //         left neighbor px 0 is clear/miss (10000.0),
        //         right neighbor px 2 is 90-deg normal (+X) with hit=1.0 m -> BOTH excluded -> expects ~12.0 m!
        //   px 2: rough=0.50, normal=+X, hit=200.0 m;
        //         left neighbor px 1 is 90-deg normal (+Z, excluded),
        //         right neighbor px 3 is -10000.0 miss (excluded)          -> expects ~200.0 m (not 64.0 cap)!
        //   px 3: rough=0.50, normal=+Y (90 deg from px 2), hit=-10000.0   -> sky miss on surface -> expects max_hit (1000.0 m)!
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let allocation: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
                .unwrap();
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .unwrap();

            let make_texture = |format: DXGI_FORMAT,
                                flag_bits: D3D12_RESOURCE_FLAGS,
                                current_state: D3D12_RESOURCE_STATES|
             -> ID3D12Resource {
                let mut texture: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: u64::from(w),
                            Height: h,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: format,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Flags: flag_bits,
                            ..Default::default()
                        },
                        current_state,
                        None,
                        &mut texture,
                    )
                    .unwrap();
                texture.unwrap()
            };
            let make_buffer = |d3_d12_heap_type: D3D12_HEAP_TYPE,
                               raw_bytes: u64,
                               current_state: D3D12_RESOURCE_STATES|
             -> ID3D12Resource {
                let mut buffer: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: d3_d12_heap_type,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: raw_bytes,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: DXGI_FORMAT_UNKNOWN,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        current_state,
                        None,
                        &mut buffer,
                    )
                    .unwrap();
                buffer.unwrap()
            };

            let albedo = make_texture(
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let normals = make_texture(
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let specular = make_texture(
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let hit_in = make_texture(
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let depth_in = make_texture(
                DXGI_FORMAT_R32_FLOAT,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );

            let out_albedo = make_texture(
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let out_norm = make_texture(
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let out_spec = make_texture(
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let out_hit = make_texture(
                DXGI_FORMAT_R16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );

            let upload = make_buffer(
                D3D12_HEAP_TYPE_UPLOAD,
                2560,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let readback = make_buffer(
                D3D12_HEAP_TYPE_READBACK,
                512,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );

            let to_u8 = |amount: f32| (amount.clamp(0.0, 1.0) * 255.0).round() as u8;
            let pack_norm = |gloss: f32, n: [f32; 3]| -> [u8; 4] {
                let title_oct24_result = title_oct24(n);
                [
                    to_u8(gloss),
                    to_u8(title_oct24_result[1]),
                    to_u8(title_oct24_result[2]),
                    to_u8(title_oct24_result[3]),
                ]
            };
            let mut pointer = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut pointer)).unwrap();
            let buffer = std::slice::from_raw_parts_mut(pointer.cast::<u8>(), 2560);
            buffer.fill(0);
            // Offset 0: albedo (px 0 clear, px 1..3 non-zero)
            buffer[0..16].copy_from_slice(&[
                0, 0, 0, 0, 128, 128, 128, 255, 128, 128, 128, 255, 128, 128, 128, 255,
            ]);
            // Offset 512: normals + gloss (rough = 1 - gloss = 0.50 -> gloss ~ 0.50)
            let n1 = pack_norm(0.50, [0.0, 0.0, 1.0]);
            let n2 = pack_norm(0.50, [1.0, 0.0, 0.0]);
            let n3 = pack_norm(0.50, [0.0, 1.0, 0.0]);
            buffer[512..528].copy_from_slice(&[
                0, 0, 0, 0, n1[0], n1[1], n1[2], n1[3], n2[0], n2[1], n2[2], n2[3], n3[0], n3[1],
                n3[2], n3[3],
            ]);
            // Offset 1024: specular
            buffer[1024..1040].copy_from_slice(&[
                0, 0, 0, 0, 128, 128, 128, 255, 128, 128, 128, 255, 128, 128, 128, 255,
            ]);
            // Offset 1536: hit_in RGBA16F (4 pixels * 8 bytes = 32 bytes): [10000.0, 12.0, 200.0, -10000.0]
            for (index, &value) in [10000.0_f32, 12.0, 200.0, -10000.0].iter().enumerate() {
                let hbits = f32_to_f16(value).to_le_bytes();
                buffer[1536 + index * 8..1536 + index * 8 + 2].copy_from_slice(&hbits);
            }
            // Offset 2048: depth_in R32F (reversed-Z, near=0.1, far=1000.0 -> z=10m -> rz ~ 0.009901)
            let rz_10m = (0.1_f32 * 1000.0 / 10.0 - 0.1) / (1000.0 - 0.1);
            for (index, &z) in [0.0_f32, rz_10m, rz_10m, rz_10m].iter().enumerate() {
                buffer[2048 + index * 4..2048 + index * 4 + 4].copy_from_slice(&z.to_le_bytes());
            }
            upload.Unmap(0, None);

            let copy_in = |target: &ID3D12Resource, format: DXGI_FORMAT, displacement: u64| {
                let target_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(target),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                let source_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&upload),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: displacement,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: format,
                                Width: w,
                                Height: h,
                                Depth: 1,
                                RowPitch: 256,
                            },
                        },
                    },
                };
                list.CopyTextureRegion(&target_loc, 0, 0, 0, &source_loc, None);
            };
            copy_in(&albedo, DXGI_FORMAT_R8G8B8A8_UNORM, 0);
            copy_in(&normals, DXGI_FORMAT_R8G8B8A8_UNORM, 512);
            copy_in(&specular, DXGI_FORMAT_R8G8B8A8_UNORM, 1024);
            copy_in(&hit_in, DXGI_FORMAT_R16G16B16A16_FLOAT, 1536);
            copy_in(&depth_in, DXGI_FORMAT_R32_FLOAT, 2048);
            list.ResourceBarrier(&[
                crate::host::transition(&albedo, D3D12_RESOURCE_STATE_COPY_DEST, READ),
                crate::host::transition(&normals, D3D12_RESOURCE_STATE_COPY_DEST, READ),
                crate::host::transition(&specular, D3D12_RESOURCE_STATE_COPY_DEST, READ),
                crate::host::transition(&hit_in, D3D12_RESOURCE_STATE_COPY_DEST, READ),
                crate::host::transition(&depth_in, D3D12_RESOURCE_STATE_COPY_DEST, READ),
            ]);

            let step = device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let location = |number: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: cpu.ptr + number * step,
            };
            let srv = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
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
            device.CreateShaderResourceView(
                Some(&albedo),
                Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM)),
                location(0),
            );
            device.CreateShaderResourceView(
                Some(&normals),
                Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM)),
                location(1),
            );
            device.CreateShaderResourceView(
                Some(&specular),
                Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM)),
                location(2),
            );
            device.CreateShaderResourceView(
                Some(&hit_in),
                Some(&srv(DXGI_FORMAT_R16G16B16A16_FLOAT)),
                location(3),
            );
            device.CreateShaderResourceView(
                Some(&depth_in),
                Some(&srv(DXGI_FORMAT_R32_FLOAT)),
                location(4),
            );
            for (index, (texture, format)) in [
                (&out_albedo, DXGI_FORMAT_R16G16B16A16_FLOAT),
                (&out_norm, DXGI_FORMAT_R16G16B16A16_FLOAT),
                (&out_spec, DXGI_FORMAT_R16G16B16A16_FLOAT),
                (&out_hit, DXGI_FORMAT_R16_FLOAT),
            ]
            .into_iter()
            .enumerate()
            {
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_UAV {
                            MipSlice: 0,
                            PlaneSlice: 0,
                        },
                    },
                };
                device.CreateUnorderedAccessView(
                    Some(texture),
                    None::<&ID3D12Resource>,
                    Some(&uav),
                    location(5 + index),
                );
            }

            let id_cam = [
                [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                ],
                [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                ],
            ];
            let flag_bits =
                1u32 | (1u32 << 1) | (1u32 << 2) | ((HitFilter::Bilateral3 as u32) << 3);
            let mut data_words = [0u32; 20];
            data_words[..7].copy_from_slice(&[
                w,
                h,
                flag_bits,
                0.1_f32.to_bits(),
                1000.0_f32.to_bits(),
                w,
                h,
            ]);
            data_words[8..].copy_from_slice(&camera_constants(&id_cam));

            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(&pass.pso);
            list.SetComputeRoot32BitConstants(
                0,
                data_words.len() as u32,
                data_words.as_ptr().cast(),
                0,
            );
            list.SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
            list.Dispatch(1, 1, 1);

            list.ResourceBarrier(&[crate::host::transition(
                &out_hit,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let target_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R16_FLOAT,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let source_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&out_hit),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            list.CopyTextureRegion(&target_loc, 0, 0, 0, &source_loc, None);
            list.Close().unwrap();

            let command: ID3D12CommandList = windows::core::Interface::cast(&list).unwrap();
            queue.ExecuteCommandLists(&[Some(command)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }

            let mut rb_pointer = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut rb_pointer)).unwrap();
            let raw_value = std::slice::from_raw_parts(rb_pointer.cast::<u16>(), 4);
            let actual: [f32; 4] = std::array::from_fn(|i| f16_to_f32(raw_value[i]));
            readback.Unmap(0, None);

            assert_eq!(
                actual[0], 65504.0,
                "a sky texel by depth must write FP16 max, got {actual:?}"
            );
            assert!(
                (actual[1] - 12.0).abs() < 0.25,
                "rough=0.50 must preserve 12.0 m hit and block 90-deg neighbor & 10000 miss, got {actual:?}"
            );
            assert!(
                (actual[2] - 200.0).abs() < 2.0,
                "200.0 m hit must not cap at 64.0 m and must block 90-deg neighbor & -10000 miss, got {actual:?}"
            );
            assert!(
                (actual[3] - 1000.0).abs() < 1.0,
                "surface pixel with -10000.0 sky miss must output max_hit (1000.0 m), never 0.0, got {actual:?}"
            );
        }
    }

    #[test]
    fn sky_miss_hit_distance_maps_to_max_hit_and_a_depth_sky_texel_to_fp16_max_on_d3d12() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;

        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device).unwrap() };
        let device = device.unwrap();
        let pass = make_for_device(&device).expect("rrdecode PSO");

        // 5x1 layout (depth z=20 m on surface pixels, roughness=0.05 / smoothness=0.95):
        //   px 1: surface normal=+Z, rough=0.05, hit=+10000.0 (sky miss)        -> max_hit (1000.0 >= 500.0)
        //   px 2: surface normal=+X, rough=0.05, hit=-10000.0 (sky miss)        -> max_hit (1000.0 >= 500.0)
        //   px 3: surface normal=+Y, rough=0.05, hit=100.0 m (adj px4 miss)     -> 100.0 m (miss never smears real hit!)
        //   px 4: surface normal=+Y, rough=0.05, hit=-10000.0 (adj px3 hit)     -> max_hit 1000.0 m (center miss never 0.0!)
        // Verified under BOTH Bilateral3 (far=1000.0) and Nearest (far=0.0 infinite reverse-Z -> 1000.0).
        let w = 5u32;
        let h = 1u32;
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let allocation: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
                .unwrap();
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .unwrap();

            let make_texture = |format: DXGI_FORMAT,
                                flag_bits: D3D12_RESOURCE_FLAGS,
                                current_state: D3D12_RESOURCE_STATES|
             -> ID3D12Resource {
                let mut texture: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: u64::from(w),
                            Height: h,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: format,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Flags: flag_bits,
                            ..Default::default()
                        },
                        current_state,
                        None,
                        &mut texture,
                    )
                    .unwrap();
                texture.unwrap()
            };
            let make_buffer = |d3_d12_heap_type: D3D12_HEAP_TYPE,
                               raw_bytes: u64,
                               current_state: D3D12_RESOURCE_STATES|
             -> ID3D12Resource {
                let mut buffer: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: d3_d12_heap_type,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: raw_bytes,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: DXGI_FORMAT_UNKNOWN,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        current_state,
                        None,
                        &mut buffer,
                    )
                    .unwrap();
                buffer.unwrap()
            };

            let albedo = make_texture(
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let normals = make_texture(
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let specular = make_texture(
                DXGI_FORMAT_R8G8B8A8_UNORM,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let hit_in = make_texture(
                DXGI_FORMAT_R16_FLOAT,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let depth_in = make_texture(
                DXGI_FORMAT_R32_FLOAT,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );

            let out_albedo = make_texture(
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let out_norm = make_texture(
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let out_spec = make_texture(
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let out_hit = make_texture(
                DXGI_FORMAT_R16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );

            let upload = make_buffer(
                D3D12_HEAP_TYPE_UPLOAD,
                4096,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let readback = make_buffer(
                D3D12_HEAP_TYPE_READBACK,
                2048,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );

            let encode_norm = |smooth: f32, n: [f32; 3]| -> [u8; 4] {
                let title_oct24_result = title_oct24(n);
                [
                    (smooth.clamp(0.0, 1.0) * 255.0).round() as u8,
                    (title_oct24_result[1] * 255.0).round() as u8,
                    (title_oct24_result[2] * 255.0).round() as u8,
                    (title_oct24_result[3] * 255.0).round() as u8,
                ]
            };
            let n_z = encode_norm(0.95, [0.0, 0.0, 1.0]);
            let n_x = encode_norm(0.95, [1.0, 0.0, 0.0]);
            let n_y = encode_norm(0.95, [0.0, 1.0, 0.0]);

            // Reverse-Z depth for z=20 m with near=0.1, far=1000.0: rz = (0.1*(1000-20))/(20*(1000-0.1))
            let rz_20 = (0.1_f32 * (1000.0 - 20.0)) / (20.0 * (1000.0 - 0.1));
            let depths: [f32; 5] = [0.0, rz_20, rz_20, rz_20, rz_20];
            let hits: [u16; 5] = [
                f32_to_f16(10000.0),
                f32_to_f16(10000.0),
                f32_to_f16(-10000.0),
                f32_to_f16(100.0),
                f32_to_f16(-10000.0),
            ];

            let mut pointer = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut pointer)).unwrap();
            let buffer = std::slice::from_raw_parts_mut(pointer.cast::<u8>(), 4096);
            buffer.fill(0);
            // Offsets: albedo@0, normals@512, specular@1024, hit@1536, depth@2048
            let albedos: [[u8; 4]; 5] = [
                [0, 0, 0, 0],
                [30, 35, 45, 255],
                [30, 35, 45, 255],
                [30, 35, 45, 255],
                [30, 35, 45, 255],
            ];
            let norms: [[u8; 4]; 5] = [[0, 0, 0, 0], n_z, n_x, n_y, n_y];
            let specs: [[u8; 4]; 5] = [
                [0, 0, 0, 0],
                [180, 180, 180, 255],
                [180, 180, 180, 255],
                [180, 180, 180, 255],
                [180, 180, 180, 255],
            ];
            for index in 0..5 {
                buffer[index * 4..index * 4 + 4].copy_from_slice(&albedos[index]);
                buffer[512 + index * 4..512 + index * 4 + 4].copy_from_slice(&norms[index]);
                buffer[1024 + index * 4..1024 + index * 4 + 4].copy_from_slice(&specs[index]);
                buffer[1536 + index * 2..1536 + index * 2 + 2]
                    .copy_from_slice(&hits[index].to_le_bytes());
                buffer[2048 + index * 4..2048 + index * 4 + 4]
                    .copy_from_slice(&depths[index].to_le_bytes());
            }
            upload.Unmap(0, None);

            let copy_in = |target: &ID3D12Resource, format: DXGI_FORMAT, off: u64| {
                let target_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(target),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                let source_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&upload),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: off,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: format,
                                Width: w,
                                Height: h,
                                Depth: 1,
                                RowPitch: 256,
                            },
                        },
                    },
                };
                list.CopyTextureRegion(&target_loc, 0, 0, 0, &source_loc, None);
            };
            copy_in(&albedo, DXGI_FORMAT_R8G8B8A8_UNORM, 0);
            copy_in(&normals, DXGI_FORMAT_R8G8B8A8_UNORM, 512);
            copy_in(&specular, DXGI_FORMAT_R8G8B8A8_UNORM, 1024);
            copy_in(&hit_in, DXGI_FORMAT_R16_FLOAT, 1536);
            copy_in(&depth_in, DXGI_FORMAT_R32_FLOAT, 2048);

            let to_srv = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
            list.ResourceBarrier(&[
                crate::host::transition(&albedo, D3D12_RESOURCE_STATE_COPY_DEST, to_srv),
                crate::host::transition(&normals, D3D12_RESOURCE_STATE_COPY_DEST, to_srv),
                crate::host::transition(&specular, D3D12_RESOURCE_STATE_COPY_DEST, to_srv),
                crate::host::transition(&hit_in, D3D12_RESOURCE_STATE_COPY_DEST, to_srv),
                crate::host::transition(&depth_in, D3D12_RESOURCE_STATE_COPY_DEST, to_srv),
            ]);

            let step = device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let base = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let location = |number: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: base + number * step,
            };
            let srv = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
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
            device.CreateShaderResourceView(
                Some(&albedo),
                Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM)),
                location(0),
            );
            device.CreateShaderResourceView(
                Some(&normals),
                Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM)),
                location(1),
            );
            device.CreateShaderResourceView(
                Some(&specular),
                Some(&srv(DXGI_FORMAT_R8G8B8A8_UNORM)),
                location(2),
            );
            device.CreateShaderResourceView(
                Some(&hit_in),
                Some(&srv(DXGI_FORMAT_R16_FLOAT)),
                location(3),
            );
            device.CreateShaderResourceView(
                Some(&depth_in),
                Some(&srv(DXGI_FORMAT_R32_FLOAT)),
                location(4),
            );
            for (index, (texture, format)) in [
                (&out_albedo, DXGI_FORMAT_R16G16B16A16_FLOAT),
                (&out_norm, DXGI_FORMAT_R16G16B16A16_FLOAT),
                (&out_spec, DXGI_FORMAT_R16G16B16A16_FLOAT),
                (&out_hit, DXGI_FORMAT_R16_FLOAT),
            ]
            .into_iter()
            .enumerate()
            {
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_UAV {
                            MipSlice: 0,
                            PlaneSlice: 0,
                        },
                    },
                };
                device.CreateUnorderedAccessView(
                    Some(texture),
                    None::<&ID3D12Resource>,
                    Some(&uav),
                    location(5 + index),
                );
            }

            let id_cam = [
                [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                ],
                [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                ],
            ];
            let copy_hit_to = |displacement: u64| {
                let target_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: displacement,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R16_FLOAT,
                                Width: w,
                                Height: h,
                                Depth: 1,
                                RowPitch: 256,
                            },
                        },
                    },
                };
                let source_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&out_hit),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                list.CopyTextureRegion(&target_loc, 0, 0, 0, &source_loc, None);
            };

            // Pass 0: Bilateral3 with far_plane = 1000.0
            let flags_bilat =
                1u32 | (1u32 << 1) | (1u32 << 2) | ((HitFilter::Bilateral3 as u32) << 3);
            let mut data_words = [0u32; 20];
            data_words[..7].copy_from_slice(&[
                w,
                h,
                flags_bilat,
                0.1_f32.to_bits(),
                1000.0_f32.to_bits(),
                w,
                h,
            ]);
            data_words[8..].copy_from_slice(&camera_constants(&id_cam));

            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(&pass.pso);
            list.SetComputeRoot32BitConstants(
                0,
                data_words.len() as u32,
                data_words.as_ptr().cast(),
                0,
            );
            list.SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
            list.Dispatch(1, 1, 1);

            list.ResourceBarrier(&[crate::host::transition(
                &out_hit,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            copy_hit_to(0);

            // Pass 1: Nearest with far_plane = 0.0 (infinite reverse-Z -> fallback 1000.0 m)
            list.ResourceBarrier(&[crate::host::transition(
                &out_hit,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            let flags_near = 1u32 | (1u32 << 1) | (1u32 << 2) | ((HitFilter::Nearest as u32) << 3);
            data_words[2] = flags_near;
            data_words[4] = 0.0_f32.to_bits();
            list.SetComputeRoot32BitConstants(
                0,
                data_words.len() as u32,
                data_words.as_ptr().cast(),
                0,
            );
            list.Dispatch(1, 1, 1);

            list.ResourceBarrier(&[crate::host::transition(
                &out_hit,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            copy_hit_to(512);
            list.Close().unwrap();

            let command: ID3D12CommandList = windows::core::Interface::cast(&list).unwrap();
            queue.ExecuteCommandLists(&[Some(command)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }

            let mut rb_pointer = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut rb_pointer)).unwrap();
            let rb = std::slice::from_raw_parts(rb_pointer.cast::<u8>(), 1024);
            let read_row = |base: usize| -> [f32; 5] {
                std::array::from_fn(|i| {
                    let o = base + i * 2;
                    f16_to_f32(u16::from_le_bytes([rb[o], rb[o + 1]]))
                })
            };
            let bilat = read_row(0);
            let near = read_row(512);
            readback.Unmap(0, None);

            // Bilateral3 invariants
            assert_eq!(
                bilat[0], 65504.0,
                "a sky texel by depth must write FP16 max, got {bilat:?}"
            );
            assert!(
                bilat[1] >= 500.0 && (bilat[1] - 1000.0).abs() < 1.0,
                "surface +10000 miss -> max_hit, got {bilat:?}"
            );
            assert!(
                bilat[2] >= 500.0 && (bilat[2] - 1000.0).abs() < 1.0,
                "surface -10000 miss -> max_hit, got {bilat:?}"
            );
            assert!(
                (bilat[3] - 100.0).abs() < 1.0,
                "real 100m hit adjacent to sky miss must stay 100.0m (no miss smear), got {bilat:?}"
            );
            assert!(
                bilat[4] >= 500.0 && (bilat[4] - 1000.0).abs() < 1.0,
                "center sky miss adjacent to 100m hit must output max_hit (1000.0m), got {bilat:?}"
            );

            // Nearest + infinite reverse-Z (far_plane=0.0 -> 1000.0 m) invariants
            assert_eq!(
                near[0], 65504.0,
                "a nearest sky texel by depth must write FP16 max, got {near:?}"
            );
            assert!(
                near[1] >= 500.0 && (near[1] - 1000.0).abs() < 1.0,
                "nearest +10000 miss -> 1000.0, got {near:?}"
            );
            assert!(
                near[2] >= 500.0 && (near[2] - 1000.0).abs() < 1.0,
                "nearest -10000 miss -> 1000.0, got {near:?}"
            );
            assert!(
                (near[3] - 100.0).abs() < 1.0,
                "nearest valid 100m hit preserved, got {near:?}"
            );
            assert!(
                near[4] >= 500.0 && (near[4] - 1000.0).abs() < 1.0,
                "nearest -10000 miss -> 1000.0, got {near:?}"
            );
        }
    }

    #[test]
    fn ring_depth_gates_on_vram_and_4k_render_size() {
        // <= 12 GiB: always 1 slot (even below 4K).
        assert_eq!(ring_depth_for(8_192, [1920, 1080]), 1);
        assert_eq!(ring_depth_for(12_282, [2560, 1440]), 1);
        assert_eq!(ring_depth_for(13_312, [3840, 2160]), 1);
        // <= 16 GiB: 2 slots below 4K, 1 slot at 4K (DLAA).
        assert_eq!(ring_depth_for(16_303, [2560, 1440]), 2);
        assert_eq!(ring_depth_for(17_408, [2560, 1440]), 2);
        assert_eq!(ring_depth_for(16_303, [3840, 2160]), 1);
        assert_eq!(ring_depth_for(17_408, [3840, 2160]), 1);
        // > 16 GiB (and unknown VRAM 0): 3 slots below 4K, 2 slots at 4K.
        assert_eq!(ring_depth_for(24_576, [2560, 1440]), 3);
        assert_eq!(ring_depth_for(32_607, [2560, 1440]), 3);
        assert_eq!(ring_depth_for(32_607, [3840, 2160]), 2);
        assert_eq!(ring_depth_for(0, [2560, 1440]), 3);
        assert_eq!(ring_depth_for(0, [3840, 2160]), 2);
    }

    #[test]
    fn output_ring_grows_lazily_and_reuses_existing_slots_on_transient_oom() {
        let lock: Mutex<Option<OutputRing<usize>>> = Mutex::new(None);
        let mut allocs = 0usize;

        // First call allocates slot 0 only (not all 3 upfront).
        let (s0, retired, disc) = acquire_output_slot(
            &lock,
            [2560, 1440],
            3,
            2,
            || -> Result<usize, &'static str> {
                let identifier = allocs;
                allocs += 1;
                Ok(identifier)
            },
        )
        .unwrap();
        assert_eq!((s0, allocs, retired.len(), disc), (0, 1, 0, None));

        // Second call hits transient OOM: reuses slot 0 cleanly instead of failing!
        let (s_oom, _, _) = acquire_output_slot(
            &lock,
            [2560, 1440],
            3,
            2,
            || -> Result<usize, &'static str> { Err("oom") },
        )
        .unwrap();
        assert_eq!((s_oom, allocs), (0, 1));

        // Cooldown suppresses 2 retries (reusing slot 0 without calling allocator).
        for _ in 0..2 {
            let (s, _, _) = acquire_output_slot(
                &lock,
                [2560, 1440],
                3,
                2,
                || -> Result<usize, &'static str> {
                    panic!("allocator must not run during growth cooldown");
                },
            )
            .unwrap();
            assert_eq!(s, 0);
        }

        // After cooldown expires, lazy growth resumes up to cap=3, then rotates 0, 1, 2 without back-to-back reuse.
        let mut sequence = Vec::new();
        for _ in 0..8 {
            let (s, _, _) = acquire_output_slot(
                &lock,
                [2560, 1440],
                3,
                2,
                || -> Result<usize, &'static str> {
                    let identifier = allocs;
                    allocs += 1;
                    Ok(identifier)
                },
            )
            .unwrap();
            sequence.push(s);
        }
        assert_eq!(allocs, 3, "must allocate at most cap=3 slots lazily");
        assert_eq!(sequence, vec![1, 2, 0, 1, 2, 0, 1, 2]);

        // Resize to 4K (cap=1): retires old 1440p ring even if slot 0 fails transiently, returning Err.
        let error = acquire_output_slot(
            &lock,
            [3840, 2160],
            1,
            2,
            || -> Result<usize, &'static str> { Err("oom at 4k") },
        )
        .unwrap_err();
        assert_eq!(error.0, "oom at 4k");
        assert_eq!(
            error.1.len(),
            1,
            "mismatched old ring must be retired on resize OOM"
        );
        assert_eq!(error.1[0].size, [2560, 1440]);
    }
}
