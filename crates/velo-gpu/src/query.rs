//! Query heaps, and the title's occlusion queries on the host GPU.
//!
//! A title heap keeps one answer per query ([`Answers`]). The title's
//! occlusion queries run as host queries in segments ([`OnList`]): at every
//! title Begin or End the host query open on the host list is ended, and if
//! title queries are still open a new one is begun, so at most one host
//! occlusion query is active at a time although the title nests them
//! (Vulkan forbids two active queries of one type). Each segment's count is
//! added to every title query that was open for it when the list has run;
//! the title's `ResolveQueryData` stores the answers into its buffer when
//! the resolving list has run (`crate::list` `resolve_queries`).
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::host;
use crate::host::HostList;
use crate::hostmem;
use crate::hostmem::Pool;
use crate::queue::Written;
use std::mem;
use std::ptr;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32;

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUERY_HEAP, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x0d9658ae,
        0xed45,
        0x469e,
        [0xa6, 0x1d, 0x97, 0x0e, 0xc5, 0x83, 0xca, 0xb4],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// D3D12 query types.
pub(crate) const OCCLUSION: u32 = 0;
pub(crate) const BINARY_OCCLUSION: u32 = 1;
pub(crate) const TIMESTAMP: u32 = 2;
pub(crate) const PIPELINE_STATISTICS: u32 = 3;
/// D3D12's occlusion heap type.
const HEAP_OCCLUSION: u32 = 0;

/// The answer of an occlusion query the host did not count: a million
/// samples, visible to every test.
pub(crate) const OLD: u64 = 1 << 20;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Desc {
    kind: u32,
    count: u32,
    nodes: u32,
}

/// A heap's answers, one per query: the answer, then (diagnostics) a word
/// that is not 0 from the recording of the query's End until the list that
/// ended it has run. Held by the heap and by every host list whose steps
/// name them, until it is reset.
pub(crate) struct Answers {
    words: Box<[[AtomicU64; 2]]>,
}

impl Answers {
    fn answer(&self, index: u32) -> usize {
        ptr::from_ref(&self.words[index as usize][0]) as usize
    }
    #[cfg(feature = "diagnostics")]
    fn pending(&self, index: u32) -> &AtomicU64 {
        &self.words[index as usize][1]
    }
}

#[repr(C)]
struct Heap {
    object: Object,
    desc: Desc,
    answers: Arc<Answers>,
}

/// Our query heap behind `this`, if it is one.
fn heap<'a>(current: This) -> Option<&'a Heap> {
    if current.is_null() {
        return None;
    }
    // SAFETY: the title passes an object of ours; its table says which.
    let ours = unsafe { &*current }.table() == FUNCTIONS.0.as_ptr();
    // SAFETY: a heap of ours.
    ours.then(|| unsafe { &*current.cast::<Heap>() })
}

/// The occlusion heap behind `this` and query `index` in it, if the layer
/// answers it (an occlusion heap, `index` in it).
fn occlusion<'a>(current: This, index: u32) -> Option<&'a Heap> {
    let heap = heap(current).filter(|item| item.desc.kind == HEAP_OCCLUSION)?;
    if index >= heap.desc.count {
        count(C_BEYOND, 1);
        return None;
    }
    Some(heap)
}

/// Device method.
pub(crate) extern "system" fn create(
    _: This,
    desc: *const Desc,
    interface_id: *const Iid,
    current: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "query heap: created");
    let data_words = (0..desc.count)
        .map(|_| [AtomicU64::new(OLD), AtomicU64::new(0)])
        .collect();
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        answers: Arc::new(Answers { words: data_words }),
    });
    object::hand_out(QUERY_HEAP, heap, interface_id, &HEAP_IIDS, current)
}

extern "system" fn query(current: This, interface_id: *const Iid, output: *mut This) -> HRESULT {
    object::answer(
        QUERY_HEAP,
        interface_id,
        object::is(interface_id, &HEAP_IIDS).then_some(current),
        output,
    )
}
extern "system" fn release(current: This) -> u32 {
    object::release_boxed::<Heap>(current)
}

/// IUnknown 3, object 4, device child 1.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<QUERY_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

