use crate::cardmem;
use crate::host;
use crate::hostmem;
use crate::hostmem::Pool;
use crate::perf_flags;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::Once;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap, ID3D12Resource,
};
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};

const LARGEST: u64 = 1 << 20;
const ALIGN: u64 = 1 << 16;
const SLACK: u64 = 64 << 20;

#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
    reserved: AtomicU64,
}

static COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};

struct Book {
    counts: &'static Counts,
    capacity: u64,
    published: bool,
}

impl Drop for Book {
    fn drop(&mut self) {
        if self.published {
            self.counts.kept.fetch_sub(self.capacity, Relaxed);
        }
        self.counts.reserved.fetch_sub(self.capacity, Relaxed);
    }
}

fn may_grow(alive: u64, retained: u64, size: u64, capacity: u64) -> bool {
    retained.saturating_add(capacity)
        <= alive
            .saturating_add(size)
            .saturating_mul(2)
            .saturating_add(SLACK)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PoolKind {
    Owned,
    Uploaded,
}

struct ReuseHeap<H> {
    id: u64,
    heap: H,
    size: u64,
    zeroed_hwm: u64,
    free: BTreeMap<u64, u64>,
    live_bytes: u64,
    free_bytes: u64,
    empty_since: Option<u64>,
    _book: Book,
}

impl<H> ReuseHeap<H> {
    fn candidate(&self, raw_bytes: u64, can_zero: bool) -> Option<u64> {
        if self.size - self.zeroed_hwm >= raw_bytes {
            return Some(self.zeroed_hwm);
        }
        if !can_zero {
            return None;
        }
        self.free
            .iter()
            .find_map(|(&location, &length)| (length >= raw_bytes).then_some(location))
    }

    fn take(&mut self, displacement: u64, raw_bytes: u64) -> bool {
        let needs_zero = displacement < self.zeroed_hwm;
        if needs_zero {
            let length = self.free.remove(&displacement).unwrap();
            if length > raw_bytes {
                self.free
                    .insert(displacement + raw_bytes, length - raw_bytes);
            }
        } else {
            self.zeroed_hwm += raw_bytes;
        }
        self.empty_since = None;
        self.live_bytes += raw_bytes;
        self.free_bytes -= raw_bytes;
        needs_zero
    }

    fn give(&mut self, mut displacement: u64, raw_bytes: u64) {
        let mut length = raw_bytes;
        if let Some((&location, &previous)) = self.free.range(..displacement).next_back()
            && location + previous == displacement
        {
            self.free.remove(&location);
            displacement = location;
            length += previous;
        }
        if let Some(following) = self.free.remove(&(displacement + length)) {
            length += following;
        }
        self.free.insert(displacement, length);
        self.live_bytes -= raw_bytes;
        self.free_bytes += raw_bytes;
        if self.live_bytes == 0 {
            self.empty_since = Some(host::moment());
        }
    }
}

struct ReuseSlabs<H> {
    pools: Mutex<[Vec<ReuseHeap<H>>; 2]>,
    counts: &'static Counts,
    over_budget: fn() -> bool,
}

static REUSE_SLABS: ReuseSlabs<ID3D12Heap> = ReuseSlabs::new(&COUNTS, tight_over_budget);

fn tight_budget() -> bool {
    cardmem::tight_budget()
}

fn tight_over_budget() -> bool {
    cardmem::tight_over_budget()
}

fn reuse_capacity(tight: bool) -> u64 {
    if tight { 4 << 20 } else { 8 << 20 }
}

fn growth_allowed(explicit: bool, limit: u64, may_grow: impl FnOnce(u64) -> bool) -> bool {
    !explicit || may_grow(limit)
}

impl<H> ReuseSlabs<H> {
    const fn new(counts: &'static Counts, over_budget: fn() -> bool) -> Self {
        Self {
            pools: Mutex::new([Vec::new(), Vec::new()]),
            counts,
            over_budget,
        }
    }

    fn sweep(&self, idle: impl Fn(u64) -> bool) {
        let mut missing = Vec::new();
        let Ok(mut pools) = self.pools.try_lock() else {
            return;
        };
        for pool in pools.iter_mut() {
            missing.extend(pool.extract_if(.., |h| h.empty_since.is_some_and(&idle)));
        }
        drop(pools);
        drop(missing);
    }
}

impl<H: Clone> ReuseSlabs<H> {
    fn allocate(
        &'static self,
        pool: PoolKind,
        size: u64,
        capacity: u64,
        can_zero: bool,
        allow: impl FnOnce(u64) -> bool,
        make: impl FnOnce(u64) -> Option<H>,
    ) -> Option<Slot<H>> {
        if size == 0 || size > LARGEST {
            return None;
        }
        let raw_bytes = size.next_multiple_of(ALIGN);
        let counts = self.counts;
        let place = |heaps: &mut Vec<ReuseHeap<H>>| {
            let (h, displacement) = heaps
                .iter_mut()
                .filter(|this_heap| this_heap.free_bytes >= raw_bytes)
                .filter_map(|this_heap| {
                    this_heap
                        .candidate(raw_bytes, can_zero)
                        .map(|location| (this_heap, location))
                })
                .min_by_key(|(h, _)| h.free_bytes)?;
            let needs_zero = h.take(displacement, raw_bytes);
            counts.live.fetch_add(raw_bytes, Relaxed);
            Some(Slot {
                slabs: self,
                pool,
                heap: h.heap.clone(),
                heap_id: h.id,
                offset: displacement,
                bytes: raw_bytes,
                needs_zero,
            })
        };
        let mut pools = self.pools.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(hit) = place(&mut pools[pool as usize]) {
            return Some(hit);
        }
        if !may_grow(
            counts.live.load(Relaxed),
            counts.reserved.load(Relaxed),
            raw_bytes,
            capacity,
        ) || !allow(capacity)
        {
            return None;
        }
        counts.reserved.fetch_add(capacity, Relaxed);
        let mut book = Book {
            counts,
            capacity,
            published: false,
        };
        drop(pools);
        let heap = make(capacity)?;
        let mut pools = self.pools.lock().unwrap_or_else(|error| error.into_inner());
        let heaps = &mut pools[pool as usize];
        if let Some(hit) = place(heaps) {
            drop(pools);
            drop(heap);
            return Some(hit);
        }
        counts.kept.fetch_add(capacity, Relaxed);
        book.published = true;
        heaps.push(ReuseHeap {
            id: host::fresh_id(),
            heap,
            size: capacity,
            zeroed_hwm: 0,
            free: BTreeMap::new(),
            live_bytes: 0,
            free_bytes: capacity,
            empty_since: None,
            _book: book,
        });
        place(heaps)
    }
}

struct Slot<H: 'static> {
    slabs: &'static ReuseSlabs<H>,
    pool: PoolKind,
    heap: H,
    heap_id: u64,
    offset: u64,
    bytes: u64,
    needs_zero: bool,
}

