//! Sub-allocator for small CPU-visible VRAM (`GPU_UPLOAD` or verified NVAPI CVV) buffers.
//!
//! `VELO_FED_DIRECT=under16g` (and `auto`, the default) enables packing on
//! adapters with less than 16 GiB of dedicated memory that advertise D3D12
//! `GPU_UPLOAD` or have verified local-VRAM NVAPI CVV (`nvapi_cvv = on` /
//! `VELO_CVV=1` on Win10 / pre-24H2 Win11 ReBAR RTX 30/40/50). Use `1` or `all`
//! to enable it on every eligible adapter, or `0` to disable packing.
//!
//! D3D12 committed buffers are rounded up to 64 KiB by the runtime. In dense
//! scenes, the title holds 6,000+ small buffer objects (`Shadow::uploaded_copy`)
//! and write-combined taken buffers (`Shadow::owned_copy`) averaging ~2–8 KiB
//! each, wasting >350 MiB of 64 KiB alignment padding zeroes inside
//! `Pool::Copies`.
//!
//! This module packs eligible buffers (`<= MAX_SLICE`, non-readback, not in
//! the alias pool) into shared `4 MiB` `GPU_UPLOAD` (`ALLOW_UNORDERED_ACCESS`,
//! `COMMON`) slabs aligned to `ALIGN = 1536` bytes:
//!
//! - `1536 = LCM(512, 256, 16, 12, 8, 4, 2, 1)`, so every slice base offset
//!   and rounded slice length simultaneously satisfies CBV 256-byte alignment,
//!   `CopyTextureRegion` 512-byte placed footprint alignment, 12-byte
//!   `R32G32B32` typed views, and 16-byte/4-byte structured/raw views.
//! - Uploaded buffer objects (`PoolKind::Uploaded`) and taken WC buffers
//!   (`PoolKind::Taken`) use separate slab pools so different lifetimes do not
//!   interleave and pin each other's `4 MiB` slabs.
//! - Freed slices are held in a fence-gated retire queue until
//!   `host::finished() >= retired_at` before returning to their slab's free
//!   list. Reused slices are zero-initialized on the CPU (followed by
//!   `_mm_sfence()` for write-combined memory) before handover so D3D12's
//!   zero-initialized buffer invariant holds identically.
//! - A descriptor that retains only the backing resource may still address its
//!   slice after retirement. Its range stays unavailable until the resource
//!   dies. Descriptors that capture a lease can use ordinary fence retirement.
//! - Slabs with no live or retiring leases leave the pool immediately and
//!   release its resource reference outside the lock. Host memory accounting
//!   tracks the resource until all references are gone.

use crate::cardmem;
use crate::cardmem::LookState;
use crate::host::Host;
use crate::hostmem::Pool;
use crate::pager::PAGE;
use crate::perf_flags;
use std::array;
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::ffi::OsStr;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use velo_core::switch;

use windows::Win32::Graphics::Direct3D12::*;

/// Alignment of every slice base offset and length:
/// `LCM(512, 256, 16, 12, 8, 4, 2, 1) = 1536` bytes.
pub(crate) const ALIGN: u64 = 1536;

/// Size of each backing `GPU_UPLOAD` committed buffer (`4 MiB`, multiple of 64 KiB).
const SLAB_SIZE: u64 = 4 << 20;

/// Largest usable extent inside a slab that is an exact multiple of [`ALIGN`].
const USABLE: u64 = (SLAB_SIZE / ALIGN) * ALIGN;

/// Largest title buffer eligible for sub-allocation (`48 KiB = 32 * 1536`).
/// Larger buffers already achieve >= 75% efficiency in their own 64 KiB committed
/// allocation and would fragment `4 MiB` slabs.
pub(crate) const MAX_SLICE: u64 = 48 << 10;

const UNDER_16_GIB: u64 = 16 << 30;

/// Growth slack above `2 * live_slice_bytes` allowed for `directslab` backing slabs (`32 MiB`).
const SLAB_GROWTH_SLACK: u64 = 32 << 20;
/// Lower/upper bounds on total `directslab` backing VRAM (`1/16` of card budget, clamped `64..=256 MiB`).
const SLAB_CAP_MIN: u64 = 64 << 20;
const SLAB_CAP_MAX: u64 = 256 << 20;

fn slab_cap(card_budget: u64) -> u64 {
    if card_budget == 0 {
        SLAB_CAP_MAX
    } else {
        (card_budget / 16).clamp(SLAB_CAP_MIN, SLAB_CAP_MAX)
    }
}

/// Budget and fragmentation gate for creating a fresh `4 MiB` `GPU_UPLOAD` slab.
/// Refusing a new slab falls back to `ownedslab` / committed buffers tracked by `cardmem`.
fn may_grow_slab(
    live_slice_bytes: u64,
    slab_bytes: u64,
    card_budget: u64,
    over_budget: bool,
) -> bool {
    let following = slab_bytes.saturating_add(SLAB_SIZE);
    if over_budget || following > slab_cap(card_budget) {
        return false;
    }
    following
        <= live_slice_bytes
            .saturating_mul(2)
            .saturating_add(SLAB_GROWTH_SLACK)
}

// memory.rs builds page-wide views with resource and copy bases both at zero.
const _: () = assert!(MAX_SLICE < PAGE as u64);

/// Lifetime-separated pool tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PoolKind {
    Uploaded,
    Taken,
}

/// Statistics for diagnostics / logging: `[live_slabs, slab_bytes, live_slices, slice_bytes]`.
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Returns `[live_slabs, slab_bytes, live_slices, slice_bytes]`.
#[allow(dead_code)]
pub(crate) fn stats() -> [u64; 4] {
    array::from_fn(|i| STATS[i].load(Ordering::Relaxed))
}

struct FirstFillCounters {
    live_slices: AtomicU64,
    live_slice_bytes: AtomicU64,
    fills: AtomicU64,
    fill_bytes: AtomicU64,
    failed_reads: AtomicU64,
    placement_fallbacks: AtomicU64,
}

