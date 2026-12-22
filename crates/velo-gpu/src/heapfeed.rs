//! The title's graphics heap as one buffer in the card's memory, fed from
//! title memory at the moments the title states a range of it written.
//!
//! Title memory stays what the title reads and writes. The heap's title
//! buffer (the title's resource over its transient pool, frame heaps and
//! pools) gets one buffer in the card's memory, which shaders bind and
//! which is the layer's only copy of it (`crate::shadow`, the fed heap).
//! Its whole range goes up once when it is made ([`fill`]). After that the
//! title-side hooks call [`written`] with each range the title announces:
//! the bytes are taken from title memory into upload memory at once, on the
//! caller's thread, and a copy of them into the card buffer is queued.
//! Ahead of every host submission the copies queued so far go to the copy
//! queue (`crate::host`, `Host::copy_send`), and the submission's queue
//! waits for them (`Host::behind_copies`). Nothing comes back from the card
//! and nothing is compared: the card's own writes live in the card buffer
//! alone, and the ranges the card alone writes (the title's frame heaps 4
//! and 5, [`cards_own`]) are never a copy's destination.
//!
//! The feed knows nothing of the title's structures: the hooks turn the
//! title's calls into byte ranges.
//!
//! The feed's lock protects what the feed holds; upload memory is made with
//! no lock held, since every submission takes the lock, and the range it
//! was made for is worked out again under the lock before it is cut
//! (`Feed`).
//!
//! Diagnostics builds, `VELO_HEAP_CHECK=1`: the feed keeps a model in
//! the PC's memory of every byte it queued, the first fill's included, and
//! at each flip ([`flipped`]) compares title memory with it over the heap's
//! range but the transient pool ([`transient_pool`]), whose pages of
//! contexts still recording differ rightly. A difference is a CPU write no
//! announcement carried; one in the card's own ranges is a CPU write where
//! the design has the CPU write nothing. And at each list's submission
//! ([`Reads`]) it compares title memory with the model over the ranges of
//! the heap the list's binds read, the transient pool's included: a
//! difference there is bytes a list is sent to read that had not gone up
//! as they are, announced after the list or written after their
//! announcement.
//!
//! Such a difference is one of three things, which the submission alone
//! cannot tell apart: bytes the title wrote for the list's frame and
//! announced only after the submission (the card is stale for the list);
//! bytes inside a wide view that no shader of the list reads; bytes the
//! title already wrote for a later frame, or a list submitted late (a part
//! a queue held behind a wait). So each differing range is said with the
//! list's host queue, whether it is a released part, how many frame-heap
//! flips lie between the recording of its binds and its submission, the
//! program whose bind asked and the runs of differing bytes in it (where in
//! a view they lie); and it is followed ([`Follow`]) to the announcements
//! that cover its runs afterwards: which announcement, before the list's
//! flight landed or by which flip, and whether it carried the bytes the
//! list was sent beside, or never within [`FOLLOW_FLIPS`] flips.

use crate::cardzones;
use crate::heapahead;
use crate::host;
use crate::host::Host;
use crate::inplace;
use crate::inplace::Mode;
use crate::safecopy;
use crate::titleviews;
use std::array;
use std::cell::Cell;
use std::cell::UnsafeCell;
use std::hint;
use std::mem;
use std::ops;
use std::ptr;
use std::slice;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{CopyClass, CopyUp};
use crate::shadow::Shadow;
use crate::staging::{Made, Piece, Staging, Want};

mod fastcopy;
mod keep;
pub(crate) use keep::keep as keep_upload;

/// Whether enqueue announcements are batched for [`written_all`]: `VELO_HEAPFEED_FAST_COPY` on and
/// `VELO_HEAPFEED_FAST_COPY_THREADS` above zero.
pub fn fast_copy_on() -> bool {
    fastcopy::on() && fastcopy::shared().has_helpers()
}

/// What the title's announcement was (for the counts only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A cache write-back of cached heap memory.
    WriteBack,
    /// The frame heaps' flip: what was allocated after the write-back job.
    Flip,
    /// A transient page released.
    TransientRelease,
    /// A kept transient page at a kick, up to its cursor.
    TransientKick,
    /// A transient page its context retired and still holds, at the enqueue
    /// of lists that read it.
    TransientRetired,
    /// The material constants pool.
    Material,
    /// The record pool.
    RecordPool,
    /// The instance lists a view's finish job fills (frame heap 5).
    InstanceLists,
    /// A write of the layer's own into title memory ([`layer_wrote`]).
    Layer,
}

#[cfg(feature = "diagnostics")]
impl Event {
    /// The announcement in words, for the check's lines.
    fn words(self) -> &'static str {
        match self {
            Event::WriteBack => "a cache write-back",
            Event::Flip => "the frame heaps' flip",
            Event::TransientRelease => "a transient release",
            Event::TransientKick => "a transient kick",
            Event::TransientRetired => "a retired transient page at an enqueue",
            Event::Material => "the material constants",
            Event::RecordPool => "the record pool",
            Event::InstanceLists => "a view's instance lists",
            Event::Layer => "a write of ours",
        }
    }
}

/// How many [`Event`]s there are.
const EVENTS: usize = 9;

/// Whether the title-side hooks are all in ([`hooked`]).
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Whether the heap is not fed: said once, at the first ask for its title
/// buffer that finds it cannot be ([`feeding`], [`refused`]).
static NOT_FED: AtomicBool = AtomicBool::new(false);

/// The title-side hooks are all in: announcements will come. Without this
/// the heap is not fed.
pub fn hooked() {
    HOOKED.store(true, Ordering::Relaxed);
}

/// Whether the heap is fed here (or is to be, once its title buffer is
/// asked for): otherwise a hook has nothing to tell.
pub fn on() -> bool {
    HOOKED.load(Ordering::Relaxed) && !NOT_FED.load(Ordering::Acquire)
}

/// A title buffer `[start, start + len)` of the graphics heap is asked for
/// a copy (`crate::shadow`): whether the heap is fed. Says once why not.
pub(crate) fn feeding(begin: u64, length: u64) -> bool {
    if NOT_FED.load(Ordering::Acquire) {
        return false;
    }
    if made() {
        return true;
    }
    if !HOOKED.load(Ordering::Relaxed) {
        refused(
            begin,
            length,
            "the heap events' hooks, the title's statements that a range of the heap is written, are not all in \
             for this build (`apps/velo` `heap_events`)",
        );
        return false;
    }
    if !titleviews::shown(begin as usize, length as usize) {
        refused(
            begin,
            length,
            "the runtime's views do not show all of its memory",
        );
        return false;
    }
    true
}

/// The heap is not fed from now on, for `why`: each title buffer in it has
/// a host copy of its own, as other title memory (said once).
pub(crate) fn refused(start: u64, len: u64, why: &str) {
    if !NOT_FED.swap(true, Ordering::AcqRel) {
        tracing::warn!(
            "the title's graphics heap {start:#x}+{len:#x} is not fed, its buffers have host copies of their own: {why}"
        );
    }
}

/// Whether the card buffer is made ([`fill`]).
pub(crate) fn made() -> bool {
    RANGE[1].load(Ordering::Acquire) != 0
}

/// A title buffer `[start, start + len)` of the graphics heap that the fed
/// heap does not hold has a host copy of its own beside it (said once: the
/// heap has one title buffer over all of it, and that is what is fed).
pub(crate) fn beside(start: u64, len: u64) {
    static SAID: Once = Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            "the title's graphics heap: a title buffer {start:#x}+{len:#x} outside the fed heap's range has a host copy of its own (said once)"
        )
    });
}

/// A named part of the heap's title memory, `[from, to)`, for the check's
/// report ([`regions`]).
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub name: &'static str,
    pub from: usize,
    pub to: usize,
}

/// A copy queued: `len` bytes from `offset` of upload buffer `buffer` (cut
/// from arena `arena`, `crate::staging::Piece`), to offset `at` of the card
/// buffer.
pub(crate) struct Queued {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) arena: Option<usize>,
    pub(crate) at: u64,
    pub(crate) len: u64,
    pub(crate) inplace: bool,
    /// Whether this entry owns a standalone staging count in its arena (false
    /// for slices cut from an announcing thread's 64 KiB [`Tail`] chunk, which
    /// is released once via [`Feed::chunks`]).
    counted: bool,
}

/// Upload memory an announcing thread takes at once for its next copies
/// ([`Tail`]): one cut of the arena for many small announcements.
const CHUNK: u64 = 64 << 10;
/// An announcement of more than this is a piece of its own.
const CHUNK_PIECE_MOST: u64 = 16 << 10;
/// A thread's announcement that begins this many bytes or fewer behind the
/// end of its last one joins that one's copy, the bytes between taken from
/// title memory too ([`gap_most`]).
const GAP_MOST: u64 = 4096;
/// Copies queued after a thread's last one that are looked at for a join
/// ([`joins`]); with more, the announcement is a copy of its own.
const LOOK_BACK: usize = 64;

/// `VELO_OPT_FEED_MERGE=1`: opt-in 4 KiB per-thread gap coalescing on the
/// staged fed-heap fallback path (default OFF: bridging unannounced gaps can
/// copy stale or next-frame CPU memory over earlier snapshots; contiguous
/// `gap == 0` merging stays active).
fn opt_feed_merge() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("VELO_OPT_FEED_MERGE")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("1" | "true" | "on" | "yes")
        )
    })
}

fn gap_most() -> u64 {
    if opt_feed_merge() { GAP_MOST } else { 0 }
}

/// Whether an announcement of `[at, at + len)` (offsets in the card buffer)
/// joins the copy of `[last.0, last.0 + last.1)` its thread queued last.
fn joins(
    latest: (u64, u64),
    mut later: impl ExactSizeIterator<Item = (u64, u64)>,
    location: u64,
    length: u64,
    gap: u64,
) -> Option<u64> {
    let finish = latest.0 + latest.1;
    if location < finish || location - finish > gap || later.len() > LOOK_BACK {
        return None;
    }
    let destination = location + length;
    later
        .all(|(a, n)| a >= destination || a + n <= finish)
        .then_some(location - finish)
}

#[derive(Clone, Copy)]
struct QueuedTake {
    src: usize,
    dst: *mut u8,
    len: usize,
    gap: usize,
}

impl QueuedTake {
    #[inline]
    fn run(self) {
        if self.gap == 0 {
            take(self.src, self.dst, self.len);
            return;
        }
        if safecopy::copy_known(self.src as *const u8, self.dst, self.len) {
            return;
        }
        take(self.src, self.dst, self.gap);
        // SAFETY: inside the `len` bytes of upload memory.
        take(
            self.src + self.gap,
            unsafe { self.dst.add(self.gap) },
            self.len - self.gap,
        );
    }
}

struct Tail {
    generation: u64,
    arena: usize,
    offset: u64,
    data: *mut u8,
    len: u64,
    used: u64,
    entry: Option<usize>,
}

thread_local! {
    static TAIL: std::cell::RefCell<Tail> = const {
        std::cell::RefCell::new(Tail {
            generation: u64::MAX,
            arena: 0,
            offset: 0,
            data: std::ptr::null_mut(),
            len: 0,
            used: 0,
            entry: None,
        })
    };
}

/// The card buffer and what it is of.
struct Heap {
    /// Title memory `[start, end)`: the heap's title buffer.
    start: usize,
    end: usize,
    /// Its copy, the fed heap (`Shadow::fed`), which holds the card buffer.
    shadow: Arc<Shadow>,
    /// Persistently mapped ReBAR `GPU_UPLOAD` VRAM pointer (`0` when `DEFAULT`).
    mapped: usize,
}

/// What the feed holds, under one lock: an announcement takes its bytes and
/// queues its copy under it, so the copies are queued in the order the
/// bytes were taken, whatever threads announce.
///
/// The lock protects what the feed holds; the host's calls that make memory
/// (upload memory, `crate::staging`) are made with no lock held, since every
/// submission takes this lock ([`send`]). Where a range needs upload memory
/// not yet made, the announcement lets the lock go, has it made, takes the
/// lock again and goes on from that range ([`written`], [`fill`]).
struct Feed {
    heap: Option<Heap>,
    queued: Vec<Queued>,
    /// Arenas backing per-thread [`Tail`] chunks cut since the last drain.
    chunks: Vec<usize>,
    /// Generation incremented on each queue drain to invalidate thread [`Tail`]s.
    generation: u64,
    staging: Staging,
    /// The ranges the card alone writes, `[from, to)`, sorted and apart
    /// ([`cards_own`]).
    cards_own: Vec<(usize, usize)>,
    /// The heap's named parts ([`regions`]), for the check's report.
    #[cfg(feature = "diagnostics")]
    regions: Vec<Region>,
    /// With the check ([`check_on`]): the heap's bytes as the feed queued
    /// them, from the heap's start.
    #[cfg(feature = "diagnostics")]
    model: Option<Vec<u8>>,
    /// With the check: the differing ranges of lists' reads being followed
    /// to the announcements that cover them.
    #[cfg(feature = "diagnostics")]
    follow: Follow,
}

static FEED: Mutex<Feed> = Mutex::new(Feed {
    heap: None,
    queued: Vec::new(),
    chunks: Vec::new(),
    generation: 0,
    staging: Staging::new("upload memory of the fed graphics heap", uploads_made),
    cards_own: Vec::new(),
    #[cfg(feature = "diagnostics")]
    regions: Vec::new(),
    #[cfg(feature = "diagnostics")]
    model: None,
    #[cfg(feature = "diagnostics")]
    follow: Follow::new(),
});

/// Two-slot epoch flipped on drain (`SeqCst`) so ReBAR direct `written()` copies
/// and non-ReBAR staging copies run in parallel outside `FEED` while drains wait
/// only for copies from the drained epoch.
static EPOCH: AtomicUsize = AtomicUsize::new(0);
/// Generation bumped whenever [`cards_own`] updates so lock-free ReBAR writers
/// refresh their thread-local `CARDS_HERE` snapshot only once per frame flip.
static CARDS_GEN: AtomicU64 = AtomicU64::new(0);
static CARDS_SNAP: Mutex<Option<Arc<[(usize, usize)]>>> = Mutex::new(None);

thread_local! {
    static CARDS_HERE: std::cell::RefCell<(u64, Arc<[(usize, usize)]>)> =
        std::cell::RefCell::new((0, Arc::from([] as [(usize, usize); 0])));
}

/// `VELO_HEAPFEED_SHARD_INFLIGHT`: 16-shard cache-line-padded `IN_FLIGHT` epoch
/// counters + zero-`Arc::clone` `with_cards_own_here` on the ReBAR `written()`
/// fast path (eliminates 4 shared-cache-line `lock xadd`s/write across 8 workers).
/// Default ON; set `=0` to fall back to the single-line `IN_FLIGHT` + `Arc::clone`.
#[inline]
fn shard_inflight_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&enabled) = ON.get() {
        return enabled;
    }
    shard_inflight_on_init(&ON)
}

#[cold]
#[inline(never)]
fn shard_inflight_on_init(cell: &OnceLock<bool>) -> bool {
    *cell.get_or_init(|| {
        !matches!(
            std::env::var("VELO_HEAPFEED_SHARD_INFLIGHT")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

/// Calls `f` with this thread's cached snapshot of [`cards_own`] without taking
/// `FEED` and without cloning/dropping the shared `Arc` refcount cache line.
#[inline]
fn with_cards_own_here<R>(callback: impl FnOnce(&[(usize, usize)]) -> R) -> R {
    let generation = CARDS_GEN.load(Ordering::Acquire);
    CARDS_HERE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.0 != generation {
            let snapshot = CARDS_SNAP
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
                .unwrap_or_else(|| Arc::from([] as [(usize, usize); 0]));
            *slot = (generation, snapshot);
        }
        callback(&slot.1)
    })
}

/// Returns this thread's cached snapshot of [`cards_own`] without taking `FEED`.
#[inline]
fn cards_own_here() -> Arc<[(usize, usize)]> {
    let generation = CARDS_GEN.load(Ordering::Acquire);
    CARDS_HERE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.0 != generation {
            let snapshot = CARDS_SNAP
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
                .unwrap_or_else(|| Arc::from([] as [(usize, usize); 0]));
            *slot = (generation, snapshot);
        }
        Arc::clone(&slot.1)
    })
}

/// Non-zero when the fed graphics heap is backed by persistently mapped ReBAR
/// `D3D12_HEAP_TYPE_GPU_UPLOAD` VRAM (`Shadow::fed_mapped`). Set once in [`fill`].
static MAPPED_BASE: AtomicUsize = AtomicUsize::new(0);
/// Set whenever a direct ReBAR BAR1 write has been issued since the last drain
/// so `Host::submit` waits for in-flight direct writes and flushes WC buffers.
static DIRECT_DIRTY: AtomicBool = AtomicBool::new(false);

/// Serializes draining + epoch-wait in `take_for_send`/`send` without ever
/// blocking `written()`.
static DRAIN_LOCK: Mutex<()> = Mutex::new(());

/// Per-epoch count of `written()` calls currently executing `take()` outside
/// `FEED` (unsharded fallback when `VELO_HEAPFEED_SHARD_INFLIGHT=0`).
static IN_FLIGHT: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// 16 cache-line-padded per-thread shards of `IN_FLIGHT` so 8 concurrent
/// subrender workers each update an L1-exclusive cache line with zero MESI bounce.
const IN_FLIGHT_SHARDS: usize = 16;

#[repr(align(128))]
struct InFlightShard([AtomicUsize; 2]);

static SHARD_IN_FLIGHT: [InFlightShard; IN_FLIGHT_SHARDS] =
    [const { InFlightShard([const { AtomicUsize::new(0) }; 2]) }; IN_FLIGHT_SHARDS];
static NEXT_IN_FLIGHT_SHARD: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn my_inflight_shard() -> usize {
    thread_local! {
        static IDX: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    }
    IDX.try_with(|c| {
        let get_result = c.get();
        if get_result != usize::MAX {
            get_result
        } else {
            let assigned =
                NEXT_IN_FLIGHT_SHARD.fetch_add(1, Ordering::Relaxed) & (IN_FLIGHT_SHARDS - 1);
            c.set(assigned);
            assigned
        }
    })
    .unwrap_or(0)
}

static WAIT_MTX: Mutex<()> = Mutex::new(());
static WAIT_CV: Condvar = Condvar::new();
static WAITERS: AtomicUsize = AtomicUsize::new(0);

struct InFlightGuard {
    slot: usize,
    shard: usize, // `usize::MAX` => unsharded `IN_FLIGHT[slot]`
}

impl InFlightGuard {
    #[inline]
    fn enter(slot: usize) -> Self {
        if shard_inflight_on() {
            Self::enter_with_shard(slot, my_inflight_shard())
        } else {
            IN_FLIGHT[slot].fetch_add(1, Ordering::SeqCst);
            Self {
                slot,
                shard: usize::MAX,
            }
        }
    }

    /// Enters the epoch using an explicit shard index (zero TLS access, safe
    /// during thread-exit `Drop`).
    #[inline]
    fn enter_with_shard(slot: usize, shard: usize) -> Self {
        // `SeqCst` pairs with `EPOCH.fetch_xor(1, SeqCst)` and `wait_in_flight`'s
        // `SeqCst` load for the lock-free ReBAR Dekker handoff.
        if shard_inflight_on() {
            let shard = shard & (IN_FLIGHT_SHARDS - 1);
            SHARD_IN_FLIGHT[shard].0[slot].fetch_add(1, Ordering::SeqCst);
            Self { slot, shard }
        } else {
            IN_FLIGHT[slot].fetch_add(1, Ordering::SeqCst);
            Self {
                slot,
                shard: usize::MAX,
            }
        }
    }
}

impl Drop for InFlightGuard {
    #[inline]
    fn drop(&mut self) {
        // `SeqCst` pairs with `WAITERS.fetch_add(1, SeqCst)` in `wait_in_flight`
        // so a waking thread can never miss a sleeping waiter.
        let previous = if self.shard != usize::MAX {
            SHARD_IN_FLIGHT[self.shard].0[self.slot].fetch_sub(1, Ordering::SeqCst)
        } else {
            IN_FLIGHT[self.slot].fetch_sub(1, Ordering::SeqCst)
        };
        if previous == 1 && WAITERS.load(Ordering::SeqCst) != 0 {
            let _g = WAIT_MTX.lock().unwrap_or_else(|error| error.into_inner());
            WAIT_CV.notify_all();
        }
    }
}

#[inline]
fn enter_epoch() -> InFlightGuard {
    loop {
        let slot = EPOCH.load(Ordering::Acquire) & 1;
        let enter_result = InFlightGuard::enter(slot);
        if (EPOCH.load(Ordering::SeqCst) & 1) == slot {
            return enter_result;
        }
        drop(enter_result);
    }
}

#[inline]
fn enter_epoch_with_shard(shard: usize) -> InFlightGuard {
    loop {
        let slot = EPOCH.load(Ordering::Acquire) & 1;
        let enter_with_shard_result = InFlightGuard::enter_with_shard(slot, shard);
        if (EPOCH.load(Ordering::SeqCst) & 1) == slot {
            return enter_with_shard_result;
        }
        drop(enter_with_shard_result);
    }
}