/// The title's `ResolveQueryData(heap, OCCLUSION, first, n)` with the
/// queries answered: the heap's answers (to be held by the resolving list)
/// and the address of each answer of `first..first + n` that is in the heap
/// (the rest are not resolved, counted). `None`: not one the layer answers.
pub(crate) fn resolved(
    current: This,
    category: u32,
    first: u32,
    number: u32,
) -> Option<(Arc<Answers>, Vec<usize>)> {
    count(C_RESOLVES + type_place(category), 1);
    count(C_RESOLVED + type_place(category), u64::from(number));
    if category != OCCLUSION {
        return None;
    }
    let heap = heap(current).filter(|item| item.desc.kind == HEAP_OCCLUSION)?;
    let finish = first.saturating_add(number);
    let inside = finish.min(heap.desc.count);
    count(C_RESOLVED_BEYOND, u64::from(finish - inside.max(first)));
    let location = (first..inside)
        .map(|index| heap.answers.answer(index))
        .collect();
    Some((heap.answers.clone(), location))
}

/// The answer at `at` (one of [`Answers`]), as the resolving list's landing
/// stores it into the title's buffer (`crate::queue::Written::Answer`);
/// counted by value (diagnostics).
pub(crate) fn landed(location: usize) -> u64 {
    // SAFETY: an answer of a heap the resolving list holds.
    let value = unsafe { &*(location as *const AtomicU64) }.load(Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        // SAFETY: the answer's pending word follows it.
        let waiting = unsafe { &*((location + 8) as *const AtomicU64) }.load(Ordering::Relaxed);
        if waiting != 0 {
            count(C_LATE, 1);
        }
        let band = match value {
            0 => 0,
            1..=16 => 1,
            17..=1023 => 2,
            _ => 3,
        };
        count(C_BANDS + band, 1);
    }
    value
}

/// Host queries a chunk of a list's slots holds.
const CHUNK: u32 = 512;

/// The most title queries open on one host list at once; a Begin beyond is
/// not counted (the old answer).
const OPEN_MOST: usize = 64;

/// A host list's occlusion queries (`crate::host::HostList::queries`).
#[derive(Default)]
pub(crate) struct OnList {
    state: Mutex<Queries>,
    /// A title query is open on the list: its draws are told
    /// ([`drawn`]).
    open: AtomicBool,
}

impl OnList {
    pub(crate) fn open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }
    /// The list's steps name `answers` (a resolve's): held until its reset.
    pub(crate) fn hold(&self, answers: Arc<Answers>) {
        self.state().hold(&answers);
    }
    fn state(&self) -> MutexGuard<'_, Queries> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

#[derive(Default)]
struct Queries {
    /// Host query heaps and their mapped read-back buffers, kept over
    /// resets.
    chunks: Vec<Chunk>,
    /// Slots taken since the reset, from the first chunk's first on.
    used: u32,
    /// The title queries open on the list.
    open: Vec<Open>,
    /// The host slot of the segment open now.
    segment: Option<u32>,
    /// Answers the list's steps name, each once.
    held: Vec<Arc<Answers>>,
}

struct Chunk {
    heap: Win32::Graphics::Direct3D12::ID3D12QueryHeap,
    back: Win32::Graphics::Direct3D12::ID3D12Resource,
    data: *const u64,
}

// SAFETY: D3D12 objects are free-threaded; `data` is a persistent mapping
// read once the list has run.
unsafe impl Send for Chunk {}

/// A title query open on a host list.
pub(crate) struct Open {
    answers: Arc<Answers>,
    index: u32,
    /// The title's draws while it was open, and those that reached the
    /// host.
    draws: u64,
    recorded: u64,
    /// The host slots of its segments on this list whose steps are not
    /// recorded yet ([`Queries::flush`]).
    slots: Vec<u32>,
    /// Begun on this list, its step from zero not recorded yet.
    fresh: bool,
    segments: u32,
    /// It was begun in an earlier part of its title list ([`hand_over`]).
    cut: bool,
    /// A segment could not be had for it (no host slot).
    lost: bool,
}

impl Queries {
    fn hold(&mut self, answers: &Arc<Answers>) {
        if !self
            .held
            .iter()
            .any(|this_held| Arc::ptr_eq(this_held, answers))
        {
            self.held.push(answers.clone());
        }
    }

