//! The title's reservations of memory, with the labels the title gave them.
//!
//! On the console every reservation says who may touch the memory:
//! `XMemVirtualAlloc`'s flags name the processors that reach it (CPU, GPU or
//! both) and its protection carries, above the host's bits, the GPU's access
//! (none, read-only, read-write), write-combining and coherence. The host has
//! no such bits and `velo_hle` drops them when it makes the reservation;
//! this table keeps them, by address.
//!
//! In diagnostics builds it also counts, per reservation, what this crate
//! does with the memory: the refreshes asked of its host copies of buffers,
//! the bytes read from it into them, the bytes read from it for any purpose
//! (textures, compares and diagnostics too), and the bytes fetched back and
//! compared after submissions. That is the title's own classification of memory set against
//! our copying, logged with the copy statistics.

// Only diagnostics builds count and log.
#![cfg_attr(not(feature = "diagnostics"), allow(dead_code))]

use crate::frame;
use crate::perf_flags;
use crate::shadow;
use crate::uma_harvest;
use crate::wcheap;
use std::array;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::panic::Location;
use std::ptr;
use std::sync::OnceLock;
use std::sync::RwLock;
use std::sync::RwLockReadGuard;
use std::sync::atomic;
use std::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

/// What is counted per reservation.
#[derive(Clone, Copy)]
enum Count {
    /// Refreshes of a host copy whose range starts here.
    Refreshes,
    /// The bytes those refreshes were asked about.
    Asked,
    /// Their time in microseconds.
    RefreshUs,
    /// Reads of title memory into a buffer's host copy that start here.
    Reads,
    /// Bytes read from here into buffers' host copies.
    Read,
    /// Reads of title memory for any purpose that start here.
    AllReads,
    /// Bytes read from here for any purpose.
    AllRead,
    /// Ranges compared after a submission that start here.
    Compares,
    /// Bytes of here compared after submissions.
    Compared,
    /// Bytes of those written back into title memory.
    WrittenBack,
    /// Microseconds refreshes that start here spent asking the write watch
    /// or the guards which pages were written.
    AskUs,
    /// Bytes read into buffers' host copies, by [`Why`] ([`WHYS`] counts).
    Why,
    /// In memory the GPU owns ([`owned`]): refreshes of
    /// its host copies asked for and not made, and their bytes.
    Kept = 16,
    KeptBytes,
    /// Shader writes declared on its host copies and not compared or put
    /// back, and their bytes.
    Unbacked,
    UnbackedBytes,
    /// The title's GPU copies with a side here, done on the card between
    /// host copies instead of in title memory, and their bytes.
    OnCard,
    OnCardBytes,
    /// Bytes written into title memory here by copies done in title memory
    /// (`crate::host::copy_mapped`), counted only in memory the GPU owns
    /// (copy-backs are [`Count::WrittenBack`]).
    Into,
}

const COUNTS: usize = 23;

/// Why a buffer's host copy read title memory.
#[derive(Clone, Copy)]
pub(crate) enum Why {
    /// The page was never copied before.
    First,
    /// The write watch or the guards said the page was written since.
    Written,
    /// The memory is not watched: copied whole at every refresh.
    Unwatched,
    /// A root view read by the engine's size: copied whole, nothing asked.
    BySize,
    /// A final range, copied once per generation (`crate::finals`).
    Final,
}

const WHYS: usize = 5;
const WHY_WORDS: [&str; WHYS] = [
    "never copied before",
    "said written",
    "not watched",
    "a root view by size",
    "a final range's one copy",
];

struct Region {
    base: usize,
    len: usize,
    /// The allocation type, XMem flags and protection as the title passed
    /// them.
    kind: u32,
    flags: u64,
    protect: u32,
    counts: [AtomicU64; COUNTS],
}

static REGIONS: RwLock<Vec<Region>> = RwLock::new(Vec::new());

fn seqlock_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    perf_flags::env_bool_default_on(&ON, "VELO_REGIONS_SEQLOCK", "lock-free region lookups")
}

const SNAPSHOT_CAP: usize = 128;
const UNAVAILABLE: usize = usize::MAX;

/// Writers are serialized by the authoritative table's write guard. Every
/// payload word is atomic, including words read speculatively during a
/// write. A reader makes one attempt before using the authoritative table.
#[repr(align(64))]
struct RangeSnapshot<const N: usize> {
    sequence: AtomicU64,
    count: AtomicUsize,
    slots: [[AtomicUsize; 3]; N],
}

impl<const N: usize> RangeSnapshot<N> {
    const fn new() -> Self {
        Self {
            sequence: AtomicU64::new(0),
            count: AtomicUsize::new(0),
            slots: [const { [const { AtomicUsize::new(0) }; 3] }; N],
        }
    }

    fn publish(&self, spans: Option<impl ExactSizeIterator<Item = [usize; 3]>>) {
        let sequence = self.sequence.load(Relaxed);
        self.sequence.store(sequence.wrapping_add(1), Relaxed);
        atomic::fence(Release);
        let total = if let Some(spans) = spans.filter(|spans| spans.len() <= N) {
            let total = spans.len();
            for (slot, span) in self.slots.iter().zip(spans) {
                for (data_word, value) in slot.iter().zip(span) {
                    data_word.store(value, Relaxed);
                }
            }
            total
        } else {
            UNAVAILABLE
        };
        self.count.store(total, Relaxed);
        self.sequence.store(sequence.wrapping_add(2), Release);
    }

    fn read<T>(&self, query: impl FnOnce(&[[AtomicUsize; 3]]) -> T) -> Option<T> {
        let sequence = self.sequence.load(Acquire);
        if sequence & 1 != 0 {
            return None;
        }
        let slots = self.slots.get(..self.count.load(Relaxed))?;
        let result = query(slots);
        // If a payload read sees a later writer, these fences order that
        // writer's odd sequence store before the final sequence check.
        atomic::fence(Acquire);
        (self.sequence.load(Acquire) == sequence).then_some(result)
    }
}

static OWNED_FAST: RangeSnapshot<SNAPSHOT_CAP> = RangeSnapshot::new();
static EXEC_READ_FAST: RangeSnapshot<SNAPSHOT_CAP> = RangeSnapshot::new();
static GRAPHICS_FAST: RangeSnapshot<SNAPSHOT_CAP> = RangeSnapshot::new();

fn snapshot_range(slot: &[AtomicUsize; 3]) -> (usize, usize, usize) {
    (
        slot[0].load(Relaxed),
        slot[1].load(Relaxed),
        slot[2].load(Relaxed),
    )
}

fn floor(slots: &[[AtomicUsize; 3]], location: usize) -> Option<(usize, usize, usize)> {
    slots
        .partition_point(|s| s[0].load(Relaxed) <= location)
        .checked_sub(1)
        .map(|item| snapshot_range(&slots[item]))
}

fn owned_meeting(
    slots: &[[AtomicUsize; 3]],
    location: usize,
    finish: usize,
) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    let below = slots.partition_point(|s| s[0].load(Relaxed) < finish);
    slots[..below]
        .iter()
        .rev()
        .map(snapshot_range)
        .take_while(move |item| item.1 > location)
}

fn publish_owned(
    index: &RangeSnapshot<SNAPSHOT_CAP>,
    b_tree_map: &BTreeMap<usize, (usize, Owner)>,
) {
    index.publish(Some(
        b_tree_map
            .iter()
            .map(|(&begin, &(finish, holder))| [begin, finish, holder as usize]),
    ));
}

fn publish_regions(
    execute: &RangeSnapshot<SNAPSHOT_CAP>,
    graphics: &RangeSnapshot<SNAPSHOT_CAP>,
    regions: &[Region],
) {
    let mut executable = Vec::new();
    let mut ambiguous = false;
    for (index, region) in regions
        .iter()
        .enumerate()
        .filter(|(_, region)| region.protect & GPU_EXECUTE_READ != 0)
    {
        let finish = region.base + region.len;
        if regions.iter().enumerate().any(|(this_index, another)| {
            index != this_index
                && another.len <= region.len
                && another.base < finish
                && region.base < another.base + another.len
        }) {
            ambiguous = true;
            break;
        }
        executable.push([region.base, finish, 0]);
    }
    executable.sort_unstable();
    execute.publish((!ambiguous).then(|| executable.into_iter()));
    let runs = graphics_runs(
        regions
            .iter()
            .filter(|region| region.flags == GRAPHICS_HEAP)
            .map(|region| (region.base, region.len))
            .collect(),
    );
    graphics.publish(Some(
        runs.into_iter()
            .map(|(begin, finish)| [begin as usize, finish as usize, 0]),
    ));
}
/// The same counts for memory in no reservation.
static OUTSIDE: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// The title's alias pool is owned by the GPU: its host copies are the
/// only holders of its bytes.
///
/// The pool is the reservation `xmem_aliaspool_reserve_va` makes for the
/// render targets and pass-lifetime buffers of the alias groups; the
/// placer maps the same physical pages under resources whose pass ranges
/// do not overlap. No CPU write or read of a pool resource's bytes is in
/// the title's code, and no resource there gets initial data.
/// Mirrored like other title memory, every
/// copy-back into one resource's range marked the pages of every resource
/// sharing them as written, and the next refresh of each read them again
/// (128 MB a frame, with no write of the title's there).
///
/// A host copy of a range wholly in the pool is a buffer in the card's
/// memory with no CPU side: it is never refreshed from title memory,
/// shader writes to it are not snapshotted, compared or put back, and the
/// title's GPU copies to or from it are done on the card between host
/// copies (`crate::list`). What still reads or writes pool bytes in title
/// memory is counted per reservation ([`log`]).
///
/// How the title reserves its alias pool: `XMemVirtualAlloc(0, size,
/// MEM_RESERVE | 64 KiB pages, 0x23, 0x2404)` (`xmem_aliaspool_reserve_va`
/// 0x145EB1FA0, its only call). Of the title's 23 calls of
/// `XMemVirtualAlloc` no other passes these three: the pager's pool view
/// reserves with 0x23 and 0x2004 (GPU read-write, not write-combined), the
/// write-combined heap and the graphics heap's region 3 commit, and the
/// latter with flags 0x27. Write-combined, GPU read-write memory that only
/// physical pages ever back.
pub(crate) const POOL: (u32, u64, u32) = (0x2040_2000, 0x23, 0x2404);

/// Who made a range of [`OWNED`] the GPU's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Owner {
    /// An alias pool reservation.
    Pool,
    /// A buffer of the write-combined heap taken from its creation to its
    /// release (`crate::wcheap`).
    Taken,
}