impl<H> Drop for Slot<H> {
    fn drop(&mut self) {
        let mut pools = self
            .slabs
            .pools
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let heaps = &mut pools[self.pool as usize];
        let Some(index) = heaps.iter().position(|heap| heap.id == self.heap_id) else {
            return;
        };
        heaps[index].give(self.offset, self.bytes);
        self.slabs.counts.live.fetch_sub(self.bytes, Relaxed);
        if heaps[index].live_bytes != 0 {
            return;
        }
        let another = heaps
            .iter()
            .position(|heap| heap.id != self.heap_id && heap.live_bytes == 0);
        let missing = another.is_some().then(|| heaps.swap_remove(index));
        drop(pools);
        drop(missing);
        if !(self.slabs.over_budget)() {
            return;
        }
        let mut pools = self
            .slabs
            .pools
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let heaps = &mut pools[self.pool as usize];
        let spare = heaps
            .iter()
            .position(|heap| heap.live_bytes == 0)
            .map(|item| heaps.swap_remove(item));
        drop(pools);
        drop(spare);
    }
}

const SLOT_TAG_GUID: GUID = GUID::from_u128(0x5a91_6b22_1939_4f86_a8da_561b_e265_cd84);

#[repr(C)]
struct SlotTag<H: 'static> {
    methods: &'static IUnknown_Vtbl,
    refs: AtomicU32,
    slot: Slot<H>,
}

impl<H: Send + Sync> SlotTag<H> {
    const METHODS: IUnknown_Vtbl = IUnknown_Vtbl {
        QueryInterface: Self::query,
        AddRef: Self::add_ref,
        Release: Self::release,
    };

