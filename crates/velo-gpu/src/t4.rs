//! One P78 build flight bounded by the DIRECT submission that produced its inputs.

use crate::barriers;
use crate::host;
use crate::host::Host;
use crate::nvapi;
use crate::nvapi::OutOfBandQueue;
use crate::perf_flags;
use crate::queues::T4_COMPUTE_TYPE;
use crate::rt;
use crate::rt::BuildBatch;
use crate::rt::async_blas;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

pub(crate) fn p78_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    perf_flags::env_bool_default_off(&ON, "VELO_T4_P78_BUILDS", "P78 builds on dedicated compute")
}

pub(crate) fn enabled() -> bool {
    p78_enabled() || async_blas::enabled()
}

/// Exact P78 preparation shaders from the P78 capture cohort. The four
/// tail shaders always stay on DIRECT and cannot identify a build prefix.
pub(crate) fn preparation(hash: &str) -> bool {
    matches!(
        hash,
        "90a0692af4320129"
            | "3cf39f4495b908d0"
            | "8f9eb68d0c6dd5cf"
            | "dd24ff46af3ae6ee"
            | "e06a21f3cea46973"
            | "75bd00da58a1615c"
            | "4518151afe8c6c09"
            | "f16876929fa64f9f"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Join {
    Consumer,
    UnknownPick,
    SharedResource,
    Barrier,
    Signal,
    SubmissionEnd,
}

pub(crate) fn first_join(rt: bool, unknown: bool, shared: bool, barrier: bool) -> Option<Join> {
    if rt {
        Some(Join::Consumer)
    } else if unknown {
        Some(Join::UnknownPick)
    } else if shared {
        Some(Join::SharedResource)
    } else if barrier {
        Some(Join::Barrier)
    } else {
        None
    }
}

/// Join reason for a cross-submission `VELO_ASYNC_BLAS=1` compute flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum CrossJoinReason {
    Consumer = 0,
    UnknownPick = 1,
    SharedResource = 2,
    Barrier = 3,
    SyncOrPresent = 4,
    CompletedEarly = 5,
}

impl CrossJoinReason {
    fn as_join(self) -> Join {
        match self {
            Self::Consumer => Join::Consumer,
            Self::UnknownPick => Join::UnknownPick,
            Self::SharedResource => Join::SharedResource,
            Self::Barrier => Join::Barrier,
            Self::SyncOrPresent | Self::CompletedEarly => Join::SubmissionEnd,
        }
    }
}

/// Pure hazard classifier for a subsequent `GRAPHICS` submission when a pure
/// dynamic BLAS (`VELO_ASYNC_BLAS=1`) compute flight is still pending.
///
/// Unlike P78 (which can contain a TLAS build and joins on any `open_picks` or
/// pure texture barrier), a pure dynamic BLAS build writes only private scratch
/// and private host RTAS buffers, and reads only input vertex/index/transform
/// buffers already completed on `GRAPHICS`. Therefore it must join only on:
/// - RT consumers/writers (`rt_read || rt_write`),
/// - shaders that may write buffers (`t4_unproven_shader`) or unmodelled steps,
/// - shared resource overlap (`meet` `order || held`), or
/// - non-texture barriers / split barriers / second T4 packets / BOP writes.
pub(crate) fn cross_submit_join_reason(
    rt: bool,
    unknown: bool,
    shared: bool,
    barrier: bool,
) -> Option<CrossJoinReason> {
    if rt {
        Some(CrossJoinReason::Consumer)
    } else if unknown {
        Some(CrossJoinReason::UnknownPick)
    } else if shared {
        Some(CrossJoinReason::SharedResource)
    } else if barrier {
        Some(CrossJoinReason::Barrier)
    } else {
        None
    }
}

/// Whether a recorded `t4::Packet` whose intra-submission window is empty may
/// launch as a cross-submission Async Compute flight (`VELO_ASYNC_BLAS=1`).
///
/// Requires:
/// - `is_async_blas` (strictly pure dynamic BLAS packet under `VELO_ASYNC_BLAS=1`),
/// - `packet_at + 1 == lists_len` (no trailing work in this submission after the packet),
/// - no trailing group signal at or after `packet_at`,
/// - no host compaction or card-compare tail in this submission, and
/// - producer does not end with a bottom-of-pipe fence write.
pub(crate) fn can_launch_cross_submit(
    is_async_blas: bool,
    packet_at: usize,
    lists_length: usize,
    has_trailing_ends: bool,
    has_compaction: bool,
    has_card: bool,
    producer_ends_at_write: bool,
) -> bool {
    is_async_blas
        && packet_at.checked_add(1) == Some(lists_length)
        && !has_trailing_ends
        && !has_compaction
        && !has_card
        && !producer_ends_at_write
}

/// Whether a queued `Flight` (with host queue fence `queue_fence` and optional
/// cross-submission compute fence `t4_fence`) is ready to land on `relay_worker`.
/// Returns `false` if either fence is incomplete or reports device removal (`u64::MAX`).
pub(crate) fn flight_fence_ready(
    queue_fence: u64,
    queue_completed: u64,
    t4_fence: u64,
    t4_completed: u64,
) -> bool {
    if queue_completed == u64::MAX || queue_fence > queue_completed {
        return false;
    }
    if t4_fence > 0 && (t4_completed == u64::MAX || t4_fence > t4_completed) {
        return false;
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reject {
    Unidentified,
    QueryOrSplit,
    BuildEffects,
    Allocation,
    ComputeQueue,
    Repeated,
    EmptyWindow,
    NotDirect,
    GateWait,
    Compaction,
    ScratchCap,
    Snapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) packet: usize,
    pub(crate) join: usize,
}

impl Window {
    pub(crate) fn limit(packet: usize, runs_end: usize, ends: &[usize]) -> (usize, Join) {
        match ends
            .iter()
            .copied()
            .find(|&finish| finish > packet && finish <= runs_end)
        {
            Some(finish) => (finish, Join::Signal),
            None => (runs_end, Join::SubmissionEnd),
        }
    }

    pub(crate) fn new(packet: usize, join: usize) -> Option<Self> {
        (join > packet + 1).then_some(Self { packet, join })
    }

    pub(crate) fn shifted(self, prefix: usize) -> Self {
        Self {
            packet: self.packet + prefix,
            join: self.join + prefix,
        }
    }

    pub(crate) fn ends(self, everything: &[usize]) -> (&[usize], Vec<usize>) {
        let first = everything.partition_point(|&finish| finish <= self.packet);
        (
            &everything[..first],
            everything[first..]
                .iter()
                .map(|finish| finish - self.join)
                .collect(),
        )
    }
}

static WINDOWS: AtomicU64 = AtomicU64::new(0);
static DIRECT_BESIDE: AtomicU64 = AtomicU64::new(0);
static RING_CHECKED: AtomicU64 = AtomicU64::new(0);
static RING_MISMATCHES: AtomicU64 = AtomicU64::new(0);
static REJECTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
static JOINS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static EMPTY_WINDOW_REASONS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static CROSS_LAUNCHED: AtomicU64 = AtomicU64::new(0);
static CROSS_OVERLAPPED_WINDOWS: AtomicU64 = AtomicU64::new(0);
static CROSS_BESIDE_SUBS: AtomicU64 = AtomicU64::new(0);
static CROSS_BESIDE_LISTS: AtomicU64 = AtomicU64::new(0);
static CROSS_JOIN_REASONS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(crate) fn rejected(reason: Reject) {
    REJECTS[reason as usize].fetch_add(1, Relaxed);
}

pub(crate) fn rejected_empty_window(reason: Join) {
    REJECTS[Reject::EmptyWindow as usize].fetch_add(1, Relaxed);
    EMPTY_WINDOW_REASONS[reason as usize].fetch_add(1, Relaxed);
}

pub(crate) fn window(reason: Join, beside: usize) {
    WINDOWS.fetch_add(1, Relaxed);
    DIRECT_BESIDE.fetch_add(beside as u64, Relaxed);
    JOINS[reason as usize].fetch_add(1, Relaxed);
}

pub(crate) fn cross_launched() {
    WINDOWS.fetch_add(1, Relaxed);
    CROSS_LAUNCHED.fetch_add(1, Relaxed);
}

pub(crate) fn cross_beside(lists: usize) {
    CROSS_BESIDE_SUBS.fetch_add(1, Relaxed);
    CROSS_BESIDE_LISTS.fetch_add(lists as u64, Relaxed);
    DIRECT_BESIDE.fetch_add(lists as u64, Relaxed);
}

pub(crate) fn cross_joined(reason: CrossJoinReason, beside_subs: u64) {
    CROSS_JOIN_REASONS[reason as usize].fetch_add(1, Relaxed);
    JOINS[reason.as_join() as usize].fetch_add(1, Relaxed);
    if beside_subs > 0 || reason == CrossJoinReason::CompletedEarly {
        CROSS_OVERLAPPED_WINDOWS.fetch_add(1, Relaxed);
    }
}

#[cfg(test)]
pub(crate) fn windows_count() -> u64 {
    WINDOWS.load(Relaxed)
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CrossSnapshot {
    pub(crate) windows: u64,
    pub(crate) direct_beside: u64,
    pub(crate) cross_launched: u64,
    pub(crate) cross_overlapped: u64,
    pub(crate) cross_beside_subs: u64,
    pub(crate) cross_beside_lists: u64,
    pub(crate) cross_join_reasons: [u64; 6],
    pub(crate) empty_window_reasons: [u64; 6],
}

#[cfg(test)]
pub(crate) fn cross_snapshot() -> CrossSnapshot {
    CrossSnapshot {
        windows: WINDOWS.load(Relaxed),
        direct_beside: DIRECT_BESIDE.load(Relaxed),
        cross_launched: CROSS_LAUNCHED.load(Relaxed),
        cross_overlapped: CROSS_OVERLAPPED_WINDOWS.load(Relaxed),
        cross_beside_subs: CROSS_BESIDE_SUBS.load(Relaxed),
        cross_beside_lists: CROSS_BESIDE_LISTS.load(Relaxed),
        cross_join_reasons: CROSS_JOIN_REASONS.each_ref().map(|item| item.load(Relaxed)),
        empty_window_reasons: EMPTY_WINDOW_REASONS
            .each_ref()
            .map(|item| item.load(Relaxed)),
    }
}

#[cfg(test)]
pub(crate) fn spares_len() -> usize {
    SPARES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .len()
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GfxOrderEvent {
    T4CrossLaunch(u64),
    GfxWaitT4(u64),
    CardBeforeExecute,
}

#[cfg(test)]
static ORDER_TRACE: Mutex<Vec<GfxOrderEvent>> = Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn clear_order_trace() {
    ORDER_TRACE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
}

#[cfg(test)]
pub(crate) fn record_order_event(graphics_order_event: GfxOrderEvent) {
    ORDER_TRACE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(graphics_order_event);
}

#[cfg(test)]
pub(crate) fn order_trace() -> Vec<GfxOrderEvent> {
    ORDER_TRACE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

pub(crate) fn report() {
    if !enabled() {
        return;
    }
    let compaction = rt::compaction_rejects();
    let async_blas = async_blas::snapshot_counters();
    tracing::info!(
        t4_windows = WINDOWS.load(Relaxed),
        t4_direct_beside = DIRECT_BESIDE.load(Relaxed),
        t4_first_join_reason = ?JOINS.each_ref().map(|v| v.load(Relaxed)),
        t4_ring_checked = RING_CHECKED.load(Relaxed),
        t4_ring_check_kind = "private resource provenance and range",
        t4_ring_mismatches = RING_MISMATCHES.load(Relaxed),
        t4_rejected_reasons = ?REJECTS.each_ref().map(|v| v.load(Relaxed)),
        t4_empty_window_reasons = ?EMPTY_WINDOW_REASONS.each_ref().map(|v| v.load(Relaxed)),
        t4_cross_launched = CROSS_LAUNCHED.load(Relaxed),
        t4_cross_overlapped_windows = CROSS_OVERLAPPED_WINDOWS.load(Relaxed),
        t4_cross_beside_subs = CROSS_BESIDE_SUBS.load(Relaxed),
        t4_cross_beside_lists = CROSS_BESIDE_LISTS.load(Relaxed),
        t4_cross_join_reasons = ?CROSS_JOIN_REASONS.each_ref().map(|v| v.load(Relaxed)),
        t4_compaction_jobs_title_dynamic = compaction[0],
        t4_compaction_jobs_title_static = compaction[1],
        t4_compaction_jobs_velo_own = compaction[2],
        async_blas_eligible_batches = async_blas.eligible_batches,
        async_blas_packets_recorded = async_blas.packets_recorded,
        async_blas_builds_offloaded = async_blas.builds_offloaded,
        async_blas_nvapi_builds_offloaded = async_blas.nvapi_builds_offloaded,
        async_blas_reject_compaction = async_blas.reject_compaction,
        async_blas_reject_posts = async_blas.reject_posts,
        async_blas_reject_early_refused = async_blas.reject_early_refused,
        async_blas_reject_nvapi = async_blas.reject_nvapi,
        "P78 / async BLAS build flight counters"
    );
}

pub(crate) struct Queue {
    pub(crate) queue: ID3D12CommandQueue,
    pub(crate) fence: ID3D12Fence,
    signalled: AtomicU64,
    last_cross_fence: AtomicU64,
    compute_waited: AtomicU64,
    retired: Mutex<Vec<(u64, Arc<Packet>)>>,
}

impl Queue {
    pub(crate) fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        // SAFETY: ordinary D3D12 queue and fence creation.
        unsafe {
            let queue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: T4_COMPUTE_TYPE,
                ..Default::default()
            })?;
            let _ = nvapi::notify_out_of_band_queue(&queue, OutOfBandQueue::Ignore);
            host::name(&queue, || "T4 P78 compute queue".to_owned());
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            Ok(Self {
                queue,
                fence,
                signalled: AtomicU64::new(0),
                last_cross_fence: AtomicU64::new(0),
                compute_waited: AtomicU64::new(0),
                retired: Mutex::new(Vec::new()),
            })
        }
    }

    pub(crate) fn next_fence(&self) -> u64 {
        self.signalled.fetch_add(1, Relaxed) + 1
    }

    pub(crate) fn note_cross_fence(&self, value: u64) {
        self.last_cross_fence
            .fetch_max(value, std::sync::atomic::Ordering::Release);
    }

    /// Returns a `t4_queue.fence` value that the title `COMPUTE` queue must wait on
    /// if a cross-submission async BLAS flight is still executing on the GPU, even if
    /// `GRAPHICS` already queued its own GPU wait and cleared `t4_pending`.
    pub(crate) fn pending_for_compute_queue(&self) -> Option<u64> {
        let latest = self
            .last_cross_fence
            .load(std::sync::atomic::Ordering::Acquire);
        if latest == 0
            || self
                .compute_waited
                .load(std::sync::atomic::Ordering::Acquire)
                >= latest
        {
            return None;
        }
        let finished = self.completed_value();
        if finished != u64::MAX && finished >= latest {
            self.compute_waited
                .fetch_max(latest, std::sync::atomic::Ordering::Release);
            return None;
        }
        Some(latest)
    }

    pub(crate) fn mark_compute_waited(&self, value: u64) {
        self.compute_waited
            .fetch_max(value, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn completed_value(&self) -> u64 {
        // SAFETY: free-threaded query on a live D3D12 fence.
        unsafe { self.fence.GetCompletedValue() }
    }

    /// Holds `packet` (compute command allocator + list + scratch buffer) until
    /// `self.fence` completes `t4_fence` on the GPU, preventing premature return
    /// to `SPARES` while `self.queue` is still executing `packet.compute`.
    pub(crate) fn defer_retire(&self, t4_fence: u64, packet: Arc<Packet>) {
        let finished = self.completed_value();
        if finished != u64::MAX && finished >= t4_fence {
            drop(packet);
            self.sweep_retired();
            return;
        }
        let mut retired = self
            .retired
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        retired.push((t4_fence, packet));
    }

    /// Releases any retired cross-submission packets whose compute fence has completed.
    pub(crate) fn sweep_retired(&self) {
        let finished = self.completed_value();
        if finished == u64::MAX {
            return;
        }
        let mut prepared = Vec::new();
        {
            let mut retired = self
                .retired
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let mut i = 0;
            while i < retired.len() {
                if retired[i].0 <= finished {
                    prepared.push(retired.swap_remove(i));
                } else {
                    i += 1;
                }
            }
        }
        drop(prepared);
    }

    /// Blocks the calling CPU thread until `self.fence` reaches `target` (or device removal).
    pub(crate) fn wait_cpu(&self, target: u64) {
        let finished = self.completed_value();
        if finished == u64::MAX || finished >= target {
            self.sweep_retired();
            return;
        }
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        // SAFETY: temporary Win32 event paired with a live D3D12 fence.
        unsafe {
            if let Ok(event) = CreateEventW(None, false, false, None) {
                if self.fence.SetEventOnCompletion(target, event).is_ok() {
                    let _ = WaitForSingleObject(event, INFINITE);
                }
                let _ = CloseHandle(event);
            }
        }
        self.sweep_retired();
    }

    #[cfg(test)]
    pub(crate) fn retired_len(&self) -> usize {
        self.retired
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }
}

/// A DIRECT-produced, private post-remap TLAS instance allocation, still
/// held by the producing list. Both packet variants read these exact
/// bytes, after the remap and its UAV-to-SRV transition on DIRECT.
#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) len: u64,
}

impl Snapshot {
    fn verifies(&self, gpu: u64, total: u32) -> bool {
        // SAFETY: this is the held private buffer that DIRECT filled.
        let (base, width) = unsafe {
            (
                self.buffer.GetGPUVirtualAddress(),
                self.buffer.GetDesc().Width,
            )
        };
        verifies_snapshot(base, width, self.len, gpu, total)
    }
}

fn verifies_snapshot(base: u64, width: u64, length: u64, gpu: u64, total: u32) -> bool {
    gpu != 0 && gpu == base && u64::from(total) * 64 == length && length <= width
}

pub(crate) struct Build<'a> {
    pub(crate) desc: &'a D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    pub(crate) scratch_bytes: u64,
    pub(crate) result_bytes: u64,
    pub(crate) snapshot: Option<&'a Snapshot>,
    pub(crate) nvapi_triangles: bool,
}

struct Recording {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList4,
}

impl Recording {
    fn new(
        device: &ID3D12Device,
        category: D3D12_COMMAND_LIST_TYPE,
        label: &'static str,
    ) -> windows::core::Result<Self> {
        // SAFETY: allocator and list use the same type.
        unsafe {
            let allocator = device.CreateCommandAllocator(category)?;
            let list4: ID3D12GraphicsCommandList4 =
                device.CreateCommandList(0, category, &allocator, None)?;
            host::name(&list4, || label.to_owned());
            list4.Close()?;
            Ok(Self {
                allocator,
                list: list4,
            })
        }
    }

    fn record(
        &self,
        builds: &[Build<'_>],
        scratch: &ID3D12Resource,
        offsets: &[u64],
    ) -> Result<ID3D12CommandList, Reject> {
        let mut batch = BuildBatch::default();
        // SAFETY: this pair only returns to the pool when the producer's
        // joined fence has retired. The producer also holds every build input.
        unsafe {
            self.allocator.Reset().map_err(|_| Reject::Allocation)?;
            self.list
                .Reset(&self.allocator, None)
                .map_err(|_| Reject::Allocation)?;
            let gpu = scratch.GetGPUVirtualAddress();
            let common = D3D12_RESOURCE_STATE_COMMON;
            let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            self.list
                .ResourceBarrier(&[host::transition(scratch, common, uav)]);
            for (build, &displacement) in builds.iter().zip(offsets) {
                let descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    ScratchAccelerationStructureData: gpu + displacement,
                    ..*build.desc
                };
                let top = descriptor.Inputs.Type
                    == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL;
                if batch.push(
                    top,
                    descriptor.DestAccelerationStructureData,
                    build.result_bytes,
                    descriptor.ScratchAccelerationStructureData,
                    build.scratch_bytes,
                ) {
                    barriers::t4_order_builds(&self.list);
                }
                if build.nvapi_triangles {
                    if !nvapi::build_blas_ex(&self.list, &descriptor, None) {
                        let _ = self.list.Close();
                        return Err(Reject::BuildEffects);
                    }
                } else {
                    self.list
                        .BuildRaytracingAccelerationStructure(&descriptor, None);
                }
            }
            barriers::t4_order_builds(&self.list);
            self.list
                .ResourceBarrier(&[host::transition(scratch, uav, common)]);
            self.list.Close().map_err(|_| Reject::Allocation)?;
            self.list.cast().map_err(|_| Reject::Allocation)
        }
    }
}

struct PacketMemory {
    direct: Recording,
    compute: Recording,
    scratch: ID3D12Resource,
    cap: u64,
}

// The host device is process-wide. Pool at most 64 MiB of retired packets.
static SPARES: Mutex<Vec<PacketMemory>> = Mutex::new(Vec::new());

pub(crate) struct Packet {
    pub(crate) direct: ID3D12CommandList,
    pub(crate) compute: ID3D12CommandList,
    pub(crate) is_async_blas: bool,
    memory: Option<PacketMemory>,
}

impl Drop for Packet {
    fn drop(&mut self) {
        let mut spares = SPARES.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(memory) = self.memory.take()
            && spares.len() < 4
            && memory.cap + spares.iter().map(|spare| spare.cap).sum::<u64>() <= 64 << 20
        {
            spares.push(memory);
        }
    }
}

impl Packet {
    #[cfg(test)]
    pub(crate) fn record(host: &Host, builds: &[Build<'_>]) -> Result<Self, Reject> {
        Self::record_kind(host, builds, false)
    }

    pub(crate) fn record_kind(
        host: &Host,
        builds: &[Build<'_>],
        is_async_blas: bool,
    ) -> Result<Self, Reject> {
        host.sweep_t4_retired();
        let mut scratch_bytes = 0u64;
        let mut offsets = Vec::with_capacity(builds.len());
        for build in builds {
            offsets.push(scratch_bytes);
            let size = build
                .scratch_bytes
                .max(256)
                .checked_next_multiple_of(256)
                .ok_or(Reject::ScratchCap)?;
            scratch_bytes = scratch_bytes
                .checked_add(size)
                .filter(|&size| size <= 64 << 20)
                .ok_or(Reject::ScratchCap)?;
            let input = &build.desc.Inputs;
            if input.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL
                && input.NumDescs > 0
            {
                // SAFETY: the union contains InstanceDescs for a top-level build.
                let gpu = unsafe { input.Anonymous.InstanceDescs };
                RING_CHECKED.fetch_add(1, Relaxed);
                if !build
                    .snapshot
                    .is_some_and(|snapshot| snapshot.verifies(gpu, input.NumDescs))
                {
                    RING_MISMATCHES.fetch_add(1, Relaxed);
                    return Err(Reject::Snapshot);
                }
            }
        }
        let limit = scratch_bytes.max(256).next_power_of_two();
        let reusable = {
            let mut spares = SPARES.lock().unwrap_or_else(|error| error.into_inner());
            spares
                .iter()
                .enumerate()
                .filter(|(_, spare)| spare.cap >= limit)
                .min_by_key(|(_, spare)| spare.cap)
                .map(|(i, _)| i)
                .map(|item| spares.swap_remove(item))
        };
        let memory = match reusable {
            Some(memory) => memory,
            None => PacketMemory {
                scratch: host
                    .uav_buffer(crate::hostmem::Pool::Bind, limit)
                    .ok_or(Reject::Allocation)?,
                direct: Recording::new(
                    &host.device,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    "T4 P78 DIRECT fallback",
                )
                .map_err(|_| Reject::Allocation)?,
                compute: Recording::new(&host.device, T4_COMPUTE_TYPE, "T4 P78 RTAS builds")
                    .map_err(|_| Reject::Allocation)?,
                cap: limit,
            },
        };
        let direct = memory.direct.record(builds, &memory.scratch, &offsets)?;
        let compute = memory.compute.record(builds, &memory.scratch, &offsets)?;
        Ok(Self {
            direct,
            compute,
            is_async_blas,
            memory: Some(memory),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p78_admission_excludes_the_tail_and_partial_ids() {
        assert!(preparation("90a0692af4320129"));
        assert!(!preparation("90a0692a"));
        assert!(!preparation("72f552f4553fb5f9"));
    }

    #[test]
    fn unknown_picks_and_conservative_barriers_join() {
        assert_eq!(
            first_join(false, true, false, false),
            Some(Join::UnknownPick)
        );
        assert_eq!(first_join(false, false, false, true), Some(Join::Barrier));
        assert_eq!(first_join(true, true, true, true), Some(Join::Consumer));
        assert_eq!(
            first_join(false, false, true, false),
            Some(Join::SharedResource)
        );
        assert_eq!(first_join(false, false, false, false), None);
    }

    #[test]
    fn windows_require_beside_work_and_preserve_the_join_group() {
        assert_eq!(Window::new(4, 5), None);
        assert_eq!(Window::limit(4, 7, &[2, 7, 9]), (7, Join::Signal));
        assert_eq!(Window::limit(4, 7, &[2, 9]), (7, Join::SubmissionEnd));
        let window = Window::new(4, 7).unwrap().shifted(2);
        assert_eq!(window, Window { packet: 6, join: 9 });
        assert_eq!(window.ends(&[4, 9, 11]), (&[4][..], vec![0, 2]));
    }

    #[test]
    fn compute_packet_records_and_executes_with_its_own_allocator_and_scratch() {
        use crate::hostmem::Pool;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R32G32B32_FLOAT, DXGI_SAMPLE_DESC,
        };

        const CHILD: &str = "VELO_TEST_T4_DXR_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(
                std::env::current_exe().expect("test executable"),
            )
            .args([
                "--exact",
                "t4::tests::compute_packet_records_and_executes_with_its_own_allocator_and_scratch",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("VELO_T4_P78_BUILDS", "1")
            .status()
            .expect("DXR test child");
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
        // SAFETY: the device writes the structure passed by address.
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
        let make_result = |inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS| {
            let mut sizes = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            // SAFETY: geometry desc pointers remain live through the query.
            unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut sizes) };
            assert!(sizes.ResultDataMaxSizeInBytes > 0);
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let buffer = D3D12_RESOURCE_DESC {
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
            let mut destination: Option<ID3D12Resource> = None;
            unsafe {
                device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &buffer,
                    D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                    None,
                    &mut destination,
                )
            }
            .expect("create RTAS buffer");
            let destination = destination.expect("RTAS buffer");
            let descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: unsafe { destination.GetGPUVirtualAddress() },
                Inputs: inputs,
                ..Default::default()
            };
            (destination, descriptor, sizes)
        };
        let (vertices, payload) = host.upload_buffer(Pool::Bind, 36).expect("triangle");
        let xyz = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.];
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
        let (_blas, blas, blas_sizes) =
            make_result(D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
                NumDescs: 1,
                DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                    pGeometryDescs: &geometry,
                },
                ..Default::default()
            });
        let (source, data_words) = host.upload_buffer(Pool::Bind, 64).expect("instance source");
        let positioned = host
            .uav_buffer(Pool::Bind, 64)
            .expect("private instance buffer");
        let mut instance = [0u32; 16];
        instance[0] = 1.0f32.to_bits();
        instance[5] = 1.0f32.to_bits();
        instance[10] = 1.0f32.to_bits();
        instance[12] = 0xff << 24;
        instance[14] = blas.DestAccelerationStructureData as u32;
        instance[15] = (blas.DestAccelerationStructureData >> 32) as u32;
        let prep = host.new_list().expect("DIRECT producer");
        prep.mark_work();
        prep.note_rt_write();
        unsafe {
            std::ptr::copy_nonoverlapping(instance.as_ptr().cast::<u8>(), data_words, 64);
            let common = D3D12_RESOURCE_STATE_COMMON;
            let target = D3D12_RESOURCE_STATE_COPY_DEST;
            let readable = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
            prep.list
                .ResourceBarrier(&[crate::host::transition(&positioned, common, target)]);
            prep.list.CopyBufferRegion(&positioned, 0, &source, 0, 64);
            prep.list
                .ResourceBarrier(&[crate::host::transition(&positioned, target, readable)]);
        }
        let gpu = unsafe { positioned.GetGPUVirtualAddress() };
        let snapshot = Snapshot {
            buffer: positioned,
            len: 64,
        };
        let (_tlas, tlas, tlas_sizes) =
            make_result(D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
                NumDescs: 1,
                DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                    InstanceDescs: gpu,
                },
                ..Default::default()
            });
        let packet = Packet::record(
            host,
            &[
                Build {
                    desc: &blas,
                    scratch_bytes: blas_sizes.ScratchDataSizeInBytes,
                    result_bytes: blas_sizes.ResultDataMaxSizeInBytes,
                    snapshot: None,
                    nvapi_triangles: false,
                },
                Build {
                    desc: &tlas,
                    scratch_bytes: tlas_sizes.ScratchDataSizeInBytes,
                    result_bytes: tlas_sizes.ResultDataMaxSizeInBytes,
                    snapshot: Some(&snapshot),
                    nvapi_triangles: false,
                },
            ],
        )
        .expect("record paired BLAS/TLAS packet");
        unsafe {
            assert_eq!(packet.direct.GetType(), D3D12_COMMAND_LIST_TYPE_DIRECT);
            assert_eq!(packet.compute.GetType(), D3D12_COMMAND_LIST_TYPE_COMPUTE);
        }
        prep.set_t4_packet(packet);
        prep.close();
        let peer = host.new_list().expect("independent DIRECT list");
        let (duplicate, value) = host
            .upload_buffer(Pool::Bind, 8)
            .expect("independent copy source");
        let (observed, mapped) = host
            .shared_buffer(Pool::Bind, 8)
            .expect("independent copy destination");
        peer.mark_work();
        unsafe {
            value.cast::<u64>().write_volatile(0x71e);
            peer.list.CopyBufferRegion(&observed, 0, &duplicate, 0, 8);
        }
        peer.close();
        host.wait_for_t4_test(&[&prep, &peer]);
        assert_eq!(unsafe { mapped.cast::<u64>().read_volatile() }, 0x71e);
        assert_eq!(WINDOWS.load(Relaxed), 1);
        assert_eq!(DIRECT_BESIDE.load(Relaxed), 1);

        peer.t4_continuation();
        assert!(peer.t4_split_candidate());
        peer.t4_note_split_barrier();
        assert!(!peer.t4_split_candidate());
        host.wait_for_t4_test(&[&prep, &peer]);
        assert_eq!(WINDOWS.load(Relaxed), 1);
        assert_eq!(REJECTS[Reject::EmptyWindow as usize].load(Relaxed), 1);
        eprintln!(
            "joined one triangle BLAS and one nonempty TLAS on dedicated COMPUTE after an independent DIRECT list; conservative join used DIRECT fallback"
        );
    }

    #[test]
    fn instance_snapshot_matches_the_exact_remapped_extent() {
        assert!(verifies_snapshot(4096, 256, 128, 4096, 2));
        assert!(!verifies_snapshot(4096, 256, 128, 4096, 3));
        assert!(!verifies_snapshot(4096, 256, 128, 4096 + 64, 2));
        assert!(!verifies_snapshot(4096, 64, 128, 4096, 2));
    }

    #[test]
    fn cross_submit_launch_gate_and_negative_control_mutants() {
        // Solo / tail async_blas packet with clean submission tail is eligible.
        assert!(can_launch_cross_submit(
            true, 1, 2, false, false, false, false
        ));
        assert!(can_launch_cross_submit(
            true, 0, 1, false, false, false, false
        ));

        // Negative controls: every single guard must independently block cross-submit launch.
        assert!(!can_launch_cross_submit(
            false, 1, 2, false, false, false, false
        ));
        assert!(!can_launch_cross_submit(
            true, 1, 3, false, false, false, false
        ));
        assert!(!can_launch_cross_submit(
            true, 1, 2, true, false, false, false
        ));
        assert!(!can_launch_cross_submit(
            true, 1, 2, false, true, false, false
        ));
        assert!(!can_launch_cross_submit(
            true, 1, 2, false, false, true, false
        ));
        assert!(!can_launch_cross_submit(
            true, 1, 2, false, false, false, true
        ));
    }

    #[test]
    fn cross_submit_join_classifier_and_flight_fence_gating() {
        // Clean independent graphics submission overlaps without stalling Direct.
        assert_eq!(cross_submit_join_reason(false, false, false, false), None);
        // Precedence: Consumer > UnknownPick > SharedResource > Barrier.
        assert_eq!(
            cross_submit_join_reason(true, true, true, true),
            Some(CrossJoinReason::Consumer)
        );
        assert_eq!(
            cross_submit_join_reason(false, true, true, true),
            Some(CrossJoinReason::UnknownPick)
        );
        assert_eq!(
            cross_submit_join_reason(false, false, true, true),
            Some(CrossJoinReason::SharedResource)
        );
        assert_eq!(
            cross_submit_join_reason(false, false, false, true),
            Some(CrossJoinReason::Barrier)
        );

        // Flight landing gate must wait for BOTH graphics fence AND cross-submit t4_fence.
        assert!(flight_fence_ready(5, 5, 0, 0));
        assert!(!flight_fence_ready(5, 4, 0, 0));
        assert!(
            !flight_fence_ready(5, 5, 3, 2),
            "must not recycle producer before t4_fence completes"
        );
        assert!(flight_fence_ready(5, 5, 3, 3));
        assert!(
            !flight_fence_ready(5, u64::MAX, 3, 3),
            "device removed on graphics fence"
        );
        assert!(
            !flight_fence_ready(5, 5, 3, u64::MAX),
            "device removed on t4 fence"
        );
    }
}
