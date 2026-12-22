//! Descriptor heaps: zeroed memory, with handles that are plain addresses
//! (CPU and GPU alike, as on the console).
//!
//! Descriptor sizes: views 32 bytes and samplers 16, the size of RDNA 2's
//! image and sampler descriptors, so a title that copies descriptors itself
//! moves whole ones. Render target and depth views are ours alone; 128 bytes
//! leaves room for whatever stride a title assumes.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::draw;
use crate::heapahead;
use crate::host::FastMap;
use crate::memory;
use crate::mips;
use crate::mips::RECORD_BITS;
use crate::object::{self, DESCRIPTOR_HEAP, E_INVALIDARG, HRESULT, Iid, Object, Table, This, guid};
use crate::perf_flags;
use crate::resource;
use crate::resource::{Memory, PAGEABLE_IIDS};
use crate::safecopy;
use crate::safecopy::Aligned16;
use crate::tablefill;
use crate::texevents;
use std::array;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::env;
use std::mem;
use std::ops;
use std::ops::Range;
use std::ptr;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::sync::RwLock;
use std::sync::RwLockReadGuard;
use std::sync::Weak;
use std::thread::LocalKey;
use velo_shader::emit;
use windows::Win32;

pub(crate) mod host;
#[cfg(test)]
mod kept_view_tests;
#[cfg(test)]
mod read_tests;
mod setnames;
pub(crate) mod stage;
pub(crate) mod v2_fast;

/// Offline translation as on a host whose view heap ends in the null slot
/// `null_slot`: the translator gets the two clamps the game sets from its
/// heap (`host::probe_view_limit`), the heap's null slot and the end of the
/// title's slots.
pub fn translate_as_host(null_slot: u32) {
    emit::set_view_heap_limit(null_slot);
    emit::set_view_title_limit(host::title_end(null_slot.saturating_add(1)));
}

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeapDesc {
    kind: u32,
    count: u32,
    flags: u32,
    nodes: u32,
}

/// Newer titles (the title) pass the description followed by
/// memory of their own for the descriptors: an address and its size in
/// bytes, or a null address to have the heap allocate (inferred from the
/// title's call sites; older titles pass the plain description).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Placement {
    address: u64,
    size: u64,
}

impl HeapDesc {
    fn shader_visible(&self) -> bool {
        self.flags & SHADER_VISIBLE != 0 && matches!(self.kind, VIEWS_KIND | SAMPLERS)
    }
}

#[cfg(test)]
impl HeapDesc {
    /// A shader-visible heap of `count` views.
    pub(crate) fn views(total: u32) -> Self {
        Self {
            kind: VIEWS_KIND,
            count: total,
            flags: SHADER_VISIBLE,
            nodes: 0,
        }
    }
}

#[repr(C)]
pub(crate) struct Heap {
    object: Object,
    desc: HeapDesc,
    /// The first descriptor: in `memory`, or in the title's own memory.
    pub(crate) start: u64,
    memory: Option<Memory>,
    /// Shader-visible view and sampler heaps get a host heap with the same
    /// descriptor order when a draw first uses them (decision 0007, step
    /// 3); slots written before wait in `pending`.
    pending: Mutex<Vec<u32>>,
    host: std::sync::OnceLock<Option<Box<host::HostHeap>>>,
}

unsafe impl Send for Heap {}
unsafe impl Sync for Heap {}

const _: () = {
    assert!(std::mem::offset_of!(Heap, object) == 0);
    assert!(std::mem::offset_of!(Heap, desc) == mem::size_of::<Object>());
    assert!(
        std::mem::offset_of!(Heap, start) == mem::size_of::<Object>() + mem::size_of::<HeapDesc>()
    );
    assert!(
        std::mem::offset_of!(Heap, memory)
            == std::mem::offset_of!(Heap, start) + mem::size_of::<u64>()
    );
    assert!(
        std::mem::offset_of!(Heap, pending)
            >= std::mem::offset_of!(Heap, memory) + mem::size_of::<Option<Memory>>()
    );
    assert!(
        std::mem::offset_of!(Heap, host)
            >= std::mem::offset_of!(Heap, memory) + mem::size_of::<Option<Memory>>()
    );
    assert!(mem::size_of::<Heap>() == 128);
};

pub(crate) fn heap<'a>(current: This) -> &'a Heap {
    // SAFETY: called from descriptor heap methods only.
    unsafe { &*current.cast::<Heap>() }
}

impl Heap {
    /// Whether this is a sampler heap.
    pub(crate) fn samplers(&self) -> bool {
        self.desc.kind == SAMPLERS
    }

    /// The host heap, made on first use from what the title wrote so far.
    /// Made late because a host view heap the size of the title's
    /// costs over 100 MB of commit, which its boot needs for its page pool.
    #[inline]
    pub(crate) fn host(&self) -> Option<&host::HostHeap> {
        if let Some(h) = self.host.get() {
            return h.as_deref();
        }
        self.host_init()
    }

    #[cold]
    #[inline(never)]
    fn host_init(&self) -> Option<&host::HostHeap> {
        if !self.desc.shader_visible() {
            return None;
        }
        let mut waiting = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // A recorder can take the fast path as soon as the OnceLock is
        // initialized. Publish only after replaying the queued writes.
        self.host
            .get_or_init(|| {
                let step = u64::from(increment(self.desc.kind)?);
                let host_heap = host::HostHeap::new(self.samplers(), self.desc.count)?;
                for item in waiting.drain(..) {
                    host_heap.mirror(item, self.start + u64::from(item) * step, false);
                }
                Some(Box::new(host_heap))
            })
            .as_deref()
    }

    /// The handle of descriptor `index` of this heap.
    pub(crate) fn handle(&self, index: u32) -> Option<u64> {
        let step = u64::from(increment(self.desc.kind)?);
        (index < self.desc.count).then(|| self.start + u64::from(index) * step)
    }

    /// The descriptor index of `handle` in this heap, if it lies in it.
    pub(crate) fn index(&self, raw_handle: u64) -> Option<u32> {
        let step = u64::from(increment(self.desc.kind)?);
        let location = raw_handle.checked_sub(self.start)?;
        let index = location / step;
        (index < u64::from(self.desc.count)).then_some(index as u32)
    }

    /// The handle past this heap's last descriptor (its start for a kind
    /// with no step, where [`Heap::index`] finds none). A handle at or past
    /// the start lies in the heap exactly when it is below this: for
    /// integers, floor((handle - start) / step) < count is
    /// handle - start < step * count. A run of handles from one that lies in
    /// the heap is so tested with no division.
    pub(crate) fn end(&self) -> u64 {
        increment(self.desc.kind)
            .and_then(|step| u64::from(step).checked_mul(u64::from(self.desc.count)))
            .and_then(|raw_bytes| self.start.checked_add(raw_bytes))
            .unwrap_or(self.start)
    }

    /// Checked `[start, end)` bounds for a shader-visible view heap (`VIEWS_KIND` + `SHADER_VISIBLE`),
    /// returning `None` for sampler/RTV/DSV/non-shader-visible heaps or any overflow/degenerate extent.
    /// Whether this heap's descriptor storage is backed by our own committed `Memory::zeroed`
    /// allocation (never a placed title allocation or `PAGE_GUARD` page).
    pub(crate) fn owns_memory(&self) -> bool {
        self.memory.is_some()
    }

    pub(crate) fn checked_view_bounds(&self) -> Option<(u64, u64)> {
        if self.desc.kind != VIEWS_KIND
            || (self.desc.flags & SHADER_VISIBLE) == 0
            || self.start == 0
        {
            return None;
        }
        let step = u64::from(increment(VIEWS_KIND)?);
        let raw_bytes = step.checked_mul(u64::from(self.desc.count))?;
        let finish = self.start.checked_add(raw_bytes)?;
        (finish > self.start).then_some((self.start, finish))
    }
}

const VIEWS_KIND: u32 = 0;
const SAMPLERS: u32 = 1;
const SHADER_VISIBLE: u32 = 1;

#[cfg(test)]
pub(crate) fn test_view_heap() -> Box<Heap> {
    test_view_heap_with_count(32)
}

#[cfg(test)]
pub(crate) fn test_view_heap_with_count(total: u32) -> Box<Heap> {
    Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc: HeapDesc {
            kind: VIEWS_KIND,
            count: total,
            flags: SHADER_VISIBLE,
            nodes: 0,
        },
        start: 0,
        memory: None,
        host: Default::default(),
        pending: Default::default(),
    })
}

#[cfg(test)]
pub(crate) struct Registered(std::sync::Arc<Heap>);

#[cfg(test)]
impl Registered {
    pub(crate) fn new(heap: Heap) -> Self {
        let heap = std::sync::Arc::new(heap);
        SHADER_HEAPS.register(heap.start, heap.end(), &heap);
        Self(heap)
    }
}

#[cfg(test)]
impl ops::Deref for Registered {
    type Target = Heap;

    fn deref(&self) -> &Heap {
        &self.0
    }
}

#[cfg(test)]
impl Drop for Registered {
    fn drop(&mut self) {
        SHADER_HEAPS.unregister(std::sync::Arc::as_ptr(&self.0));
    }
}

#[cfg(test)]
pub(crate) fn test_sampler_heap(begin: u64, total: u32) -> Box<Heap> {
    Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc: HeapDesc {
            kind: SAMPLERS,
            count: total,
            flags: SHADER_VISIBLE,
            nodes: 0,
        },
        start: begin,
        memory: None,
        host: Default::default(),
        pending: Default::default(),
    })
}

/// Shader-visible heaps by address range, for mirroring descriptor writes:
/// start, end, heap. Changed when a heap is made or dropped, and held by
/// [`release_dynamic`] over its use of one.
static SHADER_HEAPS: ShaderHeaps<Heap> = ShaderHeaps {
    ranges: RwLock::new(Vec::new()),
    generation: std::sync::atomic::AtomicU64::new(0),
};

type HeapRanges<T> = Vec<(u64, u64, std::sync::Arc<T>)>;

struct ShaderHeaps<T> {
    ranges: RwLock<HeapRanges<T>>,
    generation: std::sync::atomic::AtomicU64,
}

impl<T> Default for ShaderHeaps<T> {
    fn default() -> Self {
        Self {
            ranges: Default::default(),
            generation: Default::default(),
        }
    }
}

struct HeapSnapshot<T> {
    ranges: Vec<(u64, u64, Weak<T>)>,
    generation: u64,
}

impl<T> Default for HeapSnapshot<T> {
    fn default() -> Self {
        Self {
            ranges: Vec::new(),
            generation: 0,
        }
    }
}

impl<T> ShaderHeaps<T> {
    fn read(&self) -> RwLockReadGuard<'_, HeapRanges<T>> {
        self.ranges
            .read()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn change<R>(&self, callback: impl FnOnce(&mut HeapRanges<T>) -> R) -> R {
        use std::sync::atomic::Ordering;
        let mut spans = self
            .ranges
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let modified = callback(&mut spans);
        let following = self.generation.load(Ordering::Relaxed).saturating_add(1);
        self.generation.store(following, Ordering::Release);
        modified
    }

    fn register(&self, begin: u64, finish: u64, heap: &std::sync::Arc<T>) {
        self.change(|spans| spans.push((begin, finish, std::sync::Arc::clone(heap))));
    }

    fn unregister(&self, heap: *const T) -> Option<std::sync::Arc<T>> {
        self.change(|spans| {
            let location = spans
                .iter()
                .position(|(_, _, h)| ptr::eq(std::sync::Arc::as_ptr(h), heap))?;
            Some(spans.remove(location).2)
        })
    }

    fn find(&self, raw_handle: u64, snapshot: &mut HeapSnapshot<T>) -> Option<std::sync::Arc<T>> {
        use std::sync::atomic::Ordering;
        let generation = self.generation.load(Ordering::Acquire);
        if snapshot.generation != generation || generation == u64::MAX {
            self.refresh(snapshot);
        }
        containing_heap(&snapshot.ranges, raw_handle)?.upgrade()
    }

    fn find_live(&self, raw_handle: u64) -> Option<std::sync::Arc<T>> {
        containing_heap(&self.read(), raw_handle).cloned()
    }

    #[cold]
    fn refresh(&self, snapshot: &mut HeapSnapshot<T>) {
        let spans = self.read();
        snapshot.ranges.clear();
        snapshot.ranges.extend(
            spans
                .iter()
                .map(|(begin, finish, heap)| (*begin, *finish, std::sync::Arc::downgrade(heap))),
        );
        snapshot.generation = self.generation.load(std::sync::atomic::Ordering::Relaxed);
    }
}

fn containing_heap<H>(spans: &[(u64, u64, H)], raw_handle: u64) -> Option<&H> {
    spans
        .iter()
        .find(|&&(begin, finish, _)| (begin..finish).contains(&raw_handle))
        .map(|(_, _, heap)| heap)
}

fn heap_at(heap: &std::sync::Arc<Heap>) -> usize {
    std::sync::Arc::as_ptr(heap) as usize
}

