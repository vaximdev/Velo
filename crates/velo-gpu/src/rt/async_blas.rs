//! Dynamic BLAS Async Compute overlap (`VELO_ASYNC_BLAS=1`, strictly default-OFF).
//!
//! Pairs with Wave 6B's `VELO_GUT_DYN_COMPACTION=1` (which strips `ALLOW_COMPACTION` from
//! dynamic `ALLOW_UPDATE` BLASes at `scarlett.exe+0xCC5539`, eliminating postbuild compacted-size
//! readbacks) to admit pure non-compacted dynamic BLAS build batches — including NVAPI op98
//! (`ALLOW_DATA_ACCESS_EX`) triangle BLAS builds via `crate::nvapi::build_blas_ex` — onto the
//! dedicated `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue (`crate::t4::Queue`) without requiring the
//! narrow P78 preparation-shader whitelist (`host.t4_p78()`).
//!
//! Fence synchronization and hazard proofs reuse the existing `crate::t4` + `crate::host`
//! submission scheduler (`host.rs::t4_submission` / `send_t4_groups`) with zero `host.rs` edits:
//! - DIRECT producer uploads/decodes/skins vertex+index buffers, emits pre-build barriers, and
//!   signals `fences[GRAPHICS]`.
//! - Async Compute queue waits on `fences[GRAPHICS]`, executes `packet.compute` (calling
//!   `nvapi::build_blas_ex` for NVAPI triangle BLASes or `BuildRaytracingAccelerationStructure`
//!   otherwise, with private pooled scratch + UAV barriers), and signals `t4_queue.fence`.
//! - DIRECT executes proven-independent `beside` lists concurrently, then waits on `t4_queue.fence`
//!   before the first TLAS build (`rt_write`), RT trace (`rt_read`), shared resource, unproven
//!   shader, conservative barrier, or queue signal.
//! - Any compaction, rehydrate, post-build readback, early refusal, NVAPI refusal, list
//!   restriction, SLFG conflict, or empty overlap window strictly fails closed to the DIRECT queue
//!   (`packet.direct` or inline).

use std::env;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE,
};

pub(crate) const ALLOW_UPDATE: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
pub(crate) const ALLOW_COMPACTION: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;

/// Parse a strictly default-OFF opt-in boolean (`1`/`on`/`true`/`yes` enable; all else disables).
pub(crate) fn parse_enabled(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|this_value| {
        this_value == "1"
            || this_value.eq_ignore_ascii_case("on")
            || this_value.eq_ignore_ascii_case("true")
            || this_value.eq_ignore_ascii_case("yes")
    })
}

/// Whether `VELO_ASYNC_BLAS=1` is enabled (strictly default-OFF).
#[inline]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&on) = ON.get() {
        return on;
    }
    enabled_init(&ON)
}

#[cold]
#[inline(never)]
fn enabled_init(cell: &OnceLock<bool>) -> bool {
    *cell.get_or_init(|| {
        let enabled = parse_enabled(env::var("VELO_ASYNC_BLAS").ok().as_deref());
        if enabled {
            tracing::info!(
                "host ray tracing: async compute dynamic BLAS overlap (VELO_ASYNC_BLAS=1) enabled"
            );
        }
        enabled
    })
}

/// Minimal per-job properties needed to decide Async Compute eligibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct JobSummary {
    pub(crate) top: bool,
    pub(crate) flags: u32,
    pub(crate) has_posts: bool,
    pub(crate) early_refused: bool,
    pub(crate) nvapi_triangles: bool,
}

impl JobSummary {
    /// True when this job is a dynamic (`ALLOW_UPDATE`) bottom-level acceleration structure.
    #[inline]
    pub(crate) fn is_dynamic_blas(self) -> bool {
        !self.top && (self.flags & ALLOW_UPDATE != 0)
    }
}

/// Explicit reason a batch failed closed to the DIRECT queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum FallbackReason {
    Disabled = 0,
    Empty = 1,
    Rehydrate = 2,
    Compaction = 3,
    Posts = 4,
    EarlyRefused = 5,
    NvapiRefused = 6,
    NotDynamicBlas = 7,
    ListIneligible = 8,
    PostBuildPresent = 9,
    PacketRecordFailed = 10,
}

const FALLBACK_COUNT: usize = 11;

/// Result of batch-level Async Compute gating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GateVerdict {
    /// Batch is eligible for T4 Async Compute packet recording.
    /// `require_p78 == false` when admitted by `VELO_ASYNC_BLAS=1` for a pure dynamic BLAS batch.
    Allow { require_p78: bool },
    /// Strictly fail closed to the DIRECT queue.
    Fallback(FallbackReason),
}

/// Pure gating function combining `VELO_T4_P78_BUILDS` (`p78_on`) and `VELO_ASYNC_BLAS`
/// (`async_blas_on`). Pure non-compacted dynamic BLAS batches — including NVAPI op98 triangle
/// BLAS builds, which `t4::Recording::record` executes via `nvapi::build_blas_ex` on both
/// `COMPUTE` and `DIRECT` lists — are admitted without the P78 shader whitelist. Every hazard
/// (rehydrate, compaction, post-build asks, early refusal, or non-dynamic-BLAS batches when P78
/// is off) fails closed to DIRECT with granular per-reason attribution.
pub(crate) fn evaluate_batch(
    p78_on: bool,
    async_blas_on: bool,
    rehydrate: bool,
    tasks: &[JobSummary],
) -> GateVerdict {
    if !p78_on && !async_blas_on {
        return GateVerdict::Fallback(FallbackReason::Disabled);
    }
    if tasks.is_empty() {
        return GateVerdict::Fallback(FallbackReason::Empty);
    }
    if rehydrate {
        return GateVerdict::Fallback(FallbackReason::Rehydrate);
    }
    if tasks.iter().any(|task| task.flags & ALLOW_COMPACTION != 0) {
        return GateVerdict::Fallback(FallbackReason::Compaction);
    }
    if tasks.iter().any(|task| task.has_posts) {
        return GateVerdict::Fallback(FallbackReason::Posts);
    }
    if tasks.iter().any(|task| task.early_refused) {
        return GateVerdict::Fallback(FallbackReason::EarlyRefused);
    }
    let all_dynamic_blas = tasks.iter().all(|task| task.is_dynamic_blas());
    if async_blas_on && all_dynamic_blas {
        return GateVerdict::Allow { require_p78: false };
    }
    if p78_on {
        if tasks.iter().any(|task| task.nvapi_triangles) {
            return GateVerdict::Fallback(FallbackReason::NvapiRefused);
        }
        return GateVerdict::Allow { require_p78: true };
    }
    GateVerdict::Fallback(FallbackReason::NotDynamicBlas)
}

// ---- Atomic counters ----

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counters {
    pub(crate) eligible_batches: u64,
    pub(crate) packets_recorded: u64,
    pub(crate) builds_offloaded: u64,
    pub(crate) nvapi_builds_offloaded: u64,
    pub(crate) reject_rehydrate: u64,
    pub(crate) reject_compaction: u64,
    pub(crate) reject_posts: u64,
    pub(crate) reject_early_refused: u64,
    pub(crate) reject_nvapi: u64,
    pub(crate) reject_not_dynamic_blas: u64,
    pub(crate) reject_list: u64,
    pub(crate) reject_post_build: u64,
    pub(crate) reject_packet: u64,
}

static ELIGIBLE_BATCHES: AtomicU64 = AtomicU64::new(0);
static PACKETS_RECORDED: AtomicU64 = AtomicU64::new(0);
static BUILDS_OFFLOADED: AtomicU64 = AtomicU64::new(0);
static NVAPI_BUILDS_OFFLOADED: AtomicU64 = AtomicU64::new(0);
static FALLBACKS: [AtomicU64; FALLBACK_COUNT] = [const { AtomicU64::new(0) }; FALLBACK_COUNT];
static SHUTDOWN_LOGGED: AtomicBool = AtomicBool::new(false);

