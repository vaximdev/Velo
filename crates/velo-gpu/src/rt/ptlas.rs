//! Persistent TLAS (`VELO_PTLAS=1`, strictly default-OFF).
//!
//! `scarlett.exe` creates and rebuilds its 4 per-partition TLASes from scratch every frame
//! (`scene=0, partitions 0..3`, zero `ALLOW_UPDATE`), reusing the same guest destination VAs
//! (`job.dest`) across frames. When `VELO_PTLAS=1` is explicitly enabled, this state machine:
//! - Adds `ALLOW_UPDATE` on initial / refresh full builds when destination and scratch budgets
//!   satisfy the `ALLOW_UPDATE` prebuild requirements.
//! - Converts steady-state subsequent builds at the same `guest_dest_va` with identical
//!   `num_descs`, compatible flags, and a resident prior TLAS into in-place `PERFORM_UPDATE`
//!   (`SourceAccelerationStructureData = DestAccelerationStructureData`, `ALLOW_UPDATE | PERFORM_UPDATE`).
//! - Periodically forces a clean SAH full rebuild every `VELO_PTLAS_REBUILD_EVERY` frames
//!   (default `30`).
//! - Strictly fails closed to a normal non-`ALLOW_UPDATE` full build if `dest_size` or
//!   `scratch_size` cannot fit the `ALLOW_UPDATE` prebuild requirements.

use crate::barriers;
use crate::host;
use crate::host::Host;
use std::collections::HashMap;
use std::env;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT;
use windows::core::Interface;

pub(super) const ALLOW_UPDATE: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
pub(super) const PERFORM_UPDATE: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;
pub(super) const DEFAULT_REBUILD_EVERY: u32 = 30;
const MAX_REBUILD_EVERY: u32 = 10_000;
/// Root constants count for [`INSTANCES_PTLAS`]: `(count, entries, bias, unused, inert_lo, inert_hi)`.
pub(super) const INSTANCES_PTLAS_CONSTANTS: u32 = 6;

/// PTLAS-only variant of [`super::INSTANCES`].
///
/// DXR forbids an instance in a TLAS from transitioning between inactive (`AccelerationStructure == 0`)
/// and active across in-place `PERFORM_UPDATE` builds. Whenever `VELO_PTLAS=1` is active, this pass
/// substitutes a layer-owned inert stand-in BLAS (`inert_lo | (inert_hi << 32)`, containing one NaN-x
/// inactive triangle) with `InstanceMask = 0` on both `Live`-table misses AND null title BLAS
/// addresses so every instance in every PTLAS-tracked TLAS keeps a valid non-null BLAS pointer across
/// full builds and updates.
pub(super) const INSTANCES_PTLAS: &str = r"
cbuffer C : register(b0) {
    uint count; uint entries; uint bias; uint unused;
    uint inert_lo; uint inert_hi;
};
ByteAddressBuffer src : register(t0);
ByteAddressBuffer table : register(t1);
RWByteAddressBuffer outb : register(u0);
RWByteAddressBuffer misses : register(u1);
ByteAddressBuffer copies : register(t2);
RWByteAddressBuffer arrayb : register(u2);
bool before(uint2 a, uint2 b) { return a.y < b.y || (a.y == b.y && a.x < b.x); }
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    if (i >= count) return;
    uint at = bias + 64u * i;
    uint4 d0 = src.Load4(at);
    uint4 d1 = src.Load4(at + 16u);
    uint4 d2 = src.Load4(at + 32u);
    uint4 d3 = src.Load4(at + 48u);
    // Of the flags byte only the four D3D12 instance flags: the title's can hold 0xC0.
    d3.y &= 0x0FFFFFFFu;
    uint2 blas = d3.zw;
    uint copy = 4294967295u;
    if (blas.x != 0u || blas.y != 0u) {
        uint lo = 0u;
        uint hi = entries;
        while (lo < hi) {
            uint mid = (lo + hi) / 2u;
            if (before(table.Load2(16u * mid), blas)) lo = mid + 1u; else hi = mid;
        }
        bool found = false;
        uint2 found_gpu = uint2(0u, 0u);
        if (lo < entries) {
            uint4 entry = table.Load4(16u * lo);
            found = entry.x == blas.x && entry.y == blas.y;
            found_gpu = entry.zw;
        }
        if (found) {
            d3.zw = found_gpu;
            copy = copies.Load(4u * lo);
        } else {
            d3.x &= 0x00FFFFFFu;
            d3.zw = uint2(inert_lo, inert_hi);
            uint was;
            misses.InterlockedAdd(0, 1u, was);
        }
    } else {
        d3.x &= 0x00FFFFFFu;
        d3.zw = uint2(inert_lo, inert_hi);
    }
    outb.Store4(64u * i, d0);
    outb.Store4(64u * i + 16u, d1);
    outb.Store4(64u * i + 32u, d2);
    outb.Store4(64u * i + 48u, d3);
    arrayb.Store(4u * i, copy);
}
";

/// Whether persistent TLAS promotion is allowed to activate: requires `VELO_PTLAS=1` AND a valid
/// non-null layer-owned inert stand-in BLAS GPU VA so no instance can ever become inactive (`0`).
#[inline]
pub(super) fn can_activate(is_enabled: bool, inert_blas_gpu: Option<u64>) -> bool {
    is_enabled && inert_blas_gpu.is_some_and(|gpu| gpu != 0)
}

/// Builds a single layer-owned inert BLAS (1 triangle with `v0.x = NaN`, which DXR marks as an
/// inactive primitive) once at `Ready` creation when `VELO_PTLAS=1`. Kept alive for process
/// lifetime so PTLAS instances can safely swap between real BLASes and this stand-in under
/// `PERFORM_UPDATE` without ever writing a null `AccelerationStructure` address.
pub(super) fn build_inert_blas(
    host: &'static Host,
    device: &ID3D12Device5,
) -> Option<(ID3D12Resource, u64)> {
    let (verts, vptr) = host.upload_buffer(crate::hostmem::Pool::RayTracing, 36)?;
    let nan_triangle: [f32; 9] = [f32::NAN, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    // SAFETY: 36 bytes mapped in `verts`.
    unsafe { ptr::copy_nonoverlapping(nan_triangle.as_ptr().cast::<u8>(), vptr, 36) };
    let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                VertexCount: 3,
                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    // SAFETY: `verts` is live through build completion.
                    StartAddress: unsafe { verts.GetGPUVirtualAddress() },
                    StrideInBytes: 12,
                },
                ..Default::default()
            },
        },
    };
    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
        NumDescs: 1,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
            pGeometryDescs: &geometry,
        },
    };
    let mut details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: `geometry` lives through the prebuild query.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut details) };
    if details.ResultDataMaxSizeInBytes == 0 {
        return None;
    }
    let structure = super::buffer(
        details.ResultDataMaxSizeInBytes,
        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        "ray tracing PTLAS inert stand-in BLAS",
    )?;
    let scratch = super::buffer(
        details.ScratchDataSizeInBytes.max(256),
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        "ray tracing PTLAS inert stand-in scratch",
    )?;
    host::name(&structure, || {
        "host ray tracing: PTLAS inert stand-in BLAS".into()
    });
    let list = host.new_list().ok()?;
    let l4 = list.list.cast::<ID3D12GraphicsCommandList4>().ok()?;
    list.mark_work();
    // SAFETY: open list with live buffers held until `host.execute` finishes.
    let gpu = unsafe {
        let gpu = structure.GetGPUVirtualAddress();
        let descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: gpu,
            Inputs: inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        l4.BuildRaytracingAccelerationStructure(&descriptor, None);
        barriers::t4_order_builds(&list.list);
        gpu
    };
    list.keep(&verts);
    list.keep(&scratch);
    list.close();
    host.execute(&[&list]);
    (gpu != 0).then_some((structure, gpu))
}