thread_local! {
    static PLACED_PINS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn placed_pins_here(location: usize) -> usize {
    PLACED_PINS
        .try_with(|pins| pins.borrow().iter().filter(|&&pin| pin == location).count())
        .unwrap_or(0)
}

struct HeapPin {
    heap: std::sync::Arc<Heap>,
    counted: bool,
}

impl HeapPin {
    fn new(heap: std::sync::Arc<Heap>) -> Self {
        let location = heap_at(&heap);
        let counted = !heap.owns_memory()
            && PLACED_PINS
                .try_with(|pins| pins.borrow_mut().push(location))
                .is_ok();
        Self { heap, counted }
    }
}

impl ops::Deref for HeapPin {
    type Target = Heap;

    fn deref(&self) -> &Heap {
        &self.heap
    }
}

impl Drop for HeapPin {
    fn drop(&mut self) {
        if !self.counted {
            return;
        }
        let location = heap_at(&self.heap);
        let _ = PLACED_PINS.try_with(|pins| {
            let mut pins = pins.borrow_mut();
            if let Some(i) = pins.iter().rposition(|&pin| pin == location) {
                pins.swap_remove(i);
            }
        });
    }
}

struct PlacedDrain(Weak<Heap>);

impl Drop for PlacedDrain {
    fn drop(&mut self) {
        let owned = placed_pins_here(self.0.as_ptr() as usize);
        while self.0.strong_count() > owned {
            std::thread::yield_now();
        }
    }
}

/// The shader-visible heap holding `handle`, and the descriptor's index.
fn shader_slot(raw_handle: u64) -> Option<(HeapPin, u32)> {
    thread_local! {
        static LOCAL: std::cell::RefCell<HeapSnapshot<Heap>> = const {
            std::cell::RefCell::new(HeapSnapshot { ranges: Vec::new(), generation: 0 })
        };
    }
    let heap = LOCAL
        .try_with(|local| SHADER_HEAPS.find(raw_handle, &mut local.borrow_mut()))
        .unwrap_or_else(|_| SHADER_HEAPS.find_live(raw_handle))?;
    let index = heap.index(raw_handle)?;
    Some((HeapPin::new(heap), index))
}

/// Runs `f` on `handle`'s host heap slot once materialized, or queues `index`
/// in `pending` for replay on first bind when `heap.host` is not yet created.
fn with_host_or_pending(raw_handle: u64, callback: impl FnOnce(&host::HostHeap, u32)) {
    let Some((heap, index)) = shader_slot(raw_handle) else {
        return;
    };
    // The host heap is there (it is published once, after the writes that
    // waited were replayed, [`Heap::host`]): nothing waits, and the lock
    // over the waiting writes is not taken.
    if let Some(host) = heap.host.get() {
        if let Some(host) = host {
            callback(host, index);
        }
        return;
    }
    let mut waiting = heap
        .pending
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    match heap.host.get() {
        None => waiting.push(index),
        Some(host) => {
            drop(waiting);
            if let Some(host) = host {
                callback(host, index);
            }
        }
    }
}

/// Makes the host descriptor for what the title wrote at `handle`, if it
/// is in a shader-visible heap.
fn mirror(raw_handle: u64, by: host::By) {
    with_host_or_pending(raw_handle, |host, index| {
        let _ = host.mirror_by(index, raw_handle, by);
    });
}

/// Makes the host slot for the record at `handle` now, inside a
/// submission's drain (`crate::texevents`: after the copy of what it shows
/// is submitted, or once a slot held on what it showed may show it, or its
/// hold ended), or, on the thread that does it, as `crate::slotfree` gives
/// a freed slot back to the title's pool
/// (`crate::texevents::slot_returning`: its record names no view, and the
/// slot is made null).
pub(crate) fn mirror_now(raw_handle: u64) {
    mirror(raw_handle, host::By::Drain);
}

/// The title is about to give the view slot at `handle` back to its pool
/// of single views (`desc_view_pool_free`), which has not run yet: what the
/// slot showed of the texture registry is over (`crate::texevents`
/// `slot_freed`), told before the free because the pool gives the slot to
/// the next view made on any thread.
pub fn view_slot_freeing(raw_handle: u64) {
    texevents::slot_freed(raw_handle);
}

/// The title gave the view slot at `handle` back to its pool of single
/// views (`desc_view_pool_free`), with no device call, and the first word
/// of the slot's record, where our tag is, was cleared for it
/// (`crate::slotfree`, which holds the slot back from the pool and lets the
/// title's function store the free list's link there later). The record
/// names no view from there on ([`view`]), and this is the only word of
/// it: what keeps, from pass to pass, what a slot
/// holding a buffer view reads (`crate::draw`'s pass over the buffer views
/// shaders pick by index) is told the slot changed.
pub fn view_slot_freed(raw_handle: u64) {
    if let Some((heap, index)) = shader_slot(raw_handle)
        && let Some(Some(host)) = heap.host.get()
    {
        host.buffer_slot_freed(index);
    }
}

/// `crate::slotfree` is about to give the view slot at `handle` back to
/// the title's pool: a host slot that still holds a host resource is made
/// from its record, which names no view (null), and lets the resource go.
/// The lists that could pick the slot by an index have run by then, which
/// is all the slot held the resource for, and no view is written in it
/// until the pool has it again. A slot that showed a texture of
/// `crate::texevents`' registry was made so just before
/// (`crate::texevents::slot_returning`); this is for every other: without
/// it a slot that showed a texture object held it until the pool handed the
/// slot out again. The title releases every render-size target at a change
/// of its settings and makes the new ones while the old slots still wait
/// here, so in other slots, and the old targets' memory stayed.
pub(crate) fn view_slot_returning(raw_handle: u64) {
    if let Some((heap, index)) = shader_slot(raw_handle)
        && let Some(Some(host)) = heap.host.get()
        && host.keeps(index)
    {
        mirror_now(raw_handle);
    }
}

/// Makes the host slot for the record at `handle` again, whatever it was
/// made from (`crate::rt`: a structure view whose top level was built
/// since; a submission's drain: a slot that shows a loaded handle whose
/// levels it sent), as `by` makes it.
pub(crate) fn remake(raw_handle: u64, by: host::By) {
    with_host_or_pending(raw_handle, |host, index| host.remake(index, raw_handle, by));
}

struct BatchHeap {
    pin: HeapPin,
    start: u64,
    end: u64,
    generation: u64,
}

impl BatchHeap {
    fn resolve(raw_handle: u64) -> Option<Self> {
        let spans = SHADER_HEAPS.read();
        let position_result = spans
            .iter()
            .position(|&(begin, finish, _)| (begin..finish).contains(&raw_handle))?;
        let (begin, finish, heap) = &spans[position_result];
        let (begin, finish) = (*begin, *finish);
        if spans[..position_result]
            .iter()
            .any(|&(left, right, _)| left < finish && begin < right)
        {
            return None;
        }
        let heap = std::sync::Arc::clone(heap);
        let generation = SHADER_HEAPS
            .generation
            .load(std::sync::atomic::Ordering::Acquire);
        drop(spans);
        matches!(heap.host.get(), Some(Some(_))).then(|| Self {
            pin: HeapPin::new(heap),
            start: begin,
            end: finish,
            generation,
        })
    }

    fn contains(&self, raw_handle: u64) -> bool {
        (self.start..self.end).contains(&raw_handle)
            && self.generation != u64::MAX
            && self.generation
                == SHADER_HEAPS
                    .generation
                    .load(std::sync::atomic::Ordering::Acquire)
    }

    fn host(&self) -> Option<&host::HostHeap> {
        self.pin.host.get()?.as_deref()
    }
}

pub(crate) fn remake_batch(handles: &[u64], by: host::By, force_level_refresh: bool) {
    if !perf_flags::batch_remake() {
        for &raw_handle in handles {
            remake(raw_handle, by);
        }
        return;
    }
    if handles.is_empty() {
        return;
    }
    let mut latest: Option<BatchHeap> = None;
    let mut batch = host::RemakeBatch::new(force_level_refresh, handles.len());
    for &raw_handle in handles {
        if !latest
            .as_ref()
            .is_some_and(|heap| heap.contains(raw_handle))
        {
            latest = BatchHeap::resolve(raw_handle);
        }
        if let Some(heap) = &latest
            && let Some(host) = heap.host()
        {
            if let Some(index) = heap.pin.index(raw_handle) {
                host.remake_in_batch(index, raw_handle, by, &mut batch);
            }
        } else {
            with_host_or_pending(raw_handle, |host, index| {
                host.remake_in_batch(index, raw_handle, by, &mut batch)
            });
        }
    }
}

/// The view slots, as (title heap, index), that show a resource placed in
/// one of `heaps`, by address those of replaced layouts of the title's alias
/// pool (`crate::poolheap`), which their records do not name any more. The
/// title releases the resources before it places the pool again, and writes
/// its views into other slots; a slot it neither frees nor writes goes on
/// showing one.
pub(crate) fn slots_placed_in(heaps: &[usize]) -> Vec<(usize, u32)> {
    let alive = SHADER_HEAPS.read();
    let mut slots = Vec::new();
    for (begin, _, heap) in alive.iter() {
        let (begin, location) = (*begin, heap_at(heap));
        if let (Some(Some(host)), Some(step)) = (heap.host.get(), increment(heap.desc.kind)) {
            let there =
                host.slots_placed_in(heaps, |index| begin + u64::from(index) * u64::from(step));
            slots.extend(there.into_iter().map(|index| (location, index)));
        }
    }
    slots
}

/// Makes each of `slots` ([`slots_placed_in`]) again from its record, as a
/// submission's drain does a buffer view, left null for the draw that reads
/// it; null too if the record names no view, one that has ended, or a
/// texture, whose view is made by what reads the slot next. One made again
/// since it was found is left.
/// How many let go of a resource in each of `heaps`. No submission in flight
/// may read the slots.
pub(crate) fn remake_placed_in(slots: &[(usize, u32)], heaps: &[usize]) -> Vec<usize> {
    let alive = SHADER_HEAPS.read();
    let mut let_go = vec![0; heaps.len()];
    for &(location, index) in slots {
        let Some((_, _, heap)) = alive
            .iter()
            .find(|this_alive| heap_at(&this_alive.2) == location)
        else {
            continue;
        };
        if let (Some(Some(host)), Some(raw_handle)) = (heap.host.get(), heap.handle(index))
            && let Some(which) = host.remake_placed_in(index, raw_handle, heaps)
        {
            let_go[which] += 1;
        }
    }
    let_go
}

/// The title address of the top level that the structure view at `handle`
/// names, if a shader-visible heap holds one there.
pub(crate) fn structure_view_at(raw_handle: u64) -> Option<u64> {
    let _pin = shader_slot(raw_handle)?;
    view(raw_handle).as_ref().and_then(structure_address)
}

/// The title address of the top level a structure view (a shader view of
/// dimension 11, `D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE`)
/// names: description words 4 and 5.
pub(crate) fn structure_address(resource_view: &View) -> Option<u64> {
    match resource_view {
        View::Shader(_, Some(d)) if d[1] == 11 => Some(u64::from(d[4]) | u64::from(d[5]) << 32),
        _ => None,
    }
}

/// Makes the host slot behind `handle` null if it shows `texture`, a
/// texture whose memory the title released, at the end of the slot's
/// linger (`crate::texevents::lingered`), and the linger is still over
/// (`host::HostHeap::unmake_shown`). True if it did.
pub(crate) fn unmake_shown(
    raw_handle: u64,
    texture: &Win32::Graphics::Direct3D12::ID3D12Resource,
) -> bool {
    let Some((heap, index)) = shader_slot(raw_handle) else {
        return false;
    };
    match heap.host.get() {
        Some(Some(host)) => host.unmake_shown(index, raw_handle, texture),
        _ => false,
    }
}

/// Set when any shader-visible heap still has deferred ended-view candidates
/// waiting for `texevents::linger_over` to clear.
static HAS_DEFERRED_ENDED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) fn has_deferred_ended() -> bool {
    HAS_DEFERRED_ENDED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Unmakes any shader-visible descriptor slots across all live heaps whose
/// view table entry has ended (`forget`, because its title `Resource` was
/// released) since `after` up to `upto`, releasing both alias-pool and
/// committed texture/buffer references in O(ended) time (#2640).
pub(crate) fn unmake_ended_views(later: u64, upto: u64) -> usize {
    let ended = if upto > later {
        ended_in(later, upto)
    } else {
        Some(Vec::new())
    };
    let heaps = SHADER_HEAPS.read();
    let mut total = 0;
    let mut any_deferred = false;
    for (begin, _, heap) in heaps.iter() {
        let begin = *begin;
        let Some(step) = increment(heap.desc.kind) else {
            continue;
        };
        if let Some(Some(host)) = heap.host.get() {
            let (unmade, still_deferred) =
                host.unmake_ended_views(begin, u64::from(step), ended.as_deref());
            total += unmade;
            any_deferred |= still_deferred;
        }
    }
    HAS_DEFERRED_ENDED.store(any_deferred, std::sync::atomic::Ordering::Relaxed);
    total
}

/// Whether `generation` names a view table entry (a view of a title `Resource`
/// object, as opposed to an inline constant/placed/mip view).
pub(super) fn is_table_generation(generation: u32) -> bool {
    generation >> KIND_SHIFT == 0
}

/// Returns the slot indices and keys from `candidates` (`(slot_index, table_index, generation)`)
/// whose view table entry has ended (`VIEWS` generation mismatch).
pub(super) fn filter_ended_entries(candidates: &[(u32, u32, u32)]) -> Vec<(u32, u64)> {
    let views = VIEWS.read().unwrap_or_else(|error| error.into_inner());
    filter_ended_in_list(&views.list, candidates)
}

fn filter_ended_in_list(list: &[(View, u32)], candidates: &[(u32, u32, u32)]) -> Vec<(u32, u64)> {
    let mut ended = Vec::new();
    for &(slot, item, generation) in candidates {
        let alive = list
            .get(item as usize)
            .is_some_and(|(_, current)| *current == generation);
        if !alive {
            let lookup_key = (u64::from(generation) << 32) | u64::from(item);
            ended.push((slot, lookup_key));
        }
    }
    ended
}

/// Gives back dynamic slots of the host heap behind the title heap at
/// `heap`, if that heap still exists.
pub(crate) fn release_dynamic((heap, paging_id): (usize, u64), first: u32, number: u32) {
    let heaps = SHADER_HEAPS.read();
    if let Some((_, _, title)) = heaps.iter().find(|this_heap| heap_at(&this_heap.2) == heap)
        && let Some(Some(host)) = title.host.get()
        && host.paging_id() == paging_id
    {
        host.release(first, number);
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        // Both caches are keyed by the HostHeap's address, which a later
        // Box<Heap> may reuse. Drop them before this heap's fields go, and
        // retire the HostHeap through the GPU fence queue so in-flight command
        // lists finish reading its host descriptor heap before it is released.
        release_host(
            &mut self.host,
            |host| {
                draw::forget_heap(host);
                memory::forget_heap(host);
            },
            crate::host::retire,
        );
    }
}

fn release_host(
    slot: &mut std::sync::OnceLock<Option<Box<host::HostHeap>>>,
    forget: impl FnOnce(&host::HostHeap),
    retire: impl FnOnce(Box<host::HostHeap>),
) {
    if let Some(Some(host)) = slot.get() {
        forget(host);
    }
    if let Some(Some(host)) = slot.take() {
        retire_host_heap(host, retire);
    }
}

pub(crate) fn retire_host_heap(
    mut host: Box<host::HostHeap>,
    retire: impl FnOnce(Box<host::HostHeap>),
) {
    drop(host.sampler_registration.take());
    if host::PAGING_COUNT.load(std::sync::atomic::Ordering::Acquire) != 0 {
        host.forget_paging_slots();
    }
    retire(host);
}

#[cfg(test)]
mod placed_words_fast_tests {
    use super::*;
    use crate::mips::HANDLE;
    use crate::regions;

    fn placed_sample(
        unordered: bool,
        buffer: bool,
        address: u64,
        format: u32,
        padding: u32,
    ) -> View {
        let mut resource = [0; 14];
        resource[0] = if buffer { 1 } else { 3 };
        resource[1] = 123;
        resource[4] = 256;
        resource[13] = 456;
        let mut descriptor = [0x1234; 16];
        descriptor[0] = format;
        descriptor[1] = if buffer { 1 } else { 4 };
        descriptor[10] = address as u32;
        descriptor[11] = (address >> 32) as u32;
        descriptor[15] = padding;
        View::placed(unordered, resource, descriptor)
    }

    fn zero_arc_words(resource_view: &View) -> [u32; 2] {
        let View::Placed(unordered, resource, descriptor) = resource_view else {
            panic!("a placed view");
        };
        assert_eq!(resource[0], 1, "a placed buffer");
        placed_buffer_words(*unordered, resource, descriptor)
    }

    fn check_parity_with_words_for(first_format: u32) {
        let mut format = first_format;
        for unordered in [false, true] {
            for buffer in [false, true] {
                for (address, category) in [
                    (0x10000u64, PLACED),
                    (0x00ff_ffff_fff0, PLACED),
                    (HANDLE | 0x100_0012, MIP),
                    (HANDLE | 1 << 45 | 0x12, MIP),
                    (1 << 40, 0),
                    ((1 << 40) + 0x100, 0),
                ] {
                    format += 1;
                    let resource_view = placed_sample(unordered, buffer, address, format, 0x1234);
                    let fast_first = format % 2 == 1;
                    let first = if fast_first {
                        words_for_placed_normalized(&resource_view)
                    } else {
                        words_for(&resource_view)
                    };
                    let second = if fast_first {
                        words_for(&resource_view)
                    } else {
                        words_for_placed_normalized(&resource_view)
                    };
                    assert_eq!(first, second, "{unordered} {buffer} {address:#x}");
                    assert_eq!(
                        first[1] >> KIND_SHIFT,
                        category,
                        "{unordered} {buffer} {address:#x}"
                    );
                    assert_eq!(
                        words_for_placed_normalized(&resource_view),
                        words_for(&resource_view)
                    );
                    let padded = placed_sample(unordered, buffer, address, format, 0x55);
                    assert_eq!(words_for_placed_normalized(&padded), words_for(&padded));
                    if buffer {
                        assert_eq!(
                            zero_arc_words(&resource_view),
                            first,
                            "{unordered} {address:#x}"
                        );
                        assert_eq!(
                            zero_arc_words(&padded),
                            words_for(&padded),
                            "{unordered} {address:#x}"
                        );
                    }
                }
            }
        }
    }

    fn check_per_frame_parity() {
        const BASE: u64 = 0x3000_0000;
        regions::reserved(BASE as usize, 0x10000, 0, 0x27, 0, false);
        for (index, unordered) in [false, true].into_iter().enumerate() {
            let resource_view = placed_sample(
                unordered,
                true,
                BASE + 0x100 * index as u64,
                0x7300 + index as u32,
                0x1234,
            );
            assert!(stage::per_frame(&resource_view));
            let legacy = words_for(&resource_view);
            let fast = words_for_placed_normalized(&resource_view);
            let zero_arc = zero_arc_words(&resource_view);
            assert_eq!(is_ring_named(legacy[0], legacy[1]), setnames::on());
            assert_eq!(is_ring_named(fast[0], fast[1]), setnames::on());
            assert_eq!(is_ring_named(zero_arc[0], zero_arc[1]), setnames::on());
            if setnames::on() {
                assert_eq!(view_at(legacy[0], legacy[1]), Some(resource_view.clone()));
                assert_eq!(view_at(fast[0], fast[1]), Some(resource_view.clone()));
                assert_eq!(
                    view_at(zero_arc[0], zero_arc[1]),
                    Some(resource_view.clone())
                );
            } else {
                assert_eq!(fast, legacy);
                assert_eq!(zero_arc, legacy);
            }
        }
    }

    fn check_parity() {
        check_per_frame_parity();
        check_parity_with_words_for(0x7100);
        std::thread::spawn(|| check_parity_with_words_for(0x7100))
            .join()
            .unwrap();
        check_parity_with_words_for(0x7200);
    }

    #[test]
    fn placed_words_fast_matches_words_for_with_pair_hashes_and_the_ring_on() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::placed_words_fast_matches_words_for_with_pair_hashes_and_the_ring_on"
            ),
            None,
            &[("VELO_DESC_SHAPE_FAST", None), ("VELO_VIEW_SHAPES", None)],
            check_parity,
        );
    }

    #[test]
    fn placed_words_fast_matches_words_for_with_word_hashes_and_the_ring_off() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::placed_words_fast_matches_words_for_with_word_hashes_and_the_ring_off"
            ),
            None,
            &[
                ("VELO_DESC_SHAPE_FAST", Some("0")),
                ("VELO_VIEW_SHAPES", Some("0")),
            ],
            check_parity,
        );
    }
}

#[cfg(test)]
mod record_batch_tests {
    use super::*;
    use std::array;
    use std::ptr;

    #[repr(align(32))]
    struct Table([[u64; 4]; 65]);

    fn table() -> Box<Table> {
        Box::new(Table(array::from_fn(|i| {
            array::from_fn(|j| (4 * i + j) as u64 + 1)
        })))
    }

    #[test]
    fn batched_records_match_single_reads_across_repeats_masks_and_chunk_edges() {
        let slots = table();
        let base = slots.0.as_ptr() as u64;
        let mut output = vec![[u64::MAX; 4]; 3];
        for indices in [
            vec![],
            vec![4u32; 33],
            (0..65).collect(),
            vec![64, 0, 17, 1, 17, 12, 64, 31, 32],
        ] {
            let entries: Vec<u32> = indices.iter().map(|indice| 0x8000_0000 | indice).collect();
            let single: Vec<_> = indices
                .iter()
                .map(|&indice| record_words(base + u64::from(indice) * 32))
                .collect();
            read_records_table_batch(base, 65, &entries, 0x7fff_ffff, &mut output);
            assert_eq!(output, single);
            assert_eq!(
                output,
                indices
                    .iter()
                    .map(|&indice| slots.0[indice as usize])
                    .collect::<Vec<_>>()
            );
        }
        read_records_table_batch(base, 3, &[0, 2, 3, 64], u32::MAX, &mut output);
        assert_eq!(output, [slots.0[0], slots.0[2], [0; 4], [0; 4]]);
        read_records_table_batch(0, 65, &[0, 1], u32::MAX, &mut output);
        assert_eq!(output, [[0; 4]; 2]);
        read_records_table_batch(u64::MAX - 15, u32::MAX, &[0, 1, 2], u32::MAX, &mut output);
        assert_eq!(output, [[0; 4]; 3]);
    }

    #[test]
    fn batch_reads_again_exactly_the_slots_whose_stripe_was_odd_or_moved() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::batch_reads_again_exactly_the_slots_whose_stripe_was_odd_or_moved"
            ),
            None,
            check_batch_reads_again,
        );
    }

    fn check_batch_reads_again() {
        let slots = table();
        let base = slots.0.as_ptr() as u64;
        let raw_handle = |number: u32| base + u64::from(number) * 32;
        let stripe_of = |number: u32| ptr::from_ref(stripe(raw_handle(number)));
        let busy = 5;
        let moved = (0..32)
            .find(|&index| index != busy && stripe_of(index) != stripe_of(busy))
            .unwrap();
        let entries: Vec<u32> = (0..65).collect();
        let expected_reads: Vec<u32> = entries
            .iter()
            .copied()
            .filter(|&record| stripe_of(record) != stripe_of(busy))
            .collect();
        let expected_again: Vec<u32> = entries
            .iter()
            .copied()
            .filter(|&record| {
                stripe_of(record) == stripe_of(busy)
                    || (record / 32 == moved / 32 && stripe_of(record) == stripe_of(moved))
            })
            .collect();
        assert!(expected_again.contains(&busy) && expected_again.contains(&moved));
        let mut output = vec![[0; 4]; entries.len()];
        let (mut reads, mut again) = (Vec::new(), Vec::new());
        let retained = writing(raw_handle(busy));
        read_records_batch(
            &entries,
            &mut output,
            |&k| raw_handle(k),
            |h| {
                let k = ((h - base) / 32) as u32;
                reads.push(k);
                if k == moved {
                    drop(writing(h));
                }
                read_words::<8>(h)
            },
            |h| {
                let k = ((h - base) / 32) as u32;
                again.push(k);
                [k + 1000; 8]
            },
        );
        drop(retained);
        assert_eq!(reads, expected_reads);
        assert_eq!(again, expected_again);
        for record in entries {
            let expected = if expected_again.contains(&record) {
                record_u64s([record + 1000; 8])
            } else {
                slots.0[record as usize]
            };
            assert_eq!(output[record as usize], expected, "{record}");
        }
    }
}