#[inline]
fn any_in_flight(slot: usize) -> bool {
    if shard_inflight_on() {
        SHARD_IN_FLIGHT
            .iter()
            .any(|shard_in_flight| shard_in_flight.0[slot].load(Ordering::SeqCst) != 0)
    } else {
        IN_FLIGHT[slot].load(Ordering::SeqCst) != 0
    }
}

#[inline]
fn any_in_flight_either() -> bool {
    if shard_inflight_on() {
        SHARD_IN_FLIGHT.iter().any(|shard_in_flight| {
            shard_in_flight.0[0].load(Ordering::Acquire) != 0
                || shard_in_flight.0[1].load(Ordering::Acquire) != 0
        })
    } else {
        IN_FLIGHT[0].load(Ordering::Acquire) != 0 || IN_FLIGHT[1].load(Ordering::Acquire) != 0
    }
}

/// `VELO_HEAPFEED_COALESCE=0` disables the per-thread `<256 B` ReBAR write
/// coalescing ring (default ON).
#[inline]
fn coalesce_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&enabled) = ON.get() {
        return enabled;
    }
    coalesce_on_init(&ON)
}

#[cold]
#[inline(never)]
fn coalesce_on_init(cell: &OnceLock<bool>) -> bool {
    *cell.get_or_init(|| {
        !matches!(
            std::env::var("VELO_HEAPFEED_COALESCE")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

/// Writes strictly smaller than this (`<256 B`) are buffered in the thread's
/// 16 KiB WB coalesce ring instead of triggering two `SeqCst` WC-buffer flushes
/// per call; writes `>=256 B` bypass directly to ReBAR VRAM.
const COALESCE_MAX: usize = 256;
/// Byte capacity of each thread's WB coalesce ring (16 KiB).
const COALESCE_CAP: usize = 16 * 1024;
/// Maximum disjoint runs buffered per slot before flushing under one epoch.
const COALESCE_MAX_RUNS: usize = 64;
/// Maximum 4 KiB page-ownership buckets tracked per slot (each `<256 B` write
/// touches at most 2 pages -> 64 runs <= 128 pages).
const COALESCE_MAX_PAGES: usize = 128;
/// Maximum concurrently registered writer slots (fits in one `AtomicU64` mask).
const MAX_COALESCE_SLOTS: usize = 64;
const NO_COALESCE_SLOT: usize = usize::MAX;
/// 4 KiB page-ownership hash directory (`1..=64` => `slot + 1`, `0` => unowned).
const PAGE_BUCKETS: usize = 32768;
const PAGE_SHIFT: usize = 12;

#[inline]
fn hash_page(page: usize) -> usize {
    // 64-bit Fibonacci multiply spreads adjacent 4 KiB pages across distinct
    // 64-byte cache lines of `PAGE_OWNER` to prevent false sharing.
    ((page as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 49) as usize
}

#[inline]
fn page_bucket(vram_off: usize) -> usize {
    hash_page(vram_off >> PAGE_SHIFT)
}

/// Per-slot lightweight mutex: 2 inline uncontended CAS instructions on an
/// L1-exclusive cache line, falling back to `Mutex`/`Condvar` (zero spin
/// starvation on Windows) when a remote flusher collides with the owner thread.
struct SlotLock {
    state: AtomicU32, // 0 = unlocked, 1 = locked, 2 = locked with waiters
    mtx: Mutex<()>,
    cv: Condvar,
}

impl SlotLock {
    const fn new() -> Self {
        Self {
            state: AtomicU32::new(0),
            mtx: Mutex::new(()),
            cv: Condvar::new(),
        }
    }

    #[inline]
    fn lock(&self) {
        if self
            .state
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            self.lock_slow();
        }
    }

    #[inline]
    fn unlock(&self) {
        if self
            .state
            .compare_exchange(1, 0, Ordering::Release, Ordering::Relaxed)
            .is_err()
        {
            self.unlock_slow();
        }
    }

    #[cold]
    #[inline(never)]
    fn lock_slow(&self) {
        for _ in 0..32 {
            hint::spin_loop();
            if self
                .state
                .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return;
            }
        }
        let mut this_mtx = self.mtx.lock().unwrap_or_else(|error| error.into_inner());
        loop {
            match self
                .state
                .compare_exchange(0, 2, Ordering::Acquire, Ordering::Relaxed)
            {
                Ok(_) => return,
                Err(1) => {
                    if self
                        .state
                        .compare_exchange(1, 2, Ordering::Relaxed, Ordering::Relaxed)
                        .is_err()
                    {
                        continue;
                    }
                }
                Err(2) => {}
                Err(_) => continue,
            }
            this_mtx = self
                .cv
                .wait(this_mtx)
                .unwrap_or_else(|error| error.into_inner());
        }
    }

    #[cold]
    #[inline(never)]
    fn unlock_slow(&self) {
        let _g = self.mtx.lock().unwrap_or_else(|error| error.into_inner());
        self.state.store(0, Ordering::Release);
        self.cv.notify_all();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CoalesceRun {
    vram_off: usize,
    buf_off: u16,
    len: u16,
}

impl CoalesceRun {
    const EMPTY: Self = Self {
        vram_off: 0,
        buf_off: 0,
        len: 0,
    };
}

struct CoalesceBuf {
    mapped_base: usize,
    heap_start: usize,
    heap_stop: usize,
    data_used: usize,
    run_count: usize,
    owned_pages_len: usize,
    runs: [CoalesceRun; COALESCE_MAX_RUNS],
    owned_pages: [u16; COALESCE_MAX_PAGES],
    data: [u8; COALESCE_CAP],
}

impl CoalesceBuf {
    const fn new() -> Self {
        Self {
            mapped_base: 0,
            heap_start: 0,
            heap_stop: 0,
            data_used: 0,
            run_count: 0,
            owned_pages_len: 0,
            runs: [CoalesceRun::EMPTY; COALESCE_MAX_RUNS],
            owned_pages: [0; COALESCE_MAX_PAGES],
            data: [0; COALESCE_CAP],
        }
    }

    #[inline]
    fn can_fit_data(&self, vram_off: usize, number: usize) -> bool {
        if self.run_count == 0 {
            return number <= COALESCE_CAP;
        }
        let latest = self.runs[self.run_count - 1];
        let l_start = latest.vram_off;
        let l_end = l_start + latest.len as usize;
        if vram_off == l_end {
            return self.data_used + number <= COALESCE_CAP;
        }
        if vram_off >= l_start && vram_off < l_end {
            let relative = vram_off - l_start;
            let extra = (relative + number).saturating_sub(latest.len as usize);
            return self.data_used + extra <= COALESCE_CAP;
        }
        self.run_count < COALESCE_MAX_RUNS && self.data_used + number <= COALESCE_CAP
    }

    #[inline]
    fn can_fit(
        &self,
        vram_off: usize,
        number: usize,
        p0: usize,
        p1: usize,
        my_thread_id: u8,
    ) -> bool {
        let new_pages = usize::from(PAGE_OWNER[p0].load(Ordering::Relaxed) != my_thread_id)
            + usize::from(p1 != p0 && PAGE_OWNER[p1].load(Ordering::Relaxed) != my_thread_id);
        if self.owned_pages_len + new_pages > COALESCE_MAX_PAGES {
            return false;
        }
        self.can_fit_data(vram_off, number)
    }

    #[inline]
    fn record_owned_page(&mut self, bucket: u16) {
        debug_assert!(self.owned_pages_len < COALESCE_MAX_PAGES);
        self.owned_pages[self.owned_pages_len] = bucket;
        self.owned_pages_len += 1;
    }

    #[inline]
    fn release_owned_pages(&mut self, my_thread_id: u8) {
        for index in 0..self.owned_pages_len {
            let bucket = self.owned_pages[index] as usize;
            debug_assert_eq!(PAGE_OWNER[bucket].load(Ordering::Relaxed), my_thread_id);
            PAGE_OWNER[bucket].store(0, Ordering::Release);
        }
        self.owned_pages_len = 0;
    }

    /// Inserts `n` bytes for `vram_off` using `write_into(dst, n)` after
    /// `can_fit_data(vram_off, n)` returned `true`. Contiguous forward writes
    /// and contained/forward-extending overlaps merge directly into `last`;
    /// backward overlaps and disjoint gaps append a new FIFO run (never
    /// bridging unannounced gap bytes).
    #[inline]
    fn insert_with(
        &mut self,
        vram_off: usize,
        number: usize,
        write_into: impl FnOnce(*mut u8, usize),
    ) {
        debug_assert!(number > 0 && number <= COALESCE_CAP);
        if self.run_count > 0 {
            let latest = &mut self.runs[self.run_count - 1];
            let l_start = latest.vram_off;
            let l_end = l_start + latest.len as usize;
            if vram_off == l_end {
                debug_assert!(self.data_used + number <= COALESCE_CAP);
                // SAFETY: `self.data_used + n <= COALESCE_CAP`.
                let target = unsafe { self.data.as_mut_ptr().add(self.data_used) };
                write_into(target, number);
                latest.len += number as u16;
                self.data_used += number;
                return;
            }
            if vram_off >= l_start && vram_off < l_end {
                let relative = vram_off - l_start;
                let extra = (relative + number).saturating_sub(latest.len as usize);
                let target_off = latest.buf_off as usize + relative;
                debug_assert!(
                    target_off + number <= COALESCE_CAP && self.data_used + extra <= COALESCE_CAP
                );
                // SAFETY: `dst_off + n <= COALESCE_CAP`.
                let target = unsafe { self.data.as_mut_ptr().add(target_off) };
                write_into(target, number);
                latest.len += extra as u16;
                self.data_used += extra;
                return;
            }
        }
        debug_assert!(
            self.run_count < COALESCE_MAX_RUNS && self.data_used + number <= COALESCE_CAP
        );
        let buffer_off = self.data_used;
        // SAFETY: `buf_off + n <= COALESCE_CAP`.
        let target = unsafe { self.data.as_mut_ptr().add(buffer_off) };
        write_into(target, number);
        self.runs[self.run_count] = CoalesceRun {
            vram_off,
            buf_off: buffer_off as u16,
            len: number as u16,
        };
        self.run_count += 1;
        self.data_used += number;
    }

    #[inline]
    fn drain_runs(&mut self, mut emit: impl FnMut(usize, &[u8])) {
        for index in 0..self.run_count {
            let run = self.runs[index];
            let off = run.buf_off as usize;
            let length = run.len as usize;
            emit(run.vram_off, &self.data[off..off + length]);
        }
        self.run_count = 0;
        self.data_used = 0;
    }
}

#[repr(align(128))]
struct CoalesceSlot {
    lock: SlotLock,
    inner: UnsafeCell<CoalesceBuf>,
}

// SAFETY: `inner` is exclusively accessed while `self.lock` is held.
unsafe impl Sync for CoalesceSlot {}

impl CoalesceSlot {
    const fn new() -> Self {
        Self {
            lock: SlotLock::new(),
            inner: UnsafeCell::new(CoalesceBuf::new()),
        }
    }

    #[inline]
    fn lock(&self) -> CoalesceSlotGuard<'_> {
        self.lock.lock();
        CoalesceSlotGuard { slot: self }
    }
}

struct CoalesceSlotGuard<'a> {
    slot: &'a CoalesceSlot,
}

impl ops::Deref for CoalesceSlotGuard<'_> {
    type Target = CoalesceBuf;
    #[inline]
    fn deref(&self) -> &Self::Target {
        // SAFETY: `self.slot.lock` is held exclusively by this guard.
        unsafe { &*self.slot.inner.get() }
    }
}

impl ops::DerefMut for CoalesceSlotGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: `self.slot.lock` is held exclusively by this guard.
        unsafe { &mut *self.slot.inner.get() }
    }
}

impl Drop for CoalesceSlotGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.slot.lock.unlock();
    }
}

static COALESCE_SLOTS: [CoalesceSlot; MAX_COALESCE_SLOTS] =
    [const { CoalesceSlot::new() }; MAX_COALESCE_SLOTS];
/// Bitmask of live threads that own a slot in `COALESCE_SLOTS`.
static SLOT_ALLOCATED: AtomicU64 = AtomicU64::new(0);
/// Bitmask of slots in `COALESCE_SLOTS` that currently hold buffered writes.
/// Bit `k` is set/cleared strictly while holding `COALESCE_SLOTS[k].lock`.
static COALESCE_PENDING: AtomicU64 = AtomicU64::new(0);
/// 4 KiB page-ownership directory: `0` => unowned, `1..=64` => `slot_idx + 1`.
static PAGE_OWNER: [AtomicU8; PAGE_BUCKETS] = [const { AtomicU8::new(0) }; PAGE_BUCKETS];

#[cfg(test)]
static COALESCE_FLUSHES: AtomicU64 = AtomicU64::new(0);

#[cold]
#[inline(never)]
fn allocate_coalesce_slot() -> usize {
    let mut current = SLOT_ALLOCATED.load(Ordering::Relaxed);
    loop {
        let free = !current;
        if free == 0 {
            return NO_COALESCE_SLOT;
        }
        let index = free.trailing_zeros() as usize;
        let bit = 1u64 << index;
        match SLOT_ALLOCATED.compare_exchange_weak(
            current,
            current | bit,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => return index,
            Err(following) => current = following,
        }
    }
}

struct CoalesceTls {
    slot: Cell<usize>,
}

impl Drop for CoalesceTls {
    fn drop(&mut self) {
        let index = self.slot.get();
        if index != NO_COALESCE_SLOT {
            flush_slot(index);
            SLOT_ALLOCATED.fetch_and(!(1u64 << index), Ordering::Release);
        }
    }
}

thread_local! {
    static COALESCE_TLS: CoalesceTls = const {
        CoalesceTls { slot: std::cell::Cell::new(NO_COALESCE_SLOT) }
    };
}

#[inline]
fn my_coalesce_slot() -> usize {
    COALESCE_TLS
        .try_with(|tls| {
            let index = tls.slot.get();
            if index != NO_COALESCE_SLOT {
                index
            } else {
                let assigned = allocate_coalesce_slot();
                if assigned != NO_COALESCE_SLOT {
                    tls.slot.set(assigned);
                }
                assigned
            }
        })
        .unwrap_or(NO_COALESCE_SLOT)
}

#[inline]
fn my_coalesce_slot_if_assigned() -> usize {
    COALESCE_TLS
        .try_with(|tls| tls.slot.get())
        .unwrap_or(NO_COALESCE_SLOT)
}

/// Flushes a locked slot's coalesced runs to ReBAR VRAM in strict FIFO order
/// under a single `enter_epoch()` + `_mm_sfence()`, then releases its
/// `PAGE_OWNER` entries and clears its `COALESCE_PENDING` bit.
/// Zero TLS access: safe to invoke from `CoalesceTls::drop` or remotely.
#[inline(never)]
fn flush_slot_locked(slot_index: usize, buffer: &mut CoalesceBuf) {
    let my_thread_id = (slot_index + 1) as u8;
    if buffer.run_count == 0 {
        buffer.release_owned_pages(my_thread_id);
        return;
    }
    let mapped = buffer.mapped_base as *mut u8;
    let shard = slot_index & (IN_FLIGHT_SHARDS - 1);
    let _guard = enter_epoch_with_shard(shard);
    if !heapfeed_fast_on() || !DIRECT_DIRTY.load(Ordering::Relaxed) {
        DIRECT_DIRTY.store(true, Ordering::Release);
    }
    buffer.drain_runs(|vram_off, raw_bytes| {
        // SAFETY: `mapped` covers `[heap_start, heap_stop)` of persistently
        // mapped ReBAR `GPU_UPLOAD` VRAM and `vram_off + bytes.len() <= heap_stop - heap_start`.
        unsafe {
            ptr::copy_nonoverlapping(raw_bytes.as_ptr(), mapped.add(vram_off), raw_bytes.len());
        }
    });
    #[cfg(target_arch = "x86_64")]
    // SAFETY: baseline SSE `sfence` drains Write-Combining fill buffers for
    // the coalesced batch before `InFlightGuard` drops.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
    drop(_guard);
    #[cfg(test)]
    COALESCE_FLUSHES.fetch_add(1, Ordering::Relaxed);
    buffer.release_owned_pages(my_thread_id);
    COALESCE_PENDING.fetch_and(!(1u64 << slot_index), Ordering::Release);
}

/// Flushes `COALESCE_SLOTS[slot_idx]` (callable by the owner thread, a
/// colliding writer, `Host::submit`, or `CoalesceTls::drop`).
#[inline(never)]
fn flush_slot(slot_index: usize) {
    let mut buffer = COALESCE_SLOTS[slot_index].lock();
    flush_slot_locked(slot_index, &mut buffer);
}

/// Flushes any buffered `<256 B` ReBAR writes on the calling thread (e.g. at
/// `HostList::close()` so recording threads flush in parallel before submit).
#[inline]
pub(crate) fn flush_current_thread() {
    let index = my_coalesce_slot_if_assigned();
    if index != NO_COALESCE_SLOT
        && (COALESCE_PENDING.load(Ordering::Acquire) & (1u64 << index)) != 0
    {
        flush_slot(index);
    }
}

/// Flushes every thread's pending `<256 B` ReBAR coalesce slot (called at
/// `take_for_send`, `send`, `cards_own`, and `written_direct_all` so
/// non-submitting `T_update` worker threads are always visible before GPU use).
#[inline(never)]
pub(crate) fn flush_all_coalesce() {
    let mut bit_mask = COALESCE_PENDING.load(Ordering::Acquire);
    while bit_mask != 0 {
        let k = bit_mask.trailing_zeros() as usize;
        bit_mask &= bit_mask - 1;
        flush_slot(k);
    }
}

/// Flushes any slot owning a 4 KiB page bucket overlapping `[off, off + len)`
/// before a `>=256 B` direct ReBAR write lands, preserving exact happens-before
/// overwrite order across all threads.
#[inline(never)]
fn flush_overlapping_slots(off: usize, length: usize) {
    if length == 0 {
        return;
    }
    let first_page = off >> PAGE_SHIFT;
    let last_page = off.saturating_add(length - 1) >> PAGE_SHIFT;
    let number_pages = last_page - first_page + 1;
    if number_pages > 64 {
        flush_all_coalesce();
        return;
    }
    let mut flushed_mask = 0u64;
    for page in first_page..=last_page {
        let holder = PAGE_OWNER[hash_page(page)].load(Ordering::Acquire);
        if holder != 0 {
            let slot = (holder - 1) as usize;
            let bit = 1u64 << slot;
            if flushed_mask & bit == 0 {
                flush_slot(slot);
                flushed_mask |= bit;
            }
        }
    }
}

/// Buffers a `<256 B` ReBAR write `[a, a + n)` into this thread's 16 KiB
/// coalesce ring, maintaining 4 KiB page-ownership coherence across threads.
/// Returns `false` if all 64 slots are occupied or contention exceeded retries
/// (caller falls back to direct ReBAR write).
#[inline]
fn try_coalesce_rebar(
    begin: usize,
    stop: usize,
    mapped_base: usize,
    number: usize,
    this_number: usize,
) -> bool {
    let slot_index = my_coalesce_slot();
    if slot_index == NO_COALESCE_SLOT {
        return false;
    }
    let my_thread_id = (slot_index + 1) as u8;
    let vram_off = number - begin;
    let p0 = page_bucket(vram_off);
    let p1 = page_bucket(vram_off + this_number - 1);
    for _ in 0..4 {
        let mut buffer = COALESCE_SLOTS[slot_index].lock();
        if buffer.run_count > 0
            && (buffer.mapped_base != mapped_base
                || buffer.heap_start != begin
                || buffer.heap_stop != stop)
        {
            flush_slot_locked(slot_index, &mut buffer);
        }
        if buffer.run_count > 0 && !buffer.can_fit(vram_off, this_number, p0, p1, my_thread_id) {
            flush_slot_locked(slot_index, &mut buffer);
        }
        // Check both page buckets before claiming either to avoid AB-BA livelock.
        let o0 = PAGE_OWNER[p0].load(Ordering::Acquire);
        if o0 != 0 && o0 != my_thread_id {
            drop(buffer);
            flush_slot((o0 - 1) as usize);
            continue;
        }
        let o1 = if p1 != p0 {
            PAGE_OWNER[p1].load(Ordering::Acquire)
        } else {
            o0
        };
        if p1 != p0 && o1 != 0 && o1 != my_thread_id {
            drop(buffer);
            flush_slot((o1 - 1) as usize);
            continue;
        }
        if o0 == 0 {
            match PAGE_OWNER[p0].compare_exchange(
                0,
                my_thread_id,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => buffer.record_owned_page(p0 as u16),
                Err(error) => {
                    drop(buffer);
                    if error != 0 && error != my_thread_id {
                        flush_slot((error - 1) as usize);
                    }
                    continue;
                }
            }
        }
        if p1 != p0 && o1 == 0 {
            match PAGE_OWNER[p1].compare_exchange(
                0,
                my_thread_id,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => buffer.record_owned_page(p1 as u16),
                Err(error) => {
                    if buffer.run_count == 0 {
                        buffer.release_owned_pages(my_thread_id);
                    }
                    drop(buffer);
                    if error != 0 && error != my_thread_id {
                        flush_slot((error - 1) as usize);
                    }
                    continue;
                }
            }
        }
        let was_empty = buffer.run_count == 0;
        if was_empty {
            buffer.mapped_base = mapped_base;
            buffer.heap_start = begin;
            buffer.heap_stop = stop;
        }
        buffer.insert_with(vram_off, this_number, |target, length| {
            take(number, target, length)
        });
        if was_empty {
            COALESCE_PENDING.fetch_or(1u64 << slot_index, Ordering::Release);
        }
        return true;
    }
    false
}