/// The ranges the GPU owns, by start: (end, who made it the GPU's). They do
/// not overlap, so the range an address lies in is the last one starting
/// at or below it: a lookup by address, however many buffers are taken.
/// The alias pool's reservation alive: the title gives a pool back with
/// `VirtualFree`, which we do not see; its next pool's reservation, or
/// another reservation over its addresses, is what says it is gone
/// ([`reserved`]). Taken buffers come and
/// go with the title's creation and release ([`take`], [`untake`]).
static OWNED: RwLock<BTreeMap<usize, (usize, Owner)>> = RwLock::new(BTreeMap::new());
/// Whether [`OWNED`] holds any range (asked first by [`owned`] and
/// [`touches_owned`], which draws and copies call).
static ANY_OWNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether [`OWNED`] holds a taken buffer (asked first by [`touches_taken`],
/// which every read of title memory calls): never set without the heap's
/// hooks.
static ANY_TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Monotonic generation bumped on every [`take`] / [`untake`] under the
/// [`OWNED`] write guard after publishing [`OWNED_FAST`] and [`ANY_TAKEN`].
static TAKEN_EPOCH: AtomicU64 = AtomicU64::new(0);
/// Taken buffers now, and their bytes.
static TAKEN_NOW: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The frame each taken buffer was taken in, by start: said with what met
/// the buffer ([`taken_met`]). Locked after [`OWNED`], never before it.
static TAKEN_FRAME: std::sync::Mutex<BTreeMap<usize, u64>> = std::sync::Mutex::new(BTreeMap::new());

/// The taken buffers sharing a byte with `[at, at + len)`, for a log line:
/// of each its start, its length and the frame it was taken in.
fn taken_met(location: usize, length: usize) -> String {
    let finish = location.saturating_add(length.max(1));
    let owned = owned_map();
    let frames = TAKEN_FRAME
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut met: Vec<String> = meeting(&owned, location, finish)
        .filter(|item| item.2 == Owner::Taken)
        .map(|item| match frames.get(&item.0) {
            Some(frame) => format!(
                "{:#x}+{:#x} taken in frame {frame}",
                item.0,
                item.1 - item.0
            ),
            None => format!("{:#x}+{:#x}", item.0, item.1 - item.0),
        })
        .collect();
    met.reverse();
    met.join(", ")
}

/// How many of a kind of read of bytes the GPU does not keep in title
/// memory are said one by one ([`stale_read`], [`window_over_taken`]);
/// after them, each one that doubles the count.
const SAID_EACH: u64 = 16;

fn owned_map() -> RwLockReadGuard<'static, BTreeMap<usize, (usize, Owner)>> {
    OWNED.read().unwrap_or_else(|error| error.into_inner())
}

/// The ranges of `map` sharing a byte with `[at, end)`, highest first.
fn meeting(
    b_tree_map: &BTreeMap<usize, (usize, Owner)>,
    location: usize,
    finish: usize,
) -> impl Iterator<Item = (usize, usize, Owner)> + '_ {
    b_tree_map
        .range(..finish)
        .rev()
        .take_while(move |(_, v)| v.0 > location)
        .map(|(&s, &(e, o))| (s, e, o))
}

/// How the title reserves its write-combined heap: `XMemVirtualAlloc(0,
/// size, MEM_COMMIT | MEM_RESERVE | 2 MiB pages, 0x283, 0x2404)` (memtype
/// 2, 0x141E1D4D6, its only call; `xmem_alloc_from_wc_heap` allocates from
/// it). Of the title's 23 calls of `XMemVirtualAlloc` no other passes these
/// three: the coherent heaps pass 0x183 and 0x22004, the nocache arena 64
/// KiB pages and 0x42404, the depth targets' private allocations 0x2004,
/// the alias pool 64 KiB pages and 0x23. CPU write-combined, GPU
/// read-write memory that the title's buffers with cpu_kind 0/1 are
/// allocated from (`crate::wcheap`).
const WC_HEAP: (u32, u64, u32) = (0x2000_3000, 0x283, 0x2404);

/// Lock-free append-only table of `[base, end)` ranges.
///
/// The title reserves only a handful of heaps (one write-combined, a few
/// coherent and committed) and keeps them for the whole run. Up to `INLINE`
/// ranges live in atomic `(base, end)` slots published by a single `Release`
/// store to `count`, so hot queries (`in_wc_heap`, `meets_wc_heap`,
/// `in_coherent`, `in_committed_heap`) take zero locks and zero atomic RMWs.
/// Any further ranges spill into `overflow`.
struct RangeSet<const INLINE: usize> {
    count: AtomicUsize,
    slots: [(AtomicUsize, AtomicUsize); INLINE],
    overflow: RwLock<Vec<(usize, usize)>>,
}

impl<const INLINE: usize> RangeSet<INLINE> {
    const fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            slots: [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; INLINE],
            overflow: RwLock::new(Vec::new()),
        }
    }

    /// Inserts `[base, base + len)` unless an existing range already covers it.
    /// Returns `true` if a new entry was added.
    fn add(&self, base: usize, length: usize) -> bool {
        let finish = base.saturating_add(length);
        let mut overflow = self
            .overflow
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let total = self.count.load(Relaxed);
        let inline = total.min(INLINE);
        for index in 0..inline {
            let load_result = self.slots[index].0.load(Relaxed);
            let result = self.slots[index].1.load(Relaxed);
            if load_result <= base && finish <= result {
                return false;
            }
        }
        if overflow
            .iter()
            .any(|&(item, this_item)| item <= base && finish <= this_item)
        {
            return false;
        }
        if total < INLINE {
            self.slots[total].0.store(base, Relaxed);
            self.slots[total].1.store(finish, Relaxed);
            self.count.store(total + 1, Release);
        } else {
            overflow.push((base, finish));
            self.count.store(total + 1, Release);
        }
        true
    }

    /// Whether all of `[at, at + len)` lies inside one range; `len == 0` asks
    /// about the single byte at `at`.
    #[inline]
    fn contains(&self, location: usize, length: usize) -> bool {
        let total = self.count.load(Acquire);
        if total == 0 {
            return false;
        }
        let finish = location.saturating_add(length.max(1));
        let inline = total.min(INLINE);
        for index in 0..inline {
            let load_result = self.slots[index].0.load(Relaxed);
            let result = self.slots[index].1.load(Relaxed);
            if load_result <= location && finish <= result {
                return true;
            }
        }
        if total <= INLINE {
            return false;
        }
        self.overflow
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .any(|&(item, this_item)| item <= location && finish <= this_item)
    }

    /// Whether any byte of `[at, at + len)` lies inside a range; `len == 0`
    /// asks about the single byte at `at`.
    #[inline]
    fn meets(&self, location: usize, length: usize) -> bool {
        let total = self.count.load(Acquire);
        if total == 0 {
            return false;
        }
        let finish = location.saturating_add(length.max(1));
        let inline = total.min(INLINE);
        for index in 0..inline {
            let load_result = self.slots[index].0.load(Relaxed);
            let result = self.slots[index].1.load(Relaxed);
            if load_result < finish && location < result {
                return true;
            }
        }
        if total <= INLINE {
            return false;
        }
        self.overflow
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .any(|&(item, this_item)| item < finish && location < this_item)
    }

    #[cfg(feature = "diagnostics")]
    fn parts(&self, origin: usize, destination: usize) -> Vec<(usize, usize)> {
        let total = self.count.load(Acquire);
        if total == 0 || origin >= destination {
            return Vec::new();
        }
        let mut pieces = Vec::new();
        let inline = total.min(INLINE);
        for index in 0..inline {
            let load_result = self.slots[index].0.load(Relaxed);
            let result = self.slots[index].1.load(Relaxed);
            if load_result < destination && origin < result {
                pieces.push((origin.max(load_result), destination.min(result)));
            }
        }
        if total > INLINE {
            for &(item, this_item) in self
                .overflow
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .iter()
            {
                if item < destination && origin < this_item {
                    pieces.push((origin.max(item), destination.min(this_item)));
                }
            }
        }
        pieces.sort_unstable();
        pieces
    }
}

/// Inline capacity for [`WC_HEAPS`], [`COHERENT`] and [`COMMITTED`].
const HEAP_INLINE: usize = 8;

/// The write-combined heap's reservations.
static WC_HEAPS: RangeSet<HEAP_INLINE> = RangeSet::new();

/// Whether all of `[at, at + len)` lies in the write-combined heap's
/// reservation; a `len` of 0 asks about the byte at `at`.
#[inline]
pub(crate) fn in_wc_heap(location: usize, length: usize) -> bool {
    WC_HEAPS.contains(location, length)
}

/// Whether any of `[at, at + len)` lies in the write-combined heap.
#[inline]
pub(crate) fn meets_wc_heap(location: usize, length: usize) -> bool {
    WC_HEAPS.meets(location, length)
}

/// The parts of `[from, to)` in the write-combined heap, in order.
#[cfg(feature = "diagnostics")]
pub(crate) fn wc_heap_parts(origin: usize, destination: usize) -> Vec<(usize, usize)> {
    WC_HEAPS.parts(origin, destination)
}

/// Whether these arguments of `XMemVirtualAlloc` are the write-combined
/// heap's ([`WC_HEAP`]).
pub(crate) fn is_wc_heap(category: u32, flag_bits: u64, protect: u32) -> bool {
    (category, flag_bits, protect) == WC_HEAP
}

/// A reservation of `[base, base + len)` with these arguments: noted if it
/// is the write-combined heap's.
fn wc_heap(base: usize, len: usize, category: u32, flag_bits: u64, protect: u32) {
    if (category, flag_bits, protect) != WC_HEAP {
        return;
    }
    if !WC_HEAPS.add(base, len) {
        return;
    }
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{len:#x}"),
        "write-combined heap: its reservation (its buffers' final ranges)"
    );
}

/// The console's "GPU coherent" label in a reservation's protection. The
/// title's coherent heaps (memtypes 0, 4 and 5, its general heap) are made
/// with flags 0x183 and protection 0x22004; buffers with cpu_kind 2 or 3
/// are allocated from them.
const GPU_COHERENT: u32 = 0x2_0000;

/// The reservations whose protection carries [`GPU_COHERENT`].
static COHERENT: RangeSet<HEAP_INLINE> = RangeSet::new();

/// Whether all of `[at, at + len)` lies in one reservation labelled GPU
/// coherent; a `len` of 0 asks about the byte at `at`.
#[inline]
pub(crate) fn in_coherent(location: usize, length: usize) -> bool {
    COHERENT.contains(location, length)
}

/// A reservation of `[base, base + len)` with protection `protect`: noted
/// if it is labelled GPU coherent.
fn coherent(base: usize, length: usize, protect: u32) {
    if protect & GPU_COHERENT == 0 {
        return;
    }
    COHERENT.add(base, length);
}

/// The title's heaps committed at their reservation: the write-combined
/// heap and the coherent heaps, each made by one call that reserves and
/// commits it read-write (memtype 2,
/// and memtypes 0, 4 and 5, "commit 2 MB"). The runtime answers such a call
/// with plain committed memory and maps no view into it, the title has no
/// call that changes a protection, and it frees them only as it ends: their
/// bytes are readable for the run (`crate::safecopy::read`). The
/// write-combined heap committed as it is used (`crate::wcdemand`) stays
/// one of them: a read outside a live allocation commits its page.
static COMMITTED: RangeSet<HEAP_INLINE> = RangeSet::new();

/// Whether all of `[at, at + len)` lies in one of the title's heaps
/// committed at their reservation; a `len` of 0 asks about the byte at
/// `at`.
#[inline]
pub(crate) fn in_committed_heap(location: usize, length: usize) -> bool {
    COMMITTED.contains(location, length)
}