#[cfg(test)]
mod shader_heap_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::Weak;

    #[test]
    fn only_shader_visible_views_and_samplers_enter_the_registry() {
        for category in 0..4 {
            for flag_bits in [0, 2, SHADER_VISIBLE, SHADER_VISIBLE | 2] {
                let descriptor = HeapDesc {
                    kind: category,
                    count: 1,
                    flags: flag_bits,
                    nodes: 0,
                };
                assert_eq!(
                    descriptor.shader_visible(),
                    category < 2 && flag_bits & 1 != 0
                );
            }
        }
    }

    #[test]
    fn a_record_outside_a_shader_heap_queues_no_drain_mirror_under_batch_remake() {
        let mut slot = [0u32; 8];
        let raw_handle = slot.as_mut_ptr() as u64;
        let resource = [3, 0, 0, 0, 64, 0, 64, 0x10001, 28, 1, 0, 1, 0, 0];
        let mut descriptor = [0; 16];
        descriptor[..6].copy_from_slice(&[28, 4, 5768, 0, 0, 1]);
        let resource_view = View::placed(false, resource, descriptor);
        crate::perf_flags::with_forced(crate::perf_flags::BATCH_REMAKE, false, || {
            event_record(raw_handle, resource_view.clone());
            assert!(crate::texevents::take_test_mirror(raw_handle));
        });
        crate::perf_flags::with_forced(crate::perf_flags::BATCH_REMAKE, true, || {
            event_record(raw_handle, resource_view.clone());
            assert_eq!(slot[0], VIEW_TAG);
            assert!(!crate::texevents::take_test_mirror(raw_handle));

            let mut heap = *test_view_heap_with_count(1);
            heap.start = raw_handle;
            let heap = Registered::new(heap);
            event_record(raw_handle, resource_view);
            assert!(crate::texevents::take_test_mirror(raw_handle));
            remake_batch(&[raw_handle], host::By::Drain, false);
            assert_eq!(*heap.pending.lock().unwrap(), [0]);
        });
    }

    fn id(located: Option<Arc<u32>>) -> Option<u32> {
        located.map(|heap| *heap)
    }

    fn ranges(entries: &[(u64, u64, u32)]) -> HeapRanges<u32> {
        entries
            .iter()
            .map(|&(begin, finish, identifier)| (begin, finish, Arc::new(identifier)))
            .collect()
    }

    fn heap_in_memory(total: u32) -> Heap {
        let memory = Memory::zeroed(32 * u64::from(total), 64).unwrap();
        let mut heap = *test_view_heap_with_count(total);
        heap.start = memory.address();
        heap.memory = Some(memory);
        heap
    }

    #[test]
    fn refresh_reuses_storage_and_preserves_first_match_and_bounds() {
        let heaps = ShaderHeaps::<u32>::default();
        let mut snapshot = HeapSnapshot::default();
        assert_eq!(id(heaps.find(32, &mut snapshot)), None);
        heaps.change(|r| r.extend(ranges(&[(32, 96, 1), (64, 128, 2)])));
        assert_eq!(id(heaps.find(31, &mut snapshot)), None);
        assert_eq!(id(heaps.find(32, &mut snapshot)), Some(1));
        assert_eq!(id(heaps.find(95, &mut snapshot)), Some(1));
        assert_eq!(id(heaps.find(96, &mut snapshot)), Some(2));
        assert_eq!(id(heaps.find(128, &mut snapshot)), None);

        let storage = snapshot.ranges.as_ptr();
        std::thread::scope(|s| {
            s.spawn(|| heaps.change(|r| r.retain(|(_, _, location)| **location != 1)));
        });
        assert_eq!(id(heaps.find(32, &mut snapshot)), None);
        assert_eq!(id(heaps.find(64, &mut snapshot)), Some(2));
        heaps.change(|r| r.clear());
        assert_eq!(id(heaps.find(64, &mut snapshot)), None);
        heaps.change(|r| r.extend(ranges(&[(32, 96, 3)])));
        assert_eq!(id(heaps.find(64, &mut snapshot)), Some(3));
        assert_eq!(snapshot.ranges.as_ptr(), storage);
    }

    #[test]
    fn snapshots_hold_no_heap_alive() {
        let heaps = ShaderHeaps::<u32>::default();
        let heap = Arc::new(7);
        heaps.register(0, 32, &heap);
        let mut snapshot = HeapSnapshot::default();
        assert_eq!(id(heaps.find(0, &mut snapshot)), Some(7));
        heaps.unregister(Arc::as_ptr(&heap));
        assert_eq!(Arc::strong_count(&heap), 1);
        drop(heap);
        assert!(
            snapshot
                .ranges
                .iter()
                .all(|(_, _, weak)| weak.upgrade().is_none())
        );
        assert_eq!(id(heaps.find(0, &mut snapshot)), None);
        assert!(snapshot.ranges.is_empty());
    }

    #[test]
    fn shader_slot_is_available_during_thread_teardown() {
        struct LateLookup(Registered, std::sync::mpsc::Sender<bool>);

        impl Drop for LateLookup {
            fn drop(&mut self) {
                let located = shader_slot(self.0.start)
                    .is_some_and(|(h, i)| std::ptr::eq(&*h, &*self.0) && i == 0);
                let _ = self.1.send(located);
            }
        }

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            thread_local! {
                static LATE: std::cell::OnceCell<LateLookup> = const { std::cell::OnceCell::new() };
            }
            LATE.with(|late| {
                let lookup =
                    late.get_or_init(|| LateLookup(Registered::new(heap_in_memory(1)), tx));
                assert!(shader_slot(lookup.0.start).is_some());
            });
        })
        .join()
        .unwrap();
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(true));
    }

    #[test]
    fn a_pinned_heap_outlives_its_final_release_until_the_pin_drops() {
        use std::sync::mpsc::channel;

        let heap = Arc::new(heap_in_memory(4));
        let (begin, finish) = (heap.start, heap.end());
        SHADER_HEAPS.register(begin, finish, &heap);
        let missing = Arc::downgrade(&heap);
        let current = Arc::into_raw(heap).cast::<Object>();
        object::add_ref(current);
        let current = current as usize;

        let (idle_ready, idle_ready_rx) = channel();
        let (idle_go, idle_go_rx) = channel::<()>();
        let idle = std::thread::spawn(move || {
            assert!(shader_slot(begin).is_some());
            idle_ready.send(()).unwrap();
            idle_go_rx.recv().unwrap();
            shader_slot(begin).is_none()
        });
        idle_ready_rx.recv().unwrap();

        let (pinned, pinned_rx) = channel();
        let (released, released_rx) = channel();
        let maintenance = std::thread::spawn(move || {
            let (heap, index) = shader_slot(begin + 32).unwrap();
            pinned.send(()).unwrap();
            released_rx.recv().unwrap();
            let retained = (
                index,
                heap.index(begin + 32),
                heap.start,
                heap.end(),
                heap.owns_memory(),
                Arc::strong_count(&heap.heap),
            );
            let unregistered = SHADER_HEAPS.find_live(begin).is_none();
            drop(heap);
            (retained, unregistered)
        });

        pinned_rx.recv().unwrap();
        let title = std::thread::spawn(move || release(current as This));
        assert_eq!(title.join().unwrap(), 0);
        assert_eq!(missing.strong_count(), 1);
        released.send(()).unwrap();
        let (retained, unregistered) = maintenance.join().unwrap();
        assert_eq!(retained, (1, Some(1), begin, finish, true, 1));
        assert!(unregistered);
        assert_eq!(missing.strong_count(), 0);
        assert!(missing.upgrade().is_none());
        idle_go.send(()).unwrap();
        assert!(idle.join().unwrap());
    }

    fn placed_heap(backing: &mut [u32]) -> (This, Weak<Heap>, u64) {
        let mut heap = *test_view_heap_with_count(4);
        heap.start = backing.as_mut_ptr() as u64;
        let heap = Arc::new(heap);
        let begin = heap.start;
        SHADER_HEAPS.register(begin, heap.end(), &heap);
        let missing = Arc::downgrade(&heap);
        let current = Arc::into_raw(heap).cast::<Object>();
        object::add_ref(current);
        (current, missing, begin)
    }

    #[test]
    fn a_placed_heap_final_release_waits_for_pinned_readers_before_the_title_frees_its_backing() {
        use std::sync::mpsc::channel;
        use std::time::Duration;

        const RECORD: [u32; 4] = [0x5EED_0001, 0x5EED_0002, 0x5EED_0003, 0x5EED_0004];
        let mut backing = vec![0u32; 32].into_boxed_slice();
        backing[8..12].copy_from_slice(&RECORD);
        let (current, missing, begin) = placed_heap(&mut backing);
        let current = current as usize;

        let (pinned, pinned_rx) = channel();
        let (returned, returned_rx) = channel();
        let reader = std::thread::spawn(move || {
            let (heap, index) = shader_slot(begin + 32).unwrap();
            pinned.send(()).unwrap();
            while SHADER_HEAPS.find_live(begin).is_some() {
                std::thread::yield_now();
            }
            let early = returned_rx.recv_timeout(Duration::from_millis(200)).is_ok();
            let read = (!early).then(|| read_record::<4>(begin + 32));
            drop(heap);
            (index, early, read)
        });

        pinned_rx.recv().unwrap();
        let title = std::thread::spawn(move || {
            let refs = release(current as This);
            returned.send(()).ok();
            backing.fill(0xDEAD_DEAD);
            drop(backing);
            refs
        });
        let (index, early, read) = reader.join().unwrap();
        assert_eq!(title.join().unwrap(), 0);
        assert_eq!((index, early, read), (1, false, Some(RECORD)));
        assert_eq!(missing.strong_count(), 0);
    }

    #[test]
    fn the_title_final_release_of_a_served_placed_heap_drops_heap_ahead_and_frees_the_heap() {
        let mut backing = vec![0u32; 32].into_boxed_slice();
        let (current, missing, begin) = placed_heap(&mut backing);
        crate::heapahead::serve_for_test(current as usize);
        object::add_ref(current);
        assert_eq!(release(current), 2);
        assert_eq!(crate::heapahead::served_for_test(), current as usize);
        assert!(SHADER_HEAPS.find_live(begin).is_some());
        assert_eq!(release(current), 0);
        assert_eq!(
            (crate::heapahead::served_for_test(), missing.strong_count()),
            (0, 0)
        );
        assert!(SHADER_HEAPS.find_live(begin).is_none());
        assert!(!crate::heapahead::forget(current as usize));
    }

    #[test]
    fn a_placed_heap_final_release_on_a_thread_holding_its_pin_returns() {
        let mut backing = vec![0u32; 32].into_boxed_slice();
        let (current, missing, begin) = placed_heap(&mut backing);
        let (pin, index) = shader_slot(begin).unwrap();
        assert_eq!(release(current), 0);
        assert_eq!((index, pin.start, missing.strong_count()), (0, begin, 1));
        drop(pin);
        assert_eq!(missing.strong_count(), 0);
    }

    #[test]
    fn a_failed_hand_out_leaves_no_heap_registered() {
        const COUNT: u32 = 7919;
        let descriptor = HeapDesc::views(COUNT);
        let unknown: Iid = [0xAB; 16];
        let mut current: This = std::ptr::null();
        assert_ne!(
            create_heap(std::ptr::null(), &descriptor, &unknown, &mut current),
            object::S_OK
        );
        assert!(current.is_null());
        assert_eq!(
            create_heap(
                std::ptr::null(),
                &descriptor,
                &HEAP_IIDS[0],
                std::ptr::null_mut()
            ),
            object::S_FALSE
        );
        assert!(
            SHADER_HEAPS
                .read()
                .iter()
                .all(|(_, _, heap)| heap.desc.count != COUNT)
        );
    }

    #[test]
    fn readers_keep_stable_ranges_and_refresh_reused_addresses() {
        let heaps = ShaderHeaps::<u32>::default();
        heaps.change(|r| r.extend(ranges(&[(0, 32, 1), (32, 64, 2)])));
        let prepared = std::sync::Barrier::new(5);
        let published = std::sync::Barrier::new(5);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let mut snapshot = HeapSnapshot::default();
                    let first = id(heaps.find(32, &mut snapshot));
                    prepared.wait();
                    let stable = (0..1024).all(|_| id(heaps.find(0, &mut snapshot)) == Some(1));
                    published.wait();
                    assert_eq!(first, Some(2));
                    assert!(stable);
                    assert_eq!(id(heaps.find(32, &mut snapshot)), Some(3));
                });
            }
            prepared.wait();
            for _ in 0..128 {
                heaps.change(|r| r.extend(ranges(&[(64, 96, 4)])));
                heaps.change(|r| r.truncate(2));
            }
            heaps.change(|r| r.truncate(1));
            heaps.change(|r| r.extend(ranges(&[(32, 64, 3)])));
            published.wait();
        });
    }

    #[test]
    fn saturated_generation_never_reuses_a_stale_address() {
        let mut heaps = ShaderHeaps::<u32>::default();
        *heaps.generation.get_mut() = u64::MAX - 1;
        let mut snapshot = HeapSnapshot::default();
        heaps.change(|r| r.extend(ranges(&[(0, 32, 1)])));
        assert_eq!(id(heaps.find(0, &mut snapshot)), Some(1));
        heaps.change(|r| r[0].2 = Arc::new(2));
        assert_eq!(id(heaps.find(0, &mut HeapSnapshot::default())), Some(2));
        assert_eq!(id(heaps.find(0, &mut snapshot)), Some(2));
        heaps.change(|r| r.clear());
        assert_eq!(id(heaps.find(0, &mut snapshot)), None);
    }

    #[test]
    fn releasing_a_cpu_only_heap_never_takes_the_registry_write_lock() {
        let (tx, rx) = std::sync::mpsc::channel();
        let retained = SHADER_HEAPS.read();
        let dropper = std::thread::spawn(move || {
            for (category, flag_bits) in [(2, SHADER_VISIBLE), (VIEWS_KIND, 0)] {
                let mut heap = heap_in_memory(1);
                heap.desc.kind = category;
                heap.desc.flags = flag_bits;
                let current = Arc::into_raw(Arc::new(heap)).cast::<Object>();
                object::add_ref(current);
                assert_eq!(release(current), 0);
            }
            let _ = tx.send(());
        });
        let finished = rx.recv_timeout(std::time::Duration::from_secs(2)).is_ok();
        drop(retained);
        dropper.join().unwrap();
        assert!(finished);
    }
}

#[cfg(test)]
mod release_tests {
    use super::{host::HostHeap, release_host};
    use std::cell::RefCell;
    use std::ptr;
    use std::sync::OnceLock;

    fn place(host: &HostHeap) -> usize {
        ptr::from_ref(host) as usize
    }

    #[test]
    fn a_host_heap_is_forgotten_at_its_own_place_before_it_is_retired() {
        velo_core::logging::init();
        crate::host::host().expect("software D3D12 device");
        let mut slot = OnceLock::new();
        assert!(slot.set(HostHeap::new(true, 16).map(Box::new)).is_ok());
        let location = slot
            .get()
            .and_then(Option::as_deref)
            .map(place)
            .expect("host sampler heap");
        let visited = RefCell::new(Vec::new());
        release_host(
            &mut slot,
            |host| visited.borrow_mut().push(("forgotten", place(host))),
            |_| visited.borrow_mut().push(("retired", 0)),
        );
        assert_eq!(*visited.borrow(), [("forgotten", location), ("retired", 0)]);
        assert!(slot.get().is_none());
    }

    #[test]
    fn a_heap_without_a_host_heap_forgets_and_retires_nothing() {
        let mut never_made = OnceLock::new();
        release_host(
            &mut never_made,
            |_| panic!("nothing to forget"),
            |_| panic!("nothing to retire"),
        );
        let mut rejected = OnceLock::new();
        assert!(rejected.set(None).is_ok());
        release_host(
            &mut rejected,
            |_| panic!("nothing to forget"),
            |_| panic!("nothing to retire"),
        );
    }
}

/// Bytes per descriptor, by heap type (views, samplers, render targets,
/// depth).
fn increment(category: u32) -> Option<u32> {
    [32, 16, 128, 128].get(category as usize).copied()
}

/// Device method.
pub(crate) extern "system" fn increment_size(_: This, category: u32) -> u32 {
    increment(category).unwrap_or(0)
}

/// What our render target views hold: the resource and the view
/// description, turned into a host view when a command uses them.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RtvRecord {
    tag: u32,
    described: u32,
    pub(crate) resource: This,
    desc: [u32; 6],
}
// SAFETY: plain words; `resource` is a title object's address, never
// followed through the record itself (a draw state keeps the records of
// the targets it set, and spare states are shared between threads).
unsafe impl Send for RtvRecord {}
const RTV_TAG: u32 = u32::from_le_bytes(*b"vRTV");
const _: () = assert!(size_of::<RtvRecord>() <= 112);

impl RtvRecord {
    /// Content key of the recorded view description (independent of reused host
    /// scratch CPU descriptor handles).
    pub(crate) fn view_key(&self) -> (u32, [u32; 6]) {
        (self.described, self.desc)
    }

    pub(crate) fn resolved_view_key(&self) -> Option<[u32; 6]> {
        self.host_desc(false)
    }

    /// The view description in the host's type (the same layout).
    pub(crate) fn desc(
        &self,
    ) -> Option<Win32::Graphics::Direct3D12::D3D12_RENDER_TARGET_VIEW_DESC> {
        self.host_desc(false)
    }

    /// The depth view description in the host's type (the same layout).
    pub(crate) fn depth_desc(
        &self,
    ) -> Option<Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC> {
        self.host_desc(true)
    }

    /// The description words as a host type, the format as the host has it.
    /// Without one, a typeless host copy gets a default view matching the
    /// title texture's dimension, multisample state, and slice count in the
    /// title's format; an explicit description with `Format == UNKNOWN (0)`
    /// likewise inherits the title's format so a typeless host copy never
    /// sees `DXGI_FORMAT_UNKNOWN` (`R21 ef166ce`).
    fn host_desc<T>(&self, depth: bool) -> Option<T> {
        assert!(size_of::<T>() <= size_of::<[u32; 6]>());
        let mut data_words = if self.described != 0 {
            let mut descriptor = self.desc;
            if descriptor[0] == 0
                && !self.resource.is_null()
                && resource::is_resource(self.resource)
                && let Some(owned) = resource::view_format(self.resource)
            {
                descriptor[0] = owned;
            }
            descriptor
        } else {
            resource::default_target_view_words(self.resource, depth)?
        };
        // A target or depth view: of a target, in its stand-in format.
        if data_words[0] != 0 {
            data_words[0] = resource::target_format(resource::pc_format(data_words[0]));
        }
        // SAFETY: both host view descriptions are 24 bytes in this layout.
        Some(unsafe { (&raw const data_words).cast::<T>().read_unaligned() })
    }
}

/// Device method: records the view at `handle` (descriptor memory).
pub(crate) extern "system" fn create_rtv(
    _: This,
    resource: This,
    descriptor: *const [u32; 6],
    raw_handle: u64,
) {
    if raw_handle == 0 {
        return;
    }
    // SAFETY: the title passes a description or null.
    let described = unsafe { descriptor.as_ref() };
    let record = RtvRecord {
        tag: RTV_TAG,
        described: u32::from(described.is_some()),
        resource,
        desc: described.copied().unwrap_or_default(),
    };
    // SAFETY: the handle is a descriptor slot, at least 112 bytes.
    unsafe { (raw_handle as *mut RtvRecord).write_unaligned(record) };
}

/// Device method: a depth view, recorded as render target views are.
pub(crate) extern "system" fn create_dsv(
    current: This,
    resource: This,
    descriptor: *const [u32; 6],
    raw_handle: u64,
) {
    create_rtv(current, resource, descriptor, raw_handle);
    if raw_handle != 0 {
        // SAFETY: just written by `create_rtv`.
        unsafe { (raw_handle as *mut u32).write_unaligned(DSV_TAG) };
    }
}
const DSV_TAG: u32 = u32::from_le_bytes(*b"vDSV");

/// A shader view or sampler as the title described it (descriptions in the
/// host's layout, kept as words), for the host to build its own from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum View {
    /// Constant buffer: GPU address and size.
    Constant(u64, u32),
    /// Shader resource: resource, description (none: the resource's own).
    Shader(usize, Option<std::sync::Arc<[u32; 10]>>),
    /// Unordered access: resource, counter resource, description.
    Unordered(usize, usize, Option<std::sync::Arc<[u32; 10]>>),
    Sampler(std::sync::Arc<[u32; 13]>),
    /// The console's own sampler description: flags, filters per axis,
    /// addressing, LOD and anisotropy settings, border color, then
    /// console-only tuning words.
    ConsoleSampler(std::sync::Arc<[u32; 27]>),
    /// A view of memory without a resource object: whether it is unordered
    /// access, the resource description, then the view's (the plain one
    /// followed by the memory address and console fields).
    Placed(bool, std::sync::Arc<[u32; 14]>, std::sync::Arc<[u32; 16]>),
}

const _: () = assert!(mem::size_of::<View>() <= 32);

thread_local! {
    static TLS_VIEW_10: std::cell::Cell<Option<std::sync::Arc<[u32; 10]>>> = const { std::cell::Cell::new(None) };
    static TLS_VIEW_13: std::cell::Cell<Option<std::sync::Arc<[u32; 13]>>> = const { std::cell::Cell::new(None) };
    static TLS_VIEW_14: std::cell::Cell<Option<std::sync::Arc<[u32; 14]>>> = const { std::cell::Cell::new(None) };
    static TLS_VIEW_16: std::cell::Cell<Option<std::sync::Arc<[u32; 16]>>> = const { std::cell::Cell::new(None) };
    static TLS_VIEW_27: std::cell::Cell<Option<std::sync::Arc<[u32; 27]>>> = const { std::cell::Cell::new(None) };
}

#[inline]
fn tls_arc<const N: usize>(
    slot: &'static LocalKey<Cell<Option<std::sync::Arc<[u32; N]>>>>,
    value: [u32; N],
) -> std::sync::Arc<[u32; N]> {
    slot.try_with(|cell| {
        let a = match cell.take() {
            Some(mut existing) => {
                if let Some(m) = std::sync::Arc::get_mut(&mut existing) {
                    *m = value;
                    existing
                } else {
                    std::sync::Arc::new(value)
                }
            }
            None => std::sync::Arc::new(value),
        };
        let result = std::sync::Arc::clone(&a);
        cell.set(Some(a));
        result
    })
    .unwrap_or_else(|_| std::sync::Arc::new(value))
}

impl View {
    #[inline]
    pub(crate) fn shader(resource: usize, descriptor: Option<[u32; 10]>) -> Self {
        Self::Shader(
            resource,
            descriptor.map(|this_descriptor| tls_arc(&TLS_VIEW_10, this_descriptor)),
        )
    }

    #[inline]
    pub(crate) fn unordered(
        resource: usize,
        counter: usize,
        descriptor: Option<[u32; 10]>,
    ) -> Self {
        Self::Unordered(
            resource,
            counter,
            descriptor.map(|this_descriptor| tls_arc(&TLS_VIEW_10, this_descriptor)),
        )
    }

    #[inline]
    pub(crate) fn placed(unordered: bool, resource: [u32; 14], descriptor: [u32; 16]) -> Self {
        Self::Placed(
            unordered,
            tls_arc(&TLS_VIEW_14, resource),
            tls_arc(&TLS_VIEW_16, descriptor),
        )
    }
}

impl View {
    /// Whether the view reads buffer memory (constant buffers, buffer views
    /// of resources or of memory): such views get host slots only for
    /// draws. So does an unordered-access view of a texture the title
    /// placed, which gets no host view on any path (`host::make`).
    pub(crate) fn is_buffer(&self) -> bool {
        const BUFFER: u32 = 1;
        match self {
            // A shader view of a texture the title placed has its host
            // texture whenever its record is there: the registry's
            // (`crate::texevents`), or the texture of the object at its
            // memory (`host::placed_texture`), whose bytes come at that
            // object's statements or from the card. Its slot is made at
            // the write.
            View::Placed(unordered, resource, _) => *unordered || resource[0] == BUFFER,
            View::Constant(..) => true,
            View::Shader(r, _) | View::Unordered(r, _, _) => {
                resource::buffer_bytes(*r as This).is_some()
            }
            View::Sampler(_) | View::ConsoleSampler(_) => false,
        }
    }
}

/// Every distinct view in use; a descriptor holds a tag, an index into it
/// and the entry's generation, which survive titles copying descriptors as
/// bytes. A view of a resource lives as long as the resource: when the
/// title releases it, its entries are freed for reuse under a new
/// generation, so descriptors (and host slots made from them) naming the
/// old one go stale instead of naming whatever is made at the same address
/// next.
///
/// Views without a resource object have nothing that releases them, and a
/// title copies descriptors as bytes, so nothing says when the last
/// descriptor naming an entry is gone: such entries were kept for the run.
/// The title writes some 14,000 constant buffer views a frame,
/// each at the address its constants have that frame: 2,450,139 entries
/// after four minutes of play, 1,047 MB with the index, and 11,000 more
/// every second. So the two kinds that carry an address are not
/// entries any more: their records name them whole ([`constant_words`],
/// [`placed_words`]), and the table holds only what is bounded: views of
/// resource objects (freed with the resource), samplers (as many as there
/// are sampler states), and the shapes of placed views (their descriptions
/// without the address: as many as the title has kinds of textures and
/// sizes of buffers, however often it moves them).
struct Views {
    /// Each entry's view and generation.
    list: Vec<(View, u32)>,
    index: FastMap<View, u32>,
    /// Entries naming each resource.
    by_resource: FastMap<usize, Vec<u32>>,
    free: Vec<u32>,
    /// Table entries of views with no resource, oldest first
    /// ([`Views::entry`]). A placed view that no longer fits in a record
    /// becomes one of these, and nothing else ever frees it.
    ownerless: VecDeque<(u32, u32)>,
    /// One bit an entry: an entry of [`Views::ownerless`] asked for again
    /// since it was queued or last passed over ([`Views::entry_kept`]).
    asked_again: Vec<u64>,
    /// How many shapes of views of placed memory there are
    /// ([`SHAPE_PAGES`]; the number of each: [`SHAPE_INDEX`]).
    shapes: usize,
}