pub(crate) fn note_eligible() {
    ELIGIBLE_BATCHES.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn note_packet_recorded(builds: u64, nvapi_builds: u64) {
    PACKETS_RECORDED.fetch_add(1, Ordering::Relaxed);
    BUILDS_OFFLOADED.fetch_add(builds, Ordering::Relaxed);
    if nvapi_builds > 0 {
        NVAPI_BUILDS_OFFLOADED.fetch_add(nvapi_builds, Ordering::Relaxed);
    }
}

pub(crate) fn note_fallback(reason: FallbackReason) {
    FALLBACKS[reason as usize].fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn snapshot_counters() -> Counters {
    Counters {
        eligible_batches: ELIGIBLE_BATCHES.load(Ordering::Relaxed),
        packets_recorded: PACKETS_RECORDED.load(Ordering::Relaxed),
        builds_offloaded: BUILDS_OFFLOADED.load(Ordering::Relaxed),
        nvapi_builds_offloaded: NVAPI_BUILDS_OFFLOADED.load(Ordering::Relaxed),
        reject_rehydrate: FALLBACKS[FallbackReason::Rehydrate as usize].load(Ordering::Relaxed),
        reject_compaction: FALLBACKS[FallbackReason::Compaction as usize].load(Ordering::Relaxed),
        reject_posts: FALLBACKS[FallbackReason::Posts as usize].load(Ordering::Relaxed),
        reject_early_refused: FALLBACKS[FallbackReason::EarlyRefused as usize]
            .load(Ordering::Relaxed),
        reject_nvapi: FALLBACKS[FallbackReason::NvapiRefused as usize].load(Ordering::Relaxed),
        reject_not_dynamic_blas: FALLBACKS[FallbackReason::NotDynamicBlas as usize]
            .load(Ordering::Relaxed),
        reject_list: FALLBACKS[FallbackReason::ListIneligible as usize].load(Ordering::Relaxed),
        reject_post_build: FALLBACKS[FallbackReason::PostBuildPresent as usize]
            .load(Ordering::Relaxed),
        reject_packet: FALLBACKS[FallbackReason::PacketRecordFailed as usize]
            .load(Ordering::Relaxed),
    }
}

/// Logs async dynamic BLAS counters once at shutdown (only when `VELO_ASYNC_BLAS=1` or any counter > 0).
pub(crate) fn log_shutdown() {
    let c = snapshot_counters();
    let any = c.eligible_batches
        | c.packets_recorded
        | c.builds_offloaded
        | c.nvapi_builds_offloaded
        | c.reject_rehydrate
        | c.reject_compaction
        | c.reject_posts
        | c.reject_early_refused
        | c.reject_nvapi
        | c.reject_not_dynamic_blas
        | c.reject_list
        | c.reject_post_build
        | c.reject_packet;
    if (!enabled() && any == 0) || SHUTDOWN_LOGGED.swap(true, Ordering::AcqRel) {
        return;
    }
    tracing::info!(
        async_blas_eligible_batches = c.eligible_batches,
        async_blas_packets_recorded = c.packets_recorded,
        async_blas_builds_offloaded = c.builds_offloaded,
        async_blas_nvapi_builds_offloaded = c.nvapi_builds_offloaded,
        async_blas_reject_rehydrate = c.reject_rehydrate,
        async_blas_reject_compaction = c.reject_compaction,
        async_blas_reject_posts = c.reject_posts,
        async_blas_reject_early_refused = c.reject_early_refused,
        async_blas_reject_nvapi = c.reject_nvapi,
        async_blas_reject_not_dynamic_blas = c.reject_not_dynamic_blas,
        async_blas_reject_list = c.reject_list,
        async_blas_reject_post_build = c.reject_post_build,
        async_blas_reject_packet = c.reject_packet,
        "host ray tracing: async dynamic BLAS (VELO_ASYNC_BLAS) shutdown counters"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32;

    fn dyn_blas(flag_bits: u32) -> JobSummary {
        JobSummary {
            top: false,
            flags: ALLOW_UPDATE | flag_bits,
            has_posts: false,
            early_refused: false,
            nvapi_triangles: false,
        }
    }

    fn dyn_blas_nvapi(flag_bits: u32) -> JobSummary {
        JobSummary {
            nvapi_triangles: true,
            ..dyn_blas(flag_bits)
        }
    }

    fn static_blas() -> JobSummary {
        JobSummary {
            top: false,
            flags: 0x4, // PREFER_FAST_TRACE, no ALLOW_UPDATE
            has_posts: false,
            early_refused: false,
            nvapi_triangles: false,
        }
    }

    fn tlas() -> JobSummary {
        JobSummary {
            top: true,
            flags: 0x8,
            has_posts: false,
            early_refused: false,
            nvapi_triangles: false,
        }
    }

    #[test]
    fn default_off_and_env_parsing() {
        assert!(!parse_enabled(None));
        assert!(!parse_enabled(Some("")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("off")));
        assert!(!parse_enabled(Some("false")));
        assert!(!parse_enabled(Some("no")));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some(" 1 ")));
        assert!(parse_enabled(Some("on")));
        assert!(parse_enabled(Some("true")));
        assert!(parse_enabled(Some("YES")));

        // With both flags OFF, even a clean dynamic BLAS batch returns Disabled.
        assert_eq!(
            evaluate_batch(false, false, false, &[dyn_blas(0)]),
            GateVerdict::Fallback(FallbackReason::Disabled)
        );
        assert_eq!(
            evaluate_batch(false, false, false, &[dyn_blas_nvapi(0)]),
            GateVerdict::Fallback(FallbackReason::Disabled)
        );
    }

    #[test]
    fn pure_non_compacted_dynamic_blas_including_nvapi_is_admitted_without_p78() {
        let plain = [dyn_blas(0x8), dyn_blas(0x20 | 0x8)];
        let nvapi = [dyn_blas_nvapi(0x8), dyn_blas_nvapi(0x20 | 0x8)];
        assert_eq!(
            evaluate_batch(false, true, false, &plain),
            GateVerdict::Allow { require_p78: false }
        );
        // v2 fix: NVAPI op98 triangle dynamic BLASes (100% of 5090 dynamic BLAS batches)
        // are now admitted cleanly without requiring the P78 whitelist.
        assert_eq!(
            evaluate_batch(false, true, false, &nvapi),
            GateVerdict::Allow { require_p78: false }
        );
        assert_eq!(
            evaluate_batch(true, true, false, &nvapi),
            GateVerdict::Allow { require_p78: false }
        );
        // When ONLY P78 is on (VELO_ASYNC_BLAS=0), existing P78 behavior is preserved:
        // plain requires P78 whitelist, NVAPI fails closed to NvapiRefused.
        assert_eq!(
            evaluate_batch(true, false, false, &plain),
            GateVerdict::Allow { require_p78: true }
        );
        assert_eq!(
            evaluate_batch(true, false, false, &nvapi),
            GateVerdict::Fallback(FallbackReason::NvapiRefused)
        );
    }

    #[test]
    fn compaction_rehydrate_and_hazard_negative_controls_fail_closed() {
        // 1. Any job carrying ALLOW_COMPACTION fails closed to Compaction.
        assert_eq!(
            evaluate_batch(
                false,
                true,
                false,
                &[dyn_blas_nvapi(0), dyn_blas_nvapi(ALLOW_COMPACTION)]
            ),
            GateVerdict::Fallback(FallbackReason::Compaction)
        );
        // 2. Rehydrate always fails closed.
        assert_eq!(
            evaluate_batch(false, true, true, &[dyn_blas_nvapi(0)]),
            GateVerdict::Fallback(FallbackReason::Rehydrate)
        );
        // 3. Post-build readback asks fail closed with granular Posts attribution.
        let mut with_post = dyn_blas_nvapi(0);
        with_post.has_posts = true;
        assert_eq!(
            evaluate_batch(false, true, false, &[with_post]),
            GateVerdict::Fallback(FallbackReason::Posts)
        );
        // 4. Early-refused jobs fail closed with granular EarlyRefused attribution.
        let mut early = dyn_blas_nvapi(0);
        early.early_refused = true;
        assert_eq!(
            evaluate_batch(false, true, false, &[early]),
            GateVerdict::Fallback(FallbackReason::EarlyRefused)
        );
        // 5. Mixed static BLAS or TLAS fails closed when only VELO_ASYNC_BLAS=1 is set.
        assert_eq!(
            evaluate_batch(false, true, false, &[dyn_blas_nvapi(0), static_blas()]),
            GateVerdict::Fallback(FallbackReason::NotDynamicBlas)
        );
        assert_eq!(
            evaluate_batch(false, true, false, &[dyn_blas_nvapi(0), tlas()]),
            GateVerdict::Fallback(FallbackReason::NotDynamicBlas)
        );
        // 6. Empty batch fails closed.
        assert_eq!(
            evaluate_batch(false, true, false, &[]),
            GateVerdict::Fallback(FallbackReason::Empty)
        );
        // 7. When P78 is ALSO enabled, a clean TLAS batch still routes through P78 whitelist.
        assert_eq!(
            evaluate_batch(true, true, false, &[tlas()]),
            GateVerdict::Allow { require_p78: true }
        );
    }

    #[test]
    fn counters_record_admissions_and_fallbacks() {
        let earlier = snapshot_counters();
        note_eligible();
        note_packet_recorded(3, 2);
        note_fallback(FallbackReason::Compaction);
        note_fallback(FallbackReason::Rehydrate);
        note_fallback(FallbackReason::Posts);
        note_fallback(FallbackReason::EarlyRefused);
        note_fallback(FallbackReason::NvapiRefused);
        note_fallback(FallbackReason::NotDynamicBlas);
        note_fallback(FallbackReason::ListIneligible);
        note_fallback(FallbackReason::PostBuildPresent);
        note_fallback(FallbackReason::PacketRecordFailed);
        let later = snapshot_counters();
        assert_eq!(later.eligible_batches - earlier.eligible_batches, 1);
        assert_eq!(later.packets_recorded - earlier.packets_recorded, 1);
        assert_eq!(later.builds_offloaded - earlier.builds_offloaded, 3);
        assert_eq!(
            later.nvapi_builds_offloaded - earlier.nvapi_builds_offloaded,
            2
        );
        assert_eq!(later.reject_compaction - earlier.reject_compaction, 1);
        assert_eq!(later.reject_rehydrate - earlier.reject_rehydrate, 1);
        assert_eq!(later.reject_posts - earlier.reject_posts, 1);
        assert_eq!(later.reject_early_refused - earlier.reject_early_refused, 1);
        assert_eq!(later.reject_nvapi - earlier.reject_nvapi, 1);
        assert_eq!(
            later.reject_not_dynamic_blas - earlier.reject_not_dynamic_blas,
            1
        );
        assert_eq!(later.reject_list - earlier.reject_list, 1);
        assert_eq!(later.reject_post_build - earlier.reject_post_build, 1);
        assert_eq!(later.reject_packet - earlier.reject_packet, 1);
    }

    /// Real D3D12 hardware smoke test: runs a non-compacted dynamic (`ALLOW_UPDATE`) BLAS
    /// on the dedicated `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue under `VELO_ASYNC_BLAS=1`
    /// (with `VELO_T4_P78_BUILDS` unset) alongside an independent DIRECT list, proving
    /// Direct -> Async -> Direct fence synchronization on hardware.
    #[test]
    fn hw_async_blas_executes_dynamic_blas_on_compute_queue() {
        use crate::hostmem::Pool;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R32G32B32_FLOAT, DXGI_SAMPLE_DESC,
        };
        use windows::core::Interface;

        const CHILD: &str = "VELO_TEST_ASYNC_BLAS_DXR_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(
                std::env::current_exe().expect("test executable"),
            )
            .args([
                "--exact",
                "rt::async_blas::tests::hw_async_blas_executes_dynamic_blas_on_compute_queue",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("VELO_ASYNC_BLAS", "1")
            .env_remove("VELO_T4_P78_BUILDS")
            .status()
            .expect("async BLAS DXR test child");
            assert!(status.success());
            return;
        }
        assert!(enabled(), "VELO_ASYNC_BLAS=1 must activate async_blas");
        assert!(
            crate::t4::enabled(),
            "VELO_ASYNC_BLAS=1 must activate shared T4 queue transport"
        );
        assert!(
            !crate::t4::p78_enabled(),
            "VELO_T4_P78_BUILDS must remain off"
        );

        let require = std::env::var("VELO_TEST_REQUIRE_DXR").as_deref() == Ok("1");
        let Some(host) = crate::host::host() else {
            assert!(!require, "no D3D12 adapter");
            eprintln!("skip: no D3D12 adapter available");
            return;
        };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        let rt = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS5,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        };
        if rt.is_err() || options.RaytracingTier == D3D12_RAYTRACING_TIER_NOT_SUPPORTED {
            assert!(!require, "no DXR device");
            eprintln!("skip: no DXR device available");
            return;
        }
        let device: ID3D12Device5 = host.device.cast().expect("DXR device");
        let (vertices, payload) = host.upload_buffer(Pool::Bind, 36).expect("triangle");
        let xyz = [0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        unsafe { std::ptr::copy_nonoverlapping(xyz.as_ptr().cast::<u8>(), payload, 36) };
        let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    VertexCount: 3,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: unsafe { vertices.GetGPUVirtualAddress() },
                        StrideInBytes: 12,
                    },
                    ..Default::default()
                },
            },
        };
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE
                | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: &geometry,
            },
        };
        let mut sizes = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut sizes) };
        assert!(sizes.ResultDataMaxSizeInBytes > 0);

        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let resource_descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: sizes.ResultDataMaxSizeInBytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut blas_resource: Option<ID3D12Resource> = None;
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &resource_descriptor,
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                None,
                &mut blas_resource,
            )
        }
        .expect("create dynamic BLAS buffer");
        let blas_resource = blas_resource.expect("dynamic BLAS buffer");
        let blas_descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: unsafe { blas_resource.GetGPUVirtualAddress() },
            Inputs: inputs,
            ..Default::default()
        };

        let packet = crate::t4::Packet::record(
            host,
            &[crate::t4::Build {
                desc: &blas_descriptor,
                scratch_bytes: sizes.ScratchDataSizeInBytes,
                result_bytes: sizes.ResultDataMaxSizeInBytes,
                snapshot: None,
                nvapi_triangles: false,
            }],
        )
        .expect("record dynamic BLAS async compute packet");
        unsafe {
            assert_eq!(packet.compute.GetType(), D3D12_COMMAND_LIST_TYPE_COMPUTE);
            assert_eq!(packet.direct.GetType(), D3D12_COMMAND_LIST_TYPE_DIRECT);
        }

        let prep = host.new_list().expect("DIRECT producer");
        prep.mark_work();
        prep.note_rt_write();
        prep.set_t4_packet(packet);
        prep.close();

        let peer = host.new_list().expect("independent DIRECT peer");
        let (source, pointer) = host.upload_buffer(Pool::Bind, 8).expect("copy src");
        let (target, mapped) = host.shared_buffer(Pool::Bind, 8).expect("copy dst");
        peer.mark_work();
        unsafe {
            pointer.cast::<u64>().write_volatile(0xA51C_B1A5);
            peer.list.CopyBufferRegion(&target, 0, &source, 0, 8);
        }
        peer.close();

        let windows_before = crate::t4::windows_count();
        host.wait_for_t4_test(&[&prep, &peer]);
        assert_eq!(unsafe { mapped.cast::<u64>().read_volatile() }, 0xA51C_B1A5);
        assert_eq!(
            crate::t4::windows_count(),
            windows_before + 1,
            "dynamic BLAS must execute on dedicated COMPUTE queue via a T4 window (not DIRECT fallback)"
        );
        eprintln!(
            "hw_async_blas: dynamic BLAS executed on dedicated COMPUTE queue beside independent DIRECT peer (t4_windows +1)"
        );
    }

    /// Real GB202 / NVIDIA hardware test for v2 NVAPI op98 dynamic BLAS async compute offload:
    /// qualifies `nvapi_op98()`, runs BOTH an initial `ALLOW_UPDATE` build AND an in-place
    /// `PERFORM_UPDATE` with shifted vertices via `t4::Packet::record(..., nvapi_triangles: true)`
    /// on `D3D12_COMMAND_LIST_TYPE_COMPUTE` beside independent DIRECT peers, verifies `t4_windows`
    /// increments on both frames, verifies 0-ULP `nvapi::run_op98_probe_on_tlas` triangle-vertex
    /// readback after both the initial build and the refit update, and verifies the negative control
    /// that an invalid `nvapi_triangles: true` build fails closed with `Err(Reject::BuildEffects)`.
    #[test]
    fn hw_async_blas_nvapi_op98_dynamic_blas_on_compute_queue() {
        use crate::hostmem::Pool;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R32G32B32_FLOAT, DXGI_SAMPLE_DESC,
        };
        use windows::core::Interface;

        const CHILD: &str = "VELO_TEST_ASYNC_BLAS_NVAPI_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(
                std::env::current_exe().expect("test executable"),
            )
            .args([
                "--exact",
                "rt::async_blas::tests::hw_async_blas_nvapi_op98_dynamic_blas_on_compute_queue",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("VELO_ASYNC_BLAS", "1")
            .env("VELO_RT_NVAPI_NATIVE", "1")
            .env_remove("VELO_T4_P78_BUILDS")
            .status()
            .expect("async BLAS NVAPI DXR test child");
            assert!(status.success());
            return;
        }

        let require_nvapi = std::env::var("VELO_TEST_REQUIRE_NVAPI").as_deref() == Ok("1");
        let Some(host) = crate::host::host() else {
            assert!(!require_nvapi, "no D3D12 adapter");
            eprintln!("skip: no D3D12 adapter available");
            return;
        };
        crate::nvapi::qualify_rt_positions();
        if !velo_shader::emit::sites::nvapi_op98() {
            assert!(
                !require_nvapi,
                "NVAPI op98 qualification required on native NVIDIA"
            );
            eprintln!("skip: NVAPI op98 not active on this host (Wine or non-NVIDIA adapter)");
            return;
        }
        let device: ID3D12Device5 = host.device.cast().expect("DXR device");
        let make_as = |size: u64| -> (ID3D12Resource, u64) {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let descriptor = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size.max(256),
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut resource: Option<ID3D12Resource> = None;
            unsafe {
                device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &descriptor,
                    D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                    None,
                    &mut resource,
                )
            }
            .expect("create RTAS buffer");
            let resource = resource.expect("RTAS buffer");
            let gpu = unsafe { resource.GetGPUVirtualAddress() };
            (resource, gpu)
        };

        let (verts, vptr) = host.upload_buffer(Pool::Bind, 36).expect("triangle upload");
        let tri0: [[f32; 3]; 3] = [[2.0, 0.0, 1.0], [3.0, 0.0, 1.0], [2.0, 1.0, 1.0]];
        let tri1: [[f32; 3]; 3] = [[2.25, 0.0, 1.0], [3.25, 0.0, 1.0], [2.25, 1.0, 1.0]];
        unsafe { std::ptr::copy_nonoverlapping(tri0.as_ptr().cast::<u8>(), vptr, 36) };

        let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    VertexCount: 3,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: unsafe { verts.GetGPUVirtualAddress() },
                        StrideInBytes: 12,
                    },
                    ..Default::default()
                },
            },
        };
        let build_flags = (D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE
            | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD)
            .0 as u32;
        let mut blas_details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        assert!(
            crate::nvapi::prebuild_blas_ex(
                &device,
                build_flags,
                std::slice::from_ref(&geometry),
                &mut blas_details
            ) && blas_details.ResultDataMaxSizeInBytes > 0,
            "nvapi::prebuild_blas_ex must succeed for dynamic triangle BLAS"
        );
        let (_blas_res, blas_gpu) = make_as(blas_details.ResultDataMaxSizeInBytes);

        // Prepare 1-instance TLAS for 0-ULP op98 triangle vertex verification.
        let (instruction_buffer, instruction_pointer) =
            host.upload_buffer(Pool::Bind, 64).expect("instance desc");
        let mut instruction = [0u32; 16];
        instruction[0] = 1.0f32.to_bits();
        instruction[5] = 1.0f32.to_bits();
        instruction[10] = 1.0f32.to_bits();
        instruction[12] = 0xff << 24;
        instruction[14] = blas_gpu as u32;
        instruction[15] = (blas_gpu >> 32) as u32;
        unsafe {
            std::ptr::copy_nonoverlapping(
                instruction.as_ptr().cast::<u8>(),
                instruction_pointer,
                64,
            )
        };
        let tlas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: unsafe { instruction_buffer.GetGPUVirtualAddress() },
            },
        };
        let mut tlas_details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe {
            device.GetRaytracingAccelerationStructurePrebuildInfo(&tlas_inputs, &mut tlas_details)
        };
        let (_tlas_res, tlas_gpu) = make_as(tlas_details.ResultDataMaxSizeInBytes);
        let tlas_scratch = host
            .uav_buffer(Pool::Bind, tlas_details.ScratchDataSizeInBytes.max(256))
            .expect("tlas scratch");

        let run_async_nvapi_blas = |perform_update: bool, sentinel: u64| {
            let mut flag_bits = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE
                | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD;
            if perform_update {
                flag_bits |= D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE;
            }
            let blas_descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: blas_gpu,
                SourceAccelerationStructureData: if perform_update { blas_gpu } else { 0 },
                Inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                    Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
                    Flags: flag_bits,
                    NumDescs: 1,
                    DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                    Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                        pGeometryDescs: &geometry,
                    },
                },
                ScratchAccelerationStructureData: 0,
            };
            let scratch_bytes = if perform_update {
                blas_details.UpdateScratchDataSizeInBytes.max(256)
            } else {
                blas_details.ScratchDataSizeInBytes.max(256)
            };
            let packet = crate::t4::Packet::record(
                host,
                &[crate::t4::Build {
                    desc: &blas_descriptor,
                    scratch_bytes,
                    result_bytes: blas_details.ResultDataMaxSizeInBytes,
                    snapshot: None,
                    nvapi_triangles: true,
                }],
            )
            .expect("record NVAPI op98 dynamic BLAS async compute packet");

            let prep = host.new_list().expect("DIRECT producer");
            prep.mark_work();
            prep.note_rt_write();
            prep.set_t4_packet(packet);
            prep.close();

            let peer = host.new_list().expect("independent DIRECT peer");
            let (source, pointer) = host.upload_buffer(Pool::Bind, 8).expect("copy src");
            let (target, mapped) = host.shared_buffer(Pool::Bind, 8).expect("copy dst");
            peer.mark_work();
            unsafe {
                pointer.cast::<u64>().write_volatile(sentinel);
                peer.list.CopyBufferRegion(&target, 0, &source, 0, 8);
            }
            peer.close();

            let windows_before = crate::t4::windows_count();
            host.wait_for_t4_test(&[&prep, &peer]);
            assert_eq!(unsafe { mapped.cast::<u64>().read_volatile() }, sentinel);
            assert_eq!(
                crate::t4::windows_count(),
                windows_before + 1,
                "NVAPI dynamic BLAS (update={perform_update}) must execute on COMPUTE queue via T4 window"
            );

            // Rebuild TLAS on DIRECT after the async BLAS completes and probe op98 vertex positions.
            let tlas_list = host.new_list().expect("tlas list");
            let list4: ID3D12GraphicsCommandList4 = tlas_list.list.cast().expect("cl4");
            tlas_list.mark_work();
            unsafe {
                let tdesc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: tlas_gpu,
                    Inputs: tlas_inputs,
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: tlas_scratch.GetGPUVirtualAddress(),
                };
                list4.BuildRaytracingAccelerationStructure(&tdesc, None);
                crate::barriers::t4_order_builds(&tlas_list.list);
            }
            tlas_list.close();
            host.wait_for_t4_test(&[&tlas_list]);
        };

        // Frame 0: initial ALLOW_UPDATE build on Async Compute + 0-ULP op98 readback check.
        run_async_nvapi_blas(false, 0x9800_0001);
        let rb0 = crate::nvapi::run_op98_probe_on_tlas(
            &host.device,
            tlas_gpu,
            [2.45, 0.25, 0.0],
            [0.0, 0.0, 1.0],
            None,
            None,
        )
        .expect("op98 probe after initial async BLAS build");
        assert!(
            rb0.hit && rb0.candidate_seen && rb0.primitive_index == 0,
            "expected op98 hit on frame 0: {rb0:?}"
        );
        assert_eq!(
            rb0.committed_vertices, tri0,
            "0-ULP vertex mismatch after async NVAPI BLAS initial build"
        );

        // Frame 1: shift triangle vertices and run in-place PERFORM_UPDATE on Async Compute + 0-ULP check.
        unsafe { std::ptr::copy_nonoverlapping(tri1.as_ptr().cast::<u8>(), vptr, 36) };
        run_async_nvapi_blas(true, 0x9800_0002);
        let rb1 = crate::nvapi::run_op98_probe_on_tlas(
            &host.device,
            tlas_gpu,
            [2.55, 0.25, 0.0],
            [0.0, 0.0, 1.0],
            None,
            None,
        )
        .expect("op98 probe after async BLAS PERFORM_UPDATE");
        assert!(
            rb1.hit && rb1.candidate_seen && rb1.primitive_index == 0,
            "expected op98 hit on frame 1: {rb1:?}"
        );
        assert_eq!(
            rb1.committed_vertices, tri1,
            "0-ULP vertex mismatch after async NVAPI BLAS PERFORM_UPDATE"
        );

        // Negative control: invalid nvapi_triangles: true on a TLAS must fail closed with Reject::BuildEffects.
        let bad_tlas_descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: tlas_gpu,
            Inputs: tlas_inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: 0,
        };
        let bad_snap = crate::t4::Snapshot {
            buffer: instruction_buffer.clone(),
            len: 64,
        };
        let bad = crate::t4::Packet::record(
            host,
            &[crate::t4::Build {
                desc: &bad_tlas_descriptor,
                scratch_bytes: tlas_details.ScratchDataSizeInBytes.max(256),
                result_bytes: tlas_details.ResultDataMaxSizeInBytes,
                snapshot: Some(&bad_snap),
                nvapi_triangles: true,
            }],
        );
        assert!(
            matches!(bad, Err(crate::t4::Reject::BuildEffects)),
            "negative control: nvapi_triangles on non-BLAS must fail closed with Reject::BuildEffects"
        );
        eprintln!(
            "hw_async_blas_nvapi: NVAPI op98 ALLOW_UPDATE + PERFORM_UPDATE dynamic BLAS executed on COMPUTE queue (2x t4_windows +1, 0-ULP vertex readback verified, fail-closed negative control passed)"
        );
    }

    fn dxr_supported(device: &Win32::Graphics::Direct3D12::ID3D12Device) -> bool {
        use windows::Win32::Graphics::Direct3D12::*;
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        let succeeded = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS5,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        };
        succeeded.is_ok() && options.RaytracingTier != D3D12_RAYTRACING_TIER_NOT_SUPPORTED
    }

    fn make_rtas_buf(
        device: &Win32::Graphics::Direct3D12::ID3D12Device,
        size: u64,
    ) -> Win32::Graphics::Direct3D12::ID3D12Resource {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(256),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut resource: Option<ID3D12Resource> = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &descriptor,
                    D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                    None,
                    &mut resource,
                )
                .expect("RTAS buffer");
        }
        resource.expect("RTAS buffer resource")
    }

    #[test]
    fn cross_submit_negative_control_mutants_break_their_exact_invariants() {
        use crate::t4::{
            CrossJoinReason, can_launch_cross_submit, cross_submit_join_reason, flight_fence_ready,
        };

        // Mutant A: ignoring RT consumer (rt=true) would fail to emit Compute->Direct Wait before TLAS/RT.
        let real_rt = cross_submit_join_reason(true, false, false, false);
        let mutant_ignore_rt = cross_submit_join_reason(false, false, false, false);
        assert_eq!(real_rt, Some(CrossJoinReason::Consumer));
        assert_ne!(
            mutant_ignore_rt,
            Some(CrossJoinReason::Consumer),
            "mutant ignoring RT must break consumer check"
        );

        // Mutant B: ignoring shared resource overlap would allow WAR overwrite of skinned vertex buffers.
        let real_shared = cross_submit_join_reason(false, false, true, false);
        let mutant_ignore_shared = cross_submit_join_reason(false, false, false, false);
        assert_eq!(real_shared, Some(CrossJoinReason::SharedResource));
        assert_ne!(mutant_ignore_shared, Some(CrossJoinReason::SharedResource));

        // Mutant C: ignoring non-texture barrier / BOP write would skip fence ordering across global/buffer barriers.
        let real_bar = cross_submit_join_reason(false, false, false, true);
        let mutant_ignore_bar = cross_submit_join_reason(false, false, false, false);
        assert_eq!(real_bar, Some(CrossJoinReason::Barrier));
        assert_ne!(mutant_ignore_bar, Some(CrossJoinReason::Barrier));

        // Mutant D: ignoring t4_fence in flight_fence_ready would prematurely recycle producer HostList & scratch.
        assert!(
            !flight_fence_ready(10, 10, 4, 3),
            "real gate protects in-flight producer buffers"
        );
        assert!(
            flight_fence_ready(10, 10, 0, 3),
            "mutant dropping t4_fence prematurely lands producer"
        );

        // Mutant E: ignoring is_async_blas would change default P78 EmptyWindow behavior.
        assert!(!can_launch_cross_submit(
            false, 1, 2, false, false, false, false
        ));
        assert!(can_launch_cross_submit(
            true, 1, 2, false, false, false, false
        ));
    }

    /// Real D3D12/DXR cross-submission overlap proof on Wine/vkd3d-proton and GB202:
    /// - Submission 1: solo dynamic BLAS batch (`is_async_blas = true`) with NO trailing work
    ///   in the same `ExecuteCommandLists` (previously `Reject::EmptyWindow`) launches on
    ///   `D3D12_COMMAND_LIST_TYPE_COMPUTE` without stalling `GRAPHICS` (`t4_pending_active == true`).
    /// - Submission 2: separate non-RT `GRAPHICS` submission (copy + pure texture barrier +
    ///   read-only `open_picks`) overlaps without prematurely joining.
    /// - Submission 3: separate DXR TLAS consumer (`rt_write`) strictly inserts Compute->Direct
    ///   `Wait()` before building a live TLAS referencing Submission 1's BLASes, and packet
    ///   memory stays fence-protected until `t4_queue.fence` completes.
    #[test]
    fn async_blas_cross_submit_overlaps_non_rt_and_joins_before_tlas() {
        const CHILD: &str = "VELO_ASYNC_BLAS_CROSS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let executable = std::env::current_exe().expect("test executable");
            let status = std::process::Command::new(executable)
                .arg("--exact")
                .arg("rt::async_blas::tests::async_blas_cross_submit_overlaps_non_rt_and_joins_before_tlas")
                .arg("--nocapture")
                .env(CHILD, "1")
                .env("VELO_ASYNC_BLAS", "1")
                .env_remove("VELO_T4_P78_BUILDS")
                .status()
                .expect("run cross-submit child test");
            assert!(status.success(), "async_blas cross-submit child failed");
            return;
        }

        use crate::hostmem::Pool;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT;
        use windows::core::Interface;

        let Some(host) = crate::host::host() else {
            return;
        };
        if !dxr_supported(&host.device) {
            return;
        }
        let device5: ID3D12Device5 = host.device.cast().expect("ID3D12Device5");

        const N_BLASES: usize = 8;
        let (verts, vptr) = host.upload_buffer(Pool::Bind, 36).expect("triangle upload");
        let triangle: [[f32; 3]; 3] = [[0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [0.0, 1.0, 1.0]];
        unsafe { std::ptr::copy_nonoverlapping(triangle.as_ptr().cast::<u8>(), vptr, 36) };
        let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: unsafe { verts.GetGPUVirtualAddress() },
                        StrideInBytes: 12,
                    },
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    VertexCount: 3,
                    ..Default::default()
                },
            },
        };
        let blas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: &geometry,
            },
        };
        let mut blas_details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe {
            device5.GetRaytracingAccelerationStructurePrebuildInfo(&blas_inputs, &mut blas_details)
        };

        let mut blas_buffers = Vec::with_capacity(N_BLASES);
        let mut blas_descriptors = Vec::with_capacity(N_BLASES);
        for _ in 0..N_BLASES {
            let buffer = make_rtas_buf(&host.device, blas_details.ResultDataMaxSizeInBytes);
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            blas_descriptors.push(D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: gpu,
                Inputs: blas_inputs,
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: 0,
            });
            blas_buffers.push(buffer);
        }
        let builds: Vec<crate::t4::Build<'_>> = blas_descriptors
            .iter()
            .map(|descriptor| crate::t4::Build {
                desc: descriptor,
                scratch_bytes: blas_details.ScratchDataSizeInBytes.max(256),
                result_bytes: blas_details.ResultDataMaxSizeInBytes.max(256),
                snapshot: None,
                nvapi_triangles: false,
            })
            .collect();

        // Submission 1: solo dynamic BLAS list (no trailing peer in same submission).
        let packet = crate::t4::Packet::record_kind(host, &builds, true)
            .expect("record async_blas dynamic BLAS packet");
        assert!(packet.is_async_blas);
        let solo_blas = host.new_list().expect("solo dynamic BLAS producer");
        solo_blas.mark_work();
        solo_blas.note_rt_write();
        solo_blas.set_t4_packet(packet);
        solo_blas.close();

        // Submission 2: separate non-RT GRAPHICS submission with texture-only barrier & open_picks.
        let non_rt_peer = host.new_list().expect("independent non-RT peer");
        let (copy_source, source_pointer) = host.upload_buffer(Pool::Bind, 8).expect("peer src");
        let (copy_target, target_pointer) = host.shared_buffer(Pool::Bind, 8).expect("peer dst");
        non_rt_peer.mark_work();
        non_rt_peer.t4_join_before_tex_barrier();
        non_rt_peer.note_open_picks();
        unsafe {
            source_pointer.cast::<u64>().write_volatile(0x51a7_cafe);
            non_rt_peer
                .list
                .CopyBufferRegion(&copy_target, 0, &copy_source, 0, 8);
        }
        non_rt_peer.close();

        // Submission 3: separate DXR TLAS consumer reading Submission 1's BLASes.
        let (instruction_buffer, instruction_pointer) = host
            .upload_buffer(Pool::Bind, (N_BLASES * 64) as u64)
            .expect("TLAS instances");
        for (index, descriptor) in blas_descriptors.iter().enumerate() {
            let mut instruction = [0u32; 16];
            instruction[0] = 1.0f32.to_bits();
            instruction[5] = 1.0f32.to_bits();
            instruction[10] = 1.0f32.to_bits();
            instruction[12] = (index as u32) | (0xff << 24);
            instruction[14] = descriptor.DestAccelerationStructureData as u32;
            instruction[15] = (descriptor.DestAccelerationStructureData >> 32) as u32;
            unsafe {
                std::ptr::copy_nonoverlapping(
                    instruction.as_ptr().cast::<u8>(),
                    instruction_pointer.add(index * 64),
                    64,
                );
            }
        }
        let tlas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_NONE,
            NumDescs: N_BLASES as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: unsafe { instruction_buffer.GetGPUVirtualAddress() },
            },
        };
        let mut tlas_details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe {
            device5.GetRaytracingAccelerationStructurePrebuildInfo(&tlas_inputs, &mut tlas_details)
        };
        let tlas_buffer = make_rtas_buf(&host.device, tlas_details.ResultDataMaxSizeInBytes);
        let tlas_scratch = host
            .uav_buffer(Pool::Bind, tlas_details.ScratchDataSizeInBytes.max(256))
            .expect("TLAS scratch");
        let tlas_descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: unsafe { tlas_buffer.GetGPUVirtualAddress() },
            Inputs: tlas_inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: unsafe { tlas_scratch.GetGPUVirtualAddress() },
        };
        let tlas_consumer = host.new_list().expect("TLAS consumer");
        tlas_consumer.mark_work();
        tlas_consumer.note_rt_write();
        unsafe {
            let list4: ID3D12GraphicsCommandList4 = tlas_consumer
                .list
                .cast()
                .expect("ID3D12GraphicsCommandList4");
            list4.BuildRaytracingAccelerationStructure(&tlas_descriptor, None);
        }
        tlas_consumer.close();

        let snap0 = crate::t4::cross_snapshot();
        let spares_before = crate::t4::spares_len();

        // 1. Submit solo BLAS batch -> MUST launch cross-submission compute flight (NOT EmptyWindow!).
        let (_f1, t4_f1) = host.submit_t4_cross_test(&[&solo_blas], crate::queues::GRAPHICS, false);
        assert!(
            t4_f1 > 0,
            "solo async_blas submission must launch cross-submit compute flight"
        );
        assert!(
            host.t4_pending_active_test(),
            "solo launch must not prematurely stall GRAPHICS"
        );
        let snap1 = crate::t4::cross_snapshot();
        assert_eq!(snap1.cross_launched, snap0.cross_launched + 1);
        assert_eq!(snap1.windows, snap0.windows + 1);
        assert!(
            crate::t4::spares_len() <= spares_before,
            "in-flight cross-submit packet must stay pinned and never return to SPARES prematurely"
        );

        // 2. Submit independent non-RT GRAPHICS list -> must overlap (or see early completion), never Barrier/UnknownPick join.
        let (_f2, t4_f2) =
            host.submit_t4_cross_test(&[&non_rt_peer], crate::queues::GRAPHICS, false);
        assert_eq!(t4_f2, 0);
        let snap2 = crate::t4::cross_snapshot();
        assert_eq!(
            snap2.cross_join_reasons[crate::t4::CrossJoinReason::Barrier as usize],
            snap1.cross_join_reasons[crate::t4::CrossJoinReason::Barrier as usize],
            "texture-only barrier must not falsely join async BLAS"
        );
        assert_eq!(
            snap2.cross_join_reasons[crate::t4::CrossJoinReason::UnknownPick as usize],
            snap1.cross_join_reasons[crate::t4::CrossJoinReason::UnknownPick as usize],
            "read-only open_picks without buffer writes must not falsely join async BLAS"
        );
        let overlapped_or_early = (snap2.cross_beside_subs > snap1.cross_beside_subs)
            || (snap2.cross_join_reasons[crate::t4::CrossJoinReason::CompletedEarly as usize]
                > snap1.cross_join_reasons[crate::t4::CrossJoinReason::CompletedEarly as usize]);
        assert!(
            overlapped_or_early,
            "non-RT submission must overlap or observe completed compute flight: {snap2:?}"
        );

        // 3. Submit DXR TLAS consumer -> MUST strictly join before executing TLAS build.
        let (f3, t4_f3) =
            host.submit_t4_cross_test(&[&tlas_consumer], crate::queues::GRAPHICS, false);
        assert_eq!(t4_f3, 0);
        assert!(
            !host.t4_pending_active_test(),
            "TLAS consumer must clear pending compute flight before executing"
        );
        let snap3 = crate::t4::cross_snapshot();
        assert!(
            snap3.cross_overlapped > snap0.cross_overlapped,
            "cross-submission flight must register as an overlapped window: {snap3:?}"
        );
        let joined_consumer_or_early = (snap3.cross_join_reasons
            [crate::t4::CrossJoinReason::Consumer as usize]
            > snap0.cross_join_reasons[crate::t4::CrossJoinReason::Consumer as usize])
            || (snap3.cross_join_reasons[crate::t4::CrossJoinReason::CompletedEarly as usize]
                > snap0.cross_join_reasons[crate::t4::CrossJoinReason::CompletedEarly as usize]);
        assert!(
            joined_consumer_or_early,
            "expected Consumer or CompletedEarly join: {snap3:?}"
        );

        // Wait ONLY on Submission 3's GRAPHICS fence (which ordered behind t4_queue via GPU Wait).
        host.wait_for_fence_test(crate::queues::GRAPHICS, f3, 0);
        assert_eq!(
            unsafe { target_pointer.cast::<u64>().read_volatile() },
            0x51a7_cafe
        );

        // Once GPU fence completed, sweeping retired packets returns the packet cleanly.
        host.wait_for_fence_test(crate::queues::GRAPHICS, f3, t4_f1);
        host.sweep_t4_retired();
        assert_eq!(
            host.t4_retired_len_test(),
            0,
            "retired cross-submit packet must drain after fence completion"
        );
        eprintln!(
            "async_blas cross-submit overlap verified: launched={} overlapped={} beside_subs={} joins={:?}",
            snap3.cross_launched,
            snap3.cross_overlapped,
            snap3.cross_beside_subs,
            snap3.cross_join_reasons
        );
    }

    /// Proves cross-submission pending async BLAS flights strictly join on:
    /// (A) `own = true` (`Present` path),
    /// (B) `COMPUTE` queue submission + `drain` (`settle` path),
    /// (C) non-texture buffer/global barrier (`t4_join_before_barrier`), and
    /// (D) negative control: P78 solo packet (`is_async_blas = false`) stays `Reject::EmptyWindow`.
    #[test]
    fn async_blas_cross_submit_joins_on_present_compute_barrier_and_p78_control() {
        const CHILD: &str = "VELO_ASYNC_BLAS_CROSS_JOIN_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let executable = std::env::current_exe().expect("test executable");
            let status = std::process::Command::new(executable)
                .arg("--exact")
                .arg("rt::async_blas::tests::async_blas_cross_submit_joins_on_present_compute_barrier_and_p78_control")
                .arg("--nocapture")
                .env(CHILD, "1")
                .env("VELO_ASYNC_BLAS", "1")
                .env_remove("VELO_T4_P78_BUILDS")
                .status()
                .expect("run cross-submit join child test");
            assert!(
                status.success(),
                "async_blas cross-submit join child failed"
            );
            return;
        }

        use crate::hostmem::Pool;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT;
        use windows::core::Interface;

        let Some(host) = crate::host::host() else {
            return;
        };
        if !dxr_supported(&host.device) {
            return;
        }
        let device5: ID3D12Device5 = host.device.cast().expect("ID3D12Device5");

        let (verts, vptr) = host.upload_buffer(Pool::Bind, 36).expect("triangle upload");
        let triangle: [[f32; 3]; 3] = [[0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [0.0, 1.0, 1.0]];
        unsafe { std::ptr::copy_nonoverlapping(triangle.as_ptr().cast::<u8>(), vptr, 36) };
        let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: unsafe { verts.GetGPUVirtualAddress() },
                        StrideInBytes: 12,
                    },
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    VertexCount: 3,
                    ..Default::default()
                },
            },
        };
        let blas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: &geometry,
            },
        };
        let mut blas_details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe {
            device5.GetRaytracingAccelerationStructurePrebuildInfo(&blas_inputs, &mut blas_details)
        };
        let blas_buffer = make_rtas_buf(&host.device, blas_details.ResultDataMaxSizeInBytes);
        let blas_descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: unsafe { blas_buffer.GetGPUVirtualAddress() },
            Inputs: blas_inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: 0,
        };
        let build = crate::t4::Build {
            desc: &blas_descriptor,
            scratch_bytes: blas_details.ScratchDataSizeInBytes.max(256),
            result_bytes: blas_details.ResultDataMaxSizeInBytes.max(256),
            snapshot: None,
            nvapi_triangles: false,
        };

        let make_solo = |is_async_blas: bool| {
            let pkt =
                crate::t4::Packet::record_kind(host, std::slice::from_ref(&build), is_async_blas)
                    .expect("record packet");
            let list = host.new_list().expect("solo list");
            list.mark_work();
            list.note_rt_write();
            list.set_t4_packet(pkt);
            list.close();
            list
        };

        // Case A: Present (`own = true`) strictly joins pending cross-submit flight.
        let s0_a = make_solo(true);
        let (_, t4_a) = host.submit_t4_cross_test(&[&s0_a], crate::queues::GRAPHICS, false);
        assert!(t4_a > 0);
        let present_list = host.new_list().expect("present-like own list");
        present_list.mark_work();
        present_list.close();
        let (f_pres, _) =
            host.submit_t4_cross_test(&[&present_list], crate::queues::GRAPHICS, true);
        assert!(
            !host.t4_pending_active_test(),
            "own/present submission must join pending cross-submit flight"
        );
        host.wait_for_fence_test(crate::queues::GRAPHICS, f_pres, t4_a);

        // Case B: Title COMPUTE submission waits on t4_queue.fence; drain_t4_pending_test settles cleanly.
        let s0_b = make_solo(true);
        let (_, t4_b) = host.submit_t4_cross_test(&[&s0_b], crate::queues::GRAPHICS, false);
        assert!(t4_b > 0);
        let compute_list = host.new_list().expect("title compute list");
        compute_list.close();
        let (f_comp, _) =
            host.submit_t4_cross_test(&[&compute_list], crate::queues::COMPUTE, false);
        host.drain_t4_pending_test();
        assert!(
            !host.t4_pending_active_test(),
            "settle/drain must clear pending cross-submit flight"
        );
        host.wait_for_fence_test(crate::queues::COMPUTE, f_comp, t4_b);
        assert_eq!(host.t4_retired_len_test(), 0);

        // Case C: Non-texture buffer/global barrier (`t4_join_before_barrier`) strictly joins.
        let s0_c = make_solo(true);
        let (_, t4_c) = host.submit_t4_cross_test(&[&s0_c], crate::queues::GRAPHICS, false);
        assert!(t4_c > 0);
        let bar_list = host.new_list().expect("buffer barrier list");
        bar_list.mark_work();
        bar_list.t4_join_before_barrier();
        bar_list.close();
        let (f_bar, _) = host.submit_t4_cross_test(&[&bar_list], crate::queues::GRAPHICS, false);
        assert!(
            !host.t4_pending_active_test(),
            "non-texture barrier must join pending cross-submit flight"
        );
        host.wait_for_fence_test(crate::queues::GRAPHICS, f_bar, t4_c);

        // Case D: Negative control — P78 packet (`is_async_blas = false`) submitted solo stays EmptyWindow.
        let before_d = crate::t4::cross_snapshot();
        let s0_p78 = make_solo(false);
        let (f_p78, t4_p78) = host.submit_t4_cross_test(&[&s0_p78], crate::queues::GRAPHICS, false);
        assert_eq!(
            t4_p78, 0,
            "P78 packet (is_async_blas=false) must NOT take cross-submit path"
        );
        assert!(!host.t4_pending_active_test());
        let after_d = crate::t4::cross_snapshot();
        assert_eq!(
            after_d.empty_window_reasons[crate::t4::Join::SubmissionEnd as usize],
            before_d.empty_window_reasons[crate::t4::Join::SubmissionEnd as usize] + 1,
            "P78 solo packet must record EmptyWindow(SubmissionEnd)"
        );
        host.wait_for_fence_test(crate::queues::GRAPHICS, f_p78, 0);
        host.sweep_t4_retired();
        assert_eq!(host.t4_retired_len_test(), 0);
        eprintln!(
            "async_blas cross-submit Present/COMPUTE/barrier/P78-negative-control all passed"
        );
    }

    /// P1-R4-1 regression test:
    /// Cross-launches an async BLAS build reading `input_shadow` (deterministically held
    /// in-flight behind `gate_fence`), then submits a second `GRAPHICS` submission carrying
    /// a `copy_late` `CardCopy` overwriting `input_shadow` via `card_before`.
    /// Proves BOTH:
    /// 1. Exact queue order trace: `T4CrossLaunch(t4_f1)` < `GfxWaitT4(t4_f1)` < `CardBeforeExecute`.
    /// 2. Live GPU ordering: while `gate_fence` holds `t4_queue`, `GRAPHICS` physically blocks on
    ///    `Wait(t4_f1)` and does NOT overwrite `input_shadow` until `gate_fence` is signalled,
    ///    after which `t4_queue` finishes the BLAS and `card_before` copies the new bytes cleanly.
    #[test]
    fn async_blas_cross_submit_card_before_joins_strictly_before_execute() {
        const CHILD: &str = "VELO_ASYNC_BLAS_CARD_BEFORE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let executable = std::env::current_exe().expect("test executable");
            let status = std::process::Command::new(executable)
                .arg("--exact")
                .arg("rt::async_blas::tests::async_blas_cross_submit_card_before_joins_strictly_before_execute")
                .arg("--nocapture")
                .env(CHILD, "1")
                .env("VELO_ASYNC_BLAS", "1")
                .env_remove("VELO_T4_P78_BUILDS")
                .status()
                .expect("run card_before ordering child test");
            assert!(
                status.success(),
                "async_blas card_before ordering child failed"
            );
            return;
        }

        use crate::hostmem::Pool;
        use crate::t4::GfxOrderEvent;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT;
        use windows::core::Interface;

        let Some(host) = crate::host::host() else {
            return;
        };
        if !dxr_supported(&host.device) {
            return;
        }
        assert!(
            host.card_ready(),
            "CARD_WORK must initialize for card_before test"
        );
        let device5: ID3D12Device5 = host.device.cast().expect("ID3D12Device5");

        // Create a real host-visible GPU buffer as the BLAS vertex input (`input_shadow`)
        // and a second buffer holding overwrite bytes (`overwrite_shadow`) for `copy_late`.
        let (input_buffer, input_pointer) = host
            .shared_buffer(Pool::Bind, 256)
            .expect("BLAS input shadow buffer");
        let (overwrite_buffer, overwrite_pointer) = host
            .upload_buffer(Pool::Bind, 256)
            .expect("copy_late src buffer");
        let orig_triangle: [[f32; 3]; 3] = [[0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [0.0, 1.0, 1.0]];
        let new_triangle: [[f32; 3]; 3] = [[9.0, 8.0, 7.0], [6.0, 5.0, 4.0], [3.0, 2.0, 1.0]];
        unsafe {
            std::ptr::copy_nonoverlapping(orig_triangle.as_ptr().cast::<u8>(), input_pointer, 36);
            std::ptr::copy_nonoverlapping(
                new_triangle.as_ptr().cast::<u8>(),
                overwrite_pointer,
                36,
            );
        }
        let input_shadow = crate::shadow::Shadow::pieces(input_buffer.clone(), 0x20000, 256);
        let overwrite_shadow =
            crate::shadow::Shadow::pieces(overwrite_buffer.clone(), 0x30000, 256);

        let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: unsafe { input_buffer.GetGPUVirtualAddress() },
                        StrideInBytes: 12,
                    },
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    VertexCount: 3,
                    ..Default::default()
                },
            },
        };
        let blas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: &geometry,
            },
        };
        let mut blas_details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe {
            device5.GetRaytracingAccelerationStructurePrebuildInfo(&blas_inputs, &mut blas_details)
        };
        let blas_buffer = make_rtas_buf(&host.device, blas_details.ResultDataMaxSizeInBytes);
        let blas_descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: unsafe { blas_buffer.GetGPUVirtualAddress() },
            Inputs: blas_inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: 0,
        };
        let build = crate::t4::Build {
            desc: &blas_descriptor,
            scratch_bytes: blas_details.ScratchDataSizeInBytes.max(256),
            result_bytes: blas_details.ResultDataMaxSizeInBytes.max(256),
            snapshot: None,
            nvapi_triangles: false,
        };

        // Hold t4_queue deterministically in-flight via a real D3D12 gate fence so Submission 2
        // MUST emit GPU `GRAPHICS.Wait(t4_queue.fence, t4_f1)` rather than taking `CompletedEarly`.
        let gate_fence: ID3D12Fence = unsafe {
            host.device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .expect("create gate fence")
        };
        host.queue_t4_gate_wait_test(&gate_fence, 1);

        let pkt =
            crate::t4::Packet::record_kind(host, &[build], true).expect("record async_blas packet");
        let solo_blas = host.new_list().expect("solo blas list");
        solo_blas.mark_work();
        solo_blas.note_rt_write();
        solo_blas.set_t4_packet(pkt);
        solo_blas.close();

        // Submission 2 carries a `copy_late` CardCopy writing into `input_shadow` during `card_before`.
        let sub2 = host.new_list().expect("sub2 card_before list");
        sub2.mark_work();
        sub2.schedule_card_copy_test(
            std::sync::Arc::new(overwrite_shadow),
            std::sync::Arc::new(input_shadow),
            36,
        );
        sub2.close();

        crate::t4::clear_order_trace();

        // 1. Cross-launch solo dynamic BLAS (held behind gate_fence on t4_queue).
        let (_f1, t4_f1) = host.submit_t4_cross_test(&[&solo_blas], crate::queues::GRAPHICS, false);
        assert!(t4_f1 > 0, "solo async_blas must cross-launch");
        assert!(
            host.t4_pending_active_test(),
            "t4 flight must remain pending behind gate_fence"
        );

        // 2. Submit Submission 2 (`card_before` executes the CardCopy into `input_shadow`).
        let (f2, t4_f2) = host.submit_t4_cross_test(&[&sub2], crate::queues::GRAPHICS, false);
        assert_eq!(t4_f2, 0);
        assert!(
            !host.t4_pending_active_test(),
            "card_before must join pending async BLAS flight"
        );

        let trace = crate::t4::order_trace();
        let launch_position = trace
            .iter()
            .position(|&ev| ev == GfxOrderEvent::T4CrossLaunch(t4_f1))
            .expect("T4CrossLaunch must be recorded");
        let wait_position = trace
            .iter()
            .position(|&ev| ev == GfxOrderEvent::GfxWaitT4(t4_f1))
            .expect("GRAPHICS Wait(t4 fence) must be recorded while t4_queue is held in-flight");
        let card_exec_position = trace
            .iter()
            .position(|&ev| ev == GfxOrderEvent::CardBeforeExecute)
            .expect("card_before ExecuteCommandLists must be recorded");
        assert!(
            launch_position < wait_position && wait_position < card_exec_position,
            "GRAPHICS Wait(t4 fence) must execute strictly BEFORE card_before ExecuteCommandLists; trace={trace:?}"
        );

        // Hardware proof: while gate_fence == 0, GRAPHICS is blocked on Wait(t4_f1), so
        // `input_buf` must NOT yet have been overwritten by card_before's CopyBufferRegion!
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut observed_before = [[0.0f32; 3]; 3];
        unsafe {
            std::ptr::copy_nonoverlapping(
                input_pointer,
                observed_before.as_mut_ptr().cast::<u8>(),
                36,
            );
        }
        assert_eq!(
            observed_before, orig_triangle,
            "card_before CopyBufferRegion must NOT overwrite BLAS input while t4_queue is still in-flight"
        );

        // Unblock t4_queue -> BLAS builds from orig_tri -> signals t4_f1 -> GRAPHICS unblocks -> card_before copies new_tri.
        unsafe { gate_fence.Signal(1).expect("signal gate fence") };
        host.wait_for_fence_test(crate::queues::GRAPHICS, f2, t4_f1);

        let mut observed_after = [[0.0f32; 3]; 3];
        unsafe {
            std::ptr::copy_nonoverlapping(
                input_pointer,
                observed_after.as_mut_ptr().cast::<u8>(),
                36,
            );
        }
        assert_eq!(
            observed_after, new_triangle,
            "card_before CopyBufferRegion must complete after t4_queue retires"
        );
        host.sweep_t4_retired();
        assert_eq!(
            host.t4_retired_len_test(),
            0,
            "retired packet must drain after fence completion"
        );
        eprintln!(
            "P1-R4-1 card_before ordering verified: trace={trace:?} (wait_pos={wait_position} < card_exec_pos={card_exec_position}, live GPU stall confirmed)"
        );
    }
}
