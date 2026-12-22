//! The title's statements that a range of its graphics heap is written,
//! heard for the heap as a card buffer (`velo_gpu::heapfeed`):
//! each detour turns its function's
//! arguments into byte ranges of title memory and tells the feed. The table
//! for the build is `velo_game::hooks::HeapEvents`. What the feed does
//! with a range is its own.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::mem;
use std::slice;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use velo_game::hooks;
use velo_gpu::gut_uma;
use velo_gpu::uma_harvest;
use velo_hle::reflex;
use velo_recomp::bridge;

use velo_game::hooks::{Function, HeapEvents, ViewItems};
use velo_hle::heapfeed::{self, Event};

mod view_guard;

/// The build's table and the image's base, set before the first detour is
/// placed.
static TABLE: OnceLock<(HeapEvents, usize)> = OnceLock::new();

/// The functions as they were, one per hook, by the indices below.
static ORIGINALS: [AtomicUsize; 18] = [const { AtomicUsize::new(0) }; 18];
const WRITEBACK: usize = 0;
const FLIP: usize = 1;
const ENQUEUE_LISTS: usize = 2;
const ENQUEUE_BATCH: usize = 3;
const KICK: usize = 4;
const KICK_ASYNC: usize = 5;
const END_PHASE_SUBMIT: usize = 6;
const MATERIAL_CREATE: usize = 7;
const MATERIAL_SET_PARAM: usize = 8;
const MATERIAL_SET_TEXTURE: usize = 9;
const MATERIAL_REBUILD_TEXTURES: usize = 10;
const MATERIAL_BIND: usize = 11;
const RECORD_REBUILD: usize = 12;
const DRAWPACKET_BUILD: usize = 13;
const DISCARD_BATCH: usize = 14;
const VIEW_FINISH: usize = 15;
const MATERIAL_COPY_PARAM: usize = 16;
#[cfg(feature = "diagnostics")]
const HIT_RECORD: usize = 17;

/// # Safety
/// Slot `row` of [`ORIGINALS`] holds the function as it was, of type `F`
/// (stored by the detour before the hook could be reached).
unsafe fn original<F: Copy>(table_row: usize) -> F {
    let location = ORIGINALS[table_row].load(Ordering::Acquire);
    // SAFETY: by the contract, a function pointer of type `F`.
    unsafe { mem::transmute_copy(&location) }
}

/// A field of a title structure.
///
/// # Safety
/// `address` is readable for a `T`.
unsafe fn load<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_unaligned() }
}

/// A title global, which other threads may store meanwhile (a single
/// aligned load).
///
/// # Safety
/// `address` is a global of the title's image, aligned for a `T`.
unsafe fn global<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_volatile() }
}

/// What the detours saw that the reading of the title's code says does not
/// happen, since the start, by the indices below: a walk of a page chain longer than the
/// pool has pages (stopped there); a page or a kept cursor outside the
/// transient pool or its page (not marked); a page's mark below its
/// cursor, so of an earlier lifetime of the page (ignored); the bytes by
/// which a context's cursor at the nested enqueue of a kick and of an end
/// of phase stood below its cursor at the outer entry less the trim; the
/// transient bytes allocated inside an async kick. And how often a
/// material's bind ended while a setter of material instances ran on
/// another thread, and of those how often the setter was of the bound
/// material, so that the bind waited for it ([`setters_done`]).
static SEEN: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const WALK_STOPPED: usize = 0;
const OUTSIDE: usize = 1;
const STALE_MARK: usize = 2;
const KICK_BELOW_TRIM: usize = 3;
const END_PHASE_BELOW_TRIM: usize = 4;
const ASYNC_KICK_ALLOCATED: usize = 5;
const BIND_WHILE_SETTING: usize = 6;
const BIND_WAITED: usize = 7;

fn seen(subject: usize, number: u64) {
    SEEN[subject].fetch_add(number, Ordering::Relaxed);
}

/// The flips between two lines of [`SEEN`].
const FLIPS_PER_LINE: u64 = 300;
static FLIPS: AtomicU64 = AtomicU64::new(0);

/// A walk's bound where the title gives none (the entries of a batch, and
/// the pages before the pool is known): a guard against a wrong offset on a
/// title thread, far above what a batch holds.
const WALK_GUARD: usize = 1 << 16;

/// The transient pool as `transient_pool_init` made it, and per page the
/// cursor its holder had at its last kick (0: none since its last release).
struct Pool {
    base: usize,
    page: usize,
    marks: Box<[AtomicUsize]>,
}

impl Pool {
    /// The mark of the page at `memory`, if it is a page of the pool.
    fn mark(&self, memory: usize) -> Option<&AtomicUsize> {
        let displacement = memory.wrapping_sub(self.base);
        if displacement % self.page != 0 {
            return None;
        }
        self.marks.get(displacement / self.page)
    }
}

/// The detours' own state: how far each frame heap's write-back job went
/// (per heap of `FrameHeapGlobals::written_back`, the base it wrote back
/// from and the end of its range; (0, 0) none since the last flip), and the
/// transient pages' marks. The job writes on its thread and the flip reads
/// on the update thread; a page's mark is set by its context's thread at a
/// kick and taken by the enqueuing or discarding thread at its release,
/// which follows the page's retirement. The enqueues and the discard are
/// the only releases of a page to the free list.
struct Marks {
    heaps: Mutex<[(usize, usize); 3]>,
    pool: OnceLock<Pool>,
}

static MARKS: Marks = Marks {
    heaps: Mutex::new([(0, 0); 3]),
    pool: OnceLock::new(),
};

impl Marks {
    /// The write-back job wrote heap `i` back from its base to `end`.
    fn job_wrote(&self, number: usize, base: usize, finish: usize) {
        self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[number] = (base, finish);
    }

    /// Where the job's range of heap `i` ended, if it was of the buffer at
    /// `base`; forgotten either way (the flip moves the heap on).
    fn job_end(&self, number: usize, base: usize) -> Option<usize> {
        let (of, finish) =
            mem::take(&mut self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[number]);
        (of == base && base != 0).then_some(finish)
    }

    /// The transient pool, once the title has made it.
    fn pool(&self, heap_events: &HeapEvents, picture: usize) -> Option<&Pool> {
        if let Some(pool) = self.pool.get() {
            return Some(pool);
        }
        let tp = &heap_events.transient;
        // SAFETY: the title's globals, aligned, in its mapped image; written
        // once by `transient_pool_init` before any page is handed out.
        let (base, page, total) = unsafe {
            (
                global::<usize>(picture + tp.pool_base),
                global::<u32>(picture + tp.page_size) as usize,
                global::<u32>(picture + tp.page_count) as usize,
            )
        };
        if base == 0 || page == 0 || total == 0 {
            return None;
        }
        let marks = (0..total).map(|_| AtomicUsize::new(0)).collect();
        let _ = self.pool.set(Pool { base, page, marks });
        self.pool.get()
    }
}

/// In place of `xmem_cache_writeback_range(address, len)`: the range is
/// final; a range from the current base of a heap the job writes back is
/// the job's (no other writer starts there), and its end is that heap's
/// mark. Then the function.
extern "system" fn written_back(address: usize, length: usize) -> u64 {
    if let Some(finished) = gut_uma::written_back(address, length) {
        return finished;
    }
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize) -> u64 = unsafe { original(WRITEBACK) };
    if uma_harvest::on() {
        uma_harvest::ranges_published(&[(address, length)]);
    }
    if !heapfeed::on() {
        return initial(address, length);
    }
    if let Some((t, picture)) = TABLE.get() {
        if length > 0 {
            heapfeed::written(address, length, Event::WriteBack);
        }
        let this_frame_heaps = &t.frame_heaps;
        for (index, &heap) in this_frame_heaps.written_back.iter().enumerate() {
            // SAFETY: the title's global, eight bytes per heap.
            let base: usize =
                unsafe { global(picture + this_frame_heaps.base + size_of::<u64>() * heap) };
            if base != 0 && base == address {
                MARKS.job_wrote(index, base, address + length);
            }
        }
    }
    // On Xbox UMA, `xmem_cache_writeback_range` (`0x4e4b670`) only runs a
    // `clwb` cache-line writeback loop so the console GPU sees CPU writes in
    // unified DRAM. On PC with `heapfeed::on()`, the host GPU never reads
    // title memory directly (Velo already copied the range to upload memory
    // via CPU), so skipping `clwb` avoids evicting hot CPU cache lines.
    0
}

/// In place of `frameheap_flip()`: before the function, the bottom-up
/// ranges of heaps 1 to 3 that the job did not write back (from its mark,
/// or from the base without one, to the bottom cursor), the buffers of
/// heaps 4 and 5 as the card's own, the transient pool, and the flip.
extern "system" fn flipping() -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn() -> u64 = unsafe { original(FLIP) };
    // Simulation-to-render handoff before RAGE's T_render wait: closes Reflex
    // SimulationEnd (1) early and publishes the tick's frame number to T_render.
    reflex::frame_built();
    if !heapfeed::on() {
        return initial();
    }
    if let Some((t, picture)) = TABLE.get() {
        // SAFETY: the table's globals of this image; the flip runs on the
        // update thread with the render thread idle, so each heap's base and
        // cursors are those of the ending frame.
        unsafe { flip_ranges(t, *picture) };
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        if flips % FLIPS_PER_LINE == 0 {
            print_seen();
        }
    }
    initial()
}