/// A reservation of `[base, base + len)` with these arguments: noted if it
/// is the write-combined heap's or one labelled GPU coherent, and the call
/// commits it readable and writable.
fn committed_heap(base: usize, length: usize, category: u32, flag_bits: u64, protect: u32) {
    const MEM_COMMIT: u32 = 0x1000;
    const PAGE_READWRITE: u32 = 4;
    let heap = (category, flag_bits, protect) == WC_HEAP || protect & GPU_COHERENT != 0;
    if !heap || category & MEM_COMMIT == 0 || protect & 0xff != PAGE_READWRITE {
        return;
    }
    COMMITTED.add(base, length);
}

/// Whether all of `[at, at + len)` is memory the GPU owns;
/// a `len` of 0 asks about the byte at `at`.
pub(crate) fn owned(location: usize, length: usize) -> bool {
    let finish = location.saturating_add(length.max(1));
    if seqlock_on()
        && let Some(located) =
            OWNED_FAST.read(|slots| floor(slots, location).is_some_and(|value| finish <= value.1))
    {
        return located;
    }
    if !ANY_OWNED.load(Relaxed) {
        return false;
    }
    owned_map()
        .range(..=location)
        .next_back()
        .is_some_and(|(_, v)| finish <= v.0)
}

/// Whether any of `[at, at + len)` is memory the GPU owns.
pub(crate) fn touches_owned(location: usize, length: usize) -> bool {
    let finish = location.saturating_add(length.max(1));
    if seqlock_on()
        && let Some(located) =
            OWNED_FAST.read(|slots| owned_meeting(slots, location, finish).next().is_some())
    {
        return located;
    }
    if !ANY_OWNED.load(Relaxed) {
        return false;
    }
    meeting(&owned_map(), location, finish).next().is_some()
}

/// Whether any of `[at, at + len)` lies in a taken buffer
/// (`crate::wcheap`): a read of title memory there reads bytes the GPU no
/// longer keeps in it. One atomic load while no buffer is taken.
#[inline]
pub(crate) fn touches_taken(location: usize, length: usize) -> bool {
    if !ANY_TAKEN.load(Acquire) {
        return false;
    }
    let finish = location.saturating_add(length.max(1));
    if seqlock_on()
        && let Some(located) = OWNED_FAST.read(|slots| {
            owned_meeting(slots, location, finish).any(|item| item.2 == Owner::Taken as usize)
        })
    {
        return located;
    }
    meeting(&owned_map(), location, finish).any(|item| item.2 == Owner::Taken)
}

/// Whether all of `[at, at + len)` lies in one taken buffer.
pub(crate) fn in_taken(location: usize, length: usize) -> bool {
    if !ANY_TAKEN.load(Acquire) {
        return false;
    }
    let finish = location.saturating_add(length.max(1));
    if seqlock_on()
        && let Some(located) = OWNED_FAST.read(|slots| {
            floor(slots, location)
                .is_some_and(|value| finish <= value.1 && value.2 == Owner::Taken as usize)
        })
    {
        return located;
    }
    owned_map()
        .range(..=location)
        .next_back()
        .is_some_and(|(_, v)| finish <= v.0 && v.1 == Owner::Taken)
}

/// Sample before looking up a [`taken_gap`], then compare on each reuse.
/// Sampling only after lookup could tag an old gap with a newer generation.
/// Bumped under [`OWNED`] after publishing both [`OWNED_FAST`] and [`ANY_TAKEN`].
#[inline]
pub(crate) fn taken_epoch() -> u64 {
    TAKEN_EPOCH.load(Acquire)
}

fn taken_gap_in_slots(
    slots: &[[AtomicUsize; 3]],
    address: usize,
    finish: usize,
) -> Option<(usize, usize)> {
    if owned_meeting(slots, address, finish).any(|item| item.2 == Owner::Taken as usize) {
        return None;
    }
    let split = slots.partition_point(|s| s[0].load(Relaxed) < address);
    let low = slots[..split]
        .iter()
        .rev()
        .map(snapshot_range)
        .find(|item| item.2 == Owner::Taken as usize)
        .map(|item| item.1)
        .unwrap_or(0);
    let high = slots[split..]
        .iter()
        .map(snapshot_range)
        .find(|item| item.2 == Owner::Taken as usize)
        .map(|item| item.0)
        .unwrap_or(usize::MAX);
    Some((low, high))
}

fn taken_gap_in_map(
    b_tree_map: &BTreeMap<usize, (usize, Owner)>,
    address: usize,
    finish: usize,
) -> Option<(usize, usize)> {
    if meeting(b_tree_map, address, finish).any(|item| item.2 == Owner::Taken) {
        return None;
    }
    let low = b_tree_map
        .range(..address)
        .rev()
        .find(|(_, v)| v.1 == Owner::Taken)
        .map(|(_, v)| v.0)
        .unwrap_or(0);
    let high = b_tree_map
        .range(address..)
        .find(|(_, v)| v.1 == Owner::Taken)
        .map(|(&s, _)| s)
        .unwrap_or(usize::MAX);
    Some((low, high))
}

/// The taken-free gap holding `[address, address + len)`: `(lo, hi)` with
/// `lo <= address` and `address.saturating_add(len.max(1)) <= hi`, bounded by
/// the taken buffers around it (`0` below the first, `usize::MAX` above the
/// last). `None` if `[address, address + len)` touches a taken buffer.
pub(crate) fn taken_gap(address: usize, length: usize) -> Option<(usize, usize)> {
    if !ANY_TAKEN.load(Acquire) {
        return Some((0, usize::MAX));
    }
    let finish = address.saturating_add(length.max(1));
    if seqlock_on()
        && let Some(gap) = OWNED_FAST.read(|slots| taken_gap_in_slots(slots, address, finish))
    {
        return gap;
    }
    taken_gap_in_map(&owned_map(), address, finish)
}

/// The starts of the taken buffers sharing a byte with `[at, at + len)`.
pub(crate) fn taken_meeting(location: usize, length: usize) -> Vec<usize> {
    if !ANY_TAKEN.load(Acquire) {
        return Vec::new();
    }
    let finish = location.saturating_add(length.max(1));
    if seqlock_on()
        && let Some(located) = OWNED_FAST.read(|slots| {
            owned_meeting(slots, location, finish)
                .filter(|item| item.2 == Owner::Taken as usize)
                .map(|item| item.0)
                .collect()
        })
    {
        return located;
    }
    meeting(&owned_map(), location, finish)
        .filter(|item| item.2 == Owner::Taken)
        .map(|item| item.0)
        .collect()
}

#[inline]
pub(crate) fn any_taken() -> bool {
    ANY_TAKEN.load(Acquire)
}

pub(crate) fn taken_parts(origin: usize, destination: usize) -> Vec<(usize, usize)> {
    if origin >= destination || !any_taken() {
        return Vec::new();
    }
    let clip = |(begin, finish): (usize, usize)| (begin.max(origin), finish.min(destination));
    if seqlock_on()
        && let Some(located) = OWNED_FAST.read(|slots| {
            owned_meeting(slots, origin, destination)
                .filter(|item| item.2 == Owner::Taken as usize)
                .map(|item| clip((item.0, item.1)))
                .collect::<Vec<_>>()
        })
    {
        return located;
    }
    meeting(&owned_map(), origin, destination)
        .filter(|item| item.2 == Owner::Taken)
        .map(|item| clip((item.0, item.1)))
        .collect()
}

/// The buffer at `[start, start + len)` of the write-combined heap is the
/// GPU's from now on (`crate::wcheap`). False, and nothing changes, if any
/// of it is the GPU's already.
pub(crate) fn take(begin: usize, length: usize) -> bool {
    let Some(finish) = begin.checked_add(length).filter(|_| length > 0) else {
        return false;
    };
    let mut owned = OWNED.write().unwrap_or_else(|error| error.into_inner());
    if meeting(&owned, begin, finish).next().is_some() {
        return false;
    }
    owned.insert(begin, (finish, Owner::Taken));
    TAKEN_FRAME
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(begin, frame::current());
    TAKEN_NOW[0].fetch_add(1, Relaxed);
    TAKEN_NOW[1].fetch_add(length as u64, Relaxed);
    if seqlock_on() {
        publish_owned(&OWNED_FAST, &owned);
    }
    ANY_OWNED.store(true, Release);
    ANY_TAKEN.store(true, Release);
    TAKEN_EPOCH.fetch_add(1, Release);
    drop(owned);
    if uma_harvest::on() {
        uma_harvest::taken(begin, length, wcheap::creation_tag());
    }
    true
}

/// The taken buffer at `start` is no longer the GPU's (its release, or a
/// creation that failed). False if none was taken there.
pub(crate) fn untake(begin: usize) -> bool {
    let mut owned = OWNED.write().unwrap_or_else(|error| error.into_inner());
    let Some(&(finish, Owner::Taken)) = owned.get(&begin) else {
        return false;
    };
    owned.remove(&begin);
    TAKEN_FRAME
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&begin);
    let left = TAKEN_NOW[0].fetch_sub(1, Relaxed) - 1;
    TAKEN_NOW[1].fetch_sub((finish - begin) as u64, Relaxed);
    if seqlock_on() {
        publish_owned(&OWNED_FAST, &owned);
    }
    ANY_OWNED.store(!owned.is_empty(), Release);
    if left == 0 {
        ANY_TAKEN.store(false, Release);
    }
    TAKEN_EPOCH.fetch_add(1, Release);
    drop(owned);
    if uma_harvest::on() {
        uma_harvest::untaken(begin);
    }
    true
}

/// Taken buffers now and their bytes.
pub(crate) fn taken_now() -> [u64; 2] {
    array::from_fn(|i| TAKEN_NOW[i].load(Relaxed))
}

/// The alias pool's reservations now: (start, end).
pub(crate) fn pool_ranges() -> Vec<(usize, usize)> {
    owned_map()
        .iter()
        .filter(|(_, v)| v.1 == Owner::Pool)
        .map(|(&s, v)| (s, v.0))
        .collect()
}

/// The alias pool's reservations the title has made ([`own`]): one for each
/// time it places the pool, the first and at every frame reset.
static POOL_PLACEMENTS: AtomicU64 = AtomicU64::new(0);

/// How many times the title has reserved its alias pool: a reservation at
/// addresses an earlier one had is another placement, with other pages
/// under them.
pub(crate) fn pool_placements() -> u64 {
    POOL_PLACEMENTS.load(Relaxed)
}

/// The alias pool's reservation that holds `address`.
pub(crate) fn pool_range_of(address: usize) -> Option<(usize, usize)> {
    if seqlock_on()
        && let Some(located) = OWNED_FAST.read(|slots| {
            floor(slots, address)
                .filter(|item| item.2 == Owner::Pool as usize && address < item.1)
                .map(|(begin, finish, _)| (begin, finish))
        })
    {
        return located;
    }
    owned_map()
        .range(..=address)
        .next_back()
        .filter(|(_, v)| v.1 == Owner::Pool && address < v.0)
        .map(|(&s, v)| (s, v.0))
}