static VIEWS: LazyLock<RwLock<Views>> = LazyLock::new(|| {
    RwLock::new(Views {
        list: Vec::new(),
        index: FastMap::default(),
        by_resource: FastMap::default(),
        free: Vec::new(),
        ownerless: VecDeque::new(),
        asked_again: Vec::new(),
        shapes: 0,
    })
});
const VIEW_TAG: u32 = u32::from_le_bytes(*b"vVIE");

/// A record is the tag and two words, `i` and `generation` (the host keeps
/// them as one 64-bit key per slot). The top two bits of `generation` say
/// what the other 62 bits are: 0, entry `i` of the table at that
/// generation; [`CONSTANT`], a constant buffer view, whole; [`PLACED`], a
/// view of placed memory: its address and the number of its shape; [`MIP`],
/// a view of a mip handle (`crate::mips`): the handle's generation and
/// index ([`crate::mips::RECORD_BITS`], in the place of the address) and
/// the number of its shape.
const KIND_SHIFT: u32 = 30;
/// Table generations stay below the kind bits (and above 0).
const GENERATIONS: u32 = (1 << KIND_SHIFT) - 1;
const CONSTANT: u32 = 1;
const PLACED: u32 = 2;
const MIP: u32 = 3;
/// Bits of a constant buffer view's address in its record: any address a
/// program can have. The 15 bits above them are its size.
const CONSTANT_ADDRESS_BITS: u32 = 47;
/// Bits of a placed view's address in its record: placed memory is title
/// memory, which lies below 1 TiB. The 22 bits above them number its shape.
const PLACED_ADDRESS_BITS: u32 = 40;
const SHAPES: usize = 1 << (62 - PLACED_ADDRESS_BITS);

/// A view of placed memory without its address: whether it is unordered
/// access, the resource description, and the view's words but the two that
/// hold the address (10 and 11).
type Shape = (bool, [u32; 14], [u32; 14]);

/// The shapes by number, in pages made as the numbers reach them. A shape
/// is written once, under [`VIEWS`]' lock, before any record names its
/// number, and stays: a record's shape is read with no lock ([`shape_at`]).
static SHAPE_PAGES: [std::sync::OnceLock<Box<[std::sync::OnceLock<Shape>]>>; SHAPES / SHAPE_PAGE] =
    [const { std::sync::OnceLock::new() }; SHAPES / SHAPE_PAGE];
const SHAPE_PAGE: usize = 1 << 10;

/// The shape numbered `n`.
fn shape_at(number: usize) -> Option<&'static Shape> {
    SHAPE_PAGES
        .get(number / SHAPE_PAGE)?
        .get()?
        .get(number % SHAPE_PAGE)?
        .get()
}

/// The shapes' numbers by their words' hash ([`shape_hash`]), read with no
/// lock: at the place a hash begins and the places after it, a shape's
/// number and one; 0 ends the search. A place is stored once, under
/// [`VIEWS`]' lock, after its shape is in its page. Twice as many places as
/// shapes, so a search ends. (The shapes are as many as the title has sizes
/// of buffers bound by address, hundreds of thousands in a session, and a
/// thread's own list holds few of them: what it does not hold is found
/// here, without the lock every recording thread would wait for.)
static SHAPE_INDEX: [std::sync::atomic::AtomicU32; SHAPES * 2] =
    [const { std::sync::atomic::AtomicU32::new(0) }; SHAPES * 2];

/// `VELO_DESC_SHAPE_FAST=0` disables 64-bit paired `shape_hash` and
/// single-lookup `named_words` fast path (default ON).
#[inline]
fn desc_shape_fast_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VELO_DESC_SHAPE_FAST")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