/// The names of the frame heaps' buffers, by heap and buffer slot, for the
/// check's report.
const FRAME_HEAP_BUFFERS: [[&str; 3]; 6] = [
    [
        "frame heap 0, buffer 0",
        "frame heap 0, buffer 1",
        "frame heap 0, buffer 2",
    ],
    [
        "frame heap 1, buffer 0",
        "frame heap 1, buffer 1",
        "frame heap 1, buffer 2",
    ],
    [
        "frame heap 2, buffer 0",
        "frame heap 2, buffer 1",
        "frame heap 2, buffer 2",
    ],
    [
        "frame heap 3, buffer 0",
        "frame heap 3, buffer 1",
        "frame heap 3, buffer 2",
    ],
    [
        "frame heap 4, buffer 0",
        "frame heap 4, buffer 1",
        "frame heap 4, buffer 2",
    ],
    [
        "frame heap 5, buffer 0",
        "frame heap 5, buffer 1",
        "frame heap 5, buffer 2",
    ],
];

/// # Safety
/// `t` is the table of the image at `image`, whose frame heaps and pool are
/// laid out.
unsafe fn flip_ranges(heap_events: &HeapEvents, picture: usize) {
    let this_frame_heaps = &heap_events.frame_heaps;
    for (index, &heap) in this_frame_heaps.written_back.iter().enumerate() {
        // SAFETY: by the contract, eight bytes per heap each; the state's
        // low dword is the bottom cursor.
        let (base, current_state) = unsafe {
            (
                global::<usize>(picture + this_frame_heaps.base + size_of::<u64>() * heap),
                global::<u64>(picture + this_frame_heaps.state + size_of::<u64>() * heap),
            )
        };
        let begin = MARKS.job_end(index, base).unwrap_or(base);
        let finish = base + (current_state as u32) as usize;
        if base != 0 && finish > begin {
            heapfeed::written(begin, finish - begin, Event::Flip);
        }
    }
    let mut cards =
        Vec::with_capacity(this_frame_heaps.cards.len() * this_frame_heaps.buffer_slots);
    for &heap in &this_frame_heaps.cards {
        // SAFETY: by the contract, a u32 per heap each and the heap's
        // buffer slots.
        unsafe {
            let total = (global::<u32>(picture + this_frame_heaps.counts + size_of::<u32>() * heap)
                as usize)
                .min(this_frame_heaps.buffer_slots);
            let size =
                global::<u32>(picture + this_frame_heaps.sizes + size_of::<u32>() * heap) as usize;
            for slot in 0..total {
                let buffer: usize = global(
                    picture
                        + this_frame_heaps.buffers
                        + this_frame_heaps.buffer_stride * heap
                        + size_of::<u64>() * slot,
                );
                if buffer != 0 && size != 0 {
                    cards.push((buffer, buffer + size));
                }
            }
        }
    }
    heapfeed::cards_own(&cards);
    // The heap's parts by name, for the check's report: every buffer of
    // frame heaps 1 to 5 and the gpupool region.
    let mut pieces =
        Vec::with_capacity(FRAME_HEAP_BUFFERS.len() * this_frame_heaps.buffer_slots + 1);
    for (heap, names) in FRAME_HEAP_BUFFERS.iter().enumerate().skip(1) {
        // SAFETY: by the contract, as above.
        unsafe {
            let total = (global::<u32>(picture + this_frame_heaps.counts + size_of::<u32>() * heap)
                as usize)
                .min(this_frame_heaps.buffer_slots);
            let size =
                global::<u32>(picture + this_frame_heaps.sizes + size_of::<u32>() * heap) as usize;
            for (slot, &name) in names.iter().enumerate().take(total) {
                let buffer: usize = global(
                    picture
                        + this_frame_heaps.buffers
                        + this_frame_heaps.buffer_stride * heap
                        + size_of::<u64>() * slot,
                );
                if buffer != 0 && size != 0 {
                    pieces.push(heapfeed::Region {
                        name,
                        from: buffer,
                        to: buffer + size,
                    });
                }
            }
        }
    }
    // SAFETY: by the contract: the gpupool region's address and size.
    let (pool, raw_bytes) = unsafe {
        (
            global::<usize>(picture + this_frame_heaps.gpupool),
            global::<u64>(picture + this_frame_heaps.gpupool_size) as usize,
        )
    };
    if pool != 0 && raw_bytes != 0 {
        pieces.push(heapfeed::Region {
            name: "the gpupool region",
            from: pool,
            to: pool + raw_bytes,
        });
    }
    heapfeed::regions(&pieces);
    let tp = &heap_events.transient;
    // SAFETY: by the contract.
    let (pool, raw_bytes) = unsafe {
        (
            global::<usize>(picture + tp.pool_base),
            global::<u64>(picture + tp.pool_size) as usize,
        )
    };
    heapfeed::transient_pool((pool, pool + raw_bytes));
    heapfeed::flipped();
}

/// The line of what the detours saw ([`SEEN`]).
fn print_seen() {
    let n = |number: usize| SEEN[number].load(Ordering::Relaxed);
    tracing::debug!(
        "heap events: since the start: page walks stopped at the pool's length {}, pages or cursors outside the \
         pool {}, marks of a page's earlier lifetime {}; bytes below the trimmed cursor at the nested enqueue: \
         kicks {}, ends of phase {}; transient bytes allocated inside an async kick {}; material binds ended while a \
         material setter ran {}, waiting for a setter of the bound material {}",
        n(WALK_STOPPED),
        n(OUTSIDE),
        n(STALE_MARK),
        n(KICK_BELOW_TRIM),
        n(END_PHASE_BELOW_TRIM),
        n(ASYNC_KICK_ALLOCATED),
        n(BIND_WHILE_SETTING),
        n(BIND_WAITED),
    );
}

/// Each page on the freed chains of a batch's entries, the pages the title
/// releases with the batch: `each(pool, memory, page size)`.
///
/// # Safety
/// `batch` is a submit batch the title passed to an enqueue or a discard,
/// alive for the call, laid out as the table says; `t` is the table of the
/// image at `image`.
unsafe fn walk_freed(
    heap_events: &HeapEvents,
    picture: usize,
    batch: usize,
    each: impl FnMut(Option<&Pool>, usize, usize),
) {
    let tp = &heap_events.transient;
    // SAFETY: by the contract.
    unsafe {
        walk_pages(
            heap_events,
            picture,
            batch,
            tp.entry_freed_at,
            tp.page_next_at,
            each,
        )
    };
}

/// Each page on one chain of a batch's entries: the chain whose head is at
/// `head_at` of an entry and whose link is at `next_at` of a page record.
///
/// # Safety
/// As [`walk_freed`]; the two offsets are those of one of an entry's page
/// chains.
unsafe fn walk_pages(
    heap_events: &HeapEvents,
    picture: usize,
    batch: usize,
    head_at: usize,
    next_at: usize,
    mut each: impl FnMut(Option<&Pool>, usize, usize),
) {
    let tp = &heap_events.transient;
    let pool = MARKS.pool(heap_events, picture);
    // SAFETY: by the contract, the title's global.
    let page = pool.map_or_else(
        || unsafe { global::<u32>(picture + tp.page_size) } as usize,
        |this_pool| this_pool.page,
    );
    if batch == 0 || page == 0 {
        return;
    }
    // A page is on one chain at a time.
    let most = pool.map_or(WALK_GUARD, |this_pool| this_pool.marks.len());
    let (mut entries, mut pages) = (0, 0);
    // SAFETY: by the contract: the batch's entries and their freed page
    // chains, each ending at 0, every link read only when not 0.
    unsafe {
        let mut entry: usize = load(batch + tp.batch_entries_at);
        while entry != 0 {
            entries += 1;
            if entries > WALK_GUARD {
                seen(WALK_STOPPED, 1);
                return;
            }
            let mut record: usize = load(entry + head_at);
            while record != 0 {
                pages += 1;
                if pages > most {
                    seen(WALK_STOPPED, 1);
                    return;
                }
                each(pool, load(record + tp.page_memory_at), page);
                record = load(record + next_at);
            }
            entry = load(entry + tp.entry_next_at);
        }
    }
}

/// The pages on the freed chains of a batch's entries are final: each goes
/// up whole, or below its mark if it was kicked (the bytes above went up
/// at the kicks), and its mark is forgotten.
///
/// # Safety
/// As [`walk_freed`].
unsafe fn release_freed(heap_events: &HeapEvents, picture: usize, batch: usize) {
    // SAFETY: by the contract.
    unsafe { walk_freed(heap_events, picture, batch, release_page) };
}

/// What a keep-enqueue's context holds at its nested enqueue: its kept
/// page's memory (0: none), and the page it kept at its keep-enqueue
/// before with the cursor it had there, if it has left that page since.
#[derive(Clone, Copy, Default)]
struct Held {
    kept: usize,
    left: Option<(usize, usize)>,
}

/// Per context (its page state's address): the page it kept at its last
/// keep-enqueue of the graphics queue and its cursor there, which is that
/// page's mark until the page is released.
static LAST_KEPT: Mutex<BTreeMap<usize, (usize, usize)>> = Mutex::new(BTreeMap::new());