/// The pages of title memory in `[from, to)` that show a physical page now,
/// in address order, each with that page's name ([`MappedPages`]). `None`
/// where `velo_hle` cannot say without waiting, or gave no way to ask.
pub(crate) fn pool_pages(origin: usize, destination: usize) -> Option<Vec<(usize, [usize; 2])>> {
    let mut pages = Vec::new();
    MAPPED_PAGES.get()?(origin, destination, &mut pages).then_some(pages)
}

/// What `velo_hle`, which maps the title's physical pages
/// (`XMemMapPhysicalPages`), says is mapped in `[from, to)` now: for each
/// 64 KiB page of title memory there that shows a physical page, its
/// address and that page as two numbers, the same for one physical page
/// at every address it is mapped at. `false`, with nothing listed, where
/// it cannot say now without waiting.
pub type MappedPages = fn(from: usize, to: usize, out: &mut Vec<(usize, [usize; 2])>) -> bool;

/// [`MappedPages`], once `velo_hle` gives it ([`mapped_pages_from`]).
static MAPPED_PAGES: OnceLock<MappedPages> = OnceLock::new();

/// `velo_hle` gives the way to ask what physical pages are mapped where
/// ([`MappedPages`]): for the alias pool's layout on the host
/// ([`pool_pages`]) and its line ([`log_pool`]).
pub fn mapped_pages_from(pages: MappedPages) {
    let _ = MAPPED_PAGES.set(pages);
}

/// Logs what the alias pool's reservation holds on the card and in
/// physical pages: the host copies of buffers in it (`crate::shadow`), of
/// textures in it (`textures`: each one's title memory, start and end, and
/// its host copy's bytes, from `crate::resource::census`), and the
/// physical pages the title mapped under it ([`MappedPages`]): how many
/// distinct ones, how many of its addresses show one, and which of them
/// lie under a host copy. The title maps one physical page under several
/// resources whose passes do not overlap; a host copy is memory of its own
/// per resource.
///
/// `VELO_ALIAS_POOL_DUMP=1`: with it, a line for each resource of the
/// pool the layer knows (`all`: every texture whose object lies in it,
/// with its host copy's bytes or 0 and its kind; and the buffers' host
/// copies), with the physical pages under it as numbers of this dump's own
/// (runs `a-b`): which resources the title has share pages, for working out
/// offline how the host could share memory between them.
#[cfg(feature = "diagnostics")]
pub(crate) fn log_pool(textures: &[(usize, usize, u64)], all: &[(usize, usize, u64, usize)]) {
    const PAGE: usize = 64 << 10;
    let mib = |this_number: u64| this_number as f64 / (1 << 20) as f64;
    let pool = pool_ranges();
    if pool.is_empty() {
        tracing::debug!("memory of the alias pool: no reservation of it alive");
        return;
    }
    let reserved: usize = pool.iter().map(|&(item, this_item)| this_item - item).sum();
    // The ranges of each kind of host copy, by start, each with the
    // highest end up to it (windows may overlap): an address page lies
    // under one of them if the highest end among those starting before the
    // page's end is past the page's start.
    fn under(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
        spans.sort_unstable();
        let mut high = 0;
        for span in &mut spans {
            high = high.max(span.1);
            span.1 = high;
        }
        spans
    }
    fn lies(spans: &[(usize, usize)], location: usize) -> bool {
        let partition_point_result = spans.partition_point(|&(s, _)| s < location + PAGE);
        partition_point_result > 0 && spans[partition_point_result - 1].1 > location
    }
    // Buffers' copies and windows', each as `crate::shadow` makes it in
    // the card's memory (64 KiB steps).
    let mut buffers = [0u64; 4];
    let mut buffer_ranges = Vec::new();
    static DUMP: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var_os("VELO_ALIAS_POOL_DUMP").is_some_and(|value| value == "1")
    });
    let mut window_ranges = Vec::new();
    for &(origin, destination) in &pool {
        for (begin, length, window) in shadow::owned_in(origin as u64, destination as u64) {
            let i = if window { 2 } else { 0 };
            buffers[i] += 1;
            buffers[i + 1] += length.next_multiple_of(PAGE as u64);
            let span = (begin as usize, (begin + length) as usize);
            if window {
                window_ranges.push(span)
            } else {
                buffer_ranges.push(span)
            }
        }
    }
    let buffer_raw = buffer_ranges.clone();
    let buffer_ranges = under(buffer_ranges);
    let window_ranges = under(window_ranges);
    let texture_ranges = under(
        textures
            .iter()
            .map(|&(item, this_item, _)| (item, this_item))
            .collect(),
    );
    let texture_host: u64 = textures.iter().map(|this_texture| this_texture.2).sum();
    let texture_title: u64 = textures
        .iter()
        .map(|this_texture| (this_texture.1 - this_texture.0) as u64)
        .sum();
    let pages = match MAPPED_PAGES.get() {
        None => "physical pages not known: velo_hle gave no way to ask".to_owned(),
        Some(ask) => {
            // Asked with no lock of ours held: `velo_hle` calls into
            // this crate under its own lock.
            let mut mapped = Vec::new();
            let known = pool
                .iter()
                .all(|&(origin, destination)| ask(origin, destination, &mut mapped));
            if known && *DUMP {
                // The physical pages by a number of this dump's, in the
                // order of their own names.
                let mut names: Vec<[usize; 2]> =
                    mapped.iter().map(|this_mapped| this_mapped.1).collect();
                names.sort_unstable();
                names.dedup();
                let number: std::collections::HashMap<[usize; 2], usize> = names
                    .iter()
                    .enumerate()
                    .map(|(index, &name)| (name, index))
                    .collect();
                let by_address: BTreeMap<usize, usize> = mapped
                    .iter()
                    .map(|&(location, page)| (location, number[&page]))
                    .collect();
                let text_line = |kind: &str, start: usize, end: usize, host: u64| {
                    let mut runs = String::new();
                    let mut run: Option<(usize, usize)> = None;
                    let close = |run: (usize, usize), runs: &mut String| {
                        if !runs.is_empty() {
                            runs.push(',');
                        }
                        if run.0 == run.1 {
                            runs.push_str(&run.0.to_string())
                        } else {
                            runs.push_str(&format!("{}-{}", run.0, run.1))
                        }
                    };
                    for (_, &page) in by_address.range(start & !(PAGE - 1)..end) {
                        run = match run {
                            Some((left, right)) if page == right + 1 => Some((left, page)),
                            Some(this_run) => {
                                close(this_run, &mut runs);
                                Some((page, page))
                            }
                            None => Some((page, page)),
                        };
                    }
                    if let Some(this_run) = run {
                        close(this_run, &mut runs);
                    }
                    tracing::debug!(
                        "alias pool dump: {kind} at {start:#x} title bytes {} host bytes {host} pages {runs}",
                        end - start
                    );
                };
                tracing::debug!(
                    "alias pool dump: begins, {} physical pages, {} textures, {} buffers",
                    names.len(),
                    all.len(),
                    buffer_raw.len()
                );
                for &(begin, finish, host, category) in all {
                    text_line(crate::resource::KINDS[category], begin, finish, host);
                }
                for &(begin, finish) in &buffer_raw {
                    text_line(
                        "buffer",
                        begin,
                        finish,
                        ((finish - begin) as u64).next_multiple_of(PAGE as u64),
                    );
                }
                tracing::debug!("alias pool dump: ends");
            }
            // Per address page: under a buffer's copy (1), a texture's (2),
            // a window's (4). Per physical page: how many address pages
            // show it, and the kinds of copy any of them lies under.
            let mut by_address = [0u64; 4];
            let mut physical: std::collections::HashMap<[usize; 2], (u64, u8)> =
                std::collections::HashMap::with_capacity(mapped.len());
            for &(location, page) in &mapped {
                let kinds = u8::from(lies(&buffer_ranges, location))
                    | u8::from(lies(&texture_ranges, location)) << 1
                    | u8::from(lies(&window_ranges, location)) << 2;
                for (bit, n) in by_address.iter_mut().take(3).enumerate() {
                    *n += u64::from(kinds >> bit & 1);
                }
                by_address[3] += u64::from(kinds == 0);
                let record = physical.entry(page).or_default();
                record.0 += 1;
                record.1 |= kinds;
            }
            let shared: u64 = physical
                .values()
                .filter(|item| item.0 > 1)
                .map(|item| item.0)
                .sum();
            let most = physical.values().map(|item| item.0).max().unwrap_or(0);
            // Distinct physical pages any of whose address pages lies under
            // a buffer's copy, a texture's, either, a window's, none of
            // these at any address.
            let mut distinct = [0u64; 5];
            for &(_, kinds) in physical.values() {
                distinct[0] += u64::from(kinds & 1 != 0);
                distinct[1] += u64::from(kinds & 2 != 0);
                distinct[2] += u64::from(kinds & 3 != 0);
                distinct[3] += u64::from(kinds & 4 != 0);
                distinct[4] += u64::from(kinds == 0);
            }
            let page_mib = |this_number: u64| mib(this_number * PAGE as u64);
            let [second, t, e, w, none] = distinct;
            if !known {
                "physical pages not known this time: a mapping call held their table".to_owned()
            } else {
                format!(
                    "address pages mapped {} ({:.1} MiB) of {}; distinct physical pages under them {} ({:.1} MiB); \
                     address pages whose physical page another address page of the pool shows too {}, the most address \
                     pages one physical page shows at {most}; distinct physical pages any of whose address pages lies \
                     under a buffer's host copy {second} ({:.1} MiB), a texture's {t} ({:.1} MiB), either {e} ({:.1} MiB), a \
                     window's {w} ({:.1} MiB), none of these at any address {none} ({:.1} MiB); address pages under a \
                     buffer's host copy {}, a texture's {}, a window's {}, none {}",
                    mapped.len(),
                    page_mib(mapped.len() as u64),
                    reserved / PAGE,
                    physical.len(),
                    page_mib(physical.len() as u64),
                    shared,
                    page_mib(second),
                    page_mib(t),
                    page_mib(e),
                    page_mib(w),
                    page_mib(none),
                    by_address[0],
                    by_address[1],
                    by_address[2],
                    by_address[3],
                )
            }
        }
    };
    tracing::debug!(
        "memory of the alias pool: reserved {} ({:.1} MiB); host copies of buffers in it {} {:.1} MiB, of windows \
         outside buffers {} {:.1} MiB, of textures {} {:.1} MiB ({:.1} MiB of title memory); {pages}",
        pool.iter()
            .map(|&(s, e)| format!("{s:#x}+{:#x}", e - s))
            .collect::<Vec<_>>()
            .join(", "),
        mib(reserved as u64),
        buffers[0],
        mib(buffers[1]),
        buffers[2],
        mib(buffers[3]),
        textures.len(),
        mib(texture_host),
        mib(texture_title),
    );
}