/// Pure CPU mirror of [`INSTANCES_PTLAS`] word-3 translation for unit tests.
#[cfg(test)]
fn translate_instance_word3(
    mut d3: [u32; 4],
    lookup: Option<(u64, u32)>,
    inert_blas_gpu: u64,
) -> ([u32; 4], u32, bool) {
    d3[1] &= 0x0FFF_FFFF;
    let blas = u64::from(d3[2]) | (u64::from(d3[3]) << 32);
    let mut duplicate = u32::MAX;
    let mut missed = false;
    if blas != 0 {
        if let Some((host_gpu, displacement)) = lookup {
            d3[2] = host_gpu as u32;
            d3[3] = (host_gpu >> 32) as u32;
            duplicate = displacement;
        } else {
            d3[0] &= 0x00FF_FFFF;
            d3[2] = inert_blas_gpu as u32;
            d3[3] = (inert_blas_gpu >> 32) as u32;
            missed = true;
        }
    } else {
        d3[0] &= 0x00FF_FFFF;
        d3[2] = inert_blas_gpu as u32;
        d3[3] = (inert_blas_gpu >> 32) as u32;
    }
    (d3, duplicate, missed)
}

/// Parse a strictly default-OFF opt-in boolean (`1`/`on`/`true`/`yes` enable; all else disables).
pub(super) fn parse_enabled(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|this_value| {
        this_value == "1"
            || this_value.eq_ignore_ascii_case("on")
            || this_value.eq_ignore_ascii_case("true")
            || this_value.eq_ignore_ascii_case("yes")
    })
}

/// Parse `VELO_PTLAS_REBUILD_EVERY` (default `30`, clamped to `1..=10_000`).
pub(super) fn parse_rebuild_every(value: Option<&str>) -> u32 {
    value
        .and_then(|this_value| this_value.trim().parse::<u32>().ok())
        .map_or(DEFAULT_REBUILD_EVERY, |this_value| {
            this_value.clamp(1, MAX_REBUILD_EVERY)
        })
}

/// Whether `VELO_PTLAS=1` is enabled (strictly default-OFF).
#[inline]
pub(super) fn enabled() -> bool {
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
        let on = parse_enabled(env::var("VELO_PTLAS").ok().as_deref());
        if on {
            let every = rebuild_every();
            tracing::info!(
                every,
                "host ray tracing: persistent TLAS (VELO_PTLAS=1) enabled; SAH full rebuild every {every} frames"
            );
        }
        on
    })
}

/// Periodic SAH full-rebuild cadence (`VELO_PTLAS_REBUILD_EVERY`, default `30`).
#[inline]
pub(super) fn rebuild_every() -> u32 {
    static EVERY: OnceLock<u32> = OnceLock::new();
    *EVERY.get_or_init(|| parse_rebuild_every(env::var("VELO_PTLAS_REBUILD_EVERY").ok().as_deref()))
}

/// Resident persistent TLAS slot keyed by `guest_dest_va`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Slot {
    pub(super) num_descs: u32,
    /// Host build flags without `PERFORM_UPDATE` (with `ALLOW_UPDATE` set).
    pub(super) base_flags: u32,
    /// Host GPU VA where the TLAS is resident.
    pub(super) gpu: u64,
    /// Consecutive `PERFORM_UPDATE`s completed since the last full `ALLOW_UPDATE` build.
    pub(super) updates_since_rebuild: u32,
    /// Recording ID that created/updated this slot (for unsubmitted-recording rollback).
    pub(super) record_id: u64,
}

/// Summary of the currently mapped host acceleration structure at `guest_dest_va`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Resident {
    pub(super) top: bool,
    pub(super) updatable: bool,
    pub(super) gpu: u64,
    pub(super) ready: bool,
}

/// Buffer room and `ALLOW_UPDATE` prebuild size requirements checked before promoting a TLAS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SizeBudget {
    /// Available destination buffer room in bytes (`None` if unbounded/host-slab).
    pub(super) dest_size: Option<u64>,
    /// Available scratch buffer room in bytes (`None` if layer-allocated scratch).
    pub(super) scratch_size: Option<u64>,
    /// `ResultDataMaxSizeInBytes` returned by `GetRaytracingAccelerationStructurePrebuildInfo` with `ALLOW_UPDATE`.
    pub(super) result_bytes: u64,
    /// `ScratchDataSizeInBytes` returned by `GetRaytracingAccelerationStructurePrebuildInfo` with `ALLOW_UPDATE`.
    pub(super) build_scratch_bytes: u64,
    /// `UpdateScratchDataSizeInBytes` returned by `GetRaytracingAccelerationStructurePrebuildInfo` with `ALLOW_UPDATE`.
    pub(super) update_scratch_bytes: u64,
}

impl SizeBudget {
    /// True when the destination buffer fits `ResultDataMaxSizeInBytes` and the scratch buffer
    /// fits `UpdateScratchDataSizeInBytes` (and, for full builds, `ScratchDataSizeInBytes`).
    #[inline]
    pub(super) fn fits_for(&self, is_update: bool) -> bool {
        let dest_ok = self
            .dest_size
            .is_none_or(|space_left| space_left >= self.result_bytes);
        let update_scratch_ok = self
            .scratch_size
            .is_none_or(|space_left| space_left >= self.update_scratch_bytes);
        let build_scratch_ok = is_update
            || self
                .scratch_size
                .is_none_or(|space_left| space_left >= self.build_scratch_bytes);
        dest_ok && update_scratch_ok && build_scratch_ok
    }
}

/// Why a full `ALLOW_UPDATE` rebuild was chosen instead of `PERFORM_UPDATE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FullReason {
    /// First build for this slot, or no ready resident TLAS at `guest_dest_va`.
    Initial,
    /// `num_descs` changed relative to the resident slot.
    CountChanged,
    /// Periodic SAH cadence (`updates_since_rebuild + 1 >= rebuild_every`) expired.
    CadenceRefresh,
    /// Build flags or host GPU address changed relative to the resident slot.
    Incompatible,
}

/// Per-build persistent TLAS decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    /// Convert full build into in-place `PERFORM_UPDATE` (`ALLOW_UPDATE | PERFORM_UPDATE`, `Source == Dest`).
    PerformUpdate { next_updates: u32 },
    /// Perform a full rebuild with `ALLOW_UPDATE` so subsequent frames can refit in place.
    FullAllowUpdate(FullReason),
    /// Fail closed to a normal full build WITHOUT `ALLOW_UPDATE` (insufficient dest or scratch size).
    FallbackNormalFull,
}