    fn unknown(slot: Slot<H>) -> IUnknown {
        let marker = Box::new(Self {
            methods: &Self::METHODS,
            refs: AtomicU32::new(1),
            slot,
        });
        // SAFETY: repr(C) with the IUnknown vtable first, one owned reference.
        unsafe { IUnknown::from_raw(Box::into_raw(marker).cast()) }
    }

    unsafe extern "system" fn query(
        current: *mut c_void,
        interface_id: *const GUID,
        output: *mut *mut c_void,
    ) -> HRESULT {
        use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};
        if output.is_null() {
            return E_POINTER;
        }
        // SAFETY: the caller supplies a live tag and interface pointers.
        unsafe {
            if !interface_id.is_null() && *interface_id == IUnknown::IID {
                Self::add_ref(current);
                *output = current;
                return S_OK;
            }
            *output = ptr::null_mut();
        }
        E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(current: *mut c_void) -> u32 {
        // SAFETY: a live tag of this vtable's type.
        unsafe { &*current.cast::<Self>() }
            .refs
            .fetch_add(1, Relaxed)
            + 1
    }

    unsafe extern "system" fn release(current: *mut c_void) -> u32 {
        // SAFETY: this call consumes one owned tag reference.
        let left = unsafe { &*current.cast::<Self>() }
            .refs
            .fetch_sub(1, AcqRel)
            - 1;
        if left == 0 {
            // SAFETY: last reference to the Box allocated by unknown.
            let marker = unsafe { Box::from_raw(current.cast::<Self>()) };
            host::retire(marker.slot);
        }
        left
    }
}

static ZERO_SOURCE: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
static PENDING_ZEROS: Mutex<Vec<(ID3D12Resource, u64)>> = Mutex::new(Vec::new());
static ZEROS_WAITING: AtomicBool = AtomicBool::new(false);

pub(crate) fn zero_source() -> Option<&'static ID3D12Resource> {
    ZERO_SOURCE
        .get_or_init(|| host::host()?.uav_buffer(Pool::Copies, LARGEST))
        .as_ref()
}

fn queue_zero<T: Clone>(
    pending: &Mutex<Vec<(T, u64)>>,
    waiting: &AtomicBool,
    needs_zero: bool,
    target: &T,
    size: u64,
) {
    if needs_zero {
        let mut queue = pending.lock().unwrap_or_else(|error| error.into_inner());
        queue.push((target.clone(), size));
        waiting.store(true, Release);
    }
}

pub(crate) fn zeros_waiting() -> bool {
    ZEROS_WAITING.load(Acquire)
}

pub(crate) fn take_pending_zeros() -> Vec<(ID3D12Resource, u64)> {
    let mut queue = PENDING_ZEROS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    ZEROS_WAITING.store(false, Release);
    mem::take(&mut *queue)
}

pub(crate) fn stats() -> (u64, u64) {
    (COUNTS.live.load(Relaxed), COUNTS.kept.load(Relaxed))
}

pub(crate) fn reserved() -> u64 {
    COUNTS.reserved.load(Relaxed)
}

pub(crate) fn log_mode() {
    perf_flags::owned_slab();
    perf_flags::owned_slab_budget();
}

pub(crate) fn sweep() {
    if !perf_flags::owned_slab() {
        return;
    }
    let Some(f) = cardmem::figures().filter(|item| item.budget != 0) else {
        return;
    };
    let (millis, frames) = if f.used > f.target() {
        (2_000, 60)
    } else if f.tight_budget() {
        (10_000, 300)
    } else {
        return;
    };
    let over = f.used > f.budget;
    REUSE_SLABS.sweep(|timestamp| over || host::long_ago(timestamp, millis, frames));
}

fn reuse_buffer(size: u64, pool: PoolKind) -> Option<ID3D12Resource> {
    if !perf_flags::owned_slab() || size == 0 || size > LARGEST {
        return None;
    }
    let host = host::host()?;
    let slot = REUSE_SLABS.allocate(
        pool,
        size,
        reuse_capacity(tight_budget()),
        !matches!(ZERO_SOURCE.get(), Some(None)),
        |limit| growth_allowed(perf_flags::owned_slab_budget(), limit, cardmem::may_grow),
        make,
    )?;
    let needs_zero = slot.needs_zero;
    if needs_zero {
        zero_source()?;
    }
    let buffer = match pool {
        PoolKind::Owned => host.owned_title_buffer(size, Some((&slot.heap, slot.offset)))?,
        PoolKind::Uploaded => host.uav_buffer_from(&slot.heap, slot.offset, size)?,
    };
    let unknown = SlotTag::unknown(slot);
    // SAFETY: the resource retains the tag through its final COM release.
    if let Err(error) = unsafe { buffer.SetPrivateDataInterface(&SLOT_TAG_GUID, &unknown) } {
        mem::forget(unknown);
        tracing::warn!(%error, "owned slab: tag refused, slot retired for good");
        return None;
    }
    queue_zero(&PENDING_ZEROS, &ZEROS_WAITING, needs_zero, &buffer, size);
    host::note_buffer("unordered access", &buffer, size);
    Some(buffer)
}