/// The owned ranges as they change with a reservation of `[base, base +
/// len)`: added if it is the pool's, else, where we chose the address (not
/// a part of a reservation the title placed itself), cut out of the pool's
/// ranges: the pool that held those addresses was given back. Taken buffers
/// lie in the write-combined heap, which is never given back.
fn own(base: usize, len: usize, category: u32, flag_bits: u64, protect: u32, title_placed: bool) {
    if title_placed && (category, flag_bits, protect) != POOL {
        return;
    }
    let mut owned = OWNED.write().unwrap_or_else(|error| error.into_inner());
    let finish = base + len;
    if (category, flag_bits, protect) == POOL {
        POOL_PLACEMENTS.fetch_add(1, Relaxed);
        let retained = owned
            .range(..=base)
            .next_back()
            .is_some_and(|(_, v)| finish <= v.0);
        if !retained {
            // One pool at a time: the title releases the whole pool before
            // it reserves the next (a frame reset, a rebuild), so the
            // ranges of an earlier one are free addresses by now.
            let missing: Vec<(usize, usize)> = owned
                .iter()
                .filter(|(_, v)| v.1 == Owner::Pool)
                .map(|(&b, v)| (b, v.0))
                .collect();
            for (b, e) in missing {
                owned.remove(&b);
                tracing::debug!(
                    base = format_args!("{b:#x}"),
                    len = format_args!("{:#x}", e - b),
                    "alias pool: a reservation of it was given back: the title reserved its next pool"
                );
            }
            owned.insert(base, (finish, Owner::Pool));
            tracing::debug!(
                base = format_args!("{base:#x}"),
                len = format_args!("{len:#x}"),
                "alias pool: its reservation (its memory is the GPU's)"
            );
        }
    } else {
        let cut: Vec<(usize, usize)> = meeting(&owned, base, finish)
            .filter(|item| item.2 == Owner::Pool)
            .map(|item| (item.0, item.1))
            .collect();
        for (b, e) in cut {
            tracing::debug!(
                base = format_args!("{b:#x}"),
                len = format_args!("{:#x}", e - b),
                by = format_args!("{base:#x}+{len:#x}"),
                "alias pool: a reservation of it was given back: another reservation lies over it"
            );
            owned.remove(&b);
            if b < base {
                owned.insert(b, (base, Owner::Pool));
            }
            if finish < e {
                owned.insert(finish, (e, Owner::Pool));
            }
        }
    }
    if seqlock_on() {
        publish_owned(&OWNED_FAST, &owned);
    }
    ANY_OWNED.store(!owned.is_empty(), Relaxed);
}

/// The title reserved `[base, base + len)` with these arguments of
/// `XMemVirtualAlloc`. A reservation inside an earlier one (the parts of a
/// placeholder the title split, each with its own protection) is kept beside
/// it: an address belongs to the smallest reservation that holds it.
/// `title_placed`: the title gave the address (a part of a reservation of
/// its own), we did not choose it.
pub fn reserved(
    base: usize,
    length: usize,
    category: u32,
    flag_bits: u64,
    protect: u32,
    title_placed: bool,
) {
    if length == 0 {
        return;
    }
    RESERVED.fetch_add(1, Relaxed);
    own(base, length, category, flag_bits, protect, title_placed);
    wc_heap(base, length, category, flag_bits, protect);
    coherent(base, length, protect);
    committed_heap(base, length, category, flag_bits, protect);
    let mut regions = REGIONS.write().unwrap_or_else(|error| error.into_inner());
    if let Some(this_regions) = regions
        .iter_mut()
        .find(|region| region.base == base && region.len == length)
    {
        (this_regions.kind, this_regions.flags, this_regions.protect) =
            (category, flag_bits, protect);
    } else {
        regions.push(Region {
            base,
            len: length,
            kind: category,
            flags: flag_bits,
            protect,
            counts: [const { AtomicU64::new(0) }; COUNTS],
        });
    }
    if seqlock_on() {
        publish_regions(&EXEC_READ_FAST, &GRAPHICS_FAST, &regions);
    }
}

fn smallest(regions: &[Region], location: usize) -> Option<&Region> {
    regions
        .iter()
        .filter(|region| region.base <= location && location - region.base < region.len)
        .min_by_key(|region| region.len)
}

/// The counters of the reservation `at` lies in, and where the next border
/// of any reservation above `at` is.
fn counters(regions: &[Region], location: usize) -> (&[AtomicU64; COUNTS], usize) {
    let border = regions
        .iter()
        .flat_map(|region| [region.base, region.base + region.len])
        .filter(|&item| item > location)
        .min()
        .unwrap_or(usize::MAX);
    (
        smallest(regions, location).map_or(&OUTSIDE, |value| &value.counts),
        border,
    )
}

/// One event at `from` with `bytes[from..to)` split at the borders of the
/// reservations.
fn count(origin: usize, destination: usize, event: Count, raw_bytes: Count) {
    let regions = REGIONS.read().unwrap_or_else(|error| error.into_inner());
    let mut location = origin;
    while location < destination {
        let (c, border) = counters(&regions, location);
        if location == origin {
            c[event as usize].fetch_add(1, Relaxed);
        }
        let upto = border.min(destination);
        c[raw_bytes as usize].fetch_add((upto - location) as u64, Relaxed);
        location = upto;
    }
}

/// The console's "GPU execute-read" label in a reservation's protection:
/// on the graphics heap only the transient pool carries it (R2;
/// the census line of reservation
/// 0xce90000+0x1b00000, protection 0x8404). The GPU never writes such
/// memory.
const GPU_EXECUTE_READ: u32 = 0x8000;

/// Whether all of `[at, at + len)` lies in one reservation labelled GPU
/// execute-read that is the smallest holding each of its bytes (no
/// reservation with labels of its own inside it meets the range).
pub(crate) fn in_execute_read(location: usize, length: usize) -> bool {
    let finish = location.saturating_add(length.max(1));
    if seqlock_on()
        && let Some(located) = EXEC_READ_FAST.read(|slots| {
            floor(slots, location).is_some_and(|value| location < value.1 && finish <= value.1)
        })
    {
        return located;
    }
    let regions = REGIONS.read().unwrap_or_else(|error| error.into_inner());
    let Some(holder) = smallest(&regions, location) else {
        return false;
    };
    holder.protect & GPU_EXECUTE_READ != 0
        && finish <= holder.base + holder.len
        && !regions
            .iter()
            .any(|region| region.base > location && region.base < finish && region.len < holder.len)
}

/// The base of the smallest reservation that holds `address`, 0 if none does.
#[cfg(feature = "diagnostics")]
pub(crate) fn base_of(address: usize) -> usize {
    let regions = REGIONS.read().unwrap_or_else(|error| error.into_inner());
    regions
        .iter()
        .filter(|region| region.base <= address && address - region.base < region.len)
        .min_by_key(|region| region.len)
        .map_or(0, |value| value.base)
}

/// The reservation at `base` (as [`base_of`] gives it) in words: its range
/// and what it is, by the class the layer knows it as, else by its labels.
#[cfg(feature = "diagnostics")]
pub(crate) fn describe(base: usize) -> String {
    let regions = REGIONS.read().unwrap_or_else(|error| error.into_inner());
    let Some(r) = regions
        .iter()
        .filter(|region| region.base == base)
        .min_by_key(|region| region.len)
    else {
        return "memory in no reservation".to_owned();
    };
    let class = if in_wc_heap(r.base, r.len) {
        "the write-combined heap".to_owned()
    } else if owned(r.base, r.len) {
        "the alias pool".to_owned()
    } else {
        format!(
            "flags {:#x}, protection {:#x}: {}",
            r.flags,
            r.protect,
            words(r.flags, r.protect)
        )
    };
    format!("reservation {:#x}+{:#x} ({class})", r.base, r.len)
}

/// A refresh of a host copy was asked about title memory `[from, from + len)`
/// and took `us`. The time goes to the reservation the range starts in.
pub(crate) fn refreshed(origin: usize, length: usize, micros: u64) {
    count(origin, origin + length, Count::Refreshes, Count::Asked);
    let regions = REGIONS.read().unwrap_or_else(|error| error.into_inner());
    counters(&regions, origin).0[Count::RefreshUs as usize].fetch_add(micros, Relaxed);
}

/// Title memory `[from, to)` was read into a buffer's host copy.
pub(crate) fn read(origin: usize, destination: usize) {
    count(origin, destination, Count::Reads, Count::Read);
}

/// Title memory `[from, to)` is read into a buffer's host copy for this
/// reason (counted beside [`read`]; what no caller gives a reason for shows
/// as the difference).
pub(crate) fn why(origin: usize, destination: usize, reason: Why) {
    #[cfg(feature = "diagnostics")]
    crate::finals::reading(match reason {
        Why::First | Why::Written | Why::Unwatched => crate::finals::Reader::Refresh,
        Why::BySize => crate::finals::Reader::BySize,
        Why::Final => crate::finals::Reader::Once,
    });
    let regions = REGIONS.read().unwrap_or_else(|error| error.into_inner());
    let mut location = origin;
    while location < destination {
        let (c, border) = counters(&regions, location);
        let upto = border.min(destination);
        c[Count::Why as usize + reason as usize].fetch_add((upto - location) as u64, Relaxed);
        location = upto;
    }
}

/// A refresh that starts at `from` spent `us` asking which pages were
/// written.
pub(crate) fn asked(origin: usize, micros: u64) {
    let regions = REGIONS.read().unwrap_or_else(|error| error.into_inner());
    counters(&regions, origin).0[Count::AskUs as usize].fetch_add(micros, Relaxed);
}

/// Reservations told since the start ([`reserved`]): what a list taken
/// from [`with_flags`] is as old as.
static RESERVED: AtomicU64 = AtomicU64::new(0);

/// The count of reservations told so far.
pub(crate) fn told() -> u64 {
    RESERVED.load(Relaxed)
}

/// The reservations made with these XMem flags, as (base, bytes).
pub(crate) fn with_flags(flag_bits: u64) -> Vec<(usize, usize)> {
    let regions = REGIONS.read().unwrap_or_else(|error| error.into_inner());
    regions
        .iter()
        .filter(|region| region.flags == flag_bits)
        .map(|region| (region.base, region.len))
        .collect()
}

/// The flags of the title's reservations that make up its graphics heap.
const GRAPHICS_HEAP: u64 = 0x27;

/// Whether `[at, end)` lies in the title's graphics heap.
pub(crate) fn in_graphics_heap(location: usize, finish: usize) -> bool {
    if location >= finish {
        return true;
    }
    if seqlock_on()
        && let Some(located) = GRAPHICS_FAST
            .read(|slots| floor(slots, location).is_some_and(|value| finish <= value.1))
    {
        return located;
    }
    let mut regions = with_flags(GRAPHICS_HEAP);
    regions.sort_unstable();
    let mut reached = location;
    for (base, length) in regions {
        if base <= reached && base + length > reached {
            reached = base + length;
        }
    }
    reached >= finish
}

/// The title's graphics heap as runs of addresses `[start, end)`, in
/// order, reservations that touch joined: its transient pool and its frame
/// heaps, with the pools and record regions beside them.
/// The title hands memory there out anew
/// every frame; the reservations themselves stand for the run.
pub(crate) fn graphics_heap() -> Vec<(u64, u64)> {
    if seqlock_on()
        && let Some(runs) = GRAPHICS_FAST.read(|slots| {
            slots
                .iter()
                .map(|slot| (slot[0].load(Relaxed) as u64, slot[1].load(Relaxed) as u64))
                .collect()
        })
    {
        return runs;
    }
    graphics_runs(with_flags(GRAPHICS_HEAP))
}