/// The pages a batch of the graphics queue names, at its enqueue. Its freed
/// pages are final ([`release_freed`]). So are the pages its context
/// retired and still holds: a context changes page when the current one is
/// full and drops only its own reference to the old one
/// (`transient_alloc_new_page`), while every constants block bound from it
/// keeps one until its slot is bound again or the context closes
/// (`gctx_release_slot_page_refs`, which no kick calls). Such a page is on
/// no freed chain and is not the kept page, and the lists a kick enqueues
/// read it: with the map on screen the post-processing chain's constants
/// lie at the top of a task's first page, the map's draws fill the pages
/// after it, and the kick that follows posts the chain's lists, whose
/// constants the card then read as the page's earlier lifetime had left
/// them (one run: in 174 of 299 map frames, the title's bytes right at
/// the bind and at the submission). The title names those pages at the
/// enqueue: every page first taken since the context's enqueue before is
/// on a chain of the batch's entries (`transient_page_take`), and the one
/// other page written since then is the page kept there, which the layer
/// knows by its mark. Each that is neither freed nor kept goes up, whole,
/// or below its mark: nothing but the CPU writes a page of the pool, and
/// below a retired page's last cursor lie bytes no list of this lifetime
/// reads. Its release later sends it again.
///
/// # Safety
/// As [`walk_freed`].
unsafe fn enqueue_pages(heap_events: &HeapEvents, picture: usize, batch: usize, retained: Held) {
    let tp = &heap_events.transient;
    let mut freed = Vec::new();
    let mut sends = Sends::new(
        heapfeed::fast_copy_on(),
        heapfeed::written,
        heapfeed::written_all,
    );
    // SAFETY: by the contract.
    unsafe {
        walk_freed(heap_events, picture, batch, |pool, memory, page| {
            freed.push(memory);
            if let Some((origin, length)) = released(pool, memory, page) {
                sends.send(origin, length, Event::TransientRelease);
            }
        });
        walk_pages(
            heap_events,
            picture,
            batch,
            tp.entry_taken_at,
            tp.page_next_taken_at,
            |_, memory, page| {
                if memory != 0 && memory != retained.kept && !freed.contains(&memory) {
                    sends.send(memory, page, Event::TransientRetired);
                }
            },
        );
    }
    // The page kept at the keep-enqueue before, left since and not released
    // with this batch (its mark is still that cursor).
    if let Some((memory, cursor)) = retained.left
        && cursor > memory
        && let Some(mark) = MARKS
            .pool(heap_events, picture)
            .and_then(|value| value.mark(memory))
        && mark.load(Ordering::Acquire) == cursor
    {
        sends.send(memory, cursor - memory, Event::TransientRetired);
    }
    sends.finish();
}

struct Sends {
    batched: Option<Vec<(usize, usize, Event)>>,
    write: fn(usize, usize, Event),
    write_all: fn(&[(usize, usize, Event)]),
}

impl Sends {
    fn new(
        batch: bool,
        write: fn(usize, usize, Event),
        write_all: fn(&[(usize, usize, Event)]),
    ) -> Self {
        Sends {
            batched: batch.then(Vec::new),
            write,
            write_all,
        }
    }

    fn send(&mut self, address: usize, length: usize, event: Event) {
        match &mut self.batched {
            Some(everything) => everything.push((address, length, event)),
            None => (self.write)(address, length, event),
        }
    }

    fn finish(self) {
        if let Some(everything) = self.batched
            && !everything.is_empty()
        {
            (self.write_all)(&everything);
        }
    }
}

/// One released page at `memory`, `page` bytes.
fn release_page(pool: Option<&Pool>, memory: usize, page: usize) {
    if let Some((origin, length)) = released(pool, memory, page) {
        heapfeed::written(origin, length, Event::TransientRelease);
    }
}

fn released(pool: Option<&Pool>, memory: usize, page: usize) -> Option<(usize, usize)> {
    if memory == 0 {
        seen(OUTSIDE, 1);
        return None;
    }
    let finish = memory + page;
    let mark = match pool.and_then(|this_pool| this_pool.mark(memory)) {
        Some(mark) => mark.swap(0, Ordering::AcqRel),
        None => {
            seen(OUTSIDE, 1);
            0
        }
    };
    let top = match mark {
        0 => finish,
        this_mark if (memory..=finish).contains(&this_mark) => this_mark,
        _ => {
            seen(STALE_MARK, 1);
            finish
        }
    };
    (top > memory).then(|| (memory, top - memory))
}

/// A context's page state as it stands.
#[derive(Clone, Copy)]
struct PageState {
    /// The page record (0: no page), the page's memory and the cursor.
    record: usize,
    memory: usize,
    cursor: usize,
    /// The bytes left below the cursor.
    left: usize,
}

/// # Safety
/// `cmdbuf` is a context's page state, laid out as `t` says.
unsafe fn page_state(heap_events: &HeapEvents, cmdbuf: usize) -> PageState {
    let tp = &heap_events.transient;
    // SAFETY: by the contract; the record's memory read only when there is
    // a record.
    unsafe {
        let record: usize = load(cmdbuf + tp.page_at);
        PageState {
            record,
            memory: if record == 0 {
                0
            } else {
                load(record + tp.page_memory_at)
            },
            cursor: load(cmdbuf + tp.cursor_at),
            left: load::<u32>(cmdbuf + tp.left_at) as usize,
        }
    }
}

/// Where a cursor stands after the trim before a keep-enqueue.
fn trimmed(heap_events: &HeapEvents, current_state: PageState) -> usize {
    current_state.cursor
        - (current_state.cursor % heap_events.transient.trim).min(current_state.left)
}

/// The kept page of `cmdbuf` as it stands: from its cursor up to its mark,
/// or to its end without one, is final, and the mark moves to the cursor.
/// The state read, if the context has a page in the pool.
///
/// # Safety
/// As [`page_state`]; `t` is the table of the image at `image`.
unsafe fn kept(heap_events: &HeapEvents, picture: usize, cmdbuf: usize) -> Option<PageState> {
    // SAFETY: by the contract.
    let current_state = unsafe { page_state(heap_events, cmdbuf) };
    if current_state.record == 0 {
        return None;
    }
    let pool = MARKS.pool(heap_events, picture)?;
    let finish = current_state.memory + pool.page;
    if current_state.memory == 0 || !(current_state.memory..=finish).contains(&current_state.cursor)
    {
        seen(OUTSIDE, 1);
        return None;
    }
    // A page outside the pool has no mark: its kicks and its release each
    // tell it whole.
    let previous = match pool.mark(current_state.memory) {
        Some(mark) => mark.swap(current_state.cursor, Ordering::AcqRel),
        None => {
            seen(OUTSIDE, 1);
            0
        }
    };
    let top = match previous {
        0 => finish,
        this_previous if (current_state.cursor..=finish).contains(&this_previous) => this_previous,
        _ => {
            seen(STALE_MARK, 1);
            finish
        }
    };
    if top > current_state.cursor {
        heapfeed::written(
            current_state.cursor,
            top - current_state.cursor,
            Event::TransientKick,
        );
    }
    Some(current_state)
}

/// A keep-enqueue of the graphics queue running on this thread: its
/// context's page state, that state at the outer function's entry, and the
/// count of [`SEEN`] for the cursor's fall beyond the trim.
#[derive(Clone, Copy)]
struct Keeping {
    cmdbuf: usize,
    entry: PageState,
    below_trim: usize,
}

thread_local! {
    /// The keep-enqueue this thread is in, until the nested enqueue takes
    /// it or the outer function returns.
    static KEEPING: Cell<Option<Keeping>> = const { Cell::new(None) };
}

/// The note of a keep-enqueue, cleared when the outer function returns.
struct KeepNote(Option<Keeping>);

impl KeepNote {
    fn new(keeping: Keeping) -> Self {
        KeepNote(KEEPING.replace(Some(keeping)))
    }
}

impl Drop for KeepNote {
    fn drop(&mut self) {
        KEEPING.set(self.0);
    }
}

/// The note for a keep-enqueue of `cmdbuf` at the outer function's entry.
///
/// # Safety
/// As [`page_state`].
unsafe fn keep_note(heap_events: &HeapEvents, cmdbuf: usize, below_trim: usize) -> KeepNote {
    // SAFETY: by the contract.
    KeepNote::new(Keeping {
        cmdbuf,
        entry: unsafe { page_state(heap_events, cmdbuf) },
        below_trim,
    })
}

/// At the nested enqueue of a keep-enqueue on this thread (after the list
/// close and the trim, before anything is posted): the kept page from the
/// cursor as it stands now, and how far the cursor fell beyond the trim
/// since the outer entry, on the same page. What the context holds, for
/// [`enqueue_pages`].
///
/// # Safety
/// As [`kept`]; the note's page state is the title's, alive while the
/// outer function runs.
unsafe fn kept_at_enqueue(heap_events: &HeapEvents, picture: usize, keeping: Keeping) -> Held {
    // SAFETY: by the contract.
    let current_time = unsafe { kept(heap_events, picture, keeping.cmdbuf) };
    let mut latest = LAST_KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(current_time) = current_time else {
        latest.remove(&keeping.cmdbuf);
        return Held::default();
    };
    let earlier = latest.insert(keeping.cmdbuf, (current_time.memory, current_time.cursor));
    drop(latest);
    if current_time.record == keeping.entry.record {
        let expected = trimmed(heap_events, keeping.entry);
        if current_time.cursor < expected {
            seen(keeping.below_trim, (expected - current_time.cursor) as u64);
        }
    }
    Held {
        kept: current_time.memory,
        left: earlier.filter(|this_earlier| this_earlier.0 != current_time.memory),
    }
}

/// In place of `frame_gpuqueue_enqueue_lists(batch, ...)`: a keep-enqueue
/// this thread is in reports its context's kept page; the batch's freed
/// pages are final, and the pages its context retired and still holds
/// ([`enqueue_pages`]); then the function.
extern "system" fn enqueueing_lists(batch: usize, number: usize, this_number: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize, usize) -> u64 =
        unsafe { original(ENQUEUE_LISTS) };
    if !heapfeed::on() {
        return initial(batch, number, this_number);
    }
    if let Some((t, picture)) = TABLE.get() {
        // SAFETY: the context of the keep-enqueue this call is nested in,
        // on this thread.
        let retained = KEEPING.take().map_or_else(Held::default, |keeping| unsafe {
            kept_at_enqueue(t, *picture, keeping)
        });
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { enqueue_pages(t, *picture, batch, retained) };
    }
    initial(batch, number, this_number)
}