/// A shape's hash: its low bits place it in a thread's [`SHAPE_NUMBERS`],
/// its high bits in [`SHAPE_INDEX`].
#[inline]
fn shape_hash(shape: &Shape) -> u64 {
    let mut h = u64::from(shape.0);
    if desc_shape_fast_on() {
        for pair in shape.1.chunks_exact(2) {
            let w = u64::from(pair[0]) | (u64::from(pair[1]) << 32);
            h = (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            h ^= h >> 29;
        }
        for pair in shape.2.chunks_exact(2) {
            let w = u64::from(pair[0]) | (u64::from(pair[1]) << 32);
            h = (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            h ^= h >> 29;
        }
        return h;
    }
    for &data_word in shape.1.iter().chain(&shape.2) {
        h = (h ^ u64::from(data_word)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 29;
    }
    h
}

/// The number of `shape`, whose hash is `h`, from [`SHAPE_INDEX`]; the
/// place for its number if it has none.
fn shape_indexed(shape: &Shape, number: u64) -> Result<u32, usize> {
    const _: () = assert!((SHAPES * 2).is_power_of_two());
    let mut location = (number >> (64 - (SHAPES * 2).trailing_zeros())) as usize;
    loop {
        match SHAPE_INDEX[location].load(std::sync::atomic::Ordering::Acquire) {
            0 => return Err(location),
            n if shape_at(n as usize - 1) == Some(shape) => return Ok(n - 1),
            _ => location = (location + 1) % (SHAPES * 2),
        }
    }
}

/// Places of a thread's [`SHAPE_NUMBERS`].
const SHAPE_NUMBERS_KEPT: usize = 1 << 9;

/// Shapes numbered, by where the number was had: the thread's own list,
/// [`SHAPE_INDEX`], under [`VIEWS`]' lock (diagnostics builds).
#[cfg(feature = "diagnostics")]
static SHAPES_NUMBERED: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The report's line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn shapes_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let [own, indexed, locked] =
        [0, 1, 2].map(|item| SHAPES_NUMBERED[item].swap(0, Relaxed) as f64 / frames);
    tracing::debug!(
        "  placed views' shapes numbered per frame: {own:.0} from the thread's own list, {indexed:.0} from the index, \
         {locked:.1} under the views' lock"
    );
}

thread_local! {
    /// The numbers of the shapes the thread named last, each at the place
    /// its words hash to: a shape's number never changes, so the title's
    /// creates of placed views mostly find it here, with no lock.
    static SHAPE_NUMBERS: std::cell::RefCell<Vec<Option<(Shape, u32)>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The number of `shape` ([`Views::shape`]): from the thread's own list
/// where it is there, else from [`SHAPE_INDEX`], and under [`VIEWS`]' lock
/// only for a shape that has none yet.
fn shape_number(shape: Shape) -> Option<u32> {
    let shape_hash_result = shape_hash(&shape);
    shape_number_hashed(shape, shape_hash_result)
}

fn shape_number_hashed(shape: Shape, number: u64) -> Option<u32> {
    #[cfg(feature = "diagnostics")]
    let had = |by: usize| SHAPES_NUMBERED[by].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let location = number as usize & (SHAPE_NUMBERS_KEPT - 1);
    let known = SHAPE_NUMBERS.with_borrow(|retained| match retained.get(location) {
        Some(Some((s, n))) if *s == shape => Some(*n),
        _ => None,
    });
    if known.is_some() {
        #[cfg(feature = "diagnostics")]
        had(0);
        return known;
    }
    let n = match shape_indexed(&shape, number) {
        Ok(n) => {
            #[cfg(feature = "diagnostics")]
            had(1);
            n
        }
        Err(_) => {
            #[cfg(feature = "diagnostics")]
            had(2);
            VIEWS
                .write()
                .unwrap_or_else(|error| error.into_inner())
                .shape(shape, number)?
        }
    };
    SHAPE_NUMBERS.with_borrow_mut(|retained| {
        if retained.is_empty() {
            retained.resize(SHAPE_NUMBERS_KEPT, None);
        }
        retained[location] = Some((shape, n));
    });
    Some(n)
}

/// Whether `shape` (whose hash is `h`) already has a number, from the
/// thread's own list or [`SHAPE_INDEX`], with no lock and none numbered.
fn shape_known(shape: &Shape, number: u64) -> Option<u32> {
    let location = number as usize & (SHAPE_NUMBERS_KEPT - 1);
    let known = SHAPE_NUMBERS.with_borrow(|retained| match retained.get(location) {
        Some(Some((s, n))) if s == shape => Some(*n),
        _ => None,
    });
    if known.is_some() {
        return known;
    }
    let shape_indexed_result = shape_indexed(shape, number).ok()?;
    if desc_shape_fast_on() {
        SHAPE_NUMBERS.with_borrow_mut(|retained| {
            if retained.is_empty() {
                retained.resize(SHAPE_NUMBERS_KEPT, None);
            }
            retained[location] = Some((*shape, shape_indexed_result));
        });
    }
    Some(shape_indexed_result)
}

/// (`VELO_VIEW_SHAPES`, [`setnames`]) The record words of `view`, a placed
/// buffer view at `address` of shape `shape`: a ring name for a view of
/// per-frame memory whose shape has no number and was not seen in earlier
/// frames, else the shape's number and the address as before.
fn named_words(resource_view: &View, shape: Shape, address: u64) -> Option<[u32; 2]> {
    let shape_hash_result = shape_hash(&shape);
    if desc_shape_fast_on() {
        return named_words_hashed(resource_view, shape, shape_hash_result, address);
    }
    if shape_known(&shape, shape_hash_result).is_some()
        || !stage::per_frame(resource_view)
        || setnames::recurring(shape_hash_result)
    {
        return shape_number(shape).map(|item| placed_words(item, address));
    }
    if let Some(name) = setnames::name(resource_view) {
        return Some(placed_words(setnames::FRAMED_SHAPE, name));
    }
    shape_number(shape).map(|item| placed_words(item, address))
}

fn named_words_hashed(
    resource_view: &View,
    shape: Shape,
    number: u64,
    address: u64,
) -> Option<[u32; 2]> {
    if let Some(n) = shape_known(&shape, number) {
        return Some(placed_words(n, address));
    }
    if !stage::per_frame(resource_view) || setnames::recurring(number) {
        return shape_number_hashed(shape, number).map(|item| placed_words(item, address));
    }
    if let Some(name) = setnames::name(resource_view) {
        return Some(placed_words(setnames::FRAMED_SHAPE, name));
    }
    shape_number_hashed(shape, number).map(|item| placed_words(item, address))
}

/// Zero-`Arc` placed-buffer variant of [`named_words_hashed`]: builds the
/// `View` only when a per-frame view needs a `setnames::name` ring slot.
fn named_words_placed_buffer(
    unordered: bool,
    resource: &[u32; 14],
    descriptor: &[u32; 16],
    shape: Shape,
    number: u64,
    address: u64,
) -> Option<[u32; 2]> {
    if let Some(n) = shape_known(&shape, number) {
        return Some(placed_words(n, address));
    }
    if !stage::per_frame_placed(unordered, resource, descriptor) || setnames::recurring(number) {
        return shape_number_hashed(shape, number).map(|item| placed_words(item, address));
    }
    if let Some(name) = setnames::name(&View::placed(unordered, *resource, *descriptor)) {
        return Some(placed_words(setnames::FRAMED_SHAPE, name));
    }
    shape_number_hashed(shape, number).map(|item| placed_words(item, address))
}

/// Whether the record words `i`, `generation` name a view by the ring of
/// `VELO_VIEW_SHAPES` ([`setnames`]).
fn is_ring_named(number: u32, generation: u32) -> bool {
    generation >> KIND_SHIFT == PLACED
        && (payload(number, generation) >> PLACED_ADDRESS_BITS) as u32 == setnames::FRAMED_SHAPE
        && setnames::on()
}

/// Views named whole in their records since the start: constant buffer
/// views, views of placed memory (for the memory line of a diagnostics
/// build; the title's recording threads name tens of thousands a frame,
/// and a count all of them write is a line of memory they pass between
/// them).
#[cfg(feature = "diagnostics")]
static NAMED_WHOLE: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The two record words of the 62 bits `payload` of kind `kind`.
fn kind_words(category: u32, payload: u64) -> [u32; 2] {
    [
        payload as u32,
        category << KIND_SHIFT | (payload >> 32) as u32,
    ]
}

/// The 62 bits two record words carry beside their kind.
fn payload(number: u32, generation: u32) -> u64 {
    u64::from(generation & GENERATIONS) << 32 | u64::from(number)
}

/// The record words that name the constant buffer view of `size` bytes at
/// `address` whole; `None` if they cannot: an address past 47 bits, or a
/// size of 16 KiB or more that is no multiple of 256 or reaches 4 MiB (the
/// size has 15 bits: bytes below 16 KiB, else units of 256 bytes). Such a
/// view is a table entry.
fn constant_words(address: u64, size: u32) -> Option<[u32; 2]> {
    if address >> CONSTANT_ADDRESS_BITS != 0 {
        return None;
    }
    let code = if size < 1 << 14 {
        u64::from(size)
    } else if size.is_multiple_of(256) && size >> 8 < 1 << 14 {
        1 << 14 | u64::from(size >> 8)
    } else {
        return None;
    };
    Some(kind_words(
        CONSTANT,
        code << CONSTANT_ADDRESS_BITS | address,
    ))
}

/// The constant buffer view [`constant_words`] named.
fn constant_of(number: u32, generation: u32) -> View {
    let payload = payload(number, generation);
    let code = (payload >> CONSTANT_ADDRESS_BITS) as u32;
    let size = if code >> 14 == 0 {
        code
    } else {
        (code & 0x3fff) << 8
    };
    View::Constant(payload & ((1 << CONSTANT_ADDRESS_BITS) - 1), size)
}

/// Zeroes struct padding and unused union tail words in a placed view
/// description so uninitialized stack bytes from the title do not create
/// distinct [`Shape`] entries for identical views.
fn normalize_placed_desc(unordered: bool, descriptor: &[u32; 16]) -> [u32; 16] {
    let mut output = [0u32; 16];
    let consumed = if unordered {
        match descriptor[1] {
            1 => 9,  // Buffer (words 0..9; word 9 is tail padding)
            2 => 3,  // Texture1D
            3 => 5,  // Texture1DArray
            4 => 4,  // Texture2D
            5 => 6,  // Texture2DArray
            8 => 5,  // Texture3D
            _ => 10, // Unknown dimension: keep all 10 view words
        }
    } else {
        match descriptor[1] {
            1 => 9,  // Buffer (word 3 padding, words 4..9 fields, word 9 tail padding)
            2 => 7,  // Texture1D
            3 => 9,  // Texture1DArray
            4 => 8,  // Texture2D
            5 => 10, // Texture2DArray
            6 => 4,  // Texture2DMS
            7 => 6,  // Texture2DMSArray
            8 => 7,  // Texture3D
            9 => 7,  // TextureCube
            10 => 9, // TextureCubeArray
            11 => 6, // RaytracingAccelerationStructure
            _ => 10, // Unknown dimension: keep all 10 view words
        }
    };
    output[..consumed].copy_from_slice(&descriptor[..consumed]);
    if !unordered {
        // Alignment padding between Shader4ComponentMapping (offset 8) and the 8-byte-aligned union (offset 16).
        output[3] = 0;
    }
    output[10] = descriptor[10];
    output[11] = descriptor[11];
    // Words 12..16 are console-only trailing fields never read by the host layer.
    output
}

/// A placed view's shape and its address.
fn shape_of(unordered: bool, resource: &[u32; 14], descriptor: &[u32; 16]) -> (Shape, u64) {
    let resource = resource::placed_desc_key(resource);
    let descriptor = normalize_placed_desc(unordered, descriptor);
    let mut remainder = [0u32; 14];
    remainder[..10].copy_from_slice(&descriptor[..10]);
    remainder[10..].copy_from_slice(&descriptor[12..]);
    (
        (unordered, resource, remainder),
        u64::from(descriptor[10]) | u64::from(descriptor[11]) << 32,
    )
}

/// The record words that name the view of placed memory at `address` with
/// shape number `shape`.
fn placed_words(shape: u32, address: u64) -> [u32; 2] {
    kind_words(PLACED, u64::from(shape) << PLACED_ADDRESS_BITS | address)
}

/// The view of placed memory [`placed_words`] named, or of a mip handle
/// [`mip_words`] named.
fn placed_of(number: u32, generation: u32) -> Option<View> {
    let payload = payload(number, generation);
    let bit_pattern = payload & ((1 << PLACED_ADDRESS_BITS) - 1);
    if is_ring_named(number, generation) {
        return setnames::view(bit_pattern);
    }
    let address = if generation >> KIND_SHIFT == MIP {
        mips::from_record(bit_pattern)
    } else {
        bit_pattern
    };
    let &(unordered, resource, remainder) = shape_at((payload >> PLACED_ADDRESS_BITS) as usize)?;
    let mut descriptor = [0u32; 16];
    descriptor[..10].copy_from_slice(&remainder[..10]);
    (descriptor[10], descriptor[11]) = (address as u32, (address >> 32) as u32);
    descriptor[12..].copy_from_slice(&remainder[10..]);
    Some(View::placed(unordered, resource, descriptor))
}

/// The record words that name the view of the mip handle `handle` with
/// shape number `shape`: the handle's [`crate::mips::RECORD_BITS`] bits
/// where a placed view has its address.
fn mip_words(shape: u32, raw_handle: u64) -> [u32; 2] {
    const _: () = assert!(RECORD_BITS == PLACED_ADDRESS_BITS);
    kind_words(
        MIP,
        u64::from(shape) << PLACED_ADDRESS_BITS | mips::to_record(raw_handle),
    )
}

/// How many table entries of views without a resource are kept
/// ([`Views::ownerless`]). Once the shapes of placed views are full (the
/// title makes far more of them than it has kinds of textures when their
/// padding is left as the stack held it: 4,194,304 after half an hour),
/// every placed view it writes becomes such an entry, some 15,000 a second.
/// Kept for the run they took 16.7 GB after 70 minutes and the frame time
/// doubled, which is the slowdown and the stuttering sound after long play.
/// A descriptor names the view it was written with for a frame or a few, so
/// the oldest of a million are long out of use. `VELO_OWNERLESS_VIEWS=<n>`
/// keeps `n` (0: all, as before).
fn ownerless_cap() -> usize {
    static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        env::var("VELO_OWNERLESS_VIEWS")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(2 << 20)
    })
}

impl Views {
    /// The number of `shape`, a new one if it is not there yet; `None` when
    /// the shapes are full (the view is then a table entry).
    fn shape(&mut self, shape: Shape, number: u64) -> Option<u32> {
        // (Another thread may have numbered it since the caller looked.)
        let place = match shape_indexed(&shape, number) {
            Ok(n) => return Some(n),
            Err(place) => place,
        };
        // (The last number is the ring's, `setnames::FRAMED_SHAPE`, while it is on.)
        if self.shapes >= if setnames::on() { SHAPES - 1 } else { SHAPES } {
            return None;
        }
        let location = self.shapes;
        let page = SHAPE_PAGES[location / SHAPE_PAGE].get_or_init(|| {
            (0..SHAPE_PAGE)
                .map(|_| std::sync::OnceLock::new())
                .collect()
        });
        let _ = page[location % SHAPE_PAGE].set(shape);
        self.shapes += 1;
        SHAPE_INDEX[place].store(location as u32 + 1, std::sync::atomic::Ordering::Release);
        Some(location as u32)
    }

    /// The record words of `view` as a table entry: its entry (a new or a
    /// freed one if the view is not there yet) and that entry's generation.
    fn entry(&mut self, resource_view: View) -> [u32; 2] {
        self.entry_kept(resource_view, ownerless_cap())
    }

    /// [`entry`](Self::entry), keeping at most `cap` entries of views
    /// without a resource (0: all).
    ///
    /// Past the cap the oldest entry goes, unless the title asked for its
    /// view again since it was queued: that one is queued again (a second
    /// chance) and the next oldest is looked at. Evicting by creation alone
    /// dropped a view the title was still using, as on a drive back into
    /// an area seen before, whose slots then read as no view (#3237/#3438).
    /// Each entry is passed over at most once for each time it is asked for again.
    fn entry_kept(&mut self, view: View, limit: usize) -> [u32; 2] {
        let ownerless =
            view.resources() == [0, 0] && matches!(view, View::Constant(..) | View::Placed(..));
        let renewed = !self.index.contains_key(&view);
        let data_words = self.entry_made(view);
        if !ownerless {
            return data_words;
        }
        let i = data_words[0] as usize;
        if self.asked_again.len() <= i / 64 {
            self.asked_again.resize(i / 64 + 1, 0);
        }
        let bit = 1u64 << (i % 64);
        if !renewed {
            self.asked_again[i / 64] |= bit;
            return data_words;
        }
        self.asked_again[i / 64] &= !bit;
        // Room is made before the new entry is queued, so it is never the
        // one passed over to.
        while limit != 0 && self.ownerless.len() >= limit {
            let (oi, generation) = self.ownerless.pop_front().expect("as long as cap");
            let (data_word, obit) = (oi as usize / 64, 1u64 << (oi % 64));
            let current = self
                .list
                .get(oi as usize)
                .is_some_and(|&(_, value)| value == generation);
            if current && self.asked_again[data_word] & obit != 0 {
                self.asked_again[data_word] &= !obit;
                self.ownerless.push_back((oi, generation));
            } else {
                self.free_ownerless(oi, generation);
            }
        }
        self.ownerless.push_back((data_words[0], data_words[1]));
        data_words
    }

    /// Frees entry `i` if it still holds the view it had at `generation`
    /// (it may have been freed and made again for another view since).
    /// A slot still naming that generation reads as no view. The host
    /// descriptor stays until the title writes the slot again: these are
    /// the oldest of a million, and a placed view is rewritten within a
    /// frame, so telling the heap pass to remake them would null a slot
    /// the title has not replaced yet.
    fn free_ownerless(&mut self, number: u32, generation: u32) {
        let Some((resource_view, current)) = self.list.get(number as usize).cloned() else {
            return;
        };
        if current != generation || self.index.get(&resource_view) != Some(&number) {
            return;
        }
        self.index.remove(&resource_view);
        self.list[number as usize].1 = ((generation + 1) & GENERATIONS).max(1);
        self.free.push(number);
        stage::forgot(number, generation);
    }

    fn entry_made(&mut self, resource_view: View) -> [u32; 2] {
        let i = match self.index.get(&resource_view) {
            Some(&i) => i,
            None => {
                let i = match self.free.pop() {
                    Some(i) => {
                        self.list[i as usize].0 = resource_view.clone();
                        i
                    }
                    None => {
                        self.list.push((resource_view.clone(), 1));
                        self.list.len() as u32 - 1
                    }
                };
                for item in resource_view
                    .resources()
                    .into_iter()
                    .filter(|&item| item != 0)
                {
                    self.by_resource.entry(item).or_default().push(i);
                }
                self.index.insert(resource_view, i);
                i
            }
        };
        [i, self.list[i as usize].1]
    }
}

/// The two words that name `view` in a record: the view itself where its
/// kind allows ([`Views`]), else its table entry.
fn words_for(resource_view: &View) -> [u32; 2] {
    match resource_view {
        View::Constant(address, size) => {
            if let Some(data_words) = constant_words(*address, *size) {
                #[cfg(feature = "diagnostics")]
                NAMED_WHOLE[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return data_words;
            }
        }
        View::Placed(unordered, resource, descriptor) => {
            let (shape, address) = shape_of(*unordered, resource, descriptor);
            if mips::is_handle(address)
                && let Some(shape) = shape_number(shape)
            {
                return mip_words(shape, address);
            }
            if setnames::on()
                && address >> PLACED_ADDRESS_BITS == 0
                && resource[0] == 1
                && let Some(data_words) = named_words(resource_view, shape, address)
            {
                return data_words;
            }
            if address >> PLACED_ADDRESS_BITS == 0
                && let Some(shape) = shape_number(shape)
            {
                #[cfg(feature = "diagnostics")]
                NAMED_WHOLE[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return placed_words(shape, address);
            }
        }
        _ => {}
    }
    interned_words(resource_view)
}

fn interned_words(resource_view: &View) -> [u32; 2] {
    // Fast read-lock lookup: avoids exclusive lock contention across 8
    // recording workers for the 99%+ of views already interned in `VIEWS`.
    {
        let views = VIEWS.read().unwrap_or_else(|error| error.into_inner());
        if let Some(&i) = views.index.get(resource_view) {
            return [i, views.list[i as usize].1];
        }
    }
    VIEWS
        .write()
        .unwrap_or_else(|error| error.into_inner())
        .entry(resource_view.clone())
}

/// Zero-`Arc` placed-buffer variant of [`words_for_placed_normalized`]
/// (`resource[0] == 1`): the same words without building a `View` unless
/// the view is interned or ring-named.
fn placed_buffer_words(unordered: bool, resource: &[u32; 14], descriptor: &[u32; 16]) -> [u32; 2] {
    let (shape, address) = shape_of(unordered, resource, descriptor);
    let shape_hash_result = shape_hash(&shape);
    if mips::is_handle(address)
        && let Some(n) = shape_number_hashed(shape, shape_hash_result)
    {
        return mip_words(n, address);
    }
    if address >> PLACED_ADDRESS_BITS == 0 {
        if setnames::on()
            && let Some(data_words) = named_words_placed_buffer(
                unordered,
                resource,
                descriptor,
                shape,
                shape_hash_result,
                address,
            )
        {
            return data_words;
        }
        if let Some(n) = shape_number_hashed(shape, shape_hash_result) {
            #[cfg(feature = "diagnostics")]
            NAMED_WHOLE[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return placed_words(n, address);
        }
    }
    interned_words(&View::placed(unordered, *resource, *descriptor))
}

fn words_for_placed_normalized(resource_view: &View) -> [u32; 2] {
    let View::Placed(unordered, resource, descriptor) = resource_view else {
        return words_for(resource_view);
    };
    let (shape, address) = shape_of(*unordered, resource, descriptor);
    let shape_hash_result = shape_hash(&shape);
    if mips::is_handle(address)
        && let Some(n) = shape_number_hashed(shape, shape_hash_result)
    {
        return mip_words(n, address);
    }
    if address >> PLACED_ADDRESS_BITS == 0 {
        if setnames::on()
            && resource[0] == 1
            && let Some(data_words) =
                named_words_hashed(resource_view, shape, shape_hash_result, address)
        {
            return data_words;
        }
        if let Some(n) = shape_number_hashed(shape, shape_hash_result) {
            #[cfg(feature = "diagnostics")]
            NAMED_WHOLE[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return placed_words(n, address);
        }
    }
    interned_words(resource_view)
}

/// For the memory line: the distinct views kept ([`Views`]), those of them
/// free for reuse, and the bytes the table and its index hold for them (an
/// estimate: an entry of the table, and one of the index with its share of
/// a tree node; the shapes, and the pages of their index); then the entries that are constant
/// buffer views and views of placed memory (those that did not fit a
/// record), the shapes of
/// placed views kept, and the views named whole in their records since the
/// start: constant buffer views, views of placed memory.
#[cfg(feature = "diagnostics")]
pub(crate) fn views_kept() -> [u64; 8] {
    use std::sync::atomic::Ordering::Relaxed;
    let views = VIEWS.read().unwrap_or_else(|error| error.into_inner());
    let each = size_of::<(View, u32)>() as u64;
    let shape = size_of::<Shape>() as u64;
    let (mut constants, mut positioned) = (0, 0);
    for (resource_view, _) in &views.list {
        match resource_view {
            View::Constant(..) => constants += 1,
            View::Placed(..) => positioned += 1,
            _ => {}
        }
    }
    [
        views.list.len() as u64,
        views.free.len() as u64,
        views.list.capacity() as u64 * each
            + views.index.len() as u64 * each * 3 / 2
            + views.shapes.next_multiple_of(SHAPE_PAGE) as u64 * shape
            // (The index: a page for each shape until all its pages are touched.)
            + (views.shapes as u64 * 4096).min(SHAPES as u64 * 8),
        constants,
        positioned,
        views.shapes as u64,
        NAMED_WHOLE[0].load(Relaxed),
        NAMED_WHOLE[1].load(Relaxed),
    ]
}

impl View {
    /// The resource objects the view names.
    fn resources(&self) -> [usize; 2] {
        match *self {
            View::Shader(r, _) => [r, 0],
            View::Unordered(r, counter, _) => [r, counter],
            _ => [0, 0],
        }
    }

    /// The texture object the view is of, if that texture has no host copy
    /// yet (`crate::resource::host_waits`): a slot written with such a
    /// view is left null until the texture is first used.
    fn waiting_texture(&self) -> Option<usize> {
        match *self {
            View::Shader(r, _) | View::Unordered(r, _, _) if resource::host_waits(r as This) => {
                Some(r)
            }
            _ => None,
        }
    }
}

/// Title slots (their handles) written with a view of a texture object
/// that had no host copy then, by texture. A title texture gets its host
/// copy on first use (`resource.rs` `Hosted`), and the title
/// writes each texture's views into its view heap when it creates the
/// texture: making those host slots would make every host copy at once.
/// They are made when the texture is: translated shaders index the heap
/// directly, so a slot is not always made again by the draw that reads it.
/// A texture the title fills gets its copy for them when it has both a
/// statement of the title's and a slot here, whichever comes second: at the
/// view's write if the statement stands (`host::HostHeap::mirror_by`), at
/// the statement if slots wait (`crate::texevents` `feed`). With no
/// statement its slots stay null, which read the zeros its copy would hold.
static WAITING: Mutex<BTreeMap<usize, Vec<u64>>> = Mutex::new(BTreeMap::new());

/// Textures given their host copy since [`make_waiting`] last ran.
static MADE_LATE: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Textures the title fills and has stated written whose view a slot made
/// inside a submission's drain was found to hold, with no host copy
/// ([`stated_late`]): the next submission makes their copies.
static STATED_LATE: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// A slot made inside a submission's drain holds a view of `resource`, a
/// texture the title fills and has stated written, which has no host copy.
/// Made there, the copy's fill (`crate::texevents` `object_made`) would be
/// sent with the next submission, behind the lists this one sends: the slot
/// waits ([`wait_for`]) and the next submission makes the copy, then the
/// slot, then sends the fill ([`make_waiting`], `Host::object_send`).
/// So does a slot whose write found no statement and whose texture was
/// stated written before the slot was waiting: that statement found no slot
/// (`host::HostHeap::mirror_by`).
pub(crate) fn stated_late(resource: usize) {
    STATED_LATE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(resource);
}

/// Whether slots wait for the host copy of texture `resource` ([`WAITING`]).
pub(crate) fn waits(resource: usize) -> bool {
    WAITING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&resource)
        .is_some_and(|slots| !slots.is_empty())
}

/// Diagnostics, since the start: what the title's statements made.
/// Slots made at
/// the write of a shader view the title placed at an object's memory, and
/// those of them the host made no view for; host copies of textures the
/// title fills made at a view's write because the title had stated them
/// written, and such views found by a slot made inside a drain (left to
/// the next submission); host copies made at a statement because slots
/// waited for them.
#[cfg(feature = "diagnostics")]
pub(crate) static MAKINGS: [std::sync::atomic::AtomicU64; 5] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 5];
#[cfg(feature = "diagnostics")]
pub(crate) const PLACED_AT_WRITE: usize = 0;
#[cfg(feature = "diagnostics")]
pub(crate) const PLACED_AT_WRITE_NULL: usize = 1;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_AT_WRITE: usize = 2;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_LEFT_BY_DRAIN: usize = 3;
#[cfg(feature = "diagnostics")]
pub(crate) const COPY_AT_STATEMENT: usize = 4;

/// The report's line of [`MAKINGS`] (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn makings_line() {
    let [placed, null, write, drain, statement] = MAKINGS
        .each_ref()
        .map(|item| item.load(std::sync::atomic::Ordering::Relaxed));
    tracing::debug!(
        "texture views made at the title's statements since the start: {placed} slots made at the write of a view \
         placed at an object's memory ({null} of them null: the host made no view); host copies of textures the \
         title fills made because the title had stated them written: {write} at a view's write ({drain} more found \
         by a slot made inside a drain and left to the next submission), {statement} at the statement for slots \
         that waited"
    );
}

/// Title texture `resource` was given its host copy (called under that
/// texture's own lock: nothing else is locked here).
pub(crate) fn texture_made(resource: usize) {
    MADE_LATE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(resource);
}

/// The slot at `handle` was written with a view of texture `resource`,
/// which has no host copy: it waits for one.
#[inline(never)]
fn wait_for(resource: usize, raw_handle: u64) {
    /// A texture with more slots waiting than this is in use for all we
    /// know (its views are being copied about): its host copy is made.
    const MOST: usize = 64;
    let many = {
        let mut waiting = WAITING.lock().unwrap_or_else(|error| error.into_inner());
        let slots = waiting.entry(resource).or_default();
        if !slots.contains(&raw_handle) {
            slots.push(raw_handle);
        }
        slots.len() > MOST
    };
    if many {
        // Makes it, and notes it made.
        let _ = resource::host_copy(resource as This);
    } else if !resource::host_waits(resource as This) {
        // Made by another thread since the slot was looked at: that making
        // may have been taken by `make_waiting` before this slot was noted.
        texture_made(resource);
    }
}

/// Makes the host slots that waited for a texture's host copy, for the
/// textures made since the last call. Called before a submission runs, by
/// the thread that submits: a slot is read when a list runs.
pub(crate) fn make_waiting() {
    // The copies a drain left to this submission ([`stated_late`]), first:
    // each making notes its texture made, for the slots below.
    let stated = mem::take(
        &mut *STATED_LATE
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
    );
    for resource in stated {
        resource::host_copy_stated(resource as This);
    }
    let created = mem::take(&mut *MADE_LATE.lock().unwrap_or_else(|error| error.into_inner()));
    for resource in created {
        let handles = WAITING
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&resource);
        for raw_handle in handles.into_iter().flatten() {
            // Only if the slot still holds a view of that texture: the
            // title may have written it since (and a view of another
            // texture without a host copy must go on waiting).
            // (Looked up first: the handle is read only while its heap is
            // there.)
            let Some((heap, index)) = shader_slot(raw_handle) else {
                continue;
            };
            let same = match view(raw_handle) {
                Some(View::Shader(r, _) | View::Unordered(r, _, _)) => r == resource,
                _ => false,
            };
            if same && let Some(Some(host)) = heap.host.get() {
                host.mirror(index, raw_handle, true);
            }
        }
    }
}

fn record(raw_handle: u64, resource_view: View) {
    if write_record(raw_handle, resource_view) {
        mirror(raw_handle, host::By::Write);
    }
}

/// Writes `view`'s record at `handle` without making the host slot. False
/// for no slot.
fn write_record(raw_handle: u64, view: View) -> bool {
    if raw_handle == 0 {
        return false;
    }
    // A sampler's slot is 16 bytes; a view's 32, whose words past the
    // record carry nothing.
    let carried = (!matches!(view, View::Sampler(_) | View::ConsoleSampler(_))).then_some([0; 5]);
    let [i, generation] = words_for(&view);
    write_words(raw_handle, i, generation, carried);
    true
}

/// Writes the record words of view entry `i` of `generation` at `handle`
/// (not 0); in a view's slot (32 bytes) with the five words `carried`
/// after them ([`Record::carried`]).
fn write_words(raw_handle: u64, number: u32, generation: u32, carried: Option<[u32; 5]>) {
    // A view made straight into a persistent table in a rewrite.
    tablefill::will_write(raw_handle, 1);
    write_words_in_table(raw_handle, number, generation, carried);
}

/// The caller already took the persistent table's rewrite lock before
/// acquiring any host heap lock.
fn write_words_in_table(raw_handle: u64, number: u32, generation: u32, carried: Option<[u32; 5]>) {
    let _writing = writing(raw_handle);
    match carried {
        Some([left, right, c, d, e]) => {
            // SAFETY: the handle is a view's 32-byte slot, under its write guard.
            unsafe {
                store_words(
                    raw_handle,
                    [VIEW_TAG, number, generation, left, right, c, d, e],
                )
            };
        }
        // SAFETY: this sampler slot has room for the three header words.
        None => unsafe {
            if raw_handle.is_multiple_of(16) {
                let [_, _, _, padding] = read_words::<4>(raw_handle);
                store_words(raw_handle, [VIEW_TAG, number, generation, padding]);
            } else {
                store_words(raw_handle, [VIEW_TAG, number, generation]);
            }
        },
    }
}

#[cfg(test)]
pub(crate) fn test_write_uniform_record(raw_handle: u64, data_word: u32) {
    write_words(raw_handle, data_word, data_word, Some([data_word; 5]));
}

#[cfg(test)]
pub(crate) fn test_write_mirror_record(raw_handle: u64) -> View {
    let resource_view = View::shader(0, Some([42, 1, 0x1688, 0, 0, 0, 16, 0, 0, 0]));
    assert!(write_record(raw_handle, resource_view.clone()));
    resource_view
}

/// Clears the view tag while the slot is waiting to go back to the title's pool.
pub(crate) fn invalidate_record(raw_handle: u64) {
    let _writing = writing(raw_handle);
    // SAFETY: the caller gave up a view slot which the pool cannot reuse yet.
    unsafe { store_words(raw_handle, [0]) };
}

/// Records are shared by creation, binds, and submission drains. A writer
/// owns its stripe while the sequence is odd. Readers take a snapshot with
/// explicit machine loads and keep it only if the same even sequence still
/// holds after every payload load. Writers on one stripe serialize so two
/// overlapping publications cannot leave a mixed record after both finish.
///
/// The title fills its transient tables before binding on the same thread
/// (see [`crate::tablefill`]). The fill's native stores do not participate
/// in this protocol. Their destination lifetime must exclude a concurrent
/// full-record reader. The native free-list push is bracketed in
/// [`crate::slotfree`], after the record tag has already been cleared.
#[repr(align(64))]
struct Stripe {
    sequence: std::sync::atomic::AtomicU64,
    waiters: std::sync::atomic::AtomicU32,
}
const STRIPE_BITS: u32 = 10;
const STRIPES: usize = 1 << STRIPE_BITS;
static STRIPE: [Stripe; STRIPES] = [const {
    Stripe {
        sequence: std::sync::atomic::AtomicU64::new(0),
        waiters: std::sync::atomic::AtomicU32::new(0),
    }
}; STRIPES];
const FAST_STRIPES: usize = 1 << 13;
static FAST_STRIPE: [Stripe; FAST_STRIPES] = [const {
    Stripe {
        sequence: std::sync::atomic::AtomicU64::new(0),
        waiters: std::sync::atomic::AtomicU32::new(0),
    }
}; FAST_STRIPES];

/// An even sequence denotes a complete publication. Use the other 63
/// bits as the generation, so rollover cannot alias the last publication.
const STRIPE_DONE: u64 = 2;

/// SplitMix64 bidirectional mix of the 32-byte slot index into `0..STRIPES` (1,024 cache-line-aligned
/// stripes = 64 KiB), eliminating both sequential and power-of-two (`2 KiB`..`16 MiB`) page/arena aliasing.
#[inline]
pub(super) fn stripe_index(raw_handle: u64) -> usize {
    let mut z = raw_handle >> 5;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) as usize) & (STRIPES - 1)
}

#[inline]
pub(super) fn fast_stripe_index(raw_handle: u64) -> usize {
    let mut z = raw_handle >> 5;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) as usize) & (FAST_STRIPES - 1)
}

/// The mapping is process-wide, so readers and writers always agree.
#[inline]
fn stripe(raw_handle: u64) -> &'static Stripe {
    if v2_fast::env_enabled() {
        &FAST_STRIPE[fast_stripe_index(raw_handle)]
    } else {
        &STRIPE[stripe_index(raw_handle)]
    }
}

/// Exclusive writer for the record's stripe. Drop it before reading
/// another record or calling code that might acquire a descriptor stripe.
pub(crate) struct Writing<'a>(&'a Stripe);

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::SeqCst;
        // SeqCst pairs with `waiters.fetch_add(1, SeqCst)` in `read_record_on_stripe`
        // (zero extra instructions over `lock xadd` on x86-64; fast path sees `waiters == 0`).
        self.0.sequence.fetch_add(1, SeqCst);
        if self.0.waiters.load(SeqCst) != 0 {
            // SAFETY: the address is a stable, naturally aligned stripe word.
            unsafe { Win32::System::Threading::WakeByAddressAll(self.0.sequence.as_ptr().cast()) };
        }
    }
}

const WRITE_SPINS: u32 = 2048;

impl Stripe {
    fn write(&self) -> Writing<'_> {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
        let mut spins = 0;
        loop {
            let seq = self.sequence.load(Relaxed);
            if seq.is_multiple_of(STRIPE_DONE)
                && self
                    .sequence
                    .compare_exchange_weak(seq, seq.wrapping_add(1), AcqRel, Acquire)
                    .is_ok()
            {
                return Writing(self);
            }
            if spins < WRITE_SPINS {
                spins += 1;
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
                spins = 0;
            }
        }
    }
}

/// Brackets a write to a valid descriptor slot.
pub(crate) fn writing(raw_handle: u64) -> Writing<'static> {
    stripe(raw_handle).write()
}

/// Spin pauses in [`read_record`] before the first `SwitchToThread()` yield,
/// executed via bounded exponential backoff (`1 + 2 + 4 + 8 + 16 + 32 + 64 = 127`
/// pauses) so `+2` Subrender readers yield quickly to preempted `NORMAL` writers
/// while uncontended fast-path reads pay zero overhead.
const READ_SPINS: u32 = 127;
/// Bounded `yield_now()` (`SwitchToThread`) passes before the `WaitOnAddress` tail
/// when `VELO_DESC_WAIT_ON_ADDR=1` (default ON): frees `+2` Subrender cores promptly
/// for preempted `NORMAL` writers instead of burning 32 failed same-CPU yields.
const READ_YIELDS_WAIT: u32 = 4;
/// Bounded `yield_now()` (`SwitchToThread`) passes before the 1 ms `Sleep` fallback
/// when `VELO_DESC_WAIT_ON_ADDR=0`.
const READ_YIELDS: u32 = 32;
/// Exponential backoff pause budget between consecutive yields (`1 + 2 + 4 + 8 + 16 + 32 = 63`).
const READ_YIELD_SPINS: u32 = 63;
const READ_BACKOFF_CAP: u32 = 64;

#[inline]
fn read_yield_budget(yield_mode: bool, wait_on_address: bool) -> u32 {
    if !yield_mode {
        0
    } else if wait_on_address {
        READ_YIELDS_WAIT
    } else {
        READ_YIELDS
    }
}