fn graphics_runs(mut regions: Vec<(usize, usize)>) -> Vec<(u64, u64)> {
    regions.sort_unstable();
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for (base, length) in regions {
        let (begin, finish) = (base as u64, (base + length) as u64);
        match runs.last_mut() {
            Some(run) if begin <= run.1 => run.1 = run.1.max(finish),
            _ => runs.push((begin, finish)),
        }
    }
    runs
}

#[cfg(test)]
mod seqlock_tests {
    use super::*;
    use std::sync::{Barrier, Mutex};

    #[test]
    fn region_writer_replaces_protection_and_falls_back_for_nested_or_overlapping_ranges() {
        let region = |base, length, protect| Region {
            base,
            len: length,
            kind: 0,
            flags: GRAPHICS_HEAP,
            protect,
            counts: [const { AtomicU64::new(0) }; COUNTS],
        };
        let exec = RangeSnapshot::new();
        let graphics = RangeSnapshot::new();
        let mut regions = vec![
            region(0x2000, 0x2000, GPU_EXECUTE_READ),
            region(0x4000, 0x1000, 0),
        ];
        publish_regions(&exec, &graphics, &regions);
        assert_eq!(
            exec.read(|s| floor(s, 0x2010)),
            Some(Some((0x2000, 0x4000, 0)))
        );
        assert_eq!(
            graphics.read(|s| floor(s, 0x2010)),
            Some(Some((0x2000, 0x5000, 0)))
        );
        regions.push(region(0x2800, 0x1000, 0));
        publish_regions(&exec, &graphics, &regions);
        assert_eq!(exec.read(|s| floor(s, 0x2010)), None);
        regions[0].protect = 0;
        publish_regions(&exec, &graphics, &regions);
        assert_eq!(exec.read(|s| floor(s, 0x2010)), Some(None));
    }

    #[test]
    fn eight_region_readers_never_accept_mixed_generations() {
        const VARIANTS: [[[usize; 3]; 2]; 2] = [
            [
                [0x1000, 0x2800, Owner::Pool as usize],
                [0x7000, 0x7800, Owner::Taken as usize],
            ],
            [
                [0x3000, 0x3800, Owner::Taken as usize],
                [0x5000, 0x5800, Owner::Pool as usize],
            ],
        ];
        let snapshot = RangeSnapshot::<2>::new();
        snapshot.publish(Some(VARIANTS[0].into_iter()));
        let begin = Barrier::new(10);
        let writers = Mutex::new(());
        let fallback = AtomicU64::new(0);
        let hits = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for writer in 0..2 {
                let (snapshot, begin, writers) = (&snapshot, &begin, &writers);
                scope.spawn(move || {
                    begin.wait();
                    for index in 0..10_000 {
                        let _writer = writers.lock().unwrap();
                        if index % 5 == 0 {
                            snapshot.publish(Some([[0, 0, 0]; 3].into_iter()));
                        } else {
                            snapshot.publish(Some(VARIANTS[(index + writer) % 2].into_iter()));
                        }
                    }
                });
            }
            for _ in 0..8 {
                scope.spawn(|| {
                    begin.wait();
                    for _ in 0..20_000 {
                        match snapshot.read(|slots| {
                            let values = [snapshot_range(&slots[0]), snapshot_range(&slots[1])];
                            let gap = owned_meeting(slots, 0x2800, 0x2900).next();
                            (values, gap)
                        }) {
                            Some((values, gap)) => {
                                assert!(VARIANTS.iter().any(|variant| {
                                    variant.map(|[left, right, o]| (left, right, o)) == values
                                }));
                                assert!(gap.is_none());
                                hits.fetch_add(1, Relaxed);
                            }
                            None => {
                                fallback.fetch_add(1, Relaxed);
                            }
                        }
                    }
                });
            }
        });
        assert_eq!(hits.load(Relaxed) + fallback.load(Relaxed), 160_000);
        snapshot.publish(Some(VARIANTS[1].into_iter()));
        assert_eq!(
            snapshot.read(|s| floor(s, 0x5010)),
            Some(Some((0x5000, 0x5800, Owner::Pool as usize)))
        );
        // An interrupted writer cannot send a reader into a retry loop.
        snapshot.sequence.fetch_add(1, Relaxed);
        assert_eq!(snapshot.read(|s| s.len()), None);
    }
}

/// `len` bytes at `from` were read by one of the two functions every read
/// of title memory goes through (`crate::host::copy_mapped`, `read_into`).
pub(crate) fn read_any(origin: usize, length: usize) {
    count(origin, origin + length, Count::AllReads, Count::AllRead);
    #[cfg(feature = "diagnostics")]
    crate::finals::read(origin, length);
}

/// Title memory `[from, from + len)` was compared with what shaders left in
/// its host copy after a submission, and `written` bytes of it put back.
pub(crate) fn compared(origin: usize, length: usize, stored: usize) {
    count(origin, origin + length, Count::Compares, Count::Compared);
    let regions = REGIONS.read().unwrap_or_else(|error| error.into_inner());
    counters(&regions, origin).0[Count::WrittenBack as usize].fetch_add(stored as u64, Relaxed);
}

/// A refresh of a host copy of memory the GPU owns was
/// asked for `[from, from + len)` and not made.
pub(crate) fn kept(origin: usize, length: usize) {
    count(origin, origin + length, Count::Kept, Count::KeptBytes);
}

/// Shaders of a list may write `[from, from + len)` of
/// a host copy of memory the GPU owns; nothing is snapshotted, compared or
/// put back.
pub(crate) fn unbacked(origin: usize, length: usize) {
    count(
        origin,
        origin + length,
        Count::Unbacked,
        Count::UnbackedBytes,
    );
}

/// A GPU copy of the title's of `len` bytes from `src`
/// to `dst` was done on the card between host copies; counted where the
/// side the GPU owns is (the destination if both are).
pub(crate) fn on_card(target: usize, source: usize, length: usize) {
    let location = if owned(target, length) {
        target
    } else {
        source
    };
    count(
        location,
        location + length,
        Count::OnCard,
        Count::OnCardBytes,
    );
}

/// A copy done in title memory writes `[to, to + len)`.
pub(crate) fn into(destination: usize, length: usize) {
    if !touches_owned(destination, length) {
        return;
    }
    let regions = REGIONS.read().unwrap_or_else(|error| error.into_inner());
    let mut location = destination;
    while location < destination + length {
        let (c, border) = counters(&regions, location);
        let upto = border.min(destination + length);
        // (Only where the GPU owns the memory: the line is the pool's.)
        if owned(location, 1) {
            c[Count::Into as usize].fetch_add((upto - location) as u64, Relaxed);
        }
        location = upto;
    }
}

/// What still went through title memory where the GPU
/// owns it, by kind ([`REFUSED_WORDS`]): left undone, or done as before
/// where nothing else can be. Counted in every build, said once each.
pub(crate) static REFUSED: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

const REFUSED_WORDS: [&str; 9] = [
    "rectangle lists whose vertices lie in it not drawn",
    "read backs into it not made (a pitch or offset the host cannot copy to)",
    "bottom-of-pipe writes into it made in title memory only",
    "constants in it read from title memory (no room on the card for the list)",
    "title copies over it not made (no host copy)",
    "windows of title memory outside buffers made in it",
    "windows of title memory made partly over a taken buffer (mirrored: their bytes there are title memory's)",
    "windows of title memory already over a buffer when it was taken (mirrored as before)",
    "title copies partly over it made in title memory (a side neither wholly the GPU's nor wholly not)",
];

/// Kinds of [`REFUSED`].
#[derive(Clone, Copy)]
pub(crate) enum Refused {
    Rects,
    ReadBack,
    Write,
    Constants,
    Copy,
    Window,
    /// A window outside buffers made partly over a taken buffer.
    WindowPart,
    /// A window outside buffers that lay over a buffer when it was taken.
    WindowBefore,
    /// A title copy with a side partly in memory the GPU owns.
    CopyPart,
}

/// Something of kind `kind` at `[at, at + len)` went through title memory
/// that the GPU owns ([`REFUSED`]); said once per kind.
pub(crate) fn refused(kind: Refused, at: usize, len: usize) {
    if REFUSED[kind as usize].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            len,
            "memory the GPU owns: {} (said once; diagnostics builds count them with the reservations)",
            REFUSED_WORDS[kind as usize]
        );
    }
}

/// A window of title memory outside buffers, `[start, start + bytes)` for
/// an ask of `[at, at + len)` made at `asker`, lies partly over a taken
/// buffer: it is mirrored as any window, so on the card it shows title
/// memory's bytes there and not what the GPU wrote into the buffer.
/// Counted with [`REFUSED`]. Harmless while no ask reads those bytes (an
/// ask inside the buffer gets the buffer's copy, and a view through the
/// window reads only its own range), so said only at the debug level; an
/// ask that reads them is [`ask_reaches_taken`].
#[cold]
pub(crate) fn window_over_taken(
    at: usize,
    len: usize,
    start: usize,
    bytes: usize,
    asker: &'static Location<'static>,
) {
    let nth = REFUSED[Refused::WindowPart as usize].fetch_add(1, Relaxed) + 1;
    tracing::debug!(
        at = format_args!("{at:#x}"),
        len,
        window = format_args!("{start:#x}+{bytes:#x}"),
        asker = %asker,
        nth,
        "memory the GPU owns: a window of title memory outside buffers is made partly over a buffer the GPU \
         owns (harmless unless an ask through it reads there)"
    );
}

/// Asks through windows of title memory that read part of a taken buffer,
/// since the start.
pub(crate) static WINDOW_READS_TAKEN: AtomicU64 = AtomicU64::new(0);

/// An ask of `[at, at + len)` made at `asker`, through the window
/// `[start, start + bytes)` of title memory outside buffers, reads part of
/// a taken buffer: on the card it gets title memory's bytes there, not
/// what the GPU wrote into the buffer. Counted, and said as an error, the
/// first [`SAID_EACH`] one by one with the buffers met and the frame.
#[cold]
pub(crate) fn ask_reaches_taken(
    at: usize,
    len: usize,
    start: usize,
    bytes: usize,
    asker: &'static Location<'static>,
) {
    let nth = WINDOW_READS_TAKEN.fetch_add(1, Relaxed) + 1;
    if nth <= SAID_EACH || nth.is_power_of_two() {
        tracing::error!(
            at = format_args!("{at:#x}"),
            len,
            window = format_args!("{start:#x}+{bytes:#x}"),
            asker = %asker,
            nth,
            frame = crate::frame::current(),
            buffers = %taken_met(at, len),
            "memory the GPU owns: an ask through a window of title memory outside buffers reads part of a \
             buffer the GPU owns: it gets title memory's bytes there, not what the GPU holds (the first 16 \
             said, then each that doubles the count)"
        );
    }
}