/// In place of `frame_gpuqueue_enqueue_batch(queue, batch, ...)`: the
/// batch's freed pages are final; then the function.
extern "system" fn enqueueing_batch(queue: usize, batch: usize, number: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize, usize) -> u64 =
        unsafe { original(ENQUEUE_BATCH) };
    if !heapfeed::on() {
        return initial(queue, batch, number);
    }
    if let Some((t, picture)) = TABLE.get() {
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { release_freed(t, *picture, batch) };
    }
    initial(queue, batch, number)
}

/// In place of `frame_gpuqueue_discard_batch_items_q(queue, batch)`: the
/// pages on the batch's freed chains go back to the free list unexecuted;
/// nothing goes up (no list reads them), and their marks are forgotten so
/// that none outlives the release. Then the function.
extern "system" fn discarding(queue: usize, batch: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize) -> u64 = unsafe { original(DISCARD_BATCH) };
    if !heapfeed::on() {
        return initial(queue, batch);
    }
    if let Some((t, picture)) = TABLE.get() {
        // SAFETY: the batch the title passed, alive for this call.
        unsafe {
            walk_freed(t, *picture, batch, |pool, memory, _| {
                if let Some(mark) = pool.and_then(|this_pool| this_pool.mark(memory)) {
                    mark.store(0, Ordering::Release);
                }
            })
        };
    }
    initial(queue, batch)
}

/// In place of `gctx_kick_q(cmdbuf, &token, ctx)`: the kick is noted on
/// this thread for the nested `frame_gpuqueue_enqueue_lists`, which
/// reports the kept page after the close and the trim; then the function.
extern "system" fn kicking(cmdbuf: usize, token: usize, context: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK) };
    if !heapfeed::on() {
        return initial(cmdbuf, token, context);
    }
    // SAFETY: the context's page state the title passed, alive for this
    // call.
    let _note = TABLE
        .get()
        .map(|(t, _)| unsafe { keep_note(t, cmdbuf, KICK_BELOW_TRIM) });
    initial(cmdbuf, token, context)
}

/// In place of `gctx_end_phase_submit(ctx)`: when the context's flag says
/// it enqueues, as [`kicking`] for its page state; then the function.
extern "system" fn phase_submitting(context: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize) -> u64 = unsafe { original(END_PHASE_SUBMIT) };
    if !heapfeed::on() {
        return initial(context);
    }
    let _note = TABLE.get().and_then(|(t, _)| {
        let tp = &t.transient;
        // SAFETY: the context the title passed, alive for this call: its
        // flag byte and its page state.
        unsafe {
            (load::<u8>(context + tp.submit_flag_at) == tp.submit_flag)
                .then(|| keep_note(t, context + tp.context_cmdbuf_at, END_PHASE_BELOW_TRIM))
        }
    });
    initial(context)
}

/// In place of `cctx_kick_async_q(cmdbuf, &token, cctx)`: the kept page
/// from its cursor at entry is final (the batch may be enqueued on another
/// thread before the function returns); then the function, and if the
/// cursor fell beyond the trim meanwhile on the same page, those bytes too,
/// counted, with the mark lowered to the cursor.
extern "system" fn kicking_async(cmdbuf: usize, token: usize, cctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK_ASYNC) };
    if !heapfeed::on() {
        return initial(cmdbuf, token, cctx);
    }
    let Some((t, picture)) = TABLE.get() else {
        return initial(cmdbuf, token, cctx);
    };
    // SAFETY: the context's page state the title passed, alive for this
    // call and after it (its context's).
    let entry = unsafe { kept(t, *picture, cmdbuf) };
    let result = initial(cmdbuf, token, cctx);
    if let Some(entry) = entry {
        // SAFETY: as above.
        let current_time = unsafe { page_state(t, cmdbuf) };
        let expected = trimmed(t, entry);
        if current_time.record == entry.record && current_time.cursor < expected {
            heapfeed::written(
                current_time.cursor,
                entry.cursor - current_time.cursor,
                Event::TransientKick,
            );
            if let Some(mark) = MARKS
                .pool(t, *picture)
                .and_then(|value| value.mark(entry.memory))
            {
                mark.store(current_time.cursor, Ordering::Release);
            }
            seen(
                ASYNC_KICK_ALLOCATED,
                (expected - current_time.cursor) as u64,
            );
        }
    }
    result
}

/// A material's instances as its structures hold them now.
struct Instances {
    /// S, the handles H (0: none), the blocks n and the table's slots t.
    shader: usize,
    handles: usize,
    blocks: usize,
    slots: usize,
}

/// # Safety
/// `material` is 0 or a material the title passed, alive for the call, laid
/// out as `t` says.
unsafe fn instances(heap_events: &HeapEvents, material: usize) -> Option<Instances> {
    let this_materials = &heap_events.materials;
    if material == 0 {
        return None;
    }
    // SAFETY: by the contract: P at +0, S at P+0, each read only when not 0.
    unsafe {
        let load_result: usize = load(material);
        if load_result == 0 {
            return None;
        }
        let shader: usize = load(load_result);
        if shader == 0 {
            return None;
        }
        Some(Instances {
            shader,
            handles: load(material + this_materials.handles_at),
            blocks: usize::from(load::<u8>(shader + this_materials.block_count_at)),
            slots: usize::from(load::<u8>(load_result + this_materials.table_slots_at)),
        })
    }
}

/// Handle `i` of the instances (its pointer at +0).
fn handle(heap_events: &HeapEvents, instances: &Instances, number: usize) -> usize {
    instances.handles + heap_events.materials.handle * number
}

/// # Safety
/// `of` was read by [`instances`] with handles; handle `i` exists.
unsafe fn stamp(heap_events: &HeapEvents, instances: &Instances, number: usize) -> u64 {
    // SAFETY: by the contract.
    unsafe { load(handle(heap_events, instances, number) + heap_events.materials.stamp_at) }
}

/// Block `k`'s instance is final.
///
/// # Safety
/// `of` was read by [`instances`] with handles.
unsafe fn block_written(heap_events: &HeapEvents, instances: &Instances, number: usize) {
    if number >= instances.blocks {
        return;
    }
    // SAFETY: by the contract: handle k of n, and the shader's sizes (u16
    // each), read only when not 0.
    unsafe {
        let sizes: usize = load(instances.shader + heap_events.materials.block_sizes_at);
        if sizes == 0 {
            return;
        }
        let size = usize::from(load::<u16>(sizes + size_of::<u16>() * number));
        let pointer: usize = load(handle(heap_events, instances, number));
        if pointer != 0 && size != 0 {
            heapfeed::written(pointer, size, Event::Material);
        }
    }
}

/// The texture-index table's instance is final.
///
/// # Safety
/// `of` was read by [`instances`] with handles.
unsafe fn table_written(heap_events: &HeapEvents, instances: &Instances) {
    if instances.slots == 0 {
        return;
    }
    // SAFETY: by the contract: with slots, the handles are n + 1 and the
    // table's is H[n].
    let pointer: usize = unsafe { load(handle(heap_events, instances, instances.blocks)) };
    if pointer != 0 {
        heapfeed::written(
            pointer,
            heap_events.materials.table_slot * instances.slots,
            Event::Material,
        );
    }
}

/// The setters of a material's instances in flight, which can be inside
/// their function while another thread binds that material
/// (`gbuf_material_set_cb_param_q`, `gbuf_material_set_texture_index_q`,
/// `gbuf_material_rebuild_texture_indices_q`), by the material each was
/// passed, one entry per setter. A setter that replaces a stamped instance
/// stores the new handle before it fills the new instance
/// (set_texture_index: handle @0x144F66A7D, copy of the old table
/// @0x144F66A8E, the slot @0x144F66A2D; rebuild: handle @0x14249A909, the
/// table @0x14249A929; set_cb_param: handle @0x144F969E6, the block
/// @0x144F96A0A), and one that finds the instance unstamped writes it in
/// place; neither holds anything against a bind. A bind in between binds
/// and stamps the handle as it then stands, and the bytes the bind's detour
/// took are of an instance still being written. The card reads them when
/// the list that bound them executes, which can come before the setter's
/// own announcement at its return; on the console the card reads memory at
/// that moment, long after the setter is done. So a bind whose material has
/// a setter in flight ends only when that setter's announcement is queued
/// ([`setters_done`]): what was queued for the bind is then complete, the
/// setter's copy taken after the bind's and applied after it. The setters
/// take only the pool's free-list lock (`xmem_matcb_pool_free_deferred`,
/// held by it and the deferred-free tick for a few stores, never across a
/// wait) and the current thread's allocator, and their detours the feed's
/// lock (never held across a wait); none of them waits for a recording
/// thread, and none calls a bind, so a waiting bind cannot hold up what it
/// waits for. The other two writers of the pool are not among them: every
/// caller found of the instances' creation
/// (`gbuf_material_cb_instances_create_q`) and of the copy of a parameter
/// (`gbuf_material_copy_param_q`, which takes texture slot references
/// before it runs the texture-index setter, itself counted) passes a
/// material placed, cloned or made in the same call.
#[repr(align(64))]
struct Setters {
    materials: Mutex<Vec<usize>>,
    done: Condvar,
    mask: AtomicU64,
    waiters: AtomicUsize,
}

impl Setters {
    const fn new() -> Self {
        Self {
            materials: Mutex::new(Vec::new()),
            done: Condvar::new(),
            mask: AtomicU64::new(0),
            waiters: AtomicUsize::new(0),
        }
    }
}

const SETTER_SHARDS: usize = 32;

static SETTERS: [Setters; SETTER_SHARDS] = [const { Setters::new() }; SETTER_SHARDS];

fn setters(material: usize) -> &'static Setters {
    &SETTERS[(material >> 4) & (SETTER_SHARDS - 1)]
}