/// Pure state-machine transition for one top-level acceleration structure build.
pub(super) fn decide(
    previous: Option<Slot>,
    resident: Option<Resident>,
    number_descriptors: u32,
    raw_flags: u32,
    sizes: SizeBudget,
    every: u32,
) -> Decision {
    let want_base_flags = (raw_flags & !PERFORM_UPDATE) | ALLOW_UPDATE;
    let cadence = every.max(1);

    if let (Some(slot), Some(resource)) = (previous, resident)
        && resource.top
        && resource.updatable
        && resource.ready
    {
        if slot.num_descs != number_descriptors {
            return if sizes.fits_for(false) {
                Decision::FullAllowUpdate(FullReason::CountChanged)
            } else {
                Decision::FallbackNormalFull
            };
        }
        if slot.gpu != resource.gpu || slot.base_flags != want_base_flags {
            return if sizes.fits_for(false) {
                Decision::FullAllowUpdate(FullReason::Incompatible)
            } else {
                Decision::FallbackNormalFull
            };
        }
        if slot.updates_since_rebuild.saturating_add(1) >= cadence {
            return if sizes.fits_for(false) {
                Decision::FullAllowUpdate(FullReason::CadenceRefresh)
            } else {
                Decision::FallbackNormalFull
            };
        }
        return if sizes.fits_for(true) {
            Decision::PerformUpdate {
                next_updates: slot.updates_since_rebuild + 1,
            }
        } else {
            Decision::FallbackNormalFull
        };
    }

    if sizes.fits_for(false) {
        Decision::FullAllowUpdate(FullReason::Initial)
    } else {
        Decision::FallbackNormalFull
    }
}

/// Slot table keyed by `guest_dest_va`.
static SLOTS: Mutex<Option<HashMap<u64, Slot>>> = Mutex::new(None);
/// Lock-free fast gate so `put`/`gone` never contend on `SLOTS` while `VELO_PTLAS` is off.
static HAS_SLOTS: AtomicBool = AtomicBool::new(false);

pub(super) fn get(destination: u64) -> Option<Slot> {
    if !HAS_SLOTS.load(Ordering::Acquire) {
        return None;
    }
    SLOTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .and_then(|slots| slots.get(&destination).copied())
}

pub(super) fn note(destination: u64, slot: Option<Slot>) {
    if slot.is_none() && !HAS_SLOTS.load(Ordering::Acquire) {
        return;
    }
    let mut lock_guard = SLOTS.lock().unwrap_or_else(|error| error.into_inner());
    match slot {
        Some(this_slot) => {
            lock_guard
                .get_or_insert_with(HashMap::new)
                .insert(destination, this_slot);
            HAS_SLOTS.store(true, Ordering::Release);
        }
        None => {
            if let Some(this_lock_guard) = lock_guard.as_mut() {
                this_lock_guard.remove(&destination);
                if this_lock_guard.is_empty() {
                    HAS_SLOTS.store(false, Ordering::Release);
                }
            }
        }
    }
}

pub(super) fn cancel_recording(record_id: u64, dests: &[u64]) {
    if dests.is_empty() {
        return;
    }
    let mut lock_guard = SLOTS.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(this_lock_guard) = lock_guard.as_mut() {
        for &destination in dests {
            if this_lock_guard
                .get(&destination)
                .is_some_and(|value| value.record_id == record_id)
            {
                this_lock_guard.remove(&destination);
            }
        }
    }
}

// ---- Atomic counters ----

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counters {
    pub(super) ptlas_updates: u64,
    pub(super) ptlas_full_rebuilds: u64,
    pub(super) ptlas_size_fallbacks: u64,
    pub(super) ptlas_cadence_refreshes: u64,
    pub(super) ptlas_count_change_rebuilds: u64,
}

static PTLAS_UPDATES: AtomicU64 = AtomicU64::new(0);
static PTLAS_FULL_REBUILDS: AtomicU64 = AtomicU64::new(0);
static PTLAS_SIZE_FALLBACKS: AtomicU64 = AtomicU64::new(0);
static PTLAS_CADENCE_REFRESHES: AtomicU64 = AtomicU64::new(0);
static PTLAS_COUNT_CHANGE_REBUILDS: AtomicU64 = AtomicU64::new(0);
static SHUTDOWN_LOGGED: AtomicBool = AtomicBool::new(false);