static FIRST_FILLS: FirstFillCounters = FirstFillCounters {
    live_slices: AtomicU64::new(0),
    live_slice_bytes: AtomicU64::new(0),
    fills: AtomicU64::new(0),
    fill_bytes: AtomicU64::new(0),
    failed_reads: AtomicU64::new(0),
    placement_fallbacks: AtomicU64::new(0),
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FirstFillStats {
    pub(crate) live_slices: u64,
    pub(crate) live_slice_bytes: u64,
    pub(crate) fills: u64,
    pub(crate) fill_bytes: u64,
    pub(crate) failed_reads: u64,
    pub(crate) placement_fallbacks: u64,
}

pub(crate) fn first_fill_stats() -> FirstFillStats {
    FirstFillStats {
        live_slices: FIRST_FILLS.live_slices.load(Ordering::Relaxed),
        live_slice_bytes: FIRST_FILLS.live_slice_bytes.load(Ordering::Relaxed),
        fills: FIRST_FILLS.fills.load(Ordering::Relaxed),
        fill_bytes: FIRST_FILLS.fill_bytes.load(Ordering::Relaxed),
        failed_reads: FIRST_FILLS.failed_reads.load(Ordering::Relaxed),
        placement_fallbacks: FIRST_FILLS.placement_fallbacks.load(Ordering::Relaxed),
    }
}

pub(crate) fn first_fill_fallback() {
    FIRST_FILLS
        .placement_fallbacks
        .fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn first_fill_line(phase: &str) {
    if !first_fill_on() {
        return;
    }
    let stats = first_fill_stats();
    tracing::info!(
        "rebar_uploaded phase={phase} rebar_uploaded_live={} rebar_uploaded_mib={:.6} \
         rebar_uploaded_direct_fills={} rebar_uploaded_direct_bytes={} \
         rebar_uploaded_placement_fallbacks={} failed_reads={}",
        stats.live_slices,
        crate::hostmem::mib(stats.live_slice_bytes),
        stats.fills,
        stats.fill_bytes,
        stats.placement_fallbacks,
        stats.failed_reads,
    );
}

/// Pure free-span tracker for a single slab (coalesces adjacent spans).
#[derive(Default)]
struct FreeRuns {
    /// Offset -> length, strictly disjoint and non-adjacent.
    spans: BTreeMap<u64, u64>,
    bytes: u64,
}

impl FreeRuns {
    fn take(&mut self, length: u64) -> Option<u64> {
        let (&location, &span_length) = self.spans.iter().find(|&(_, &item)| item >= length)?;
        self.spans.remove(&location);
        if span_length > length {
            self.spans.insert(location + length, span_length - length);
        }
        self.bytes -= length;
        Some(location)
    }

    fn give(&mut self, mut location: u64, mut length: u64) {
        let added = length;
        if let Some((&previous_at, &previous_length)) = self.spans.range(..location).next_back()
            && previous_at + previous_length == location
        {
            self.spans.remove(&previous_at);
            location = previous_at;
            length += previous_length;
        }
        if let Some(&next_length) = self.spans.get(&(location + length)) {
            self.spans.remove(&(location + length));
            length += next_length;
        }
        self.spans.insert(location, length);
        self.bytes += added;
    }
}

struct MappedSlab {
    buffer: ID3D12Resource,
    data: *mut u8,
    gpu: u64,
}

struct Slab<B> {
    backing: B,
    ranges: SlabRanges,
}

#[derive(Default)]
struct SlabRanges {
    /// Bytes past this offset have never been used.
    bump: u64,
    free: FreeRuns,
    live: u32,
    retiring: u32,
}

impl SlabRanges {
    fn free_bytes(&self) -> u64 {
        USABLE
            .saturating_sub(self.bump)
            .saturating_add(self.free.bytes)
    }

    fn can_fit(&self, length: u64) -> bool {
        self.bump + length <= USABLE || self.free.spans.values().any(|&span| span >= length)
    }

    fn take(&mut self, length: u64) -> Option<(u64, bool)> {
        let slice = if let Some(location) = self.free.take(length) {
            (location, true)
        } else if self.bump + length <= USABLE {
            let location = self.bump;
            self.bump += length;
            (location, false)
        } else {
            return None;
        };
        self.live += 1;
        Some(slice)
    }

    fn retire(&mut self) {
        self.live -= 1;
        self.retiring += 1;
    }

    /// Returns whether the slab is empty, once this retirement is complete.
    fn reclaim(&mut self, retired: &Retired) -> bool {
        self.retiring -= 1;
        if retired.reusable {
            self.free.give(retired.offset, retired.len);
        }
        self.live == 0 && self.retiring == 0
    }
}

// SAFETY: D3D12 resources are free-threaded; `data` is a persistent write-combined
// mapping where each live slice owns an exclusively disjoint `[offset..offset+len)`.
unsafe impl Send for MappedSlab {}

struct Retired {
    slab_id: u64,
    offset: u64,
    len: u64,
    retired_at: u64,
    reusable: bool,
}

impl Retired {
    fn ready(&self, finished: u64) -> bool {
        self.retired_at <= finished
    }
}

struct SlabPool<B> {
    next_id: u64,
    slabs: BTreeMap<u64, Slab<B>>,
    retired: VecDeque<Retired>,
}

impl<B> SlabPool<B> {
    const fn new() -> Self {
        Self {
            next_id: 1,
            slabs: BTreeMap::new(),
            retired: VecDeque::new(),
        }
    }

    fn retire(&mut self, item: Retired) {
        let slab = self.slabs.get_mut(&item.slab_id).expect("live direct slab");
        slab.ranges.retire();
        self.retired.push_back(item);
    }

    /// Drains all fence-completed retired slices back into their slabs and
    /// extracts any completely empty slabs to be dropped outside the lock.
    fn drain_retired(&mut self, finished: u64, discarded: &mut Vec<Slab<B>>) {
        if self.retired.is_empty() {
            return;
        }
        for _ in 0..self.retired.len() {
            let item = self.retired.pop_front().expect("queued direct slab slice");
            if !item.ready(finished) {
                self.retired.push_back(item);
                continue;
            }
            let empty = if let Some(slab) = self.slabs.get_mut(&item.slab_id) {
                slab.ranges.reclaim(&item)
            } else {
                false
            };
            if empty && let Some(slab) = self.slabs.remove(&item.slab_id) {
                discarded.push(slab);
            }
        }
    }
}

impl<B> SlabPool<B> {
    /// Picks the fullest existing slab that can fit `alloc_len` so sparser slabs
    /// drain and release back to WDDM instead of staying pinned by transient slices.
    fn pick_fullest_slab(&self, allocation_length: u64) -> Option<u64> {
        self.slabs
            .iter()
            .filter(|(_, slab)| {
                slab.ranges.free_bytes() >= allocation_length
                    && slab.ranges.can_fit(allocation_length)
            })
            .min_by_key(|(identifier, slab)| (slab.ranges.free_bytes(), **identifier))
            .map(|(&identifier, _)| identifier)
    }
}

impl SlabPool<MappedSlab> {
    /// Tries to allocate `alloc_len` from the fullest fitting existing slab.
    /// Returns `(slab_id, offset, buffer, data, gpu, needs_zero)`.
    fn try_take(
        &mut self,
        allocation_length: u64,
    ) -> Option<(u64, u64, ID3D12Resource, *mut u8, u64, bool)> {
        let slab_id = self.pick_fullest_slab(allocation_length)?;
        let slab = self.slabs.get_mut(&slab_id)?;
        let (displacement, needs_zero) = slab.ranges.take(allocation_length)?;
        let MappedSlab {
            buffer,
            data: payload,
            gpu,
        } = &slab.backing;
        Some((
            slab_id,
            displacement,
            buffer.clone(),
            *payload,
            *gpu + displacement,
            needs_zero,
        ))
    }
}

fn release_slabs(slabs: Vec<Slab<MappedSlab>>) {
    let total = slabs.len() as u64;
    if total != 0 {
        STATS[0].fetch_sub(total, Ordering::Relaxed);
        STATS[1].fetch_sub(total * SLAB_SIZE, Ordering::Relaxed);
        drop(slabs);
    }
}

static UPLOADED: Mutex<SlabPool<MappedSlab>> = Mutex::new(SlabPool::new());
static TAKEN: Mutex<SlabPool<MappedSlab>> = Mutex::new(SlabPool::new());

fn pool_for(category: PoolKind) -> &'static Mutex<SlabPool<MappedSlab>> {
    match category {
        PoolKind::Uploaded => &UPLOADED,
        PoolKind::Taken => &TAKEN,
    }
}

/// Owned lease for a slice inside a `DirectSlab`. When dropped, retires the
/// slice behind the latest started submission so no in-flight GPU work can
/// alias the memory before reuse.
pub(crate) struct DirectLease {
    kind: PoolKind,
    slab_id: u64,
    offset: u64,
    alloc_len: u64,
    pub(crate) rebar: bool,
    /// A descriptor observed the address without keeping this lease.
    exported: AtomicBool,
}

impl DirectLease {
    fn retire(&self, retired_at: u64) {
        STATS[2].fetch_sub(1, Ordering::Relaxed);
        STATS[3].fetch_sub(self.alloc_len, Ordering::Relaxed);
        if self.rebar {
            FIRST_FILLS.live_slices.fetch_sub(1, Ordering::Relaxed);
            FIRST_FILLS
                .live_slice_bytes
                .fetch_sub(self.alloc_len, Ordering::Relaxed);
        }
        let mut pool = pool_for(self.kind)
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pool.retire(Retired {
            slab_id: self.slab_id,
            offset: self.offset,
            len: self.alloc_len,
            retired_at,
            reusable: !self.exported.load(Ordering::Relaxed),
        });
    }
}

impl Drop for DirectLease {
    fn drop(&mut self) {
        // Always retire behind the NEXT submission (`started() + 1`): a lease
        // dropped while a command list is still being recorded (before
        // `Host::submit` increments `started()`) would otherwise see
        // `retired_at <= finished` and immediately free memory still referenced
        // by an unsubmitted command list.
        self.retire(crate::host::started().saturating_add(1));
    }
}

/// Result of a successful sub-allocation from [`alloc`].
pub(crate) struct DirectAlloc {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) gpu: u64,
    pub(crate) base_offset: u64,
    pub(crate) alloc_len: u64,
    pub(crate) lease: Arc<DirectLease>,
    pub(crate) first: Option<FirstFill>,
}