#[inline]
fn material_bit(material: usize) -> u64 {
    1u64 << ((material >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58)
}

/// A setter of the material's instances in flight on this thread, from
/// before its function to after its announcement.
struct Setting(usize);

impl Setting {
    /// Entered before the title's function: setting the material's bit is a
    /// locked instruction, so it is visible before any store or load of
    /// the function (the handle's store, the stamp's test).
    fn new(material: usize) -> Self {
        let shard = setters(material);
        let mut materials = shard
            .materials
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        materials.push(material);
        shard
            .mask
            .fetch_or(material_bit(material), Ordering::SeqCst);
        Setting(material)
    }
}

impl Drop for Setting {
    /// Left after the setter's announcement is queued.
    fn drop(&mut self) {
        let shard = setters(self.0);
        let wake = {
            let mut materials = shard
                .materials
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(i) = materials.iter().position(|&material| material == self.0) {
                materials.swap_remove(i);
            }
            let mut bit_mask = 0u64;
            for &material in materials.iter() {
                bit_mask |= material_bit(material);
            }
            shard.mask.store(bit_mask, Ordering::SeqCst);
            shard.waiters.load(Ordering::Relaxed) != 0
        };
        if wake {
            shard.done.notify_all();
        }
    }
}

/// At the end of a bind of `material`, with a matching setter bit in flight:
/// waits until no setter of `material` is (its announcement is queued).
fn setters_done(material: usize) {
    seen(BIND_WHILE_SETTING, 1);
    let shard = setters(material);
    let mut materials = shard
        .materials
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !materials.contains(&material) {
        return;
    }
    seen(BIND_WAITED, 1);
    shard.waiters.fetch_add(1, Ordering::Relaxed);
    while materials.contains(&material) {
        materials = shard
            .done
            .wait(materials)
            .unwrap_or_else(PoisonError::into_inner);
    }
    shard.waiters.fetch_sub(1, Ordering::Relaxed);
}

/// The instances of the material at `material`, as its writer left them.
fn material_written(material: usize, blocks: bool, table: bool) {
    let Some((t, _)) = TABLE.get() else {
        return;
    };
    // SAFETY: the material the title passed to the writer, alive at its
    // return; the handles read only when not 0.
    unsafe {
        let Some(of) = instances(t, material).filter(|of| of.handles != 0) else {
            return;
        };
        if blocks {
            for index in 0..of.blocks {
                block_written(t, &of, index);
            }
        }
        if table {
            table_written(t, &of);
        }
    }
}

/// In place of `gbuf_material_cb_instances_create_q(material)`: the
/// function, then every block and the table.
extern "system" fn material_created(material: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize) -> u64 = unsafe { original(MATERIAL_CREATE) };
    if !heapfeed::on() {
        return initial(material);
    }
    let result = initial(material);
    material_written(material, true, true);
    result
}

/// In place of `gbuf_material_set_cb_param_q(material, param, source,
/// size)`: the function, then the parameter's block (its handle read after
/// the function, which may have replaced it); parameter 0 writes nothing.
/// A setter in flight ([`Setting`]) from before the function to after the
/// block.
extern "system" fn material_param_set(
    material: usize,
    parameter: usize,
    source: usize,
    size: usize,
) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { original(MATERIAL_SET_PARAM) };
    if !heapfeed::on() {
        return initial(material, parameter, source, size);
    }
    let _setting = Setting::new(material);
    let result = initial(material, parameter, source, size);
    // A byte, in the low byte of its register.
    let parameter = parameter & 0xff;
    if parameter != 0
        && let Some((t, _)) = TABLE.get()
    {
        let this_materials = &t.materials;
        // SAFETY: the material the title passed, alive at the return: its
        // shader's parameter table (read only when not 0) and the block it
        // names.
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let parameters: usize = load(of.shader + this_materials.params_at);
                if parameters != 0 {
                    let load_result = load::<u16>(
                        parameters
                            + this_materials.param_stride * (parameter - 1)
                            + this_materials.param_block_at,
                    );
                    block_written(t, &of, usize::from(load_result));
                }
            }
        }
    }
    result
}

/// In place of `gbuf_material_copy_param_q(material, param, source, source
/// param)`: the function, then, for a constant parameter, its block, which
/// the function wrote whole in place whatever the instance's stamp.
extern "system" fn material_param_copied(
    material: usize,
    parameter: usize,
    source: usize,
    source_parameter: usize,
) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { original(MATERIAL_COPY_PARAM) };
    if !heapfeed::on() {
        return initial(material, parameter, source, source_parameter);
    }
    let result = initial(material, parameter, source, source_parameter);
    // A byte, in the low byte of its register.
    let parameter = parameter & 0xff;
    if parameter != 0
        && let Some((t, _)) = TABLE.get()
    {
        let this_materials = &t.materials;
        // SAFETY: the material the title passed, alive at the return: its
        // shader's parameter table (read only when not 0), the parameter's
        // kind and the block it names.
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let parameters: usize = load(of.shader + this_materials.params_at);
                if parameters != 0 {
                    let record = parameters + this_materials.param_stride * (parameter - 1);
                    if load::<u8>(record + this_materials.param_kind_at)
                        == this_materials.param_constant
                    {
                        block_written(
                            t,
                            &of,
                            usize::from(load::<u16>(record + this_materials.param_block_at)),
                        );
                    }
                }
            }
        }
    }
    result
}

/// In place of `gbuf_material_set_texture_index_q(material, slot)`: the
/// function, then the table; its value passed back. A setter in flight
/// ([`Setting`]) from before the function to after the table.
extern "system" fn material_texture_set(material: usize, slot: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize) -> u64 =
        unsafe { original(MATERIAL_SET_TEXTURE) };
    if !heapfeed::on() {
        return initial(material, slot);
    }
    let setting = Setting::new(material);
    let result = initial(material, slot);
    material_written(material, false, true);
    drop(setting);
    result
}

/// In place of `gbuf_material_rebuild_texture_indices_q(material)`: the
/// function, then the table. A setter in flight ([`Setting`]) from before
/// the function to after the table.
extern "system" fn material_textures_rebuilt(material: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize) -> u64 = unsafe { original(MATERIAL_REBUILD_TEXTURES) };
    if !heapfeed::on() {
        return initial(material);
    }
    let setting = Setting::new(material);
    let result = initial(material);
    material_written(material, false, true);
    drop(setting);
    result
}

/// In place of `gbuf_material_bind_instances_q(material, ctx, descriptor)`:
/// each handle the descriptor names whose stamp is 0 (bound for the first
/// time since it was written; a later writer of a stamped handle replaces
/// it) is final; then the function, which reads the handles again, binds
/// and stamps them all; then, while a setter of the material is in flight,
/// the wait for its announcement ([`setters_done`]). The function's stamps
/// and the load of [`SETTING`] are kept in order by a full fence: a setter
/// that the load does not see had not entered when the stamps were stored,
/// so its stamp test finds them and it writes a new instance this bind did
/// not name; one that published a handle this bind read had entered before
/// (the title's stores and loads keep their order on x86-64, and the entry
/// is a locked instruction). Once per draw: a load per named handle when
/// there is nothing to copy, the fence, and a load of the count.
extern "system" fn material_binding(material: usize, context: usize, descriptor: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize, usize) -> u64 =
        unsafe { original(MATERIAL_BIND) };
    if !heapfeed::on() || descriptor == 0 {
        return initial(material, context, descriptor);
    }
    if let Some((t, _)) = TABLE.get() {
        let this_materials = &t.materials;
        // SAFETY: the material and the descriptor the title passed, alive
        // for this call: the descriptor's bytes as the table lays them out,
        // the handles it names (which the function stamps).
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let root: u8 = load(descriptor + this_materials.bind_root_at);
                let resource_view: u8 = load(descriptor + this_materials.bind_view_at);
                if (root != this_materials.no_root_constant || resource_view != 0) && of.slots != 0
                {
                    #[cfg(feature = "diagnostics")]
                    table_looked(velo_hle::tableslots::BIND, material, &of);
                    if stamp(t, &of, of.blocks) == 0 {
                        table_written(t, &of);
                    }
                }
                let textures =
                    usize::from(load::<u8>(descriptor + this_materials.bind_textures_at));
                let blocks_at = descriptor + this_materials.bind_textures_at + 1 + textures;
                let named = usize::from(load::<u8>(blocks_at));
                for index in 0..named {
                    let k = usize::from(load::<u8>(blocks_at + 1 + index));
                    if k < of.blocks && stamp(t, &of, k) == 0 {
                        block_written(t, &of, k);
                    }
                }
            }
        }
    }
    bound_then_waited(material, context, descriptor, initial)
}

/// The bind body (the title's function, or the Rust body recomp published
/// into its slot), then the fence and the wait for a setter in flight.
#[inline(always)]
fn bound_then_waited(
    material: usize,
    context: usize,
    descriptor: usize,
    content: extern "system" fn(usize, usize, usize) -> u64,
) -> u64 {
    let result = content(material, context, descriptor);
    fence(Ordering::SeqCst);
    if setters(material).mask.load(Ordering::Relaxed) & material_bit(material) != 0 {
        setters_done(material);
    }
    result
}

/// Diagnostics: the title names the texture-index table of `material` for
/// the card at `place`; its slots as they stand are counted by what each
/// names (`velo_gpu` `tableslots`).
///
/// # Safety
/// `of` was read by [`instances`] of `material` with handles.
#[cfg(feature = "diagnostics")]
unsafe fn table_looked(place: usize, material: usize, instances: &Instances) {
    let Some((t, picture)) = TABLE.get() else {
        return;
    };
    if instances.slots == 0 {
        return;
    }
    // SAFETY: by the contract: with slots the table's handle is H[n], and
    // its instance holds that many slots; the title's global.
    unsafe {
        let pointer: usize = load(handle(t, instances, instances.blocks));
        if pointer == 0 {
            return;
        }
        let base: u64 = global(picture + t.materials.view_index_base);
        let mut slots = [0u32; 256];
        for (index, slot) in slots[..instances.slots].iter_mut().enumerate() {
            *slot = load(pointer + t.materials.table_slot * index);
        }
        velo_hle::tableslots::table(place, material, pointer, base, &slots[..instances.slots]);
    }
}