    /// The steps that give query `o` its count on this list, done when the
    /// list has run: from zero if it was begun here, then each segment's
    /// count added. Recorded when it ends or goes on in the next part, not
    /// at each segment: a query the title never ends on the list (the
    /// per-item queries of a context whose +0xC is not 1) gets only the old
    /// answer at the close.
    fn flush(&self, host_list: &HostList, open: &mut Open) {
        let location = open.answers.answer(open.index) as *mut u8;
        if mem::take(&mut open.fresh) {
            host_list.defer_write(location, Written::Own(0), 8);
        }
        for slot in open.slots.drain(..) {
            let chunk = &self.chunks[(slot / CHUNK) as usize];
            // SAFETY: inside the chunk's mapping.
            let origin = unsafe { chunk.data.add((slot % CHUNK) as usize) } as usize;
            host_list.defer_write(location, Written::Add(origin), 8);
        }
    }

    /// Ends the open segment, if any: its count goes to every open query.
    fn end_segment(&mut self, host_list: &HostList) {
        let Some(slot) = self.segment.take() else {
            return;
        };
        let chunk = &self.chunks[(slot / CHUNK) as usize];
        host_list.mark_work();
        // SAFETY: an open list; our heap, the slot begun on it.
        unsafe {
            host_list.list.EndQuery(
                &chunk.heap,
                Win32::Graphics::Direct3D12::D3D12_QUERY_TYPE_OCCLUSION,
                slot % CHUNK,
            )
        };
        for item in &mut self.open {
            item.segments += 1;
            item.slots.push(slot);
        }
    }

    /// Begins a segment for the open queries, if there are any.
    fn begin_segment(&mut self, host_list: &HostList) {
        if self.open.is_empty() {
            return;
        }
        let slot = self.used;
        if (slot / CHUNK) as usize >= self.chunks.len() {
            match chunk() {
                Some(c) => self.chunks.push(c),
                None => {
                    for item in &mut self.open {
                        item.lost = true;
                    }
                    return;
                }
            }
        }
        self.used += 1;
        #[cfg(feature = "diagnostics")]
        {
            count(C_SEGMENTS, 1);
            SLOTS_MOST.fetch_max(u64::from(self.used), Ordering::Relaxed);
        }
        let chunk = &self.chunks[(slot / CHUNK) as usize];
        host_list.mark_work();
        // SAFETY: an open list and our heap; no other host occlusion query
        // is active on it.
        unsafe {
            host_list.list.BeginQuery(
                &chunk.heap,
                Win32::Graphics::Direct3D12::D3D12_QUERY_TYPE_OCCLUSION,
                slot % CHUNK,
            )
        };
        self.segment = Some(slot);
    }
}

/// Query `q`, no longer open on `list`, is answered: the old answer if the
/// host could not count it.
fn finish(host_list: &HostList, open: &Open) {
    #[cfg(feature = "diagnostics")]
    {
        if open.segments > 1 {
            count(C_SPLIT, 1);
        }
        if open.cut {
            count(C_CUT, 1);
        }
        if open.recorded < open.draws {
            count(C_SOME_DROPPED, 1);
        }
    }
    let reason = if open.lost {
        Some(C_NO_SLOT)
    } else if open.draws > 0 && open.recorded == 0 {
        Some(C_NONE_DRAWN)
    } else {
        None
    };
    if let Some(reason) = reason {
        count(reason, 1);
        host_list.defer_write(
            open.answers.answer(open.index) as *mut u8,
            Written::Own(OLD),
            8,
        );
    }
}

/// A chunk of host slots: an occlusion heap and a mapped read-back buffer.
fn chunk() -> Option<Chunk> {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    let device = &host::host()?.device;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let mut payload = ptr::null_mut();
    let readback = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(CHUNK) * 8,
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
    // SAFETY: plain object creation; a read-back buffer stays mapped (it
    // is read only after the lists that resolve into it have run).
    let created = unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_OCCLUSION,
                    Count: CHUNK,
                    NodeMask: 0,
                },
                &mut heap,
            )
            .and_then(|()| {
                device.CreateCommittedResource(
                    &readback,
                    D3D12_HEAP_FLAG_NONE,
                    &descriptor,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut back,
                )
            })
            .and_then(|()| {
                back.as_ref().ok_or_else(windows::core::Error::empty)?.Map(
                    0,
                    None,
                    Some(&mut payload),
                )
            })
    };
    if let Err(e) = created {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| tracing::warn!(error = %e, "occlusion queries: no host query heap, the title's queries answer a million samples"));
        return None;
    }
    count(C_CHUNKS, 1);
    hostmem::committed(Pool::ReadBack, &readback, back.as_ref()?);
    host::name(back.as_ref()?, || "host occlusion query results".into());
    Some(Chunk {
        heap: heap?,
        back: back?,
        data: payload.cast(),
    })
}