fn parse_desc_wait_on_addr(contents: Option<&str>) -> bool {
    !contents.map(str::trim).is_some_and(|value| {
        value == "0"
            || value.eq_ignore_ascii_case("off")
            || value.eq_ignore_ascii_case("false")
            || value.eq_ignore_ascii_case("no")
    })
}

/// Optional `WaitOnAddress` before the `Sleep(1)` fallback. The uncontended
/// path needs neither.
fn desc_wait_on_addr() -> bool {
    #[cfg(test)]
    if let Some(enabled) = TEST_WAIT_ON_ADDR.get() {
        return enabled;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED
        .get_or_init(|| parse_desc_wait_on_addr(env::var("VELO_DESC_WAIT_ON_ADDR").ok().as_deref()))
}

/// Always-on release-safe contention counters for [`read_record`].
/// Uncontended reads never write these atomics (`local_spins == 0`).
static READ_RECORD_SPINS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static READ_RECORD_YIELDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static READ_RECORD_WAITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static READ_RECORD_SLEEPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Returns cumulative `[read_record_spins, read_record_yields, read_record_sleeps]`.
pub(crate) fn read_record_stats() -> [u64; 3] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        READ_RECORD_SPINS.load(Relaxed),
        READ_RECORD_YIELDS.load(Relaxed),
        READ_RECORD_SLEEPS.load(Relaxed),
    ]
}

/// Logs `read_record` spin/yield/sleep stats in the 5s meter (delta > 0) or
/// unconditionally at shutdown (`always == true`).
pub(crate) fn log_read_record_stats(always: bool) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static PREV_WAITS: AtomicU64 = AtomicU64::new(0);
    static PREV: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    let now = read_record_stats();
    let d_spins = now[0].saturating_sub(PREV[0].swap(now[0], Relaxed));
    let d_yields = now[1].saturating_sub(PREV[1].swap(now[1], Relaxed));
    let d_sleeps = now[2].saturating_sub(PREV[2].swap(now[2], Relaxed));
    let waits = READ_RECORD_WAITS.load(Relaxed);
    let d_waits = waits.saturating_sub(PREV_WAITS.swap(waits, Relaxed));
    if always || d_waits > 0 || d_sleeps > 0 || d_yields > 0 || d_spins >= 1000 {
        tracing::info!(
            read_record_spins = now[0],
            read_record_yields = now[1],
            read_record_sleeps = now[2],
            delta_spins = d_spins,
            delta_yields = d_yields,
            delta_sleeps = d_sleeps,
            read_record_waits = waits,
            delta_waits = d_waits,
            yield_mode = crate::perf_flags::desc_read_yield(),
            "descriptor read_record contention stats"
        );
    }
}

/// Takes a coherent 32-byte snapshot of a view slot as 4 `u64` words.
#[inline]
pub(crate) fn record_words(raw_handle: u64) -> [u64; 4] {
    // SAFETY: `[u32; 8]` and `[u64; 4]` are both 32 bytes with every bit pattern valid.
    unsafe { mem::transmute(read_record::<8>(raw_handle)) }
}

const RECORD_BATCH: usize = 32;

pub(crate) fn read_records_table_batch(
    table: u64,
    in_heap: u32,
    entries: &[u32],
    index_mask: u32,
    output: &mut Vec<[u64; 4]>,
) {
    output.clear();
    output.resize(entries.len(), [0; 4]);
    read_records_batch(
        entries,
        output,
        |&record| table_record_handle(table, in_heap, record & index_mask),
        read_words::<8>,
        read_record::<8>,
    );
}

#[inline]
fn table_record_handle(table: u64, in_heap: u32, number: u32) -> u64 {
    if table == 0 || number >= in_heap {
        return 0;
    }
    table
        .checked_add(u64::from(number) * 32)
        .filter(|&raw_handle| raw_handle <= u64::MAX - 31)
        .unwrap_or(0)
}