/// Diagnostics, in place of the hit records' builder `sub_144EE0570`: the
/// function, then the material's table when the record names it.
#[cfg(feature = "diagnostics")]
extern "system" fn hit_record_built(
    geometry: usize,
    record: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize, usize, usize, usize, usize) -> u64 =
        unsafe { original(HIT_RECORD) };
    let result = initial(geometry, record, a3, a4, a5, a6);
    if let Some((t, _)) = TABLE.get()
        && geometry != 0
        && record != 0
    {
        // SAFETY: the geometry and the record the title passed, alive for
        // this call; the material at the geometry's +0, as the function
        // read it.
        unsafe {
            if load::<u32>(record + t.hit_table_at) != 0 {
                let material: usize = load(geometry);
                if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                    table_looked(velo_hle::tableslots::HIT, material, &of);
                }
            }
        }
    }
    result
}

/// In place of `gpupool_record48_rebuild_q(set)`: whether it writes a
/// record is read at entry; then the function, and the record it wrote, by
/// the index it returns (passed back).
extern "system" fn record_rebuilt(set: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize) -> u64 = unsafe { original(RECORD_REBUILD) };
    if !heapfeed::on() {
        return initial(set);
    }
    let Some((t, picture)) = TABLE.get() else {
        return initial(set);
    };
    let this_record_pool = &t.record_pool;
    // SAFETY: the set the title passed, alive for this call.
    let writes = set != 0 && unsafe { load::<i64>(set + this_record_pool.rebuild_at) } < 0;
    let result = initial(set);
    if writes {
        // SAFETY: the title's global, the pool's descriptor (read only when
        // not 0): its records' base and stride.
        unsafe {
            let pool: usize = global(picture + this_record_pool.pool);
            if pool != 0 {
                let records: usize = load(pool + this_record_pool.records_at);
                let stride = load::<u32>(pool + this_record_pool.stride_at) as usize;
                let index = (result & this_record_pool.index_mask) as usize;
                if records != 0 {
                    heapfeed::written(
                        records + index * stride,
                        this_record_pool.record,
                        Event::RecordPool,
                    );
                }
            }
        }
    }
    result
}

/// In place of `drawpacket_build(item, model, a, b, e)` (the fifth on the
/// stack, passed on there): the function, then the item's 92-byte draw
/// record, which it writes on every path after its write-backs.
extern "system" fn drawpacket_built(
    item: usize,
    model: usize,
    number: u64,
    this_number: u64,
    inner_number: u64,
) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize, u64, u64, u64) -> u64 =
        unsafe { original(DRAWPACKET_BUILD) };
    if !heapfeed::on() {
        return initial(item, model, number, this_number, inner_number);
    }
    let result = initial(item, model, number, this_number, inner_number);
    if item != 0
        && let Some((t, _)) = TABLE.get()
    {
        // SAFETY: the item the title passed; its caller uses it after the
        // call, so it is alive at the return.
        let record: usize = unsafe { load(item + t.draw_record_at) };
        if record != 0 {
            heapfeed::written(record, t.draw_record, Event::WriteBack);
        }
    }
    result
}

/// The drawpacket item of `entity` for `view` with sub-item 0, as the
/// title's `pass_entity_view_item_find(entity, view, 0)` finds it; 0 if it
/// has none.
///
/// # Safety
/// `entity` is an entity the title's list for the view names, alive while
/// the view's finish job runs, laid out as `t` says.
unsafe fn view_item(heap_events: &HeapEvents, entity: usize, resource_view: u32) -> usize {
    let this_view_items = &heap_events.view_items;
    // SAFETY: by the contract: the entity's count of items and their
    // addresses, each item's key read only when the address is not 0.
    unsafe {
        let total = (load::<u32>(entity + this_view_items.item_count_at) as usize)
            .min(this_view_items.items_most);
        for index in 0..total {
            let item: usize = load(entity + this_view_items.items_at + size_of::<u64>() * index);
            if item == 0 {
                continue;
            }
            let lookup_key: u32 = load(item + this_view_items.item_key_at);
            if lookup_key >> this_view_items.view_shift == resource_view
                && (lookup_key >> this_view_items.sub_shift) & this_view_items.sub_mask == 0
            {
                return item;
            }
        }
    }
    0
}

/// The key of `object` in the frame's instance map as the finish job forms
/// it, with the pool index `pool` (the object's own, or another for the
/// test below); `None` when the pool has no descriptor (the job would fault
/// there, it does not turn).
///
/// # Safety
/// `object` is 0 or an object the view's list names, laid out as `v` says,
/// in an image at `image`.
unsafe fn instance_key(
    view_items: &ViewItems,
    picture: usize,
    object: usize,
    pool: usize,
) -> Option<u32> {
    if object == 0 {
        return Some(0x1FFFF);
    }
    // SAFETY: by the contract: the pools' table is the title's, each
    // descriptor's fields read only when it is not 0.
    unsafe {
        let descriptor: usize =
            global(picture + view_items.pools + size_of::<u64>() * (pool & 0x1F));
        if descriptor == 0 {
            return None;
        }
        let base: usize = load(descriptor);
        let stride = load::<u32>(descriptor + view_items.pool_stride_at) as usize;
        let generations: usize = load(descriptor + view_items.pool_generations_at);
        if stride == 0 || generations == 0 || object < base {
            return None;
        }
        let index = ((object - base) / stride) as u32 & 0x1FFFF;
        let generation: u32 = load(generations + size_of::<u32>() * index as usize);
        Some(index | (pool as u32 & 0x1F) << 17 | (generation << 5) & 0xFFC0_0000)
    }
}

/// Whether the frame's instance map holds `key`, probed as its inserter
/// probes it (a group with an empty control byte ends the search).
///
/// # Safety
/// The map's globals are the title's, as `v` says, in an image at `image`.
unsafe fn map_holds(view_items: &ViewItems, picture: usize, lookup_key: u32) -> bool {
    // SAFETY: by the contract: the map's count and groups, each group read
    // only inside the count.
    unsafe {
        let groups_n = global::<u32>(picture + view_items.map);
        let groups: usize = global(picture + view_items.map + size_of::<u64>());
        if groups_n == 0 || groups == 0 || !groups_n.is_power_of_two() {
            return false;
        }
        let mut h = lookup_key ^ lookup_key >> 16;
        h = h.wrapping_mul(0x85EB_CA6B);
        h ^= h >> 13;
        h = h.wrapping_mul(0xC2B2_AE35);
        h ^= h >> 16;
        let marker = (h & 0x7F) as u8;
        let mut group = (h >> 7) & (groups_n - 1);
        for _ in 0..groups_n {
            let location = groups + view_items.map_group * group as usize;
            let mut empty = false;
            for index in 0..16 {
                let control: u8 = load(location + index);
                if control == marker && load::<u32>(location + 16 + 8 * index) == lookup_key {
                    return true;
                }
                empty |= control == 0x80;
            }
            if empty {
                return false;
            }
            group = (group + 1) & (groups_n - 1);
        }
        false
    }
}

/// How often the finish job was spared an object its map does not hold.
static UNHELD: AtomicU64 = AtomicU64::new(0);

/// Calls the finish job `original` for `vis`, but first asks the frame's
/// instance map for every object of the view's list as the job will: the
/// job's own probe has no end, so one object the map does not hold keeps it
/// turning and the frame never begins (the stall reporter's "no frame
/// begun", then the title's watchdog). Such entries are left out of the
/// list the job reads (a list of our own, the title's put back at the
/// return), so their objects are not drawn in this view this frame, and
/// each case is told with what the map and the object say. Costs a hash
/// probe per entry; the list is untouched when every object is held.
///
/// # Safety
/// `vis` is the view the title passed to its finish job, at the job's entry.
unsafe fn without_unheld(vis: usize, initial: extern "system" fn(usize) -> u64) -> u64 {
    let Some(&(ref t, image)) = TABLE.get() else {
        return initial(vis);
    };
    let v = &t.view_items;
    if vis == 0 || v.map == 0 {
        return initial(vis);
    }
    // SAFETY: the view the title passed and its list, which only its job
    // reads while it runs; each entry, object and entity as the job reads
    // them; the list's globals written back before the return.
    unsafe {
        let view = load::<i32>(vis + v.view_at);
        if view < 0 {
            return initial(vis);
        }
        let list = image + v.lists + v.list_stride * view as usize;
        let count = global::<u32>(list + v.count_at) as usize;
        let entries: usize = global(list + v.entries_at);
        if entries == 0 || count == 0 || count > WALK_GUARD {
            return initial(vis);
        }
        let unheld = |number: usize| -> Option<(usize, u32, usize)> {
            let record = entries + v.entry * number;
            let entity: usize = load(record + v.entry_entity_at);
            if entity != 0 && load::<u8>(entity + v.skip_at) & v.skip_bit != 0 {
                return None;
            }
            let object: usize = load(record + v.entry_object_at);
            let pool = if object == 0 {
                0
            } else {
                load::<u8>(object + v.pool_at) as usize
            };
            let lookup_key = instance_key(v, image, object, pool)?;
            (!map_holds(v, image, lookup_key)).then_some((object, lookup_key, pool))
        };
        let Some(first) = (0..count).find(|&index| unheld(index).is_some()) else {
            return initial(vis);
        };
        // Eight-byte words, as aligned as the title's entries.
        let data_words = v.entry / size_of::<u64>();
        let mut retained: Vec<u64> = Vec::with_capacity(count * data_words);
        let mut left = 0;
        for i in 0..count {
            let entry = entries + v.entry * i;
            if i >= first
                && let Some((object, key, pool)) = unheld(i)
            {
                left += 1;
                let n = UNHELD.fetch_add(1, Ordering::Relaxed);
                if n < 32 || n.is_power_of_two() {
                    let entity: usize = load(entry + v.entry_entity_at);
                    // The test of the bulk inserter, which takes the pool's
                    // index from a 4-bit field: does the map hold the object
                    // under the index's low four bits?
                    let low = instance_key(v, image, object, pool & 0xF)
                        .is_some_and(|value| map_holds(v, image, value));
                    tracing::warn!(
                        "view finish: the frame's instance map does not hold the object of entry {i} of view \
                         {view}'s {count} (object {object:#x}, pool {pool}, key {key:#010x}, entity \
                         {entity:#x}, has an item: {}); held under pool {}: {low}; map {} groups, {} entries; \
                         left out so the finish job does not turn for ever (case {})",
                        view_item(t, entity, view as u32) != 0,
                        pool & 0xF,
                        global::<u32>(image + v.map),
                        global::<u32>(image + v.map + 4),
                        n + 1,
                    );
                }
                continue;
            }
            retained.extend_from_slice(slice::from_raw_parts(entry as *const u64, data_words));
        }
        let entries_at = (list + v.entries_at) as *mut usize;
        let count_at = (list + v.count_at) as *mut u32;
        entries_at.write_volatile(retained.as_ptr() as usize);
        count_at.write_volatile((count - left) as u32);
        let result = initial(vis);
        entries_at.write_volatile(entries);
        count_at.write_volatile(count as u32);
        result
    }
}