/// The title's `BeginQuery(heap, kind, index)` on host list `list`.
pub(crate) fn begin(host_list: &HostList, heap: This, category: u32, index: u32) {
    count(C_BEGINS + type_place(category), 1);
    if category != OCCLUSION {
        return;
    }
    let Some(heap) = occlusion(heap, index) else {
        return;
    };
    let mut state_result = host_list.queries().state();
    state_result.hold(&heap.answers);
    state_result.end_segment(host_list);
    // Begun again while open: what it counted so far is not its answer.
    if let Some(location) = state_result.open.iter().position(|this_open| {
        Arc::ptr_eq(&this_open.answers, &heap.answers) && this_open.index == index
    }) {
        state_result.open.remove(location);
        count(C_TWICE, 1);
    }
    if state_result.open.len() >= OPEN_MOST {
        count(C_FULL, 1);
        host_list.defer_write(heap.answers.answer(index) as *mut u8, Written::Own(OLD), 8);
        state_result.begin_segment(host_list);
        return;
    }
    #[cfg(feature = "diagnostics")]
    if !state_result.open.is_empty() {
        count(C_NESTED, 1);
        DEEPEST.fetch_max(state_result.open.len() as u64 + 1, Ordering::Relaxed);
    }
    state_result.open.push(Open {
        answers: heap.answers.clone(),
        index,
        draws: 0,
        recorded: 0,
        slots: Vec::new(),
        fresh: true,
        segments: 0,
        cut: false,
        lost: false,
    });
    state_result.begin_segment(host_list);
    host_list.queries().open.store(true, Ordering::Relaxed);
}

/// The title's `EndQuery(heap, kind, index)` on host list `list`.
pub(crate) fn end(host_list: &HostList, heap: This, category: u32, index: u32) {
    count(C_ENDS + type_place(category), 1);
    if category != OCCLUSION {
        return;
    }
    let Some(heap) = occlusion(heap, index) else {
        return;
    };
    let mut state_result = host_list.queries().state();
    state_result.hold(&heap.answers);
    match state_result.open.iter().position(|this_open| {
        Arc::ptr_eq(&this_open.answers, &heap.answers) && this_open.index == index
    }) {
        None => {
            // Begun on another list, or not at all: not counted here.
            count(C_UNBEGUN, 1);
            host_list.defer_write(heap.answers.answer(index) as *mut u8, Written::Own(OLD), 8);
        }
        Some(location) => {
            state_result.end_segment(host_list);
            let mut remove_result = state_result.open.remove(location);
            state_result.flush(host_list, &mut remove_result);
            finish(host_list, &remove_result);
            state_result.begin_segment(host_list);
        }
    }
    host_list
        .queries()
        .open
        .store(!state_result.open.is_empty(), Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        heap.answers.pending(index).store(1, Ordering::Relaxed);
        let location = ptr::from_ref(heap.answers.pending(index)) as *mut u8;
        host_list.defer_write(location, Written::Own(0), 8);
    }
}