/// Waits for every `written()` copy in `slot` to finish before submitting the
/// GPU copy list. Uses a short spin then blocks on a `Condvar` (never
/// `SwitchToThread`/`yield_now`, which cannot yield to lower-priority worker
/// threads on Windows and would cause priority-inversion starvation).
#[inline]
fn wait_in_flight(slot: usize) {
    if !any_in_flight(slot) {
        return;
    }
    for _ in 0..64 {
        hint::spin_loop();
        if !any_in_flight(slot) {
            return;
        }
    }
    WAITERS.fetch_add(1, Ordering::SeqCst);
    let mut wait_mtx = WAIT_MTX.lock().unwrap_or_else(|error| error.into_inner());
    while any_in_flight(slot) {
        wait_mtx = WAIT_CV
            .wait(wait_mtx)
            .unwrap_or_else(|error| error.into_inner());
    }
    drop(wait_mtx);
    WAITERS.fetch_sub(1, Ordering::Release);
}

/// The transient pool's title range `[from, to)` ([`transient_pool`]).
static TRANSIENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title's transient pool is `[range.0, range.1)` of title memory: the
/// check leaves it out ([`flipped`]).
pub fn transient_pool(span: (usize, usize)) {
    TRANSIENT[0].store(span.0 as u64, Ordering::Relaxed);
    TRANSIENT[1].store(span.1 as u64, Ordering::Relaxed);
}

/// `VELO_HEAP_CHECK=1` (diagnostics builds): the check of what went up
/// against title memory, at each flip and at each list's submission.
#[cfg(feature = "diagnostics")]
pub(crate) fn check_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VELO_HEAP_CHECK").is_some_and(|value| value == "1"))
}

fn feed() -> MutexGuard<'static, Feed> {
    FEED.lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) fn trim_uploads(finished: u64, current_time: u64) {
    keep::sweep();
    let released = match FEED.try_lock() {
        Ok(mut feed) => feed.staging.trim(finished, current_time),
        Err(_) => return,
    };
    if !released.is_empty() {
        tracing::debug!(
            arenas = released.len(),
            "fed graphics heap: released idle upload arenas"
        );
    }
}

/// The heap's title range `[start, end)` once its card buffer is made (0, 0
/// before): asked with no lock. Set once, under the feed's lock.
static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether copies are queued (asked at every submission).
static QUEUED: AtomicBool = AtomicBool::new(false);

/// Since the last frame line: per [`Event`], copies queued and their bytes;
/// then ranges refused (in the card's own memory) and their bytes; ranges
/// dropped before the card buffer was made and their bytes; reads of title
/// memory that faulted and went through the kernel; microseconds the
/// feed's lock was held by announcements.
static COUNTS: [AtomicU64; 2 * EVENTS + 6] = [const { AtomicU64::new(0) }; 2 * EVENTS + 6];
const REFUSED: usize = 2 * EVENTS;
const DROPPED: usize = 2 * EVENTS + 2;
const FAULTED: usize = 2 * EVENTS + 4;
const HELD_US: usize = 2 * EVENTS + 5;

/// `VELO_HEAPFEED_FAST=0` disables thread-local batched counters, dirty-store
/// elision, and redundant per-write `_mm_sfence()` removal (default ON).
#[inline]
fn heapfeed_fast_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&enabled) = ON.get() {
        return enabled;
    }
    heapfeed_fast_on_init(&ON)
}