/// In place of `frameheap_view_finish_fill_items(vis)`: the function, then
/// the per-LOD instance lists of the items it filled, final now: the items
/// of the view's CPU-path entities, each list whole (as many entries as the
/// item's draw record says; the function fills a part).
extern "system" fn view_finished(vis: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize) -> u64 = unsafe { original(VIEW_FINISH) };
    // SAFETY: the view the title passed, at the entry of its finish job.
    let result = unsafe { without_unheld(vis, initial) };
    if !heapfeed::on() {
        return result;
    }
    let Some((t, picture)) = TABLE.get() else {
        return result;
    };
    if vis == 0 {
        return result;
    }
    let this_view_items = &t.view_items;
    // SAFETY: the view the title passed, alive at the return (its finish
    // job goes on with it); the view's list of CPU-path instances, which the
    // function has just walked and no other thread changes while the view's
    // job runs; each entity and item as the function read them.
    unsafe {
        let resource_view = load::<i32>(vis + this_view_items.view_at);
        if resource_view < 0 {
            return result;
        }
        let list =
            picture + this_view_items.lists + this_view_items.list_stride * resource_view as usize;
        let total = global::<u32>(list + this_view_items.count_at) as usize;
        let entries: usize = global(list + this_view_items.entries_at);
        if entries == 0 {
            return result;
        }
        // Consecutive entries of one entity are the rule: its item is told
        // once.
        let (mut latest, mut told) = (0, 0);
        for index in 0..total.min(WALK_GUARD) {
            let entity: usize =
                load(entries + this_view_items.entry * index + this_view_items.entry_entity_at);
            if entity == 0
                || entity == latest
                || load::<u8>(entity + this_view_items.skip_at) & this_view_items.skip_bit != 0
            {
                continue;
            }
            latest = entity;
            let item = view_item(t, entity, resource_view as u32);
            if item == 0 || item == told {
                continue;
            }
            told = item;
            let record: usize = load(item + t.draw_record_at);
            if record == 0 {
                continue;
            }
            let raw_bytes = load::<u32>(record + this_view_items.record_count_at) as usize
                * this_view_items.list_entry;
            for lod in 0..this_view_items.lods {
                let lod_list: usize =
                    load(item + this_view_items.lod_lists_at + size_of::<u64>() * lod);
                if lod_list != 0 && raw_bytes != 0 {
                    heapfeed::written(lod_list, raw_bytes, Event::InstanceLists);
                }
            }
        }
        if total > WALK_GUARD {
            seen(WALK_STOPPED, 1);
        }
    }
    result
}

/// Detours the title's statements that a range of its graphics heap is
/// written, in the image at `base`, if it is a build we have them for, and
/// tells the feed when all are in (`velo_gpu::heapfeed::hooked`):
/// without all of them the heap is not fed (its buffers have host copies
/// of their own). Call before the title runs.
pub fn heap_events(blake3_hex: &str, base: usize) {
    let Some(events) = hooks::hooks(blake3_hex).and_then(|value| value.heap_events) else {
        tracing::warn!("hook: none for this build (heap events); the graphics heap is not fed");
        return;
    };
    let _ = TABLE.set((events, base));
    let e = &events;
    // The enqueues and the discard first, which take what the kicks note
    // and mark; the flip before the write-back, whose marks it takes. Until
    // the feed is told the hooks are in, each placed hook only calls the
    // function.
    let detours: [(&str, &Function, usize, usize); 17] = [
        (
            "frame_gpuqueue_enqueue_lists",
            &e.enqueue_lists,
            enqueueing_lists as *const () as usize,
            ENQUEUE_LISTS,
        ),
        (
            "frame_gpuqueue_enqueue_batch",
            &e.enqueue_batch,
            enqueueing_batch as *const () as usize,
            ENQUEUE_BATCH,
        ),
        (
            "frame_gpuqueue_discard_batch_items_q",
            &e.discard_batch,
            discarding as *const () as usize,
            DISCARD_BATCH,
        ),
        ("gctx_kick_q", &e.kick, kicking as *const () as usize, KICK),
        (
            "gctx_end_phase_submit",
            &e.end_phase_submit,
            phase_submitting as *const () as usize,
            END_PHASE_SUBMIT,
        ),
        (
            "cctx_kick_async_q",
            &e.kick_async,
            kicking_async as *const () as usize,
            KICK_ASYNC,
        ),
        (
            "frameheap_flip",
            &e.flip,
            flipping as *const () as usize,
            FLIP,
        ),
        (
            "xmem_cache_writeback_range",
            &e.writeback,
            written_back as *const () as usize,
            WRITEBACK,
        ),
        (
            "gbuf_material_cb_instances_create_q",
            &e.material_create,
            material_created as *const () as usize,
            MATERIAL_CREATE,
        ),
        (
            "gbuf_material_set_cb_param_q",
            &e.material_set_param,
            material_param_set as *const () as usize,
            MATERIAL_SET_PARAM,
        ),
        (
            "gbuf_material_copy_param_q",
            &e.material_copy_param,
            material_param_copied as *const () as usize,
            MATERIAL_COPY_PARAM,
        ),
        (
            "gbuf_material_set_texture_index_q",
            &e.material_set_texture,
            material_texture_set as *const () as usize,
            MATERIAL_SET_TEXTURE,
        ),
        (
            "gbuf_material_rebuild_texture_indices_q",
            &e.material_rebuild_textures,
            material_textures_rebuilt as *const () as usize,
            MATERIAL_REBUILD_TEXTURES,
        ),
        (
            "gbuf_material_bind_instances_q",
            &e.material_bind,
            material_binding as *const () as usize,
            MATERIAL_BIND,
        ),
        (
            "gpupool_record48_rebuild_q",
            &e.record_rebuild,
            record_rebuilt as *const () as usize,
            RECORD_REBUILD,
        ),
        (
            "drawpacket_build",
            &e.drawpacket_build,
            drawpacket_built as *const () as usize,
            DRAWPACKET_BUILD,
        ),
        (
            "frameheap_view_finish_fill_items",
            &e.view_finish,
            view_finished as *const () as usize,
            VIEW_FINISH,
        ),
    ];
    let table_rows = detours.map(|(name, f, _, table_row)| (name, f.rva, table_row));
    let placed = place_all(
        &table_rows,
        |i| {
            let (_, f, hook, table_row) = detours[i];
            // SAFETY: the table is for this exact image (its hash), mapped at
            // `base`, and no title code runs yet.
            unsafe {
                velo_loader::detour(
                    base + f.rva,
                    f.entry,
                    f.rip_relative,
                    hook,
                    &ORIGINALS[table_row],
                )
            }
        },
        |image_offset| unsafe { bridge::yield_to_host(base, image_offset) },
    );
    match placed {
        Ok(_) => {
            for (name, rva, _) in table_rows {
                tracing::debug!("hook: {name} at title+{rva:#x} (heap events)");
            }
        }
        Err((name, rva, e)) => {
            tracing::warn!(
                "hook: {name} at title+{rva:#x} not placed: {e}; the hooks after it are not placed and the \
                 graphics heap is not fed (heap events)"
            );
            return;
        }
    }
    bridge::host_owns(e.material_bind.rva, &ORIGINALS[MATERIAL_BIND]);
    // Diagnostics: the hit records' builder, for the slots their material
    // tables name (`velo_gpu` `tableslots`). Nothing rests on it.
    #[cfg(feature = "diagnostics")]
    {
        let f = &e.hit_record;
        // SAFETY: as above.
        match unsafe {
            velo_loader::detour(
                base + f.rva,
                f.entry,
                f.rip_relative,
                hit_record_built as *const () as usize,
                &ORIGINALS[HIT_RECORD],
            )
        } {
            Ok(()) => tracing::debug!(
                "hook: the hit records' builder at title+{:#x} (material tables' slots)",
                f.rva
            ),
            Err(e) => tracing::debug!(
                "hook: the hit records' builder at title+{:#x} not placed: {e}",
                f.rva
            ),
        }
    }
    heapfeed::hooked();
    // Bounded probe guard on `frameheap_view_finish_fill_items` (VELO_VIEW_FINISH_GUARD=0 disables).
    // SAFETY: mapped title image; no title thread runs yet.
    unsafe { view_guard::install(blake3_hex, base) };
    tracing::debug!(
        "hook: heap events: all 17 hooks in; the title's statements that a range of the graphics heap is written are heard"
    );
}