pub(crate) struct FirstFill {
    dst: *mut u8,
    len: usize,
    _lease: Arc<DirectLease>,
}

impl FirstFill {
    pub(crate) fn write(self, read: impl FnOnce(&mut [u8]) -> bool) -> bool {
        let succeeded = unsafe { fill_wc(self.dst, self.len, read) };
        FIRST_FILLS.fills.fetch_add(1, Ordering::Relaxed);
        FIRST_FILLS
            .fill_bytes
            .fetch_add(self.len as u64, Ordering::Relaxed);
        if !succeeded {
            FIRST_FILLS.failed_reads.fetch_add(1, Ordering::Relaxed);
        }
        succeeded
    }
}

unsafe fn fill_wc(target: *mut u8, length: usize, read: impl FnOnce(&mut [u8]) -> bool) -> bool {
    let into = unsafe { slice::from_raw_parts_mut(target, length) };
    let succeeded = read(into);
    if !succeeded {
        into.fill(0);
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        std::arch::x86_64::_mm_sfence()
    };
    succeeded
}

// A staged descriptor can outlive its Shadow. Capture the exact lease used
// to form the GPU address, even if resolving the view again finds a new copy.
thread_local! {
    static VIEW_LEASE: RefCell<Option<Option<Arc<DirectLease>>>> = const { RefCell::new(None) };
}

struct ViewLeaseScope(Option<Option<Arc<DirectLease>>>);

impl Drop for ViewLeaseScope {
    fn drop(&mut self) {
        VIEW_LEASE.replace(self.0.take());
    }
}

pub(crate) fn capture_view_lease<R>(make: impl FnOnce() -> R) -> (R, Option<Arc<DirectLease>>) {
    // A known adapter on which slabs cannot be allocated needs no capture.
    if crate::host::host_if_initialized().is_some_and(|host| !capture_enabled(host)) {
        return (make(), None);
    }
    let _scope = ViewLeaseScope(VIEW_LEASE.replace(Some(None)));
    let result = make();
    (result, VIEW_LEASE.take().flatten())
}

pub(crate) fn note_view_lease(lease: &Arc<DirectLease>) {
    VIEW_LEASE.with_borrow_mut(|capture| {
        if let Some(retained) = capture {
            if let Some(retained) = retained {
                assert!(
                    Arc::ptr_eq(retained, lease),
                    "a buffer descriptor refers to one direct slab slice"
                );
            } else {
                *retained = Some(lease.clone());
            }
        } else {
            // A title heap slot can keep the backing buffer and its old
            // address after the Shadow goes away. Reserve the range for
            // the life of that resource. The caller's Arc ensures this store
            // is visible when the final release drops the lease.
            lease.exported.store(true, Ordering::Relaxed);
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Policy {
    Off,
    Under16Gib,
    All,
}

impl Policy {
    fn parse(value: Option<&OsStr>) -> Self {
        match switch::word_in(
            "VELO_FED_DIRECT",
            value,
            &[
                "0", "off", "false", "no", "under16g", "auto", "1", "on", "true", "yes", "all",
            ],
        ) {
            Some("0" | "off" | "false" | "no") => Self::Off,
            Some("1" | "on" | "true" | "yes" | "all") => Self::All,
            _ => Self::Under16Gib,
        }
    }

    fn enabled_for(
        self,
        dedicated: Option<u64>,
        gpu_upload_supported: impl FnOnce() -> bool,
    ) -> bool {
        let allowed = match self {
            Self::Off => false,
            Self::Under16Gib => dedicated.is_some_and(|raw_bytes| raw_bytes < UNDER_16_GIB),
            Self::All => true,
        };
        allowed && gpu_upload_supported()
    }
}

fn enabled(host: &Host) -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let policy = Policy::parse(env::var_os("VELO_FED_DIRECT").as_deref());
        let dedicated = (policy == Policy::Under16Gib)
            .then(|| host.dedicated_video_memory())
            .flatten();
        policy.enabled_for(dedicated, || gpu_upload(host))
    })
}

fn first_fill_active(host: &Host) -> bool {
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    *ACTIVE.get_or_init(|| {
        let flag = perf_flags::rebar_uploaded();
        let native_gpu_upload = host.native_gpu_upload();
        let active = flag && native_gpu_upload;
        tracing::info!(
            active,
            flag,
            native_gpu_upload,
            "rebar uploaded: direct GPU_UPLOAD first fills (VELO_REBAR_UPLOADED)"
        );
        active
    })
}

pub(crate) fn first_fill_on() -> bool {
    crate::host::host_if_initialized().is_some_and(first_fill_active)
}

fn capture_enabled(host: &Host) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled(host) || first_fill_active(host))
}