fn read_records_batch<T>(
    entries: &[T],
    output: &mut [[u64; 4]],
    handle_of: impl Fn(&T) -> u64,
    mut read: impl FnMut(u64) -> [u32; 8],
    mut again: impl FnMut(u64) -> [u32; 8],
) {
    use std::sync::atomic::{Ordering, fence};
    debug_assert_eq!(entries.len(), output.len());
    let mut waiting: [(u64, Option<&'static Stripe>, u64); RECORD_BATCH] =
        [(0, None, 0); RECORD_BATCH];
    for (entries, output) in entries
        .chunks(RECORD_BATCH)
        .zip(output.chunks_mut(RECORD_BATCH))
    {
        let batch = &mut waiting[..entries.len()];
        for (slot, record) in batch.iter_mut().zip(entries) {
            let raw_handle = handle_of(record);
            *slot = if raw_handle == 0 {
                (0, None, 0)
            } else {
                let stripe = stripe(raw_handle);
                (
                    raw_handle,
                    Some(stripe),
                    stripe.sequence.load(Ordering::Acquire),
                )
            };
        }
        for (&(raw_handle, stripe, earlier), data_words) in batch.iter().zip(output.iter_mut()) {
            *data_words = if stripe.is_some() && earlier.is_multiple_of(STRIPE_DONE) {
                record_u64s(read(raw_handle))
            } else {
                [0; 4]
            };
        }
        fence(Ordering::Acquire);
        for (&(raw_handle, stripe, earlier), data_words) in batch.iter().zip(output.iter_mut()) {
            if let Some(stripe) = stripe
                && (!earlier.is_multiple_of(STRIPE_DONE)
                    || stripe.sequence.load(Ordering::Relaxed) != earlier)
            {
                *data_words = record_u64s(again(raw_handle));
            }
        }
    }
}

#[inline]
fn record_u64s(data_words: [u32; 8]) -> [u64; 4] {
    array::from_fn(|i| u64::from(data_words[2 * i]) | u64::from(data_words[2 * i + 1]) << 32)
}

/// The first `N` words of the record at `handle` (3: tag, index,
/// generation; 4: a sampler slot; 8: a view's whole record), never parts of two writes
/// ([`Stripe`]).
pub(crate) fn read_record<const N: usize>(raw_handle: u64) -> [u32; N] {
    read_record_with_mode::<N>(raw_handle, perf_flags::desc_read_yield())
}

fn read_record_with_mode<const N: usize>(raw_handle: u64, yield_mode: bool) -> [u32; N] {
    read_record_on_stripe::<N>(raw_handle, yield_mode, stripe(raw_handle))
}

#[cfg(test)]
thread_local! {
    static TEST_WAIT_ON_ADDR: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static TEST_READER_WAITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static TEST_READER_SLEEPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// One-shot test checkpoint fired immediately after observing an odd sequence
    /// and registering `stripe.waiters` (right before calling `WaitOnAddress`).
    static TEST_BEFORE_WAIT: std::cell::RefCell<Option<std::sync::mpsc::Sender<std::sync::mpsc::Sender<()>>>> =
        const { std::cell::RefCell::new(None) };
    /// One-shot test checkpoint fired immediately after the `Sleep(1)` fallback executes.
    static TEST_AFTER_SLEEP: std::cell::RefCell<Option<std::sync::mpsc::Sender<std::sync::mpsc::Sender<()>>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn hit_test_checkpoint(
    slot: &'static LocalKey<
        std::cell::RefCell<Option<std::sync::mpsc::Sender<std::sync::mpsc::Sender<()>>>>,
    >,
) {
    let sender = slot.with(|cell| cell.borrow_mut().take());
    if let Some(tx) = sender {
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        if tx.send(resume_tx).is_ok() {
            let _ = resume_rx.recv();
        }
    }
}

fn read_record_on_stripe<const N: usize>(
    raw_handle: u64,
    yield_mode: bool,
    stripe: &Stripe,
) -> [u32; N] {
    #[cfg(test)]
    use read_tests::{read_words, sleep, spin_loop, yield_now};
    use std::sync::atomic::{Ordering, fence};
    #[cfg(not(test))]
    use std::{
        hint::spin_loop,
        thread::{sleep, yield_now},
    };
    const MAX_SPURIOUS_WAITS: u32 = 4;
    let mut spins_left = READ_SPINS;
    let mut backoff = 1u32;
    // Lazily resolved on first contention so uncontended reads never load `desc_wait_on_addr`.
    let mut wait_on_address: Option<bool> = None;
    let mut yields_left = u32::MAX;
    let mut timed_out_sequence: Option<u64> = None;
    let mut spurious_sequence: Option<u64> = None;
    let mut spurious_count = 0u32;
    let mut local_spins = 0u64;
    #[cfg(feature = "diagnostics")]
    let mut again = false;
    loop {
        let earlier = stripe.sequence.load(Ordering::Acquire);
        if earlier.is_multiple_of(STRIPE_DONE) {
            let data_words = read_words::<N>(raw_handle);
            // The words are read before the stripe is read again.
            fence(Ordering::Acquire);
            if stripe.sequence.load(Ordering::Relaxed) == earlier {
                if local_spins > 0 {
                    READ_RECORD_SPINS.fetch_add(local_spins, Ordering::Relaxed);
                }
                #[cfg(feature = "diagnostics")]
                if again {
                    RECORDS[READS_RETRIED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                return data_words;
            }
        }
        #[cfg(feature = "diagnostics")]
        {
            again = true;
        }
        // Contention ladder:
        // 1) Bounded exponential pause backoff (`1, 2, 4, ..., 64` up to `READ_SPINS`),
        // 2) Bounded `SwitchToThread` (`yield_now`) stages (`READ_YIELDS`) so `+2`
        //    Subrender readers promptly yield to preempted `NORMAL` writers,
        // 3) Targeted `WaitOnAddress` woken by writer release (zero cost on fast path),
        // 4) Last-resort 1 ms sleep only after `WaitOnAddress` times out (or hits
        //    the bounded spurious-wake cap) on the same odd sequence.
        if spins_left > 0 {
            let burst = backoff.min(spins_left);
            for _ in 0..burst {
                spin_loop();
            }
            spins_left -= burst;
            local_spins += u64::from(burst);
            backoff = (backoff << 1).min(READ_BACKOFF_CAP);
        } else {
            let use_wait = *wait_on_address.get_or_insert_with(desc_wait_on_addr);
            if yields_left == u32::MAX {
                yields_left = read_yield_budget(yield_mode, use_wait);
            }
            if yields_left > 0 {
                yields_left -= 1;
                READ_RECORD_YIELDS.fetch_add(1, Ordering::Relaxed);
                yield_now();
                spins_left = READ_YIELD_SPINS;
                backoff = 1;
            } else if use_wait
                && !earlier.is_multiple_of(STRIPE_DONE)
                && timed_out_sequence != Some(earlier)
            {
                stripe.waiters.fetch_add(1, Ordering::SeqCst);
                READ_RECORD_WAITS.fetch_add(1, Ordering::Relaxed);
                #[cfg(test)]
                {
                    TEST_READER_WAITS.set(TEST_READER_WAITS.get().saturating_add(1));
                    hit_test_checkpoint(&TEST_BEFORE_WAIT);
                }
                // SAFETY: both addresses name live, aligned 8-byte words.
                let wait_resource = unsafe {
                    Win32::System::Threading::WaitOnAddress(
                        stripe.sequence.as_ptr().cast(),
                        (&raw const earlier).cast(),
                        size_of::<u64>(),
                        Some(1),
                    )
                };
                stripe.waiters.fetch_sub(1, Ordering::SeqCst);
                if wait_resource.is_err() {
                    // Timed out waiting on this odd sequence: allow the bounded 1 ms Sleep fallback.
                    timed_out_sequence = Some(earlier);
                    spurious_sequence = None;
                    spurious_count = 0;
                } else if stripe.sequence.load(Ordering::Relaxed) == earlier {
                    // Spurious wake on the exact same odd sequence: retry up to a small cap before sleeping.
                    if spurious_sequence == Some(earlier) {
                        spurious_count += 1;
                    } else {
                        spurious_sequence = Some(earlier);
                        spurious_count = 1;
                    }
                    if spurious_count >= MAX_SPURIOUS_WAITS {
                        timed_out_sequence = Some(earlier);
                    }
                } else {
                    spins_left = READ_SPINS;
                    backoff = 1;
                    yields_left = read_yield_budget(yield_mode, use_wait);
                    spurious_sequence = None;
                    spurious_count = 0;
                    #[cfg(test)]
                    read_tests::after_wait_reset(spins_left, backoff, yields_left);
                }
            } else {
                READ_RECORD_SLEEPS.fetch_add(1, Ordering::Relaxed);
                #[cfg(test)]
                TEST_READER_SLEEPS.set(TEST_READER_SLEEPS.get().saturating_add(1));
                sleep(std::time::Duration::from_millis(1));
                #[cfg(test)]
                hit_test_checkpoint(&TEST_AFTER_SLEEP);
                spins_left = READ_SPINS;
                backoff = 1;
                yields_left = read_yield_budget(yield_mode, use_wait);
                timed_out_sequence = None;
                spurious_sequence = None;
                spurious_count = 0;
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn read_record_backoffs() -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    READ_RECORD_SLEEPS.load(Relaxed) + READ_RECORD_WAITS.load(Relaxed)
}

#[cfg(test)]
#[test]
fn address_wait_reads_the_record_after_the_last_writer() {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([1; 8]);
    let raw_handle = (&raw mut slot.0) as u64;
    let private_stripe = Stripe {
        sequence: AtomicU64::new(0),
        waiters: AtomicU32::new(0),
    };

    // 1. Deterministic wake path on a private stripe: synchronize right at waiter
    //    registration via `TEST_BEFORE_WAIT`, let the reader proceed into `WaitOnAddress`,
    //    then publish `expected` and release so `WakeByAddressAll` wakes it.
    let expected = [0x1357_2468; 8];
    let writer = private_stripe.write();
    std::thread::scope(|scope| {
        let stripe_ref = &private_stripe;
        let (before_tx, before_rx) = channel();
        let reader = scope.spawn(move || {
            TEST_WAIT_ON_ADDR.set(Some(true));
            TEST_READER_WAITS.set(0);
            TEST_READER_SLEEPS.set(0);
            TEST_BEFORE_WAIT.with(|c| *c.borrow_mut() = Some(before_tx));
            let data_words = read_record_on_stripe::<8>(raw_handle, true, stripe_ref);
            (
                data_words,
                TEST_READER_WAITS.get(),
                TEST_READER_SLEEPS.get(),
            )
        });
        let resume = before_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("reader must reach waiter registration checkpoint");
        assert_eq!(private_stripe.waiters.load(SeqCst), 1);
        drop(resume);
        // SAFETY: the slot is live and this thread holds the write guard.
        unsafe { store_words(raw_handle, expected) };
        drop(writer);
        let (data_words, waits, _sleeps) = reader.join().unwrap();
        assert!(waits >= 1, "reader must enter WaitOnAddress at least once");
        assert_eq!(data_words, expected);
        assert_eq!(private_stripe.waiters.load(SeqCst), 0);
    });

    // 2. Deterministic early-commit-before-park race: reader observes the odd sequence,
    //    registers `waiters == 1`, and pauses BEFORE `WaitOnAddress`; writer commits and
    //    drops BEFORE the reader parks; `WaitOnAddress` sees the changed sequence immediately
    //    and returns without sleeping.
    let expected_early = [0x2468_ACE0; 8];
    let writer = private_stripe.write();
    std::thread::scope(|scope| {
        let stripe_ref = &private_stripe;
        let (before_tx, before_rx) = channel();
        let reader = scope.spawn(move || {
            TEST_WAIT_ON_ADDR.set(Some(true));
            TEST_READER_WAITS.set(0);
            TEST_READER_SLEEPS.set(0);
            TEST_BEFORE_WAIT.with(|c| *c.borrow_mut() = Some(before_tx));
            let data_words = read_record_on_stripe::<8>(raw_handle, true, stripe_ref);
            (
                data_words,
                TEST_READER_WAITS.get(),
                TEST_READER_SLEEPS.get(),
            )
        });
        let resume = before_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("reader must pause after observing odd sequence and registering waiter");
        assert_eq!(private_stripe.waiters.load(SeqCst), 1);
        // Commit & drop BEFORE letting the reader call WaitOnAddress!
        // SAFETY: aligned live slot under exclusive write guard.
        unsafe { store_words(raw_handle, expected_early) };
        drop(writer);
        drop(resume);
        let (data_words, waits, sleeps) = reader.join().unwrap();
        assert_eq!(data_words, expected_early);
        assert_eq!(
            waits, 1,
            "reader must execute WaitOnAddress against the already-committed word"
        );
        assert_eq!(
            sleeps, 0,
            "early commit before park must never fall back to Sleep(1)"
        );
        assert_eq!(private_stripe.waiters.load(SeqCst), 0);
    });

    // 3. Deterministic timeout -> Sleep(1) fallback on a private stripe: synchronize
    //    explicitly at both `TEST_BEFORE_WAIT` and `TEST_AFTER_SLEEP` (zero sleep heuristics!).
    let expected_timeout = [0xCAFE_BABE; 8];
    let writer = private_stripe.write();
    std::thread::scope(|scope| {
        let stripe_ref = &private_stripe;
        let (before_tx, before_rx) = channel();
        let (sleep_tx, sleep_rx) = channel();
        let reader = scope.spawn(move || {
            TEST_WAIT_ON_ADDR.set(Some(true));
            TEST_READER_WAITS.set(0);
            TEST_READER_SLEEPS.set(0);
            TEST_BEFORE_WAIT.with(|c| *c.borrow_mut() = Some(before_tx));
            TEST_AFTER_SLEEP.with(|c| *c.borrow_mut() = Some(sleep_tx));
            let data_words = read_record_on_stripe::<8>(raw_handle, true, stripe_ref);
            (
                data_words,
                TEST_READER_WAITS.get(),
                TEST_READER_SLEEPS.get(),
            )
        });
        let resume_wait = before_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("reader must reach WaitOnAddress registration checkpoint");
        assert_eq!(private_stripe.waiters.load(SeqCst), 1);
        drop(resume_wait);
        // Hold the write guard until the reader deterministically reaches the Sleep(1) fallback.
        let resume_sleep = sleep_rx.recv_timeout(Duration::from_secs(5)).expect(
            "reader must deterministically transition from WaitOnAddress timeout to Sleep(1)",
        );
        // SAFETY: aligned live slot under exclusive write guard.
        unsafe { store_words(raw_handle, expected_timeout) };
        drop(writer);
        drop(resume_sleep);
        let (data_words, waits, sleeps) = reader.join().unwrap();
        assert_eq!(data_words, expected_timeout);
        assert!(
            waits >= 1,
            "timeout path must have called WaitOnAddress first"
        );
        assert!(
            sleeps >= 1,
            "timeout path must have taken Sleep(1) after WaitOnAddress timeout"
        );
        assert_eq!(private_stripe.waiters.load(SeqCst), 0);
    });
}

#[cfg(test)]
#[test]
fn v2_fast_8thread_seqlock_zero_tears_and_wait_reset() {
    use std::sync::Barrier;

    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slots = [const { Slot([0; 8]) }; 64];
    let handles = array::from_fn::<_, 64, _>(|i| (&raw mut slots[i].0) as u64);
    for &raw_handle in &handles {
        test_write_uniform_record(raw_handle, 0);
    }

    let together = Barrier::new(10);
    std::thread::scope(|scope| {
        for writer in 0..2 {
            let together = &together;
            scope.spawn(move || {
                together.wait();
                for generation in 1..=512 {
                    for &raw_handle in &handles {
                        test_write_uniform_record(raw_handle, generation * 2 + writer);
                    }
                }
            });
        }
        for reader in 0..8 {
            let together = &together;
            scope.spawn(move || {
                together.wait();
                for index in 0..8192 {
                    let [marker, timestamp, remainder @ ..] =
                        read_record::<8>(handles[(index + reader) % handles.len()]);
                    assert_eq!(marker, VIEW_TAG);
                    assert_eq!(remainder, [timestamp; 6]);
                }
            });
        }
    });
    read_tests::check_wait_reset(handles[0]);
}

#[cfg(test)]
#[test]
fn contention_stress_six_readers_two_writers_zero_torn_reads() {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    #[repr(align(32))]
    struct Slot([u32; 8]);

    let mut slots: Vec<Slot> = (0..16).map(|index| Slot([index as u32; 8])).collect();
    let handles: Vec<u64> = slots
        .iter_mut()
        .map(|slot| (&raw mut slot.0) as u64)
        .collect();
    let stop = AtomicBool::new(false);

    assert!(parse_desc_wait_on_addr(None));
    assert!(parse_desc_wait_on_addr(Some("")));
    assert!(parse_desc_wait_on_addr(Some(" 1 ")));
    assert!(!parse_desc_wait_on_addr(Some("0")));
    assert!(!parse_desc_wait_on_addr(Some("off")));
    assert!(!parse_desc_wait_on_addr(Some("FALSE")));
    assert!(!parse_desc_wait_on_addr(Some("no")));
    assert_eq!(read_yield_budget(true, true), READ_YIELDS_WAIT);
    assert_eq!(read_yield_budget(true, false), READ_YIELDS);
    assert_eq!(read_yield_budget(false, true), 0);
    assert_eq!(STRIPES, 1024);

    std::thread::scope(|scope| {
        for index in 0..2u32 {
            let handles = &handles;
            let stop = &stop;
            scope.spawn(move || {
                let mut epoch = 1u32;
                while !stop.load(Relaxed) {
                    for (idx, &raw_handle) in handles.iter().enumerate() {
                        let timestamp =
                            (index << 28) | ((idx as u32) << 20) | (epoch & 0x000F_FFFF);
                        let payload = [timestamp; 8];
                        let _guard = writing(raw_handle);
                        // SAFETY: aligned 32-byte slot alive for the entire scope.
                        unsafe { store_words(raw_handle, payload) };
                    }
                    epoch = epoch.wrapping_add(1);
                }
            });
        }

        let mut reader_handles = Vec::new();
        for _ in 0..6 {
            let handles = &handles;
            let stop = &stop;
            reader_handles.push(scope.spawn(move || {
                let mut reads = 0u64;
                while !stop.load(Relaxed) {
                    for &raw_handle in handles {
                        let data_words = read_record::<8>(raw_handle);
                        assert!(
                            data_words
                                .iter()
                                .all(|&data_word| data_word == data_words[0]),
                            "torn descriptor read observed: {data_words:x?}"
                        );
                        reads += 1;
                    }
                }
                reads
            }));
        }

        let begin = Instant::now();
        while begin.elapsed() < Duration::from_millis(350) {
            std::thread::sleep(Duration::from_millis(10));
        }
        stop.store(true, Relaxed);
        let total_reads: u64 = reader_handles
            .into_iter()
            .map(|reader_handle| reader_handle.join().unwrap())
            .sum();
        assert!(
            total_reads > 1_000,
            "stress test completed too few reads: {total_reads}"
        );
    });
}

/// Machine accesses keep the shared guest payload outside Rust's ordinary
/// loads and stores. Aligned MOVDQA accesses are atomic on the AVX-capable
/// x86-64 CPUs supported by the title (Intel SDM 11.1.1, AMD APM 7.3.2).
/// Two such accesses are still separate, so read_record validates the
/// sequence after both. Unaligned slots use exact-width machine accesses
/// under the same sequence protocol.
#[cfg_attr(not(test), inline)]
fn read_words<const N: usize>(raw_handle: u64) -> [u32; N] {
    let mut data_words = [0; N];
    if raw_handle.is_multiple_of(16) {
        for (index, piece) in data_words.chunks_mut(4).enumerate() {
            let at = raw_handle + 16 * index as u64;
            let value: core::arch::x86_64::__m128i;
            // SAFETY: an aligned, live descriptor slot with 16 bytes for
            // each chunk. The asm has a memory operand and the read is sequenced.
            let four: [u32; 4] = unsafe {
                core::arch::asm!(
                    "movdqa {value}, xmmword ptr [{at}]",
                    value = out(xmm_reg) value, at = in(reg) at,
                    options(readonly, nostack, preserves_flags),
                );
                mem::transmute(value)
            };
            piece.copy_from_slice(&four[..piece.len()]);
            #[cfg(test)]
            if index == 0 && N == 8 {
                read_tests::after_first_half();
            }
        }
    } else {
        for (index, word) in data_words.iter_mut().enumerate() {
            let at = raw_handle + 4 * index as u64;
            // SAFETY: the slot includes this word. x86 allows an unaligned
            // MOV, and a concurrent stripe writer invalidates the snapshot.
            unsafe {
                core::arch::asm!(
                    "mov {word:e}, dword ptr [{at}]",
                    word = out(reg) *word, at = in(reg) at,
                    options(readonly, nostack, preserves_flags),
                );
            }
        }
    }
    data_words
}

/// # Safety
/// The destination must be a live slot holding N words. Its stripe must
/// be held for writing.
pub(crate) unsafe fn store_words<const N: usize>(raw_handle: u64, data_words: [u32; N]) {
    if raw_handle.is_multiple_of(16) && N.is_multiple_of(4) {
        for (index, four) in data_words.as_chunks::<4>().0.iter().copied().enumerate() {
            let at = raw_handle + 16 * index as u64;
            // SAFETY: the guard and the address check cover this aligned chunk.
            unsafe {
                let value = mem::transmute::<[u32; 4], core::arch::x86_64::__m128i>(four);
                core::arch::asm!(
                    "movdqa xmmword ptr [{at}], {value}",
                    at = in(reg) at, value = in(xmm_reg) value,
                    options(nostack, preserves_flags),
                );
            }
        }
    } else {
        for (index, word) in data_words.into_iter().enumerate() {
            let at = raw_handle + 4 * index as u64;
            // SAFETY: the guard covers the destination, and x86 MOV allows
            // unaligned access. Only the selected header words are written.
            unsafe {
                core::arch::asm!(
                    "mov dword ptr [{at}], {word:e}",
                    at = in(reg) at, word = in(reg) word,
                    options(nostack, preserves_flags),
                );
            }
        }
    }
}

/// Diagnostics, per frame: record reads that read again for a write of the
/// layer's under way in their stripe ([`read_record`]); records of texture
/// events written ([`event_record`]), and of them those that waited for a
/// making of their slot; ends of a linger refused at the null because the
/// slot was held, shown or made again since (`host::HostHeap::unmake_shown`);
/// slots made again whatever their record ([`remake`]), and of them those
/// kept on what they showed (`host::HostHeap::remake`).
#[cfg(feature = "diagnostics")]
pub(crate) static RECORDS: [std::sync::atomic::AtomicU64; 6] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 6];
#[cfg(feature = "diagnostics")]
pub(crate) const READS_RETRIED: usize = 0;
#[cfg(feature = "diagnostics")]
pub(crate) const EVENT_WRITES: usize = 1;
#[cfg(feature = "diagnostics")]
pub(crate) const EVENT_WRITES_WAITED: usize = 2;
#[cfg(feature = "diagnostics")]
pub(crate) const LINGER_REFUSED: usize = 3;
#[cfg(feature = "diagnostics")]
pub(crate) const REMADE: usize = 4;
#[cfg(feature = "diagnostics")]
pub(crate) const REMADE_KEPT: usize = 5;

/// The report's line of [`RECORDS`] (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn records_line(frames: f64) {
    let [retried, events, waited, refused, remade, kept] = RECORDS
        .each_ref()
        .map(|item| item.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "  view records per frame: {retried:.2} reads read again for a write under way; {events:.1} written by \
         texture events, {waited:.2} of them after a making of their slot; {refused:.2} ends of a linger refused at \
         the null (the slot held, shown or made again since); {remade:.1} slots made again whatever their record, \
         {kept:.2} of them kept on what they showed"
    );
}

/// Table entries whose view a release ended ([`forget`]): the last
/// [`ENDED_LOG`] of them as (count after it, entry), and in [`ENDED_COUNT`]
/// how many there were. For what keeps, from one frame to the next, what a
/// slot's view reads without a draw naming the slot (`crate::draw`'s pass
/// over the buffer views shaders pick by index): it hears of a release
/// here. A table's entry hears of it at once (`stage::forgot`).
static ENDED: Mutex<VecDeque<(u64, u32)>> = Mutex::new(VecDeque::new());
static ENDED_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Entries [`ENDED`] keeps: after more releases than this between two asks,
/// the asker is told that it does not have them all.
const ENDED_LOG: usize = STREAM_HISTORY;

// A zoom can replace tens of thousands of views in one frame. If either
// history overflows, the next draw has to revisit the entire heap. Grow
// only as entries arrive, up to 10 MiB combined.
const STREAM_HISTORY: usize = 1 << 18;

/// Both logs assign consecutive numbers under their write lock. Index
/// the requested window directly, even when later changes have arrived.
/// None preserves the full-scan fallback if any requested entry is lost.
pub(super) fn history_window(
    first: u64,
    length: usize,
    later: u64,
    upto: u64,
) -> Option<Range<usize>> {
    if upto <= later {
        return Some(0..0);
    }
    let begin = usize::try_from((later + 1).checked_sub(first)?).ok()?;
    let finish = usize::try_from(upto.checked_sub(first)?)
        .ok()?
        .checked_add(1)?;
    (finish <= length).then_some(begin..finish)
}

#[test]
fn streaming_history_retains_bursts_and_detects_gaps() {
    let burst = 48_000;
    assert_eq!(history_window(1, STREAM_HISTORY, 0, burst), Some(0..48_000));
    assert_eq!(history_window(101, STREAM_HISTORY, 100, 104), Some(0..4));
    assert_eq!(history_window(101, STREAM_HISTORY, 99, 104), None);
    assert_eq!(history_window(101, 3, 100, 104), None);
    assert_eq!(history_window(101, 3, 100, 103), Some(0..3));
    assert_eq!(history_window(101, 3, 103, 103), Some(0..0));
    assert_eq!(
        history_window(u64::MAX, 1, u64::MAX - 1, u64::MAX),
        Some(0..1)
    );
}

/// How many table entries releases have ended so far. A record read after
/// this count names a view a later release ends only with a later count.
pub(crate) fn ended_count() -> u64 {
    ENDED_COUNT.load(std::sync::atomic::Ordering::SeqCst)
}

/// The table entries whose views releases ended with counts in
/// `(after, upto]`; `None` if the log no longer has them all.
pub(crate) fn ended_in(later: u64, upto: u64) -> Option<Vec<u32>> {
    if upto <= later {
        return Some(Vec::new());
    }
    let log = ENDED.lock().unwrap_or_else(|error| error.into_inner());
    let span = history_window(log.front()?.0, log.len(), later, upto)?;
    Some(log.range(span).rev().map(|item| item.1).collect())
}

/// The table entry the record at `handle` names, if it names one: a view of
/// a resource object, which that resource's release ends ([`forget`]). A
/// view its record holds whole is of no resource object.
pub(crate) fn entry_at(raw_handle: u64) -> Option<u32> {
    if raw_handle == 0 {
        return None;
    }
    let [marker, i, generation] = read_record::<3>(raw_handle);
    (marker == VIEW_TAG && generation >> KIND_SHIFT == 0).then_some(i)
}

/// The title released `resource`: the views naming it go stale.
pub(crate) fn forget(resource: usize) {
    WAITING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&resource);
    // Read-lock fast path: skip exclusive `VIEWS` lock when the released
    // resource never had any interned views.
    {
        let views = VIEWS.read().unwrap_or_else(|error| error.into_inner());
        if !views.by_resource.contains_key(&resource) {
            return;
        }
    }
    let mut views = VIEWS.write().unwrap_or_else(|error| error.into_inner());
    let Some(entries) = views.by_resource.remove(&resource) else {
        return;
    };
    let mut released = Vec::with_capacity(entries.len());
    // Under the views' lock, after the generation is changed: a record read
    // after a count names no view this release ended at or before it.
    let mut ended = ENDED.lock().unwrap_or_else(|error| error.into_inner());
    for record in entries {
        let (resource_view, generation) = views.list[record as usize].clone();
        // Entries freed through a view's other resource may hold another
        // view by now.
        if views.index.get(&resource_view) != Some(&record)
            || !resource_view.resources().contains(&resource)
        {
            continue;
        }
        views.index.remove(&resource_view);
        // (Below the bits that say a record is no table entry.)
        views.list[record as usize].1 = ((generation + 1) & GENERATIONS).max(1);
        // The view's other resource (a counter) keeps a stale entry, which
        // `forget` of that resource skips.
        views.free.push(record);
        if ended.len() == ENDED_LOG {
            ended.pop_front();
        }
        // (The count is given under the log's lock: the log's are in order.)
        ended.push_back((
            ENDED_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1,
            record,
        ));
        // Under the lock: a staged view made of the entry after this asks
        // for its generation and finds the new one.
        stage::forgot(record, generation);
        released.push((record, generation));
    }
    drop(ended);
    drop(views);
    stage::retire_released(&released);
}

/// The view the record words `i` and `generation` name: the one they hold
/// whole, or the view of entry `i` if `generation` is still its own.
fn view_at(number: u32, generation: u32) -> Option<View> {
    match generation >> KIND_SHIFT {
        0 => {
            let views = VIEWS.read().unwrap_or_else(|error| error.into_inner());
            let (resource_view, current) = views.list.get(number as usize)?;
            (*current == generation).then(|| resource_view.clone())
        }
        CONSTANT => Some(constant_of(number, generation)),
        PLACED | MIP => placed_of(number, generation),
        _ => None,
    }
}

/// Diagnostics: what the record at a handle names ([`named`]).
#[cfg(feature = "diagnostics")]
pub(crate) enum Named {
    /// The handle is no slot of a shader-visible view heap.
    Outside,
    /// No record of ours: the record's first word (0 from the title's free
    /// of the slot until its pool has it back, `crate::slotfree`).
    None(u32),
    /// A record of a view that has ended (its resource was released).
    Ended,
    View(View),
}

/// Diagnostics: what the record at `handle` names, for a reader of slot
/// numbers the title wrote into data (`crate::tableslots`).
#[cfg(feature = "diagnostics")]
pub(crate) fn named(raw_handle: u64) -> Named {
    let pin = shader_slot(raw_handle);
    if !pin.as_ref().is_some_and(|(heap, _)| !heap.samplers()) {
        return Named::Outside;
    }
    let [marker, i, generation] = read_record::<3>(raw_handle);
    if marker != VIEW_TAG {
        return Named::None(marker);
    }
    view_at(i, generation).map_or(Named::Ended, Named::View)
}

/// Reads the coherent `(i, generation)` header of a `VIEW_TAG` descriptor record.
#[inline]
pub(crate) fn read_view_record_key(raw_handle: u64) -> Option<(u32, u32)> {
    if raw_handle == 0 {
        return None;
    }
    let [marker, i, generation] = read_record::<3>(raw_handle);
    (marker == VIEW_TAG).then_some((i, generation))
}

/// Resolves a `(i, generation)` header read by [`read_view_record_key`].
#[inline]
pub(crate) fn view_at_record(number: u32, generation: u32) -> Option<View> {
    view_at(number, generation)
}

/// The view recorded at `handle`, if one is (and its resource is alive).
pub(crate) fn view(raw_handle: u64) -> Option<View> {
    if raw_handle == 0 {
        return None;
    }
    let [marker, i, generation] = read_record::<3>(raw_handle);
    view_from_header(marker, i, generation)
}

/// Fault-safe AND stripe-coherent variant of [`view`]: brackets a fault-safe
/// [`crate::host::read_into`] of the 12-byte header with the same [`Stripe`] sequence check
/// as [`read_record`] so optional lookups into placed heaps can neither fault on unmapped
/// pages nor tear across a concurrent descriptor write (P1-RR3).
pub(crate) fn view_safe(raw_handle: u64, own_memory: bool) -> Option<View> {
    use std::sync::atomic::{Ordering, fence};
    if raw_handle == 0 || !raw_handle.is_multiple_of(16) {
        return None;
    }
    let stripe = stripe(raw_handle);
    let mut aligned = Aligned16([0u8; 16]);
    for attempt in 0..64 {
        let earlier = stripe.sequence.load(Ordering::Acquire);
        if earlier.is_multiple_of(STRIPE_DONE) {
            // Single 16-byte aligned `movdqa` load under VEH + non-PAGE_GUARD gate: preserves
            // Intel/AMD 16-byte atomic load coherence against title-side `descriptor_table_fill`
            // stores AND never raises `STATUS_GUARD_PAGE_VIOLATION` on guarded placed heaps.
            if !safecopy::read_16_aligned_safe(raw_handle as *const u8, &mut aligned, own_memory) {
                return None;
            }
            fence(Ordering::Acquire);
            if stripe.sequence.load(Ordering::Relaxed) == earlier {
                let raw_bytes = &aligned.0;
                let marker = u32::from_le_bytes(raw_bytes[0..4].try_into().ok()?);
                let from_le_bytes_result = u32::from_le_bytes(raw_bytes[4..8].try_into().ok()?);
                let generation = u32::from_le_bytes(raw_bytes[8..12].try_into().ok()?);
                return view_from_header(marker, from_le_bytes_result, generation);
            }
        }
        if attempt < 32 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
    None
}

#[cfg(test)]
#[test]
fn view_safe_is_stripe_coherent_and_guard_page_safe() {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_GUARD, PAGE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualProtect,
    };

    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let handle = (&raw mut slot.0) as u64;
    let cbv_addr = 0x1234_5600u64;
    let descriptor = [cbv_addr as u32, (cbv_addr >> 32) as u32, 256, 0];
    create_cbv(ptr::null_mut(), &descriptor, handle);
    assert!(matches!(view_safe(handle, true), Some(View::Constant(a, 256)) if a == cbv_addr));

    // Hold a writer lock on `handle`'s stripe while keeping `VIEW_TAG` intact (slot still holds
    // a valid record!): `view_safe` MUST reject while the stripe sequence is odd (proving the
    // stripe check itself gates the read, not just an invalid tag), then succeed once released.
    let writer = writing(handle);
    assert!(
        view_safe(handle, true).is_none(),
        "locked stripe must return None even while VIEW_TAG is intact"
    );
    drop(writer);
    assert!(matches!(view_safe(handle, true), Some(View::Constant(a, 256)) if a == cbv_addr));

    // Ordinary readable placed-heap backing (`own_memory = false`, NOT registered in titleviews/regions)
    // MUST succeed via `VirtualQuery` + aligned `movdqa` so placed heaps never lose RR capture.
    assert!(matches!(view_safe(handle, false), Some(View::Constant(a, 256)) if a == cbv_addr));

    // Placed-heap (`own_memory = false`) pointing at a real `PAGE_GUARD` page MUST return `None`
    // cleanly without touching the page or raising `STATUS_GUARD_PAGE_VIOLATION`.
    let page = unsafe { VirtualAlloc(ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    assert!(!page.is_null());
    let mut previous = 0u32;
    assert!(unsafe { VirtualProtect(page, 4096, PAGE_READWRITE | PAGE_GUARD, &mut previous) } != 0);
    assert!(
        view_safe(page as u64, false).is_none(),
        "placed-heap PAGE_GUARD must not fault"
    );
    unsafe { VirtualFree(page, 0, MEM_RELEASE) };

    // Unreadable/null/misaligned handles fail cleanly without faulting.
    assert!(view_safe(0, true).is_none());
    assert!(view_safe(handle + 4, true).is_none());
    assert!(view_safe(0x1000, true).is_none());
    assert!(view_safe(0x1000, false).is_none());
}

fn view_from_header(marker: u32, number: u32, generation: u32) -> Option<View> {
    (marker == VIEW_TAG)
        .then(|| view_at(number, generation))
        .flatten()
}

/// A lookup can use a coherent snapshot without rereading the descriptor's address.
pub(crate) fn view_from_words(data_words: [u64; 4]) -> Option<View> {
    let (marker, i, generation) = (
        data_words[0] as u32,
        (data_words[0] >> 32) as u32,
        data_words[1] as u32,
    );
    view_from_header(marker, i, generation)
}

/// Whether a coherent descriptor snapshot encodes a constant view.
pub(crate) fn constant_record(data_words: [u64; 4]) -> bool {
    data_words[0] as u32 == VIEW_TAG && (data_words[1] as u32) >> KIND_SHIFT == CONSTANT
}

/// Classify a coherent record whose output never needs resource work.
pub(crate) fn static_table_entry(words: [u64; 4]) -> Option<bool> {
    let marker = words[0] as u32;
    let generation = words[1] as u32;
    if marker == 0 {
        Some(false)
    } else if constant_record(words)
        && matches!(
            constant_of((words[0] >> 32) as u32, generation),
            View::Constant(0, _) | View::Constant(_, 0)
        )
    {
        Some(true)
    } else {
        None
    }
}

/// The address in the record words `i` and `generation`, if they name a
/// view of placed memory whole ([`placed_words`]).
pub(crate) fn placed_address(number: u32, generation: u32) -> Option<u64> {
    (generation >> KIND_SHIFT == PLACED)
        .then(|| payload(number, generation) & ((1 << PLACED_ADDRESS_BITS) - 1))
}

/// A view's record as [`write_words`] wrote it into its 32-byte slot: the
/// words `i` and `generation`, and the five after them. Those carry the
/// staging slot of the host view of a view of per-frame memory, made when
/// the title made the view, or the address and length of the bytes of the
/// fed heap such a view reads (no host view made), or the entry of a shader
/// view of a placed texture or a mip handle (`stage::carry`), for a bind to
/// name without a lookup; zero for any other view. The title's table fill copies a slot's
/// 32 bytes whole (`descriptor_table_fill`) and its device calls copy slots
/// whole ([`copy_simple`]); bytes 12 to 32 are the layer's alone.
#[derive(Clone, Copy)]
pub(crate) struct Record {
    pub(crate) i: u32,
    pub(crate) generation: u32,
    pub(crate) carried: [u32; 5],
}

/// The record at `handle` (a slot of a view heap), if it names a view that
/// is no constant buffer view (those name host memory of the draw's own):
/// what a staged view is found by (`stage`).
pub(crate) fn staged_record(raw_handle: u64) -> Option<Record> {
    // (The handle is a view's descriptor slot the title passes back, 32
    // bytes.)
    staged_from_u32(read_record::<8>(raw_handle))
}

pub(crate) fn staged_from_words(data_words: [u64; 4]) -> Option<Record> {
    // SAFETY: both arrays are 32 bytes with every bit pattern valid.
    staged_from_u32(unsafe { mem::transmute::<[u64; 4], [u32; 8]>(data_words) })
}

fn staged_from_u32([marker, i, generation, left, right, c, d, e]: [u32; 8]) -> Option<Record> {
    (marker == VIEW_TAG && generation >> KIND_SHIFT != CONSTANT).then_some(Record {
        i,
        generation,
        carried: [left, right, c, d, e],
    })
}

/// A description of `N` words, if the title passes one.
fn words<const N: usize>(descriptor: *const [u32; N]) -> Option<[u32; N]> {
    // SAFETY: the title passes a description or null.
    (!descriptor.is_null()).then(|| unsafe { descriptor.read_unaligned() })
}

/// Device method.
pub(crate) extern "system" fn create_cbv(_: This, descriptor: *const [u32; 4], raw_handle: u64) {
    let _zone = velo_tracy::zone_fine!("views: the title creates a view");
    if let Some([low, high, size, _]) = words(descriptor) {
        let address = u64::from(low) | u64::from(high) << 32;
        record(raw_handle, View::Constant(address, size));
    }
}

/// Device method.
pub(crate) extern "system" fn create_srv(
    _: This,
    resource: This,
    descriptor: *const [u32; 10],
    raw_handle: u64,
) {
    let _zone = velo_tracy::zone_fine!("views: the title creates a view");
    record(
        raw_handle,
        View::shader(resource as usize, words(descriptor)),
    );
}

/// Device method.
pub(crate) extern "system" fn create_uav(
    _: This,
    resource: This,
    counter: This,
    descriptor: *const [u32; 10],
    raw_handle: u64,
) {
    let _zone = velo_tracy::zone_fine!("views: the title creates a view");
    let resource_view = View::unordered(resource as usize, counter as usize, words(descriptor));
    record(raw_handle, resource_view);
}

/// Device methods 0x230 and 0x238: shader resource and unordered access
/// views of memory the title placed itself, `(resource desc, view desc,
/// handle)`.
pub(crate) extern "system" fn create_placed_srv(
    _: This,
    resource: *const [u32; 14],
    descriptor: *const [u32; 16],
    raw_handle: u64,
) {
    let _zone = velo_tracy::zone_fine!("views: the title creates a view");
    if let (Some(resource), Some(descriptor)) = (words(resource), words(descriptor)) {
        let resource = resource::placed_desc_key(&resource);
        let descriptor = normalize_placed_desc(false, &descriptor);
        // A mip handle where the address was: the view of the handle's
        // texture (`crate::mips`; the title's view writers call it directly).
        if mips::is_handle(u64::from(descriptor[10]) | u64::from(descriptor[11]) << 32) {
            mips::view_of(&resource, &descriptor, raw_handle, true);
            return;
        }
        if resource[0] == 1 && perf_flags::placed_buffer_fast() {
            placed_buffer_record(raw_handle, false, &resource, &descriptor);
            return;
        }
        let resource_view = View::placed(false, resource, descriptor);
        // A texture of `crate::texevents`: its levels go up now, and the
        // slot is made after their copy, at the next submission.
        if texevents::takes(&resource_view) {
            texevents::placed(&resource_view);
            if raw_handle != 0 {
                event_record(raw_handle, resource_view);
            }
            return;
        }
        texevents::left(&resource_view);
        placed_record(raw_handle, resource_view);
    }
}

/// The record of `view`, a view of a mip handle (`crate::mips`), written at
/// the title slot `handle`, as a texture event's ([`event_record`]).
pub(crate) fn write_mip_view(raw_handle: u64, resource_view: View) {
    event_record(raw_handle, resource_view);
}

/// The record of a texture event's `view` (a placed texture of
/// `crate::texevents`, [`create_placed_srv`], or a view of a mip handle,
/// [`write_mip_view`]) written at the title slot `handle`, its slot made at
/// the next drain after the texture's copies.
///
/// The record is the slot's own (`crate::texevents::slot_writing`): a
/// making judges a record of the registry by whether it is the slot's own
/// or copied into it (`crate::texevents::hold`), and so the record it reads
/// and the slot's own record it compares with must be of one time. Every
/// making holds its host heap's lock over the slot's records
/// (`host::HostHeap::mirror_by`) from its read of the record to the end of
/// its judgement; the record and its note as the slot's own are written
/// under that lock ([`apart_from_makings`]), so a making reads both before
/// the write or both after it.
fn event_record(raw_handle: u64, resource_view: View) {
    let [i, generation] = words_for(&resource_view);
    let carried = stage::carry(&resource_view, i, generation);
    #[cfg(feature = "diagnostics")]
    RECORDS[EVENT_WRITES].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Take a persistent table's rewrite lock before the host heap's lock below, never under it.
    tablefill::will_write(raw_handle, 1);
    let in_shader_heap = apart_from_makings(raw_handle, || {
        texevents::slot_writing(raw_handle, u64::from(generation) << 32 | u64::from(i));
        write_words_in_table(raw_handle, i, generation, Some(carried));
    });
    if in_shader_heap || !perf_flags::batch_remake() {
        texevents::slot_written(raw_handle);
    }
}

/// Runs `f`, a write at `handle`, while no making of the slot's host slot
/// runs: under its host heap's lock over the slots' records
/// (`host::HostHeap::apart`), or, before the host heap is made, under the
/// lock its making replays the slots written by then under ([`Heap::host`]).
/// `f` may take the texture registry's lock (after those, as every making
/// does) and no lock of this module's.
fn apart_from_makings(raw_handle: u64, callback: impl FnOnce()) -> bool {
    let Some((heap, index)) = shader_slot(raw_handle) else {
        callback();
        return false;
    };
    if let Some(host) = heap.host.get() {
        match host {
            Some(host) => host.apart(index, callback),
            None => callback(),
        }
        return true;
    }
    let waiting = heap
        .pending
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    match heap.host.get() {
        Some(Some(host)) => {
            drop(waiting);
            host.apart(index, callback)
        }
        _ => callback(),
    }
    true
}

pub(crate) extern "system" fn create_placed_uav(
    _: This,
    resource: *const [u32; 14],
    descriptor: *const [u32; 16],
    raw_handle: u64,
) {
    let _zone = velo_tracy::zone_fine!("views: the title creates a view");
    if let (Some(resource), Some(descriptor)) = (words(resource), words(descriptor)) {
        let resource = resource::placed_desc_key(&resource);
        let descriptor = normalize_placed_desc(true, &descriptor);
        if resource[0] == 1 && perf_flags::placed_buffer_fast() {
            placed_buffer_record(raw_handle, true, &resource, &descriptor);
            return;
        }
        placed_record(raw_handle, View::placed(true, resource, descriptor));
    }
}

/// [`record`] of a view of placed memory: a view of per-frame memory has
/// its host view made now, by the calling thread, and its record carries
/// the slot, or it reads bytes of the fed heap and its record carries their
/// place ([`Record::carried`], `stage::carry`).
fn placed_record(raw_handle: u64, resource_view: View) {
    if raw_handle == 0 {
        return;
    }
    let [i, generation] = if perf_flags::placed_words_fast() {
        words_for_placed_normalized(&resource_view)
    } else {
        words_for(&resource_view)
    };
    let carried = stage::carry(&resource_view, i, generation);
    write_words(raw_handle, i, generation, Some(carried));
    // With the padding normalized ([`normalize_placed_desc`]) a view of a
    // texture placed where one of the same shape was gets the record that
    // view had, so the slot would be taken for unchanged and keep the old
    // texture's copy, which the old texture's release then makes null (black
    // squares until something makes the slot again, seen at load-in). The
    // title's create always makes the slot, as every create did when the
    // padding made each record new.
    if let Some((heap, index)) = shader_slot(raw_handle)
        && let Some(Some(host)) = heap.host.get()
    {
        host.remake(index, raw_handle, host::By::Write);
        return;
    }
    mirror(raw_handle, host::By::Write);
}

/// Zero-`Arc` placed-buffer variant of [`placed_record`] (`VELO_PLACED_BUFFER_FAST=1`).
fn placed_buffer_record(
    raw_handle: u64,
    unordered: bool,
    resource: &[u32; 14],
    descriptor: &[u32; 16],
) {
    if raw_handle == 0 {
        return;
    }
    let [i, generation] = placed_buffer_words(unordered, resource, descriptor);
    let (carried, fed_bytes) =
        stage::carry_placed_buffer(unordered, resource, descriptor, i, generation);
    write_words(raw_handle, i, generation, Some(carried));
    if let Some((heap, index)) = shader_slot(raw_handle)
        && let Some(Some(host)) = heap.host.get()
    {
        host.note_placed_buffer_write(
            index, raw_handle, unordered, resource, descriptor, fed_bytes,
        );
        return;
    }
    mirror(raw_handle, host::By::Write);
}

/// Device method.
pub(crate) extern "system" fn create_sampler(
    _: This,
    descriptor: *const [u32; 13],
    raw_handle: u64,
) {
    if let Some(descriptor) = words(descriptor) {
        record(raw_handle, View::Sampler(tls_arc(&TLS_VIEW_13, descriptor)));
    }
}

/// Device method 0x1e8.
pub(crate) extern "system" fn create_sampler_x(
    _: This,
    descriptor: *const [u32; 27],
    raw_handle: u64,
) {
    if let Some(descriptor) = words(descriptor) {
        record(
            raw_handle,
            View::ConsoleSampler(tls_arc(&TLS_VIEW_27, descriptor)),
        );
    }
}

/// Device method: `count` descriptors of `kind` from `src` to `dst`.
pub(crate) extern "system" fn copy_simple(
    _: This,
    total: u32,
    target: u64,
    source: u64,
    category: u32,
) {
    let _zone = velo_tracy::zone_fine!("views: the title copies views");
    let Some(step) = increment(category).map(u64::from) else {
        return;
    };
    let length = u64::from(total) * step;
    if target != 0 && source != 0 {
        // Slot by slot, each write counted in its stripe ([`writing`]); from
        // the last slot back where the destination overlaps the source past
        // its start, as a copy of the whole range would.
        let back = target > source && target < source + length;
        // Before the first slot changes (`crate::list::thin`).
        if category == VIEWS_KIND {
            tablefill::will_write(target, length);
        }
        for index in 0..u64::from(total) {
            let location = (if back {
                u64::from(total) - 1 - index
            } else {
                index
            }) * step;
            match step {
                32 => copy_record::<8>(target + location, source + location),
                16 => copy_record::<4>(target + location, source + location),
                // SAFETY: RTV/DSV slots have their own record format.
                _ => unsafe {
                    ptr::copy(
                        (source + location) as *const u8,
                        (target + location) as *mut u8,
                        step as usize,
                    )
                },
            }
        }
        for index in 0..u64::from(total) {
            mirror(target + index * step, host::By::Write);
        }
        // The only writes into the title's persistent tables.
        if category == VIEWS_KIND {
            tablefill::written(target, length);
        }
    }
}

fn copy_record<const N: usize>(target: u64, source: u64) {
    if target == source {
        return;
    }
    // Read the whole source before taking the destination guard, since
    // the two slots can hash to the same stripe.
    let data_words = read_record::<N>(source);
    let _writing = writing(target);
    // SAFETY: CopyDescriptorsSimple gave both slots with this format.
    unsafe { store_words(target, data_words) };
}

/// Device method: ranges of descriptors (start and count each) gathered
/// from the sources and scattered to the destinations, in order.
#[allow(clippy::too_many_arguments)] // the method's own arguments
pub(crate) extern "system" fn copy(
    _: This,
    target_ranges: u32,
    target_starts: *const u64,
    target_sizes: *const u32,
    source_ranges: u32,
    source_starts: *const u64,
    source_sizes: *const u32,
    category: u32,
) {
    let _zone = velo_tracy::zone_fine!("views: the title copies views");
    let Some(step) = increment(category) else {
        return;
    };
    // Each range as (start, count); a null size array means one descriptor
    // per range.
    let spans = |number: u32, starts: *const u64, sizes: *const u32| -> Vec<(u64, u32)> {
        (0..number as usize)
            .map(|index| {
                // SAFETY: the title passes `n` starts and sizes (or null sizes).
                unsafe {
                    (
                        *starts.add(index),
                        if sizes.is_null() {
                            1
                        } else {
                            *sizes.add(index)
                        },
                    )
                }
            })
            .collect()
    };
    if target_starts.is_null() || source_starts.is_null() {
        return;
    }
    let source = spans(source_ranges, source_starts, source_sizes);
    let mut target = spans(target_ranges, target_starts, target_sizes).into_iter();
    let (mut destination, mut space_left) = target.next().unwrap_or((0, 0));
    for (mut origin, mut left) in source {
        while left > 0 {
            while space_left == 0 {
                let Some(following) = target.next() else {
                    return;
                };
                (destination, space_left) = following;
            }
            let n = left.min(space_left);
            copy_simple(ptr::null(), n, destination, origin, category);
            let raw_bytes = u64::from(n) * u64::from(step);
            (destination, origin, space_left, left) = (
                destination + raw_bytes,
                origin + raw_bytes,
                space_left - n,
                left - n,
            );
        }
    }
}

/// The view recorded at `handle`, if one is.
pub(crate) fn rtv_record(raw_handle: u64) -> Option<RtvRecord> {
    tagged_record(raw_handle, RTV_TAG)
}

/// The depth view recorded at `handle`, if one is.
pub(crate) fn dsv_record(raw_handle: u64) -> Option<RtvRecord> {
    tagged_record(raw_handle, DSV_TAG)
}

fn tagged_record(raw_handle: u64, marker: u32) -> Option<RtvRecord> {
    if raw_handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let record = unsafe { (raw_handle as *const RtvRecord).read_unaligned() };
    (record.tag == marker).then_some(record)
}

/// Device method.
pub(crate) extern "system" fn create_heap(
    _: This,
    descriptor_pointer: *const HeapDesc,
    interface_id: *const Iid,
    current: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { descriptor_pointer.as_ref() }) else {
        return E_INVALIDARG;
    };
    let Some(size) =
        increment(desc.kind).map(|item| u64::from(item) * u64::from(desc.count.max(1)))
    else {
        return E_INVALIDARG;
    };
    // SAFETY: read only as a hint: a title that passes the plain
    // description has its own stack or data after it.
    let placement = unsafe {
        descriptor_pointer
            .add(1)
            .cast::<Placement>()
            .read_unaligned()
    };
    // shortcut: a placement is recognised by its size matching the count,
    // since the plain and extended descriptions share the slot and the
    // interface version; find the flag that tells them apart if a title
    // trips over this.
    let placed = placement.address != 0
        && placement.size == size
        && placement.address.checked_add(size).is_some();
    tracing::debug!(?desc, placed, "descriptor heap: created");
    let (begin, memory) = if placed {
        (placement.address, None)
    } else {
        match Memory::zeroed(size, 64) {
            Ok(memory) => (memory.address(), Some(memory)),
            Err(error) => return error,
        }
    };
    let visible = desc.shader_visible();
    let heap = std::sync::Arc::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        start: begin,
        memory,
        host: std::sync::OnceLock::new(),
        pending: Default::default(),
    });
    let span = begin.checked_add(size).filter(|_| visible);
    if let Some(finish) = span {
        SHADER_HEAPS.register(begin, finish, &heap);
    }
    let pointer = std::sync::Arc::as_ptr(&heap);
    let created = object::hand_out_shared(DESCRIPTOR_HEAP, heap, interface_id, &HEAP_IIDS, current);
    if span.is_some() && created != object::S_OK {
        SHADER_HEAPS.unregister(pointer);
    }
    created
}

extern "system" fn query(current: This, interface_id: *const Iid, output: *mut This) -> HRESULT {
    let located = object::is(interface_id, &HEAP_IIDS).then_some(current);
    object::answer(DESCRIPTOR_HEAP, interface_id, located, output)
}
extern "system" fn release(current: This) -> u32 {
    let left = object::release_shared::<Heap, _>(current, || {
        if !heap(current).desc.shader_visible() {
            return None;
        }
        let missing = SHADER_HEAPS.unregister(current.cast::<Heap>())?;
        (!missing.owns_memory()).then(|| PlacedDrain(std::sync::Arc::downgrade(&missing)))
    });
    if left == 1 && heapahead::forget(current as usize) {
        return release(current);
    }
    left
}
extern "system" fn desc(current: This, heap_descriptor: *mut HeapDesc) {
    if !heap_descriptor.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { heap_descriptor.write(heap(current).desc) };
    }
}
/// The same address for the CPU and the GPU start.
extern "system" fn start(current: This) -> u64 {
    heap(current).start
}

/// IUnknown 3, object 4, device child 1, heap 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<DESCRIPTOR_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = desc as *const (); // 0x40
    f[9] = start as *const (); // 0x48 CPU
    f[10] = start as *const (); // 0x50 GPU
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::{normalize_placed_desc, shape_of};

    #[test]
    fn normalize_placed_desc_preserves_tex1d_array_srv_min_lod_clamp() {
        let mut first = [0xDEAD_BEEF; 16];
        first[0] = 28; // DXGI_FORMAT_R8G8B8A8_UNORM
        first[1] = 3; // D3D12_SRV_DIMENSION_TEXTURE1DARRAY
        first[2] = 0x1688; // Shader4ComponentMapping
        first[3] = 0xCAFE_BABE; // alignment padding (must be zeroed)
        first[4] = 0; // MostDetailedMip
        first[5] = 4; // MipLevels
        first[6] = 1; // FirstArraySlice
        first[7] = 2; // ArraySize
        first[8] = 2.0f32.to_bits(); // ResourceMinLODClamp (must survive)
        first[9] = 0xBAAD_F00D; // union tail padding (must be zeroed)
        first[10] = 0x1111_2222; // placed address lo
        first[11] = 0x0000_0001; // placed address hi
        // a[12..16] stay 0xDEAD_BEEF (console trailing fields, must be zeroed)

        let norm_a = normalize_placed_desc(false, &first);
        assert_eq!(norm_a[3], 0, "SRV alignment padding word 3 must be zeroed");
        assert_eq!(
            norm_a[8],
            2.0f32.to_bits(),
            "Texture1DArray SRV ResourceMinLODClamp (word 8) must be preserved"
        );
        assert_eq!(norm_a[9], 0, "SRV union tail word 9 must be zeroed");
        assert_eq!(norm_a[10], first[10]);
        assert_eq!(norm_a[11], first[11]);
        assert_eq!(
            &norm_a[12..],
            &[0, 0, 0, 0],
            "console trailing words 12..16 must be zeroed"
        );

        let mut second = first;
        second[8] = 3.0f32.to_bits();
        let resource = [0u32; 14];
        assert_ne!(
            shape_of(false, &resource, &first).0,
            shape_of(false, &resource, &second).0,
            "Texture1DArray SRVs with different ResourceMinLODClamp must produce distinct Shape keys"
        );

        let mut a_dirty = first;
        a_dirty[3] = 0x1234_5678;
        a_dirty[9] = 0x8765_4321;
        a_dirty[12] = 0xAAAA_BBBB;
        assert_eq!(
            shape_of(false, &resource, &first).0,
            shape_of(false, &resource, &a_dirty).0,
            "identical Texture1DArray SRVs with different padding/tail garbage must produce the same Shape key"
        );

        // UAV Texture1DArray uses 5 words (0..5); words 5..10 remain zeroed.
        let mut uav = [0xDEAD_BEEF; 16];
        uav[0] = 28;
        uav[1] = 3; // D3D12_UAV_DIMENSION_TEXTURE1DARRAY
        uav[2] = 0; // MipSlice
        uav[3] = 1; // FirstArraySlice
        uav[4] = 2; // ArraySize
        uav[10] = 0x3333_4444;
        uav[11] = 0x0000_0002;
        let norm_uav = normalize_placed_desc(true, &uav);
        assert_eq!(&norm_uav[..5], &uav[..5]);
        assert_eq!(&norm_uav[5..10], &[0; 5]);
        assert_eq!(norm_uav[10], uav[10]);
        assert_eq!(norm_uav[11], uav[11]);
        assert_eq!(&norm_uav[12..], &[0; 4]);
    }
}

#[cfg(test)]
#[test]
fn tls_arc_reuses_allocation_across_temporary_views_and_detaches_when_retained() {
    let first_pointer = {
        let placed_result = View::placed(false, [1; 14], [2; 16]);
        let View::Placed(_, r, d) = &placed_result else {
            panic!()
        };
        (std::sync::Arc::as_ptr(r), std::sync::Arc::as_ptr(d))
    };
    for index in 3..32u32 {
        let placed_result = View::placed(false, [index; 14], [index + 1; 16]);
        let View::Placed(_, r, d) = &placed_result else {
            panic!()
        };
        assert_eq!(
            (std::sync::Arc::as_ptr(r), std::sync::Arc::as_ptr(d)),
            first_pointer
        );
        assert_eq!(r[0], index);
        assert_eq!(d[0], index + 1);
    }
    // Retaining a clone forces the next temporary call to allocate fresh backing without mutating the retained view.
    let retained = View::shader(7, Some([99; 10]));
    let following = View::shader(7, Some([11; 10]));
    let (View::Shader(_, Some(r_result)), View::Shader(_, Some(r_next))) = (&retained, &following)
    else {
        panic!();
    };
    assert_ne!(
        std::sync::Arc::as_ptr(r_result),
        std::sync::Arc::as_ptr(r_next)
    );
    assert_eq!(r_result[0], 99);
    assert_eq!(r_next[0], 11);
}