/// Reads of title memory inside taken buffers by the layer
/// (`crate::host::copy_mapped`, `read_into`): bytes the GPU no longer keeps
/// there, read all the same by a reader with no path to the card. Since the
/// start: reads, bytes; and per frame (taken by the frame lines).
pub(crate) static STALE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`STALE`] by where in the layer the read was made.
static STALE_AT: std::sync::Mutex<Vec<(&'static Location<'static>, u64, u64)>> =
    std::sync::Mutex::new(Vec::new());

/// A read of title memory `[at, at + len)` made at `from` met a taken
/// buffer ([`touches_taken`]): counted, and said as an error, a reader's
/// first [`SAID_EACH`] one by one with the buffers met and the frame: what
/// was read is not what the GPU holds, and whatever is made of it (a
/// buffer's copy on the card, a compare) is wrong from there on. (Said
/// once per reader as a warning, it stood unread at the second of the
/// upscaler's level change in three runs.)
#[cold]
pub(crate) fn stale_read(at: usize, len: usize, from: &'static Location<'static>) {
    STALE[0].fetch_add(1, Relaxed);
    STALE[1].fetch_add(len as u64, Relaxed);
    STALE[2].fetch_add(1, Relaxed);
    STALE[3].fetch_add(len as u64, Relaxed);
    let nth = {
        let mut stale_at = STALE_AT
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        match stale_at
            .iter_mut()
            .find(|this_stale_at| ptr::eq(this_stale_at.0, from))
        {
            Some(this_stale_at) => {
                this_stale_at.1 += 1;
                this_stale_at.2 += len as u64;
                this_stale_at.1
            }
            None => {
                stale_at.push((from, 1, len as u64));
                1
            }
        }
    };
    if nth <= SAID_EACH || nth.is_power_of_two() {
        tracing::error!(
            at = format_args!("{at:#x}"),
            len,
            reader = %from,
            nth,
            frame = crate::frame::current(),
            buffers = %taken_met(at, len),
            "title memory read inside a buffer the GPU owns: the bytes there are not what the GPU holds \
             (a reader's first 16 said, then each that doubles its count)"
        );
    }
}

/// The stale reads by reader since the start, most bytes first.
pub(crate) fn stale_readers() -> Vec<(String, u64, u64)> {
    let stale_at = STALE_AT.lock().unwrap_or_else(|error| error.into_inner());
    let mut output: Vec<(String, u64, u64)> = stale_at
        .iter()
        .map(|this_stale_at| {
            (
                this_stale_at.0.to_string(),
                this_stale_at.1,
                this_stale_at.2,
            )
        })
        .collect();
    output.sort_by(|first, second| second.2.cmp(&first.2));
    output
}

/// The console's protection bits in words.
fn words(flag_bits: u64, protect: u32) -> String {
    let mut w = Vec::new();
    w.push(match flag_bits & 3 {
        1 => "reached by the CPU only",
        2 => "reached by the GPU only",
        3 => "reached by both",
        _ => "reached by neither",
    });
    w.push(match protect & 0xff {
        1 => "CPU no access",
        2 => "CPU read-only",
        4 => "CPU read-write",
        _ => "CPU other",
    });
    for (bit, data_word) in [
        (0x400, "write-combined"),
        (0x800, "GPU no access"),
        (0x1000, "GPU read-only"),
        (0x2000, "GPU read-write"),
        (0x4000, "GPU execute"),
        (0x8000, "GPU execute-read"),
        (0x1_0000, "GPU execute-read-write"),
        (0x2_0000, "GPU coherent"),
        (0x4_0000, "GPU uncached"),
    ] {
        if protect & bit != 0 {
            w.push(data_word);
        }
    }
    w.join(", ")
}