pub(crate) fn owned_buffer(size: u64) -> Option<ID3D12Resource> {
    reuse_buffer(size, PoolKind::Owned)
}

pub(crate) fn uploaded_buffer(size: u64) -> Option<ID3D12Resource> {
    reuse_buffer(size, PoolKind::Uploaded)
}

fn make(capacity: u64) -> Option<ID3D12Heap> {
    let host = host::host()?;
    let descriptor = D3D12_HEAP_DESC {
        SizeInBytes: capacity,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation into a local out parameter.
    let made = unsafe { host.device.CreateHeap(&descriptor, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: Once = Once::new();
        SAID.call_once(|| tracing::warn!(error = ?made.err(), "owned slab: no heap made, copies fall back to their own buffers (said once)"));
        return None;
    };
    hostmem::heap(Pool::Copies, &heap);
    host::name(&heap, || "GPU buffer copies".to_owned());
    tracing::debug!(
        live_mb = COUNTS.live.load(Relaxed) >> 20,
        kept_mb = (COUNTS.kept.load(Relaxed) + capacity) >> 20,
        "owned slab: heap made"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host;
    use std::sync::Arc;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    fn reusable<H>(over: fn() -> bool) -> &'static ReuseSlabs<H> {
        Box::leak(Box::new(ReuseSlabs::new(counts(), over)))
    }

    fn slot(slabs: &'static ReuseSlabs<u64>, pool: PoolKind, raw_bytes: u64) -> Slot<u64> {
        slabs
            .allocate(
                pool,
                raw_bytes,
                4 * ALIGN,
                true,
                |_| true,
                |_| Some(host::fresh_id()),
            )
            .unwrap()
    }

    #[test]
    fn growth_stays_within_twice_the_live_bytes_plus_slack() {
        assert!(may_grow(0, 0, ALIGN, SLACK));
        assert!(!may_grow(0, ALIGN, 0, SLACK));
        assert!(may_grow(ALIGN, SLACK, 0, 2 * ALIGN));
        assert!(!may_grow(ALIGN, SLACK, 0, 2 * ALIGN + 1));
        assert!(may_grow(u64::MAX, u64::MAX, u64::MAX, 1));
    }

    #[test]
    fn reused_slot_queues_zero_and_virgin_slot_does_not() {
        let slabs = reusable(|| false);
        let pending = Mutex::new(Vec::new());
        let waiting = AtomicBool::new(false);
        let first = slot(slabs, PoolKind::Owned, 2 * ALIGN);
        let identifier = first.heap_id;
        drop(first);
        let tail = slot(slabs, PoolKind::Owned, 2 * ALIGN);
        assert_eq!((tail.heap_id, tail.offset), (identifier, 2 * ALIGN));
        queue_zero(
            &pending,
            &waiting,
            tail.needs_zero,
            &tail.offset,
            tail.bytes,
        );
        assert!(!waiting.load(Acquire));
        assert!(
            slabs
                .allocate(
                    PoolKind::Owned,
                    ALIGN,
                    4 * ALIGN,
                    false,
                    |_| false,
                    |_| unreachable!()
                )
                .is_none()
        );
        let reused = slot(slabs, PoolKind::Owned, ALIGN);
        assert_eq!((reused.heap_id, reused.offset), (identifier, 0));
        queue_zero(
            &pending,
            &waiting,
            reused.needs_zero,
            &reused.offset,
            reused.bytes,
        );
        assert!(waiting.load(Acquire));
        assert_eq!(*pending.lock().unwrap(), [(0, ALIGN)]);
        let split = slot(slabs, PoolKind::Owned, ALIGN);
        assert_eq!(
            (split.heap_id, split.offset, split.needs_zero),
            (identifier, ALIGN, true)
        );
    }

    #[test]
    fn slot_only_returns_after_last_ref_drop_and_retires_through_the_host() {
        let slabs = reusable(|| false);
        let slot_result = slot(slabs, PoolKind::Owned, ALIGN);
        let result = slot(slabs, PoolKind::Owned, ALIGN);
        let identifier = result.heap_id;
        let outcome = slot(slabs, PoolKind::Owned, 2 * ALIGN);
        let resource = SlotTag::unknown(result);
        let descriptor = resource.cast::<IUnknown>().unwrap();
        let list = descriptor.clone();
        drop((slot_result, outcome, resource, descriptor));
        assert_eq!(slabs.counts.live.load(Relaxed), ALIGN);
        assert!(
            slabs
                .allocate(
                    PoolKind::Owned,
                    3 * ALIGN,
                    4 * ALIGN,
                    true,
                    |_| false,
                    |_| unreachable!()
                )
                .is_none()
        );
        drop(list);
        assert_eq!(slabs.counts.live.load(Relaxed), 0);
        let everything = slot(slabs, PoolKind::Owned, 4 * ALIGN);
        assert_eq!(
            (everything.heap_id, everything.offset, everything.needs_zero),
            (identifier, 0, true)
        );
        slabs.sweep(|_| true);
        assert_eq!(slabs.counts.kept.load(Relaxed), 4 * ALIGN);
        drop(everything);
        slabs.sweep(|_| false);
        assert_eq!(slabs.counts.kept.load(Relaxed), 4 * ALIGN);
        slabs.sweep(|_| true);
        assert_eq!(slabs.counts.reserved.load(Relaxed), 0);
    }

    struct Probe(&'static ReuseSlabs<Arc<Probe>>, Arc<AtomicU64>);

    impl Drop for Probe {
        fn drop(&mut self) {
            assert!(
                self.0.pools.try_lock().is_ok(),
                "final heap release under lock"
            );
            self.1.fetch_add(1, Relaxed);
        }
    }

    #[test]
    fn fullest_heap_first_drains_sparse_heaps_and_releases_empty_off_lock() {
        let slabs = reusable(|| false);
        let releases = Arc::new(AtomicU64::new(0));
        let take = |n| {
            slabs
                .allocate(
                    PoolKind::Uploaded,
                    n * ALIGN,
                    4 * ALIGN,
                    true,
                    |_| true,
                    |_| Some(Arc::new(Probe(slabs, releases.clone()))),
                )
                .unwrap()
        };
        let sparse = take(1);
        let missing = take(3);
        let full = take(3);
        drop(missing);
        let fill = take(1);
        assert_eq!(fill.heap_id, full.heap_id);
        assert_ne!(fill.heap_id, sparse.heap_id);
        drop(sparse);
        assert_eq!(releases.load(Relaxed), 0);
        drop((full, fill));
        assert_eq!(releases.load(Relaxed), 1);
        assert_eq!(slabs.counts.kept.load(Relaxed), 4 * ALIGN);
        slabs.sweep(|_| true);
        assert_eq!(releases.load(Relaxed), 2);
        assert_eq!(slabs.counts.reserved.load(Relaxed), 0);
    }

    #[test]
    fn over_budget_release_drops_the_last_empty_spare() {
        let slabs = reusable(|| true);
        let only = slot(slabs, PoolKind::Owned, ALIGN);
        drop(only);
        assert_eq!(slabs.counts.kept.load(Relaxed), 0);
        assert_eq!(slabs.counts.reserved.load(Relaxed), 0);
    }

    #[test]
    fn reuse_growth_rolls_back_failure_and_losing_creator_off_lock() {
        let slabs = reusable(|| false);
        let this_counts = slabs.counts;
        let releases = Arc::new(AtomicU64::new(0));
        let make = || Some(Arc::new(Probe(slabs, releases.clone())));
        let limit = 4 * ALIGN;
        assert!(
            slabs
                .allocate(PoolKind::Owned, ALIGN, limit, true, |_| true, |_| None)
                .is_none()
        );
        assert_eq!(this_counts.reserved.load(Relaxed), 0);
        let mut peer = None;
        let hit = slabs
            .allocate(
                PoolKind::Owned,
                ALIGN,
                limit,
                true,
                |_| true,
                |_| {
                    assert!(slabs.pools.try_lock().is_ok());
                    assert_eq!(this_counts.reserved.load(Relaxed), limit);
                    peer =
                        slabs.allocate(PoolKind::Owned, ALIGN, limit, true, |_| true, |_| make());
                    assert_eq!(
                        (
                            this_counts.reserved.load(Relaxed),
                            this_counts.kept.load(Relaxed)
                        ),
                        (2 * limit, limit)
                    );
                    make()
                },
            )
            .unwrap();
        assert_eq!(
            (
                this_counts.reserved.load(Relaxed),
                this_counts.kept.load(Relaxed)
            ),
            (limit, limit)
        );
        assert_eq!(releases.load(Relaxed), 1);
        let peer = peer.unwrap();
        assert_eq!(hit.heap_id, peer.heap_id);
        assert_ne!(hit.offset, peer.offset);
        drop((hit, peer));
        slabs.sweep(|_| true);
        assert_eq!(releases.load(Relaxed), 2);
    }

    #[test]
    fn owned_and_uploaded_never_share_a_heap() {
        let slabs = reusable(|| false);
        let owned = slot(slabs, PoolKind::Owned, ALIGN);
        let uploaded = slot(slabs, PoolKind::Uploaded, ALIGN);
        assert_ne!(owned.heap, uploaded.heap);
        assert_ne!(owned.heap_id, uploaded.heap_id);
        drop((owned, uploaded));
        assert_eq!(slabs.counts.kept.load(Relaxed), 8 * ALIGN);
    }

    #[test]
    fn budget_gate_only_checks_new_heap_growth() {
        let slabs = reusable(|| true);
        for tight in [false, true] {
            let limit = reuse_capacity(tight);
            assert_eq!(limit, if tight { 4 << 20 } else { 8 << 20 });
            let first = slabs
                .allocate(
                    PoolKind::Owned,
                    ALIGN,
                    limit,
                    true,
                    |n| growth_allowed(true, n, |raw_bytes| raw_bytes == limit),
                    Some,
                )
                .unwrap();
            let more = slabs
                .allocate(
                    PoolKind::Owned,
                    ALIGN,
                    limit,
                    true,
                    |_| unreachable!(),
                    |_| unreachable!(),
                )
                .unwrap();
            assert_eq!(more.heap_id, first.heap_id);
            drop((first, more));
            assert_eq!(slabs.counts.reserved.load(Relaxed), 0);
        }
    }

    #[test]
    fn tight_over_budget_still_grows_unless_explicitly_gated() {
        let slabs = reusable(|| true);
        let limit = reuse_capacity(true);
        let allocate = |explicit| {
            slabs.allocate(
                PoolKind::Owned,
                ALIGN,
                limit,
                true,
                |n| growth_allowed(explicit, n, |_| false),
                Some,
            )
        };
        assert!(allocate(true).is_none());
        let first = allocate(false).unwrap();
        assert_eq!(first.heap, 4 << 20);
        assert_eq!(slabs.counts.reserved.load(Relaxed), first.heap);
    }

    #[test]
    fn concurrent_churn_never_hands_out_overlapping_live_ranges() {
        let slabs = reusable(|| false);
        let alive = Arc::new(Mutex::new(
            std::collections::BTreeSet::<(u64, u64, u64)>::new(),
        ));
        std::thread::scope(|s| {
            for index in 0..4u64 {
                let alive = alive.clone();
                s.spawn(move || {
                    for this_index in 0..200u64 {
                        let raw_bytes = ALIGN * (1 + (index + this_index) % 3);
                        let retained = slabs
                            .allocate(
                                PoolKind::Owned,
                                raw_bytes,
                                16 * ALIGN,
                                true,
                                |_| true,
                                |_| Some(host::fresh_id()),
                            )
                            .unwrap();
                        let lookup_key = (
                            retained.heap_id,
                            retained.offset,
                            retained.offset + retained.bytes,
                        );
                        {
                            let mut set = alive.lock().unwrap();
                            let clash = set.iter().any(|&(item, left, right)| {
                                item == lookup_key.0 && left < lookup_key.2 && lookup_key.1 < right
                            });
                            assert!(!clash, "overlapping live range {lookup_key:?}");
                            set.insert(lookup_key);
                        }
                        std::thread::yield_now();
                        alive.lock().unwrap().remove(&lookup_key);
                        drop(retained);
                    }
                });
            }
        });
        assert_eq!(slabs.counts.live.load(Relaxed), 0);
    }
}