/// A title draw on `list` (`ran`: recorded on the host), with title
/// queries open there: they note it. `what` describes the host pipeline
/// and targets it drew with (diagnostics).
pub(crate) fn drawn(host_list: &HostList, ran: bool, subject: impl FnOnce() -> String) {
    if !host_list.queries().open() {
        return;
    }
    let mut state_result = host_list.queries().state();
    if state_result.open.is_empty() {
        return;
    }
    for item in &mut state_result.open {
        item.draws += 1;
        item.recorded += u64::from(ran);
    }
    drop(state_result);
    #[cfg(feature = "diagnostics")]
    {
        count(C_DRAWS, 1);
        if !ran {
            count(C_DRAWS_DROPPED, 1);
        }
        *INSIDE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(subject())
            .or_default() += 1;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = subject;
}

/// Records `work`, a draw of the layer's own, into `list` outside the
/// title's queries: the open segment ends before it and another begins
/// after, so no query counts its samples.
pub(crate) fn outside(host_list: &HostList, workload: impl FnOnce()) {
    if !host_list.queries().open() {
        return workload();
    }
    host_list.queries().state().end_segment(host_list);
    workload();
    host_list.queries().state().begin_segment(host_list);
}

/// `list` is closed where its title list waits for a memory value
/// (`crate::list` `cut`): the open segment ends there, and the open
/// queries go on in the next part ([`take_over`]).
pub(crate) fn hand_over(host_list: &HostList) -> Vec<Open> {
    let mut state_result = host_list.queries().state();
    state_result.end_segment(host_list);
    host_list.queries().open.store(false, Ordering::Relaxed);
    let mut open = mem::take(&mut state_result.open);
    for item in &mut open {
        state_result.flush(host_list, item);
        item.cut = true;
    }
    open
}

/// The queries `open` of the part before `list` go on in it.
pub(crate) fn take_over(host_list: &HostList, open: Vec<Open>) {
    if open.is_empty() {
        return;
    }
    let mut state_result = host_list.queries().state();
    for item in &open {
        state_result.hold(&item.answers);
    }
    state_result.open = open;
    state_result.begin_segment(host_list);
    host_list.queries().open.store(true, Ordering::Relaxed);
}

/// Before `list` closes: its open segment ends, queries still open get the
/// old answer, and the counts are resolved into the chunks' buffers.
pub(crate) fn close(host_list: &HostList) {
    use windows::Win32::Graphics::Direct3D12::D3D12_QUERY_TYPE_OCCLUSION;
    let mut state_result = host_list.queries().state();
    if state_result.used == 0 && state_result.open.is_empty() {
        return;
    }
    state_result.end_segment(host_list);
    host_list.queries().open.store(false, Ordering::Relaxed);
    for item in mem::take(&mut state_result.open) {
        count(C_OPEN_AT_CLOSE, 1);
        host_list.defer_write(
            item.answers.answer(item.index) as *mut u8,
            Written::Own(OLD),
            8,
        );
    }
    let consumed = state_result.used;
    for (this_index, chunk) in state_result.chunks.iter().enumerate() {
        let origin = this_index as u32 * CHUNK;
        if origin >= consumed {
            break;
        }
        host_list.mark_work();
        // SAFETY: an open list; our heap and read-back buffer, the slots
        // begun and ended on this list.
        unsafe {
            host_list.list.ResolveQueryData(
                &chunk.heap,
                D3D12_QUERY_TYPE_OCCLUSION,
                0,
                (consumed - origin).min(CHUNK),
                &chunk.back,
                0,
            )
        };
    }
}

/// `list` is reset: its slots are free, the answers it held let go.
pub(crate) fn reset(host_list: &HostList) {
    let mut state_result = host_list.queries().state();
    state_result.used = 0;
    state_result.segment = None;
    state_result.open.clear();
    state_result.held.clear();
    host_list.queries().open.store(false, Ordering::Relaxed);
}

// The counters (diagnostics builds).
const C_BEGINS: usize = 0;
const C_ENDS: usize = 5;
const C_RESOLVES: usize = 10;
const C_RESOLVED: usize = 15;
const C_BEYOND: usize = 20;
const C_RESOLVED_BEYOND: usize = 21;
#[cfg(feature = "diagnostics")]
const C_NESTED: usize = 22;
#[cfg(feature = "diagnostics")]
const C_SEGMENTS: usize = 23;
#[cfg(feature = "diagnostics")]
const C_SPLIT: usize = 24;
#[cfg(feature = "diagnostics")]
const C_CUT: usize = 25;
const C_OPEN_AT_CLOSE: usize = 26;
const C_UNBEGUN: usize = 27;
const C_NONE_DRAWN: usize = 28;
const C_NO_SLOT: usize = 29;
const C_FULL: usize = 30;
const C_TWICE: usize = 31;
#[cfg(feature = "diagnostics")]
const C_SOME_DROPPED: usize = 32;
#[cfg(feature = "diagnostics")]
const C_BANDS: usize = 33;
#[cfg(feature = "diagnostics")]
const C_LATE: usize = 37;
#[cfg(feature = "diagnostics")]
const C_DRAWS: usize = 38;
#[cfg(feature = "diagnostics")]
const C_DRAWS_DROPPED: usize = 39;
const C_CHUNKS: usize = 40;
#[cfg(feature = "diagnostics")]
const COUNTERS: usize = 41;

#[cfg(feature = "diagnostics")]
static C: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];