/// Logs the counts per frame, the reservations with most bytes read first,
/// and once the whole table.
pub(crate) fn log(frames: f64) {
    let regions = REGIONS.read().unwrap_or_else(|error| error.into_inner());
    static TABLE: AtomicUsize = AtomicUsize::new(0);
    if TABLE.swap(regions.len(), Relaxed) != regions.len() {
        tracing::debug!(
            "  the title's reservations: {} (an address belongs to the smallest that holds it)",
            regions.len()
        );
        let mut everything: Vec<&Region> = regions.iter().collect();
        everything
            .sort_by_key(|this_everything| (this_everything.base, Reverse(this_everything.len)));
        for r in everything {
            tracing::debug!(
                "  reservation {:#x}+{:#x} ({:.1} MB): allocation type {:#x}, XMem flags {:#x}, protection {:#x} ({})",
                r.base,
                r.len,
                r.len as f64 / 1e6,
                r.kind,
                r.flags,
                r.protect,
                words(r.flags, r.protect),
            );
        }
    }
    let take = |atomic_u64s: &[AtomicU64; COUNTS]| -> [f64; COUNTS] {
        array::from_fn(|i| atomic_u64s[i].swap(0, Relaxed) as f64 / frames)
    };
    let mut table_rows: Vec<(String, [f64; COUNTS])> = regions
        .iter()
        .map(|region| {
            (
                format!(
                    "{:#x}+{:#x} (flags {:#x}, protection {:#x}: {})",
                    region.base,
                    region.len,
                    region.flags,
                    region.protect,
                    words(region.flags, region.protect)
                ),
                take(&region.counts),
            )
        })
        .collect();
    table_rows.push((
        "none (memory in no reservation)".to_string(),
        take(&OUTSIDE),
    ));
    table_rows.retain(|(_, c)| c.iter().any(|&item| item > 0.0));
    table_rows.sort_by(|first, second| {
        second.1[Count::AllRead as usize].total_cmp(&first.1[Count::AllRead as usize])
    });
    let sum = |total: Count| {
        table_rows
            .iter()
            .map(|(_, c)| c[total as usize])
            .sum::<f64>()
    };
    tracing::debug!(
        "  title memory by the title's reservations, per frame: {:.0} refreshes of buffers' host copies asked about {:.1} MB \
         in {:.1} ms; {:.1} MB read into those copies in {:.0} reads; {:.1} MB read for any purpose in {:.0} reads; {:.1} MB \
         compared after submissions in {:.0} ranges, {:.2} MB of it written back (bytes are split at the reservations' \
         borders; a refresh's time and a range's written-back bytes go where it starts)",
        sum(Count::Refreshes),
        sum(Count::Asked) / 1e6,
        sum(Count::RefreshUs) / 1e3,
        sum(Count::Read) / 1e6,
        sum(Count::Reads),
        sum(Count::AllRead) / 1e6,
        sum(Count::AllReads),
        sum(Count::Compared) / 1e6,
        sum(Count::Compares),
        sum(Count::WrittenBack) / 1e6,
    );
    for (name, c) in table_rows {
        let v = |total: Count| c[total as usize];
        tracing::debug!(
            "  by reservation {name}: {:.0} refreshes asked about {:.1} MB in {:.1} ms; {:.2} MB read into copies in {:.0} \
             reads; {:.2} MB read for any purpose in {:.0} reads; {:.2} MB compared in {:.0} ranges, {:.3} MB written back",
            v(Count::Refreshes),
            v(Count::Asked) / 1e6,
            v(Count::RefreshUs) / 1e3,
            v(Count::Read) / 1e6,
            v(Count::Reads),
            v(Count::AllRead) / 1e6,
            v(Count::AllReads),
            v(Count::Compared) / 1e6,
            v(Count::Compares),
            v(Count::WrittenBack) / 1e6,
        );
        let given: f64 = (0..WHYS).map(|index| c[Count::Why as usize + index]).sum();
        if v(Count::Read) > 0.0 || v(Count::AskUs) > 0.0 {
            let whys: Vec<String> = (0..WHYS)
                .filter(|&index| c[Count::Why as usize + index] > 0.0)
                .map(|index| {
                    format!(
                        "{} {:.2} MB",
                        WHY_WORDS[index],
                        c[Count::Why as usize + index] / 1e6
                    )
                })
                .collect();
            tracing::debug!(
                "    its refreshes asked what was written for {:.1} ms; read into copies because: {}; no reason given {:.2} MB",
                v(Count::AskUs) / 1e3,
                if whys.is_empty() {
                    "nothing".to_owned()
                } else {
                    whys.join(", ")
                },
                (v(Count::Read) - given).max(0.0) / 1e6,
            );
        }
        if (Count::Kept as usize..=Count::Into as usize).any(|index| c[index] > 0.0) {
            tracing::debug!(
                "    owned by the GPU: {:.0} refreshes of its host copies not made ({:.1} MB asked); {:.0} ranges shaders \
                 may write not compared ({:.1} MB); {:.1} of the title's copies done on the card between host copies \
                 ({:.2} MB); {:.3} MB written into its title memory by copies done there",
                v(Count::Kept),
                v(Count::KeptBytes) / 1e6,
                v(Count::Unbacked),
                v(Count::UnbackedBytes) / 1e6,
                v(Count::OnCard),
                v(Count::OnCardBytes) / 1e6,
                v(Count::Into) / 1e6,
            );
        }
    }
    {
        let owned: Vec<(usize, usize)> = owned_map()
            .iter()
            .filter(|(_, v)| v.1 == Owner::Pool)
            .map(|(&s, v)| (s, v.0 - s))
            .collect();
        let [copies, bytes, windows] = shadow::owned_copies();
        let refused: Vec<String> = REFUSED
            .iter()
            .zip(REFUSED_WORDS)
            .filter(|(n, _)| n.load(Relaxed) > 0)
            .map(|(n, refused_word)| format!("{} {refused_word}", n.load(Relaxed)))
            .collect();
        let [taken, taken_bytes] = taken_now();
        tracing::debug!(
            "  memory the GPU owns: {} alias pool ranges ({}) and {taken} taken buffers of the write-combined heap \
             ({:.1} MB); {copies} host copies alive in the card's memory ({:.1} MB), {windows} of them windows \
             outside buffers; since the start: {}",
            owned.len(),
            owned
                .iter()
                .map(|(b, n)| format!("{b:#x}+{n:#x}"))
                .collect::<Vec<_>>()
                .join(", "),
            taken_bytes as f64 / 1e6,
            bytes as f64 / 1e6,
            if refused.is_empty() {
                "nothing went through title memory".to_owned()
            } else {
                refused.join("; ")
            },
        );
        if ANY_TAKEN.load(Relaxed) || STALE[0].load(Relaxed) > 0 {
            let frame = [STALE[2].swap(0, Relaxed), STALE[3].swap(0, Relaxed)];
            let readers = stale_readers();
            tracing::debug!(
                "  memory the GPU owns, title memory read inside taken buffers by readers with no path to the card \
                 (stale bytes): per frame {:.1} reads, {:.3} MB; since the start {} reads, {:.2} MB; by reader: {}",
                frame[0] as f64 / frames,
                frame[1] as f64 / 1e6 / frames,
                STALE[0].load(Relaxed),
                STALE[1].load(Relaxed) as f64 / 1e6,
                if readers.is_empty() {
                    "none".to_owned()
                } else {
                    readers
                        .iter()
                        .take(12)
                        .map(|(at, n, b)| format!("{at} {n} reads {:.2} MB", *b as f64 / 1e6))
                        .collect::<Vec<_>>()
                        .join(", ")
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title places its pool at the same address again after a reset of
    /// its renderer: a new placement, though the reservation's range is
    /// held already (`crate::poolheap` lays the pool out anew for it).
    #[test]
    fn the_pool_reserved_again_at_the_same_address_is_a_new_placement() {
        // Addresses no other test has, never read or written.
        let (base, length) = (0x7100_0000_0000usize, 0x1000_0000usize);
        let (category, flag_bits, protect) = POOL;
        let earlier = pool_placements();
        own(base, length, category, flag_bits, protect, false);
        let first = pool_placements();
        own(base, length, category, flag_bits, protect, false);
        let second = pool_placements();
        assert!(
            earlier < first && first < second,
            "{earlier} {first} {second}"
        );
        assert_eq!(pool_range_of(base + 0x1000), Some((base, base + length)));
    }

    #[test]
    fn range_set_inline_and_overflow_contains_and_meets() {
        let range_set: RangeSet<2> = RangeSet::new();
        assert!(!range_set.contains(0x1000, 0x100));
        assert!(!range_set.meets(0x1000, 0x100));

        assert!(range_set.add(0x1000, 0x1000));
        // Duplicate or sub-range must be ignored.
        assert!(!range_set.add(0x1200, 0x400));
        assert_eq!(range_set.count.load(Relaxed), 1);

        assert!(range_set.contains(0x1000, 0x1000));
        assert!(range_set.contains(0x1FFF, 0));
        assert!(!range_set.contains(0x2000, 0));
        assert!(!range_set.contains(0x1800, 0x1000));
        assert!(range_set.meets(0x1800, 0x1000));
        assert!(range_set.meets(0x0800, 0x0801));
        assert!(!range_set.meets(0x0800, 0x0800));

        // Fill second inline slot and spill a third into overflow.
        assert!(range_set.add(0x4000, 0x1000));
        assert!(range_set.add(0x8000, 0x2000));
        assert_eq!(range_set.count.load(Relaxed), 3);
        assert!(!range_set.add(0x8100, 0x100));

        assert!(range_set.contains(0x4000, 0x100));
        assert!(range_set.contains(0x8000, 0x2000));
        assert!(range_set.meets(0x9FFF, 0x100));
        assert!(!range_set.meets(0xA000, 0x100));

        // Near usize::MAX must saturate cleanly without overflow.
        assert!(range_set.add(usize::MAX - 0xFF, 0x100));
        assert!(range_set.contains(usize::MAX - 0xFF, 0xFF));
        assert!(!range_set.contains(usize::MAX - 0x100, 0x100));
    }

    #[test]
    fn range_set_concurrent_publish_and_overflow_stress() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicBool;

        const ROUNDS: usize = 32;
        const WRITERS: usize = 2;
        const READERS: usize = 4;
        // Exceeds HEAP_INLINE (8) so every round crosses the inline-to-overflow boundary.
        const TOTAL: usize = HEAP_INLINE * 3;
        const STRIDE: usize = 0x10_0000;
        const LEN: usize = 0x1000;

        for _ in 0..ROUNDS {
            let range_set: RangeSet<HEAP_INLINE> = RangeSet::new();
            let published: [AtomicBool; TOTAL] = [const { AtomicBool::new(false) }; TOTAL];
            let done = AtomicBool::new(false);
            let writers_done = AtomicUsize::new(0);
            let begin = Barrier::new(WRITERS + READERS);

            let (set_ref, published_ref, done_ref, writers_done_ref, start_ref) =
                (&range_set, &published, &done, &writers_done, &begin);

            std::thread::scope(|s| {
                for index in 0..READERS {
                    s.spawn(move || {
                        let mut visited = [false; TOTAL];
                        start_ref.wait();
                        let mut items = 0usize;
                        loop {
                            let finished = done_ref.load(Acquire);
                            // Low address below all ranges catches torn `(0, end)` slot visibility.
                            assert!(!set_ref.contains(0x1000, 0x100));
                            assert!(!set_ref.meets(0x1000, 0x100));

                            for this_index in 0..TOTAL {
                                let base = (this_index + 1) * STRIDE;
                                let gap = base + LEN + 0x1000;
                                assert!(!set_ref.contains(gap, 0x100));
                                assert!(!set_ref.meets(gap, 0x100));

                                let was_published = published_ref[this_index].load(Acquire);
                                let has = set_ref.contains(base, LEN);
                                let touches = set_ref.meets(base + LEN / 2, LEN);
                                if was_published {
                                    assert!(
                                        has,
                                        "published range {this_index} missing from contains"
                                    );
                                    assert!(
                                        touches,
                                        "published range {this_index} missing from meets"
                                    );
                                }
                                if visited[this_index] {
                                    assert!(
                                        has,
                                        "previously visible range {this_index} disappeared"
                                    );
                                }
                                if has {
                                    visited[this_index] = true;
                                    // Exact boundaries must never be torn.
                                    assert!(set_ref.contains(base, 0));
                                    assert!(set_ref.contains(base + LEN - 1, 0));
                                    assert!(!set_ref.contains(base + LEN, 0));
                                    assert!(!set_ref.meets(base - 0x100, 0x100));
                                }
                            }

                            items += 1;
                            if finished && items > 2 {
                                break;
                            }
                            if (items + index).is_multiple_of(8) {
                                std::thread::yield_now();
                            }
                        }
                        assert!(visited.iter().all(|&succeeded| succeeded));
                    });
                }

                for index in 0..WRITERS {
                    s.spawn(move || {
                        start_ref.wait();
                        for this_index in (index..TOTAL).step_by(WRITERS) {
                            let base = (this_index + 1) * STRIDE;
                            assert!(set_ref.add(base, LEN));
                            // Duplicate/sub-range insert under contention must be a no-op.
                            assert!(!set_ref.add(base + 0x100, 0x200));
                            published_ref[this_index].store(true, Release);
                        }
                        if writers_done_ref.fetch_add(1, Release) + 1 == WRITERS {
                            done_ref.store(true, Release);
                        }
                    });
                }
            });

            assert_eq!(range_set.count.load(Acquire), TOTAL);
            for index in 0..TOTAL {
                let base = (index + 1) * STRIDE;
                assert!(range_set.contains(base, LEN));
                assert!(range_set.meets(base + LEN - 1, 0x100));
                assert!(!range_set.contains(base + LEN, 1));
            }
        }
    }

    #[test]
    fn untake_clears_any_taken_when_last_buffer_released() {
        let base = 0x5555_0000_0000usize;
        assert!(take(base, 0x1000));
        assert!(ANY_TAKEN.load(Acquire));
        assert!(in_taken(base, 0x1000));
        assert!(touches_taken(base + 0x800, 0x1000));
        assert!(untake(base));
        assert!(!in_taken(base, 0x1000));
        assert!(!touches_taken(base, 0x1000));
        // (Not that `ANY_TAKEN` is clear: other tests of this binary take and
        // untake buffers of their own meanwhile.)
    }

    #[test]
    fn taken_epoch_advances_on_take_and_release() {
        let base = usize::MAX - 0x40_0000;
        let mut epoch = taken_epoch();
        for begin in [base, base + 0x2000, base + 0x1000] {
            assert!(take(begin, 0x100));
            assert_ne!(taken_epoch(), epoch);
            epoch = taken_epoch();
        }
        for begin in [base + 0x1000, base, base + 0x2000] {
            assert!(untake(begin));
            assert_ne!(taken_epoch(), epoch);
            epoch = taken_epoch();
        }
    }

    #[test]
    fn taken_gap_matches_between_seqlock_and_map_and_skips_pool_ranges() {
        let mut mapping = BTreeMap::new();
        mapping.insert(0x1000, (0x1800, Owner::Pool));
        mapping.insert(0x2000, (0x3000, Owner::Taken));
        mapping.insert(0x3200, (0x3800, Owner::Pool));
        mapping.insert(0x4000, (0x5000, Owner::Taken));
        let snapshot = RangeSnapshot::<SNAPSHOT_CAP>::new();
        publish_owned(&snapshot, &mapping);

        let check = |address: usize, length: usize, expected: Option<(usize, usize)>| {
            let finish = address.saturating_add(length.max(1));
            assert_eq!(
                taken_gap_in_map(&mapping, address, finish),
                expected,
                "map ({address:#x}, {length:#x})"
            );
            let fast = snapshot
                .read(|slots| taken_gap_in_slots(slots, address, finish))
                .expect("snapshot");
            assert_eq!(fast, expected, "fast ({address:#x}, {length:#x})");
        };

        // Pool ranges do not bound taken gaps.
        check(0x1000, 0x800, Some((0, 0x2000)));
        check(0x3000, 0x1000, Some((0x3000, 0x4000)));
        check(0x5000, 0x1000, Some((0x5000, usize::MAX)));
        // Exact boundary and overlap checks.
        check(0x2000, 0, None);
        check(0x2000, 1, None);
        check(0x2FFF, 1, None);
        check(0x1FFF, 2, None);
        check(0x2FFF, 0x1001, None);
        check(0x3FFF, 1, Some((0x3000, 0x4000)));
        check(0x3FFF, 2, None);
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_range_set_vs_rwlock() {
        use std::time::Instant;

        let spans = [
            (0x1_0000_0000usize, 0x4000_0000usize),
            (0x2_0000_0000usize, 0x4000_0000usize),
            (0x3_0000_0000usize, 0x4000_0000usize),
            (0x4_0000_0000usize, 0x4000_0000usize),
        ];
        let rw_lock: RwLock<Vec<(usize, usize)>> = RwLock::new(spans.to_vec());
        let range_set: RangeSet<HEAP_INLINE> = RangeSet::new();
        for &(item, this_item) in &spans {
            range_set.add(item, this_item);
        }

        let probes = [
            (0x1_1234_0000usize, 0x1000usize),
            (0x4_2000_0000usize, 0x4000usize),
            (0x9_0000_0000usize, 0x1000usize),
            (0x3_3FFF_F000usize, 0x1000usize),
        ];
        let threads = 8usize;
        let iters = 1_000_000usize;

        let t0 = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let mut hits = 0usize;
                    for index in 0..iters {
                        let (location, length) = probes[index & 3];
                        let finish = location.saturating_add(length.max(1));
                        let succeeded = rw_lock.read().unwrap().iter().any(|&(item, this_item)| {
                            item <= location && finish <= item + this_item
                        });
                        hits += usize::from(succeeded);
                    }
                    std::hint::black_box(hits);
                });
            }
        });
        let old_dt = t0.elapsed();

        let t1 = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let mut hits = 0usize;
                    for index in 0..iters {
                        let (location, length) = probes[index & 3];
                        hits += usize::from(range_set.contains(location, length));
                    }
                    std::hint::black_box(hits);
                });
            }
        });
        let new_dt = t1.elapsed();

        eprintln!(
            "8T x {iters} queries (4 committed heaps): old(RwLock)={:.2} ms -> new(RangeSet)={:.2} ms, speedup={:.2}x",
            old_dt.as_secs_f64() * 1e3,
            new_dt.as_secs_f64() * 1e3,
            old_dt.as_secs_f64() / new_dt.as_secs_f64(),
        );
    }
}