pub(crate) fn alloc_rebar(length: u64) -> Option<DirectAlloc> {
    let allocation_length = slice_len(length)?;
    let host = crate::host::host()?;
    if length == 0 || !first_fill_active(host) || cardmem::look_state() == LookState::PastBudget {
        return None;
    }
    alloc_slice(host, PoolKind::Uploaded, allocation_length, Some(length))
}

/// Rounded slice length for a title buffer of `len` bytes, or `None` if it
/// exceeds [`MAX_SLICE`] and should use a standalone buffer.
#[inline]
pub(crate) fn slice_len(length: u64) -> Option<u64> {
    if length > MAX_SLICE {
        return None;
    }
    Some(length.max(1).next_multiple_of(ALIGN))
}

/// Sub-allocates a zero-initialized CPU-visible VRAM slice for a small title
/// buffer (`len <= MAX_SLICE`). Returns `None` for readback or oversized buffers,
/// when the policy or the adapter's `GPU_UPLOAD` support excludes packing, or
/// when allocation fails.
pub(crate) fn alloc(category: PoolKind, length: u64, readback: bool) -> Option<DirectAlloc> {
    let allocation_length = eligible_slice(length, readback)?;
    let host = crate::host::host()?;
    if !enabled(host) {
        return None;
    }
    alloc_slice(host, category, allocation_length, None)
}

fn eligible_slice(length: u64, readback: bool) -> Option<u64> {
    (!readback).then(|| slice_len(length)).flatten()
}

#[inline]
fn card_mapped_supported(d3d12_gpu_upload: bool, verified_cvv_local_vram: bool) -> bool {
    d3d12_gpu_upload || verified_cvv_local_vram
}

fn d3d12_gpu_upload_only(host: &Host) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
    // SAFETY: the device writes a feature record of the supplied type and size.
    let requested = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS16,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    requested.is_ok() && options.GPUUploadHeapSupported.as_bool()
}

fn gpu_upload(host: &Host) -> bool {
    let d3d12 = d3d12_gpu_upload_only(host);
    card_mapped_supported(d3d12, d3d12 || host.verified_cvv_local_vram())
}

fn alloc_slice(
    host: &Host,
    category: PoolKind,
    allocation_length: u64,
    first_length: Option<u64>,
) -> Option<DirectAlloc> {
    let finished = crate::host::finished();
    let mut discarded = Vec::new();
    let hit = {
        let mut pool = pool_for(category)
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pool.drain_retired(finished, &mut discarded);
        pool.try_take(allocation_length)
    };
    release_slabs(discarded);

    let (slab_id, displacement, buffer, slab_data, gpu, needs_zero) = match hit {
        Some(this_hit) => this_hit,
        None => {
            let figures = cardmem::figures_readonly(false);
            let card_budget = figures.map_or(0, |this_figures| this_figures.budget);
            let over_budget = cardmem::look_state() == LookState::PastBudget
                || figures.is_some_and(|this_figures| {
                    this_figures.budget != 0
                        && this_figures.used.saturating_add(SLAB_SIZE) > this_figures.target()
                });
            if !may_grow_slab(
                STATS[3].load(Ordering::Relaxed),
                STATS[1].load(Ordering::Relaxed),
                card_budget,
                over_budget,
            ) {
                return None;
            }
            // Allocate a fresh 4 MiB GPU_UPLOAD buffer outside the pool lock.
            let (buf, payload) = host.card_mapped_buffer_as(Pool::Copies, SLAB_SIZE, true)?;
            if payload.is_null() {
                return None;
            }
            crate::host::name(&buf, || match category {
                PoolKind::Uploaded => "direct slab: uploaded buffer objects (4 MiB)".into(),
                PoolKind::Taken => "direct slab: taken WC buffers (4 MiB)".into(),
            });
            // SAFETY: a live buffer.
            let base_gpu = unsafe { buf.GetGPUVirtualAddress() };
            let mut pool = pool_for(category)
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let slab_id = pool.next_id;
            pool.next_id += 1;
            let result_buffer = buf.clone();
            pool.slabs.insert(
                slab_id,
                Slab {
                    backing: MappedSlab {
                        buffer: buf,
                        data: payload,
                        gpu: base_gpu,
                    },
                    ranges: SlabRanges {
                        bump: allocation_length,
                        live: 1,
                        ..SlabRanges::default()
                    },
                },
            );
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[1].fetch_add(SLAB_SIZE, Ordering::Relaxed);
            (slab_id, 0, result_buffer, payload, base_gpu, false)
        }
    };

    // SAFETY: `offset + alloc_len <= USABLE <= SLAB_SIZE`; the slice is
    // exclusively owned by this `DirectAlloc` (either fresh from bump or
    // reclaimed only after `finished >= retired_at`).
    if needs_zero {
        let slice_pointer = unsafe { slab_data.add(displacement as usize) };
        // SAFETY: exclusively owned write-combined slice; flush WC buffers so
        // the GPU observes zeroes before any shader reads tail padding or
        // untouched bytes.
        unsafe { zero_slice(slice_pointer, allocation_length as usize) };
    }

    STATS[2].fetch_add(1, Ordering::Relaxed);
    STATS[3].fetch_add(allocation_length, Ordering::Relaxed);

    let rebar = first_length.is_some();
    if rebar {
        FIRST_FILLS.live_slices.fetch_add(1, Ordering::Relaxed);
        FIRST_FILLS
            .live_slice_bytes
            .fetch_add(allocation_length, Ordering::Relaxed);
    }
    let lease = Arc::new(DirectLease {
        kind: category,
        slab_id,
        offset: displacement,
        alloc_len: allocation_length,
        rebar,
        exported: AtomicBool::new(false),
    });
    let first = match first_length {
        Some(length) => {
            if category != PoolKind::Uploaded
                || length > allocation_length
                || displacement.checked_add(allocation_length)? > USABLE
            {
                return None;
            }
            let dst = unsafe { slab_data.add(displacement as usize) };
            Some(FirstFill {
                dst,
                len: length as usize,
                _lease: lease.clone(),
            })
        }
        None => None,
    };
    Some(DirectAlloc {
        buffer,
        gpu,
        base_offset: displacement,
        alloc_len: allocation_length,
        lease,
        first,
    })
}

/// SAFETY: the caller owns `len` writable bytes at `data`, with no pending GPU access.
unsafe fn zero_slice(payload: *mut u8, length: usize) {
    // SAFETY: by the contract. The fence flushes the write-combined mapping.
    unsafe {
        ptr::write_bytes(payload, 0, length);
        #[cfg(target_arch = "x86_64")]
        std::arch::x86_64::_mm_sfence();
    }
}