/// The most slots one host list took, the deepest nesting (since the last
/// report).
#[cfg(feature = "diagnostics")]
static SLOTS_MOST: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static DEEPEST: AtomicU64 = AtomicU64::new(0);

/// The host pipelines and targets of draws inside queries, by description
/// (since the last report).
#[cfg(feature = "diagnostics")]
static INSIDE: Mutex<std::collections::BTreeMap<String, u64>> =
    Mutex::new(std::collections::BTreeMap::new());

fn count(location: usize, number: u64) {
    #[cfg(feature = "diagnostics")]
    C[location].fetch_add(number, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (location, number);
}

/// A query type's place among the counters of each kind: the four types,
/// then the rest.
fn type_place(category: u32) -> usize {
    match category {
        OCCLUSION | BINARY_OCCLUSION | TIMESTAMP | PIPELINE_STATISTICS => category as usize,
        _ => 4,
    }
}

/// The report's line (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let c: Vec<u64> = C
        .iter()
        .map(|item| item.swap(0, Ordering::Relaxed))
        .collect();
    let per = |number: usize| c[number] as f64 / frames;
    let types = |origin: usize| {
        format!(
            "occlusion {:.1}, binary {:.1}, timestamp {:.1}, statistics {:.1}, other {:.1}",
            per(origin),
            per(origin + 1),
            per(origin + 2),
            per(origin + 3),
            per(origin + 4)
        )
    };
    let mut inside: Vec<(String, u64)> =
        mem::take(&mut *INSIDE.lock().unwrap_or_else(|error| error.into_inner()))
            .into_iter()
            .collect();
    inside.sort_by(|first, second| second.1.cmp(&first.1));
    let shown: Vec<String> = inside
        .iter()
        .take(6)
        .map(|(subject, n)| format!("{:.1} [{subject}]", *n as f64 / frames))
        .collect();
    tracing::debug!(
        "  occlusion queries on the host, per frame: begins {}; ends {}; resolves {} of queries {}; outside the \
         heap's count: begun or ended {:.1}, resolved {:.1}; nesting: begins with another open {:.1}, deepest {}; \
         segments {:.1}; queries in more than one segment {:.1}, spanning a cut {:.1}; not counted (old answer): \
         open at a host list's close {:.1}, ended without a begin on the list {:.1}, no title draw reached the host \
         {:.1}, no host slot {:.1}, open set full {:.1}, begun again while open {:.1}; queries with some draws \
         dropped {:.1}; answers stored by value: 0 {:.1}, 1-16 {:.1}, 17-1023 {:.1}, 1024 or more {:.1}, with the \
         ending list not landed {:.1}; host slots at most {} a list, chunks made {:.1}; draws inside {:.1} (dropped \
         {:.1}), by host pipeline: {}",
        types(C_BEGINS),
        types(C_ENDS),
        types(C_RESOLVES),
        types(C_RESOLVED),
        per(C_BEYOND),
        per(C_RESOLVED_BEYOND),
        per(C_NESTED),
        DEEPEST.swap(0, Ordering::Relaxed),
        per(C_SEGMENTS),
        per(C_SPLIT),
        per(C_CUT),
        per(C_OPEN_AT_CLOSE),
        per(C_UNBEGUN),
        per(C_NONE_DRAWN),
        per(C_NO_SLOT),
        per(C_FULL),
        per(C_TWICE),
        per(C_SOME_DROPPED),
        per(C_BANDS),
        per(C_BANDS + 1),
        per(C_BANDS + 2),
        per(C_BANDS + 3),
        per(C_LATE),
        SLOTS_MOST.swap(0, Ordering::Relaxed),
        per(C_CHUNKS),
        per(C_DRAWS),
        per(C_DRAWS_DROPPED),
        if shown.is_empty() {
            "none".to_owned()
        } else {
            shown.join(", ")
        },
    );
}