#[cold]
#[inline(never)]
fn heapfeed_fast_on_init(cell: &OnceLock<bool>) -> bool {
    *cell.get_or_init(|| {
        !matches!(
            std::env::var("VELO_HEAPFEED_FAST")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

struct LocalCounts {
    counts: [Cell<u64>; 2 * EVENTS + 6],
    adds: Cell<u32>,
}

thread_local! {
    static LOCAL_COUNTS: LocalCounts = const {
        LocalCounts {
            counts: [const { std::cell::Cell::new(0) }; 2 * EVENTS + 6],
            adds: std::cell::Cell::new(0),
        }
    };
}

#[inline]
fn count(location: usize, number: u64) {
    if !heapfeed_fast_on() {
        COUNTS[location].fetch_add(number, Ordering::Relaxed);
        return;
    }
    LOCAL_COUNTS.with(|l| {
        let this_count = &l.counts[location];
        this_count.set(this_count.get().wrapping_add(number));
        let adds = l.adds.get().wrapping_add(1);
        if adds >= 256 {
            l.adds.set(0);
            for (total, mine) in COUNTS.iter().zip(&l.counts) {
                let replace_result = mine.replace(0);
                if replace_result != 0 {
                    total.fetch_add(replace_result, Ordering::Relaxed);
                }
            }
        } else {
            l.adds.set(adds);
        }
    });
}

/// Upload buffers made for the feed since the start: arenas, buffers of
/// their own; and their bytes.
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`Staging`]'s note of an upload buffer made.
fn uploads_made(arena: bool, raw_bytes: u64) {
    let i = usize::from(!arena);
    MADE[i].fetch_add(1, Ordering::Relaxed);
    MADE[2 + i].fetch_add(raw_bytes, Ordering::Relaxed);
}

/// Copies `len` bytes of title memory at `src` into `dst` (upload memory
/// of ours). The source lies in the heap's range, which the runtime's views
/// showed whole when the card buffer was made and which stays reserved for
/// the run, so it is read where it is; a fault all the same goes to the
/// kernel's read, and a range the kernel cannot read either is zeros.
fn take(source: usize, target: *mut u8, length: usize) {
    if safecopy::copy_known(source as *const u8, target, length) {
        return;
    }
    count(FAULTED, 1);
    read_or_zero(source, target, length);
}

fn read_or_zero(source: usize, target: *mut u8, length: usize) {
    // SAFETY: `dst` is mapped upload memory of `len` bytes, written only
    // by this thread under the feed's lock.
    let into = unsafe { slice::from_raw_parts_mut(target, length) };
    if !host::read_title(source as *const u8, into) {
        into.fill(0);
    }
}

impl Feed {
    /// Title bytes `[from, to)` of the heap into upload memory, and their
    /// copy queued, in this one section of the feed's lock. `made`: upload
    /// memory made for this range's [`Want`] with the lock let go, taken
    /// first; what of it is not used stays there for the caller to drop
    /// with the lock let go. `Err`: the range needs upload memory not yet
    /// made, and nothing was taken or queued.
    fn queue(
        &mut self,
        begin: usize,
        origin: usize,
        destination: usize,
        created: &mut Option<Made>,
    ) -> Result<(), Want> {
        if let Some(mapped) = self
            .heap
            .as_ref()
            .and_then(|this_heap| (this_heap.mapped != 0).then_some(this_heap.mapped as *mut u8))
        {
            #[cfg(feature = "diagnostics")]
            if let Some(model) = &mut self.model {
                let beside = &mut model[origin - begin..destination - begin];
                take(origin, beside.as_mut_ptr(), destination - origin);
                // SAFETY: `mapped` covers the full fed heap range.
                unsafe {
                    ptr::copy_nonoverlapping(
                        beside.as_ptr(),
                        mapped.add(origin - begin),
                        destination - origin,
                    )
                };
                DIRECT_DIRTY.store(true, Ordering::Release);
                return Ok(());
            }
            // SAFETY: `mapped` covers `[start, end)` and `from..to` lies inside it.
            let target = unsafe { mapped.add(origin - begin) };
            take(origin, target, destination - origin);
            DIRECT_DIRTY.store(true, Ordering::Release);
            return Ok(());
        }
        let length = (destination - origin) as u64;
        let Piece {
            buffer,
            offset: displacement,
            data: payload,
            arena,
        } = self.staging.cut_from(length, created)?;
        // With the check: taken into the model, and from there into the
        // upload memory (write-combined: not read back).
        #[cfg(feature = "diagnostics")]
        if let Some(model) = &mut self.model {
            let beside = &mut model[origin - begin..destination - begin];
            take(origin, beside.as_mut_ptr(), destination - origin);
            // SAFETY: `data` is mapped upload memory of `to - from` bytes,
            // apart from the model.
            unsafe { ptr::copy_nonoverlapping(beside.as_ptr(), payload, destination - origin) };
            self.queued.push(Queued {
                buffer,
                offset: displacement,
                arena,
                at: (origin - begin) as u64,
                len: length,
                inplace: false,
                counted: true,
            });
            QUEUED.store(true, Ordering::Release);
            return Ok(());
        }
        take(origin, payload, destination - origin);
        self.queued.push(Queued {
            buffer,
            offset: displacement,
            arena,
            at: (origin - begin) as u64,
            len: length,
            inplace: false,
            counted: true,
        });
        QUEUED.store(true, Ordering::Release);
        Ok(())
    }

    /// Whether title memory `[from, to)` meets one of the card's own ranges.
    fn own_meets(&self, origin: usize, destination: usize) -> bool {
        let partition_point_result = self
            .cards_own
            .partition_point(|&(_, second)| second <= origin);
        self.cards_own
            .get(partition_point_result)
            .is_some_and(|&(value, _)| value < destination)
    }

    /// Reserves upload memory (via per-thread 64 KiB [`Tail`] chunks + optional
    /// 4 KiB gap coalescing [`joins`]) and queues the copy metadata under `FEED`,
    /// returning the [`QueuedTake`] so the caller executes `take()` in parallel
    /// after releasing `FEED`.
    fn queue_deferred(
        &mut self,
        start: usize,
        origin: usize,
        destination: usize,
        created: &mut Option<Made>,
    ) -> Result<QueuedTake, Want> {
        let length = (destination - origin) as u64;
        let location = (origin - start) as u64;
        let generation = self.generation;
        let claimed = TAIL.with(|tail| -> Result<QueuedTake, Want> {
            let mut tail = tail.borrow_mut();
            let alive = tail.generation == generation;
            // Join to this thread's last queued copy if within `gap_most()`.
            if alive
                && let Some(index) = tail.entry
                && let Some(latest) = self.queued.get(index)
                && !latest.inplace
                && latest.offset + latest.len == tail.offset + tail.used
                && let Some(gap) = joins(
                    (latest.at, latest.len),
                    self.queued[index + 1..]
                        .iter()
                        .map(|item| (item.at, item.len)),
                    location,
                    length,
                    gap_most(),
                )
                && tail.used + gap + length <= tail.len
                && (gap == 0 || !self.own_meets(origin - gap as usize, origin))
            {
                // SAFETY: inside the thread's chunk.
                let target = unsafe { tail.data.add(tail.used as usize) };
                tail.used += gap + length;
                self.queued[index].len += gap + length;
                return Ok(QueuedTake {
                    src: origin - gap as usize,
                    dst: target,
                    len: (gap + length) as usize,
                    gap: gap as usize,
                });
            }
            // Small announcement cut from the thread's 64 KiB chunk.
            if length <= CHUNK_PIECE_MOST {
                let begin = tail.used.next_multiple_of(16);
                if !alive || begin + length > tail.len {
                    let Piece {
                        offset: displacement,
                        data: payload,
                        arena,
                        ..
                    } = self.staging.cut_from(CHUNK, created)?;
                    let arena = arena.expect("a chunk is cut from an arena");
                    self.chunks.push(arena);
                    *tail = Tail {
                        generation,
                        arena,
                        offset: displacement,
                        data: payload,
                        len: CHUNK,
                        used: 0,
                        entry: None,
                    };
                }
                let begin = tail.used.next_multiple_of(16);
                let buffer = self.staging.buffer(tail.arena);
                tail.entry = Some(self.queued.len());
                tail.used = begin + length;
                self.queued.push(Queued {
                    buffer,
                    offset: tail.offset + begin,
                    arena: Some(tail.arena),
                    at: location,
                    len: length,
                    inplace: false,
                    counted: false,
                });
                // SAFETY: inside the thread's chunk.
                return Ok(QueuedTake {
                    src: origin,
                    dst: unsafe { tail.data.add(begin as usize) },
                    len: length as usize,
                    gap: 0,
                });
            }
            // Larger piece of its own; next small announcement does not join it.
            let Piece {
                buffer,
                offset: displacement,
                data: payload,
                arena,
            } = self.staging.cut_from(length, created)?;
            tail.entry = None;
            self.queued.push(Queued {
                buffer,
                offset: displacement,
                arena,
                at: location,
                len: length,
                inplace: false,
                counted: true,
            });
            Ok(QueuedTake {
                src: origin,
                dst: payload,
                len: length as usize,
                gap: 0,
            })
        })?;
        QUEUED.store(true, Ordering::Release);
        Ok(claimed)
    }

    /// Queues copies of `[from, to)` reading directly from placed section
    /// buffers in title RAM (`VELO_INPLACE=1`), with zero CPU memcpy and no
    /// upload staging memory.
    fn queue_in_place(
        &mut self,
        begin: usize,
        origin: usize,
        destination: usize,
        sources: &[inplace::Source],
    ) {
        #[cfg(feature = "diagnostics")]
        if let Some(model) = &mut self.model {
            take(
                origin,
                model[origin - begin..destination - begin].as_mut_ptr(),
                destination - origin,
            );
        }
        for source in sources
            .iter()
            .filter(|source| source.at < destination && source.at + source.len as usize > origin)
        {
            let (low, high) = (
                origin.max(source.at),
                destination.min(source.at + source.len as usize),
            );
            self.queued.push(Queued {
                buffer: source.buffer.clone(),
                offset: source.offset + (low - source.at) as u64,
                arena: None,
                at: (low - begin) as u64,
                len: (high - low) as u64,
                inplace: true,
                counted: false,
            });
        }
        QUEUED.store(true, Ordering::Release);
        inplace::counted_in_place((destination - origin) as u64);
    }

    fn take_queue(&mut self, number: u64) -> (Vec<Queued>, Option<usize>) {
        QUEUED.store(false, Ordering::Release);
        let direct_dirty = DIRECT_DIRTY.swap(false, Ordering::AcqRel);
        self.generation += 1;
        let queued = mem::take(&mut self.queued);
        for item in queued.iter().filter(|this_queued| this_queued.counted) {
            self.staging.taken(item.arena, number);
        }
        for arena in mem::take(&mut self.chunks) {
            self.staging.taken(Some(arena), number);
        }
        let wait_slot =
            if !queued.is_empty() || direct_dirty || MAPPED_BASE.load(Ordering::Acquire) != 0 {
                let slot = EPOCH.fetch_xor(1, Ordering::SeqCst) & 1;
                Some(slot)
            } else {
                None
            };
        (queued, wait_slot)
    }
}

/// No upload memory could be made for a range of the heap: it did not go
/// up (said once).
fn no_upload_memory() {
    static SAID: Once = Once::new();
    SAID.call_once(|| {
        tracing::warn!("the fed graphics heap: no upload memory; a range did not go up (said once)")
    });
}

/// The fed heap `shadow` (`Shadow::fed`) is made: it is registered, and its
/// whole range goes up from title memory, under the feed's lock (an
/// announcement is then either before it, and inside it, or after it, and
/// queued). Its upload memory is made first with no lock held
/// ([`Feed`]); the lock is then taken again, and if another fill came first
/// what was made is dropped with the lock let go. False if no upload memory
/// could be had for it (the heap is then not fed), or if another fill came
/// first.
pub(crate) fn fill(shadow: &Arc<Shadow>) -> bool {
    let (start, len) = shadow.span();
    let (start, finish) = (start as usize, (start + len) as usize);
    let mapped = shadow.fed_mapped;
    let mut created: Option<Made> = None;
    loop {
        let mut feed = feed();
        if feed.heap.is_some() {
            drop(feed);
            drop(created);
            return false;
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            feed.model = Some(vec![0; finish - start]);
        }
        if mapped != 0 {
            #[cfg(feature = "diagnostics")]
            if let Some(model) = &mut feed.model {
                take(start, model.as_mut_ptr(), finish - start);
                // SAFETY: `mapped` covers `end - start` bytes of GPU_UPLOAD VRAM.
                unsafe {
                    ptr::copy_nonoverlapping(model.as_ptr(), mapped as *mut u8, finish - start)
                };
            } else {
                take(start, mapped as *mut u8, finish - start);
            }
            #[cfg(not(feature = "diagnostics"))]
            take(start, mapped as *mut u8, finish - start);
            #[cfg(target_arch = "x86_64")]
            unsafe {
                std::arch::x86_64::_mm_sfence();
            }
        } else if let Err(error) = feed.queue(start, start, finish, &mut created) {
            #[cfg(feature = "diagnostics")]
            {
                feed.model = None;
            }
            drop(feed);
            drop(created.take());
            match error.make() {
                Some(m) => {
                    created = Some(m);
                    continue;
                }
                None => {
                    no_upload_memory();
                    return false;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            tracing::debug!(
                "the fed graphics heap's check (VELO_HEAP_CHECK=1): title memory against what went up, at each flip and at \
                 each list's submission over the ranges its binds read"
            );
        }
        feed.heap = Some(Heap {
            start,
            end: finish,
            shadow: shadow.clone(),
            mapped,
        });
        // (Before the range: a caller that finds the range finds the copy.)
        let _ = FED.set(shadow.clone());
        MAPPED_BASE.store(mapped, Ordering::Release);
        RANGE[0].store(start as u64, Ordering::Release);
        RANGE[1].store(finish as u64, Ordering::Release);
        drop(feed);
        drop(created);
        if mapped == 0
            && inplace::mode() != Mode::Off
            && let Some(host) = host::host()
        {
            inplace::probe_heap(&host.device, start, finish);
        }
        if mapped != 0 {
            tracing::info!(
                "the title's graphics heap {start:#x}+{len:#x}: direct ReBAR GPU_UPLOAD VRAM (VELO_REBAR_FED_HEAP=1); zero staging copies, zero copy-queue sync"
            );
        } else {
            tracing::info!(
                "the title's graphics heap {start:#x}+{len:#x}: one buffer in the card's memory, fed from title memory at the \
                 title's announcements through the copy queue; nothing compared, nothing fetched back, no guards"
            );
        }
        return true;
    }
}

/// The fed heap, if it holds title memory `[start, start + len)`: another
/// title buffer inside the heap's shares its copy.
pub(crate) fn holding(begin: u64, length: u64) -> Option<Arc<Shadow>> {
    holds(begin, length)
        .then(|| {
            feed()
                .heap
                .as_ref()
                .map(|this_heap| this_heap.shadow.clone())
        })
        .flatten()
}

/// Whether title memory `[at, at + len)` lies in the fed heap (two loads).
pub(crate) fn holds(location: u64, length: u64) -> bool {
    let finish = RANGE[1].load(Ordering::Acquire);
    finish != 0
        && location >= RANGE[0].load(Ordering::Acquire)
        && location.saturating_add(length) <= finish
}

/// The fed heap's copy once its card buffer is made, with no lock: it is
/// made once and never let go (the feed holds it for the run), so what
/// is made on its buffer or answers with it needs no count of its own.
static FED: OnceLock<Arc<Shadow>> = OnceLock::new();

/// [`FED`], if title memory `[at, at + len)` lies in the fed heap.
pub(crate) fn copy_holding(location: u64, length: u64) -> Option<&'static Arc<Shadow>> {
    if !holds(location, length) {
        return None;
    }
    FED.get()
}

/// Lock-free reference to the fed heap card buffer and `(start, bytes)` once initialized.
/// `FED` is written before `RANGE[1]` (`Release`), so `RANGE[1]` (`Acquire`) guarantees both
/// `RANGE[0]` and `FED.get()` are live for the rest of the run with zero mutex/COM ref churn.
#[inline]
pub(crate) fn card_buffer_ref() -> Option<(&'static ID3D12Resource, u64, u64)> {
    let finish = RANGE[1].load(Ordering::Acquire);
    if finish == 0 {
        return None;
    }
    let begin = RANGE[0].load(Ordering::Relaxed);
    let shadow = FED.get()?;
    Some((&shadow.buffer, begin, finish.saturating_sub(begin)))
}

/// The card buffer, with the title range it is of (start, bytes), once it
/// is made.
pub(crate) fn card_buffer() -> Option<(ID3D12Resource, u64, u64)> {
    if let Some((buf, begin, length)) = card_buffer_ref() {
        return Some((buf.clone(), begin, length));
    }
    let feed = feed();
    let heap = feed.heap.as_ref()?;
    Some((
        heap.shadow.buffer.clone(),
        heap.start as u64,
        (heap.end - heap.start) as u64,
    ))
}

/// Calls `f(a, b)` for each subrange of `[from, to)` outside `skip` (sorted
/// and apart), in order, without allocating. Stops early if `f` returns false.
fn for_each_outside(
    origin: usize,
    destination: usize,
    skip: &[(usize, usize)],
    mut callback: impl FnMut(usize, usize) -> bool,
) {
    let mut location = origin;
    for &(left, right) in skip {
        if right <= origin {
            continue;
        }
        if left >= destination {
            break;
        }
        if left > location && !callback(location, left) {
            return;
        }
        location = location.max(right);
        if location >= destination {
            return;
        }
    }
    if location < destination {
        let _ = callback(location, destination);
    }
}

/// `[from, to)` without the ranges in `skip` (sorted and apart), in order.
#[cfg(feature = "diagnostics")]
fn outside(origin: usize, destination: usize, skip: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut output = Vec::new();
    for_each_outside(origin, destination, skip, |first, second| {
        output.push((first, second));
        true
    });
    output
}

/// [`written`] of each range in turn. With `VELO_HEAPFEED_FAST_COPY` on and the card buffer in
/// direct ReBAR memory, a batch of at least `VELO_HEAPFEED_FAST_COPY_MIN` bytes is copied by this
/// thread and the copy helpers together, every byte landed before it returns.
pub fn written_all(spans: &[(usize, usize, Event)]) {
    let direct = routed(
        spans,
        |r| fast_copy_on() && on() && written_direct_all(r),
        written,
    );
    #[cfg(feature = "diagnostics")]
    if !direct {
        fastcopy::tally(false, batch_bytes(spans));
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = direct;
}

fn routed(
    spans: &[(usize, usize, Event)],
    shared: impl FnOnce(&[(usize, usize, Event)]) -> bool,
    mut each: impl FnMut(usize, usize, Event),
) -> bool {
    if shared(spans) {
        return true;
    }
    for &(address, length, event) in spans {
        each(address, length, event);
    }
    false
}

fn batch_bytes(spans: &[(usize, usize, Event)]) -> usize {
    spans
        .iter()
        .fold(0usize, |running_sum, r| running_sum.saturating_add(r.1))
}

fn shares(stop: usize, mapped: usize, checking: bool, raw_bytes: usize, minimum: usize) -> bool {
    stop != 0 && mapped != 0 && !checking && raw_bytes >= minimum
}

fn written_direct_all(spans: &[(usize, usize, Event)]) -> bool {
    let stop = RANGE[1].load(Ordering::Acquire) as usize;
    let begin = RANGE[0].load(Ordering::Acquire) as usize;
    let mapped_base = MAPPED_BASE.load(Ordering::Acquire);
    #[cfg(feature = "diagnostics")]
    let checking = check_on();
    #[cfg(not(feature = "diagnostics"))]
    let checking = false;
    if !shares(
        stop,
        mapped_base,
        checking,
        batch_bytes(spans),
        fastcopy::min_bytes(),
    ) {
        return false;
    }
    if COALESCE_PENDING.load(Ordering::Acquire) != 0 {
        flush_all_coalesce();
    }
    let _guard = enter_epoch();
    let heap = (begin, stop, mapped_base);
    let mut chosen_plan = Plan::default();
    let met = if shard_inflight_on() {
        with_cards_own_here(|owned| direct_plan(spans, heap, owned, &mut chosen_plan))
    } else {
        direct_plan(spans, heap, &cards_own_here(), &mut chosen_plan)
    };
    if met && (!heapfeed_fast_on() || !DIRECT_DIRTY.load(Ordering::Relaxed)) {
        DIRECT_DIRTY.store(true, Ordering::Release);
    }
    let copier = Copiers {
        in_place: copy_in_place,
        read_or_zero,
    };
    let shared = land(
        &chosen_plan,
        fastcopy::min_bytes(),
        fastcopy::shared(),
        copier,
        count,
    );
    #[cfg(feature = "diagnostics")]
    fastcopy::tally(
        shared == Some(true),
        chosen_plan.pieces.iter().map(|piece| piece.len).sum(),
    );
    #[cfg(not(feature = "diagnostics"))]
    let _ = shared;
    if !chosen_plan.pieces.is_empty() && !heapfeed_fast_on() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            std::arch::x86_64::_mm_sfence();
        }
    }
    true
}

fn copy_in_place(source: usize, target: *mut u8, length: usize) -> bool {
    safecopy::copy_known(source as *const u8, target, length)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Copy(usize),
    Count(usize, u64),
}

#[derive(Default)]
struct Plan {
    pieces: Vec<fastcopy::Piece>,
    steps: Vec<Step>,
}

#[derive(Clone, Copy)]
struct Copiers {
    in_place: fastcopy::Copier,
    read_or_zero: fn(usize, *mut u8, usize),
}

fn shareable(pieces: &[fastcopy::Piece], minimum: usize) -> bool {
    pieces.len() >= 2
        && pieces.iter().map(|piece| piece.len).sum::<usize>() >= minimum
        && !fastcopy::overlapping(pieces)
        && !fastcopy::sharing_a_page(pieces)
}

fn land(
    chosen_plan: &Plan,
    minimum: usize,
    pool: &'static fastcopy::Pool,
    copier: Copiers,
    mut tally: impl FnMut(usize, u64),
) -> Option<bool> {
    const PREFETCH_AHEAD: usize = 6;
    let landed = if shareable(&chosen_plan.pieces, minimum) {
        pool.run(&chosen_plan.pieces, copier.in_place)
    } else {
        None
    };
    if landed.is_none() {
        for piece in chosen_plan.pieces.iter().take(PREFETCH_AHEAD) {
            safecopy::prefetch_range(piece.src as *const u8, piece.len);
        }
    }
    for &step in &chosen_plan.steps {
        match step {
            Step::Copy(duplicate) => {
                let piece = chosen_plan.pieces[duplicate];
                let fell = match &landed {
                    Some(landed) => landed.faulted[duplicate],
                    None => {
                        if let Some(ahead) = chosen_plan.pieces.get(duplicate + PREFETCH_AHEAD) {
                            safecopy::prefetch_range(ahead.src as *const u8, ahead.len);
                        }
                        !(copier.in_place)(piece.src, piece.dst as *mut u8, piece.len)
                    }
                };
                if fell {
                    tally(FAULTED, 1);
                    (copier.read_or_zero)(piece.src, piece.dst as *mut u8, piece.len);
                }
            }
            Step::Count(location, n) => tally(location, n),
        }
    }
    landed.map(|this_landed| this_landed.helped)
}

fn direct_plan(
    spans: &[(usize, usize, Event)],
    heap: (usize, usize, usize),
    owned: &[(usize, usize)],
    chosen_plan: &mut Plan,
) -> bool {
    let (begin, stop, mapped) = heap;
    let mut met = false;
    for &(address, length, event) in spans {
        let finish = address.saturating_add(length);
        let (origin, destination) = (address.max(begin), finish.min(stop));
        if length == 0 || origin >= destination {
            continue;
        }
        met = true;
        let mut retained = 0usize;
        for_each_outside(origin, destination, owned, |first, second| {
            chosen_plan.steps.push(Step::Copy(chosen_plan.pieces.len()));
            chosen_plan.pieces.push(fastcopy::Piece {
                src: first,
                dst: mapped + (first - begin),
                len: second - first,
            });
            retained += second - first;
            chosen_plan.steps.push(Step::Count(2 * event as usize, 1));
            chosen_plan
                .steps
                .push(Step::Count(2 * event as usize + 1, (second - first) as u64));
            true
        });
        if retained < destination - origin {
            chosen_plan.steps.push(Step::Count(REFUSED, 1));
            chosen_plan.steps.push(Step::Count(
                REFUSED + 1,
                (destination - origin - retained) as u64,
            ));
        }
    }
    met
}

/// These bytes of title memory, `[address, address + len)`, are final now
/// (`event`: what the title's announcement was). Cut to the heap's range:
/// their copy into the card buffer is queued, with the bytes as they are
/// now, ahead of the next host submission; what lies in the card's own
/// ranges ([`cards_own`]) is refused (counted). Before the card buffer is
/// made they are dropped (counted): its first fill carries them. Called
/// from any title thread.
///
/// Where a range needs upload memory not yet made, the feed's lock is let
/// go while it is made ([`Feed`]) and the announcement goes on from that
/// range with the lock taken again, the ranges worked out again with the
/// card's own ranges as they are then. Upload pieces are reserved and queued
/// under `FEED`, then `take()` runs in parallel outside `FEED` guarded by
/// `IN_FLIGHT[epoch]`, so `take_for_send`/`send` wait only for copies queued
/// prior to draining.
#[inline]
pub fn written(address: usize, length: usize, event: Event) {
    if length == 0 || !on() {
        return;
    }
    let finish = address.saturating_add(length);
    // Outside the heap, once its range is known: no lock.
    let stop = RANGE[1].load(Ordering::Acquire) as usize;
    let begin = RANGE[0].load(Ordering::Acquire) as usize;
    if stop != 0 && (address >= stop || finish <= begin) {
        return;
    }
    let mapped_base = MAPPED_BASE.load(Ordering::Acquire);
    #[cfg(feature = "diagnostics")]
    let checking = check_on();
    #[cfg(not(feature = "diagnostics"))]
    let checking = false;
    // Lock-free ReBAR GPU_UPLOAD fast path: `<256 B` writes buffer into this
    // thread's 16 KiB WB coalesce ring; `>=256 B` writes bypass straight to
    // ReBAR BAR1 VRAM after flushing any colliding buffered pages.
    if stop != 0 && mapped_base != 0 && !checking {
        let origin = address.max(begin);
        let destination = finish.min(stop);
        if origin < destination {
            written_rebar_fast(begin, stop, mapped_base, origin, destination, event);
        }
        return;
    }
    written_fallback(address, length, finish, begin, stop, mapped_base, event);
}

#[inline]
fn direct_write_rebar(begin: usize, mapped_base: usize, number: usize, this_number: usize) {
    if COALESCE_PENDING.load(Ordering::Acquire) != 0 {
        flush_overlapping_slots(number - begin, this_number);
    }
    let _guard = enter_epoch();
    if !heapfeed_fast_on() || !DIRECT_DIRTY.load(Ordering::Relaxed) {
        DIRECT_DIRTY.store(true, Ordering::Release);
    }
    // SAFETY: `mapped_base` covers `[start, stop)` of persistently mapped
    // ReBAR `GPU_UPLOAD` VRAM and `start <= a < a + n <= stop`.
    let target = unsafe { (mapped_base as *mut u8).add(number - begin) };
    take(number, target, this_number);
    // When `heapfeed_fast_on()`, skip the redundant per-write `_mm_sfence()`:
    // `_guard`'s Drop immediately executes `IN_FLIGHT[slot].fetch_sub(1, SeqCst)`
    // (`lock xadd` on x86-64), which is strictly stronger than `sfence` and
    // flushes all CPU Write-Combining buffers before `wait_in_flight` returns.
    if !heapfeed_fast_on() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            std::arch::x86_64::_mm_sfence();
        }
    }
}

#[inline]
fn written_rebar_fast(
    begin: usize,
    stop: usize,
    mapped_base: usize,
    origin: usize,
    destination: usize,
    event: Event,
) {
    let use_coalesce = coalesce_on();
    let mut retained = 0usize;
    let mut copy_outside = |owned: &[(usize, usize)]| {
        for_each_outside(origin, destination, owned, |first, second| {
            let n = second - first;
            if n < COALESCE_MAX
                && use_coalesce
                && try_coalesce_rebar(begin, stop, mapped_base, first, n)
            {
                // Buffered in this thread's 16 KiB WB coalesce ring.
            } else {
                direct_write_rebar(begin, mapped_base, first, n);
            }
            retained += n;
            count(2 * event as usize, 1);
            count(2 * event as usize + 1, n as u64);
            true
        });
    };
    if shard_inflight_on() {
        with_cards_own_here(copy_outside);
    } else {
        let owned = cards_own_here();
        copy_outside(&owned);
    }
    let passed = destination - origin;
    if retained < passed {
        count(REFUSED, 1);
        count(REFUSED + 1, (passed - retained) as u64);
    }
}

/// Outlined non-ReBAR / diagnostics / pre-fill fallback so the hot ReBAR
/// fast path stays tiny and immune to PGO cold-code bloat.
#[cold]
#[inline(never)]
fn written_fallback(
    address: usize,
    length: usize,
    finish: usize,
    begin: usize,
    stop: usize,
    mapped_base: usize,
    event: Event,
) {
    // `VELO_INPLACE=1`: resolve placed section buffers for cache write-backs
    // and transient releases before taking `FEED` (skip when direct ReBAR
    // `GPU_UPLOAD` is active since direct VRAM writes beat copy-queue DMA).
    let mut in_place: Vec<inplace::Source> = Vec::new();
    let in_place_ok = stop != 0
        && mapped_base == 0
        && matches!(event, Event::WriteBack | Event::TransientRelease)
        && inplace::on()
        && inplace::sources(
            address.max(begin),
            finish.min(stop) - address.max(begin),
            &mut in_place,
        );
    // Where the bytes not yet queued begin, and upload memory made for the
    // range there.
    let mut location = address;
    let mut created: Option<Made> = None;
    // Whether this announcement is counted among those refused in part.
    let mut rejected = false;
    let measure_held = tracing::enabled!(tracing::Level::DEBUG);
    loop {
        let mut inline_copies: [QueuedTake; 8] = [QueuedTake {
            src: 0,
            dst: ptr::null_mut(),
            len: 0,
            gap: 0,
        }; 8];
        let mut inline_length = 0usize;
        let mut spill_copies: Vec<QueuedTake> = Vec::new();
        let mut in_flight_guard: Option<InFlightGuard> = None;
        let mut desired: Option<(Want, usize)> = None;
        let mut direct_write = false;
        {
            let mut feed = feed();
            let retained = measure_held.then(Instant::now);
            let Some(heap) = &feed.heap else {
                drop(feed);
                drop(created);
                count(DROPPED, 1);
                count(DROPPED + 1, length as u64);
                return;
            };
            let (begin, origin, destination, mapped) = (
                heap.start,
                location.max(heap.start),
                finish.min(heap.end),
                heap.mapped,
            );
            if origin < destination {
                #[cfg(feature = "diagnostics")]
                let has_model = feed.model.is_some();
                #[cfg(not(feature = "diagnostics"))]
                let has_model = false;

                let mut kept = 0usize;
                if has_model {
                    #[cfg(feature = "diagnostics")]
                    {
                        let pieces = outside(origin, destination, &feed.cards_own);
                        for (left, right) in pieces {
                            if in_place_ok && mapped == 0 {
                                feed.queue_in_place(begin, left, right, &in_place);
                                kept += right - left;
                                count(2 * event as usize, 1);
                                count(2 * event as usize + 1, (right - left) as u64);
                                if let Feed {
                                    follow,
                                    model: Some(model),
                                    ..
                                } = &mut *feed
                                {
                                    follow.stated(left, right, event, model, begin);
                                }
                            } else {
                                match feed.queue(begin, left, right, &mut created) {
                                    Ok(()) => {
                                        kept += right - left;
                                        count(2 * event as usize, 1);
                                        count(2 * event as usize + 1, (right - left) as u64);
                                        if let Feed {
                                            follow,
                                            model: Some(model),
                                            ..
                                        } = &mut *feed
                                        {
                                            follow.stated(left, right, event, model, begin);
                                        }
                                    }
                                    Err(error) => {
                                        desired = Some((error, left));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                } else {
                    let slot = EPOCH.load(Ordering::Acquire) & 1;
                    let mut spans: [(usize, usize); 8] = [(0, 0); 8];
                    let mut ranges_length = 0usize;
                    let mut ranges_spill: Vec<(usize, usize)> = Vec::new();
                    for_each_outside(origin, destination, &feed.cards_own, |first, second| {
                        if ranges_length < spans.len() {
                            spans[ranges_length] = (first, second);
                            ranges_length += 1;
                        } else {
                            ranges_spill.push((first, second));
                        }
                        true
                    });
                    let mut process = |number: usize, this_number: usize| -> bool {
                        if mapped != 0 {
                            if in_flight_guard.is_none() {
                                in_flight_guard = Some(InFlightGuard::enter(slot));
                            }
                            direct_write = true;
                            let n = this_number - number;
                            // SAFETY: `mapped` covers `[start, end)` of GPU_UPLOAD VRAM.
                            let target = unsafe { (mapped as *mut u8).add(number - begin) };
                            let queued_take = QueuedTake {
                                src: number,
                                dst: target,
                                len: n,
                                gap: 0,
                            };
                            if inline_length < inline_copies.len() {
                                inline_copies[inline_length] = queued_take;
                                inline_length += 1;
                            } else {
                                spill_copies.push(queued_take);
                            }
                            kept += n;
                            count(2 * event as usize, 1);
                            count(2 * event as usize + 1, n as u64);
                            return true;
                        }
                        if in_place_ok {
                            feed.queue_in_place(begin, number, this_number, &in_place);
                            let n = this_number - number;
                            kept += n;
                            count(2 * event as usize, 1);
                            count(2 * event as usize + 1, n as u64);
                            return true;
                        }
                        match feed.queue_deferred(begin, number, this_number, &mut created) {
                            Ok(pt) => {
                                if in_flight_guard.is_none() {
                                    in_flight_guard = Some(InFlightGuard::enter(slot));
                                }
                                let n = this_number - number;
                                if inline_length < inline_copies.len() {
                                    inline_copies[inline_length] = pt;
                                    inline_length += 1;
                                } else {
                                    spill_copies.push(pt);
                                }
                                kept += n;
                                count(2 * event as usize, 1);
                                count(2 * event as usize + 1, n as u64);
                                true
                            }
                            Err(error) => {
                                desired = Some((error, number));
                                false
                            }
                        }
                    };
                    let mut succeeded = true;
                    for &(left, right) in &spans[..ranges_length] {
                        if !process(left, right) {
                            succeeded = false;
                            break;
                        }
                    }
                    if succeeded {
                        for &(left, right) in &ranges_spill {
                            if !process(left, right) {
                                break;
                            }
                        }
                    }
                    if direct_write {
                        DIRECT_DIRTY.store(true, Ordering::Release);
                    }
                }
                // The card's own bytes passed over in this section.
                let passed = desired.as_ref().map_or(destination, |w| w.1) - origin;
                if kept < passed {
                    if !rejected {
                        count(REFUSED, 1);
                        rejected = true;
                    }
                    count(REFUSED + 1, (passed - kept) as u64);
                }
            }
            drop(feed);
            if let Some(retained) = retained {
                count(HELD_US, retained.elapsed().as_micros() as u64);
            }
        }
        // Copy reserved pieces (or direct ReBAR BAR1 writes) in parallel outside `FEED`.
        const PREFETCH_AHEAD: usize = 4;
        let inline = &inline_copies[..inline_length];
        for pt in inline
            .iter()
            .chain(spill_copies.iter())
            .take(PREFETCH_AHEAD)
        {
            safecopy::prefetch_range(pt.src as *const u8, pt.len);
        }
        for (index, &pt) in inline.iter().enumerate() {
            let ahead_index = index + PREFETCH_AHEAD;
            let spill_ahead = || {
                ahead_index
                    .checked_sub(inline.len())
                    .and_then(|value| spill_copies.get(value))
            };
            if let Some(ahead) = inline.get(ahead_index).or_else(spill_ahead) {
                safecopy::prefetch_range(ahead.src as *const u8, ahead.len);
            }
            pt.run();
        }
        for (index, &spill_copy) in spill_copies.iter().enumerate() {
            if let Some(ahead) = spill_copies.get(index + PREFETCH_AHEAD) {
                safecopy::prefetch_range(ahead.src as *const u8, ahead.len);
            }
            spill_copy.run();
        }
        if direct_write {
            #[cfg(target_arch = "x86_64")]
            unsafe {
                std::arch::x86_64::_mm_sfence();
            }
        }
        drop(in_flight_guard);
        // Made for a range that came out otherwise: dropped unlocked.
        drop(created.take());
        let Some((expected, first)) = desired else {
            return;
        };
        match keep::make(expected) {
            Some(m) => created = Some(m),
            None => {
                no_upload_memory();
                return;
            }
        }
        location = first;
    }
}

/// The layer itself wrote title memory `[at, at + len)` on the CPU (a value
/// a title list writes when it has run, what a card wrote put back, a title
/// copy carried out in memory: `crate::watch::our_write`,
/// `crate::queue::Written`): what of it lies in the fed heap goes up to the
/// card buffer as an announcement does, since title memory is the truth of
/// every byte the CPU writes there.
pub(crate) fn layer_wrote(location: usize, length: usize) {
    let (begin, finish) = (
        RANGE[0].load(Ordering::Acquire) as usize,
        RANGE[1].load(Ordering::Acquire) as usize,
    );
    if finish != 0 && location < finish && location.saturating_add(length) > begin {
        written(location, length, Event::Layer);
    }
}

/// The set of title address ranges `[from, to)` the card alone writes (the
/// title's frame heaps 4 and 5) is now `ranges`: what an announcement holds
/// there is refused ([`written`]). The hooks tell it at each frame flip.
pub fn cards_own(spans: &[(usize, usize)]) {
    if COALESCE_PENDING.load(Ordering::Acquire) != 0 {
        flush_all_coalesce();
    }
    let mut owned: Vec<(usize, usize)> = spans
        .iter()
        .copied()
        .filter(|&(left, right)| left < right)
        .collect();
    owned.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(owned.len());
    for (left, right) in owned {
        match joined.last_mut() {
            Some(latest) if left <= latest.1 => latest.1 = latest.1.max(right),
            _ => joined.push((left, right)),
        }
    }
    let snapshot: Arc<[(usize, usize)]> = Arc::from(joined.as_slice());
    feed().cards_own = joined;
    *CARDS_SNAP.lock().unwrap_or_else(|error| error.into_inner()) = Some(snapshot);
    CARDS_GEN.fetch_add(1, Ordering::Release);
}

/// The heap's named parts are now `named` (the title's frame heaps' buffers
/// and pools, as the hooks know them): the check reports the bytes that
/// differ by them. The hooks tell it at each frame flip.
pub fn regions(named: &[Region]) {
    #[cfg(feature = "diagnostics")]
    if check_on() {
        let mut feed = feed();
        if feed.regions.len() != named.len()
            || feed
                .regions
                .iter()
                .zip(named)
                .any(|(region, b)| (region.from, region.to) != (b.from, b.to))
        {
            feed.regions = named.to_vec();
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = named;
}

/// The title's frame heaps flipped (after the flip's own [`written`]
/// calls): with the check, title memory is compared with what went up, the
/// flip is counted ([`FLIPS`]), and the differing ranges of lists' reads
/// that are followed far enough are settled ([`Follow::flipped`]).
pub fn flipped() {
    #[cfg(feature = "diagnostics")]
    crate::passrec::flip();
    #[cfg(feature = "diagnostics")]
    if check_on() && on() {
        check();
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        let lines = feed().follow.flipped(flips);
        for line in lines {
            tracing::debug!("{line}");
        }
    }
}

/// The check's counts since the last report: flips checked, bytes that
/// differed, the 4 KiB pages they lay in, and of the bytes those in the
/// card's own ranges.
#[cfg(feature = "diagnostics")]
static CHECKED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// At a flip, with the check: title memory over the heap's range but the
/// transient pool against the model, under the feed's lock (no announcement
/// changes either meanwhile). One line when something differs: the bytes,
/// the 4 KiB pages they lie in, those in the card's own ranges, and the
/// first sixteen differing bytes with what went up and what is there now.
#[cfg(feature = "diagnostics")]
fn check() {
    const CHUNK: usize = 1 << 20;
    let feed = feed();
    let (Some(heap), Some(model)) = (&feed.heap, &feed.model) else {
        return;
    };
    let transient = (
        TRANSIENT[0].load(Ordering::Relaxed) as usize,
        TRANSIENT[1].load(Ordering::Relaxed) as usize,
    );
    // Not before the transient pool is known: its pages would be compared.
    if transient.0 >= transient.1 {
        return;
    }
    let skip = [transient];
    // The bytes that differ, by named part; the last count is of those in
    // none.
    let mut by_part = vec![0u64; feed.regions.len() + 1];
    let own = |location: usize| {
        let partition_point_result = feed
            .cards_own
            .partition_point(|&(_, second)| second <= location);
        feed.cards_own
            .get(partition_point_result)
            .is_some_and(|&(value, _)| value <= location)
    };
    let mut now = vec![0u8; CHUNK];
    let (mut bytes, mut pages, mut in_own, mut unread) = (0u64, 0u64, 0u64, 0u64);
    let mut last_page = usize::MAX;
    // The first differing bytes: the address, what went up, what title
    // memory holds.
    let mut first: Vec<(usize, u8, u8)> = Vec::new();
    for (left, right) in outside(heap.start, heap.end, &skip) {
        let mut location = left;
        while location < right {
            let n = (right - location).min(CHUNK);
            let current_time = &mut now[..n];
            if !safecopy::copy_known(location as *const u8, current_time.as_mut_ptr(), n)
                && !host::read_title(location as *const u8, current_time)
            {
                unread += n as u64;
                location += n;
                continue;
            }
            let was = &model[location - heap.start..location - heap.start + n];
            if current_time != was {
                for (index, (&is, &went)) in current_time
                    .iter()
                    .zip(was)
                    .enumerate()
                    .filter(|(_, (x, y))| x != y)
                {
                    let address = location + index;
                    bytes += 1;
                    if address >> 12 != last_page {
                        last_page = address >> 12;
                        pages += 1;
                    }
                    in_own += u64::from(own(address));
                    let piece = feed
                        .regions
                        .iter()
                        .position(|region| (region.from..region.to).contains(&address));
                    by_part[piece.unwrap_or(feed.regions.len())] += 1;
                    if first.len() < 16 {
                        first.push((address, went, is));
                    }
                }
            }
            location += n;
        }
    }
    let parts: Vec<String> = by_part
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(index, n)| {
            format!(
                "{} {n}",
                feed.regions
                    .get(index)
                    .map_or("elsewhere in the heap", |region| region.name)
            )
        })
        .collect();
    drop(feed);
    for (c, v) in CHECKED.iter().zip([1, bytes, pages, in_own]) {
        c.fetch_add(v, Ordering::Relaxed);
    }
    if bytes > 0 || unread > 0 {
        let first: Vec<String> = first
            .iter()
            .map(|(a, went, is)| format!("{a:#x} {went:02x}>{is:02x}"))
            .collect();
        tracing::debug!(
            "the fed graphics heap at the flip: {bytes} bytes of title memory differ from what went up, in {pages} pages \
             of 4 KiB, {in_own} of them in the card's own ranges; by part: {}; the first (address, the byte that went \
             up > the byte there now) {}; {unread} bytes could not be read",
            parts.join(", "),
            first.join(", ")
        );
    }
}

/// The frame heaps' flips since the check began ([`flipped`]): the clock
/// the check measures lists and announcements by. The title records the
/// lists of frame k between the flip that begins k and the next one, and
/// states frame k's frame-heap bytes final at its write-back job (after
/// the first flip) and at the next flip's ranges.
#[cfg(feature = "diagnostics")]
static FLIPS: AtomicU64 = AtomicU64::new(0);

/// A program whose bind asked for a range: its stage and the first 8 bytes
/// of its hash, as other lines print programs.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Program {
    stage: &'static str,
    hash: u64,
}

#[cfg(feature = "diagnostics")]
fn program_words(program: Option<Program>) -> String {
    match program {
        Some(this_program) => format!("{} {:016x}", this_program.stage, this_program.hash),
        None => "no program (a bind outside a stage's roots and tables)".to_owned(),
    }
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// With the check: the program whose stage this thread binds
    /// ([`Binding`]).
    static PROGRAM: std::cell::Cell<Option<Program>> = const { std::cell::Cell::new(None) };
    /// With the check: the submission this thread prepares: its host
    /// queue ([`Submitting`], `usize::MAX` none), and whether its lists are
    /// a part a queue held behind a wait and released ([`Released`]).
    static SUBMITTING: std::cell::Cell<(usize, bool)> = const { std::cell::Cell::new((usize::MAX, false)) };
}

/// With the check, while a stage of a draw or dispatch is bound
/// (`crate::draw`, `State::bind`): the asks of the fed heap this thread
/// makes meanwhile are that stage's program's. Nothing without the check.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Binding(Option<Option<Program>>);

#[cfg(feature = "diagnostics")]
impl Binding {
    /// The stage `stage` of the program whose hash is `hash` (as logged).
    pub(crate) fn stage(stage: &'static str, digest: &str) -> Binding {
        if !check_on() {
            return Binding(None);
        }
        let digest = digest
            .get(..16)
            .and_then(|value| u64::from_str_radix(value, 16).ok())
            .unwrap_or(0);
        Binding(Some(PROGRAM.replace(Some(Program {
            stage,
            hash: digest,
        }))))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(earlier) = self.0.take() {
            PROGRAM.set(earlier);
        }
    }
}

/// With the check, while `Host::submit` prepares a submission on this
/// thread: the host queue its lists go to (`crate::queues`).
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Submitting(Option<usize>);

#[cfg(feature = "diagnostics")]
impl Submitting {
    pub(crate) fn to(queue: usize) -> Submitting {
        if !check_on() {
            return Submitting(None);
        }
        let (earlier, retained) = SUBMITTING.get();
        SUBMITTING.set((queue, retained));
        Submitting(Some(earlier))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Submitting {
    fn drop(&mut self) {
        if let Some(earlier) = self.0.take() {
            SUBMITTING.set((earlier, SUBMITTING.get().1));
        }
    }
}

/// With the check, while a part a queue held behind a wait is submitted
/// (`crate::queue::release_held`): its lists are such a part.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Released(Option<bool>);

#[cfg(feature = "diagnostics")]
impl Released {
    pub(crate) fn part() -> Released {
        if !check_on() {
            return Released(None);
        }
        let (queue, earlier) = SUBMITTING.get();
        SUBMITTING.set((queue, true));
        Released(Some(earlier))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Released {
    fn drop(&mut self) {
        if let Some(earlier) = self.0.take() {
            SUBMITTING.set((SUBMITTING.get().0, earlier));
        }
    }
}

/// Who asked for a range: the bind's kind (`crate::askwhy`), and the
/// program whose bind it was.
#[cfg(feature = "diagnostics")]
type Asker = (&'static str, Option<Program>);

/// With the check: the ranges of the fed heap a list's binds read (each
/// ask of the fed heap's copy, `Shadow::refresh`), each once, compared with
/// the model at the list's submission ([`Reads::check`]). Left out: asks
/// that declare no size, asks of what the card writes (unordered views, a
/// copy's destination), asks spanning a whole copy, and asks of more than
/// [`reads::WIDEST`] bytes (a view of a pool, a frame heap or the heap
/// itself that its stage reads a part of by an index: most of it is other
/// lists' memory, some still being written), each counted. A range asked
/// for twice in a list is its first asker's.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Reads {
    /// The first address, the bytes, and who asked.
    ranges: Vec<(u64, u64, Asker)>,
    seen: std::collections::HashSet<(u64, u64)>,
    /// [`FLIPS`] when the first range was noted: the frame the list's
    /// binds were recorded in.
    recorded: u64,
}

/// The reads' counts since the last report: ranges compared and their
/// bytes; ranges that differed, their differing bytes, and of the ranges
/// those in the transient pool; asks left out for no size, for their kind;
/// ranges cut for the card's own memory; ranges that could not be read;
/// asks left out for their width.
#[cfg(feature = "diagnostics")]
static READS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
#[cfg(feature = "diagnostics")]
mod reads {
    pub(super) const RANGES: usize = 0;
    pub(super) const BYTES: usize = 1;
    pub(super) const DIFFER: usize = 2;
    pub(super) const DIFFER_BYTES: usize = 3;
    pub(super) const DIFFER_TRANSIENT: usize = 4;
    pub(super) const NO_SIZE: usize = 5;
    pub(super) const KIND: usize = 6;
    pub(super) const OWN: usize = 7;
    pub(super) const UNREAD: usize = 8;
    pub(super) const WIDE: usize = 9;
    /// The bytes of the widest ask compared.
    pub(super) const WIDEST: u64 = 1 << 20;
    /// The differing ranges said in full between two reports, at most:
    /// this many for each part of the heap, none of them said before (the
    /// ranges of a run's start do not use up the world's).
    pub(super) const SAID_MOST: u32 = 8;
    /// And in a whole run, at most: each differing range is looked for
    /// among those said.
    pub(super) const SAID_IN_ALL: usize = 1024;
    /// The readers the report names, the most differing ranges first.
    pub(super) const READERS_SAID: usize = 16;
}

/// The list being submitted, for the check ([`Reads::check`]): its host
/// queue (`usize::MAX`: not known), whether it is a part a queue held and
/// released, its submission's number (`crate::host::started`), and
/// [`FLIPS`] when its binds were recorded.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Sent {
    queue: usize,
    held: bool,
    number: u64,
    recorded: u64,
}

/// A reader of a differing range in the tally: who asked, the heap's part,
/// the host queue, whether the list was a released part, and whether it was
/// submitted after a flip that followed the recording of its binds.
#[cfg(feature = "diagnostics")]
type ReaderKey = (Asker, &'static str, usize, bool, bool);

/// The differing ranges and their differing bytes since the last report, by
/// reader.
#[cfg(feature = "diagnostics")]
static READS_BY: Mutex<Vec<(ReaderKey, (u64, u64))>> = Mutex::new(Vec::new());

/// The differing ranges said in full so far (their first address and
/// bytes), and how many of each part of the heap since the last report
/// ([`reads::SAID_MOST`]).
#[cfg(feature = "diagnostics")]
type Said = (Vec<(usize, usize)>, Vec<(&'static str, u32)>);
#[cfg(feature = "diagnostics")]
static READS_SAID: Mutex<Said> = Mutex::new((Vec::new(), Vec::new()));

/// Whether the differing range `[a, b)` in `part` is to be said in full:
/// not said before, and its part's count not full.
#[cfg(feature = "diagnostics")]
fn say(number: usize, this_number: usize, piece: &'static str) -> bool {
    let mut said = READS_SAID.lock().unwrap_or_else(|error| error.into_inner());
    let (spans, pieces) = &mut *said;
    if spans.len() >= reads::SAID_IN_ALL || spans.contains(&(number, this_number - number)) {
        return false;
    }
    let location = match pieces.iter().position(|(p, _)| *p == piece) {
        Some(location) => location,
        None => {
            pieces.push((piece, 0));
            pieces.len() - 1
        }
    };
    if pieces[location].1 >= reads::SAID_MOST {
        return false;
    }
    pieces[location].1 += 1;
    spans.push((number, this_number - number));
    true
}

#[cfg(feature = "diagnostics")]
impl Reads {
    /// A bind asks for `len` bytes at title address `address` of the fed
    /// heap (cut to the heap's end), by `ask`, for the program this thread
    /// binds ([`Binding`]).
    pub(crate) fn note(&mut self, address: u64, length: u64, ask: crate::askwhy::Ask) {
        use crate::askwhy::Who;
        if matches!(
            ask.who(),
            Who::RootUav | Who::TableUav | Who::CopyDest | Who::HeapViews | Who::RtWhole
        ) {
            READS[reads::KIND].fetch_add(1, Ordering::Relaxed);
            return;
        }
        let Some(declared) = ask.declared() else {
            READS[reads::NO_SIZE].fetch_add(1, Ordering::Relaxed);
            return;
        };
        let length = length.min(declared);
        if length > reads::WIDEST {
            READS[reads::WIDE].fetch_add(1, Ordering::Relaxed);
            return;
        }
        if length != 0 && self.seen.insert((address, length)) {
            if self.ranges.is_empty() {
                self.recorded = FLIPS.load(Ordering::Relaxed);
            }
            self.ranges
                .push((address, length, (ask.who_words(), PROGRAM.get())));
        }
    }

    /// At the list's submission, before the copies queued are sent: each
    /// range's bytes in title memory against the model, the submission
    /// as this thread prepares it ([`Submitting`], [`Released`]).
    pub(crate) fn check(&mut self) {
        if !self.ranges.is_empty() {
            let (queue, retained) = SUBMITTING.get();
            compare(
                &self.ranges,
                Sent {
                    queue,
                    held: retained,
                    number: host::started(),
                    recorded: self.recorded,
                },
            );
        }
        self.ranges.clear();
        self.seen.clear();
    }

    /// At the list's reset.
    pub(crate) fn reuse(&mut self) {
        use crate::host::Reuse;
        self.ranges.reuse();
        self.seen.reuse();
    }
}

/// Differing bytes less than this far apart are one run.
#[cfg(feature = "diagnostics")]
const RUN_GAP: usize = 16;
/// The runs of a differing range said and followed, at most: its first.
#[cfg(feature = "diagnostics")]
const RUNS: usize = 8;
/// The bytes of title memory kept from a run's start at the submission,
/// against which an announcement's are held ([`Stated::same`]).
#[cfg(feature = "diagnostics")]
const SAMPLE: usize = 16;
/// The flips after a submission over which its differing ranges are
/// followed: as many as a frame heap has buffers at most, so a range of a
/// frame heap is not followed into its buffer's next frame.
#[cfg(feature = "diagnostics")]
const FOLLOW_FLIPS: u64 = 3;
/// The differing ranges followed at once, at most; more are counted.
#[cfg(feature = "diagnostics")]
const FOLLOW_MOST: usize = 4096;

/// An announcement ([`written`]) that covered the first byte of a run of
/// differing bytes after the list's submission.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Stated {
    event: Event,
    /// Whether the list's flight had landed (`crate::host::finished`).
    landed: bool,
    /// Flips between the submission and the announcement.
    flips: u64,
    /// Whether the announcement carried, from the run's start, the bytes
    /// title memory held at the submission: the bytes the list was sent
    /// beside are the ones the title stated final then.
    same: bool,
}

/// A run of differing bytes of a followed range: title memory `[from, to)`,
/// the first [`SAMPLE`] bytes from `from` at the submission (`n` of them),
/// and the first announcement that covered `from`.
#[cfg(feature = "diagnostics")]
struct Run {
    from: usize,
    to: usize,
    now: [u8; SAMPLE],
    n: u8,
    stated: Option<Stated>,
}

/// A differing range of a list's reads, followed from the list's
/// submission until each of its runs is stated or [`FOLLOW_FLIPS`] flips
/// have passed.
#[cfg(feature = "diagnostics")]
struct Followed {
    /// Its number in the lines.
    id: u64,
    /// Whether the range was said in full: its outcome is said too.
    said: bool,
    /// Title memory `[at, at + len)`, in the heap's part `part`.
    at: usize,
    len: usize,
    part: &'static str,
    asker: Asker,
    sent: Sent,
    /// [`FLIPS`] at the submission.
    flip: u64,
    runs: Vec<Run>,
    /// The range's runs beyond those followed.
    more: u32,
}

#[cfg(feature = "diagnostics")]
impl Followed {
    /// The line said when a range said in full is settled.
    fn line(&self) -> String {
        let stated = self.runs.iter().filter(|run| run.stated.is_some()).count();
        let runs: Vec<String> = self
            .runs
            .iter()
            .map(|run| {
                let place = format!("+{:#x} ({} bytes)", run.from - self.at, run.to - run.from);
                match run.stated {
                    None => format!("{place}: not stated"),
                    Some(this_stated) => format!(
                        "{place}: {} {} {} flips after the submission, {} bytes",
                        this_stated.event.words(),
                        if this_stated.landed {
                            "after its flight landed,"
                        } else {
                            "before its flight landed,"
                        },
                        this_stated.flips,
                        if this_stated.same {
                            "the same"
                        } else {
                            "other"
                        },
                    ),
                }
            })
            .collect();
        format!(
            "the fed graphics heap's range {} ({:#x} bytes at {:#x} in {}, read by a {} of {}, submission {}) followed to the \
             title's statements: {stated} of its first {} runs of differing bytes (of {}) stated by the flip {FOLLOW_FLIPS} \
             after the submission: {}",
            self.id,
            self.len,
            self.at,
            self.part,
            self.asker.0,
            program_words(self.asker.1),
            self.sent.number,
            self.runs.len(),
            self.runs.len() + self.more as usize,
            runs.join(", "),
        )
    }
}

/// The outcome of a settled range, by its first run: stated before the
/// list's flight landed (the same bytes, other bytes), after it landed and
/// before the next flip (same, other), by flip [`FOLLOW_FLIPS`] (same,
/// other), or not by then.
#[cfg(feature = "diagnostics")]
const OUTCOMES: usize = 7;

#[cfg(feature = "diagnostics")]
fn outcome(stated: Option<Stated>) -> usize {
    match stated {
        Some(this_stated) if !this_stated.landed => usize::from(!this_stated.same),
        Some(this_stated) if this_stated.flips == 0 => 2 + usize::from(!this_stated.same),
        Some(this_stated) => 4 + usize::from(!this_stated.same),
        None => 6,
    }
}

/// The ranges settled since the last report, by the heap's part, whether
/// the list was submitted after a flip that followed its recording, and
/// whether it was a released part ([`outcome`]); and the differing ranges
/// not followed ([`FOLLOW_MOST`]).
#[cfg(feature = "diagnostics")]
type OutcomeKey = (&'static str, bool, bool);
#[cfg(feature = "diagnostics")]
static SETTLED: Mutex<Vec<(OutcomeKey, [u64; OUTCOMES])>> = Mutex::new(Vec::new());
#[cfg(feature = "diagnostics")]
static UNFOLLOWED: AtomicU64 = AtomicU64::new(0);

/// The differing ranges being followed, under the feed's lock: a range is
/// added at its list's submission ([`compare`]), every announcement queued
/// marks the runs whose first byte it covers ([`Follow::stated`]), and at
/// each flip the ranges whose runs are all stated, or whose
/// [`FOLLOW_FLIPS`] flips have passed, are settled ([`Follow::flipped`]).
#[cfg(feature = "diagnostics")]
struct Follow {
    ranges: Vec<Followed>,
    /// Each followed run's first byte, its range's place in `ranges` and
    /// its place in that range's runs; sorted by the first byte when
    /// `sorted`.
    index: Vec<(usize, u32, u8)>,
    sorted: bool,
    next: u64,
}

#[cfg(feature = "diagnostics")]
impl Follow {
    const fn new() -> Follow {
        Follow {
            ranges: Vec::new(),
            index: Vec::new(),
            sorted: true,
            next: 0,
        }
    }

    /// A differing range `[at, at + now.len())` of a list's reads at its
    /// submission: `runs` its first runs of differing bytes (offsets from
    /// `at`), `more` the others, `now` title memory over it. Its number,
    /// unless [`FOLLOW_MOST`] are followed already.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        location: usize,
        current_time: &[u8],
        piece: &'static str,
        asker: Asker,
        dispatched: Sent,
        runs: &[(usize, usize)],
        more: u32,
        said: bool,
    ) -> Option<u64> {
        if self.ranges.len() >= FOLLOW_MOST {
            UNFOLLOWED.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let identifier = self.next;
        self.next += 1;
        let place = self.ranges.len() as u32;
        let index = &mut self.index;
        let runs = runs
            .iter()
            .enumerate()
            .map(|(this_index, &(origin, destination))| {
                let n = SAMPLE.min(current_time.len() - origin);
                let mut sample = [0; SAMPLE];
                sample[..n].copy_from_slice(&current_time[origin..origin + n]);
                index.push((location + origin, place, this_index as u8));
                Run {
                    from: location + origin,
                    to: location + destination,
                    now: sample,
                    n: n as u8,
                    stated: None,
                }
            })
            .collect();
        self.sorted = false;
        self.ranges.push(Followed {
            id: identifier,
            said,
            at: location,
            len: current_time.len(),
            part: piece,
            asker,
            sent: dispatched,
            flip: FLIPS.load(Ordering::Relaxed),
            runs,
            more,
        });
        Some(identifier)
    }

    /// An announcement `event` of `[from, to)` was queued, its bytes now in
    /// `model` (the heap's from `start`): each followed run whose first
    /// byte it covers and that nothing stated yet is stated by it.
    fn stated(
        &mut self,
        origin: usize,
        destination: usize,
        event: Event,
        model: &[u8],
        begin: usize,
    ) {
        if self.index.is_empty() {
            return;
        }
        if !self.sorted {
            self.index.sort_unstable_by_key(|this_index| this_index.0);
            self.sorted = true;
        }
        let Follow {
            ranges: spans,
            index,
            ..
        } = self;
        let (flips, finished) = (FLIPS.load(Ordering::Relaxed), host::finished());
        let first = index.partition_point(|r| r.0 < origin);
        for &(location, place, this_item) in index[first..]
            .iter()
            .take_while(|item| item.0 < destination)
        {
            let span = &mut spans[place as usize];
            let run = &mut span.runs[usize::from(this_item)];
            if run.stated.is_some() {
                continue;
            }
            let n = usize::from(run.n).min(destination - location);
            run.stated = Some(Stated {
                event,
                landed: finished >= span.sent.number,
                flips: flips.saturating_sub(span.flip),
                same: model[location - begin..location - begin + n] == run.now[..n],
            });
        }
    }

    /// Flip `now` ([`FLIPS`]): the ranges whose runs are all stated, or
    /// whose [`FOLLOW_FLIPS`] flips have passed, are settled and counted;
    /// the lines of those said in full come back.
    fn flipped(&mut self, current_time: u64) -> Vec<String> {
        let mut lines = Vec::new();
        let earlier = self.ranges.len();
        let mut settled = SETTLED.lock().unwrap_or_else(|error| error.into_inner());
        self.ranges.retain(|span| {
            if current_time < span.flip + FOLLOW_FLIPS
                && span.runs.iter().any(|run| run.stated.is_none())
            {
                return true;
            }
            let lookup_key = (span.part, span.flip > span.sent.recorded, span.sent.held);
            let location = match settled.iter().position(|(k, _)| *k == lookup_key) {
                Some(location) => location,
                None => {
                    settled.push((lookup_key, [0; OUTCOMES]));
                    settled.len() - 1
                }
            };
            settled[location].1[outcome(span.runs.first().and_then(|run| run.stated))] += 1;
            if span.said {
                lines.push(span.line());
            }
            false
        });
        if self.ranges.len() != earlier {
            self.index.clear();
            for (place, span) in self.ranges.iter().enumerate() {
                for (this_index, run) in span.runs.iter().enumerate() {
                    self.index.push((run.from, place as u32, this_index as u8));
                }
            }
            self.sorted = false;
        }
        lines
    }
}

/// The ranges a list being submitted reads in the fed heap (the first
/// address, the bytes, who asked), outside the card's own: title memory now
/// against the model, under the feed's lock (every announcement so far is
/// in the model, and its copy goes ahead of the submission). A range that
/// differs is counted by its reader ([`ReaderKey`]), followed ([`Follow`]),
/// and the first [`reads::SAID_MOST`] apart ones of each part since the
/// last report are said with
/// the list's submission, the runs of differing bytes, and sixteen bytes of
/// both from the first that differs.
#[cfg(feature = "diagnostics")]
fn compare(spans: &[(u64, u64, Asker)], sent: Sent) {
    let add = |location: usize, this_number: u64| {
        READS[location].fetch_add(this_number, Ordering::Relaxed);
    };
    let mut feed = feed();
    let Feed {
        heap,
        model,
        follow,
        cards_own,
        regions,
        ..
    } = &mut *feed;
    let (Some(heap), Some(model)) = (heap.as_ref(), model.as_ref()) else {
        return;
    };
    let transient = (
        TRANSIENT[0].load(Ordering::Relaxed) as usize,
        TRANSIENT[1].load(Ordering::Relaxed) as usize,
    );
    let late = FLIPS.load(Ordering::Relaxed).saturating_sub(sent.recorded);
    let mut now: Vec<u8> = Vec::new();
    for &(address, len, asker) in spans {
        let (from, to) = (
            (address as usize).max(heap.start),
            (address.saturating_add(len) as usize).min(heap.end),
        );
        if from >= to {
            continue;
        }
        let pieces = outside(from, to, cards_own.as_slice());
        if pieces
            .iter()
            .map(|&(left, right)| right - left)
            .sum::<usize>()
            < to - from
        {
            add(reads::OWN, 1);
        }
        for (a, b) in pieces {
            now.resize(b - a, 0);
            if !safecopy::copy_known(a as *const u8, now.as_mut_ptr(), b - a)
                && !host::read_title(a as *const u8, &mut now)
            {
                add(reads::UNREAD, 1);
                continue;
            }
            add(reads::RANGES, 1);
            add(reads::BYTES, (b - a) as u64);
            let went = &model[a - heap.start..b - heap.start];
            if now.as_slice() == went {
                continue;
            }
            // The differing bytes, and their runs (offsets from `a`): the
            // first [`RUNS`] kept, the others counted.
            let mut runs: Vec<(usize, usize)> = Vec::new();
            let (mut differing, mut more, mut finish, mut retained) =
                (0u64, 0u32, None::<usize>, false);
            for (index, _) in now
                .iter()
                .zip(went)
                .enumerate()
                .filter(|(_, (x, y))| x != y)
            {
                differing += 1;
                if finish.is_some_and(|this_finish| index < this_finish + RUN_GAP) {
                    if retained && let Some(run) = runs.last_mut() {
                        run.1 = index + 1;
                    }
                } else {
                    retained = runs.len() < RUNS;
                    if retained {
                        runs.push((index, index + 1));
                    } else {
                        more += 1;
                    }
                }
                finish = Some(index + 1);
            }
            let first = runs.first().map_or(0, |this_run| this_run.0);
            let in_transient = (transient.0..transient.1).contains(&a);
            let part = if in_transient {
                "the transient pool"
            } else {
                regions
                    .iter()
                    .find(|region| (region.from..region.to).contains(&a))
                    .map_or("elsewhere in the heap", |this_regions| this_regions.name)
            };
            add(reads::DIFFER, 1);
            add(reads::DIFFER_BYTES, differing);
            add(reads::DIFFER_TRANSIENT, u64::from(in_transient));
            {
                let lookup_key = (asker, part, sent.queue, sent.held, late > 0);
                let mut reads_by = READS_BY.lock().unwrap_or_else(|error| error.into_inner());
                match reads_by.iter_mut().find(|(k, _)| *k == lookup_key) {
                    Some((_, n)) => {
                        n.0 += 1;
                        n.1 += differing;
                    }
                    None => reads_by.push((lookup_key, (1, differing))),
                }
            }
            let said = say(a, b, part);
            let id = follow.add(a, &now, part, asker, sent, &runs, more, said);
            if said {
                let hex = |raw_bytes: &[u8]| {
                    raw_bytes[first..raw_bytes.len().min(first + 16)]
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>()
                };
                let places: Vec<String> = runs
                    .iter()
                    .map(|&(item, this_item)| format!("+{item:#x} ({} bytes)", this_item - item))
                    .collect();
                tracing::warn!(
                    "the fed graphics heap at a list's submission (frame {}, submission {} to the {} queue{}, {late} flips after \
                     its binds were recorded): the {:#x} bytes at {a:#x} in {part} that a {} of {} reads differ from what \
                     went up in {differing} bytes, in {} runs (bytes under {RUN_GAP} apart are one run), the first {}; at \
                     +{first:#x}: went up {}, there now {}; the ask was {len:#x} bytes at {address:#x}; {}",
                    crate::frame::current(),
                    sent.number,
                    queue_words(sent.queue),
                    if sent.held {
                        ", a part held behind a wait and released"
                    } else {
                        ""
                    },
                    b - a,
                    asker.0,
                    program_words(asker.1),
                    runs.len() + more as usize,
                    places.join(", "),
                    hex(went),
                    hex(&now),
                    match id {
                        Some(id) => format!("followed as range {id}"),
                        None => format!("not followed ({FOLLOW_MOST} are)"),
                    },
                );
            }
        }
    }
}

/// A host queue's name for the check's lines.
#[cfg(feature = "diagnostics")]
fn queue_words(queue: usize) -> &'static str {
    if queue == usize::MAX {
        "unknown"
    } else {
        crate::queues::name(queue)
    }
}

/// The diagnostics report's lines of the check ([`CHECKED`], [`READS`],
/// [`SETTLED`]), per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if !check_on() {
        return;
    }
    let [flips, bytes, pages, own] = CHECKED
        .each_ref()
        .map(|item| item.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "the fed graphics heap's check per frame: {flips:.2} flips checked, {bytes:.0} bytes of title memory differing \
         from what went up, in {pages:.1} pages of 4 KiB, {own:.0} of the bytes in the card's own ranges"
    );
    let r = READS
        .each_ref()
        .map(|item| item.swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by = mem::take(&mut *READS_BY.lock().unwrap_or_else(|error| error.into_inner()));
    by.sort_unstable_by_key(|&(_, (spans, _))| std::cmp::Reverse(spans));
    let (named, remainder) = by.split_at(by.len().min(reads::READERS_SAID));
    let mut readers: Vec<String> = named
        .iter()
        .map(
            |&(((who, program), piece, queue, retained, late), (spans, raw_bytes))| {
                format!(
                    "a {who} of {} in {piece}, {} queue{}{}: {spans} ({raw_bytes} bytes)",
                    program_words(program),
                    queue_words(queue),
                    if retained { ", released parts" } else { "" },
                    if late {
                        ", submitted after a flip since their recording"
                    } else {
                        ""
                    },
                )
            },
        )
        .collect();
    if !remainder.is_empty() {
        readers.push(format!(
            "{} other readers: {} ({} bytes)",
            remainder.len(),
            remainder.iter().map(|(_, (n, _))| n).sum::<u64>(),
            remainder.iter().map(|(_, (_, second))| second).sum::<u64>()
        ));
    }
    tracing::debug!(
        "the fed graphics heap's reads at lists' submissions per frame: {:.1} ranges ({:.2} MB) of binds compared with \
         what went up, {:.2} differing ({:.1} bytes), {:.2} of them in the transient pool; not compared: {:.1} asks with \
         no size, {:.1} of what the card writes or of a whole copy, {:.1} wider than {} bytes, {:.2} ranges cut for the \
         card's own memory, {:.2} not readable; differing since the last line, by reader (ranges, not per frame): [{}]; \
         said in full since the start {} (at most {} apart ones of each part between two lines)",
        r[reads::RANGES],
        r[reads::BYTES] / 1e6,
        r[reads::DIFFER],
        r[reads::DIFFER_BYTES],
        r[reads::DIFFER_TRANSIENT],
        r[reads::NO_SIZE],
        r[reads::KIND],
        r[reads::WIDE],
        reads::WIDEST,
        r[reads::OWN],
        r[reads::UNREAD],
        readers.join(", "),
        READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).0.len(),
        reads::SAID_MOST,
    );
    READS_SAID
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .1
        .clear();
    let settled = mem::take(&mut *SETTLED.lock().unwrap_or_else(|error| error.into_inner()));
    let settled: Vec<String> = settled
        .iter()
        .map(|&((piece, late, retained), item)| {
            format!(
                "{piece}, lists submitted {}{}: before their flights landed {}/{}, after and before the next flip {}/{}, by \
                 flip {FOLLOW_FLIPS} {}/{}, not stated {}",
                if late { "after a flip since their recording" } else { "in the frame they were recorded in" },
                if retained { ", released parts" } else { "" },
                item[0],
                item[1],
                item[2],
                item[3],
                item[4],
                item[5],
                item[6],
            )
        })
        .collect();
    tracing::debug!(
        "the fed graphics heap's differing ranges settled since the last line (ranges, not per frame), by the first \
         announcement after the submission that covered the first byte of their first run of differing bytes, the \
         same/other bytes as title memory held there at the submission: [{}]; {} differing ranges not followed",
        settled.join("; "),
        UNFOLLOWED.swap(0, Ordering::Relaxed),
    );
}

/// For the frame line, when the heap is fed: per frame, the copies queued
/// and their megabytes by [`Event`], the ranges refused and dropped, and
/// the microseconds announcements held the feed's lock. (What the copy
/// queue was sent, and the submissions put behind it: `crate::host`
/// `copy_line`.)
pub(crate) fn line(frames: f64) {
    let c: [u64; 2 * EVENTS + 6] = array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    if !made() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    fastcopy::line(frames);
    let n = |number: u64| number as f64 / frames;
    let mb = |number: u64| number as f64 / 1e6 / frames;
    let callback = |event: Event| (n(c[2 * event as usize]), mb(c[2 * event as usize + 1]));
    let [w, f, r, k, t, m, p, i, l] = [
        Event::WriteBack,
        Event::Flip,
        Event::TransientRelease,
        Event::TransientKick,
        Event::TransientRetired,
        Event::Material,
        Event::RecordPool,
        Event::InstanceLists,
        Event::Layer,
    ]
    .map(callback);
    tracing::debug!(
        "the fed graphics heap per frame: copies queued (MB) at cache write-backs {:.1} ({:.2}), the frame heaps' flip \
         {:.1} ({:.2}), transient releases {:.1} ({:.2}), transient kicks {:.1} ({:.2}), retired transient pages still held at an \
         enqueue {:.1} ({:.2}), the material constants {:.1} \
         ({:.2}), the record pool {:.1} ({:.2}), views' instance lists {:.1} ({:.2}), writes of ours {:.1} ({:.2}); ranges refused in the card's own \
         memory {:.2} ({:.3} MB), dropped before \
         the card buffer was made {:.2} ({:.3} MB); the feed's lock held by announcements {:.0} microseconds; reads of \
         title memory that faulted {:.2}",
        w.0,
        w.1,
        f.0,
        f.1,
        r.0,
        r.1,
        k.0,
        k.1,
        t.0,
        t.1,
        m.0,
        m.1,
        p.0,
        p.1,
        i.0,
        i.1,
        l.0,
        l.1,
        n(c[REFUSED]),
        mb(c[REFUSED + 1]),
        n(c[DROPPED]),
        mb(c[DROPPED + 1]),
        n(c[HELD_US]),
        n(c[FAULTED]),
    );
    lie_line(frames);
    inplace::line(frames);
    heapahead::report(frames);
}

/// How the copies of the sends since the last line lie in the card buffer
/// ([`lie`]): sends, their copies; of the copies, sorted by where they go
/// in their send and each held against the furthest byte those before it
/// reach, those that begin before it, at it (and of these, those whose
/// upload piece also begins where that copy's ends), within [`LIE_NEAR`]
/// bytes behind it and those bytes, within [`LIE_CLOSE`] and those bytes,
/// and further.
static LIE: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
const LIE_NEAR: u64 = 64;
const LIE_CLOSE: u64 = 4096;

/// Counts how the copies of one send lie in the card buffer ([`LIE`]), for
/// what fewer and larger copies could be: copies that touch are one copy
/// if their upload pieces touch as well; copies with a gap between are one
/// only by a copy that writes the gap too.
fn lie(queued: &[Queued]) {
    let mut order: Vec<&Queued> = queued.iter().collect();
    order.sort_unstable_by_key(|this_order| this_order.at);
    let mut counts = [0u64; 10];
    (counts[0], counts[1]) = (1, order.len() as u64);
    // The copy before that reaches furthest.
    let mut reach: Option<&Queued> = None;
    for item in order {
        if let Some(this_reach) = reach {
            let finish = this_reach.at + this_reach.len;
            match item.at.checked_sub(finish) {
                None => counts[2] += 1,
                Some(0) => {
                    counts[3] += 1;
                    counts[4] += u64::from(
                        item.buffer == this_reach.buffer
                            && item.offset == this_reach.offset + this_reach.len,
                    );
                }
                Some(gap) if gap <= LIE_NEAR => {
                    (counts[5], counts[6]) = (counts[5] + 1, counts[6] + gap)
                }
                Some(gap) if gap <= LIE_CLOSE => {
                    (counts[7], counts[8]) = (counts[7] + 1, counts[8] + gap)
                }
                Some(_) => counts[9] += 1,
            }
            if item.at + item.len <= finish {
                continue;
            }
        }
        reach = Some(item);
    }
    for (running_sum, total) in LIE.iter().zip(counts) {
        running_sum.fetch_add(total, Ordering::Relaxed);
    }
}

/// Behind [`line`], where sends were counted ([`lie`]).
fn lie_line(frames: f64) {
    let c = LIE
        .each_ref()
        .map(|item| item.swap(0, Ordering::Relaxed) as f64 / frames);
    if c[0] == 0.0 {
        return;
    }
    tracing::info!(
        "the fed graphics heap's copies by where they lie (VELO_CARD_TIMES), per frame: {:.1} sends of {:.1} copies; sorted by where they go in their send, each against the furthest byte those before it reach: {:.1} begin          before it, {:.1} at it ({:.1} of them with their upload pieces touching too), {:.1} within {LIE_NEAR} bytes          behind it ({:.0} bytes between), {:.1} within {LIE_CLOSE} ({:.1} KB between), {:.1} further; the first of          each send and those further make {:.1} blocks",
        c[0],
        c[1],
        c[2],
        c[3],
        c[4],
        c[5],
        c[6],
        c[7],
        c[8] / 1e3,
        c[9],
        c[0] + c[9],
    );
}

/// Whether copies or direct ReBAR BAR1 writes wait for a submission ([`send`]).
pub(crate) fn queued() -> bool {
    QUEUED.load(Ordering::Acquire)
        || DIRECT_DIRTY.load(Ordering::Acquire)
        || COALESCE_PENDING.load(Ordering::Acquire) != 0
        || (MAPPED_BASE.load(Ordering::Acquire) != 0 && any_in_flight_either())
}

/// Drains queued fed-heap copies for submission `number` so `Host::submit`
/// can batch them with disjoint `small_send` copies in one `copy_send` call.
pub(crate) fn take_for_send(number: u64) -> Option<(Vec<Queued>, ID3D12Resource)> {
    let _drain = DRAIN_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if COALESCE_PENDING.load(Ordering::Acquire) != 0 {
        flush_all_coalesce();
    }
    if MAPPED_BASE.load(Ordering::Acquire) != 0 && !QUEUED.load(Ordering::Acquire) {
        DIRECT_DIRTY.store(false, Ordering::Release);
        let slot = EPOCH.fetch_xor(1, Ordering::SeqCst) & 1;
        wait_in_flight(slot);
        return None;
    }
    let (queued, buffer, wait_slot) = {
        let mut feed = feed();
        let (queued, wait_slot) = feed.take_queue(number);
        let heap = feed.heap.as_ref()?;
        (queued, heap.shadow.buffer.clone(), wait_slot)
    };
    if let Some(slot) = wait_slot {
        wait_in_flight(slot);
    }
    drop(_drain);
    if queued.is_empty() {
        return None;
    }
    if cardzones::times() {
        lie(&queued);
    }
    Some((queued, buffer))
}

/// Ahead of host submission `number`'s lists: every copy queued so far goes
/// to the copy queue (`Host::copy_send`), in the order queued, the staging
/// pieces taken by `number`. The submission's queue goes behind them where
/// its lists are sent (`Host::behind_copies`).
pub(crate) fn send(host: &Host, number: u64) {
    let _drain = DRAIN_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if COALESCE_PENDING.load(Ordering::Acquire) != 0 {
        flush_all_coalesce();
    }
    if MAPPED_BASE.load(Ordering::Acquire) != 0 && !QUEUED.load(Ordering::Acquire) {
        DIRECT_DIRTY.store(false, Ordering::Release);
        let slot = EPOCH.fetch_xor(1, Ordering::SeqCst) & 1;
        wait_in_flight(slot);
        return;
    }
    let (queued, buffer, wait_slot) = {
        let mut feed = feed();
        let (queued, wait_slot) = feed.take_queue(number);
        let Some(heap) = &feed.heap else { return };
        (queued, heap.shadow.buffer.clone(), wait_slot)
    };
    if let Some(slot) = wait_slot {
        wait_in_flight(slot);
    }
    drop(_drain);
    if queued.is_empty() {
        return;
    }
    if cardzones::times() {
        lie(&queued);
    }
    let copies: Vec<CopyUp> = queued
        .iter()
        .map(|this_queued| CopyUp {
            class: CopyClass::Heap,
            to: buffer.clone(),
            from: this_queued.buffer.clone(),
            offset: this_queued.offset,
            at: this_queued.at,
            len: this_queued.len,
            upload_guard: None,
        })
        .collect();
    host.copy_send(number, &copies);
    // A buffer of its own is kept in the upload pool or retired until this
    // submission has finished; an arena's piece by its arena; in-place
    // section buffers deduplicated once per submission.
    let mut in_place: Vec<ID3D12Resource> = Vec::new();
    for item in queued {
        if item.inplace {
            use windows::core::Interface;
            if !in_place
                .iter()
                .any(|this_in_place| this_in_place.as_raw() == item.buffer.as_raw())
            {
                in_place.push(item.buffer);
            }
        } else if item.arena.is_none() {
            if let Some(buf) = keep::keep(item.buffer, number) {
                host::retire_release(0, buf);
            }
        }
    }
    host::retire_release_many(in_place.into_iter().map(|buf| (0, buf)));
}

#[cfg(test)]
mod fast_copy_tests {
    use super::*;
    use std::ptr;
    use std::time::Duration;

    const PAGE: usize = 4096;

    fn plain_copy(source: usize, target: *mut u8, length: usize) {
        unsafe { ptr::copy_nonoverlapping(source as *const u8, target, length) };
    }

    fn plain_in_place(source: usize, target: *mut u8, length: usize) -> bool {
        plain_copy(source, target, length);
        true
    }

    const PLAIN: Copiers = Copiers {
        in_place: plain_in_place,
        read_or_zero: plain_copy,
    };

    static BUDGETS: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());

    fn readable(source: usize, length: usize) -> bool {
        let mut budgets = BUDGETS.lock().unwrap();
        for page in source / PAGE..=(source + length - 1) / PAGE {
            if let Some(this_budgets) = budgets
                .iter_mut()
                .find(|allowance| allowance.0 == page && allowance.1 > 0)
            {
                this_budgets.1 -= 1;
                return false;
            }
        }
        true
    }

    fn oracle_in_place(source: usize, target: *mut u8, length: usize) -> bool {
        if readable(source, length) {
            return plain_in_place(source, target, length);
        }
        unsafe { ptr::write_bytes(target, 0xee, length / 2) };
        false
    }

    fn oracle_read_or_zero(source: usize, target: *mut u8, length: usize) {
        if readable(source, length) {
            plain_copy(source, target, length);
        } else {
            unsafe { ptr::write_bytes(target, 0, length) };
        }
    }

    const ORACLE: Copiers = Copiers {
        in_place: oracle_in_place,
        read_or_zero: oracle_read_or_zero,
    };

    fn noise(length: usize, random_seed: u64) -> Vec<u8> {
        let mut x = random_seed | 1;
        (0..length)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    fn serial_direct(
        spans: &[(usize, usize, Event)],
        (begin, stop, mapped): (usize, usize, usize),
        owned: &[(usize, usize)],
        copier: Copiers,
        tally: &mut Vec<(usize, u64)>,
    ) {
        for &(address, length, event) in spans {
            if length == 0 {
                continue;
            }
            let finish = address.saturating_add(length);
            if address >= stop || finish <= begin {
                continue;
            }
            let (origin, destination) = (address.max(begin), finish.min(stop));
            let mut retained = 0usize;
            for_each_outside(origin, destination, owned, |first, second| {
                let target = (mapped + (first - begin)) as *mut u8;
                if !(copier.in_place)(first, target, second - first) {
                    tally.push((FAULTED, 1));
                    (copier.read_or_zero)(first, target, second - first);
                }
                retained += second - first;
                tally.push((2 * event as usize, 1));
                tally.push((2 * event as usize + 1, (second - first) as u64));
                true
            });
            if retained < destination - origin {
                tally.push((REFUSED, 1));
                tally.push((REFUSED + 1, (destination - origin - retained) as u64));
            }
        }
    }

    struct Case {
        title: Vec<u8>,
        own: Vec<(usize, usize)>,
        ranges: Vec<(usize, usize, Event)>,
    }

    fn case(random_seed: u64) -> Case {
        let title = noise(3 << 20, random_seed);
        let begin = title.as_ptr() as usize;
        let stop = begin + title.len();
        let mut x = random_seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut following = |most: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x as usize) % most
        };
        let mut owned = Vec::new();
        let mut location = begin + following(1 << 16);
        while location < stop - (1 << 16) {
            let length = PAGE + following(40_000);
            owned.push((location, (location + length).min(stop)));
            location += length + 1 + following(400_000);
        }
        let events = [
            Event::TransientRelease,
            Event::TransientRetired,
            Event::WriteBack,
        ];
        let mut spans = Vec::new();
        let mut location = begin - 100;
        while location < stop - 300_000 {
            let length = 1 + following(300_000);
            spans.push((location, length, events[spans.len() % 3]));
            location += length + PAGE + following(50_000);
        }
        spans.push((location, 200_000, Event::TransientRelease));
        spans.push((begin - 8192, 4096, Event::TransientRetired));
        spans.push((stop + 300_000, 4096, Event::TransientRetired));
        spans.push((begin + 77, 0, Event::TransientRelease));
        for index in (1..spans.len()).rev() {
            spans.swap(index, following(index + 1));
        }
        Case {
            title,
            own: owned,
            ranges: spans,
        }
    }

    fn heap_of(case: &Case, card: &mut [u8]) -> (usize, usize, usize) {
        let begin = case.title.as_ptr() as usize;
        (begin, begin + case.title.len(), card.as_mut_ptr() as usize)
    }

    fn shared_land(
        case: &Case,
        pool: &'static fastcopy::Pool,
        copier: Copiers,
    ) -> (Vec<u8>, Vec<(usize, u64)>, bool, Option<bool>) {
        let mut card = vec![0x5au8; case.title.len()];
        let heap = heap_of(case, &mut card);
        let mut chosen_plan = Plan::default();
        let met = direct_plan(&case.ranges, heap, &case.own, &mut chosen_plan);
        let mut tally = Vec::new();
        let shared = land(&chosen_plan, 0, pool, copier, |location, n| {
            tally.push((location, n))
        });
        (card, tally, met, shared)
    }

    fn serial_land(case: &Case, copier: Copiers) -> (Vec<u8>, Vec<(usize, u64)>) {
        let mut card = vec![0x5au8; case.title.len()];
        let heap = heap_of(case, &mut card);
        let mut tally = Vec::new();
        serial_direct(&case.ranges, heap, &case.own, copier, &mut tally);
        (card, tally)
    }

    fn leaked(helpers: usize) -> &'static fastcopy::Pool {
        Box::leak(Box::new(fastcopy::Pool::new(
            helpers,
            Duration::from_micros(50),
        )))
    }

    fn plan_of(case: &Case) -> Plan {
        let mut chosen_plan = Plan::default();
        let begin = case.title.as_ptr() as usize;
        direct_plan(
            &case.ranges,
            (begin, begin + case.title.len(), 0x1000),
            &case.own,
            &mut chosen_plan,
        );
        chosen_plan
    }

    #[test]
    fn shared_landing_matches_the_serial_fast_path_byte_for_byte_and_count_for_count() {
        for helpers in [0, 1, 3] {
            let pool = leaked(helpers);
            for random_seed in 1..5u64 {
                let case_result = case(random_seed);
                assert!(!fastcopy::overlapping(&plan_of(&case_result).pieces));
                let (expected, want_tally) = serial_land(&case_result, PLAIN);
                let (actual, got_tally, met, shared) = shared_land(&case_result, pool, PLAIN);
                assert!(met);
                assert_eq!(
                    shared.is_some(),
                    helpers > 0,
                    "helpers {helpers} seed {random_seed}"
                );
                assert!(
                    expected == actual,
                    "helpers {helpers} seed {random_seed}: card bytes differ"
                );
                assert_eq!(
                    want_tally, got_tally,
                    "helpers {helpers} seed {random_seed}: counts differ"
                );
            }
        }
    }

    #[test]
    fn shared_landing_through_the_fault_safe_copier_matches_the_serial_one() {
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let pool = leaked(2);
        let real = Copiers {
            in_place: copy_in_place,
            read_or_zero,
        };
        for random_seed in 7..9u64 {
            let case_result = case(random_seed);
            let (expected, want_tally) = serial_land(&case_result, real);
            let (actual, got_tally, _, shared) = shared_land(&case_result, pool, real);
            assert!(shared.is_some());
            assert!(expected == actual, "seed {random_seed}: card bytes differ");
            assert_eq!(want_tally, got_tally);
        }
    }

    fn with_budgets<R>(budgets: &[(usize, u32)], callback: impl FnOnce() -> R) -> R {
        *BUDGETS.lock().unwrap() = budgets.to_vec();
        let f_result = callback();
        BUDGETS.lock().unwrap().clear();
        f_result
    }

    #[test]
    fn a_faulted_piece_gets_one_in_place_attempt_then_its_fallback_in_serial_order() {
        let case_result = case(21);
        let chosen_plan = plan_of(&case_result);
        let mut big = chosen_plan
            .pieces
            .iter()
            .filter(|piece| piece.len > 8 * PAGE)
            .map(|piece| piece.src);
        let (single, two, three) = (
            big.next().unwrap(),
            big.next().unwrap(),
            big.next().unwrap(),
        );
        let page = |number: usize| number / PAGE;
        let fail_once = [(page(single + 2 * PAGE), 1)];
        let fail_twice = [(page(single + 2 * PAGE), 2)];
        let scenarios: [&[(usize, u32)]; 4] = [
            &fail_once,
            &fail_twice,
            &[(page(single + 2 * PAGE), u32::MAX)],
            &[
                (page(single + 2 * PAGE), 1),
                (page(two), 2),
                (page(three + PAGE), 1),
                (page(three + 5 * PAGE), 1),
            ],
        ];
        let (clean, _) = serial_land(&case_result, PLAIN);
        let once = with_budgets(&fail_once, || serial_land(&case_result, ORACLE).0);
        let twice = with_budgets(&fail_twice, || serial_land(&case_result, ORACLE).0);
        assert!(
            once == clean && twice != clean,
            "fail-once must land the bytes and fail-twice zeros"
        );
        for helpers in [0, 2] {
            let pool = leaked(helpers);
            for (index, budgets) in scenarios.iter().enumerate() {
                let (expected, want_tally) =
                    with_budgets(budgets, || serial_land(&case_result, ORACLE));
                let (actual, got_tally, _, shared) =
                    with_budgets(budgets, || shared_land(&case_result, pool, ORACLE));
                assert!(
                    want_tally.contains(&(FAULTED, 1)),
                    "scenario {index}: nothing faulted"
                );
                assert_eq!(shared.is_some(), helpers > 0);
                assert!(
                    expected == actual,
                    "helpers {helpers} scenario {index}: card bytes differ"
                );
                assert_eq!(
                    want_tally, got_tally,
                    "helpers {helpers} scenario {index}: counts differ"
                );
            }
        }
        let mut doubled = case(22);
        let first = (
            doubled.title.as_ptr() as usize + 0x10_0000,
            16 * PAGE,
            Event::TransientRetired,
        );
        doubled.ranges = vec![
            first,
            (first.0 + PAGE, PAGE, Event::TransientRetired),
            first,
        ];
        doubled.own.clear();
        let budgets = [(page(first.0 + PAGE), 2)];
        let pool = leaked(2);
        let (expected, want_tally) = with_budgets(&budgets, || serial_land(&doubled, ORACLE));
        let (actual, got_tally, _, shared) =
            with_budgets(&budgets, || shared_land(&doubled, pool, ORACLE));
        assert!(
            shared.is_none(),
            "a batch writing one byte twice is not shared"
        );
        assert!(expected == actual && want_tally == got_tally);
    }

    #[test]
    fn only_two_or_more_pieces_apart_in_card_and_title_pages_reaching_min_are_shareable() {
        let location = |number: usize, length: usize| fastcopy::Piece {
            src: 0x10_0000 + number,
            dst: 0x90_0000 + number,
            len: length,
        };
        assert!(!shareable(&[], 0));
        assert!(!shareable(&[location(0, 1 << 20)], 0));
        assert!(shareable(&[location(0, 300), location(PAGE, 700)], 1000));
        assert!(!shareable(&[location(0, 300), location(PAGE, 700)], 1001));
        assert!(!shareable(&[location(0, 300), location(300, 700)], 0));
        let far = fastcopy::Piece {
            src: 0x20_0000,
            dst: 0x90_0000 + 299,
            len: 10,
        };
        assert!(!shareable(&[location(0, 300), far], 0));
        assert!(shareable(&[location(0, 299), far], 0));
    }

    #[test]
    fn a_batch_not_shared_goes_range_by_range_in_order_and_a_shared_one_not_again() {
        let spans = [
            (0x1000, 0x400, Event::TransientRelease),
            (0x9000, 0, Event::TransientRetired),
            (0x1000, 0x400, Event::TransientRetired),
        ];
        let mut dispatched = Vec::new();
        assert!(!routed(
            &spans,
            |_| false,
            |a, n, e| dispatched.push((a, n, e))
        ));
        assert_eq!(dispatched, spans.to_vec());
        let mut offered = Vec::new();
        dispatched.clear();
        assert!(routed(
            &spans,
            |r| {
                offered.extend_from_slice(r);
                true
            },
            |a, n, e| dispatched.push((a, n, e))
        ));
        assert_eq!(offered, spans.to_vec());
        assert!(dispatched.is_empty());
    }

    #[test]
    fn only_a_direct_unchecked_batch_of_at_least_min_bytes_is_shared() {
        assert!(shares(0x2000, 0x9000, false, 1000, 1000));
        assert!(shares(0x2000, 0x9000, false, 1001, 1000));
        assert!(!shares(0x2000, 0x9000, false, 999, 1000));
        assert!(!shares(0, 0x9000, false, 1 << 30, 1000));
        assert!(!shares(0x2000, 0, false, 1 << 30, 1000));
        assert!(!shares(0x2000, 0x9000, true, 1 << 30, 1000));
        assert_eq!(
            batch_bytes(&[(0, usize::MAX, Event::Layer), (0, 5, Event::Layer)]),
            usize::MAX
        );
        assert_eq!(
            batch_bytes(&[(0, 7, Event::Layer), (0, 5, Event::Layer)]),
            12
        );
    }

    #[test]
    fn ranges_wholly_outside_the_heap_meet_nothing_and_copy_nothing() {
        let title = noise(1 << 16, 3);
        let begin = title.as_ptr() as usize;
        let stop = begin + title.len();
        let spans = [
            (begin - 4096, 4096, Event::TransientRetired),
            (stop, 1 << 20, Event::TransientRelease),
            (begin + 64, 0, Event::TransientRelease),
        ];
        let mut chosen_plan = Plan::default();
        assert!(!direct_plan(
            &spans,
            (begin, stop, 0x1000),
            &[],
            &mut chosen_plan
        ));
        assert!(chosen_plan.pieces.is_empty() && chosen_plan.steps.is_empty());
    }

    #[test]
    fn a_range_under_the_cards_own_memory_is_refused_there_and_counted() {
        let begin = 0x100_0000usize;
        let stop = begin + 0x10_0000;
        let mapped = 0x900_0000usize;
        let owned = [
            (begin + 0x100, begin + 0x200),
            (begin + 0x800, begin + 0x900),
        ];
        let mut chosen_plan = Plan::default();
        assert!(direct_plan(
            &[(begin, 0x1000, Event::TransientRetired)],
            (begin, stop, mapped),
            &owned,
            &mut chosen_plan
        ));
        assert_eq!(
            chosen_plan.pieces,
            vec![
                fastcopy::Piece {
                    src: begin,
                    dst: mapped,
                    len: 0x100
                },
                fastcopy::Piece {
                    src: begin + 0x200,
                    dst: mapped + 0x200,
                    len: 0x600
                },
                fastcopy::Piece {
                    src: begin + 0x900,
                    dst: mapped + 0x900,
                    len: 0x700
                },
            ]
        );
        let e = 2 * Event::TransientRetired as usize;
        let (c, n) = (Step::Copy, Step::Count);
        assert_eq!(
            chosen_plan.steps,
            vec![
                c(0),
                n(e, 1),
                n(e + 1, 0x100),
                c(1),
                n(e, 1),
                n(e + 1, 0x600),
                c(2),
                n(e, 1),
                n(e + 1, 0x700),
                n(REFUSED, 1),
                n(REFUSED + 1, 0x200)
            ]
        );
    }
}

#[cfg(test)]
mod coalesce_tests {
    use super::*;
    use std::ptr;
    use std::sync::Barrier;
    use std::sync::mpsc;

    /// Serializes integration tests that assert exact buffering/flush timing
    /// against the shared `COALESCE_SLOTS` / `COALESCE_FLUSHES` globals.
    static COALESCE_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn pattern(length: usize, random_seed: u8) -> Vec<u8> {
        (0..length)
            .map(|index| random_seed.wrapping_add((index.wrapping_mul(31) ^ (index >> 3)) as u8))
            .collect()
    }

    fn apply_buf(
        buffer: &mut CoalesceBuf,
        card: &mut [u8],
        flushes: &mut usize,
        vram_off: usize,
        raw_bytes: &[u8],
    ) {
        if !buffer.can_fit_data(vram_off, raw_bytes.len()) {
            *flushes += 1;
            buffer
                .drain_runs(|off, payload| card[off..off + payload.len()].copy_from_slice(payload));
        }
        buffer.insert_with(vram_off, raw_bytes.len(), |target, length| unsafe {
            ptr::copy_nonoverlapping(raw_bytes.as_ptr(), target, length);
        });
    }

    #[test]
    fn coalesce_buf_contiguous_merges_into_single_run() {
        let mut buffer = Box::new(CoalesceBuf::new());
        let mut card = vec![0xA5u8; 4096];
        let mut flushes = 0usize;
        let mut expected = card.clone();

        for index in 0..16usize {
            let chunk = pattern(64, (index as u8).wrapping_mul(7).wrapping_add(1));
            let off = 128 + index * 64;
            expected[off..off + 64].copy_from_slice(&chunk);
            apply_buf(&mut buffer, &mut card, &mut flushes, off, &chunk);
        }

        assert_eq!(
            flushes, 0,
            "contiguous writes under 16 KiB must not flush early"
        );
        assert_eq!(
            buffer.run_count, 1,
            "16 contiguous writes must merge into 1 run"
        );
        assert_eq!(buffer.data_used, 16 * 64);

        let mut emitted = Vec::new();
        buffer.drain_runs(|off, payload| {
            emitted.push((off, payload.len()));
            card[off..off + payload.len()].copy_from_slice(payload);
        });
        assert_eq!(emitted, vec![(128, 16 * 64)]);
        assert_eq!(card, expected);
    }

    #[test]
    fn coalesce_buf_overlapping_overwrites_preserve_exact_order() {
        let mut buffer = Box::new(CoalesceBuf::new());
        let mut card = vec![0x5Au8; 4096];
        let mut flushes = 0usize;
        let mut expected = card.clone();

        let writes: &[(usize, Vec<u8>)] = &[
            // Initial run [100..228)
            (100, vec![0x11; 128]),
            // Contained overwrite [132..196) -> merges in-place
            (132, vec![0x22; 64]),
            // Forward-extending overlap [196..260) -> extends [100..260)
            (196, vec![0x33; 64]),
            // Partial forward overlap extending further [240..300) -> extends [100..300)
            (240, vec![0x44; 60]),
            // Backward straddling overlap [80..150) -> FIFO run after [100..300)
            (80, vec![0x55; 70]),
            // Disjoint write [1024..1088)
            (1024, vec![0x66; 64]),
            // Interleaved overwrite hitting earlier range [120..210)
            (120, vec![0x77; 90]),
            // Contiguous extend onto the interleaved overwrite [210..250)
            (210, vec![0x88; 40]),
        ];

        for (off, raw_bytes) in writes {
            expected[*off..*off + raw_bytes.len()].copy_from_slice(raw_bytes);
            apply_buf(&mut buffer, &mut card, &mut flushes, *off, raw_bytes);
        }

        assert_eq!(flushes, 0);
        // Runs: [100..300), [80..150), [1024..1088), [120..250) -> 4 runs total
        assert_eq!(buffer.run_count, 4);

        buffer.drain_runs(|off, payload| card[off..off + payload.len()].copy_from_slice(payload));
        assert_eq!(
            card, expected,
            "FIFO replay must match exact sequential overwrite order"
        );
    }

    #[test]
    fn coalesce_buf_preserves_unannounced_gaps_and_flushes_on_run_overflow() {
        let mut buffer = Box::new(CoalesceBuf::new());
        let mut card = vec![0xEEu8; 64 * 1024];
        let mut flushes = 0usize;
        let mut expected = card.clone();

        // Fill all COALESCE_MAX_RUNS (64) disjoint runs separated by 128-byte gaps.
        for index in 0..COALESCE_MAX_RUNS {
            let off = index * 256;
            let raw_bytes = pattern(64, index as u8 + 1);
            expected[off..off + 64].copy_from_slice(&raw_bytes);
            apply_buf(&mut buffer, &mut card, &mut flushes, off, &raw_bytes);
        }
        assert_eq!(flushes, 0);
        assert_eq!(buffer.run_count, COALESCE_MAX_RUNS);

        // 65th disjoint write (gap-run overflow) triggers exactly 1 flush of all 64 prior runs.
        let extra_off = COALESCE_MAX_RUNS * 256;
        let extra_bytes = pattern(64, 0xCC);
        expected[extra_off..extra_off + 64].copy_from_slice(&extra_bytes);
        apply_buf(
            &mut buffer,
            &mut card,
            &mut flushes,
            extra_off,
            &extra_bytes,
        );

        assert_eq!(
            flushes, 1,
            "65th disjoint run must trigger a single batch flush"
        );
        assert_eq!(buffer.run_count, 1);
        // Unannounced gaps between the first 64 runs must remain untouched 0xEE sentinels.
        for index in 0..COALESCE_MAX_RUNS {
            let gap_start = index * 256 + 64;
            assert!(
                card[gap_start..gap_start + 192]
                    .iter()
                    .all(|&item| item == 0xEE),
                "gap after run {index} was clobbered"
            );
        }

        buffer.drain_runs(|off, payload| card[off..off + payload.len()].copy_from_slice(payload));
        assert_eq!(card, expected);
    }

    #[test]
    fn coalesce_buf_ring_byte_overflow_flushes_and_preserves_all_bytes() {
        let mut buffer = Box::new(CoalesceBuf::new());
        let total_chunks = 70usize; // 70 * 255 = 17,850 > 16,384 (COALESCE_CAP)
        let mut card = vec![0x00u8; total_chunks * 255 + 512];
        let mut expected = card.clone();
        let mut flushes = 0usize;

        for index in 0..total_chunks {
            let off = index * 255;
            let raw_bytes = pattern(255, (index as u8).wrapping_mul(13).wrapping_add(3));
            expected[off..off + 255].copy_from_slice(&raw_bytes);
            apply_buf(&mut buffer, &mut card, &mut flushes, off, &raw_bytes);
            if index == 63 {
                // 64 * 255 = 16,320 <= 16,384: still fits in 1 merged run!
                assert_eq!(flushes, 0);
                assert_eq!(buffer.run_count, 1);
                assert_eq!(buffer.data_used, 64 * 255);
            } else if index == 64 {
                // 65th 255-byte write overflows 16 KiB -> flushes 16,320 B under 1 flush!
                assert_eq!(flushes, 1);
                assert_eq!(buffer.run_count, 1);
                assert_eq!(buffer.data_used, 255);
                assert_eq!(&card[..64 * 255], &expected[..64 * 255]);
            }
        }
        assert_eq!(flushes, 1);
        buffer.drain_runs(|off, payload| card[off..off + payload.len()].copy_from_slice(payload));
        assert_eq!(card, expected);
    }

    #[test]
    fn rebar_fast_coalesces_snapshots_handles_range_mismatch_and_explicit_flush() {
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _lock = COALESCE_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        flush_all_coalesce();

        let mut title = pattern(64 * 1024, 0x21);
        let mut card_a = vec![0xCCu8; 64 * 1024];
        let mut card_b = vec![0xDDu8; 64 * 1024];
        let begin = title.as_ptr() as usize;
        let stop = begin + title.len();
        let mapped_a = card_a.as_mut_ptr() as usize;
        let mapped_b = card_b.as_mut_ptr() as usize;

        let before_flushes = COALESCE_FLUSHES.load(Ordering::Relaxed);

        // 16 contiguous 64-byte writes + snapshot isolation against later title mutation.
        let snapshot_0_1024 = title[0..1024].to_vec();
        for index in 0..16usize {
            let address = begin + index * 64;
            written_rebar_fast(
                begin,
                stop,
                mapped_a,
                address,
                address + 64,
                Event::WriteBack,
            );
        }
        // Mutate title memory AFTER written_rebar_fast but BEFORE flush: VRAM must receive snapshot!
        title[0..1024].fill(0xFF);

        assert_eq!(
            COALESCE_FLUSHES.load(Ordering::Relaxed),
            before_flushes,
            "writes must remain buffered"
        );
        assert!(
            COALESCE_PENDING.load(Ordering::Acquire) != 0,
            "COALESCE_PENDING must reflect buffered data"
        );
        assert!(
            queued(),
            "queued() must return true while coalesce slot is pending"
        );
        assert!(
            card_a[0..1024].iter().all(|&item| item == 0xCC),
            "VRAM should not be written before flush"
        );

        // Explicit list-close flush flushes all 16 merged writes under ONE enter_epoch + sfence.
        flush_current_thread();
        assert_eq!(COALESCE_FLUSHES.load(Ordering::Relaxed), before_flushes + 1);
        assert_eq!(&card_a[0..1024], &snapshot_0_1024[..]);
        assert!(
            card_a[1024..2048].iter().all(|&item| item == 0xCC),
            "untouched bytes must remain sentinel"
        );

        // Range/mapping mismatch: buffer write to card_a, then write to card_b -> card_a flushes immediately!
        let f1 = COALESCE_FLUSHES.load(Ordering::Relaxed);
        written_rebar_fast(
            begin,
            stop,
            mapped_a,
            begin + 4096,
            begin + 4096 + 92,
            Event::WriteBack,
        );
        assert_eq!(COALESCE_FLUSHES.load(Ordering::Relaxed), f1);
        written_rebar_fast(
            begin,
            stop,
            mapped_b,
            begin + 8192,
            begin + 8192 + 48,
            Event::RecordPool,
        );
        assert_eq!(
            COALESCE_FLUSHES.load(Ordering::Relaxed),
            f1 + 1,
            "mapping mismatch must flush prior slot"
        );
        assert_eq!(&card_a[4096..4096 + 92], &title[4096..4096 + 92]);
        assert!(
            card_b[8192..8192 + 48].iter().all(|&item| item == 0xDD),
            "new write to card_b stays buffered"
        );

        flush_current_thread();
        assert_eq!(&card_b[8192..8192 + 48], &title[8192..8192 + 48]);
    }

    #[test]
    fn rebar_fast_256_byte_bypass_and_overlap_coherence() {
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _lock = COALESCE_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        flush_all_coalesce();

        let mut title = pattern(512 * 1024, 0x37);
        let mut card = vec![0xBBu8; 512 * 1024];
        let begin = title.as_ptr() as usize;
        let stop = begin + title.len();
        let mapped = card.as_mut_ptr() as usize;

        let f0 = COALESCE_FLUSHES.load(Ordering::Relaxed);

        // 255 B write stays buffered (strict `< 256` boundary).
        written_rebar_fast(begin, stop, mapped, begin + 0, begin + 255, Event::Material);
        assert_eq!(COALESCE_FLUSHES.load(Ordering::Relaxed), f0);
        assert!(card[0..255].iter().all(|&item| item == 0xBB));

        // 256 B write to a disjoint 4 KiB page bypasses immediately without flushing the 255 B write!
        let disjoint_off = 16 * 1024;
        written_rebar_fast(
            begin,
            stop,
            mapped,
            begin + disjoint_off,
            begin + disjoint_off + 256,
            Event::WriteBack,
        );
        assert_eq!(
            COALESCE_FLUSHES.load(Ordering::Relaxed),
            f0,
            "disjoint >=256 B bypass must not flush unrelated slot"
        );
        assert_eq!(
            &card[disjoint_off..disjoint_off + 256],
            &title[disjoint_off..disjoint_off + 256]
        );
        assert!(
            card[0..255].iter().all(|&item| item == 0xBB),
            "unrelated 255 B write remains buffered"
        );

        // Now overwrite title[0..256] with NEW bytes and issue a 256 B bypass on the SAME page:
        // must flush the older buffered 255 B FIRST so the newer 256 B write wins permanently!
        title[0..256].fill(0x99);
        written_rebar_fast(
            begin,
            stop,
            mapped,
            begin + 0,
            begin + 256,
            Event::WriteBack,
        );
        assert_eq!(
            COALESCE_FLUSHES.load(Ordering::Relaxed),
            f0 + 1,
            "overlapping >=256 B bypass must flush colliding slot first"
        );
        assert!(card[0..256].iter().all(|&item| item == 0x99));

        // Later explicit flush must NOT clobber the 256 B write with stale bytes.
        flush_current_thread();
        assert!(card[0..256].iter().all(|&item| item == 0x99));

        // Large >256 KiB (>64 pages) bypass flushes any pending slot and writes all bytes.
        let f1 = COALESCE_FLUSHES.load(Ordering::Relaxed);
        written_rebar_fast(
            begin,
            stop,
            mapped,
            begin + 64,
            begin + 128,
            Event::Material,
        );
        title[0..300 * 1024].fill(0x42);
        written_rebar_fast(begin, stop, mapped, begin, begin + 300 * 1024, Event::Flip);
        assert_eq!(COALESCE_FLUSHES.load(Ordering::Relaxed), f1 + 1);
        assert!(card[0..300 * 1024].iter().all(|&item| item == 0x42));
        flush_all_coalesce();
        assert!(card[0..300 * 1024].iter().all(|&item| item == 0x42));
    }

    #[test]
    fn rebar_fast_submit_flushes_parked_non_submitting_worker_thread() {
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _lock = COALESCE_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        flush_all_coalesce();

        let title = Arc::new(pattern(16 * 1024, 0x51));
        let mut card = vec![0xAAu8; 16 * 1024];
        let begin = title.as_ptr() as usize;
        let stop = begin + title.len();
        let mapped = card.as_mut_ptr() as usize;

        let (done_tx, done_rx) = mpsc::channel();
        let (exit_tx, exit_rx) = mpsc::channel();

        // Simulate a T_update worker that buffers <256 B writes and parks without ever
        // calling HostList::close() or exiting before Host::submit runs.
        let worker_thread = std::thread::spawn(move || {
            written_rebar_fast(
                begin,
                stop,
                mapped,
                begin + 128,
                begin + 128 + 92,
                Event::WriteBack,
            );
            written_rebar_fast(
                begin,
                stop,
                mapped,
                begin + 4096,
                begin + 4096 + 48,
                Event::RecordPool,
            );
            done_tx.send(()).unwrap();
            exit_rx.recv().unwrap();
        });

        done_rx.recv().unwrap();
        assert!(COALESCE_PENDING.load(Ordering::Acquire) != 0);
        assert!(queued(), "queued() must see parked worker's pending writes");

        // Submitter drains all coalesce slots while worker is still parked alive.
        flush_all_coalesce();
        assert_eq!(COALESCE_PENDING.load(Ordering::Acquire), 0);
        assert_eq!(&card[128..128 + 92], &title[128..128 + 92]);
        assert_eq!(&card[4096..4096 + 48], &title[4096..4096 + 48]);

        exit_tx.send(()).unwrap();
        worker_thread.join().unwrap();
    }

    #[test]
    fn rebar_fast_thread_exit_drop_flushes_and_reuses_slots_beyond_64_threads() {
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _lock = COALESCE_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        flush_all_coalesce();

        let threads = MAX_COALESCE_SLOTS + 16; // 80 sequential threads > 64 slot cap
        let stride = 128usize;
        let title = pattern(threads * stride, 0x73);
        let mut card = vec![0x00u8; threads * stride];
        let begin = title.as_ptr() as usize;
        let stop = begin + title.len();
        let mapped = card.as_mut_ptr() as usize;

        for index in 0..threads {
            let off = index * stride;
            let address = begin + off;
            std::thread::spawn(move || {
                // Deliberately exit WITHOUT calling flush_current_thread() or flush_all_coalesce().
                written_rebar_fast(begin, stop, mapped, address, address + 92, Event::WriteBack);
            })
            .join()
            .expect("worker thread must not panic during TLS Drop flush");
        }

        assert_eq!(
            COALESCE_PENDING.load(Ordering::Acquire),
            0,
            "all exiting threads must flush on Drop"
        );
        for index in 0..threads {
            let off = index * stride;
            assert_eq!(
                &card[off..off + 92],
                &title[off..off + 92],
                "thread {index} bytes missing after TLS Drop"
            );
            assert!(
                card[off + 92..off + stride]
                    .iter()
                    .all(|&item| item == 0x00),
                "thread {index} gap clobbered"
            );
        }
        // Verify all page buckets touched by those threads were released cleanly.
        for page in 0..=((threads * stride - 1) >> PAGE_SHIFT) {
            assert_eq!(PAGE_OWNER[hash_page(page)].load(Ordering::Acquire), 0);
        }
    }

    #[test]
    fn rebar_fast_cross_thread_happens_before_overwrite_never_reorders() {
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _lock = COALESCE_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        flush_all_coalesce();

        // Simulate `material_binding` (Thread B writes V_old 128 B) -> `material_param_set`
        // (Thread A writes V_new 128 B or 512 B) -> `setters_done` -> Thread B `HostList::close()`
        // -> `Host::submit` across 120 rounds with alternating thread roles.
        let mut title = vec![0u8; 8192];
        let mut card = vec![0u8; 8192];
        let begin = title.as_ptr() as usize;
        let stop = begin + title.len();
        let mapped = card.as_mut_ptr() as usize;

        for round in 0..120u8 {
            let (tx1, rx1) = mpsc::channel();
            let (tx2, rx2) = mpsc::channel();
            let off = ((round as usize) % 2) * 4096 + 64;
            let setter_length = if round % 3 == 0 { 512 } else { 128 };
            let old_value = round.wrapping_mul(3).wrapping_add(1);
            let new_value = old_value ^ 0xFF;

            let title_pointer = title.as_mut_ptr() as usize;
            let binder = std::thread::spawn(move || {
                // Step 1: binder sees V_old in title memory and announces 128 B.
                unsafe {
                    ptr::write_bytes((title_pointer + off) as *mut u8, old_value, setter_length)
                };
                written_rebar_fast(
                    begin,
                    stop,
                    mapped,
                    begin + off,
                    begin + off + 128,
                    Event::Material,
                );
                // Hand off to setter (happens-before edge).
                tx1.send(()).unwrap();
                // Wait for setter to finish (`setters_done`).
                rx2.recv().unwrap();
                // Step 3: binder closes its list (`HostList::close`).
                flush_current_thread();
            });

            let setter = std::thread::spawn(move || {
                rx1.recv().unwrap();
                // Step 2: setter writes V_new and announces `setter_len` (128 B or 512 B bypass).
                unsafe {
                    ptr::write_bytes((title_pointer + off) as *mut u8, new_value, setter_length)
                };
                written_rebar_fast(
                    begin,
                    stop,
                    mapped,
                    begin + off,
                    begin + off + setter_length,
                    Event::Material,
                );
                // Wake binder (`Setting::drop`).
                tx2.send(()).unwrap();
            });

            binder.join().unwrap();
            setter.join().unwrap();
            flush_all_coalesce();

            assert!(
                card[off..off + setter_length]
                    .iter()
                    .all(|&item| item == new_value),
                "round {round} (setter_len={setter_length}): stale V_old overwrote newer V_new!"
            );
        }
    }

    #[test]
    fn rebar_fast_8_thread_concurrent_stress_matches_ground_truth() {
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _lock = COALESCE_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        flush_all_coalesce();

        const THREADS: usize = 8;
        const REGION: usize = 64 * 1024;
        let title = pattern(THREADS * REGION, 0x19);
        let mut card = vec![0xA5u8; THREADS * REGION];
        let begin = title.as_ptr() as usize;
        let stop = begin + title.len();
        let mapped = card.as_mut_ptr() as usize;
        let barrier = Arc::new(Barrier::new(THREADS));

        let handles: Vec<_> = (0..THREADS)
            .map(|thread_id| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let base = thread_id * REGION;
                    let mut x = (thread_id as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    let mut following = |number: usize| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        (x as usize) % number
                    };
                    // Write every byte of this thread's 64 KiB region using mixed <256 B
                    // contiguous, overlapping, page-straddling, and >=256 B bypass calls.
                    let mut cursor = 0usize;
                    while cursor < REGION {
                        let remain = REGION - cursor;
                        let step = match following(5) {
                            0 => remain.min(1 + following(64)),
                            1 => remain.min(92),
                            2 => remain.min(255),
                            3 => remain.min(256 + following(512)),
                            _ => remain.min(48),
                        };
                        let address = begin + base + cursor;
                        written_rebar_fast(
                            begin,
                            stop,
                            mapped,
                            address,
                            address + step,
                            Event::WriteBack,
                        );
                        // Occasionally re-write an overlapping slice or flush early.
                        if cursor >= 32 && following(8) == 0 {
                            let ov_length = (REGION - (cursor - 32)).min(96);
                            let ov_address = begin + base + cursor - 32;
                            written_rebar_fast(
                                begin,
                                stop,
                                mapped,
                                ov_address,
                                ov_address + ov_length,
                                Event::Material,
                            );
                        }
                        if following(32) == 0 {
                            flush_current_thread();
                        }
                        cursor += step;
                    }
                    if thread_id % 2 == 0 {
                        flush_current_thread();
                    }
                    // Odd threads rely on thread-exit Drop or submit flush!
                })
            })
            .collect();

        for raw_handle in handles {
            raw_handle.join().expect("stress worker panicked");
        }
        flush_all_coalesce();
        assert_eq!(COALESCE_PENDING.load(Ordering::Acquire), 0);
        assert_eq!(
            card, title,
            "concurrent multi-thread ReBAR output must match title bytes exactly"
        );
    }

    #[test]
    fn rebar_fast_same_page_high_contention_no_deadlock_or_lost_bytes() {
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _lock = COALESCE_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        flush_all_coalesce();

        // 4 threads concurrently hammer disjoint 64-byte slices inside the EXACT same
        // 4 KiB page (plus boundary-straddling slices across pages 0 and 1), stressing
        // `PAGE_OWNER` collisions, `SlotLock` contention, and retry fallback.
        const THREADS: usize = 4;
        const ITERS: usize = 500;
        let mut title = vec![0u8; 8192];
        let mut card = vec![0xFFu8; 8192];
        let begin = title.as_ptr() as usize;
        let stop = begin + title.len();
        let mapped = card.as_mut_ptr() as usize;
        let title_pointer = title.as_mut_ptr() as usize;
        let barrier = Arc::new(Barrier::new(THREADS));

        let handles: Vec<_> = (0..THREADS)
            .map(|thread_id| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    // Each thread owns two disjoint slices: one inside page 0 and one straddling page 0/1.
                    let off_a = thread_id * 128;
                    let off_b = 4096 - 128 + thread_id * 64; // straddles or borders 4 KiB boundary
                    for items in 0..ITERS {
                        let value = ((thread_id * 53 + items) & 0xFE) as u8;
                        unsafe {
                            ptr::write_bytes((title_pointer + off_a) as *mut u8, value, 92);
                            ptr::write_bytes((title_pointer + off_b) as *mut u8, value ^ 1, 64);
                        }
                        written_rebar_fast(
                            begin,
                            stop,
                            mapped,
                            begin + off_a,
                            begin + off_a + 92,
                            Event::WriteBack,
                        );
                        written_rebar_fast(
                            begin,
                            stop,
                            mapped,
                            begin + off_b,
                            begin + off_b + 64,
                            Event::Material,
                        );
                    }
                })
            })
            .collect();

        for raw_handle in handles {
            raw_handle
                .join()
                .expect("same-page contention worker panicked");
        }
        flush_all_coalesce();
        assert_eq!(COALESCE_PENDING.load(Ordering::Acquire), 0);
        for thread_id in 0..THREADS {
            let final_value = ((thread_id * 53 + (ITERS - 1)) & 0xFE) as u8;
            let off_a = thread_id * 128;
            let off_b = 4096 - 128 + thread_id * 64;
            assert!(
                card[off_a..off_a + 92]
                    .iter()
                    .all(|&item| item == final_value),
                "thread {thread_id} page-0 slice lost final write"
            );
            assert!(
                card[off_b..off_b + 64]
                    .iter()
                    .all(|&item| item == (final_value ^ 1)),
                "thread {thread_id} straddle slice lost final write"
            );
        }
    }
}