/// Places each row in order through `place`; a row whose entry recomp had
/// patched is given back (`give_back`) and placed again, so no later row is
/// dropped for it. Returns the count placed, or the first row that could not
/// be placed.
fn place_all<E>(
    table_rows: &[(&'static str, usize, usize)],
    mut place: impl FnMut(usize) -> Result<(), E>,
    mut give_back: impl FnMut(usize) -> bool,
) -> Result<usize, (&'static str, usize, E)> {
    for (index, &(name, image_offset, _)) in table_rows.iter().enumerate() {
        if let Err(first) = place(index) {
            if !give_back(image_offset) {
                return Err((name, image_offset, first));
            }
            place(index).map_err(|error| (name, image_offset, error))?;
        }
    }
    Ok(table_rows.len())
}

#[cfg(test)]
mod owner_tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::AtomicBool;

    fn rows() -> Vec<(&'static str, usize, usize)> {
        (0..17)
            .map(|index| ("row", 0x100 + index * 0x10, index))
            .collect()
    }

    #[test]
    fn a_recomp_patched_entry_is_given_back_and_no_later_hook_is_dropped() {
        let table_rows = rows();
        let patched = 0x100 + MATERIAL_BIND * 0x10;
        let recomp_jump = std::cell::Cell::new(true);
        let mut positioned = Vec::new();
        let mut gave_back = Vec::new();
        let result = place_all(
            &table_rows,
            |i| {
                if table_rows[i].1 == patched && recomp_jump.get() {
                    return Err("other code");
                }
                positioned.push(table_rows[i].1);
                Ok(())
            },
            |image_offset| {
                gave_back.push(image_offset);
                recomp_jump.set(false);
                true
            },
        );
        assert_eq!(result, Ok(17));
        assert_eq!(
            positioned,
            table_rows
                .iter()
                .map(|table_row| table_row.1)
                .collect::<Vec<_>>()
        );
        assert_eq!(gave_back, [patched]);
    }

    #[test]
    fn an_entry_nobody_can_give_back_stops_the_rows_as_before() {
        let table_rows = rows();
        let mut positioned = 0;
        let result = place_all(
            &table_rows,
            |i| {
                if i == 3 {
                    Err("other code")
                } else {
                    positioned += 1;
                    Ok(())
                }
            },
            |_| false,
        );
        assert_eq!(result, Err(("row", 0x130, "other code")));
        assert_eq!(positioned, 3);
    }

    #[test]
    fn the_material_bind_slot_is_owned_once_and_recomp_publishes_into_it() {
        static SLOT: AtomicUsize = AtomicUsize::new(0);
        let image_offset = 0x7e00_8bd0;
        SLOT.store(0x1000, Ordering::Release);
        assert!(velo_recomp::bridge::host_owns(image_offset, &SLOT));
        assert!(velo_recomp::bridge::host_owns(image_offset, &SLOT));
        assert!(velo_recomp::bridge::host_claimed(image_offset));
        assert_eq!(
            velo_recomp::bridge::host_original(image_offset),
            Some(0x1000)
        );
        assert!(!velo_recomp::bridge::recomp_owns(image_offset));
    }

    static LOG: StdMutex<Vec<&'static str>> = StdMutex::new(Vec::new());
    static BODY_RAN: AtomicBool = AtomicBool::new(false);

    extern "system" fn logged_body(_: usize, _: usize, _: usize) -> u64 {
        LOG.lock().unwrap().push("body");
        BODY_RAN.store(true, Ordering::SeqCst);
        0x5a
    }

    #[test]
    fn the_bind_body_runs_before_the_wait_for_a_setter_in_flight() {
        let material = 0x3_0000_0b70usize;
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let setter = std::thread::spawn(move || {
            let setting = Setting::new(material);
            entered_tx.send(()).unwrap();
            while !BODY_RAN.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
            LOG.lock().unwrap().push("setter announced");
            drop(setting);
        });
        entered_rx.recv().unwrap();
        let result = bound_then_waited(material, 0, 0, logged_body);
        LOG.lock().unwrap().push("bind returned");
        setter.join().unwrap();
        assert_eq!(result, 0x5a);
        assert_eq!(
            *LOG.lock().unwrap(),
            ["body", "setter announced", "bind returned"]
        );
    }
}

#[cfg(test)]
mod setter_shard_tests {
    use super::*;

    #[test]
    fn a_setter_marks_only_its_own_shard_and_its_drop_clears_it() {
        let first = 0x1000_0010usize;
        let second = first + 0x10;
        assert!(!std::ptr::eq(setters(first), setters(second)));
        assert!(std::ptr::eq(
            setters(first),
            setters(first + (SETTER_SHARDS << 4))
        ));
        assert_eq!(std::mem::align_of::<Setters>(), 64);
        let outer = Setting::new(first);
        let nested = Setting::new(first);
        assert_ne!(
            setters(first).mask.load(Ordering::SeqCst) & material_bit(first),
            0
        );
        assert_eq!(setters(second).mask.load(Ordering::SeqCst), 0);
        drop(nested);
        assert_ne!(
            setters(first).mask.load(Ordering::SeqCst) & material_bit(first),
            0
        );
        drop(outer);
        assert_eq!(setters(first).mask.load(Ordering::SeqCst), 0);
        assert!(setters(first).materials.lock().unwrap().is_empty());
    }

    #[test]
    fn a_bind_waits_for_its_materials_setter_and_not_for_another_shards() {
        let first = 0x2000_0040usize;
        let second = first + 0x10;
        let setting = Setting::new(first);
        let started = std::time::Instant::now();
        setters_done(second);
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        let waiter = std::thread::spawn(move || {
            setters_done(first);
            std::time::Instant::now()
        });
        while setters(first).waiters.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        let released = std::time::Instant::now();
        drop(setting);
        let woke = waiter.join().unwrap();
        assert!(woke >= released);
        assert_eq!(setters(first).waiters.load(Ordering::SeqCst), 0);
    }
}

#[cfg(test)]
mod enqueue_sends_tests {
    use super::*;
    use std::cell::RefCell;
    use std::mem;

    thread_local! {
        static LOG: RefCell<Vec<(&'static str, Vec<(usize, usize, Event)>)>> = const { RefCell::new(Vec::new()) };
    }

    fn one(address: usize, length: usize, event: Event) {
        LOG.with(|l| l.borrow_mut().push(("one", vec![(address, length, event)])));
    }

    fn all(spans: &[(usize, usize, Event)]) {
        LOG.with(|l| l.borrow_mut().push(("all", spans.to_vec())));
    }

    fn taken() -> Vec<(&'static str, Vec<(usize, usize, Event)>)> {
        LOG.with(|l| mem::take(&mut *l.borrow_mut()))
    }

    const SENT: [(usize, usize, Event); 4] = [
        (0x1000, 0x400, Event::TransientRelease),
        (0x3000, 0x1000, Event::TransientRetired),
        (0x1000, 0x400, Event::TransientRetired),
        (0x8000, 0x80, Event::TransientRetired),
    ];

    #[test]
    fn unbatched_sends_go_one_by_one_as_they_come() {
        taken();
        let mut sends = Sends::new(false, one, all);
        for (index, &(a, n, e)) in SENT.iter().enumerate() {
            sends.send(a, n, e);
            assert_eq!(taken(), vec![("one", vec![SENT[index]])]);
        }
        sends.finish();
        assert!(taken().is_empty());
    }

    #[test]
    fn batched_sends_go_together_at_finish_in_the_order_they_came() {
        taken();
        let mut sends = Sends::new(true, one, all);
        for &(item, this_item, inner_item) in &SENT {
            sends.send(item, this_item, inner_item);
        }
        assert!(taken().is_empty());
        sends.finish();
        assert_eq!(taken(), vec![("all", SENT.to_vec())]);
        Sends::new(true, one, all).finish();
        assert!(taken().is_empty());
    }

    fn pool(base: usize, page: usize, marks: &[usize]) -> Pool {
        Pool {
            base,
            page,
            marks: marks.iter().map(|&mark| AtomicUsize::new(mark)).collect(),
        }
    }

    #[test]
    fn a_released_page_goes_up_below_its_mark_and_the_mark_clears() {
        let (base, page) = (0x10_0000usize, 0x1000usize);
        let pool_result = pool(
            base,
            page,
            &[
                base + 0x240,
                0,
                base + page + 0x10_000,
                base + 3 * page,
                base + page,
            ],
        );
        assert_eq!(
            released(Some(&pool_result), base, page),
            Some((base, 0x240))
        );
        assert_eq!(pool_result.marks[0].load(Ordering::SeqCst), 0);
        assert_eq!(released(Some(&pool_result), base, page), Some((base, page)));
        assert_eq!(
            released(Some(&pool_result), base + page, page),
            Some((base + page, page))
        );
        assert_eq!(
            released(Some(&pool_result), base + 2 * page, page),
            Some((base + 2 * page, page))
        );
        assert_eq!(pool_result.marks[2].load(Ordering::SeqCst), 0);
        assert_eq!(released(Some(&pool_result), base + 3 * page, page), None);
        assert_eq!(
            released(Some(&pool_result), base + 4 * page, page),
            Some((base + 4 * page, page))
        );
        assert_eq!(
            released(Some(&pool_result), base + 0x10, page),
            Some((base + 0x10, page))
        );
        assert_eq!(released(None, base, page), Some((base, page)));
        assert_eq!(released(Some(&pool_result), 0, page), None);
    }
}