/// Reclaims fence-completed retired slices and drops completely empty `4 MiB`
/// slabs across both pools (called periodically from submission trim).
pub(crate) fn reclaim() -> u64 {
    let finished = crate::host::finished();
    let mut discarded = Vec::new();
    for category in [PoolKind::Uploaded, PoolKind::Taken] {
        if let Ok(mut pool) = pool_for(category).try_lock() {
            pool.drain_retired(finished, &mut discarded);
        }
    }
    let raw_bytes = discarded.len() as u64 * SLAB_SIZE;
    release_slabs(discarded);
    raw_bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Host;
    use crate::hostmem::Pool;
    use std::ptr;
    use std::slice;

    #[test]
    fn alignment_satisfies_all_d3d12_view_and_footprint_requirements() {
        for request in [512u64, 256, 16, 12, 8, 4, 2, 1] {
            assert_eq!(ALIGN % request, 0, "ALIGN={ALIGN} must divide {request}");
        }
        assert_eq!(MAX_SLICE % ALIGN, 0);
        assert_eq!(USABLE % ALIGN, 0);
        assert!(USABLE <= SLAB_SIZE);
        assert!(SLAB_SIZE - USABLE < ALIGN);
    }

    #[test]
    fn slice_len_rounds_up_and_rejects_oversized_buffers() {
        assert_eq!(slice_len(0), Some(ALIGN));
        assert_eq!(slice_len(1), Some(ALIGN));
        assert_eq!(slice_len(ALIGN), Some(ALIGN));
        assert_eq!(slice_len(ALIGN + 1), Some(2 * ALIGN));
        assert_eq!(slice_len(MAX_SLICE), Some(MAX_SLICE));
        assert_eq!(slice_len(MAX_SLICE + 1), None);
    }

    #[test]
    fn a_slab_packs_max_sized_slices_and_small_slices_to_its_usable_end() {
        assert_eq!(SLAB_SIZE, 4 << 20);
        assert_eq!(ALIGN, 1536);
        assert_eq!(MAX_SLICE, 48 << 10);

        let mut spans = SlabRanges::default();
        for index in 0..85 {
            assert_eq!(spans.take(MAX_SLICE), Some((index * MAX_SLICE, false)));
        }
        assert_eq!(spans.take(MAX_SLICE), None);
        for index in 0..10 {
            assert_eq!(
                spans.take(ALIGN),
                Some((85 * MAX_SLICE + index * ALIGN, false))
            );
        }
        assert_eq!(spans.bump, USABLE);
        assert_eq!(spans.take(ALIGN), None);
    }

    #[test]
    fn free_runs_coalesce_left_right_and_both_neighbors() {
        let mut free_runs = FreeRuns::default();
        // Give three adjacent spans out of order: left, right, middle.
        free_runs.give(0, ALIGN);
        free_runs.give(2 * ALIGN, ALIGN);
        assert_eq!(free_runs.spans.len(), 2);
        assert_eq!(free_runs.bytes, 2 * ALIGN);

        free_runs.give(ALIGN, ALIGN);
        assert_eq!(free_runs.spans.len(), 1);
        assert_eq!(free_runs.spans.get(&0), Some(&(3 * ALIGN)));
        assert_eq!(free_runs.bytes, 3 * ALIGN);

        // Take a 2-unit slice and verify remainder.
        assert_eq!(free_runs.take(2 * ALIGN), Some(0));
        assert_eq!(free_runs.spans.len(), 1);
        assert_eq!(free_runs.spans.get(&(2 * ALIGN)), Some(&ALIGN));
        assert_eq!(free_runs.bytes, ALIGN);

        // Take the final unit.
        assert_eq!(free_runs.take(ALIGN), Some(2 * ALIGN));
        assert!(free_runs.spans.is_empty());
        assert_eq!(free_runs.bytes, 0);
        assert_eq!(free_runs.take(ALIGN), None);
    }
    #[test]
    fn readback_and_large_copies_do_not_take_a_slice() {
        assert_eq!(eligible_slice(MAX_SLICE, false), Some(MAX_SLICE));
        assert_eq!(eligible_slice(MAX_SLICE, true), None);
        assert_eq!(eligible_slice(MAX_SLICE + 1, false), None);
    }

    #[test]
    fn slab_pool_reuses_a_slice_only_after_its_fence() {
        let mut pool = SlabPool::new();
        let mut discarded = Vec::new();
        let mut spans = SlabRanges::default();
        assert_eq!(spans.take(ALIGN), Some((0, false)));
        assert_eq!(spans.take(ALIGN), Some((ALIGN, false)));
        pool.slabs.insert(
            1,
            Slab {
                backing: (),
                ranges: spans,
            },
        );

        pool.retire(Retired {
            slab_id: 1,
            offset: 0,
            len: ALIGN,
            retired_at: 4,
            reusable: true,
        });
        pool.drain_retired(3, &mut discarded);
        assert!(discarded.is_empty());
        assert_eq!(
            pool.slabs.get_mut(&1).unwrap().ranges.take(ALIGN),
            Some((2 * ALIGN, false))
        );

        pool.drain_retired(4, &mut discarded);
        assert!(discarded.is_empty());
        assert_eq!(
            pool.slabs.get_mut(&1).unwrap().ranges.take(ALIGN),
            Some((0, true))
        );
    }

    #[test]
    fn slab_pool_keeps_no_idle_slabs_after_draining_the_last_fence() {
        let mut pool = SlabPool::new();
        let mut discarded = Vec::new();

        for slab_id in 1..=8 {
            let mut spans = SlabRanges::default();
            assert_eq!(spans.take(ALIGN), Some((0, false)));
            assert_eq!(spans.take(ALIGN), Some((ALIGN, false)));
            pool.slabs.insert(
                slab_id,
                Slab {
                    backing: slab_id,
                    ranges: spans,
                },
            );
            // Retirements can be queued out of fence order.
            pool.retire(Retired {
                slab_id,
                offset: 0,
                len: ALIGN,
                retired_at: 9,
                reusable: true,
            });
            pool.retire(Retired {
                slab_id,
                offset: ALIGN,
                len: ALIGN,
                retired_at: 7,
                reusable: true,
            });
        }

        pool.drain_retired(6, &mut discarded);
        assert_eq!(pool.retired.len(), 16);
        assert!(discarded.is_empty());
        pool.drain_retired(7, &mut discarded);
        assert_eq!(pool.retired.len(), 8);
        assert_eq!(pool.slabs.len(), 8);
        assert!(discarded.is_empty());

        pool.drain_retired(9, &mut discarded);
        assert!(pool.retired.is_empty());
        assert!(pool.slabs.is_empty());
        assert!(discarded.iter().map(|slab| slab.backing).eq(1..=8));
    }

    #[test]
    fn may_grow_slab_caps_total_vram_and_blocks_over_budget_growth() {
        let gib = 1u64 << 30;
        assert_eq!(slab_cap(0), SLAB_CAP_MAX);
        assert_eq!(slab_cap(8 * gib), 256 << 20);
        assert_eq!(slab_cap(16 * gib), 256 << 20);
        assert_eq!(slab_cap(512 << 20), SLAB_CAP_MIN);

        // Fresh pool under budget is allowed up to SLAB_GROWTH_SLACK.
        assert!(may_grow_slab(0, 0, 12 * gib, false));
        assert!(may_grow_slab(
            0,
            SLAB_GROWTH_SLACK - SLAB_SIZE,
            12 * gib,
            false
        ));
        // Past 2 * live + slack is refused (prevents fragmentation/leak runaway).
        assert!(!may_grow_slab(0, SLAB_GROWTH_SLACK, 12 * gib, false));
        assert!(may_grow_slab(16 << 20, 60 << 20, 12 * gib, false));
        assert!(!may_grow_slab(16 << 20, 64 << 20, 12 * gib, false));
        // Over budget always refuses new 4 MiB slabs.
        assert!(!may_grow_slab(64 << 20, 4 << 20, 12 * gib, true));
        // Hard cap stops growth even with huge live slice bytes.
        assert!(!may_grow_slab(512 << 20, SLAB_CAP_MAX, 16 * gib, false));
    }

    #[test]
    fn capture_view_lease_retains_reusability_and_fullest_slab_drains_sparse() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::capture_view_lease_retains_reusability_and_fullest_slab_drains_sparse"
            ),
            None,
            &[("VELO_REBAR_UPLOADED", Some("1"))],
            || {
                let lease = Arc::new(DirectLease {
                    kind: PoolKind::Uploaded,
                    slab_id: 999_999,
                    offset: 0,
                    alloc_len: ALIGN,
                    rebar: false,
                    exported: AtomicBool::new(false),
                });
                let ((), captured) = capture_view_lease(|| note_view_lease(&lease));
                let captured =
                    captured.expect("capture_view_lease must capture the exact DirectLease");
                assert!(Arc::ptr_eq(&captured, &lease));
                assert!(
                    !lease.exported.load(Ordering::Relaxed),
                    "captured view lease must NOT mark slice exported"
                );
                // Avoid touching global UPLOADED pool on Drop in this unit test by forgetting synthetic test lease.
                std::mem::forget(captured);
                std::mem::forget(lease);

                let mut pool = SlabPool::<()>::new();
                pool.slabs.insert(
                    1,
                    Slab {
                        backing: (),
                        ranges: SlabRanges::default(),
                    },
                );
                pool.slabs.insert(
                    2,
                    Slab {
                        backing: (),
                        ranges: SlabRanges::default(),
                    },
                );
                // Slab 1 has 1 slice (sparse), slab 2 has 4 slices (fuller): next pick must prefer slab 2.
                let _ = pool.slabs.get_mut(&1).unwrap().ranges.take(ALIGN).unwrap();
                for _ in 0..4 {
                    let _ = pool.slabs.get_mut(&2).unwrap().ranges.take(ALIGN).unwrap();
                }
                assert_eq!(pool.pick_fullest_slab(ALIGN), Some(2));
            },
        );
    }

    #[test]
    fn a_range_used_by_a_resource_only_descriptor_is_never_reused() {
        let mut pool = SlabPool::new();
        let mut discarded = Vec::new();
        let mut spans = SlabRanges::default();
        assert_eq!(spans.take(ALIGN), Some((0, false)));
        assert_eq!(spans.take(ALIGN), Some((ALIGN, false)));
        assert_eq!(spans.take(ALIGN), Some((2 * ALIGN, false)));
        pool.slabs.insert(
            1,
            Slab {
                backing: (),
                ranges: spans,
            },
        );

        pool.retire(Retired {
            slab_id: 1,
            offset: ALIGN,
            len: ALIGN,
            retired_at: 4,
            reusable: false,
        });
        pool.retire(Retired {
            slab_id: 1,
            offset: 2 * ALIGN,
            len: ALIGN,
            retired_at: 4,
            reusable: true,
        });
        pool.drain_retired(4, &mut discarded);
        assert!(discarded.is_empty());

        let spans = &mut pool.slabs.get_mut(&1).unwrap().ranges;
        assert_eq!(spans.take(ALIGN), Some((2 * ALIGN, true)));
        assert_eq!(spans.take(ALIGN), Some((3 * ALIGN, false)));
        for displacement in [0, 2 * ALIGN, 3 * ALIGN] {
            pool.retire(Retired {
                slab_id: 1,
                offset: displacement,
                len: ALIGN,
                retired_at: 5,
                reusable: true,
            });
        }
        pool.drain_retired(5, &mut discarded);
        assert_eq!(discarded.len(), 1);
        assert!(pool.slabs.is_empty());
    }

    #[test]
    fn zeroing_a_reused_slice_preserves_its_neighbors() {
        let mut raw_bytes = [0xA5u8; 3 * ALIGN as usize];
        let begin = ALIGN as usize;
        // SAFETY: this slice is private to the test.
        unsafe { zero_slice(raw_bytes[begin..].as_mut_ptr(), begin) };
        assert!(raw_bytes[..begin].iter().all(|&value| value == 0xA5));
        assert!(raw_bytes[begin..2 * begin].iter().all(|&value| value == 0));
        assert!(raw_bytes[2 * begin..].iter().all(|&value| value == 0xA5));
    }

    #[test]
    fn policy_matrix_ignores_alias_sharing_and_requires_gpu_upload() {
        for (share, value) in [(false, "0"), (true, "1")] {
            crate::cardmem::isolated_gpu_test_env(
                concat!(
                    module_path!(),
                    "::policy_matrix_ignores_alias_sharing_and_requires_gpu_upload"
                ),
                None,
                &[("VELO_ALIAS_SHARE", Some(value))],
                || {
                    // Both the parent and its child enter the loop. The child
                    // runs the matrix for the share setting inherited at launch.
                    if std::env::var("VELO_ALIAS_SHARE").as_deref() != Ok(value) {
                        return;
                    }
                    assert_eq!(crate::cardmem::share_pool(), share);
                    let modes = [
                        (Some("0"), [false; 6]),
                        (Some("off"), [false; 6]),
                        (Some("1"), [true; 6]),
                        (Some("on"), [true; 6]),
                        (Some("all"), [true; 6]),
                        (Some(" UnDeR16G "), [true, true, true, false, false, false]),
                        (Some("auto"), [true, true, true, false, false, false]),
                        (None, [true, true, true, false, false, false]),
                    ];
                    for (chosen_mode, enabled) in modes {
                        let policy = Policy::parse(chosen_mode.map(OsStr::new));
                        for (gib, when_supported) in [6, 8, 12, 16, 24, 32].into_iter().zip(enabled)
                        {
                            for supported in [false, true] {
                                assert_eq!(
                                    policy.enabled_for(Some(gib << 30), || supported),
                                    supported && when_supported,
                                    "{chosen_mode:?}, {gib} GiB, alias sharing {share}, GPU_UPLOAD {supported}",
                                );
                            }
                        }
                    }
                },
            );
        }
    }

    #[test]
    fn policy_parses_aliases_and_applies_the_exact_vram_cutoff() {
        for data_word in [" 0 ", " OFF ", " FaLsE ", " nO "] {
            assert_eq!(Policy::parse(Some(OsStr::new(data_word))), Policy::Off);
        }
        for data_word in [" 1 ", " ON ", " TrUe ", " YeS ", " ALL "] {
            assert_eq!(Policy::parse(Some(OsStr::new(data_word))), Policy::All);
        }
        assert_eq!(Policy::parse(None), Policy::Under16Gib);
        for data_word in [" UnDeR16G ", " AuTo ", " "] {
            assert_eq!(
                Policy::parse(Some(OsStr::new(data_word))),
                Policy::Under16Gib
            );
        }
        let default_policy = Policy::parse(None);
        for gib in [8u64, 12] {
            assert!(
                default_policy.enabled_for(Some(gib << 30), || true),
                "{gib} GiB should default on"
            );
        }
        for gib in [16u64, 24, 32] {
            assert!(
                !default_policy.enabled_for(Some(gib << 30), || true),
                "{gib} GiB should default off"
            );
        }
        let capped = Policy::Under16Gib;
        assert!(capped.enabled_for(Some(UNDER_16_GIB - 1), || true));
        assert!(!capped.enabled_for(Some(UNDER_16_GIB), || true));
        assert!(!capped.enabled_for(None, || true));
        assert!(Policy::All.enabled_for(None, || true));
    }

    #[test]
    fn verified_cvv_local_vram_unlocks_directslab_without_d3d12_gpu_upload() {
        let under16 = Policy::Under16Gib;
        // Win10 / pre-24H2 Win11 ReBAR 8/10/12 GiB RTX 30/40/50: GPU_UPLOAD=false, verified CVV=true -> enabled!
        for gib in [8u64, 10, 12] {
            assert!(
                under16.enabled_for(Some(gib << 30), || card_mapped_supported(false, true)),
                "{gib} GiB verified CVV should unlock directslab"
            );
            // Sysmem-demoted or unverified CVV stays disabled!
            assert!(
                !under16.enabled_for(Some(gib << 30), || card_mapped_supported(false, false)),
                "{gib} GiB unverified CVV must not unlock directslab"
            );
        }
        // >= 16 GiB stays off under default Under16Gib policy even with verified CVV, unless VELO_FED_DIRECT=1.
        assert!(!under16.enabled_for(Some(16 << 30), || card_mapped_supported(false, true)));
        assert!(Policy::All.enabled_for(Some(16 << 30), || card_mapped_supported(false, true)));
    }

    #[test]
    fn unsupported_adapter_leaves_eligible_copies_to_the_caller() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::unsupported_adapter_leaves_eligible_copies_to_the_caller"
            ),
            Some("32768"),
            &[
                ("VELO_FED_DIRECT", Some("1")),
                ("VELO_ALIAS_SHARE", Some("1")),
            ],
            || {
                let Some(host) = crate::host::host() else {
                    return;
                };
                if gpu_upload(host) {
                    return;
                }
                for category in [PoolKind::Taken, PoolKind::Uploaded] {
                    assert!(alloc(category, MAX_SLICE, false).is_none());
                }
                assert_eq!(stats(), [0; 4]);
            },
        );
    }

    #[test]
    fn first_fill_only_writes_payload_and_zeros_faulted_reads() {
        let mut memory = vec![0x91; ALIGN as usize * 3];
        let begin = ALIGN as usize;
        let length = begin - 5;
        memory[begin..2 * begin].fill(0);
        unsafe {
            let pointer = memory.as_mut_ptr().add(begin);
            assert!(fill_wc(pointer, length, |target| {
                target.fill(0x42);
                true
            }));
            assert!(
                memory[begin..begin + length]
                    .iter()
                    .all(|&item| item == 0x42)
            );
            assert!(
                memory[begin + length..2 * begin]
                    .iter()
                    .all(|&item| item == 0)
            );
            assert!(!fill_wc(pointer, length, |target| {
                target[0] = 1;
                false
            }));
        }
        assert!(memory[begin..2 * begin].iter().all(|&item| item == 0));
        assert!(
            memory[..begin]
                .iter()
                .chain(&memory[2 * begin..])
                .all(|&item| item == 0x91)
        );
    }

    #[test]
    #[ignore = "requires a D3D12 adapter with GPU_UPLOAD support"]
    fn uploaded_native_first_fill_and_view_retirement_on_large_adapter() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::uploaded_native_first_fill_and_view_retirement_on_large_adapter"
            ),
            Some("32768"),
            &[
                ("VELO_REBAR_UPLOADED", Some("1")),
                ("VELO_FED_DIRECT", Some("0")),
            ],
            || {
                let host = crate::host::host().expect("D3D12 host");
                assert!(alloc(PoolKind::Taken, ALIGN, false).is_none());
                assert!(alloc(PoolKind::Uploaded, ALIGN, false).is_none());
                assert!(host.native_gpu_upload());
                let anchor = alloc_rebar(ALIGN).unwrap();
                let mut slice = alloc_rebar(ALIGN - 7).unwrap();
                assert_eq!(slice.base_offset, ALIGN);
                assert!(slice.lease.rebar);
                let mut props = D3D12_HEAP_PROPERTIES::default();
                unsafe { slice.buffer.GetHeapProperties(Some(&mut props), None) }.unwrap();
                assert_eq!(props.Type, D3D12_HEAP_TYPE_GPU_UPLOAD);
                assert_eq!(
                    first_fill_stats(),
                    FirstFillStats {
                        live_slices: 2,
                        live_slice_bytes: 2 * ALIGN,
                        ..FirstFillStats::default()
                    }
                );
                assert!(slice.first.take().unwrap().write(|target| {
                    target.fill(0x53);
                    true
                }));
                assert_eq!(
                    first_fill_stats(),
                    FirstFillStats {
                        live_slices: 2,
                        live_slice_bytes: 2 * ALIGN,
                        fills: 1,
                        fill_bytes: ALIGN - 7,
                        ..FirstFillStats::default()
                    }
                );
                gpu_reads_payload_then_zeros(host, &slice, 0x53, ALIGN - 7);
                let (_, retained) = capture_view_lease(|| note_view_lease(&slice.lease));
                assert!(retained.is_some());
                drop(slice);
                finish_submission(host);
                let following = alloc_rebar(ALIGN).unwrap();
                assert_ne!(following.base_offset, ALIGN);
                drop(retained);
                finish_submission(host);
                let reused = alloc_rebar(ALIGN).unwrap();
                assert_eq!(reused.base_offset, ALIGN);
                gpu_reads_pattern(host, &reused, 0);
                drop((anchor, following, reused));
                finish_submission(host);
                reclaim();
                assert_eq!(stats(), [0; 4]);
                assert_eq!(
                    first_fill_stats(),
                    FirstFillStats {
                        fills: 1,
                        fill_bytes: ALIGN - 7,
                        ..FirstFillStats::default()
                    }
                );
            },
        );
    }

    #[test]
    #[ignore = "requires a D3D12 adapter with GPU_UPLOAD support"]
    fn rebar_uploaded_kill_switch_refuses_first_fill_slices_and_view_capture() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::rebar_uploaded_kill_switch_refuses_first_fill_slices_and_view_capture"
            ),
            Some("32768"),
            &[
                ("VELO_REBAR_UPLOADED", Some("0")),
                ("VELO_FED_DIRECT", Some("0")),
            ],
            || {
                let host = crate::host::host().expect("D3D12 host");
                assert!(host.native_gpu_upload());
                assert!(alloc_rebar(ALIGN).is_none());
                assert!(!capture_enabled(host));
                assert_eq!(stats(), [0; 4]);
                assert_eq!(first_fill_stats(), FirstFillStats::default());
            },
        );
    }

    #[test]
    #[ignore = "requires vkd3d-proton, whose VKD3D_CONFIG hides the GPU_UPLOAD heap"]
    fn adapter_without_gpu_upload_heap_refuses_first_fill_slices_and_view_capture() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::adapter_without_gpu_upload_heap_refuses_first_fill_slices_and_view_capture"
            ),
            Some("32768"),
            &[
                ("VELO_REBAR_UPLOADED", Some("1")),
                ("VELO_FED_DIRECT", Some("1")),
                ("VKD3D_CONFIG", Some("no_gpu_upload_heap")),
            ],
            || {
                let host = crate::host::host().expect("D3D12 host");
                assert!(!host.native_gpu_upload());
                assert!(!gpu_upload(host));
                assert!(crate::perf_flags::rebar_uploaded());
                assert!(alloc_rebar(ALIGN).is_none());
                assert!(alloc(PoolKind::Uploaded, ALIGN, false).is_none());
                assert!(alloc_slice(host, PoolKind::Uploaded, ALIGN, Some(ALIGN)).is_none());
                assert!(!capture_enabled(host));
                assert_eq!(stats(), [0; 4]);
                assert_eq!(first_fill_stats(), FirstFillStats::default());
            },
        );
    }

    fn gpu_reads_payload_then_zeros(host: &Host, slice: &DirectAlloc, byte: u8, payload: u64) {
        let back_buffer = host
            .read_back_buffer(Pool::ReadBack, ALIGN)
            .expect("readback buffer");
        let list = host.new_list().expect("copy list");
        list.mark_work();
        unsafe {
            list.list
                .CopyBufferRegion(&back_buffer, 0, &slice.buffer, slice.base_offset, ALIGN)
        };
        list.close();
        host.execute(&[&list]);
        let mut data = ptr::null_mut();
        unsafe {
            back_buffer
                .Map(0, None, Some(&mut data))
                .expect("map readback");
            let got = slice::from_raw_parts(data.cast::<u8>(), ALIGN as usize);
            assert!(got[..payload as usize].iter().all(|&actual| actual == byte));
            assert!(got[payload as usize..].iter().all(|&actual| actual == 0));
            back_buffer.Unmap(0, None);
        }
    }

    fn gpu_reads_pattern(host: &Host, slice: &DirectAlloc, byte: u8) {
        let back_buffer = host
            .read_back_buffer(Pool::ReadBack, ALIGN)
            .expect("readback buffer");
        let list = host.new_list().expect("copy list");
        list.mark_work();
        // SAFETY: an open list; the source and destination ranges are live.
        unsafe {
            list.list
                .CopyBufferRegion(&back_buffer, 0, &slice.buffer, slice.base_offset, ALIGN)
        };
        list.close();
        host.execute(&[&list]);
        let mut payload = ptr::null_mut();
        // SAFETY: the synchronous submission finished, and the mapped
        // readback buffer is at least ALIGN bytes.
        unsafe {
            back_buffer
                .Map(0, None, Some(&mut payload))
                .expect("map readback");
            assert!(
                slice::from_raw_parts(payload.cast::<u8>(), ALIGN as usize)
                    .iter()
                    .all(|&actual| actual == byte)
            );
            back_buffer.Unmap(0, None);
        }
    }

    fn finish_submission(host: &Host) {
        let list = host.new_list().expect("advance retirement fence");
        list.close();
        host.execute(&[&list]);
    }

    #[test]
    #[ignore = "requires a D3D12 adapter with GPU_UPLOAD support"]
    fn d3d12_directslab_gpu_upload_zero_and_reclaim() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::d3d12_directslab_gpu_upload_zero_and_reclaim"
            ),
            Some("24576"),
            &[
                ("VELO_FED_DIRECT", Some("1")),
                ("VELO_ALIAS_SHARE", Some("0")),
            ],
            || {
                let host = crate::host::host().expect("D3D12 host");
                assert!(gpu_upload(host));
                assert_eq!(host.dedicated_video_memory(), Some(24 << 30));
                assert!(!crate::cardmem::share_pool());
                let anchor = alloc(PoolKind::Taken, ALIGN, false).expect("anchor slice");
                let first = alloc(PoolKind::Taken, ALIGN, false).expect("slice to recycle");
                let mut properties = D3D12_HEAP_PROPERTIES::default();
                unsafe { first.buffer.GetHeapProperties(Some(&mut properties), None) }
                    .expect("slab heap type");
                assert_eq!(properties.Type, D3D12_HEAP_TYPE_GPU_UPLOAD);
                assert_eq!(first.base_offset, anchor.base_offset + ALIGN);
                assert_eq!(
                    first.gpu - unsafe { first.buffer.GetGPUVirtualAddress() },
                    first.base_offset
                );
                let mut payload = ptr::null_mut();
                // SAFETY: this test owns the disjoint slice, and the slab
                // resource is CPU-visible for writes.
                unsafe {
                    first
                        .buffer
                        .Map(0, None, Some(&mut payload))
                        .expect("GPU_UPLOAD mapping");
                    ptr::write_bytes(
                        payload.cast::<u8>().add(first.base_offset as usize),
                        0xAF,
                        ALIGN as usize,
                    );
                    #[cfg(target_arch = "x86_64")]
                    std::arch::x86_64::_mm_sfence();
                    first.buffer.Unmap(0, None);
                }
                gpu_reads_pattern(host, &first, 0xAF);
                let first_at = first.base_offset;
                let (_, held_view) = capture_view_lease(|| note_view_lease(&first.lease));
                let held_view = held_view.expect("the staged view holds its slice");
                drop(first);
                finish_submission(host);
                let another = alloc(PoolKind::Taken, ALIGN, false)
                    .expect("slice while first is still held by a view");
                assert_eq!(another.base_offset, first_at + ALIGN);
                drop(held_view);
                let before_fence =
                    alloc(PoolKind::Taken, ALIGN, false).expect("slice before fence");
                assert_eq!(before_fence.base_offset, first_at + 2 * ALIGN);
                finish_submission(host);
                let reused = alloc(PoolKind::Taken, ALIGN, false).expect("reused slice");
                assert_eq!(reused.base_offset, first_at);
                gpu_reads_pattern(host, &reused, 0);

                // A title heap descriptor can hold only the resource. Its
                // address must never be handed to another buffer.
                let retained = reused.buffer.clone();
                note_view_lease(&reused.lease);
                drop(reused);
                finish_submission(host);
                let after_export =
                    alloc(PoolKind::Taken, ALIGN, false).expect("allocation after export");
                assert_eq!(after_export.base_offset, first_at + 3 * ALIGN);
                drop((anchor, another, before_fence, after_export));
                finish_submission(host);
                reclaim();
                assert_eq!(stats(), [0; 4], "the empty slab leaves the pool");
                drop(retained);
            },
        );
    }
}