pub(super) fn record_decision(decision: Decision) {
    match decision {
        Decision::PerformUpdate { .. } => {
            PTLAS_UPDATES.fetch_add(1, Ordering::Relaxed);
        }
        Decision::FullAllowUpdate(reason) => {
            PTLAS_FULL_REBUILDS.fetch_add(1, Ordering::Relaxed);
            match reason {
                FullReason::CadenceRefresh => {
                    PTLAS_CADENCE_REFRESHES.fetch_add(1, Ordering::Relaxed);
                }
                FullReason::CountChanged => {
                    PTLAS_COUNT_CHANGE_REBUILDS.fetch_add(1, Ordering::Relaxed);
                }
                FullReason::Initial | FullReason::Incompatible => {}
            }
        }
        Decision::FallbackNormalFull => {
            PTLAS_SIZE_FALLBACKS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) fn record_size_fallback() {
    PTLAS_SIZE_FALLBACKS.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn snapshot_counters() -> Counters {
    Counters {
        ptlas_updates: PTLAS_UPDATES.load(Ordering::Relaxed),
        ptlas_full_rebuilds: PTLAS_FULL_REBUILDS.load(Ordering::Relaxed),
        ptlas_size_fallbacks: PTLAS_SIZE_FALLBACKS.load(Ordering::Relaxed),
        ptlas_cadence_refreshes: PTLAS_CADENCE_REFRESHES.load(Ordering::Relaxed),
        ptlas_count_change_rebuilds: PTLAS_COUNT_CHANGE_REBUILDS.load(Ordering::Relaxed),
    }
}

/// Logs persistent TLAS counters once at shutdown (only when `VELO_PTLAS=1` or any counter > 0).
pub(super) fn log_shutdown() {
    let c = snapshot_counters();
    let any = c.ptlas_updates
        | c.ptlas_full_rebuilds
        | c.ptlas_size_fallbacks
        | c.ptlas_cadence_refreshes
        | c.ptlas_count_change_rebuilds;
    if (!enabled() && any == 0) || SHUTDOWN_LOGGED.swap(true, Ordering::AcqRel) {
        return;
    }
    tracing::info!(
        rebuild_every = rebuild_every(),
        ptlas_updates = c.ptlas_updates,
        ptlas_full_rebuilds = c.ptlas_full_rebuilds,
        ptlas_size_fallbacks = c.ptlas_size_fallbacks,
        ptlas_cadence_refreshes = c.ptlas_cadence_refreshes,
        ptlas_count_change_rebuilds = c.ptlas_count_change_rebuilds,
        "host ray tracing: persistent TLAS (VELO_PTLAS) shutdown counters"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generous_sizes() -> SizeBudget {
        SizeBudget {
            dest_size: Some(1 << 20),
            scratch_size: Some(1 << 20),
            result_bytes: 256 << 10,
            build_scratch_bytes: 128 << 10,
            update_scratch_bytes: 64 << 10,
        }
    }

    fn resident(gpu: u64) -> Resident {
        Resident {
            top: true,
            updatable: true,
            gpu,
            ready: true,
        }
    }

    #[test]
    fn default_off_and_env_parsing() {
        // Strictly default-OFF when unset or falsy.
        assert!(!parse_enabled(None));
        assert!(!parse_enabled(Some("")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("off")));
        assert!(!parse_enabled(Some("false")));
        assert!(!parse_enabled(Some("no")));
        assert!(!parse_enabled(Some("2")));
        // Explicit opt-in enables.
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some(" 1 ")));
        assert!(parse_enabled(Some("on")));
        assert!(parse_enabled(Some("TRUE")));
        assert!(parse_enabled(Some("yes")));
        // Default cadence is 30, clamped to [1, 10_000].
        assert_eq!(parse_rebuild_every(None), 30);
        assert_eq!(parse_rebuild_every(Some("invalid")), 30);
        assert_eq!(parse_rebuild_every(Some("0")), 1);
        assert_eq!(parse_rebuild_every(Some("15")), 15);
        assert_eq!(parse_rebuild_every(Some("999999")), 10_000);
    }

    #[test]
    fn initial_then_perform_update_then_cadence_refresh() {
        let sizes = generous_sizes();
        let gpu = 0x1_0000_0000;
        let raw_flags = 0x4; // PREFER_FAST_TRACE, no ALLOW_UPDATE

        // Frame 0: initial build -> FullAllowUpdate(Initial).
        let d0 = decide(None, None, 2829, raw_flags, sizes, 4);
        assert_eq!(d0, Decision::FullAllowUpdate(FullReason::Initial));
        let mut slot = Slot {
            num_descs: 2829,
            base_flags: raw_flags | ALLOW_UPDATE,
            gpu,
            updates_since_rebuild: 0,
            record_id: 1,
        };

        // Frames 1, 2, 3: 3 consecutive PERFORM_UPDATEs (every = 4 -> 1 full + 3 updates).
        for expected_updates in 1..=3 {
            let decide_result = decide(Some(slot), Some(resident(gpu)), 2829, raw_flags, sizes, 4);
            assert_eq!(
                decide_result,
                Decision::PerformUpdate {
                    next_updates: expected_updates
                }
            );
            slot.updates_since_rebuild = expected_updates;
        }

        // Frame 4: cadence expired (3 + 1 >= 4) -> FullAllowUpdate(CadenceRefresh).
        let d4 = decide(Some(slot), Some(resident(gpu)), 2829, raw_flags, sizes, 4);
        assert_eq!(d4, Decision::FullAllowUpdate(FullReason::CadenceRefresh));
    }

    #[test]
    fn num_descs_change_triggers_full_rebuild() {
        let sizes = generous_sizes();
        let gpu = 0x2_0000_0000;
        let slot = Slot {
            num_descs: 2829,
            base_flags: 0x4 | ALLOW_UPDATE,
            gpu,
            updates_since_rebuild: 2,
            record_id: 10,
        };
        assert_eq!(
            decide(Some(slot), Some(resident(gpu)), 2830, 0x4, sizes, 30),
            Decision::FullAllowUpdate(FullReason::CountChanged)
        );
        assert_eq!(
            decide(Some(slot), Some(resident(gpu)), 2806, 0x4, sizes, 30),
            Decision::FullAllowUpdate(FullReason::CountChanged)
        );
    }

    #[test]
    fn incompatible_flags_gpu_or_unready_resident_forces_full_rebuild() {
        let sizes = generous_sizes();
        let gpu = 0x3_0000_0000;
        let slot = Slot {
            num_descs: 2829,
            base_flags: 0x4 | ALLOW_UPDATE,
            gpu,
            updates_since_rebuild: 1,
            record_id: 20,
        };
        // Different preference flag (0x8 FAST_BUILD vs 0x4 FAST_TRACE) -> Incompatible.
        assert_eq!(
            decide(Some(slot), Some(resident(gpu)), 2829, 0x8, sizes, 30),
            Decision::FullAllowUpdate(FullReason::Incompatible)
        );
        // Moved GPU VA -> Incompatible.
        assert_eq!(
            decide(
                Some(slot),
                Some(resident(gpu + 0x1000)),
                2829,
                0x4,
                sizes,
                30
            ),
            Decision::FullAllowUpdate(FullReason::Incompatible)
        );
        // Negative controls: resident not ready / not updatable / not top -> Initial rebuild.
        assert_eq!(
            decide(
                Some(slot),
                Some(Resident {
                    ready: false,
                    ..resident(gpu)
                }),
                2829,
                0x4,
                sizes,
                30
            ),
            Decision::FullAllowUpdate(FullReason::Initial)
        );
        assert_eq!(
            decide(
                Some(slot),
                Some(Resident {
                    updatable: false,
                    ..resident(gpu)
                }),
                2829,
                0x4,
                sizes,
                30
            ),
            Decision::FullAllowUpdate(FullReason::Initial)
        );
        assert_eq!(
            decide(
                Some(slot),
                Some(Resident {
                    top: false,
                    ..resident(gpu)
                }),
                2829,
                0x4,
                sizes,
                30
            ),
            Decision::FullAllowUpdate(FullReason::Initial)
        );
    }

    #[test]
    fn insufficient_dest_or_scratch_size_fails_closed_to_normal_full_build() {
        let gpu = 0x4_0000_0000;
        let slot = Slot {
            num_descs: 2829,
            base_flags: 0x4 | ALLOW_UPDATE,
            gpu,
            updates_since_rebuild: 1,
            record_id: 30,
        };

        // Negative control 1: dest_size < ResultDataMaxSizeInBytes on initial build.
        let short_dest = SizeBudget {
            dest_size: Some((256 << 10) - 1),
            ..generous_sizes()
        };
        assert_eq!(
            decide(None, None, 2829, 0x4, short_dest, 30),
            Decision::FallbackNormalFull
        );
        // And on attempted update:
        assert_eq!(
            decide(Some(slot), Some(resident(gpu)), 2829, 0x4, short_dest, 30),
            Decision::FallbackNormalFull
        );

        // Negative control 2: scratch_size < UpdateScratchDataSizeInBytes.
        let short_update_scratch = SizeBudget {
            scratch_size: Some((64 << 10) - 1),
            build_scratch_bytes: 32 << 10,
            update_scratch_bytes: 64 << 10,
            ..generous_sizes()
        };
        assert_eq!(
            decide(
                Some(slot),
                Some(resident(gpu)),
                2829,
                0x4,
                short_update_scratch,
                30
            ),
            Decision::FallbackNormalFull
        );
        assert_eq!(
            decide(None, None, 2829, 0x4, short_update_scratch, 30),
            Decision::FallbackNormalFull
        );

        // Negative control 3: scratch_size fits UpdateScratchDataSizeInBytes (64 KiB)
        // but NOT BuildScratchDataSizeInBytes (128 KiB):
        // - Update succeeds (only needs update scratch!)
        // - Full rebuild (initial / count change / cadence) fails closed!
        let update_only_scratch = SizeBudget {
            scratch_size: Some(64 << 10),
            build_scratch_bytes: 128 << 10,
            update_scratch_bytes: 64 << 10,
            ..generous_sizes()
        };
        assert_eq!(
            decide(
                Some(slot),
                Some(resident(gpu)),
                2829,
                0x4,
                update_only_scratch,
                30
            ),
            Decision::PerformUpdate { next_updates: 2 }
        );
        assert_eq!(
            decide(None, None, 2829, 0x4, update_only_scratch, 30),
            Decision::FallbackNormalFull
        );
        assert_eq!(
            decide(
                Some(slot),
                Some(resident(gpu)),
                2830,
                0x4,
                update_only_scratch,
                30
            ),
            Decision::FallbackNormalFull
        );
        assert_eq!(
            decide(
                Some(Slot {
                    updates_since_rebuild: 29,
                    ..slot
                }),
                Some(resident(gpu)),
                2829,
                0x4,
                update_only_scratch,
                30
            ),
            Decision::FallbackNormalFull
        );
    }

    #[test]
    fn slot_store_rollback_and_counters_track_transitions() {
        let dest_a = 0xDEAD_BEEF_0000_1000;
        let dest_b = 0xDEAD_BEEF_0000_2000;
        let rec1 = 900_001;
        let rec2 = 900_002;
        note(
            dest_a,
            Some(Slot {
                num_descs: 10,
                base_flags: 0x5,
                gpu: 0x1000,
                updates_since_rebuild: 0,
                record_id: rec1,
            }),
        );
        note(
            dest_b,
            Some(Slot {
                num_descs: 10,
                base_flags: 0x5,
                gpu: 0x2000,
                updates_since_rebuild: 0,
                record_id: rec2,
            }),
        );
        cancel_recording(rec1, &[dest_a, dest_b]);
        assert!(
            get(dest_a).is_none(),
            "discarded recording must drop its own slot"
        );
        assert_eq!(
            get(dest_b).map(|item| item.record_id),
            Some(rec2),
            "newer owner must survive rollback"
        );
        note(dest_b, None);

        let earlier = snapshot_counters();
        record_decision(Decision::FullAllowUpdate(FullReason::Initial));
        record_decision(Decision::PerformUpdate { next_updates: 1 });
        record_decision(Decision::FullAllowUpdate(FullReason::CountChanged));
        record_decision(Decision::FullAllowUpdate(FullReason::CadenceRefresh));
        record_decision(Decision::FallbackNormalFull);
        let later = snapshot_counters();
        assert_eq!(later.ptlas_updates - earlier.ptlas_updates, 1);
        assert_eq!(later.ptlas_full_rebuilds - earlier.ptlas_full_rebuilds, 3);
        assert_eq!(
            later.ptlas_count_change_rebuilds - earlier.ptlas_count_change_rebuilds,
            1
        );
        assert_eq!(
            later.ptlas_cadence_refreshes - earlier.ptlas_cadence_refreshes,
            1
        );
        assert_eq!(later.ptlas_size_fallbacks - earlier.ptlas_size_fallbacks, 1);
    }

    /// Real D3D12 hardware smoke test: builds a BLAS + persistent TLAS with `ALLOW_UPDATE`,
    /// then updates the TLAS in place (`PERFORM_UPDATE`) with a mutated instance transform
    /// and explicit UAV barrier ordering. Skips cleanly without a DXR adapter unless
    /// `VELO_TEST_REQUIRE_DXR=1`.
    #[test]
    fn hw_ptlas_allow_update_and_in_place_perform_update() {
        use crate::hostmem::Pool;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R32G32B32_FLOAT, DXGI_SAMPLE_DESC,
        };
        use windows::core::Interface;

        let require = std::env::var("VELO_TEST_REQUIRE_DXR").as_deref() == Ok("1");
        let Some(host) = crate::host::host() else {
            assert!(!require, "no D3D12 adapter");
            eprintln!("skip: no D3D12 adapter available");
            return;
        };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: D3D12 writes the options struct passed by address.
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

        // 1. Triangle BLAS
        let (verts, vptr) = host.upload_buffer(Pool::Bind, 36).expect("triangle upload");
        let xyz = [0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        unsafe { std::ptr::copy_nonoverlapping(xyz.as_ptr().cast::<u8>(), vptr, 36) };
        let geom = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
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
        let blas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: &geom,
            },
        };
        let mut blas_details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe {
            device.GetRaytracingAccelerationStructurePrebuildInfo(&blas_inputs, &mut blas_details)
        };
        assert!(blas_details.ResultDataMaxSizeInBytes > 0);
        let (_blas_res, blas_gpu) = make_as(blas_details.ResultDataMaxSizeInBytes);

        // 2. Two instance descriptors (frame 0 at x=0, frame 1 translated to x=2.0)
        let write_instance = |target: *mut u8, tx: f32| {
            let mut instruction = [0u32; 16];
            instruction[0] = 1.0f32.to_bits();
            instruction[3] = tx.to_bits();
            instruction[5] = 1.0f32.to_bits();
            instruction[10] = 1.0f32.to_bits();
            instruction[12] = 0xff << 24;
            instruction[14] = blas_gpu as u32;
            instruction[15] = (blas_gpu >> 32) as u32;
            unsafe { std::ptr::copy_nonoverlapping(instruction.as_ptr().cast::<u8>(), target, 64) };
        };
        let (inst0, p0) = host.upload_buffer(Pool::Bind, 64).expect("inst0");
        let (inst1, p1) = host.upload_buffer(Pool::Bind, 64).expect("inst1");
        write_instance(p0, 0.0);
        write_instance(p1, 2.0);
        let inst0_gpu = unsafe { inst0.GetGPUVirtualAddress() };
        let inst1_gpu = unsafe { inst1.GetGPUVirtualAddress() };

        // 3. Query ALLOW_UPDATE TLAS prebuild info and validate state-machine decisions
        let tlas_build_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE
                | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: inst0_gpu,
            },
        };
        let mut tlas_details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe {
            device.GetRaytracingAccelerationStructurePrebuildInfo(
                &tlas_build_inputs,
                &mut tlas_details,
            )
        };
        assert!(tlas_details.ResultDataMaxSizeInBytes > 0);
        let (_tlas_res, tlas_gpu) = make_as(tlas_details.ResultDataMaxSizeInBytes);
        let scratch_length = blas_details
            .ScratchDataSizeInBytes
            .max(tlas_details.ScratchDataSizeInBytes)
            .max(tlas_details.UpdateScratchDataSizeInBytes)
            .max(256);
        let scratch = host
            .uav_buffer(Pool::Bind, scratch_length)
            .expect("scratch");
        let scratch_gpu = unsafe { scratch.GetGPUVirtualAddress() };

        let allowance = SizeBudget {
            dest_size: Some(tlas_details.ResultDataMaxSizeInBytes),
            scratch_size: Some(scratch_length),
            result_bytes: tlas_details.ResultDataMaxSizeInBytes,
            build_scratch_bytes: tlas_details.ScratchDataSizeInBytes,
            update_scratch_bytes: tlas_details.UpdateScratchDataSizeInBytes,
        };
        let raw_flags =
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD.0 as u32;
        assert_eq!(
            decide(None, None, 1, raw_flags, allowance, 30),
            Decision::FullAllowUpdate(FullReason::Initial)
        );
        let slot = Slot {
            num_descs: 1,
            base_flags: raw_flags | ALLOW_UPDATE,
            gpu: tlas_gpu,
            updates_since_rebuild: 0,
            record_id: 1,
        };
        assert_eq!(
            decide(
                Some(slot),
                Some(Resident {
                    top: true,
                    updatable: true,
                    gpu: tlas_gpu,
                    ready: true
                }),
                1,
                raw_flags,
                allowance,
                30,
            ),
            Decision::PerformUpdate { next_updates: 1 }
        );

        // 4. Record BLAS -> UAV barrier -> TLAS ALLOW_UPDATE -> UAV barrier -> TLAS in-place PERFORM_UPDATE
        let list = host.new_list().expect("list");
        let list4: ID3D12GraphicsCommandList4 = list.list.cast().expect("cl4");
        list.mark_work();
        unsafe {
            list4.BuildRaytracingAccelerationStructure(
                &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: blas_gpu,
                    Inputs: blas_inputs,
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: scratch_gpu,
                },
                None,
            );
            crate::barriers::t4_order_builds(&list.list);
            list4.BuildRaytracingAccelerationStructure(
                &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: tlas_gpu,
                    Inputs: tlas_build_inputs,
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: scratch_gpu,
                },
                None,
            );
            crate::barriers::t4_order_builds(&list.list);
            let tlas_update_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE
                    | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE
                    | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD,
                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                    InstanceDescs: inst1_gpu,
                },
                ..tlas_build_inputs
            };
            list4.BuildRaytracingAccelerationStructure(
                &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: tlas_gpu,
                    Inputs: tlas_update_inputs,
                    SourceAccelerationStructureData: tlas_gpu,
                    ScratchAccelerationStructureData: scratch_gpu,
                },
                None,
            );
            crate::barriers::t4_order_builds(&list.list);
        }
        list.close();
        host.wait_for_t4_test(&[&list]);
        eprintln!(
            "hw_ptlas: ALLOW_UPDATE full build + UAV barrier + in-place PERFORM_UPDATE succeeded (result={} B, build_scratch={} B, update_scratch={} B)",
            tlas_details.ResultDataMaxSizeInBytes,
            tlas_details.ScratchDataSizeInBytes,
            tlas_details.UpdateScratchDataSizeInBytes,
        );
    }

    #[test]
    fn ptlas_stand_in_keeps_all_instances_non_null_across_flips() {
        // 1. INSTANCES_PTLAS HLSL compiles cleanly.
        assert!(
            super::super::compile_compute_blob("ptlas instances", INSTANCES_PTLAS).is_some(),
            "INSTANCES_PTLAS compute shader must compile cleanly"
        );
        // 2. Fail-closed activation gate: never activate without a non-zero inert BLAS GPU VA.
        assert!(!can_activate(false, Some(0xDEAD_0000)));
        assert!(!can_activate(true, None));
        assert!(!can_activate(true, Some(0)));
        assert!(can_activate(true, Some(0xDEAD_0000)));

        // 3. Active -> Missing (inactive) -> Null (inactive) -> Active translation keeps BLAS != 0.
        let inert_gpu: u64 = 0x0000_0001_2345_0000;
        let real_gpu: u64 = 0x0000_0002_ABCD_0000;
        let title_blas: u64 = 0x0000_0000_8888_0000;
        let active_d3 = [
            0xFF00_0007u32,
            0xC000_0001u32,
            title_blas as u32,
            (title_blas >> 32) as u32,
        ];

        // Hit (active): preserves mask, writes host BLAS GPU VA, strips high title flags.
        let (out_hit, copy_hit, missed_hit) =
            translate_instance_word3(active_d3, Some((real_gpu, 42)), inert_gpu);
        assert_eq!(out_hit[0], 0xFF00_0007);
        assert_eq!(out_hit[1], 0x0000_0001);
        assert_eq!(
            u64::from(out_hit[2]) | (u64::from(out_hit[3]) << 32),
            real_gpu
        );
        assert_eq!(copy_hit, 42);
        assert!(!missed_hit);

        // Miss (active -> inactive): zeroes mask, writes non-null inert BLAS, counts miss.
        let (out_miss, copy_miss, missed_miss) =
            translate_instance_word3(active_d3, None, inert_gpu);
        assert_eq!(out_miss[0] >> 24, 0, "miss must zero InstanceMask");
        assert_eq!(out_miss[0] & 0x00FF_FFFF, 7, "InstanceID preserved");
        assert_eq!(
            u64::from(out_miss[2]) | (u64::from(out_miss[3]) << 32),
            inert_gpu
        );
        assert_eq!(copy_miss, u32::MAX);
        assert!(missed_miss);

        // Null title BLAS (inactive): zeroes mask, writes non-null inert BLAS, does not count miss.
        let null_d3 = [0xFF00_0009u32, 0, 0, 0];
        let (out_null, copy_null, missed_null) = translate_instance_word3(null_d3, None, inert_gpu);
        assert_eq!(out_null[0] >> 24, 0, "null BLAS must zero InstanceMask");
        assert_eq!(
            u64::from(out_null[2]) | (u64::from(out_null[3]) << 32),
            inert_gpu
        );
        assert_eq!(copy_null, u32::MAX);
        assert!(!missed_null);

        // State machine continues promoting steady-count frames cleanly to PERFORM_UPDATE.
        let sizes = generous_sizes();
        let tlas_gpu = 0x5_0000_0000;
        let mut slot = Slot {
            num_descs: 1,
            base_flags: 0x8 | ALLOW_UPDATE,
            gpu: tlas_gpu,
            updates_since_rebuild: 0,
            record_id: 1,
        };
        for expected in 1..=3 {
            assert_eq!(
                decide(Some(slot), Some(resident(tlas_gpu)), 1, 0x8, sizes, 30),
                Decision::PerformUpdate {
                    next_updates: expected
                }
            );
            slot.updates_since_rebuild = expected;
        }
    }

    /// Real GB202 / DXR hardware control: runs the actual `INSTANCES_PTLAS` compute shader +
    /// `build_inert_blas` across an active -> missing (inactive) -> null (inactive) -> active
    /// `PERFORM_UPDATE` sequence (with D3D12 Debug Layer + GBV when available), and confirms the
    /// negative control that stock `INSTANCES` emits a null `0` BLAS pointer on a table miss.
    #[test]
    fn hw_ptlas_active_inactive_active_flips_with_inert_stand_in() {
        use crate::hostmem::Pool;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R32G32B32_FLOAT, DXGI_SAMPLE_DESC,
        };

        const CHILD: &str = "VELO_TEST_PTLAS_FLIPS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let mut layer: Option<ID3D12Debug> = None;
            let has_debug =
                unsafe { D3D12GetDebugInterface(&mut layer).is_ok() && layer.is_some() };
            let status = std::process::Command::new(
                std::env::current_exe().expect("test executable"),
            )
            .args([
                "--exact",
                "rt::ptlas::tests::hw_ptlas_active_inactive_active_flips_with_inert_stand_in",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("VELO_PTLAS", "1")
            .env("VELO_D3D12_DEBUG", if has_debug { "1" } else { "0" })
            .env("VELO_D3D12_GBV", if has_debug { "1" } else { "0" })
            .status()
            .expect("PTLAS flip hardware test child");
            assert!(status.success());
            return;
        }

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
        let details_queue = host.device.cast::<ID3D12InfoQueue>().ok();
        if let Some(this_details_queue) = &details_queue {
            unsafe { this_details_queue.ClearStoredMessages() };
        }

        // 1. Build real triangle BLAS and real inert stand-in BLAS.
        let (verts, vptr) = host.upload_buffer(Pool::Bind, 36).expect("triangle upload");
        let xyz = [0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        unsafe { std::ptr::copy_nonoverlapping(xyz.as_ptr().cast::<u8>(), vptr, 36) };
        let geom = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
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
        let blas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: &geom,
            },
        };
        let mut blas_details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe {
            device.GetRaytracingAccelerationStructurePrebuildInfo(&blas_inputs, &mut blas_details)
        };
        assert!(blas_details.ResultDataMaxSizeInBytes > 0);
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
        let (_real_blas, real_blas_gpu) = make_as(blas_details.ResultDataMaxSizeInBytes);
        let (_inert_blas, inert_blas_gpu) =
            build_inert_blas(host, &device).expect("build_inert_blas must succeed on DXR adapter");
        assert_ne!(inert_blas_gpu, 0);

        // Compile both INSTANCES_PTLAS and stock INSTANCES passes.
        let ptlas_pass = super::super::pass(
            &host.device,
            "ptlas instances",
            INSTANCES_PTLAS,
            &super::super::INSTANCES_PTLAS_ROOT,
        )
        .expect("compile INSTANCES_PTLAS pass");
        let stock_pass = super::super::pass(
            &host.device,
            "stock instances",
            super::super::INSTANCES,
            &super::super::INSTANCES_ROOT,
        )
        .expect("compile stock INSTANCES pass");

        // Build real triangle BLAS once.
        let blas_scratch = host
            .uav_buffer(Pool::Bind, blas_details.ScratchDataSizeInBytes.max(256))
            .expect("blas scratch");
        let initial_list = host.new_list().expect("init blas list");
        let initial_l4: ID3D12GraphicsCommandList4 = initial_list.list.cast().expect("cl4");
        initial_list.mark_work();
        unsafe {
            initial_l4.BuildRaytracingAccelerationStructure(
                &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: real_blas_gpu,
                    Inputs: blas_inputs,
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: blas_scratch.GetGPUVirtualAddress(),
                },
                None,
            );
            crate::barriers::t4_order_builds(&initial_list.list);
        }
        initial_list.close();
        host.wait_for_t4_test(&[&initial_list]);

        // Prebuild TLAS with ALLOW_UPDATE.
        let tlas_inputs_probe = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE
                | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: real_blas_gpu,
            },
        };
        let mut tlas_details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe {
            device.GetRaytracingAccelerationStructurePrebuildInfo(
                &tlas_inputs_probe,
                &mut tlas_details,
            )
        };
        let (_tlas_res, tlas_gpu) = make_as(tlas_details.ResultDataMaxSizeInBytes);
        let tlas_scratch = host
            .uav_buffer(
                Pool::Bind,
                tlas_details
                    .ScratchDataSizeInBytes
                    .max(tlas_details.UpdateScratchDataSizeInBytes)
                    .max(256),
            )
            .expect("tlas scratch");
        let tlas_scratch_gpu = unsafe { tlas_scratch.GetGPUVirtualAddress() };

        // Shared buffers for the translation shader & readback verification.
        let title_blas: u64 = 0x0000_0000_4444_0000;
        let (source_buffer, source_pointer) =
            host.upload_buffer(Pool::Bind, 64).expect("src instance");
        let (tbl_buffer, tbl_pointer) = host.upload_buffer(Pool::Bind, 16).expect("live table");
        let (cpy_buffer, cpy_pointer) = host.upload_buffer(Pool::Bind, 16).expect("copies table");
        let (out_uav, out_read) = (
            host.uav_buffer(Pool::Bind, 64).expect("out uav"),
            host.shared_buffer(Pool::Bind, 64).expect("out readback"),
        );
        let (miss_uav, miss_read) = (
            host.uav_buffer(Pool::Bind, 16).expect("miss uav"),
            host.shared_buffer(Pool::Bind, 16).expect("miss readback"),
        );
        let (arr_uav, arr_read) = (
            host.uav_buffer(Pool::Bind, 16).expect("arr uav"),
            host.shared_buffer(Pool::Bind, 16).expect("arr readback"),
        );
        let (zero_up, zero_pointer) = host.upload_buffer(Pool::Bind, 16).expect("zero");
        unsafe { std::ptr::write_bytes(zero_pointer, 0, 16) };
        // Populate 1-entry lookup table: title_blas -> real_blas_gpu, copy offset = 42.
        unsafe {
            let record: [u64; 2] = [title_blas, real_blas_gpu];
            std::ptr::copy_nonoverlapping(record.as_ptr().cast::<u8>(), tbl_pointer, 16);
            cpy_pointer.cast::<u32>().write_volatile(42);
        }
        let zero_miss = host.new_list().expect("zero misses");
        zero_miss.mark_work();
        unsafe {
            zero_miss
                .list
                .CopyBufferRegion(&miss_uav, 0, &zero_up, 0, 16)
        };
        zero_miss.close();
        host.wait_for_t4_test(&[&zero_miss]);

        let write_source = |blas_address: u64, tx: f32| {
            let mut instruction = [0u32; 16];
            instruction[0] = 1.0f32.to_bits();
            instruction[3] = tx.to_bits();
            instruction[5] = 1.0f32.to_bits();
            instruction[10] = 1.0f32.to_bits();
            instruction[12] = (0xff << 24) | 7;
            instruction[14] = blas_address as u32;
            instruction[15] = (blas_address >> 32) as u32;
            unsafe {
                std::ptr::copy_nonoverlapping(instruction.as_ptr().cast::<u8>(), source_pointer, 64)
            };
        };

        let run_step = |use_ptlas_shader: bool,
                        entries: u32,
                        perform_update: Option<bool>|
         -> ([u32; 16], u32, u32) {
            let list = host.new_list().expect("step list");
            let list4: ID3D12GraphicsCommandList4 = list.list.cast().expect("cl4");
            list.mark_work();
            unsafe {
                let common = D3D12_RESOURCE_STATE_COMMON;
                let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
                let srv = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
                let csrc = D3D12_RESOURCE_STATE_COPY_SOURCE;
                list.list.ResourceBarrier(&[
                    crate::host::transition(&out_uav, common, uav),
                    crate::host::transition(&miss_uav, common, uav),
                    crate::host::transition(&arr_uav, common, uav),
                ]);
                if use_ptlas_shader {
                    ptlas_pass.bind(&list);
                    let c = [
                        1u32,
                        entries,
                        0u32,
                        0u32,
                        inert_blas_gpu as u32,
                        (inert_blas_gpu >> 32) as u32,
                    ];
                    list.list
                        .SetComputeRoot32BitConstants(0, 6, c.as_ptr().cast(), 0);
                } else {
                    stock_pass.bind(&list);
                    let c = [1u32, entries, 0u32, 0u32];
                    list.list
                        .SetComputeRoot32BitConstants(0, 4, c.as_ptr().cast(), 0);
                }
                list.list
                    .SetComputeRootShaderResourceView(1, source_buffer.GetGPUVirtualAddress());
                list.list
                    .SetComputeRootShaderResourceView(2, tbl_buffer.GetGPUVirtualAddress());
                list.list
                    .SetComputeRootShaderResourceView(3, cpy_buffer.GetGPUVirtualAddress());
                list.list
                    .SetComputeRootUnorderedAccessView(4, out_uav.GetGPUVirtualAddress());
                list.list
                    .SetComputeRootUnorderedAccessView(5, miss_uav.GetGPUVirtualAddress());
                list.list
                    .SetComputeRootUnorderedAccessView(6, arr_uav.GetGPUVirtualAddress());
                list.list.Dispatch(1, 1, 1);
                list.list.ResourceBarrier(&[
                    crate::host::transition(&out_uav, uav, srv),
                    crate::host::transition(&miss_uav, uav, csrc),
                    crate::host::transition(&arr_uav, uav, csrc),
                ]);
                if let Some(is_update) = perform_update {
                    let mut flag_bits =
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE
                            | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD;
                    if is_update {
                        flag_bits |=
                            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE;
                    }
                    let descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                        DestAccelerationStructureData: tlas_gpu,
                        SourceAccelerationStructureData: if is_update { tlas_gpu } else { 0 },
                        ScratchAccelerationStructureData: tlas_scratch_gpu,
                        Inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
                            Flags: flag_bits,
                            NumDescs: 1,
                            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                                InstanceDescs: out_uav.GetGPUVirtualAddress(),
                            },
                        },
                    };
                    list4.BuildRaytracingAccelerationStructure(&descriptor, None);
                    crate::barriers::t4_order_builds(&list.list);
                }
                list.list
                    .ResourceBarrier(&[crate::host::transition(&out_uav, srv, csrc)]);
                list.list.CopyBufferRegion(&out_read.0, 0, &out_uav, 0, 64);
                list.list.CopyBufferRegion(&miss_read.0, 0, &miss_uav, 0, 4);
                list.list.CopyBufferRegion(&arr_read.0, 0, &arr_uav, 0, 4);
                list.list.ResourceBarrier(&[
                    crate::host::transition(&out_uav, csrc, common),
                    crate::host::transition(&miss_uav, csrc, common),
                    crate::host::transition(&arr_uav, csrc, common),
                ]);
            }
            list.close();
            host.wait_for_t4_test(&[&list]);
            let mut output = [0u32; 16];
            unsafe {
                std::ptr::copy_nonoverlapping(out_read.1, output.as_mut_ptr().cast::<u8>(), 64);
                (
                    output,
                    miss_read.1.cast::<u32>().read_volatile(),
                    arr_read.1.cast::<u32>().read_volatile(),
                )
            }
        };

        // Frame 0: Full ALLOW_UPDATE build (active BLAS present in Live table).
        write_source(title_blas, 0.0);
        let (f0, m0, c0) = run_step(true, 1, Some(false));
        assert_eq!(u64::from(f0[14]) | (u64::from(f0[15]) << 32), real_blas_gpu);
        assert_eq!(f0[12] >> 24, 0xFF);
        assert_eq!(m0, 0);
        assert_eq!(c0, 42);

        // Frame 1: PERFORM_UPDATE active -> inactive (BLAS missing from Live table -> inert stand-in).
        write_source(title_blas, 1.0);
        let (f1, m1, c1) = run_step(true, 0, Some(true));
        assert_eq!(
            u64::from(f1[14]) | (u64::from(f1[15]) << 32),
            inert_blas_gpu
        );
        assert_eq!(f1[12] >> 24, 0x00);
        assert_eq!(m1, 1);
        assert_eq!(c1, u32::MAX);

        // Frame 2: PERFORM_UPDATE inactive -> inactive (title passes null 0 BLAS -> inert stand-in).
        write_source(0, 2.0);
        let (f2, m2, c2) = run_step(true, 1, Some(true));
        assert_eq!(
            u64::from(f2[14]) | (u64::from(f2[15]) << 32),
            inert_blas_gpu
        );
        assert_eq!(f2[12] >> 24, 0x00);
        assert_eq!(m2, 1);
        assert_eq!(c2, u32::MAX);

        // Frame 3: PERFORM_UPDATE inactive -> active (BLAS returns to Live table -> real BLAS).
        write_source(title_blas, 3.0);
        let (f3, m3, c3) = run_step(true, 1, Some(true));
        assert_eq!(u64::from(f3[14]) | (u64::from(f3[15]) << 32), real_blas_gpu);
        assert_eq!(f3[12] >> 24, 0xFF);
        assert_eq!(m3, 1);
        assert_eq!(c3, 42);

        // Negative control: stock INSTANCES without stand-in writes null 0 BLAS on table miss!
        write_source(title_blas, 4.0);
        let (neg, _, _) = run_step(false, 0, None);
        assert_eq!(
            u64::from(neg[14]) | (u64::from(neg[15]) << 32),
            0,
            "negative control: stock INSTANCES without stand-in writes null BLAS (0) on miss"
        );
        assert_eq!(neg[12] >> 24, 0x00);

        // Verify zero D3D12 Debug Layer / GBV errors or corruptions.
        let mut debug_errors = 0u64;
        if let Some(this_details_queue) = &details_queue {
            unsafe {
                let total = this_details_queue.GetNumStoredMessages();
                for index in 0..total {
                    let mut length = 0usize;
                    if this_details_queue
                        .GetMessage(index, None, &mut length)
                        .is_ok()
                        && length > 0
                    {
                        let mut buffer = vec![0u8; length];
                        let notice = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                        if this_details_queue
                            .GetMessage(index, Some(notice), &mut length)
                            .is_ok()
                        {
                            let sev = (*notice).Severity;
                            if sev == D3D12_MESSAGE_SEVERITY_CORRUPTION
                                || sev == D3D12_MESSAGE_SEVERITY_ERROR
                            {
                                let contents =
                                    std::ffi::CStr::from_ptr((*notice).pDescription.cast())
                                        .to_string_lossy();
                                eprintln!("D3D12 debug error [{:?}]: {}", (*notice).ID, contents);
                                debug_errors += 1;
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(
            debug_errors, 0,
            "D3D12 Debug Layer / GBV reported errors during PTLAS active<->inactive flips"
        );
        eprintln!(
            "hw_ptlas_flips: 4-frame active->miss(inert)->null(inert)->active PERFORM_UPDATE passed (inert_blas={inert_blas_gpu:#x}, debug_layer={}, debug_errors=0) + stock negative control confirmed null BLAS",
            details_queue.is_some(),
        );
    }
}
