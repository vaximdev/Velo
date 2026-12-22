//! Host copies of title buffers (decision 0007, step 3 and "Copies of title
//! memory"). Title buffers are title memory, which the host GPU cannot
//! read, so a buffer a draw uses gets a persistent host buffer of its size
//! on first use (system memory shaders may also write), and the ranges each
//! submission reads (vertex, index and constant data, buffer views) are
//! brought up to date from title memory before it runs: the 64 KiB pages
//! the title wrote since they were last copied ([`crate::watch`]: write
//! watching, or read-only guards on physical-page views), all of it where
//! neither works. A title GPU address inside the buffer is the same offset
//! in its copy. Ranges shaders write go back to title memory after the
//! submission ([`Shadow::gpu_writes`]).
//!
//! Root views of the engine's size are taken exactly that far, whole
//! (`crate::rootsize`, `Shadow::take_exact`).
//! The rules about ranges shaders write are the same there.
//!
//! The copy-back of what shaders wrote runs on a thread of its own (the
//! relay), beside the submitting thread and outside the submission lock;
//! `crate::host::late` says what it does (it is off in the timing run;
//! what follows is not). So a copy keeps:
//!
//! - the ranges shaders may be writing are counted per submission
//!   ([`Flights`]): a range two flights declared stays closed to refreshes
//!   until both have been copied back;
//! - the merge of what the card wrote never stores into memory the card
//!   may be writing ([`merge_piece`]): what it learns goes into title
//!   memory and into the copy's reference (the snapshot, or the CPU's side
//!   of a copy in the card's memory), under that reference's lock. Into
//!   title memory it stores only the bytes the card changed: the title's
//!   threads may be writing the bytes between them ([`store_runs`]);
//! - what goes up to a copy in the card's memory is numbered
//!   ([`card_dirty`]), so that a merge can tell the title's bytes the card
//!   had not received from bytes the card wrote.
//!
//! The table of title buffers' lock, and the lock of the uploads waiting
//! ([`first_sends`]), protect what they hold; a host call that makes memory
//! is made with no such lock held, since the frame's threads wait for
//! them, and its result is stored under the lock with the entry looked up
//! again ([`lookup`], [`owned_upload`], `crate::staging`).
//!
//! shortcut: only the ranges draws are known to read are brought up to
//! date (vertex and index buffer views, constant buffers in tables, root
//! descriptors, buffer views in tables); buffers read through directly
//! indexed heaps keep what their first use copied.

use crate::askwhy::Ask;
use crate::bufahead;
use crate::bufobj;
use crate::bufobj::Closed;
use crate::bufobj::Leave;
use crate::bufobj::Object;
use crate::bufobj::Sent;
use crate::cardmem;
use crate::cardmem::trim;
use crate::cardmem::trim::Candidate;
use crate::cardmem::trim::Gone;
use crate::cardmem::trim::Kind;
use crate::copyback::readbacks;
use crate::copyslab;
use crate::copyslab::Slab;
use crate::copyslab::Turn;
use crate::descriptor::stage;
use crate::directslab;
use crate::directslab::DirectAlloc;
use crate::directslab::DirectLease;
use crate::directslab::FirstFill;
use crate::directslab::MAX_SLICE;
use crate::directslab::PoolKind;
use crate::finals;
use crate::finals::Held;
use crate::finals::Path;
use crate::frame;
use crate::gut_uma;
use crate::heapfeed;
use crate::heaps;
use crate::host::FastMap;
use crate::host::FastSet;
use crate::hostmem::Pool;
use crate::memory;
use crate::mips;
use crate::ownedslab;
use crate::perf_flags;
use crate::pieces;
use crate::poolheap;
use crate::regions;
use crate::regions::Why;
use crate::safecopy;
use crate::staging::Made;
use crate::staging::Piece;
use crate::staging::Staging;
use crate::staging::Want;
use crate::stall;
use crate::stall::Doing;
use crate::watch;
use crate::wcheap;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::env;
use std::mem;
use std::mem::MaybeUninit;
use std::ops;
use std::ops::Bound;
use std::ops::Range;
use std::panic::Location;
use std::ptr;
use std::rc::Rc;
use std::slice;
use std::sync::Condvar;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::RwLockReadGuard;
use std::sync::RwLockWriteGuard;
use std::sync::TryLockError;
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::thread::Builder;
use windows::Win32;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{HostList, host};
use crate::watch::PAGE;

/// A title buffer's host copy.
pub(crate) struct Shadow {
    pub(crate) buffer: ID3D12Resource,
    /// View width, creation flags, and full resource width, asked of the host once.
    host_shape: OnceLock<(u64, Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS, u64)>,
    data: *mut u8,
    gpu: u64,
    /// Cached `buffer.GetGPUVirtualAddress()` so callers compute offsets into
    /// `buffer` without a per-bind COM virtual call.
    buffer_gpu: u64,
    /// Where the title buffer starts and how long it is.
    start: u64,
    len: u64,
    /// Per page of title memory from `start`'s on: the write-watch asking
    /// after which it was last copied (0: never).
    copied: Mutex<Vec<u64>>,
    /// Whether the memory is write-watched: unknown, yes, no.
    watched: AtomicU8,
    /// Ranges shaders of a submission not yet copied back may be writing:
    /// title memory there is older than the copy.
    pending: Mutex<Pending>,
    /// How many submissions not yet copied back declared each range of `pending` ([`Flights`]). Locked inside `pending`'s
    /// lock.
    flights: Mutex<Flights>,
    /// The copy's bytes before the submission ran, for the ranges its
    /// shaders write (`pending`), each at its offset in the copy: what the
    /// GPU wrote differs. Room for the whole copy; only those ranges' bytes
    /// are set (and read).
    before: Mutex<Option<Vec<u8>>>,
    /// When the copy was last asked for (`crate::host::moment`): a window
    /// outside buffers nothing asked for in a while, and nothing holds, is
    /// let go ([`let_go_idle`]).
    used: AtomicU64,
    /// The lowest and highest title address asked for in the copy (a
    /// window is 4 MiB whatever was asked: measured for the memory line).
    asked: [AtomicU64; 2],
    /// Asks for the copy that gave no length (root views: they read from
    /// their address to the copy's end, whatever lies there).
    unsized_asks: AtomicU64,
    /// A number no other copy has had. Its address is no name for a copy:
    /// one let go and another made may share it.
    id: u64,
    /// With [`cards`], for a big title buffer: `buffer` is in the card's
    /// own memory, and this is the rest of the copy.
    card: Option<Card>,
    /// The frame a title buffer's copy was last asked for in (for the
    /// count of small copies asked for per frame, [`SMALL`]).
    seen: AtomicU64,
    whole_refresh: WholeGate,
    /// A window of title memory outside buffers, not a title buffer's copy.
    window: bool,
    /// `buffer` is in the card's memory and `data` maps it there
    /// (write-combined, over the bus): the CPU writes it and must not read
    /// it ([`WINDOW_MAPPED_MOST`]).
    mapped: bool,
    /// The memory is the GPU's
    /// ([`Shadow::owned`]). `buffer` is in the card's memory and the only
    /// holder of the bytes; `data` is null and nothing is copied either way.
    owned: bool,
    /// Of such a copy: a buffer of the write-combined heap the GPU owns from
    /// its creation to its release (`crate::wcheap`), not the alias pool.
    taken: bool,
    /// Of such a copy: a buffer of pieces (`crate::pieces`), over the
    /// pieces' addresses of its slots, not a title buffer's.
    pieces: bool,
    /// Of such a copy: the title's graphics heap fed in the card's memory
    /// (`crate::heapfeed`, [`Shadow::fed_copy`]). Shaped as the copy of
    /// memory the GPU owns, but its truth is title memory, whose bytes go
    /// up to it at its making and at each range the title announces
    /// written; what shaders write stays in it.
    fed: bool,
    promoted: bool,
    /// Persistently mapped ReBAR `GPU_UPLOAD` pointer for [`Shadow::fed_copy`]
    /// when `VELO_REBAR_FED_HEAP` is active (`0` when backed by `DEFAULT`).
    pub(crate) fed_mapped: usize,
    /// Of the fed heap: the host heap `buffer` is placed over, for buffers
    /// of the same bytes on another element grid ([`Shadow::on_element`]).
    lines: Option<Lines>,
    /// Of such a copy: a buffer object the CPU writes and the GPU only
    /// reads (`crate::bufobj`). Shaped as the copy of memory the GPU owns,
    /// but its truth is title memory, whose bytes go up to it at its first
    /// use and at each close of a write lock on it.
    uploaded: Option<Arc<Object>>,
    /// Journal generation of the last `watch::dirty_4k_spans` reset for an
    /// `uploaded` buffer object (`0` = uninitialized, `u64::MAX` = not write-watched).
    bufobj_asked: AtomicU64,
    /// Serializes incremental dirty-page uploads for an `uploaded` buffer object.
    bufobj_upload_lock: Mutex<()>,
    /// Of a taken buffer's copy: a readback object (`crate::copyback`),
    /// whose ranges the lists declare written are copied back into title
    /// memory behind their submission.
    readback: Option<Arc<crate::copyback::readbacks::Readback>>,
    /// Standing PC-memory slab piece (`crate::copyslab`), returned on drop.
    slab: Option<Slab>,
    /// Offset and lifetime of a suballocation in a GPU_UPLOAD buffer.
    direct_slab: Option<(u64, Arc<DirectLease>)>,
    /// What the copy holds of final ranges (streamed chunks, the
    /// write-combined heap's buffers), and at which generation
    /// (`crate::finals`).
    held: Held,
    gut: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

/// The host heap a copy's buffer is placed in, from [`LEAD`] to its end,
/// and the buffers placed in it from another 64 KiB line on
/// ([`Shadow::on_element`]).
struct Lines {
    heap: Win32::Graphics::Direct3D12::ID3D12Heap,
    /// The copy's buffer's bytes; the heap has [`LEAD`] more below them.
    bytes: u64,
    /// By the heap byte it starts at: the buffer from there to the heap's
    /// end. Made at the first view that needs it and kept while the copy
    /// stands.
    made: Mutex<Vec<(u64, ID3D12Resource)>>,
}

/// Bytes of a fed heap's host heap below its copy's buffer: two 64 KiB
/// lines, from which buffers start before the copy, for typed views in
/// its first lines off the copy's element grid (12-byte elements move
/// 4 bytes a line, so two lines below reach every dword) ([`grid_start`]).
const LEAD: u64 = 2 << 16;

/// For a view `offset` bytes into a copy placed `lead` bytes into its host
/// heap, with elements of `element` bytes: the heap byte, on a 64 KiB line
/// and not the copy's own first byte, from which a buffer has the view's
/// first byte a whole number of elements in. Lines above the copy's start
/// are tried before those below it, nearest first. `None` if no line up to
/// the view's byte has it, or `element` is 0.
fn grid_start(displacement: u64, element: u64, lead: u64) -> Option<u64> {
    const LINE: u64 = 1 << 16;
    if element == 0 {
        return None;
    }
    let location = lead.checked_add(displacement)?;
    // The grid repeats within `element` lines either way.
    let above = (1..element).map(|index| lead + index * LINE);
    let below = (1..element).filter_map(|index| lead.checked_sub(index * LINE));
    above
        .chain(below)
        .find(|&origin| origin <= location && (location - origin).is_multiple_of(element))
}

/// What a copy in the card's memory ([`cards`]) has beside the buffer
/// shaders see.
struct Card {
    /// The CPU's side, in the PC's memory: what `data` maps. Title memory
    /// is copied into it as into any copy, and what changed in it goes to
    /// the card's side before the next submission.
    staging: ID3D12Resource,
    /// The card side's bytes as they were when the submission's shaders
    /// started, in the card's memory too: made when shader writes are
    /// first declared for the copy, and compared with the card's side, on
    /// the card, after each submission that declares some.
    before: Mutex<Option<ID3D12Resource>>,
    /// Offsets of the copy whose bytes changed on the CPU's side and have
    /// not gone to the card's side yet.
    dirty: Mutex<Vec<(usize, usize)>>,
    /// Lock-free hint: true whenever `dirty` may be non-empty.
    has_dirty: AtomicBool,
    /// The offsets that went from `dirty` to the card's side, each with the number of the send that took it
    /// ([`card_dirty`]), kept until a fetch sent after it has been merged.
    /// Locked inside `dirty`'s lock.
    sent: Mutex<Vec<(usize, usize, u64)>>,
    /// Lock-free hint: true whenever `sent` is non-empty (tracked in [`CARD_ACTIVE_SENT`]).
    has_sent: AtomicBool,
    /// The buffers' bytes (the title buffer's, rounded up to 64 KiB).
    size: u64,
}

impl Drop for Card {
    fn drop(&mut self) {
        if *self.has_sent.get_mut() {
            CARD_ACTIVE_SENT.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Small title buffers' copies (under [`CARD_LEAST`]), alive
/// (they stay in the PC's memory). Then, since the frame-rate line that
/// last logged them (it takes them): 1/2 copies asked for (bound, or brought
/// up to date) in the card's memory and in the PC's only.
pub(crate) static SMALL: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Since the last frame line, why `Shadow::merge_under_writes` asked for
/// a settle: the copy not write-watched, the journal could not say what
/// the title wrote, no snapshot, more changed runs than a submission
/// takes for copies in the card's memory.
pub(crate) static MERGE_SETTLES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The host copies of big title buffers are in the card's own memory
/// (since one run showed it holds: the BVH skinning list went from 50.5 to
/// 4.5 ms on the card).
///
/// Every host copy was a buffer in the PC's memory that the card reads
/// and writes over the bus, so that our code can fill it and compare it.
/// The title's shaders read almost all their buffer data from a few big
/// title buffers (in the gameplay frame of one run, 190-330 MB of distinct
/// ranges of the 174 MB heap per list against 0-13 MB elsewhere), and a
/// skinning dispatch of ONE group of 32 threads took 1.8 ms on the card:
/// the time of some 170 loads one after the other, not of the
/// arithmetic.
///
/// A title buffer of [`CARD_LEAST`] bytes or more has two
/// sides. Shaders see `Shadow::buffer`, in the card's memory. The CPU's
/// side (`Card::staging`, what `Shadow::data` maps) takes title memory as
/// before, and the ranges that changed in it are copied to the card's side
/// before each submission (`Host::card_before`). What shaders wrote is
/// found on the card: after the submission's lists a compute pass of ours
/// compares each declared range, by 64 KiB piece, with the card side's
/// bytes from before (`Card::before`), and only the pieces that differ are
/// fetched and merged into title memory, byte by byte as
/// [`Shadow::copy_back_with`] does (`Host::card_back`, [`Shadow::card_merge`]).
/// No snapshot is taken and nothing is compared on the CPU for such a copy.
///
/// What it assumes: shaders write a copy only in
/// ranges declared as written. A write outside them is seen by later
/// shaders, as before, and goes back to the title the next time a declared
/// range holds its piece (before: never).
///
/// The smallest title buffer whose copy goes to the card's memory, in
/// bytes. One run's gameplay has ten title buffers of 16 MiB or more, 494
/// MB, and 1,650 MB of the card's budget free. From 1 MiB up and 1,024 MB
/// in all ([`CARD_MOST`]; it was 16 and 512): the shader writes of the
/// smaller buffers are then found by the card's hashes too, and with that
/// the first room's walls were drawn in every run.
const CARD_LEAST: u64 = 1 << 20;
/// The most bytes of copies in the card's memory (their "before" twins not
/// counted: a copy shaders write takes its size twice).
const CARD_MOST: u64 = 1024 << 20;

/// Bytes alive of copies' card sides, and of their "before" twins.
static CARD_BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The copies in the card's memory.
static CARDED: Mutex<Vec<Weak<Shadow>>> = Mutex::new(Vec::new());
/// Lock-free fast-path hints for [`card_dirty`]: avoids locking `CARDED` and
/// every card's `dirty`/`sent` mutexes on submissions where no carded copy
/// changed and none holds unmerged sent ranges.
static CARD_ANY_DIRTY: AtomicBool = AtomicBool::new(false);
static CARD_ACTIVE_SENT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Reusable scratch buffer for `crate::watch::writes_into` so refreshes
    /// do not allocate/free a fresh `Vec<(usize, u64)>` on every range check.
    static WATCH_SCRATCH: std::cell::RefCell<Vec<(usize, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Since the last frame line: bytes copied to card sides and the ranges
/// they were; pieces compared on the card, pieces fetched and their
/// bytes; the waits for the card the fetches added and their microseconds.
pub(crate) static CARD_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// [`CARD_STATS`], taken; then the copies in the card's memory, their
/// bytes and their "before" twins' bytes.
pub(crate) fn card_stats() -> [u64; 10] {
    let mut output = [0u64; 10];
    for (index, stat) in CARD_STATS.iter().enumerate() {
        output[index] = stat.swap(0, Ordering::Relaxed);
    }
    output[7] = CARDED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter(|carded| carded.strong_count() > 0)
        .count() as u64;
    output[8] = CARD_BYTES[0].load(Ordering::Relaxed);
    output[9] = CARD_BYTES[1].load(Ordering::Relaxed);
    output
}

/// The bytes of the hashes kept on the card for a copy of `size` bytes: 16
/// for each 64 KiB piece (a copy that does not start on a piece boundary
/// has one piece more).
pub(crate) fn card_hash_bytes(size: u64) -> u64 {
    (size / PIECE as u64 + 2) * 16
}

/// A buffer of `size` bytes in the card's memory for a title buffer's
/// copy, if the copy is to be there: the size is at least [`CARD_LEAST`]
/// and below 1 GiB (the compare counts in 32 bits), and the
/// host has what it takes (`Host::card_ready`).
fn card_for(size: u64) -> Option<ID3D12Resource> {
    let (least, most) = (CARD_LEAST, CARD_MOST);
    if size < least || size >= 1 << 30 {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    // Below the host RAM floor a new card
    // copy is not made either: the copy stays on the host. Uploads that
    // return host memory are never gated on this.
    if !crate::host::host_ram_ok() {
        return None;
    }
    // Only while the card has room by the layer's budget
    // (`crate::cardmem::may_place`), and [`CARD_MOST`] at most.
    if !cardmem::may_place(size) {
        return None;
    }
    if CARD_BYTES[0].fetch_add(size, Ordering::Relaxed) + size > most {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
        return None;
    }
    let buffer = host.uav_buffer(Pool::Copies, size);
    if buffer.is_none() {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
    }
    buffer
}

/// The most bytes of windows outside buffers whose copies are buffers in
/// the card's memory that the CPU maps (a GPU upload heap: write-combined
/// over the large BAR): 4,096 MB.
///
/// Windows hold what draws and dispatches read from the title's own
/// allocator (root views, vertices, indices, views of memory): one run had
/// 1,452 of them alive, 5,976 MB, every one in the PC's memory, so every
/// such read crossed the bus (the walks' page directory, in that memory,
/// cost the walks 71 ms a frame against 12 in the card's). A mapped window
/// is one buffer: the refresh copies title memory into it as before, the
/// stores going over the bus as the card's copies do now ("sent up"), and
/// shaders read it in the card's memory. Nothing is staged, hashed or sent.
///
/// What it needs is that the CPU never reads the copy: the refresh writes
/// it, and the paths that read a copy are those for shader writes (the
/// snapshot before a submission, the compare and copy-back after), which
/// windows do not take (that run: "0.0 MB compared in 0 ranges of windows outside
/// buffers"; counted on the memory line if one does: it works, slowly),
/// and diagnostics.
///
/// A window is mapped while the bytes are under this number and the card
/// has room by the layer's budget, as for title buffers (`card_for`).
const WINDOW_MAPPED_MOST: u64 = 4096 << 20;

/// Mapped windows ([`WINDOW_MAPPED_MOST`]): bytes alive, windows made,
/// windows left in the PC's memory for room, and declarations of shader
/// writes to them (each makes the CPU read the copy over the bus).
pub(crate) static MAPPED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Bytes the CPU read from copies mapped in the card's memory (`data` of a
/// copy with `mapped`, write-combined over the bus) since the last
/// frame-rate line, by caller: a snapshot of a declared range (0), the
/// compare of the relay's landing and of a waited-for submission (1,
/// `find_all`), unused (2), the relay's merge (3), diagnostics (4:
/// `cpu_side`).
pub(crate) static MAPPED_READ: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Counts `bytes` read by the CPU from a mapped copy, for `caller` of
/// [`MAPPED_READ`].
fn mapped_read(caller: usize, raw_bytes: usize) {
    MAPPED_READ[caller].fetch_add(raw_bytes as u64, Ordering::Relaxed);
}

/// What can lose or spoil bytes shaders wrote between their submission
/// and its landing, counted since the last frame-rate line (each also said
/// in a warning, the first few times):
///
/// 0. a declared range released (no longer closed to refreshes, its
///    snapshot free to be given back or taken again) by a landing flight
///    while another flight still in the air declared it too
///    (`crate::host`'s landing);
/// 1. a range a landing flight would have released twice, once as a range
///    its shaders write and once as a range its card copies write (it is
///    released once);
/// 2. a snapshot given back with parts still noted for
///    [`take_snapshots`] (they would be copied into memory handed to
///    another copy, and the range compared with nothing);
/// 3. unused;
/// 4. a landing's compare or merge of a declared range of a copy in the
///    PC's memory that found no snapshot: what shaders wrote there is not
///    put back;
/// 5. pieces a landing's merge left because title memory was not there
///    (for a copy in the card's memory: its CPU side took the card's bytes
///    and title memory did not);
/// 6. snapshot parts taken by [`take_snapshots`] (for scale);
/// 7. 4 KiB pieces of our writes into title memory
///    (`crate::host::write_mapped`) that failed: a page not there, or one
///    guarded again between its opening and the write
///    (`crate::watch::our_write`).
pub(crate) static RACE: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Counts one of [`RACE`]'s kinds and, the first eight times of each,
/// says it with `what`.
pub(crate) fn race(kind: usize, what: impl FnOnce() -> String) {
    let n = RACE[kind].fetch_add(1, Ordering::Relaxed);
    static SAID: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
    if kind != 6 && SAID[kind].fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::warn!(
            kind,
            count = n + 1,
            "shader-written bytes at risk: {}",
            what()
        );
    }
}

/// A buffer of `size` bytes in the card's memory that the CPU maps, for a
/// window, if it is to be there ([`WINDOW_MAPPED_MOST`]).
fn window_mapped_for(size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let host = host()?;
    let space_left = cardmem::may_place(size);
    if !space_left || MAPPED[0].fetch_add(size, Ordering::Relaxed) + size > WINDOW_MAPPED_MOST {
        if space_left {
            MAPPED[0].fetch_sub(size, Ordering::Relaxed);
        }
        MAPPED[2].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let created = host.card_mapped_buffer_as(Pool::Copies, size, true);
    if created.is_none() {
        MAPPED[0].fetch_sub(size, Ordering::Relaxed);
    } else {
        MAPPED[1].fetch_add(1, Ordering::Relaxed);
    }
    created
}

/// Drains one card's `dirty` ranges into `sent`, prunes `sent` entries up to
/// `fetched`, and updates the lock-free `has_dirty` / `has_sent` / `active_sent`
/// hints. Caller must serialize per-card calls (e.g. under `CARDED`).
fn take_card_dirty(
    is_dirty: &Mutex<Vec<(usize, usize)>>,
    has_dirty: &AtomicBool,
    dispatched: &Mutex<Vec<(usize, usize, u64)>>,
    has_sent: &AtomicBool,
    active_sent: &AtomicUsize,
    fetched: u64,
    sent_as: u64,
) -> Vec<(usize, usize)> {
    let dirty_hint = has_dirty.load(Ordering::Acquire);
    let sent_hint = has_sent.load(Ordering::Acquire);
    if !dirty_hint && !sent_hint {
        return Vec::new();
    }
    let mut dirty_guard = is_dirty.lock().unwrap_or_else(|error| error.into_inner());
    has_dirty.store(false, Ordering::Release);
    let spans = mem::take(&mut *dirty_guard);
    let mut sent_guard = dispatched.lock().unwrap_or_else(|error| error.into_inner());
    sent_guard.retain(|this_sent_guard| this_sent_guard.2 > fetched);
    sent_guard.extend(spans.iter().map(|&(left, right)| (left, right, sent_as)));
    let now_sent = !sent_guard.is_empty();
    if now_sent != sent_hint {
        has_sent.store(now_sent, Ordering::Release);
        if now_sent {
            active_sent.fetch_add(1, Ordering::AcqRel);
        } else {
            active_sent.fetch_sub(1, Ordering::AcqRel);
        }
    }
    spans
}

/// Registers `shadow` in `carded` while pruning any previously dropped entries.
fn note_carded_in<T>(carded: &Mutex<Vec<Weak<T>>>, shadow: &Arc<T>) {
    let mut carded = carded.lock().unwrap_or_else(|error| error.into_inner());
    carded.retain(|weak| weak.strong_count() > 0);
    carded.push(Arc::downgrade(shadow));
}

fn card_dirty_from<T>(
    carded: &Mutex<Vec<Weak<T>>>,
    mut take_dirty: impl FnMut(&T) -> Vec<(usize, usize)>,
) -> Vec<(Arc<T>, Vec<(usize, usize)>)> {
    let mut output = Vec::new();
    let mut carded = carded.lock().unwrap_or_else(|error| error.into_inner());
    carded.retain(|weak| {
        let Some(shadow) = weak.upgrade() else {
            return false;
        };
        let spans = take_dirty(&shadow);
        if !spans.is_empty() {
            output.push((shadow, joined(spans)));
        }
        true
    });
    output
}

/// Notes `[from, to)` in a card's `dirty` (joined with the last range where
/// they touch), then sets the card's and the global lock-free hints, both
/// under `dirty`'s lock: a sweep that clears `any_dirty` before this store
/// finds it set again at the next one ([`card_sweep_due`]).
fn mark_card_dirty(
    is_dirty: &Mutex<Vec<(usize, usize)>>,
    has_dirty: &AtomicBool,
    any_dirty: &AtomicBool,
    origin: usize,
    destination: usize,
) {
    let mut is_dirty = is_dirty.lock().unwrap_or_else(|error| error.into_inner());
    match is_dirty.last_mut() {
        Some(latest) if origin <= latest.1 && destination >= latest.0 => {
            *latest = (latest.0.min(origin), latest.1.max(destination))
        }
        _ => is_dirty.push((origin, destination)),
    }
    has_dirty.store(true, Ordering::Release);
    any_dirty.store(true, Ordering::Release);
}

/// Whether a [`card_dirty`] sweep may find anything: a range marked, or
/// sent ranges not yet merged. `any_dirty` is cleared before the sweep: a
/// range marked after this is either taken by the sweep or sets the hint
/// again for the next one.
fn card_sweep_due(any_dirty: &AtomicBool, active_sent: &AtomicUsize) -> bool {
    if !any_dirty.load(Ordering::Acquire) && active_sent.load(Ordering::Acquire) == 0 {
        return false;
    }
    any_dirty.swap(false, Ordering::AcqRel);
    true
}

/// The copies in the card's memory whose CPU side changed since they were
/// last asked: each with the changed offsets, in order and joined where
/// they touch. The ranges are taken: the caller copies them to the card's
/// side (`Host::card_before`).
///
/// `sent_as` is the number of the send that takes them
/// (`crate::host`'s order of the queue): each range is noted with it, in
/// the same lock that took it, so that a merge of pieces fetched before
/// that send knows the card did not hold these bytes yet
/// ([`Shadow::card_merge_relay`]). Notes of sends that every fetch still to
/// be merged came after are dropped.
pub(crate) fn card_dirty(sent_as: u64) -> Vec<(Arc<Shadow>, Vec<(usize, usize)>)> {
    if !card_sweep_due(&CARD_ANY_DIRTY, &CARD_ACTIVE_SENT) {
        return Vec::new();
    }
    let fetched = RELAY_FETCHED.load(Ordering::Acquire);
    card_dirty_from(&CARDED, |shadow| {
        shadow
            .card
            .as_ref()
            .map(|this_card| {
                take_card_dirty(
                    &this_card.dirty,
                    &this_card.has_dirty,
                    &this_card.sent,
                    &this_card.has_sent,
                    &CARD_ACTIVE_SENT,
                    fetched,
                    sent_as,
                )
            })
            .unwrap_or_default()
    })
}

/// Ranges in order, those that overlap or touch as one.
pub(crate) fn joined(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    spans.sort_unstable();
    let mut output: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (origin, destination) in spans {
        match output.last_mut() {
            Some(latest) if origin <= latest.1 => latest.1 = latest.1.max(destination),
            _ => output.push((origin, destination)),
        }
    }
    output
}

/// A declared range of a copy in the card's memory, as the compare on the
/// card takes it: its offsets in the copy, its first 64 KiB piece (pieces
/// are cut at multiples of 64 KiB of title memory; piece 0 holds offset
/// 0), how many pieces hold it, and where the copy starts in piece 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CardSpan {
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) first: u32,
    pub(crate) pieces: u32,
    pub(crate) skew: u32,
}

/// [`CardSpan`] for offsets `[from, to)` (`from < to`) of a copy of title
/// memory from `start` on.
fn card_span_of(begin: usize, origin: usize, destination: usize) -> CardSpan {
    let pieces = pieces_of(begin, origin, destination);
    CardSpan {
        from: origin as u32,
        to: destination as u32,
        first: pieces.start as u32,
        pieces: pieces.len() as u32,
        skew: (begin % PIECE) as u32,
    }
}

/// The offsets of piece `i` of `span` that lie in the span, for a copy of
/// `len` bytes of title memory from `start` on: what is fetched and merged
/// of a piece the compare found differing.
fn card_piece_of(begin: usize, length: usize, span: &CardSpan, number: u32) -> (usize, usize) {
    let (low, high) = piece_at(begin, length, (span.first + number) as usize);
    (low.max(span.from as usize), high.min(span.to as usize))
}

/// The submission being prepared (its number among those started): what
/// [`Shadow::writing`] counts a declared range for ([`Flights`]).
static PREPARED: AtomicU64 = AtomicU64::new(0);

/// A submission's preparing begins (`crate::host`, under the submission
/// lock).
pub(crate) fn preparing(number: u64) {
    PREPARED.store(number, Ordering::Relaxed);
}

/// The number of the last send of changed ranges to the
/// card (`crate::host`'s order of the queue) that every fetch still to be
/// merged came after. Notes of sends up to it are of no use any more.
static RELAY_FETCHED: AtomicU64 = AtomicU64::new(0);

/// A fetch sent after send `number` is the oldest one that may still be
/// merged ([`RELAY_FETCHED`]).
pub(crate) fn relay_fetched(number: u64) {
    RELAY_FETCHED.fetch_max(number, Ordering::AcqRel);
}

/// How many submissions that are not copied back yet declared each range shaders may be writing (range, count, the last
/// submission that declared it).
///
/// Without it a range declared by two flights was one entry, and the end
/// of the first flight's copy-back removed it while the second was still
/// writing: the next refresh would have put title bytes over what the
/// second flight's shaders were writing.
///
/// A map by range (one run: a list searched from the start at each of the
/// 6,900 declarations a frame, with every flight in the air holding its
/// ranges once the settles were gone).
/// A copy's ranges shaders may be writing ([`Shadow::writing`]), in the
/// order declared, with a set of them: whether a range is there already is
/// asked at every declaration (6,900 a frame in that run), and a list of the
/// ranges of every flight in the air was searched from the start each
/// time.
///
/// `closed` holds the ranges declared only by [`Shadow::closing`]: closed
/// to refreshes and with no snapshot (nothing of them is put back).
#[derive(Default)]
struct Pending {
    list: Vec<(usize, usize)>,
    set: FastSet<(usize, usize)>,
    closed: FastSet<(usize, usize)>,
}

impl Pending {
    fn contains(&self, span: &(usize, usize)) -> bool {
        self.set.contains(span)
    }

    fn push(&mut self, span: (usize, usize)) {
        if self.set.insert(span) {
            self.list.push(span);
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&(usize, usize)) -> bool) {
        let (set, closed) = (&mut self.set, &mut self.closed);
        self.list.retain(|this_list| {
            let retained = keep(this_list);
            if !retained {
                set.remove(this_list);
                closed.remove(this_list);
            }
            retained
        });
    }

    /// Whether `range` is declared only as closed ([`Shadow::closing`]).
    fn closed(&self, span: &(usize, usize)) -> bool {
        !self.closed.is_empty() && self.closed.contains(span)
    }
}

impl ops::Deref for Pending {
    type Target = [(usize, usize)];
    fn deref(&self) -> &[(usize, usize)] {
        &self.list
    }
}

#[derive(Default)]
struct Flights(FastMap<(usize, usize), (u32, u64)>);

impl Flights {
    /// Submission `number` declares `range`: counted once for it, however
    /// often it declares it.
    fn declare(&mut self, span: (usize, usize), number: u64) {
        let or_insert_result = self.0.entry(span).or_insert((0, 0));
        if or_insert_result.0 == 0 || or_insert_result.1 != number {
            or_insert_result.0 += 1;
            or_insert_result.1 = number;
        }
    }

    /// One submission that declared `ranges` (each once) is copied back:
    /// fills the ranges no other submission still holds into `inline`
    /// (up to 8 entries without heap allocation), spilling into `spilled`
    /// only when more than 8 ranges become free at once.
    fn done_into(
        &mut self,
        spans: &[(usize, usize)],
        inline: &mut [(usize, usize); 8],
        spilled: &mut Vec<(usize, usize)>,
    ) -> usize {
        let mut inline_length = 0usize;
        for span in spans {
            let is_free = match self.0.get_mut(span) {
                Some(f) => {
                    f.0 = f.0.saturating_sub(1);
                    if f.0 == 0 {
                        self.0.remove(span);
                        true
                    } else {
                        false
                    }
                }
                // Not counted (declared before anything counted): free.
                None => true,
            };
            if is_free {
                if !spilled.is_empty() {
                    spilled.push(*span);
                } else if inline_length < inline.len() {
                    inline[inline_length] = *span;
                    inline_length += 1;
                } else {
                    spilled.reserve(spans.len());
                    spilled.extend_from_slice(inline);
                    spilled.push(*span);
                }
            }
        }
        inline_length
    }
}

/// The merge of what the card wrote in a stretch of a copy. `now` is what
/// the card's memory holds there, read once; `was` is the copy's reference
/// for the stretch (its snapshot, or the CPU's side of a copy in the card's
/// memory): what the card's memory held when it was last looked at;
/// `title` is title memory as just read. Every byte the card changed
/// (`now` differs from `was`) goes into `title`; every other byte of
/// `title` keeps what was read, so a byte the title wrote and the card did
/// not keeps the title's value. The runs of changed bytes that title memory
/// did not already hold are added to `runs`, as (offset in the stretch plus
/// `at`, bytes): those, and only those, are stored into title memory
/// ([`store_runs`]). A byte between them is not stored, not even with the
/// value just read: a title thread may write it between the read and the
/// store, and nothing excludes it (title writes to write-watched memory
/// fault nowhere), so the store would undo the title's write.
///
/// Nothing is stored into `now`'s source here, and the relay's callers
/// store nothing there: the card may be writing it for a later flight at
/// this moment, and a store there, even of the value just read, could undo
/// that write. Each caller sets the reference itself. (The merge of a
/// waited-for submission stores the merged stretch back into the copy.)
fn merge_piece_with(
    current_time: &[u8],
    was: &[u8],
    title: &mut [u8],
    location: usize,
    runs: &mut Vec<(usize, usize)>,
    difference_runs: &mut Vec<(usize, usize)>,
) {
    difference_runs.clear();
    changed_runs_into(current_time, was, difference_runs);
    for &(item, this_item) in difference_runs.iter() {
        let (card, title) = (
            &current_time[item..item + this_item],
            &mut title[item..item + this_item],
        );
        if title != card {
            title.copy_from_slice(card);
            runs.push((location + item, this_item));
        }
    }
}

fn merge_piece(
    current_time: &[u8],
    was: &[u8],
    title: &mut [u8],
    location: usize,
    runs: &mut Vec<(usize, usize)>,
) {
    let mut difference_runs = Vec::new();
    merge_piece_with(
        current_time,
        was,
        title,
        location,
        runs,
        &mut difference_runs,
    );
}

/// Stores the runs of a merge ([`merge_piece`]) into title memory: `runs`
/// are (offset, bytes) in `bytes`, whose offset 0 is title address `start`,
/// in order. One [`crate::watch::our_write`] over the runs' cover, from the
/// first run's first byte to the last run's last: the notices of a layer
/// write (final ranges, buffer objects, the title's textures, the fed heap)
/// and the opening of the guarded blocks are made once for the cover, under
/// one hold of the guards' lock, and the runs are written one by one
/// inside it. The notices over the cover are more than was stored, never
/// less: each only makes its consumer take title memory again. The bytes
/// between runs are not written, so the kernel's write watch marks only
/// the pages of runs; a title write between them marks its own.
///
/// What it costs: one kernel write (`crate::host::write_mapped`) per run,
/// all of them inside the one hold of the guards' lock, which a title
/// write to a guarded block anywhere waits for. A stretch of values the
/// card changed in some bytes and not others (floats whose high byte
/// stays) is a run every few bytes ([`STORED`] counts them). The bytes
/// stored.
fn store_runs(begin: usize, raw_bytes: &[u8], runs: &[(usize, usize)]) -> usize {
    let (Some(&(first, _)), Some(&(latest, n))) = (runs.first(), runs.last()) else {
        return 0;
    };
    let span_start = begin + first;
    let span_length = latest + n - first;
    // Install `safecopy`'s VEH backstop and hold off concurrent remaps BEFORE
    // `watch::our_write` may acquire `GUARDS`.
    safecopy::ensure_installed();
    let in_heap = regions::in_committed_heap(span_start, span_length);
    let _reading = (!in_heap)
        .then(|| watch::title_memory_reading_now(span_start, span_length))
        .flatten();
    watch::our_write(span_start, span_length, || {
        if in_heap {
            // Committed title heap: always PAGE_READWRITE and never remapped.
            for &(item, this_item) in runs {
                // SAFETY: `bytes[a..a + n]` is a valid slice and `[start + a, start + a + n)`
                // lies inside a committed writable title heap.
                unsafe {
                    ptr::copy_nonoverlapping(
                        raw_bytes[item..item + this_item].as_ptr(),
                        (begin + item) as *mut u8,
                        this_item,
                    );
                }
            }
        } else if _reading.is_some() {
            // View memory whose guards `our_write` just opened while remaps are held off:
            // write in place via VEH-protected copy (~5 ns/run instead of a kernel
            // `NtWriteVirtualMemory` syscall per run), falling back to `write_mapped` on any
            // unexpected unmapped/read-only page.
            for &(item, this_item) in runs {
                let target = (begin + item) as *mut u8;
                let source = raw_bytes[item..item + this_item].as_ptr();
                if !safecopy::write_in_place(target, source, this_item) {
                    crate::host::write_mapped(target, source, this_item);
                }
            }
        } else {
            for &(item, this_item) in runs {
                crate::host::write_mapped(
                    (begin + item) as *mut u8,
                    raw_bytes[item..item + this_item].as_ptr(),
                    this_item,
                );
            }
        }
    });
    let stored: usize = runs.iter().map(|&(_, item)| item).sum();
    #[cfg(feature = "diagnostics")]
    for (total, v) in STORED.iter().zip([1, runs.len(), span_length, stored]) {
        total.fetch_add(v as u64, Ordering::Relaxed);
    }
    stored
}

/// Diagnostics, since the last frame-rate line, of [`store_runs`]: stores,
/// their runs, the bytes from each store's first run to its last, and the
/// bytes stored ([`back_line`] says them).
#[cfg(feature = "diagnostics")]
static STORED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// `[from, to)` without the ranges of `skip`, in order.
pub(crate) fn outside(
    origin: usize,
    destination: usize,
    mut skip: Vec<(usize, usize)>,
) -> Vec<(usize, usize)> {
    skip.sort_unstable();
    let mut output = Vec::new();
    let mut location = origin;
    for (left, right) in skip {
        if right <= location {
            continue;
        }
        if left >= destination {
            break;
        }
        if left > location {
            output.push((location, left));
        }
        location = location.max(right);
    }
    if location < destination {
        output.push((location, destination));
    }
    output
}

/// Snapshot memory kept for reuse (already touched, so no page faults).
static POOL: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// An empty buffer with room for `n` bytes, from the pool if it has one
/// of about that size: a small copy's snapshot took the 174 MB buffer kept
/// for the big heap's, which then got another, until eight of them were
/// reserved (1.4 GB in one run).
fn pooled(number: usize) -> Vec<u8> {
    let mut pool = POOL.lock().unwrap_or_else(|error| error.into_inner());
    let most = number.saturating_mul(4).max(1 << 20);
    let fit = pool
        .iter()
        .enumerate()
        .filter(|(_, v)| v.capacity() >= number && v.capacity() <= most)
        .min_by_key(|(_, v)| v.capacity())
        .map(|(i, _)| i);
    let mut v = match fit {
        Some(this_fit) => pool.swap_remove(this_fit),
        None => Vec::with_capacity(number),
    };
    v.clear();
    v
}

/// Maximum total capacity (64 MiB) and single-buffer ceiling retained in [`POOL`].
const SNAPSHOT_POOL_KEPT: usize = 64 << 20;

/// Returns a snapshot buffer to the pool: refuses zero-capacity buffers and
/// single buffers larger than [`SNAPSHOT_POOL_KEPT`], keeps at most 8 buffers
/// totaling at most [`SNAPSHOT_POOL_KEPT`] bytes, and drops evictions outside
/// [`POOL`]'s lock.
fn give_back(raw_bytes: Vec<u8>) {
    if raw_bytes.capacity() == 0 || raw_bytes.capacity() > SNAPSHOT_POOL_KEPT {
        return;
    }
    let discarded = {
        let mut pool = POOL.lock().unwrap_or_else(|error| error.into_inner());
        pool.push(raw_bytes);
        pool.sort_by_key(|this_pool| Reverse(this_pool.capacity()));
        let mut discarded = if pool.len() > 8 {
            pool.drain(8..).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mut total = 0usize;
        let mut i = 0;
        while i < pool.len() {
            let following = total.saturating_add(pool[i].capacity());
            if following <= SNAPSHOT_POOL_KEPT {
                total = following;
                i += 1;
            } else {
                discarded.push(pool.remove(i));
            }
        }
        discarded
    };
    drop(discarded);
}

const NOT_WATCHED: u8 = 2;

// Fixed-size equality compiles to two SIMD comparisons on Windows x64.
// Only the first or last unequal chunk needs a byte-wise search.
const DIFF_CHUNK: usize = 32;

/// Where `a` and `b` first differ within their common length.
fn first_difference(raw_bytes: &[u8], this_bytes: &[u8]) -> Option<usize> {
    let length = raw_bytes.len().min(this_bytes.len());
    let (a_chunks, a_tail) = raw_bytes[..length].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = this_bytes[..length].as_chunks::<DIFF_CHUNK>();
    let (displacement, left, right) = match a_chunks
        .iter()
        .zip(b_chunks)
        .position(|(a_chunk, b_chunk)| a_chunk != b_chunk)
    {
        Some(i) => (i * DIFF_CHUNK, &a_chunks[i][..], &b_chunks[i][..]),
        None => (length - a_tail.len(), a_tail, b_tail),
    };
    left.iter()
        .zip(right)
        .position(|(x, y)| x != y)
        .map(|item| displacement + item)
}

/// Where `a` and `b` last differ within their common length.
fn last_difference(raw_bytes: &[u8], this_bytes: &[u8]) -> Option<usize> {
    let length = raw_bytes.len().min(this_bytes.len());
    let (a_chunks, a_tail) = raw_bytes[..length].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = this_bytes[..length].as_chunks::<DIFF_CHUNK>();
    if let Some(i) = a_tail.iter().zip(b_tail).rposition(|(x, y)| x != y) {
        return Some(length - a_tail.len() + i);
    }
    let chunk = a_chunks
        .iter()
        .zip(b_chunks)
        .rposition(|(a_chunk, b_chunk)| a_chunk != b_chunk)?;
    a_chunks[chunk]
        .iter()
        .zip(&b_chunks[chunk])
        .rposition(|(x, y)| x != y)
        .map(|item| chunk * DIFF_CHUNK + item)
}

/// The unit shader writes are looked for and put back in.
const PIECE: usize = 64 << 10;

// The snapshots of a submission's shader-written ranges, and the compare
// that finds what the shaders wrote, run on several threads across ranges.
//
// Both ran range by range on the submitting thread, a range on several
// threads only if it was 16 MiB or more. The ranges left on the CPU's side
// since the big buffers went to the card are small and many: in one run,
// 7,024 declared ranges a frame, 375 MB of them compared after the card
// ran in 563 pieces of work, none of 16 MiB: 51 ms a frame of snapshots
// and 35 ms of comparing, one thread, bound by one core's memory speed.
//
// So a submission's snapshots are noted as it is prepared
// and taken together when its refreshes are done, just before it goes to
// the card ([`take_snapshots`]), and the compares of everything declared
// run together after the card ([`find_all`]), both cut into pieces of
// work of about 1 MiB for a few threads that are kept ([`wide`]). The
// bytes taken and the bytes compared are the same ones: a range's bytes
// cannot change between the moment it is declared and the end of the
// preparing (a declared range is left alone by every refresh, the title's
// own copies write title memory and not the copy, and the card runs the
// lists only afterwards).

mod first_fill;
mod radix;
mod wide_small;
pub(crate) use wide_small::Work;

type Job = Box<dyn FnOnce() + Send>;

/// Threads kept for [`wide`]: what they are to do, a batch to each call
/// of it, and the word that there is something.
struct Workers {
    jobs: Mutex<Vec<WideBatch>>,
    more: Condvar,
}

/// The jobs of one call of [`wide`] not yet taken: the call's number and
/// the jobs.
struct WideBatch {
    #[cfg(feature = "diagnostics")]
    id: u64,
    jobs: VecDeque<Job>,
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// This thread's calls of [`wide`] are counted apart ([`wide_behind`]).
    static WIDE_BEHIND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The calling thread's calls of [`wide`] are counted apart from the
/// submitting side's ([`WIDE_POOL`]: the thread that lands flights).
pub(crate) fn wide_behind() {
    #[cfg(feature = "diagnostics")]
    WIDE_BEHIND.with(|b| b.set(true));
}

/// Since the last frame-rate line, of [`wide`] calls of more than one job:
/// calls of the submitting side and their wall time (microseconds), the
/// time those callers waited for the kept threads after their own jobs;
/// the same for calls from behind ([`wide_behind`]); jobs of another call
/// run by a caller.
#[cfg(feature = "diagnostics")]
static WIDE_POOL: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// [`WIDE_POOL`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn wide_stats() -> [u64; 7] {
    std::array::from_fn(|i| WIDE_POOL[i].swap(0, Ordering::Relaxed))
}

/// The next job: the first batch's; empty batches are let go.
fn next_job(batches: &mut Vec<WideBatch>) -> Option<Job> {
    let choice = batches.iter().position(|batch| !batch.jobs.is_empty())?;
    let task = batches[choice].jobs.pop_front();
    batches.retain(|batch| !batch.jobs.is_empty());
    task
}

fn wide_threads() -> usize {
    thread::available_parallelism()
        .map_or(4, |value| value.get() / 4)
        .clamp(2, 6)
}

fn workers() -> &'static Workers {
    static WORKERS: OnceLock<Workers> = OnceLock::new();
    static STARTED: Once = Once::new();
    let workers = WORKERS.get_or_init(|| Workers {
        jobs: Mutex::new(Vec::new()),
        more: Condvar::new(),
    });
    STARTED.call_once(|| {
        let wide_threads_result = wide_threads();
        for index in 0..wide_threads_result {
            let _ = Builder::new()
                .name(format!("velo-wide-{index}"))
                .spawn(move || {
                    crate::host::frame_thread();
                    let workers = WORKERS.get().expect("made above");
                    loop {
                        let task = {
                            let mut tasks = workers
                                .jobs
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            let _noted = stall::doing(Doing::Idle, 0);
                            loop {
                                if let Some(task) = next_job(&mut tasks) {
                                    break task;
                                }
                                tasks = workers
                                    .more
                                    .wait(tasks)
                                    .unwrap_or_else(|error| error.into_inner());
                            }
                        };
                        let _zone = velo_tracy::zone!("refresh job");
                        task();
                    }
                });
        }
    });
    workers
}

/// Runs `jobs` (about `work` in all) on the kept threads and on this one,
/// and returns when all of them are done. The jobs copy and compare memory;
/// they do not panic. With `VELO_WIDE_SMALL` (default ON), work below the
/// fan-out threshold runs inline and larger work wakes only as many helpers
/// as the estimate justifies.
fn wide(workload: Work, tasks: Vec<Job>) {
    wide_with(wide_small::on(), workload, tasks);
}

fn wide_with(small: bool, workload: Work, tasks: Vec<Job>) {
    let _zone = velo_tracy::zone!("refreshes spread over threads");
    let threads = wide_threads();
    let wide_small::Plan::Wake(wake) = wide_small::plan(small, workload, tasks.len(), threads)
    else {
        for task in tasks {
            task();
        }
        return;
    };
    #[cfg(feature = "diagnostics")]
    let (id, behind, started) = {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        (
            CALLS.fetch_add(1, Ordering::Relaxed),
            WIDE_BEHIND.with(|b| b.get()),
            std::time::Instant::now(),
        )
    };
    let workers = workers();
    let left = Arc::new((Mutex::new(tasks.len()), Condvar::new()));
    {
        let mut queue = workers
            .jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let tasks = tasks
            .into_iter()
            .map(|task| {
                let left = left.clone();
                Box::new(move || {
                    task();
                    let mut n = left.0.lock().unwrap_or_else(|error| error.into_inner());
                    *n -= 1;
                    if *n == 0 {
                        left.1.notify_all();
                    }
                }) as Job
            })
            .collect();
        queue.push(WideBatch {
            #[cfg(feature = "diagnostics")]
            id,
            jobs: tasks,
        });
    }
    for _ in 0..wake {
        workers.more.notify_one();
    }
    loop {
        let task = {
            let mut queue = workers
                .jobs
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            // Whatever is at the head of the line.
            #[cfg(feature = "diagnostics")]
            let foreign = queue
                .iter()
                .position(|this_queue| !this_queue.jobs.is_empty())
                .is_some_and(|value| queue[value].id != id);
            let task = next_job(&mut queue);
            #[cfg(feature = "diagnostics")]
            if foreign && task.is_some() {
                WIDE_POOL[6].fetch_add(1, Ordering::Relaxed);
            }
            task
        };
        match task {
            Some(task) => {
                let _zone = velo_tracy::zone!("refresh job");
                task()
            }
            None => break,
        }
    }
    #[cfg(feature = "diagnostics")]
    let ran = started.elapsed();
    let mut n = left.0.lock().unwrap_or_else(|error| error.into_inner());
    let _noted = stall::doing(Doing::WideWait, *n as u64);
    while *n > 0 {
        n = left.1.wait(n).unwrap_or_else(|error| error.into_inner());
    }
    drop(n);
    #[cfg(feature = "diagnostics")]
    {
        let location = if behind { 3 } else { 0 };
        WIDE_POOL[location].fetch_add(1, Ordering::Relaxed);
        WIDE_POOL[location + 1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        WIDE_POOL[location + 2].fetch_add(
            started.elapsed().saturating_sub(ran).as_micros() as u64,
            Ordering::Relaxed,
        );
    }
}

/// [`wide`], for the host's own work on host copies (a submission's
/// refreshes, the merge of what shaders wrote to card copies).
pub(crate) fn wide_run(workload: Work, tasks: Vec<Box<dyn FnOnce() + Send>>) {
    wide(workload, tasks);
}

/// About this many bytes to a piece of work for [`wide`].
const WIDE_JOB: usize = 1 << 20;

/// The snapshots noted while a submission is prepared
/// (from, to, bytes), taken by [`take_snapshots`].
static SNAPS: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

/// When a submission's refreshes are done and before its lists go to the
/// card: takes the snapshots [`Shadow::writing`] noted.
#[inline(never)]
pub(crate) fn take_snapshots() {
    let _zone = velo_tracy::zone!("snapshots of ranges shaders may write");
    let snaps = mem::take(&mut *SNAPS.lock().unwrap_or_else(|error| error.into_inner()));
    if snaps.is_empty() {
        return;
    }
    RACE[6].fetch_add(snaps.len() as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    let _timed = Timed(std::time::Instant::now(), 9);
    #[cfg(feature = "diagnostics")]
    SNAP_STATS[8].fetch_add(1, Ordering::Relaxed);
    let workload = Work::bytes(snaps.len(), snaps.iter().map(|snapshot| snapshot.2).sum());
    wide(workload, copy_jobs(snaps));
}

/// Diagnostics, since the last frame-rate line: refreshes around declared
/// ranges ([`Shadow::update`]) and the gaps they refreshed.
#[cfg(feature = "diagnostics")]
static GAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`GAPS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn gaps_stats() -> [u64; 2] {
    std::array::from_fn(|i| GAPS[i].swap(0, Ordering::Relaxed))
}

/// Diagnostics, since the last frame-rate line, of [`Shadow::writing`]:
/// calls (0), declared ranges they found in the copy (1), microseconds
/// waiting for the lock of `pending` (2), of the flights' counts (3), of
/// `before` (4), (5 unused); snapshot buffers made (6) and
/// the microseconds that took (7); [`take_snapshots`] calls (8) and their
/// microseconds (9); bytes noted for snapshots (10); flights' counted
/// ranges the calls found (11); calls that found the snapshot's memory
/// without `before`'s lock (12).
#[cfg(feature = "diagnostics")]
static SNAP_STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

/// [`SNAP_STATS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn snap_stats() -> [u64; 13] {
    std::array::from_fn(|i| SNAP_STATS[i].swap(0, Ordering::Relaxed))
}

/// Diagnostics: adds the microseconds since its start to [`SNAP_STATS`]'s
/// slot when dropped.
#[cfg(feature = "diagnostics")]
struct Timed(std::time::Instant, usize);

#[cfg(feature = "diagnostics")]
impl Drop for Timed {
    fn drop(&mut self) {
        SNAP_STATS[self.1].fetch_add(self.0.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// `m` locked; with diagnostics, the time spent waiting for it (only when
/// it was held) counted in [`SNAP_STATS`]'s slot `slot`.
fn locked<T>(m: &Mutex<T>, slot: usize) -> MutexGuard<'_, T> {
    match m.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => {
            #[cfg(feature = "diagnostics")]
            let waiting = std::time::Instant::now();
            let g = m.lock().unwrap_or_else(|error| error.into_inner());
            #[cfg(feature = "diagnostics")]
            SNAP_STATS[slot].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            #[cfg(not(feature = "diagnostics"))]
            let _ = slot;
            g
        }
    }
}

/// `copies` (from, to, bytes) as pieces of work of about [`WIDE_JOB`]
/// bytes each: long ones cut, short ones together.
fn copy_jobs(copies: Vec<(usize, usize, usize)>) -> Vec<Job> {
    let mut tasks: Vec<Job> = Vec::new();
    let mut group: Vec<(usize, usize, usize)> = Vec::new();
    let mut raw_bytes = 0;
    let flush = |group: &mut Vec<(usize, usize, usize)>, tasks: &mut Vec<Job>| {
        let group = mem::take(group);
        if !group.is_empty() {
            tasks.push(Box::new(move || {
                for (source, target, length) in group {
                    // SAFETY: the caller's ranges: a host copy's mapping and
                    // its snapshot, which do not overlap.
                    unsafe {
                        ptr::copy_nonoverlapping(source as *const u8, target as *mut u8, length)
                    };
                }
            }));
        }
    };
    for (source, target, length) in copies {
        let mut location = 0;
        while location < length {
            let n = (WIDE_JOB - raw_bytes).min(length - location);
            group.push((source + location, target + location, n));
            location += n;
            raw_bytes += n;
            if raw_bytes >= WIDE_JOB {
                flush(&mut group, &mut tasks);
                raw_bytes = 0;
            }
        }
    }
    flush(&mut group, &mut tasks);
    tasks
}

/// Reusable worker scratch for [`find_all_into`] on `relay_worker`.
#[derive(Default)]
pub(crate) struct FindScratch {
    scans: Vec<(usize, usize, usize, usize, usize)>,
    pub(crate) pieces: Vec<(usize, usize)>,
    pub(crate) spans: Vec<(usize, usize)>,
}

impl FindScratch {
    pub(crate) fn trim(&mut self) {
        crate::host::Reuse::reuse(&mut self.scans);
        crate::host::Reuse::reuse(&mut self.pieces);
        crate::host::Reuse::reuse(&mut self.spans);
    }
}

fn fill_scans(
    workload: &[(Arc<Shadow>, usize, usize)],
    scans: &mut Vec<(usize, usize, usize, usize, usize)>,
) -> usize {
    scans.clear();
    scans.reserve(workload.len());
    let mut total_bytes = 0usize;
    for (shadow, address, finish) in workload {
        let (origin, destination) = shadow.inside(*address, finish.saturating_sub(*address));
        let length = destination.saturating_sub(origin);
        if shadow.mapped {
            mapped_read(1, length);
        }
        total_bytes = total_bytes.saturating_add(length);
        // The snapshot's memory stays until the range is done with
        // (`copy_back_done`), which comes after this.
        let scan = match shadow
            .before
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
        {
            Some(earlier) => (
                shadow.data as usize,
                earlier.as_ptr() as usize,
                shadow.start as usize,
                origin,
                destination,
            ),
            None => {
                if origin < destination {
                    let identifier = shadow.id;
                    race(4, || {
                        format!(
                            "copy {identifier}: compare of {address:#x}..{finish:#x} found no snapshot"
                        )
                    });
                }
                (0, 0, 0, 0, 0)
            }
        };
        scans.push(scan);
    }
    total_bytes
}

/// Zero-allocation steady-state variant of [`find_all`] writing flat `(at, n)`
/// ranges into `scratch.pieces` and per-work-item `(start, end)` bounds into
/// `scratch.spans`. Bypasses `Arc<Mutex<Found>>` and `Box<dyn FnOnce>` when
/// the scan executes on the calling thread (`total_bytes <= WIDE_JOB` or
/// `wide_small::plan` returns `Inline`).
pub(crate) fn find_all_into(workload: &[(Arc<Shadow>, usize, usize)], scratch: &mut FindScratch) {
    let _zone = velo_tracy::zone!("what shaders wrote: find changed pieces");
    scratch.pieces.clear();
    scratch.spans.clear();
    let total_bytes = fill_scans(workload, &mut scratch.scans);
    let count = scratch.scans.len();
    scratch.spans.reserve(count);
    let est_jobs = total_bytes.div_ceil(WIDE_JOB).max(1);
    let wake = total_bytes > WIDE_JOB
        && matches!(
            wide_small::plan(
                wide_small::on(),
                Work::bytes(count, total_bytes),
                est_jobs,
                wide_threads(),
            ),
            wide_small::Plan::Wake(_)
        );
    if !wake {
        let _wide_zone = velo_tracy::zone!("refreshes spread over threads");
        for &(payload, earlier, start, origin, destination) in &scratch.scans {
            let begin = scratch.pieces.len();
            let mut location = origin;
            while location < destination {
                let n = (PIECE - (start + location) % PIECE).min(destination - location);
                // SAFETY: inside the copy's mapping and its snapshot
                // (which holds the copy's bytes at the copy's offsets);
                // nothing writes either while a submission's results
                // are compared.
                let (current_time, previous) = unsafe {
                    (
                        slice::from_raw_parts((payload + location) as *const u8, n),
                        slice::from_raw_parts((earlier + location) as *const u8, n),
                    )
                };
                if current_time != previous {
                    scratch.pieces.push((location, n));
                }
                location += n;
            }
            scratch.spans.push((begin, scratch.pieces.len()));
        }
        return;
    }
    let nested = find_pieces(scratch.scans.clone());
    for pieces in nested {
        let begin = scratch.pieces.len();
        scratch.pieces.extend(pieces);
        scratch.spans.push((begin, scratch.pieces.len()));
    }
}

/// For each of `work` (a copy not in the card's memory
/// and a range `[address, end)` its shaders may have written, declared and
/// not yet done), the 64 KiB pieces that differ from the snapshot, as
/// [`Shadow::copy_back_with`] takes them; found on several threads.
pub(crate) fn find_all(workload: &[(Arc<Shadow>, usize, usize)]) -> Vec<Vec<(usize, usize)>> {
    let _zone = velo_tracy::zone!("what shaders wrote: find changed pieces");
    let mut scans = Vec::with_capacity(workload.len());
    let total_bytes = fill_scans(workload, &mut scans);
    if total_bytes <= WIDE_JOB {
        let _wide_zone = velo_tracy::zone!("refreshes spread over threads");
        let mut output = Vec::with_capacity(scans.len());
        for (payload, earlier, begin, origin, destination) in scans {
            let mut pieces = Vec::new();
            let mut location = origin;
            while location < destination {
                let n = (PIECE - (begin + location) % PIECE).min(destination - location);
                // SAFETY: inside the copy's mapping and its snapshot.
                let (current_time, previous) = unsafe {
                    (
                        slice::from_raw_parts((payload + location) as *const u8, n),
                        slice::from_raw_parts((earlier + location) as *const u8, n),
                    )
                };
                if current_time != previous {
                    pieces.push((location, n));
                }
                location += n;
            }
            output.push(pieces);
        }
        return output;
    }
    find_pieces(scans)
}

/// For each of `scans` (where a copy's bytes are, where its snapshot's
/// are, the title address the copy starts at, offsets from and to): the
/// 64 KiB pieces (cut at multiples of 64 KiB of title memory, as
/// [`Shadow::differing`] cuts them) of `[from, to)` whose bytes differ, as
/// (offset, bytes) in order. On several threads ([`wide`]), in pieces of
/// work of about [`WIDE_JOB`] bytes that hold whole pieces.
fn find_pieces(scans: Vec<(usize, usize, usize, usize, usize)>) -> Vec<Vec<(usize, usize)>> {
    // What a job finds: (which scan, its place among that scan's jobs, the
    // pieces).
    type Found = Vec<(usize, usize, Vec<(usize, usize)>)>;
    // A job's part of a scan: the scan, then which and place.
    type Part = (usize, usize, usize, usize, usize, usize, usize);
    let located: Arc<Mutex<Found>> = Arc::default();
    let mut tasks: Vec<Job> = Vec::new();
    let mut group: Vec<Part> = Vec::new();
    let mut raw_bytes = 0;
    let flush = |group: &mut Vec<Part>, tasks: &mut Vec<Job>| {
        let group = mem::take(group);
        if group.is_empty() {
            return;
        }
        let located = located.clone();
        tasks.push(Box::new(move || {
            let mut mine: Found = Vec::with_capacity(group.len());
            for (payload, earlier, begin, origin, destination, which, place) in group {
                let mut pieces = Vec::new();
                let mut location = origin;
                while location < destination {
                    let n = (PIECE - (begin + location) % PIECE).min(destination - location);
                    // SAFETY: inside the copy's mapping and its snapshot
                    // (which holds the copy's bytes at the copy's offsets);
                    // nothing writes either while a submission's results
                    // are compared.
                    let (current_time, previous) = unsafe {
                        (
                            slice::from_raw_parts((payload + location) as *const u8, n),
                            slice::from_raw_parts((earlier + location) as *const u8, n),
                        )
                    };
                    if current_time != previous {
                        pieces.push((location, n));
                    }
                    location += n;
                }
                mine.push((which, place, pieces));
            }
            located
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .extend(mine);
        }));
    };
    let total = scans.len();
    let workload = Work::bytes(
        total,
        scans.iter().map(|scan| scan.4.saturating_sub(scan.3)).sum(),
    );
    for (which, (payload, earlier, begin, origin, destination)) in scans.into_iter().enumerate() {
        let (mut location, mut place) = (origin, 0);
        while location < destination {
            // Cut where pieces end, so that every job sees whole pieces.
            let space_left = (WIDE_JOB - raw_bytes).max(PIECE);
            let mut following = (location + space_left).min(destination);
            if following < destination {
                following -= (begin + following) % PIECE;
                if following <= location {
                    following = (location + PIECE - (begin + location) % PIECE).min(destination);
                }
            }
            group.push((payload, earlier, begin, location, following, which, place));
            raw_bytes += following - location;
            place += 1;
            location = following;
            if raw_bytes >= WIDE_JOB {
                flush(&mut group, &mut tasks);
                raw_bytes = 0;
            }
        }
    }
    flush(&mut group, &mut tasks);
    wide(workload, tasks);
    let mut located = mem::take(&mut *located.lock().unwrap_or_else(|error| error.into_inner()));
    located.sort_unstable_by_key(|this_located| (this_located.0, this_located.1));
    let mut output = vec![Vec::new(); total];
    for (which, _, pieces) in located {
        output[which].extend(pieces);
    }
    output
}

/// Since the last frame-rate line, of the shader-written ranges looked for
/// on the CPU (copies not in the card's memory): bytes snapshotted in
/// windows outside buffers and in title buffers' copies; bytes compared in
/// windows, in buffers' copies, and of those in copies of 1 MiB or more;
/// ranges compared in windows and in buffers' copies.
static BACK_CLASS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// For the frame-rate line: where the CPU's search for shader writes goes
/// (per frame). A copy of a title buffer can go to the card's memory,
/// where the card does the search ([`CARD_LEAST`]); a
/// window outside buffers cannot as the code stands.
pub(crate) fn back_line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        let s = STORED
            .each_ref()
            .map(|item| item.swap(0, Ordering::Relaxed) as f64 / frames);
        if s[0] > 0.0 {
            tracing::debug!(
                "what the card changed, stored into title memory per frame: {:.1} stores of {:.1} runs, {:.1} KB stored \
                 of {:.1} KB from each store's first run to its last",
                s[0],
                s[1],
                s[3] / 1024.0,
                s[2] / 1024.0,
            );
        }
    }
    let c: Vec<f64> = BACK_CLASS
        .iter()
        .map(|back_class| back_class.swap(0, Ordering::Relaxed) as f64 / frames)
        .collect();
    if c.iter().all(|&item| item == 0.0) {
        return;
    }
    let mb = |amount: f64| amount / (1 << 20) as f64;
    tracing::debug!(
        "shader writes looked for on the CPU per frame: {:.1} MB compared in {:.0} ranges of windows outside buffers ({:.1} MB \
         snapshotted), {:.1} MB in {:.0} ranges of title buffers' copies ({:.1} MB snapshotted), of them {:.1} MB in copies \
         of 1 MiB or more (the card would look there)",
        mb(c[2]),
        c[5],
        mb(c[0]),
        mb(c[3]),
        c[6],
        mb(c[1]),
        mb(c[4]),
    );
}

/// What [`Shadow::copy_back_with`] does with a piece that differs from the
/// snapshot: `host` is the copy's bytes there, `old` the snapshot's. From
/// the first byte that differs to the last, title memory is read into
/// `title` (scratch, sized to that stretch) by `read` (the stretch's offset
/// in the piece, where to), the GPU's bytes are put in ([`merge_piece`])
/// and `host` takes the result. The stretch's offset in the piece, with
/// `runs` (scratch) holding the runs to store, as offsets in the stretch
/// (the bytes are `title`'s); none if nothing differs or title memory is
/// not there.
fn back_piece(
    host: &mut [u8],
    raw_bytes: &[u8],
    title: &mut Vec<u8>,
    runs: &mut Vec<(usize, usize)>,
    read: impl FnOnce(usize, &mut [u8]) -> bool,
) -> Option<usize> {
    // From the first byte that differs to the last: title memory is read
    // there only (a shader that sets a few words of a piece cost a read, a
    // walk and a write of all 64 KiB of it).
    let first = first_difference(host, raw_bytes)?;
    let latest = last_difference(host, raw_bytes).unwrap_or(first);
    let n = latest + 1 - first;
    let (host, previous) = (&mut host[first..=latest], &raw_bytes[first..=latest]);
    title.clear();
    title.resize(n, 0);
    if !read(first, title) {
        return None;
    }
    // Title memory with the GPU's bytes put in; the copy takes the title's
    // bytes in turn (a title write after the read marks its page written,
    // and the copy's next refresh takes it).
    runs.clear();
    merge_piece(host, previous, title, 0, runs);
    host.copy_from_slice(title);
    (!runs.is_empty()).then_some(first)
}

/// Zero-fill-free variant of [`back_piece`] used when `VELO_SHADOW_FAST_LOOKUP=1`:
/// reserves `n` bytes in `title` and writes directly into `spare_capacity_mut()[..n]`,
/// setting `title.len() = n` only after `read` confirms every byte was written.
/// # Safety
/// `read` must initialize every byte in the slice passed to it whenever it returns `true`.
unsafe fn back_piece_uninit(
    host: &mut [u8],
    raw_bytes: &[u8],
    title: &mut Vec<u8>,
    runs: &mut Vec<(usize, usize)>,
    read: impl FnOnce(usize, &mut [MaybeUninit<u8>]) -> bool,
) -> Option<usize> {
    let first = first_difference(host, raw_bytes)?;
    let latest = last_difference(host, raw_bytes).unwrap_or(first);
    let n = latest + 1 - first;
    let (host, previous) = (&mut host[first..=latest], &raw_bytes[first..=latest]);
    title.clear();
    title.reserve(n);
    if !read(first, &mut title.spare_capacity_mut()[..n]) {
        return None;
    }
    // SAFETY: `read` returned `true` only after initializing all `n` bytes.
    unsafe { title.set_len(n) };
    runs.clear();
    merge_piece(host, previous, title, 0, runs);
    host.copy_from_slice(title);
    (!runs.is_empty()).then_some(first)
}

/// Since the last frame-rate line, of [`Shadow::merge_under_writes`]: pages
/// compared, changed runs put in, and their bytes.
static MERGED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// [`MERGED`], taken.
pub(crate) fn merged_stats() -> [u64; 3] {
    [0, 1, 2].map(|item| MERGED[item].swap(0, Ordering::Relaxed))
}

/// The runs of bytes where `now` differs from `was` (of one length), as
/// (offset, bytes) in order: every differing byte is in a run and no equal
/// byte is.
fn changed_runs_scalar_into(current_time: &[u8], was: &[u8], runs: &mut Vec<(usize, usize)>) {
    let n = current_time.len().min(was.len());
    let mut i = 0;
    while i < n {
        // Equal bytes, eight at a time while they last.
        while i + 8 <= n && current_time[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && current_time[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i < n && current_time[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
}

#[cfg(test)]
fn changed_runs_scalar(current_time: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    changed_runs_scalar_into(current_time, was, &mut runs);
    runs
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn changed_runs_avx2_into(current_time: &[u8], was: &[u8], runs: &mut Vec<(usize, usize)>) {
    use std::arch::x86_64::{__m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8};

    let n = current_time.len().min(was.len());
    let now_pointer = current_time.as_ptr();
    let was_pointer = was.as_ptr();
    let mut i = 0;
    while i < n {
        // Skip equal bytes 32 at a time using AVX2 unaligned loads.
        while i + 32 <= n {
            // SAFETY: i + 32 <= n <= now.len(), was.len(), and _mm256_loadu_si256
            // permits arbitrary byte alignment.
            let eq = unsafe {
                let call_result = _mm256_loadu_si256(now_pointer.add(i) as *const __m256i);
                let result = _mm256_loadu_si256(was_pointer.add(i) as *const __m256i);
                _mm256_movemask_epi8(_mm256_cmpeq_epi8(call_result, result)) as u32
            };
            if eq == u32::MAX {
                i += 32;
            } else {
                i += (!eq).trailing_zeros() as usize;
                break;
            }
        }
        while i + 8 <= n && current_time[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && current_time[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        // Skip differing bytes 32 at a time using AVX2 unaligned loads.
        while i + 32 <= n {
            // SAFETY: i + 32 <= n <= now.len(), was.len().
            let eq = unsafe {
                let call_result = _mm256_loadu_si256(now_pointer.add(i) as *const __m256i);
                let result = _mm256_loadu_si256(was_pointer.add(i) as *const __m256i);
                _mm256_movemask_epi8(_mm256_cmpeq_epi8(call_result, result)) as u32
            };
            if eq == 0 {
                i += 32;
            } else {
                i += eq.trailing_zeros() as usize;
                break;
            }
        }
        while i < n && current_time[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
}

fn changed_runs_into(current_time: &[u8], was: &[u8], runs: &mut Vec<(usize, usize)>) {
    #[cfg(target_arch = "x86_64")]
    {
        if current_time.len().min(was.len()) >= 32 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime AVX2 feature check succeeded above.
            unsafe { changed_runs_avx2_into(current_time, was, runs) };
            return;
        }
    }
    changed_runs_scalar_into(current_time, was, runs);
}

fn changed_runs(current_time: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    changed_runs_into(current_time, was, &mut runs);
    runs
}

/// Host copies alive (also those only a list, a descriptor pass or a
/// snapshot still holds) and the bytes of title memory they copy.
pub(crate) static LIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Of them, copies of memory the GPU owns ([`Shadow::owned`]): how many,
/// their buffers' bytes in the card's memory, and how many are windows
/// outside buffers.
static OWNED_LIVE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the reservations' lines: [`OWNED_LIVE`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn owned_copies() -> [u64; 3] {
    std::array::from_fn(|i| OWNED_LIVE[i].load(Ordering::Relaxed))
}

/// For the alias pool's line (`crate::regions::log_pool`): the copies of
/// memory the GPU owns that start in `[from, to)` and are not taken
/// buffers' ([`Shadow::owned`]), each once: its title memory (start,
/// length) and whether it is a window outside buffers. Read only.
#[cfg(feature = "diagnostics")]
pub(crate) fn owned_in(origin: u64, destination: u64) -> Vec<(u64, u64, bool)> {
    let mut visited = std::collections::HashSet::new();
    let mut output = Vec::new();
    let mut add = |this_shadow: &Arc<Shadow>| {
        if this_shadow.owned
            && !this_shadow.taken
            && !this_shadow.fed
            && !this_shadow.pieces
            && this_shadow.uploaded.is_none()
            && visited.insert(Arc::as_ptr(this_shadow) as usize)
        {
            output.push((this_shadow.start, this_shadow.len, this_shadow.window));
        }
    };
    for record in buffers().map().range((origin, 0)..(destination, 0)) {
        if let Some(this_shadow) = &record.1.shadow {
            add(this_shadow);
        }
    }
    for item in LOOSE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .range((origin, 0)..(destination, 0))
    {
        add(item.1);
    }
    output
}

/// Of them, copies of taken buffers of the write-combined heap
/// ([`Shadow::taken`]): how many, and their buffers' bytes in the card's
/// memory.
static TAKEN_LIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the write-combined heap's lines: [`TAKEN_LIVE`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn taken_copies() -> [u64; 2] {
    std::array::from_fn(|i| TAKEN_LIVE[i].load(Ordering::Relaxed))
}

/// Copies of buffer objects of `crate::bufobj` ([`Shadow::uploaded_copy`]): how
/// many, and their buffers' bytes in the card's memory. Not among
/// [`OWNED_LIVE`].
static UPLOADED_LIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the buffer objects' lines: [`UPLOADED_LIVE`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn uploaded_copies() -> [u64; 2] {
    std::array::from_fn(|i| UPLOADED_LIVE[i].load(Ordering::Relaxed))
}

impl Drop for Shadow {
    fn drop(&mut self) {
        if let Some(slab) = self.slab.take() {
            copyslab::give_back(slab);
        }
        // Never counted (`Shadow::pieces`).
        if self.pieces {
            return;
        }
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        LIVE[1].fetch_sub(self.len, Ordering::Relaxed);
        let window = self.window;
        if self.mapped {
            MAPPED[0].fetch_sub(self.len, Ordering::Relaxed);
        }
        if self.uploaded.is_some() {
            UPLOADED_LIVE[0].fetch_sub(1, Ordering::Relaxed);
            UPLOADED_LIVE[1].fetch_sub(self.copy_capacity(), Ordering::Relaxed);
        } else if self.fed || self.gut.is_some() {
            // Not among the copies of memory the GPU owns.
        } else if self.owned {
            OWNED_LIVE[0].fetch_sub(1, Ordering::Relaxed);
            OWNED_LIVE[1].fetch_sub(self.copy_capacity(), Ordering::Relaxed);
            if window {
                OWNED_LIVE[2].fetch_sub(1, Ordering::Relaxed);
            }
            if self.taken {
                TAKEN_LIVE[0].fetch_sub(1, Ordering::Relaxed);
                TAKEN_LIVE[1].fetch_sub(self.copy_capacity(), Ordering::Relaxed);
            }
        } else if self.card.is_none()
            && !window
            && !self.mapped
            && self.len.next_multiple_of(1 << 16) < CARD_LEAST
        {
            SMALL[0].fetch_sub(1, Ordering::Relaxed);
        }
        if let Some(card) = &mut self.card {
            CARD_BYTES[0].fetch_sub(card.size, Ordering::Relaxed);
            if card
                .before
                .get_mut()
                .unwrap_or_else(|error| error.into_inner())
                .is_some()
            {
                CARD_BYTES[1].fetch_sub(card_hash_bytes(card.size), Ordering::Relaxed);
            }
        }
    }
}

/// The 64 KiB pieces, cut at multiples of 64 KiB of title memory, that
/// hold offsets `[from, to)` of a copy of memory from `start` on
/// (`from < to`); piece 0 holds offset 0.
fn pieces_of(begin: usize, origin: usize, destination: usize) -> Range<usize> {
    let first = begin / PIECE;
    (begin + origin) / PIECE - first..(begin + destination - 1) / PIECE - first + 1
}

/// The offsets that piece `piece` holds of a copy of `len` bytes of memory
/// from `start` on.
fn piece_at(begin: usize, length: usize, piece: usize) -> (usize, usize) {
    let first = begin / PIECE;
    let low = ((first + piece) * PIECE).saturating_sub(begin);
    let high = ((first + piece + 1) * PIECE - begin).min(length);
    (low, high)
}

/// Copies of windows outside buffers let go since the start, and their
/// bytes.
static LET_GO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the memory line: the windows let go since the start and their
/// bytes, and of the bytes of the windows alive, how many lie between the
/// lowest and the highest address ever asked for in each.
#[cfg(feature = "diagnostics")]
pub(crate) fn windows() -> [u64; 3] {
    let requested: u64 = {
        let loose = LOOSE.lock().unwrap_or_else(|error| error.into_inner());
        loose
            .values()
            .map(|item| {
                let low = item.asked[0].load(Ordering::Relaxed);
                let high = item.asked[1].load(Ordering::Relaxed);
                high.saturating_sub(low)
            })
            .sum()
    };
    [
        LET_GO[0].load(Ordering::Relaxed),
        LET_GO[1].load(Ordering::Relaxed),
        requested,
    ]
}

/// For the memory line, of the windows alive: the bytes of their pages
/// ever copied from title memory (the rest of each window is memory the
/// host zeroed and nothing read: what a window made no bigger than what is
/// read would not hold); the windows a descriptor slot shows and their
/// bytes (they stay until the title writes the slot again); the windows a
/// list or a pass over the heap holds and their bytes; and the windows
/// asked for without a length (root views) and their bytes.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_use() -> [u64; 7] {
    let mut output = [0u64; 7];
    let loose = LOOSE.lock().unwrap_or_else(|error| error.into_inner());
    for item in loose.values() {
        let copied = item
            .copied
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let pages = copied.iter().filter(|&&location| location != 0).count() as u64;
        output[0] += (pages * PAGE as u64).min(item.len);
        if crate::host::references(&item.buffer) > 1 {
            output[1] += 1;
            output[2] += item.len;
        }
        if Arc::strong_count(item) > 1 {
            output[3] += 1;
            output[4] += item.len;
        }
        if item.unsized_asks.load(Ordering::Relaxed) > 0 {
            output[5] += 1;
            output[6] += item.len;
        }
    }
    output
}

/// Lets go of the copies of windows outside buffers that nothing names any
/// more. They were never freed, and the world's streaming keeps asking for
/// new ones: 648 windows (2.8 GB) when the cutscene began, 974 (4.3 GB)
/// eight minutes later. A window goes when
/// - only the table of windows holds its copy: no list not yet reset reads
///   or writes it, no pass over the heap keeps its range, no submission is
///   comparing it;
/// - only the copy holds its host buffer: no descriptor slot views it (a
///   slot keeps the buffer it views, `HostHeap::kept`), so no draw can read
///   it through a slot made earlier;
/// - nothing asked for it for `IDLE_MS` and `IDLE_FRAMES` frames.
///
/// The next read of that memory makes a new copy and copies the window
/// again. Called before a submission starts, by the thread that submits.
pub(crate) fn let_go_idle() {
    const IDLE_FRAMES: u64 = 4;
    let missing: Vec<Arc<Shadow>> = {
        // Held from the look to the removal: `loose` hands a copy out
        // under the same lock, so none is handed out in between.
        let mut loose = LOOSE.lock().unwrap_or_else(|error| error.into_inner());
        if loose.is_empty() {
            return;
        }
        let idle_millis = crate::host::ram_idle_ms(crate::host::available_physical_ram());
        // With the card's memory at its target, a window whose copy is in
        // it goes after the shortest wait, whatever the PC's memory says.
        let vram_tight = cardmem::figures().is_some_and(|value| value.idle_trim_due());
        let vram_idle_millis = if vram_tight {
            idle_millis.min(2_000)
        } else {
            idle_millis
        };
        let idle: Vec<(u64, u64)> = loose
            .iter()
            .filter(|(_, s)| {
                // A window of memory the GPU owns holds its bytes alone:
                // kept.
                let limit_millis = if s.mapped || s.card.is_some() {
                    vram_idle_millis
                } else {
                    idle_millis
                };
                !s.owned
                    && Arc::strong_count(s) == 1
                    && crate::host::long_ago(
                        s.used.load(Ordering::Relaxed),
                        limit_millis,
                        IDLE_FRAMES,
                    )
                    && crate::host::references(&s.buffer) == 1
            })
            .map(|(lookup_key, _)| *lookup_key)
            .collect();
        idle.into_iter()
            .filter_map(|lookup_key| loose.remove(&lookup_key))
            .collect()
    };
    if !missing.is_empty() {
        let (went, raw_bytes) = (
            missing.len(),
            missing.iter().map(|this_gone| this_gone.len).sum::<u64>(),
        );
        crate::host::trail(|| {
            format!(
                "sweep: {went} host copies of windows of title memory let go ({} KiB), held by no list and no slot",
                raw_bytes >> 10
            )
        });
    }
    for shadow in missing {
        LET_GO[0].fetch_add(1, Ordering::Relaxed);
        LET_GO[1].fetch_add(shadow.len, Ordering::Relaxed);
        // Hand off release-only Shadow drop to bounded velo-reaper once
        // in-flight submissions complete (never blocks the submit thread).
        crate::host::retire_release(shadow.len as usize, shadow);
    }
    // Periodically reap dropped Weak<Shadow> entries from CARDED even when
    // card_dirty takes its lock-free O(1) fast path.
    if let Ok(mut carded) = CARDED.try_lock() {
        carded.retain(|weak| weak.strong_count() > 0);
    }
}

/// Of windows outside buffers, each given as its copy (the `Arc`'s
/// address), its bytes, the holders of the `Arc` and the references on its
/// host buffer, each copy once: how many there are and their bytes; those
/// something holds beside their table (a list not yet reset, a pass over
/// the heap, a numbering of `crate::memory`) and their bytes; those a view
/// slot shows (a slot keeps the buffer it views) and their bytes. The last
/// two are what [`let_go_idle`] leaves however long nothing asked for them.
fn windows_held(windows: impl Iterator<Item = (usize, u64, usize, u32)>) -> [u64; 6] {
    let mut visited = std::collections::HashSet::new();
    let mut output = [0u64; 6];
    for (duplicate, raw_bytes, holders, references) in windows {
        if !visited.insert(duplicate) {
            continue;
        }
        output[0] += 1;
        output[1] += raw_bytes;
        if holders > 1 {
            output[2] += 1;
            output[3] += raw_bytes;
        }
        if references > 1 {
            output[4] += 1;
            output[5] += raw_bytes;
        }
    }
    output
}

/// Every build's memory line, once a minute and at the first report: the
/// process's memory beside what of the layer's grows with the time played
/// and what keeps it (a run whose memory grows for hours says here which of
/// these grew with it).
pub(crate) fn memory_line() {
    const EVERY_MS: u64 = 60_000;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let current_time = crate::host::now_ms();
    let following = NEXT.load(Ordering::Relaxed);
    if current_time < following
        || NEXT
            .compare_exchange(
                following,
                current_time + EVERY_MS,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_err()
    {
        return;
    }
    directslab::first_fill_line(if following == 0 { "load" } else { "periodic" });
    let windows = {
        let loose = LOOSE.lock().unwrap_or_else(|error| error.into_inner());
        windows_held(loose.values().map(|item| {
            (
                Arc::as_ptr(item) as usize,
                item.len,
                Arc::strong_count(item),
                crate::host::references(&item.buffer),
            )
        }))
    };
    let kept: u64 = POOL
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .map(|pool| pool.capacity() as u64)
        .sum();
    let numbered = memory::held();
    let (started, finished) = crate::host::submissions();
    let waiting = crate::host::retired_waiting();
    tracing::info!(
        "memory: process {} MB private and resident; host copies of title memory {} alive {} MB; placed textures kept \
         {}; snapshot buffers kept {} MB; submissions started and not finished {}; objects waiting for one to finish {}",
        crate::host::private_resident() >> 20,
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed) >> 20,
        crate::resource::placed_textures(),
        kept >> 20,
        started.saturating_sub(finished),
        waiting,
    );
    tracing::info!(
        "  windows of title memory outside buffers {} alive {} MB ({} MB mapped in the card's memory), {} of them {} MB \
         held beside their table, {} of them {} MB shown by a view slot, {} let go so far {} MB",
        windows[0],
        windows[1] >> 20,
        MAPPED[0].load(Ordering::Relaxed) >> 20,
        windows[2],
        windows[3] >> 20,
        windows[4],
        windows[5] >> 20,
        LET_GO[0].load(Ordering::Relaxed),
        LET_GO[1].load(Ordering::Relaxed) >> 20,
    );
    tracing::info!(
        "  copies numbered for shaders that read title memory by address {} alive {} MB, {} of them {} MB named by \
         none lately, {} held by nothing else let go so far {} MB",
        numbered[0],
        numbered[1] >> 20,
        numbered[2],
        numbered[3] >> 20,
        numbered[4],
        numbered[5] >> 20,
    );
    if tracing::enabled!(tracing::Level::INFO) {
        let pc_heaps = heaps::pc_census()
            .map(|(category, census)| {
                format!(
                    "{category:?} live={}/{} MiB empty={}/{} MiB released={}/{} MiB",
                    census.live,
                    census.live_bytes >> 20,
                    census.empty,
                    census.empty_bytes >> 20,
                    census.released,
                    census.released_bytes >> 20,
                )
            })
            .join(", ");
        let (slab_heaps, slab_bytes, slab_bound_bytes, slab_live_or_pending, slab_released) =
            copyslab::summary();
        let (mips_idle_blocks, mips_idle_bytes, mips_trimmed_blocks) = mips::read_pool_summary();
        tracing::info!(
            pc_heaps = %pc_heaps,
            hostmem = %crate::hostmem::summary_line(),
            slab_heaps,
            slab_bytes,
            slab_bound_bytes,
            slab_live_or_pending,
            slab_released,
            mips_idle_blocks,
            mips_idle_bytes,
            mips_trimmed_blocks,
            "memory: host-device pools and CPU read pool"
        );
    }
}

/// For the memory line: host copies alive and their bytes, of them the
/// windows of memory outside buffers and their bytes, and the snapshot
/// buffers kept for reuse and the bytes they reserve.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 6] {
    let (windows, window_bytes) = {
        let loose = LOOSE.lock().unwrap_or_else(|error| error.into_inner());
        // Each copy once: a window may stand under several keys.
        let mut visited = std::collections::HashSet::new();
        let raw_bytes: u64 = loose
            .values()
            .filter(|item| visited.insert(Arc::as_ptr(item) as usize))
            .map(|item| item.len)
            .sum();
        (visited.len() as u64, raw_bytes)
    };
    let (retained, kept_bytes) = {
        let pool = POOL.lock().unwrap_or_else(|error| error.into_inner());
        (
            pool.len() as u64,
            pool.iter()
                .map(|this_pool| this_pool.capacity() as u64)
                .sum::<u64>(),
        )
    };
    [
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed),
        windows,
        window_bytes,
        retained,
        kept_bytes,
    ]
}

const NO_COVER: u64 = u64::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Covered {
    frame: u64,
    from: u64,
    to: u64,
}

type Unrefreshed = [Option<(u64, u64)>; 2];

fn unrefreshed(
    covered: Option<Covered>,
    frame: u64,
    every: u64,
    origin: u64,
    destination: u64,
) -> (Unrefreshed, Option<Covered>) {
    if frame == u64::MAX {
        return ([None, None], covered);
    }
    match covered.filter(|this_covered| frame < this_covered.frame.saturating_add(every.max(1))) {
        None => (
            [Some((origin, destination)), None],
            Some(Covered {
                frame,
                from: origin,
                to: destination,
            }),
        ),
        Some(this_covered) => (
            [
                (origin < this_covered.from).then_some((origin, this_covered.from)),
                (destination > this_covered.to).then_some((this_covered.to, destination)),
            ],
            Some(Covered {
                frame: this_covered.frame,
                from: origin.min(this_covered.from),
                to: destination.max(this_covered.to),
            }),
        ),
    }
}

fn packed_cover(base: u64, covered: Covered) -> u64 {
    let displacement = |location: u64| {
        location
            .checked_sub(base)
            .and_then(|value| u32::try_from(value).ok())
    };
    match (displacement(covered.from), displacement(covered.to)) {
        (Some(low), Some(high)) => u64::from(low) << 32 | u64::from(high),
        _ => NO_COVER,
    }
}

struct WholeGate {
    frame: AtomicU64,
    cover: AtomicU64,
    lock: Mutex<Option<Covered>>,
}

impl WholeGate {
    fn new() -> Self {
        Self {
            frame: AtomicU64::new(u64::MAX),
            cover: AtomicU64::new(NO_COVER),
            lock: Mutex::new(None),
        }
    }

    fn covers(&self, base: u64, frame: u64, every: u64, origin: u64, destination: u64) -> bool {
        let location = self.frame.load(Ordering::Acquire);
        if location == u64::MAX
            || frame == u64::MAX
            || frame >= location.saturating_add(every.max(1))
        {
            return false;
        }
        let cover = self.cover.load(Ordering::Acquire);
        cover != NO_COVER
            && self.frame.load(Ordering::Acquire) == location
            && base + (cover >> 32) <= origin
            && destination <= base + (cover & 0xFFFF_FFFF)
    }

    fn publish(&self, base: u64, covered: Covered) {
        if self.frame.load(Ordering::Relaxed) != covered.frame {
            self.cover.store(NO_COVER, Ordering::Release);
            self.frame.store(covered.frame, Ordering::Release);
        }
        self.cover
            .store(packed_cover(base, covered), Ordering::Release);
    }

    fn refresh_once(
        &self,
        base: u64,
        frame: u64,
        every: u64,
        (origin, destination): (u64, u64),
        callback: impl FnOnce(Unrefreshed),
    ) {
        if self.covers(base, frame, every, origin, destination) {
            return;
        }
        let mut covered = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        let (spans, current_time) = unrefreshed(*covered, frame, every, origin, destination);
        if spans.iter().all(Option::is_none) {
            return;
        }
        callback(spans);
        if let Some(current_time) = current_time {
            *covered = Some(current_time);
            self.publish(base, current_time);
        }
    }
}

// SAFETY: D3D12 resources are free-threaded; `data` is a persistent mapping
// written only on the submitting thread.
unsafe impl Send for Shadow {}
// SAFETY: as above.
unsafe impl Sync for Shadow {}

impl Shadow {
    /// The host GPU address of a title address inside the buffer.
    pub(crate) fn gpu(&self, address: u64) -> u64 {
        self.gpu + (address - self.start)
    }

    /// Address for a descriptor, with the exact lease captured when staging.
    pub(crate) fn descriptor_gpu(&self, address: u64) -> u64 {
        if let Some((_, lease)) = &self.direct_slab {
            directslab::note_view_lease(lease);
        }
        self.gpu(address)
    }

    /// Offset for a descriptor, with the same slice lifetime as its GPU address.
    pub(crate) fn descriptor_offset(&self, address: u64) -> u64 {
        self.descriptor_gpu(address) - self.buffer_gpu
    }

    /// The title memory the copy is of: its start and length.
    pub(crate) fn span(&self) -> (u64, u64) {
        (self.start, self.len)
    }

    /// The offset in the backing resource, if the title address lies in the copy.
    pub(crate) fn offset_in(&self, address: u64) -> Option<u64> {
        address
            .checked_sub(self.start)
            .filter(|&location| location < self.len)
            .map(|location| self.buffer_offset(self.start) + location)
    }

    /// Bytes from a title address to the buffer's end.
    pub(crate) fn left(&self, address: u64) -> u64 {
        (self.start + self.len).saturating_sub(address)
    }

    /// Bytes from a title address to the end of the host buffer: a copy in
    /// the card's memory is padded to its allocation alignment, so a view
    /// the host wants on 256 bytes can reach past the title's last byte.
    pub(crate) fn room(&self, address: u64) -> u64 {
        let width = if self.owned {
            self.copy_capacity()
        } else {
            self.len
        };
        (self.start + width).saturating_sub(address)
    }

    fn copy_capacity(&self) -> u64 {
        self.direct_slab.as_ref().map_or_else(
            || self.len.next_multiple_of(1 << 16),
            |this_direct_slab| this_direct_slab.0,
        )
    }

    /// Whether the memory behind the copy turned out not to be write-watched:
    /// every refresh then copies its whole range.
    pub(crate) fn unwatched(&self) -> bool {
        self.watched.load(Ordering::Relaxed) == NOT_WATCHED
    }

    /// Per-shadow whole-frame refresh gate (`VELO_WHOLE_ATOMIC=1`):
    /// - Fast path: single `Acquire` atomic load returns immediately once
    ///   `frame` is within `every` of the last completed refresh (zero locks).
    /// - Slow path: acquires only this shadow's `whole_refresh_lock`, runs `f`
    ///   if still due, then publishes `frame` with `Release` so any concurrent
    ///   thread on the same shadow waits until `f()` completes before submitting.
    pub(crate) fn refresh_whole_once(
        &self,
        frame: u64,
        every: u64,
        origin: u64,
        destination: u64,
        mut callback: impl FnMut(u64, u64),
    ) {
        self.whole_refresh
            .refresh_once(self.start, frame, every, (origin, destination), |spans| {
                spans
                    .into_iter()
                    .flatten()
                    .for_each(|(origin, destination)| callback(origin, destination));
            });
    }

    pub(crate) fn unrefreshed_in_frame(
        &self,
        frame: u64,
        origin: u64,
        destination: u64,
    ) -> [Option<(u64, u64)>; 2] {
        if !self.unwatched() {
            return [Some((origin, destination)), None];
        }
        let mut output = [None, None];
        self.whole_refresh
            .refresh_once(self.start, frame, 1, (origin, destination), |spans| {
                output = spans
            });
        output
    }

    /// The buffer object backing an uploaded copy, if any.
    pub(crate) fn uploaded_object(&self) -> Option<&Arc<Object>> {
        self.uploaded.as_ref()
    }

    /// Clamps `asked` bytes at `address` to the copy's bounds.
    pub(crate) fn clamp_len(&self, address: u64, requested: u64) -> u64 {
        requested.min(self.start + self.len - address)
    }

    /// Whether this copy is the fed graphics heap (`crate::heapfeed`).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn is_fed(&self) -> bool {
        self.fed
    }

    /// The copy's own number (see the field).
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// An answer of [`find`] the bind path kept (`crate::draw`) is used again: a window's use is noted
    /// as [`loose`] notes each ask, so that [`let_go_idle`] lets it go only
    /// after the idle time from its last use.
    pub(crate) fn used_again(&self) {
        if self.window || self.card.is_some() {
            crate::host::note_used(&self.used);
        }
    }

    /// A use by `list` of `len` bytes at `address` of a copy it asked for
    /// already ([`Shadow::refresh`]) with nothing emptied since
    /// (`HostList::refresh_key`): the list holds the copy and brings it up
    /// to date, so what is left of the ask is the window's use noted
    /// ([`Shadow::used_again`]) and, for a buffer object's copy, the list's
    /// use of it while a write lock on it is open (a lock may open between
    /// two uses).
    pub(crate) fn used_by(
        self: &Arc<Self>,
        host_list: &HostList,
        address: u64,
        length: u64,
        ask: Ask,
    ) {
        self.used_again();
        if let Some(object) = &self.uploaded
            && object.lock_open()
            && host_list.note_open_use(object)
        {
            #[cfg(feature = "diagnostics")]
            crate::bufobj::rings::used(
                object,
                address,
                length,
                length.min(self.start + self.len - address),
                ask.who_words(),
            );
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = (address, length, ask);
    }

    /// Whether the copy is a window of memory in no known buffer.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn window(&self) -> bool {
        self.window
    }

    /// Offset of a title address for a command that holds the copy on its list.
    pub(crate) fn offset(&self, address: u64) -> u64 {
        self.buffer_offset(address)
    }

    /// Byte offset of a title address from the start of `self.buffer`
    /// (`self.gpu(address) - self.buffer.GetGPUVirtualAddress()`), without a
    /// COM virtual call.
    #[inline]
    pub(crate) fn buffer_offset(&self, address: u64) -> u64 {
        self.gpu(address) - self.buffer_gpu
    }

    /// Brings `len` bytes at `address` up to date when `list` is submitted,
    /// and keeps the copy alive until the list is reset. `ask`: who asks,
    /// and what the title declared (diagnostics, `crate::askwhy`).
    pub(crate) fn refresh(
        self: &Arc<Self>,
        host_list: &HostList,
        address: u64,
        length: u64,
        ask: Ask,
    ) {
        let _zone = velo_tracy::zone_fine!("mirror: refresh asked");
        if self.gut.is_some() {
            gut_uma::refresh_skipped();
        }
        // The layer's card buffer: only held.
        if self.owned {
            self.owned_use(host_list, address, length, ask);
            return;
        }
        let length = length.min(self.start + self.len - address);
        host_list.defer_refresh(self, address as usize, length as usize, ask);
    }

    /// Diagnostics (the bind path's repeat check, `crate::draw`): whether
    /// [`Shadow::refresh`] of `len` bytes at `address` in `list` would push
    /// nothing now: the list asked it since its refreshes were last emptied,
    /// or holds this copy whose card buffer is the layer's.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn refresh_asked(
        self: &Arc<Self>,
        host_list: &HostList,
        address: u64,
        length: u64,
    ) -> bool {
        if self.owned {
            return host_list.holds_copy(self);
        }
        let length = length.min(self.start + self.len - address);
        host_list.refresh_asked(self, address as usize, length as usize)
    }

    /// Whether the copy's card buffer is the layer's own (memory the GPU
    /// owns, a buffer of pieces, and unlike [`Shadow::owned`] also a buffer
    /// object's copy and the fed heap): what a list needs of it is only
    /// that the list holds it ([`Shadow::owned_use`]).
    pub(crate) fn only_held(&self) -> bool {
        self.owned
    }

    /// An ask of `list` for `asked` bytes at `address` (by `ask`) of a copy
    /// whose card buffer is the layer's ([`Shadow::only_held`]): nothing to
    /// bring up to date; the copy, and with it its buffer, lives until the
    /// list is reset, and the submission's plan counts it as read by the
    /// list (`HostList::hold_copy`, once per list). Whether this was the
    /// list's first hold of it. A buffer object's copy also notes the use
    /// if a write lock on the object is open now: a list's read of it under
    /// an open lock is asked here, or follows an ask in the same list made
    /// while that lock was open (`crate::bufobj::opened`).
    pub(crate) fn owned_use(
        self: &Arc<Self>,
        host_list: &HostList,
        address: u64,
        requested: u64,
        ask: Ask,
    ) -> bool {
        let length = requested.min(self.start + self.len - address);
        let first = host_list.hold_copy(self);
        // A buffer object's copy: its truth is title memory, which is not
        // the GPU's. A list that uses it while a write lock on it is open is
        // noted (the open-lock count), and the first use of each list said
        // to the open-lock diagnostic of the two watched rings.
        if let Some(object) = &self.uploaded {
            if object.lock_open() && host_list.note_open_use(object) {
                #[cfg(feature = "diagnostics")]
                crate::bufobj::rings::used(object, address, requested, length, ask.who_words());
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = (address, length, requested, ask);
            return first;
        }
        // The fed heap: its truth is title memory, not the GPU's. With the
        // feed's check the list notes the read, for its submission.
        if self.fed {
            #[cfg(feature = "diagnostics")]
            if heapfeed::check_on() {
                host_list.fed_read(address, length, ask);
            }
            return first;
        }
        #[cfg(feature = "diagnostics")]
        regions::kept(address as usize, length as usize);
        #[cfg(not(feature = "diagnostics"))]
        let _ = (address, length);
        first
    }

    /// Brings exactly `len` bytes at `address` up to date when `list` is
    /// submitted, copied whole from title memory with nothing asked of the
    /// guards or the write watch ([`Shadow::take_exact`]): a root view read
    /// by the engine's size (`crate::rootsize`). Keeps the copy alive until
    /// the list is reset.
    pub(crate) fn refresh_exact(
        self: &Arc<Self>,
        host_list: &HostList,
        address: u64,
        length: u64,
        ask: Ask,
    ) {
        let _zone = velo_tracy::zone_fine!("mirror: exact refresh asked");
        if self.gut.is_some() {
            gut_uma::refresh_skipped();
        }
        if self.owned {
            self.owned_use(host_list, address, length, ask);
            return;
        }
        let length = length.min(self.start + self.len - address);
        host_list.defer_exact(self, address as usize, length as usize, ask);
    }

    /// The host buffer's bytes and its creation flags: what every buffer
    /// view made on it is bounded and typed by. Asked of the host once, a
    /// call into it otherwise at every view.
    pub(crate) fn host_shape(&self) -> (u64, Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS) {
        let &(width, flag_bits, _) = self.buffer_shape();
        (width, flag_bits)
    }

    /// The exact resource width, including for a copy suballocated in a slab.
    pub(crate) fn resource_width(&self) -> u64 {
        self.buffer_shape().2
    }

    fn buffer_shape(&self) -> &(u64, Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS, u64) {
        self.host_shape.get_or_init(|| {
            // SAFETY: a live buffer.
            let d = unsafe { self.buffer.GetDesc() };
            let width = if self.direct_slab.is_some() {
                self.buffer_offset(self.start) + self.copy_capacity()
            } else {
                d.Width
            };
            (width, d.Flags, d.Width)
        })
    }

    fn new(buffer: ID3D12Resource, payload: *mut u8, gpu: u64, begin: u64, length: u64) -> Shadow {
        let pages = (begin + length).div_ceil(PAGE as u64) - begin / PAGE as u64;
        // SAFETY: a live buffer.
        let buffer_gpu = unsafe { buffer.GetGPUVirtualAddress() };
        LIVE[0].fetch_add(1, Ordering::Relaxed);
        LIVE[1].fetch_add(length, Ordering::Relaxed);
        Shadow {
            buffer,
            host_shape: OnceLock::new(),
            data: payload,
            gpu,
            buffer_gpu,
            start: begin,
            len: length,
            copied: Mutex::new(vec![0; pages as usize]),
            watched: AtomicU8::new(0),
            pending: Mutex::default(),
            flights: Mutex::default(),
            before: Mutex::default(),
            used: AtomicU64::new(crate::host::moment()),
            asked: [AtomicU64::new(u64::MAX), AtomicU64::new(0)],
            unsized_asks: AtomicU64::new(0),
            id: {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                NEXT.fetch_add(1, Ordering::Relaxed)
            },
            card: None,
            seen: AtomicU64::new(u64::MAX),
            whole_refresh: WholeGate::new(),
            window: false,
            mapped: false,
            owned: false,
            taken: false,
            pieces: false,
            fed: false,
            promoted: false,
            gut: None,
            fed_mapped: 0,
            lines: None,
            uploaded: None,
            bufobj_asked: AtomicU64::new(0),
            bufobj_upload_lock: Mutex::new(()),
            readback: None,
            slab: None,
            direct_slab: None,
            held: Default::default(),
        }
    }

    fn direct_copy(begin: u64, length: u64, slice: DirectAlloc) -> Shadow {
        let mut shadow = Self::new(slice.buffer, ptr::null_mut(), slice.gpu, begin, length);
        debug_assert_eq!(shadow.buffer_offset(begin), slice.base_offset);
        shadow.direct_slab = Some((slice.alloc_len, slice.lease));
        shadow
    }

    /// The host copy object of a buffer of pieces (`crate::pieces`):
    /// `buffer` holds the pieces at addresses `[start, start + len)` (`start`
    /// on 64 KiB), and the copy is memory the GPU owns, as
    /// [`Shadow::owned_copy`]'s, with no page of it noted and not counted
    /// with the copies.
    pub(crate) fn pieces(buffer: ID3D12Resource, begin: u64, length: u64) -> Shadow {
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, ptr::null_mut(), gpu, begin, 0);
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        shadow.len = length;
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.pieces = true;
        shadow
    }

    /// Whether this is a buffer of pieces (`crate::pieces`).
    pub(crate) fn pieces_buffer(&self) -> bool {
        self.pieces
    }

    /// The host copy of `[start, start + len)`, memory the GPU owns
    /// (`crate::regions::owned`): a buffer in the card's memory of the
    /// copy's size on 64 KiB, made zeroed, that no CPU maps. Shaped as a
    /// copy so that everything that binds, views or keeps one works on it
    /// unchanged; what copies does nothing ([`Shadow::refresh`],
    /// [`Shadow::gpu_writes`], [`Shadow::update`]).
    ///
    /// A buffer of the title's alias pool is placed in the pool's heap
    /// where its host copies share memory (`crate::poolheap`): its bytes
    /// are then another resource's outside its own passes, as on the
    /// console, and it is not zeroed.
    fn owned_copy(start: u64, len: u64, window: bool) -> Option<Shadow> {
        let size = len.next_multiple_of(1 << 16);
        let pooled = if window {
            None
        } else {
            poolheap::buffer(start as usize, size)
        }
        .and_then(|(heap, displacement)| {
            let buffer = host()?
                .owned_title_buffer(size, Some((&heap, displacement)))
                .filter(|buffer| poolheap::hold(buffer, &heap));
            if buffer.is_none() {
                poolheap::refused();
            }
            buffer
        });
        let claimed = !window && regions::in_taken(start as usize, len as usize);
        let readback = claimed
            .then(|| readbacks::of(start as usize, len as usize))
            .flatten();
        // Aliased buffers retain the pool's resource and taken readback objects
        // use resource-relative readback ranges starting at zero.
        let mut shadow = if pooled.is_none()
            && claimed
            && let Some(slice) = directslab::alloc(PoolKind::Taken, len, readback.is_some())
        {
            Self::direct_copy(start, len, slice)
        } else {
            let buffer = match pooled.or_else(|| ownedslab::owned_buffer(size)) {
                Some(buffer) => buffer,
                None => host()?.owned_title_buffer(size, None)?,
            };
            crate::host::name(&buffer, || {
                format!("title memory {start:#x}+{len:#x}, the GPU's")
            });
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            Self::new(buffer, ptr::null_mut(), gpu, start, len)
        };
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.window = window;
        shadow.owned = true;
        shadow.taken = claimed;
        shadow.readback = readback;
        let capacity = shadow.copy_capacity();
        OWNED_LIVE[0].fetch_add(1, Ordering::Relaxed);
        OWNED_LIVE[1].fetch_add(capacity, Ordering::Relaxed);
        if window {
            OWNED_LIVE[2].fetch_add(1, Ordering::Relaxed);
        }
        if claimed {
            TAKEN_LIVE[0].fetch_add(1, Ordering::Relaxed);
            TAKEN_LIVE[1].fetch_add(capacity, Ordering::Relaxed);
        }
        tracing::trace!(
            start = format_args!("{start:#x}"),
            len,
            window,
            "host copy: of memory the GPU owns, made in the card's memory"
        );
        Some(shadow)
    }

    pub(crate) fn gut_copy(
        buffer: ID3D12Resource,
        location: u64,
        length: u64,
        keep: Arc<dyn std::any::Any + Send + Sync>,
    ) -> Shadow {
        let mut shadow = Shadow::new(buffer, ptr::null_mut(), location, location, length);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.gut = Some(keep);
        shadow
    }

    pub(crate) fn gut(&self) -> bool {
        self.gut.is_some()
    }

    pub(crate) fn promoted_copy(begin: u64, length: u64) -> Option<Shadow> {
        let mut shadow = mirrored(begin, length)?;
        shadow.promoted = true;
        Some(shadow)
    }

    /// Whether the memory is the GPU's (`crate::regions::owned`): the
    /// copy is the only holder of its bytes, in the card's memory. Not a
    /// buffer object's copy ([`Shadow::uploaded_copy`]) nor the fed heap
    /// ([`Shadow::fed_copy`]): they have that shape, but title memory holds
    /// their bytes too, and the layer's readers read them there.
    pub(crate) fn owned(&self) -> bool {
        self.owned && self.uploaded.is_none() && !self.fed
    }

    /// The title's graphics heap fed (`crate::heapfeed`): a buffer in the
    /// card's memory of the heap's title buffer's size on 64 KiB, made
    /// zeroed, that no CPU maps, placed over a host heap of its own
    /// ([`Shadow::on_element`] places more in it). Shaped as [`Shadow::owned_copy`]'s, so that
    /// everything that binds, views or keeps a copy works on it unchanged:
    /// nothing refreshes it, guards it, compares it or copies it back
    /// ([`Shadow::refresh`], [`Shadow::gpu_writes`], [`Shadow::update`]);
    /// its bytes go up from title memory through the feed. Not counted with
    /// the copies of memory the GPU owns.
    fn fed_copy(begin: u64, length: u64) -> Option<Shadow> {
        let size = length.next_multiple_of(1 << 16);
        let host = host()?;
        // `VELO_REBAR_FED_HEAP`: back the fed graphics heap in ReBAR
        // `D3D12_HEAP_TYPE_GPU_UPLOAD` VRAM (default ON when supported;
        // set `VELO_REBAR_FED_HEAP=0` to force `DEFAULT` + copy queue).
        let rebar = !matches!(
            std::env::var("VELO_REBAR_FED_HEAP")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        );
        let (buffer, heap, fed_mapped) = if rebar
            && let Some((b, h, pointer)) =
                host.uav_buffer_in_gpu_upload_heap(Pool::FedHeap, size, LEAD)
        {
            (b, h, pointer as usize)
        } else {
            let (b, h) = host.uav_buffer_in_heap(Pool::FedHeap, size, LEAD)?;
            (b, h, 0)
        };
        crate::host::name(&buffer, || {
            format!("the title's graphics heap {begin:#x}+{length:#x}, fed in the card's memory")
        });
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, ptr::null_mut(), gpu, begin, length);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.fed = true;
        shadow.fed_mapped = fed_mapped;
        shadow.lines = Some(Lines {
            heap,
            bytes: size,
            made: Mutex::new(Vec::new()),
        });
        Some(shadow)
    }

    /// Whether the copy's bytes can be had in a buffer on another element
    /// grid ([`Shadow::on_element`]): the fed heap.
    pub(crate) fn has_grids(&self) -> bool {
        self.lines.is_some()
    }

    /// A host buffer showing the copy's bytes in which title address
    /// `address` lies a whole number of `element`s from the buffer's first
    /// byte: the buffer, the offset of `address` in it, and its bytes.
    /// `None` if the copy has no such buffer.
    ///
    /// A host typed buffer view begins a whole number of elements into its
    /// buffer (`FirstElement`); the console's begins at any address on 4
    /// bytes. The title's views of 12-byte elements (R32G32B32: the entity
    /// boxes `CS_ShadowTileClassify` reads, which the title puts on a
    /// transient page on 16 bytes each frame) are so on an element of the
    /// copy's buffer one time in three, and the other two the view read
    /// nothing. A buffer placed in the same host heap 64 KiB further moves
    /// the grid by 65,536 mod 12 = 4 bytes, so a buffer from the heap's 0th,
    /// 1st or 2nd line has such a view on an element.
    ///
    /// The fed heap's copy is placed in a heap of the layer's for this
    /// ([`Shadow::fed_copy`]), [`LEAD`] bytes up: the buffers from its other
    /// lines take no memory and show the copy's bytes, which
    /// reach the card through the copy's own buffer alone (the feed's
    /// copies, in submissions of their own ahead of the lists'; shaders'
    /// writes). No aliasing barrier is recorded between a list's write
    /// through the copy's buffer and its read of the same bytes through
    /// one of these, which D3D12 asks for of overlapping placed resources
    /// within one submission: the host is taken to read a buffer's bytes
    /// where they lie.
    ///
    /// A view in the copy's first lines has no line above the copy's start
    /// below it: its buffer starts in the [`LEAD`] lines below the copy,
    /// whose bytes no view reads (a view begins in the copy). Every other
    /// copy is a buffer of its own with no heap to place in: its views off
    /// its elements are left null. Unordered views off an element are not
    /// made here at all (`crate::descriptor::host` `buffer_uav`).
    pub(crate) fn on_element(
        &self,
        address: u64,
        element: u64,
    ) -> Option<(ID3D12Resource, u64, u64)> {
        let lines = self.lines.as_ref()?;
        let displacement = address.checked_sub(self.start)?;
        let from = grid_start(displacement, element, LEAD)?;
        let end = LEAD + lines.bytes;
        if from >= end {
            return None;
        }
        let bytes = end - from;
        let at = LEAD + displacement - from;
        {
            let created = lines.made.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(buffer) = created.iter().find(|this_created| this_created.0 == from) {
                return Some((buffer.1.clone(), at, bytes));
            }
        }
        // Create the placed buffer without holding `lines.made` so concurrent
        // recording threads never stall behind `CreatePlacedResource` (#100).
        let option = host()?.uav_buffer_from(&lines.heap, from, bytes)?;
        let (winner, redundant) = {
            let mut created = lines.made.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(existing) = created.iter().find(|this_created| this_created.0 == from) {
                (existing.1.clone(), Some(option))
            } else {
                crate::host::name(&option, || {
                    format!(
                        "the title's graphics heap fed in the card's memory from {from:#x}, for typed views on an element"
                    )
                });
                tracing::debug!(
                    "fed graphics heap: a buffer of {} MB placed at {from:#x} of its host heap of {} MB for typed buffer views of \
                     {element}-byte elements on its element grid",
                    bytes >> 20,
                    end >> 20
                );
                created.push((from, option.clone()));
                (option, None)
            }
        };
        drop(redundant);
        Some((winner, at, bytes))
    }

    /// Whether this is the fed heap ([`Shadow::fed_copy`]).
    pub(crate) fn fed(&self) -> bool {
        self.fed
    }

    /// Whether what shaders write stays in the host buffer with nothing to
    /// declare, compare or copy back: the fed heap (its card buffer holds
    /// the card's writes alone).
    pub(crate) fn writes_stay(&self) -> bool {
        self.fed
    }

    /// The readback object this is the copy of (`crate::copyback`).
    pub(crate) fn readback(&self) -> Option<&Arc<crate::copyback::readbacks::Readback>> {
        self.readback.as_ref()
    }

    /// Whether this is the copy of a buffer object of `crate::bufobj`'s
    /// class ([`Shadow::uploaded_copy`]).
    pub(crate) fn uploaded(&self) -> bool {
        self.uploaded.is_some()
    }

    /// Diagnostics (the bind path's repeat check, `crate::draw`): the buffer
    /// object this is the copy of.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn object(&self) -> Option<&Arc<Object>> {
        self.uploaded.as_ref()
    }

    /// The copy of the buffer object `object` (`crate::bufobj`): as
    /// [`Shadow::owned_copy`]'s, a buffer in the card's memory of the
    /// object's size on 64 KiB, made zeroed, that no CPU maps; counted
    /// apart from the copies of memory the GPU owns.
    fn uploaded_copy(object: Arc<Object>, direct: bool) -> Option<(Shadow, Option<FirstFill>)> {
        let (begin, length) = (object.start as u64, object.len as u64);
        let readback =
            length <= MAX_SLICE && readbacks::of(begin as usize, length as usize).is_some();
        let mut first = None;
        let rebar = (direct && !readback)
            .then(|| directslab::alloc_rebar(length))
            .flatten();
        let mut shadow = if let Some(mut slice) =
            rebar.or_else(|| directslab::alloc(PoolKind::Uploaded, length, readback))
        {
            first = slice.first.take();
            Self::direct_copy(begin, length, slice)
        } else {
            let size = length.next_multiple_of(1 << 16);
            let buffer = match ownedslab::uploaded_buffer(size) {
                Some(buffer) => buffer,
                None => host()?.uav_buffer(Pool::Copies, size)?,
            };
            crate::host::name(&buffer, || {
                format!("buffer object {begin:#x}+{length:#x}, uploaded")
            });
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            Self::new(buffer, ptr::null_mut(), gpu, begin, length)
        };
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.uploaded = Some(object);
        #[cfg(not(feature = "diagnostics"))]
        if perf_flags::opt_bufobj_dirty_upload() {
            let initial_gen = match watch::dirty_4k_spans(begin as usize, length as usize, 0) {
                Some((current_time, _)) => current_time,
                None => u64::MAX,
            };
            *shadow.bufobj_asked.get_mut() = initial_gen;
        }
        UPLOADED_LIVE[0].fetch_add(1, Ordering::Relaxed);
        UPLOADED_LIVE[1].fetch_add(shadow.copy_capacity(), Ordering::Relaxed);
        Some((shadow, first))
    }

    /// `[address, address + len)` cut to the buffer, as offsets in the copy.
    fn inside(&self, address: usize, length: usize) -> (usize, usize) {
        let (begin, finish) = (self.start as usize, (self.start + self.len) as usize);
        let origin = address.clamp(begin, finish);
        (
            origin - begin,
            (address + length).clamp(origin, finish) - begin,
        )
    }

    /// Shaders of `list` may write `[address, address + len)` of the copy
    /// (unordered access): after the list's submission has run, the range
    /// is copied back into title memory, where the title reads it; until
    /// then no refresh copies title memory over it. Call after the
    /// [`Shadow::refresh`] that gives the shaders the title's data.
    ///
    /// shortcut: what shaders wrote is found by keeping the range's bytes
    /// before the submission (a copy per declared range and submission);
    /// a GPU-side dirty mask would save that if big ranges make it slow.
    #[track_caller]
    pub(crate) fn gpu_writes(self: &Arc<Self>, host_list: &HostList, address: u64, length: u64) {
        let _zone = velo_tracy::zone_fine!("mirror: shader writes declared");
        // The fed heap: what shaders write stays in its card buffer, and
        // nothing comes back (the title's CPU reads none of it). The list
        // holds it, as any copy it uses.
        if self.fed {
            host_list.hold_copy(self);
            return;
        }
        let length = length.min(self.left(address));
        if self.offset_in(address).is_some() {
            host_list.note_root_data_write(self.gpu(address), length);
        }
        // A buffer object's copy: shaders writing it is a fault of the
        // class's rule. The object leaves the class (mirrored from its next
        // lookup); what these shaders write stays in this copy.
        if let Some(object) = &self.uploaded {
            object.leave(Leave::ShaderWrites);
            host_list.hold_copy(self);
            return;
        }
        // Memory the GPU owns: what shaders write stays in the copy; of a
        // readback object it is copied back behind the submission.
        if self.owned {
            if self.pieces {
                pieces::gpu_written(address, length);
            }
            host_list.hold_copy(self);
            if self.readback.is_some() {
                host_list.note_readback(self, address as usize, length as usize);
            }
            #[cfg(feature = "diagnostics")]
            regions::unbacked(address as usize, length as usize);
            return;
        }
        host_list.defer_gpu_write(self, address as usize, length as usize);
    }

    /// At submission: a card copy of a flight writes `[address, address +
    /// len)` of this copy from another copy's bytes (`crate::host`'s
    /// refreshes done on the card, its `Closed` ranges). As [`Shadow::writing`]
    /// for refreshes (they leave the range alone until the flight lands)
    /// and for the flights' counts, but with no snapshot: nothing of such a
    /// range is put back into title memory, and the title's bytes are not
    /// put in beside it either ([`Shadow::merge_under_writes`]: the card
    /// copy would write over them).
    ///
    /// Five runs: these ranges were declared with `writing`, and in
    /// windows mapped in the card's memory ([`WINDOW_MAPPED_MOST`]) its
    /// snapshot read them over the bus, write-combined:
    /// under 1 MB a frame took the snapshots from 2.3 ms (a run that had no
    /// such ranges) to 26-120 ms, 62% of the submitting thread (a run's
    /// profile: `copy_jobs` in `take_snapshots`, the loads of the copy).
    pub(crate) fn closing(&self, address: usize, length: usize) {
        if self.owned {
            return;
        }
        let span = (address, address + length);
        let mut waiting = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.flights
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .declare(span, PREPARED.load(Ordering::Relaxed));
        if waiting.contains(&span) {
            return;
        }
        waiting.push(span);
        waiting.closed.insert(span);
    }

    /// At submission, after the range's refresh: a submitted list's shaders
    /// write this range. Its bytes are kept to tell later what the GPU wrote:
    /// one snapshot per copy and submission, each byte taken once, when the
    /// first range holding it is declared (the world declares overlapping
    /// views of its 174 MB heap dozens of times, from different offsets: a
    /// snapshot grown to cover each was copied whole every time), in reused
    /// memory (fresh snapshots cost ~2.3 million page faults per world
    /// frame).
    pub(crate) fn writing(&self, address: usize, length: usize) {
        if self.owned {
            return;
        }
        if self.mapped {
            MAPPED[3].fetch_add(1, Ordering::Relaxed);
        }
        let span = (address, address + length);
        let mut waiting = locked(&self.pending, 2);
        #[cfg(feature = "diagnostics")]
        {
            SNAP_STATS[0].fetch_add(1, Ordering::Relaxed);
            SNAP_STATS[1].fetch_add(waiting.len() as u64, Ordering::Relaxed);
        }
        // Counted for this submission (once), whether or not an earlier one
        // still holds the range (the copy-back runs on its own thread).
        {
            let mut flights = locked(&self.flights, 3);
            #[cfg(feature = "diagnostics")]
            SNAP_STATS[11].fetch_add(flights.0.len() as u64, Ordering::Relaxed);
            flights.declare(span, PREPARED.load(Ordering::Relaxed));
        }
        // Dispatches declare the same ranges thousands of times. A range
        // declared closed only (`closing`) has no snapshot yet: it gets one
        // now, as a range shaders write.
        if waiting.contains(&span) {
            if !waiting.closed(&span) || self.card.is_some() {
                return;
            }
            waiting.closed.remove(&span);
        }
        // In the card's memory: no snapshot. What shaders wrote is found on
        // the card (`Host::card_before` reads the declared ranges from the
        // lists).
        if self.card.is_some() {
            waiting.push(span);
            return;
        }
        // The parts no declared range holds yet: their bytes are taken now,
        // just after the range's refresh (a part declared earlier has not
        // been refreshed since, and keeps the bytes taken then).
        let mut pieces = vec![self.inside(address, length)];
        for &(item, this_item) in waiting.iter() {
            // (Most declared ranges lie elsewhere in the copy. A closed
            // range has no bytes in the snapshot.)
            if this_item <= address
                || item >= address + length
                || (item, this_item) == span
                || waiting.closed(&(item, this_item))
            {
                continue;
            }
            let (a, e) = self.inside(item, this_item - item);
            let mut remainder = Vec::with_capacity(pieces.len() + 1);
            for (origin, destination) in pieces {
                if e <= origin || a >= destination {
                    remainder.push((origin, destination));
                    continue;
                }
                if origin < a {
                    remainder.push((origin, a));
                }
                if e < destination {
                    remainder.push((e, destination));
                }
            }
            pieces = remainder;
        }
        waiting.push(span);
        let claimed: usize = pieces
            .iter()
            .map(|&(origin, destination)| destination.saturating_sub(origin))
            .sum();
        BACK_CLASS[usize::from(!self.window)].fetch_add(claimed as u64, Ordering::Relaxed);
        if self.mapped {
            mapped_read(0, claimed);
        }
        let total = self.len as usize;
        let mut earlier = locked(&self.before, 4);
        #[cfg(feature = "diagnostics")]
        let created = std::time::Instant::now();
        let snapshot = earlier.get_or_insert_with(|| {
            #[cfg(feature = "diagnostics")]
            SNAP_STATS[6].fetch_add(1, Ordering::Relaxed);
            pooled(total)
        });
        #[cfg(feature = "diagnostics")]
        SNAP_STATS[7].fetch_add(created.elapsed().as_micros() as u64, Ordering::Relaxed);
        let location = snapshot.as_mut_ptr() as usize;
        // Noted, and taken with the submission's other snapshots when its
        // refreshes are done (`take_snapshots`): the range is declared from
        // here on, so nothing changes its bytes before then. The snapshot's
        // memory stays where it is until the range is done with
        // (`copy_back_done`).
        #[cfg(feature = "diagnostics")]
        SNAP_STATS[10].fetch_add(claimed as u64, Ordering::Relaxed);
        let mut snaps = SNAPS.lock().unwrap_or_else(|error| error.into_inner());
        let payload = self.data as usize;
        snaps.extend(
            pieces
                .into_iter()
                .filter(|&(origin, destination)| origin < destination)
                .map(|(origin, destination)| {
                    (payload + origin, location + origin, destination - origin)
                }),
        );
    }

    /// After the submission ran: copies the bytes its shaders wrote back
    /// into title memory (unmapped pages left alone), and only those: the
    /// title's threads write the same buffers while the GPU runs (its
    /// command memory shares the big GPU heap with what shaders write), and
    /// putting back the copy's older bytes there broke the title's own
    /// records (a fence list read as -1, title+0x4e9b54a). So not the
    /// title's bytes either, as they were read a moment before: only the
    /// runs of bytes the GPU changed are stored ([`merge_piece`],
    /// [`store_runs`]). Returns the bytes
    /// written. The range must lie in ranges declared with
    /// [`Shadow::writing`] and not yet done: `Host::execute` passes the
    /// union of a submission's ranges, each byte once, then calls
    /// [`Shadow::copy_back_done`]. `found` is the pieces of the range that
    /// differ from the snapshot, found beforehand ([`find_all`]).
    pub(crate) fn copy_back_with(
        &self,
        address: usize,
        length: usize,
        located: Vec<(usize, usize)>,
    ) -> usize {
        let _zone = velo_tracy::zone!("what shaders wrote: copy back");
        // (Memory the GPU owns has no declared ranges to put back.)
        if self.owned {
            return 0;
        }
        let snapshot = self
            .before
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut stored = 0;
        let (origin, destination) = self.inside(address, length);
        let begin = self.start as usize;
        self.compared(origin, destination);
        if let Some(earlier) = &*snapshot
            && origin < destination
        {
            // SAFETY: `writing` set the snapshot's bytes of every declared
            // range, at the copy's offsets.
            let earlier = unsafe {
                slice::from_raw_parts(earlier.as_ptr().add(origin), destination - origin)
            };
            // By 64 KiB piece: title memory read only where the GPU wrote.
            let differing = located;
            #[cfg(feature = "diagnostics")]
            let syncing = {
                use crate::copystat::{C, add};
                add(C::BackDiffer, differing.len() as u64);
                std::time::Instant::now()
            };
            // The pieces' guards opened together.
            self.opening(differing.iter().copied());
            // Sized to each stretch read (`back_piece`): a zeroed 64 KiB per
            // range, most of whose ranges differ nowhere, was most of the
            // work for small ranges.
            let (mut title, mut runs) = (Vec::new(), Vec::new());
            for (location, n) in differing {
                // SAFETY: inside the mapping; only the submitting thread
                // writes it.
                let host = unsafe { slice::from_raw_parts_mut(self.data.add(location), n) };
                let previous = &earlier[location - origin..location - origin + n];
                let first = if perf_flags::shadow_fast_lookup() {
                    let read = |first: usize, target: &mut [MaybeUninit<u8>]| {
                        crate::host::read_into_uninit(
                            (begin + location + first) as *const u8,
                            target,
                        )
                    };
                    // SAFETY: `read_into_uninit` initializes all `dst.len()` bytes before returning `true`.
                    unsafe { back_piece_uninit(host, previous, &mut title, &mut runs, read) }
                } else {
                    let read = |first: usize, title: &mut [u8]| {
                        crate::host::read_into((begin + location + first) as *const u8, title)
                    };
                    back_piece(host, previous, &mut title, &mut runs, read)
                };
                let Some(first) = first else {
                    continue;
                };
                // Only the runs the GPU changed ([`merge_piece`]).
                stored += store_runs(begin + location + first, &title, &runs);
            }
            // Our write shows as a title write at the copy's next refresh,
            // which copies those pages once more (some dozens of MB a
            // frame). Asking about the whole range here, to note them
            // current, cost more: 19-31 askings a frame over 110-174 MB of
            // view memory, each a walk of its guards.
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(
                crate::copystat::C::BackSyncUs,
                syncing.elapsed().as_micros() as u64,
            );
        }
        stored
    }

    /// Offsets `[from, to)` of the copy are compared with the snapshot: for
    /// the frame line's counts.
    fn compared(&self, origin: usize, destination: usize) {
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(
            crate::copystat::C::BackCompared,
            (destination - origin) as u64,
        );
        let (raw_bytes, spans) = if self.window { (2, 5) } else { (3, 6) };
        BACK_CLASS[raw_bytes].fetch_add((destination - origin) as u64, Ordering::Relaxed);
        BACK_CLASS[spans].fetch_add(1, Ordering::Relaxed);
        if !self.window && self.len >= 1 << 20 {
            BACK_CLASS[4].fetch_add((destination - origin) as u64, Ordering::Relaxed);
        }
    }

    /// The relay: the declared range `[address, address + len)` of a copy
    /// in the PC's memory is about to be looked through
    /// (`crate::shadow::find_all`) by the thread that settles: counted as
    /// [`Shadow::copy_back_with`] counts it.
    pub(crate) fn relay_compared(&self, address: usize, length: usize) {
        let (origin, destination) = self.inside(address, length);
        self.compared(origin, destination);
    }

    /// The relay, for a copy in the PC's memory: offsets `[at, at + n)`
    /// are a 64 KiB piece of a declared range that differed from the
    /// snapshot when it was looked through. What the card wrote there
    /// since the snapshot was last brought up goes into title memory, those
    /// bytes only ([`merge_piece`]), and the stretch from the first to the
    /// last of them into the snapshot, so that the next flight's merge
    /// finds only what the card writes from now on.
    /// The copy is read once and never written: a later flight's shaders
    /// may be writing it at this moment. Under the snapshot's lock, which
    /// [`Shadow::merge_under_writes`] holds while it reads title memory
    /// and puts the title's bytes into the copy and the snapshot: the two
    /// never see each other half done. `now` and `title` are scratch
    /// memory. Returns the bytes written to title memory.
    pub(crate) fn relay_merge(
        &self,
        location: usize,
        number: usize,
        current_time: &mut Vec<u8>,
        title: &mut Vec<u8>,
        runs: &mut Vec<(usize, usize)>,
        difference_runs: &mut Vec<(usize, usize)>,
    ) -> usize {
        let begin = self.start as usize;
        if self.card.is_some() || self.owned || number == 0 || location + number > self.len as usize
        {
            return 0;
        }
        let mut snapshot = self
            .before
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(earlier) = snapshot.as_mut() else {
            let (identifier, begin) = (self.id, self.start as usize);
            race(4, || {
                format!(
                    "copy {identifier}: merge of {:#x}+{number:#x} found no snapshot",
                    begin + location
                )
            });
            return 0;
        };
        if self.mapped {
            mapped_read(3, number);
        }
        current_time.clear();
        current_time.reserve(number);
        // SAFETY: inside the copy's mapping (checked above), read into
        // room just reserved; the card may write the mapping meanwhile, and
        // each byte read is one it held at some moment.
        unsafe {
            ptr::copy_nonoverlapping(self.data.add(location), current_time.as_mut_ptr(), number);
            current_time.set_len(number);
        }
        // SAFETY: the snapshot's allocation holds the copy's length
        // (`writing`), and these offsets are in a range declared and not
        // done with, whose bytes it holds; nothing else touches them
        // without the lock held here.
        let retained =
            unsafe { slice::from_raw_parts_mut(earlier.as_mut_ptr().add(location), number) };
        let Some(first) = first_difference(current_time, retained) else {
            return 0;
        };
        let latest = last_difference(current_time, retained).unwrap_or(first);
        let (location, n) = (location + first, latest + 1 - first);
        let (current_time, retained) =
            (&current_time[first..=latest], &mut retained[first..=latest]);
        let succeeded = if perf_flags::shadow_fast_lookup() {
            crate::host::read_into_vec_fast((begin + location) as *const u8, title, n)
        } else {
            title.clear();
            title.resize(n, 0);
            crate::host::read_into((begin + location) as *const u8, title)
        };
        // Title memory not there: looked at again when the next flight
        // that declared the range lands (the snapshot stays as it is).
        if !succeeded {
            let identifier = self.id;
            race(5, || {
                format!(
                    "copy {identifier}: merge of {:#x}+{n:#x} left, title memory not there",
                    begin + location
                )
            });
            return 0;
        }
        runs.clear();
        merge_piece_with(current_time, retained, title, 0, runs, difference_runs);
        retained.copy_from_slice(current_time);
        store_runs(begin + location, title, runs)
    }

    /// After [`Shadow::copy_back_with`] of a submission's ranges: every submitted
    /// step that declared one of `ranges` (`(address, end)`, as declared) is
    /// done with it (one submission runs at a time), and the snapshot with
    /// the last range.
    ///
    /// Several submissions may hold a range: `ranges` are
    /// those of one of them (each once), and a range is done with when the
    /// last submission that declared it is ([`Flights`]).
    pub(crate) fn copy_back_done(&self, spans: &[(usize, usize)]) {
        let mut waiting = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut free_inline = [(0usize, 0usize); 8];
        let mut free_spilled = Vec::new();
        let free_inline_length = self
            .flights
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .done_into(spans, &mut free_inline, &mut free_spilled);
        if !free_spilled.is_empty() {
            let free: FastSet<(usize, usize)> = free_spilled.into_iter().collect();
            waiting.retain(|this_pending| !free.contains(this_pending));
        } else if free_inline_length > 0 {
            let free = &free_inline[..free_inline_length];
            waiting.retain(|this_pending| !free.contains(this_pending));
        }
        if !waiting.is_empty() || self.card.is_some() {
            return;
        }
        let mut earlier = self
            .before
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(raw_bytes) = earlier.take() {
            drop(earlier);
            // Parts noted for the snapshot and not yet taken: none, if
            // nothing declared is released early (the lock order is
            // `pending`, `before`, `SNAPS`, as in `writing`).
            {
                let (low, high) = (
                    raw_bytes.as_ptr() as usize,
                    raw_bytes.as_ptr() as usize + raw_bytes.capacity(),
                );
                let snaps = SNAPS.lock().unwrap_or_else(|error| error.into_inner());
                let noted = snaps
                    .iter()
                    .filter(|&&(_, destination, _)| destination >= low && destination < high)
                    .count();
                if noted > 0 {
                    let (identifier, begin) = (self.id, self.start);
                    race(2, || {
                        format!(
                            "copy {identifier} at {begin:#x}: snapshot given back with {noted} parts noted, {} ranges released now",
                            spans.len()
                        )
                    });
                }
            }
            give_back(raw_bytes);
        }
    }

    /// Whether `range` (address, end) is among the ranges shaders may be
    /// writing ([`Shadow::writing`], [`Shadow::closing`]) not yet done.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn holds(&self, span: (usize, usize)) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(&span)
    }

    /// Whether shaders of a submission not yet copied back may be writing
    /// the copy.
    pub(crate) fn writes_pending(&self) -> bool {
        !self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
    }

    /// Whether [`Shadow::update`] of `[address, address + len)` would leave
    /// title bytes behind, and why: a range shaders may be writing holds a
    /// page the title wrote since the copy last took it. The answer comes
    /// from the write-watch journal alone, as the submission's one asking
    /// left it (`crate::watch::asked_any`); where the journal cannot say it is
    /// yes. A page the copy never took whole counts as written if the title
    /// ever wrote it. Why: 0 the memory
    /// is not write-watched, 1 the submission's asking did not cover the
    /// range (view memory that is guarded and not write-watched), 2 the
    /// journal has a page there that the title wrote since the copy took
    /// it (whole 64 KiB pages: the title may have written other bytes of
    /// the page than the declared ones).
    pub(crate) fn stale_why(&self, address: usize, length: usize) -> Option<usize> {
        let (begin, finish) = (self.start as usize, (self.start + self.len) as usize);
        let (origin, destination) = (address.max(begin), (address + length).min(finish));
        if origin >= destination {
            return None;
        }
        let busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter(|&&(item, this_item)| item < destination && this_item > origin)
            .map(|&(item, this_item)| (item.max(origin), this_item.min(destination)))
            .collect();
        if busy.is_empty() {
            return None;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            return Some(0);
        }
        let base = begin / PAGE;
        let copied = self
            .copied
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        busy.into_iter().find_map(|(a, e)| {
            match watch::asked_any(a, e, |page, write| {
                page >= base
                    && copied
                        .get(page - base)
                        .is_none_or(|&location| location == 0 || write > location)
            }) {
                Some(true) => Some(2),
                Some(false) => None,
                None => Some(1),
            }
        })
    }

    /// Where [`Shadow::stale_why`] says yes: puts the bytes the
    /// title changed into the copy, in the ranges shaders may be writing,
    /// and only those bytes, so that what the shaders write beside them
    /// stays (`crate::host::late`). For each page of such a range
    /// that the title wrote since the copy last took it, title memory as
    /// it is now is compared with what the copy held when the range was
    /// given to the shaders: the copy's CPU side for a copy in the card's
    /// memory (the changed runs go up before the next submission, each a
    /// copy of its own bytes, `runs_left` of them at most), the snapshot
    /// for the others (the changed bytes go into the copy and into the
    /// snapshot, so the compare after the card ran takes them for the
    /// title's and not the shaders').
    ///
    /// Whether the caller must still settle the flights: the journal
    /// cannot say what was written, a snapshot is missing, or `runs_left`
    /// ran out. Pages done before that stay done.
    pub(crate) fn merge_under_writes(
        &self,
        address: usize,
        length: usize,
        runs_left: &mut usize,
    ) -> bool {
        let (begin, finish) = (self.start as usize, (self.start + self.len) as usize);
        let (origin, destination) = (address.max(begin), (address + length).min(finish));
        // Memory the GPU owns: the title's bytes are never put in.
        if origin >= destination || self.owned {
            return false;
        }
        // Not the closed ranges ([`Shadow::closing`]): a card copy of a
        // flight writes them over whatever is put in now, and the step
        // that reads them is itself done on the card behind it.
        let busy: Vec<(usize, usize)> = {
            let waiting = self
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            waiting
                .iter()
                .filter(|&&(item, this_item)| {
                    item < destination && this_item > origin && !waiting.closed(&(item, this_item))
                })
                .map(|&(item, this_item)| (item.max(origin), this_item.min(destination)))
                .collect()
        };
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            MERGE_SETTLES[0].fetch_add(1, Ordering::Relaxed);
            return true;
        }
        let base = begin / PAGE;
        let mut title = vec![0u8; PAGE];
        for (a, e) in busy {
            // As the refresh itself asks (`update_free`): the journal if
            // the submission's asking covered the range, else the kernel,
            // else the guards. The journal alone said nothing for copies
            // of view memory, which is guarded and not write-watched, and
            // those were all of one run's cases: the flights were settled
            // 4-5 times a frame for "0 pages looked at".
            let Some((current_time, stale)) = WATCH_SCRATCH.with(|cell| {
                let mut stored = cell.borrow_mut();
                let current_time = watch::writes_into(a, e, &mut stored)?;
                let copied = self
                    .copied
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let stale: Vec<usize> = stored
                    .iter()
                    .filter(|&&(page, write)| {
                        page >= base
                            && copied
                                .get(page - base)
                                .is_none_or(|&location| location == 0 || write > location)
                    })
                    .map(|&(page, _)| page)
                    .collect();
                Some((current_time, stale))
            }) else {
                MERGE_SETTLES[1].fetch_add(1, Ordering::Relaxed);
                return true;
            };
            for page in stale {
                let (low, high) = ((page * PAGE).max(a), ((page + 1) * PAGE).min(e));
                if low >= high {
                    continue;
                }
                let n = high - low;
                let title = &mut title[..n];
                // The lock of the copy's reference (the snapshot, or the
                // CPU's side of a copy in the card's memory), from before
                // title memory is read until the title's bytes are in: with
                // the copy-back on its own thread (the module's notes) that thread
                // puts what the card wrote into title memory and into the
                // reference under the same lock, and a page read before
                // such a merge and compared after it would take the card's
                // bytes for the title's.
                let mut earlier = self
                    .before
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                // A page that is not there is left as it is, and looked at
                // again next time.
                if !crate::host::read_into(low as *const u8, title) {
                    continue;
                }
                MERGED[0].fetch_add(1, Ordering::Relaxed);
                let location = low - begin;
                if self.card.is_some() {
                    // SAFETY: inside the mapping of the copy's CPU side,
                    // which only the submitting thread writes.
                    let retained = unsafe { slice::from_raw_parts_mut(self.data.add(location), n) };
                    let runs = changed_runs(title, retained);
                    if runs.len() > *runs_left {
                        MERGE_SETTLES[3].fetch_add(1, Ordering::Relaxed);
                        return true;
                    }
                    *runs_left -= runs.len();
                    for (r, m) in runs {
                        retained[r..r + m].copy_from_slice(&title[r..r + m]);
                        self.card_changed(location + r, location + r + m);
                        MERGED[1].fetch_add(1, Ordering::Relaxed);
                        MERGED[2].fetch_add(m as u64, Ordering::Relaxed);
                    }
                } else {
                    let Some(snapshot) = earlier.as_mut() else {
                        MERGE_SETTLES[2].fetch_add(1, Ordering::Relaxed);
                        return true;
                    };
                    // SAFETY: the snapshot's allocation holds the copy's
                    // bytes at the copy's offsets (`writing`), and these
                    // are in a declared range.
                    let retained = unsafe {
                        slice::from_raw_parts_mut(snapshot.as_mut_ptr().add(location), n)
                    };
                    for (r, m) in changed_runs(title, retained) {
                        // SAFETY: inside the copy's mapping. The card may be
                        // writing the copy beside these bytes; they are
                        // written here and nothing around them.
                        unsafe {
                            ptr::copy_nonoverlapping(
                                title.as_ptr().add(r),
                                self.data.add(location + r),
                                m,
                            )
                        };
                        retained[r..r + m].copy_from_slice(&title[r..r + m]);
                        MERGED[1].fetch_add(1, Ordering::Relaxed);
                        MERGED[2].fetch_add(m as u64, Ordering::Relaxed);
                    }
                }
                drop(earlier);
                // Taken, if the range holds all of the page that is in the
                // copy; else the rest of it is the refresh's, which notes
                // only whole pages, and the page is looked at again.
                if (page * PAGE).max(begin) >= a && ((page + 1) * PAGE).min(finish) <= e {
                    let mut copied = self
                        .copied
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    if let Some(location) = copied.get_mut(page - base) {
                        *location = current_time;
                    }
                }
            }
        }
        false
    }

    /// At submission: copies what changed of `[address, address + len)`
    /// since it was last copied (all of it if the memory is not
    /// write-watched). Returns the bytes copied.
    pub(crate) fn update(&self, address: usize, length: usize) -> usize {
        let _zone = velo_tracy::zone_fine!("mirror: bring a range up to date");
        // Memory the GPU owns: the copy holds its bytes.
        if self.owned {
            return 0;
        }
        let (begin, finish) = (self.start as usize, (self.start + self.len) as usize);
        let (origin, destination) = (address.max(begin), (address + length).min(finish));
        if origin >= destination {
            return 0;
        }
        let mut busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .copied()
            .filter(|&(item, this_item)| item < destination && this_item > origin)
            .collect();
        // Diagnostics: the bytes left alone under shader writes
        // (`crate::askwhy`).
        #[cfg(feature = "diagnostics")]
        if !busy.is_empty() && crate::askwhy::on() {
            let left: usize = outside(origin, destination, busy.clone())
                .iter()
                .map(|item| item.1 - item.0)
                .sum();
            crate::askwhy::busy(destination - origin - left);
        }
        if self.window && regions::any_taken() {
            busy.extend(regions::taken_parts(origin, destination));
        }
        // Diagnostics: the write-combined heap's bytes asked about, by
        // class (`crate::wcheap`).
        #[cfg(feature = "diagnostics")]
        if regions::meets_wc_heap(origin, destination - origin) {
            wcheap::refresh(&self.held, &outside(origin, destination, busy.clone()));
        }
        // Final ranges there (`crate::finals`): taken once per generation,
        // never asked about; the rest as below.
        if finals::touches(origin, destination) {
            if let Some(raw_bytes) = self.update_final(&outside(origin, destination, busy.clone()))
            {
                return raw_bytes;
            }
        }
        if !busy.is_empty() {
            // Around ranges shaders are writing: the gaps, each as below
            // (in the world most submissions have such ranges; copying the
            // gaps whole cost ~1 s per frame).
            busy.sort_unstable();
            let mut gaps = Vec::new();
            let mut location = origin;
            for (a, e) in busy {
                if a > location {
                    gaps.push((location, a));
                }
                location = location.max(e);
            }
            if location < destination {
                gaps.push((location, destination));
            }
            #[cfg(feature = "diagnostics")]
            {
                GAPS[0].fetch_add(1, Ordering::Relaxed);
                GAPS[1].fetch_add(gaps.len() as u64, Ordering::Relaxed);
            }
            return gaps.into_iter().map(|(a, e)| self.update_free(a, e)).sum();
        }
        self.update_free(origin, destination)
    }

    /// [`Shadow::update`] of `gaps` (in order, apart; where no shader
    /// writes) when final ranges lie there (`crate::finals::refresh`):
    /// their parts the copy does not hold at their generation are copied,
    /// the others left alone with nothing asked, and the rest of each gap
    /// is brought up to date as
    /// [`Shadow::update_free`] does ([`Shadow::update_pieces`]). `None`
    /// (nothing done) if no final range meets a gap.
    fn update_final(&self, gaps: &[(usize, usize)]) -> Option<usize> {
        let mut any = false;
        let mut raw_bytes = 0;
        // The parts outside final ranges, each with its gap.
        let mut pieces: Vec<(usize, usize, (usize, usize))> = Vec::new();
        for &(origin, destination) in gaps {
            let once = |number: usize, this_number: usize| {
                #[cfg(feature = "diagnostics")]
                regions::why(number, this_number, Why::Final);
                self.copy(number, this_number)
            };
            match finals::refresh(&self.held, origin, destination, Path::Refresh, once) {
                Some((plain, copied)) => {
                    any = true;
                    raw_bytes += copied;
                    pieces.extend(
                        plain
                            .into_iter()
                            .map(|(left, right)| (left, right, (origin, destination))),
                    );
                }
                None => pieces.push((origin, destination, (origin, destination))),
            }
        }
        if !any {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            let everything: usize = gaps.iter().map(|gap| gap.1 - gap.0).sum();
            let plain: usize = pieces.iter().map(|piece| piece.1 - piece.0).sum();
            crate::askwhy::finals(everything - plain);
        }
        Some(raw_bytes + self.update_pieces(&pieces))
    }

    /// Brings `pieces` (in order, apart; each with the gap of
    /// [`Shadow::update`] it lies in) up to date as [`Shadow::update_free`]
    /// does, where the rest of their gaps is final ranges just brought up
    /// to date. The pieces of a gap whose pages meet are one asking of the
    /// write watch or the guards; a final range that covers a whole page
    /// between two pieces splits them, and its pages are not asked about. A
    /// page is noted copied if its gap holds all of it that is in the copy:
    /// the bytes of it outside the pieces are final and in the copy.
    fn update_pieces(&self, pieces: &[(usize, usize, (usize, usize))]) -> usize {
        let mut raw_bytes = 0;
        let mut i = 0;
        while i < pieces.len() {
            let span = pieces[i].2;
            let mut k = i + 1;
            while k < pieces.len()
                && pieces[k].2 == span
                && pieces[k].0 / PAGE <= (pieces[k - 1].1 - 1) / PAGE + 1
            {
                k += 1;
            }
            let group: Vec<(usize, usize)> = pieces[i..k]
                .iter()
                .map(|&(left, right, _)| (left, right))
                .collect();
            i = k;
            let (first, latest) = (group[0].0, group[group.len() - 1].1);
            if self.watched.load(Ordering::Relaxed) != NOT_WATCHED {
                #[cfg(feature = "diagnostics")]
                let asking = std::time::Instant::now();
                let copied_opt = WATCH_SCRATCH.with(|cell| {
                    let mut stored = cell.borrow_mut();
                    let current_time = watch::writes_into(first, latest, &mut stored)?;
                    self.watched.store(1, Ordering::Relaxed);
                    #[cfg(feature = "diagnostics")]
                    {
                        watch::observe(first, latest);
                        let micros = asking.elapsed().as_micros() as u64;
                        regions::asked(first, micros);
                        crate::askwhy::asked(first, latest, micros);
                    }
                    let copied = self.copy_stale_pieces(&group, span, current_time, &stored);
                    Some(copied)
                });
                if let Some(copied) = copied_opt {
                    #[cfg(feature = "diagnostics")]
                    {
                        use crate::copystat::{C, add};
                        let requested: usize = group
                            .iter()
                            .map(|this_group| this_group.1 - this_group.0)
                            .sum();
                        add(C::Checked, requested as u64);
                        add(C::Unchanged, requested.saturating_sub(copied) as u64);
                    }
                    raw_bytes += copied;
                    continue;
                }
                self.watched.store(NOT_WATCHED, Ordering::Relaxed);
            }
            // Not watched (or nothing asked): copied whole.
            raw_bytes += group
                .iter()
                .map(|&(left, right)| self.update_free(left, right))
                .sum::<usize>();
        }
        raw_bytes
    }

    /// [`Shadow::copy_stale`] of the pieces of one asking (in order, apart,
    /// in the gap `span`): which pages are stale is decided for all of
    /// them before any page is noted, so a page two pieces share is copied
    /// in both; a page is noted copied at `now` if `span` holds all of it
    /// that is in the copy.
    fn copy_stale_pieces(
        &self,
        pieces: &[(usize, usize)],
        span: (usize, usize),
        current_time: u64,
        stored: &[(usize, u64)],
    ) -> usize {
        let base = self.start as usize / PAGE;
        let (begin, finish) = (self.start as usize, (self.start + self.len) as usize);
        let first = pieces[0].0 / PAGE;
        let latest = (pieces[pieces.len() - 1].1 - 1) / PAGE;
        let mut copied = self
            .copied
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut writes = stored
            .iter()
            .skip_while(|&&(item, _)| item < first)
            .peekable();
        // Per page of the pieces: stale, and why.
        let mut stale: Vec<Option<bool>> = Vec::with_capacity(latest + 1 - first);
        for page in first..=latest {
            let write = match writes.peek() {
                Some(&&(p, w)) if p == page => {
                    writes.next();
                    w
                }
                _ => 0,
            };
            let location = &mut copied[page - base];
            if *location == 0 || write > *location {
                stale.push(Some(*location == 0));
                if (page * PAGE).max(begin) >= span.0 && ((page + 1) * PAGE).min(finish) <= span.1 {
                    *location = current_time;
                }
            } else {
                stale.push(None);
            }
        }
        let mut raw_bytes = 0;
        for &(left, right) in pieces {
            let mut run: Option<usize> = None;
            let (low, high) = (left / PAGE, (right - 1) / PAGE);
            for page in low..=high + 1 {
                let is_stale = page <= high && stale[page - first].is_some();
                #[cfg(feature = "diagnostics")]
                if let Some(Some(never)) = (page <= high).then(|| stale[page - first]) {
                    let (x, y) = ((page * PAGE).max(left), ((page + 1) * PAGE).min(right));
                    regions::why(x, y, if never { Why::First } else { Why::Written });
                    crate::askwhy::said(y - x);
                }
                if is_stale {
                    run.get_or_insert(page);
                } else if let Some(this_run) = run.take() {
                    raw_bytes += self.copy((this_run * PAGE).max(left), (page * PAGE).min(right));
                }
            }
        }
        raw_bytes
    }

    /// [`Shadow::update`] of `[from, to)` (inside the buffer) where no
    /// shader writes.
    fn update_free(&self, origin: usize, destination: usize) -> usize {
        if self.watched.load(Ordering::Relaxed) != NOT_WATCHED {
            #[cfg(feature = "diagnostics")]
            let asking = std::time::Instant::now();
            let copied_opt = WATCH_SCRATCH.with(|cell| {
                let mut stored = cell.borrow_mut();
                let current_time = watch::writes_into(origin, destination, &mut stored)?;
                self.watched.store(1, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                {
                    watch::observe(origin, destination);
                    let micros = asking.elapsed().as_micros() as u64;
                    regions::asked(origin, micros);
                    crate::askwhy::asked(origin, destination, micros);
                }
                Some(self.copy_stale(origin, destination, current_time, &stored))
            });
            if let Some(copied) = copied_opt {
                #[cfg(feature = "diagnostics")]
                {
                    use crate::copystat::{C, add};
                    add(C::Checked, (destination - origin) as u64);
                    add(
                        C::Unchanged,
                        (destination - origin).saturating_sub(copied) as u64,
                    );
                }
                return copied;
            }
            self.watched.store(NOT_WATCHED, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(
            crate::copystat::C::WholeBytes,
            (destination - origin) as u64,
        );
        #[cfg(feature = "diagnostics")]
        crate::askwhy::whole(destination - origin);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        regions::why(origin, destination, Why::Unwatched);
        self.copy(origin, destination);
        #[cfg(feature = "diagnostics")]
        crate::copystat::whole(
            origin,
            destination - origin,
            started.elapsed().as_micros() as u64,
        );
        destination - origin
    }

    /// Copies the pages of `[from, to)` written after their last copy
    /// (`written`: last writes by page, in page order; `now`: this
    /// asking), whole pages within the buffer.
    fn copy_stale(
        &self,
        origin: usize,
        destination: usize,
        current_time: u64,
        stored: &[(usize, u64)],
    ) -> usize {
        let base = self.start as usize / PAGE;
        let mut copied = self
            .copied
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut writes = stored.iter().peekable();
        let (mut raw_bytes, mut run) = (0, None);
        let latest = (destination - 1) / PAGE;
        for page in origin / PAGE..=latest {
            let write = match writes.peek() {
                Some(&&(p, w)) if p == page => {
                    writes.next();
                    w
                }
                _ => 0,
            };
            let location = &mut copied[page - base];
            if *location == 0 || write > *location {
                #[cfg(feature = "diagnostics")]
                {
                    let (x, y) = (
                        (page * PAGE).max(origin),
                        ((page + 1) * PAGE).min(destination),
                    );
                    regions::why(
                        x,
                        y,
                        if *location == 0 {
                            Why::First
                        } else {
                            Why::Written
                        },
                    );
                    crate::askwhy::said(y - x);
                }
                // A page only partly in the range is copied in part: it
                // stays stale for the rest.
                let (begin, finish) = (self.start as usize, (self.start + self.len) as usize);
                if (page * PAGE).max(begin) >= origin
                    && ((page + 1) * PAGE).min(finish) <= destination
                {
                    *location = current_time;
                }
                run.get_or_insert(page);
            } else if let Some(first) = run.take() {
                raw_bytes += self.copy((first * PAGE).max(origin), (page * PAGE).min(destination));
            }
        }
        // Cut to the range: next to it shaders may be writing the copy.
        if let Some(first) = run {
            raw_bytes += self.copy(
                (first * PAGE).max(origin),
                ((latest + 1) * PAGE).min(destination),
            );
        }
        raw_bytes
    }

    /// Copies title memory `[from, to)`, cut to the buffer, into the copy.
    fn copy(&self, origin: usize, destination: usize) -> usize {
        let (begin, finish) = (self.start as usize, (self.start + self.len) as usize);
        let (origin, destination) = (origin.max(begin), destination.min(finish));
        #[cfg(feature = "diagnostics")]
        if origin < destination {
            regions::read(origin, destination);
        }
        // SAFETY: inside the mapping (`from` and `to` are within the buffer).
        let location = unsafe { self.data.add(origin - begin) };
        crate::host::copy_mapped(location, origin as *const u8, destination - origin, false);
        self.card_changed(origin - begin, destination - begin);
        destination - origin
    }

    /// At submission, the ranges of title memory a submission's lists read
    /// through views of the engine's size (`crate::rootsize`), in any
    /// order: each is copied whole ([`Shadow::take_exact`]) but where
    /// shaders of a submission not yet copied back may be writing (those
    /// parts are left as [`Shadow::update`] leaves them), and where final
    /// ranges the copy holds lie (`crate::finals`).
    /// Returns the ranges after joining, the bytes copied and the bytes
    /// left alone under shader writes.
    pub(crate) fn take_exact(&self, spans: &[(usize, usize)]) -> (usize, usize, usize) {
        if self.owned {
            return (0, 0, 0);
        }
        let spans = self.cut(spans);
        let (Some(&(origin, _)), Some(&(_, destination))) = (spans.first(), spans.last()) else {
            return (0, 0, 0);
        };
        let mut busy = self.busy(origin, destination);
        if self.window && regions::any_taken() {
            busy.extend(regions::taken_parts(origin, destination));
        }
        let free: Vec<(usize, usize)> = spans
            .iter()
            .flat_map(|&(low, high)| outside(low, high, busy.clone()))
            .collect();
        let mut copied = 0;
        for &(low, high) in &free {
            if self.promoted {
                copied += self.update_free(low, high);
                continue;
            }
            // Final ranges there (`crate::finals`): taken once per
            // generation, then left alone.
            let once = |number: usize, this_number: usize| {
                regions::why(number, this_number, Why::Final);
                self.copy(number, this_number)
            };
            let plain = match finals::refresh(&self.held, low, high, Path::BySize, once) {
                Some((plain, raw_bytes)) => {
                    copied += raw_bytes;
                    plain
                }
                None => vec![(low, high)],
            };
            for (left, right) in plain {
                regions::why(left, right, Why::BySize);
                copied += self.copy(left, right);
            }
        }
        let requested: usize = spans.iter().map(|span| span.1 - span.0).sum();
        let free_bytes: usize = free.iter().map(|this_free| this_free.1 - this_free.0).sum();
        (spans.len(), copied, requested - free_bytes)
    }

    /// `ranges` of title memory cut to the buffer, in order, those that
    /// overlap or touch as one.
    fn cut(&self, spans: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let (begin, finish) = (self.start as usize, (self.start + self.len) as usize);
        joined(
            spans
                .iter()
                .map(|&(left, right)| (left.max(begin), right.min(finish)))
                .filter(|item| item.0 < item.1)
                .collect(),
        )
    }

    /// The ranges shaders of a submission not yet copied back may be
    /// writing, cut to title memory `[from, to)`: what a refresh leaves
    /// alone, as [`Shadow::update`] does.
    fn busy(&self, origin: usize, destination: usize) -> Vec<(usize, usize)> {
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter(|&&(item, this_item)| item < destination && this_item > origin)
            .map(|&(item, this_item)| (item.max(origin), this_item.min(destination)))
            .collect()
    }

    /// Whether shaders read and write this copy in the card's own memory
    /// ([`cards`]).
    pub(crate) fn carded(&self) -> bool {
        self.card.is_some()
    }

    /// The CPU side's bytes at offsets `[from, to)` changed: they go to the
    /// card's side before the next submission.
    fn card_changed(&self, origin: usize, destination: usize) {
        let Some(card) = &self.card else {
            return;
        };
        if origin >= destination {
            return;
        }
        mark_card_dirty(
            &card.dirty,
            &card.has_dirty,
            &CARD_ANY_DIRTY,
            origin,
            destination,
        );
    }

    /// Of a copy in the card's memory: the CPU's side (PC memory), the
    /// card side's bytes from before if made yet, and their size.
    pub(crate) fn card_sides(&self) -> Option<(&ID3D12Resource, Option<ID3D12Resource>, u64)> {
        let card = self.card.as_ref()?;
        let earlier = card
            .before
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        Some((&card.staging, earlier, card.size))
    }

    /// Shader writes are declared for a copy in the card's memory: makes
    /// its "before" twin with `make` (bytes to buffer) if it has none.
    /// Whether one was made now: the caller fills it, whole, from the
    /// card's side before the submission's lists run. Without one (no
    /// memory) every piece of a declared range is fetched.
    pub(crate) fn card_make_before(
        &self,
        make: impl FnOnce(u64) -> Option<ID3D12Resource>,
    ) -> bool {
        let Some(card) = &self.card else {
            return false;
        };
        let mut earlier = card
            .before
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if earlier.is_some() {
            return false;
        }
        *earlier = make(card.size);
        if earlier.is_some() {
            CARD_BYTES[1].fetch_add(card_hash_bytes(card.size), Ordering::Relaxed);
        }
        earlier.is_some()
    }

    /// The declared range `[address, end)` as the compare on the card
    /// takes it; `None` if none of it lies in the copy.
    pub(crate) fn card_span(&self, address: usize, finish: usize) -> Option<CardSpan> {
        let (origin, destination) = self.inside(address, finish.saturating_sub(address));
        (origin < destination).then(|| card_span_of(self.start as usize, origin, destination))
    }

    /// The pieces that hold offsets `[from, to)` of the copy (cut to it),
    /// as the card's hashing takes them.
    pub(crate) fn card_run(&self, origin: usize, destination: usize) -> CardSpan {
        let destination = destination.min(self.len as usize);
        card_span_of(
            self.start as usize,
            origin.min(destination.saturating_sub(1)),
            destination,
        )
    }

    /// The offsets of piece `i` of `span` that lie in the span.
    pub(crate) fn card_piece(&self, span: &CardSpan, number: u32) -> (usize, usize) {
        card_piece_of(self.start as usize, self.len as usize, span, number)
    }

    /// Before a copy-back puts `pieces` (offset in the copy, bytes) into
    /// title memory: their guards opened together
    /// (`crate::watch::opening`).
    pub(crate) fn opening(&self, pieces: impl Iterator<Item = (usize, usize)>) {
        let begin = self.start as usize;
        watch::opening(pieces.map(|(location, n)| (begin + location, n)));
    }

    /// After a submission, for a copy in the card's memory: `gpu` is what
    /// the card's side holds at offset `at` on, in a piece the compare
    /// found differing. The bytes shaders wrote (those that differ from the
    /// CPU's side, which is what the card's side held when they started)
    /// go into title memory, those bytes only, as
    /// [`Shadow::copy_back_with`] puts them; the CPU's side takes the
    /// stretch from the first to the last of them merged (the title's
    /// bytes as read between them) and sends it up before the next
    /// submission. `title` is scratch memory.
    /// Returns the bytes written to title memory.
    pub(crate) fn card_merge(&self, location: usize, gpu: &[u8], title: &mut Vec<u8>) -> usize {
        let begin = self.start as usize;
        if self.card.is_none() || location + gpu.len() > self.len as usize {
            return 0;
        }
        // SAFETY: inside the mapping (checked above); only the submitting
        // thread writes it.
        let previous = unsafe { slice::from_raw_parts_mut(self.data.add(location), gpu.len()) };
        let Some(first) = first_difference(gpu, previous) else {
            return 0;
        };
        let latest = last_difference(gpu, previous).unwrap_or(first);
        let (location, n) = (location + first, latest + 1 - first);
        let (gpu, previous) = (&gpu[first..=latest], &mut previous[first..=latest]);
        let succeeded = if perf_flags::shadow_fast_lookup() {
            crate::host::read_into_vec_fast((begin + location) as *const u8, title, n)
        } else {
            title.clear();
            title.resize(n, 0);
            crate::host::read_into((begin + location) as *const u8, title)
        };
        let mut stored = 0;
        if succeeded {
            // As in `copy_back_with`: the card's byte where it is not what
            // it was before the submission, else the title's as read; the
            // CPU's side takes that, and only the card's runs are stored.
            let mut runs = Vec::new();
            merge_piece(gpu, previous, title, 0, &mut runs);
            previous.copy_from_slice(title);
            stored = store_runs(begin + location, title, &runs);
        } else {
            // Title memory is not mapped there: the copy keeps what the
            // card wrote, as before.
            previous.copy_from_slice(gpu);
        }
        // The card's side and its "before" take the result.
        self.card_changed(location, location + n);
        stored
    }

    /// The relay, for a copy in the card's memory: `gpu` is what the
    /// card's side held at offset `at` on when a fetch sent after send
    /// `fetched_after` (`crate::host`'s order of the queue) ran, in a piece
    /// the compare found differing. The bytes that differ from the CPU's
    /// side are what shaders wrote; they go into title memory, those bytes
    /// only ([`merge_piece`]), and into the CPU's side. Nothing is sent
    /// up afterwards (the card holds these bytes or newer ones: sending
    /// them up could undo a later flight's write), and the title's other
    /// bytes are left to the refresh.
    ///
    /// Left out: bytes of the CPU's side that hold title bytes the card
    /// had not received when the fetch ran, those still to go up and those
    /// that went up with a later send. There the card's side is the older
    /// one, and taking it for a shader's write would put it over what the
    /// title wrote. Under the CPU side's lock (the snapshot's, which such
    /// a copy has no other use for), as [`Shadow::merge_under_writes`].
    /// `title` is scratch memory. Returns the bytes written to title
    /// memory.
    pub(crate) fn card_merge_relay(
        &self,
        location: usize,
        gpu: &[u8],
        fetched_after: u64,
        title: &mut Vec<u8>,
    ) -> usize {
        let begin = self.start as usize;
        let Some(card) = &self.card else {
            return 0;
        };
        if location + gpu.len() > self.len as usize {
            return 0;
        }
        let _side = self
            .before
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // SAFETY: inside the mapping (checked above). The offsets are in a
        // range declared and not done with, which no refresh writes; what
        // does write it (the title's bytes put in under shader writes)
        // holds the lock held here.
        let retained = unsafe { slice::from_raw_parts_mut(self.data.add(location), gpu.len()) };
        let Some(first) = first_difference(gpu, retained) else {
            return 0;
        };
        let latest = last_difference(gpu, retained).unwrap_or(first);
        let (location, n) = (location + first, latest + 1 - first);
        let (gpu, retained) = (&gpu[first..=latest], &mut retained[first..=latest]);
        let skip: Vec<(usize, usize)> = {
            let is_dirty = card.dirty.lock().unwrap_or_else(|error| error.into_inner());
            let dispatched = card.sent.lock().unwrap_or_else(|error| error.into_inner());
            is_dirty
                .iter()
                .copied()
                .chain(
                    dispatched
                        .iter()
                        .filter(|this_dispatched| this_dispatched.2 > fetched_after)
                        .map(|this_dispatched| (this_dispatched.0, this_dispatched.1)),
                )
                .filter(|&(left, right)| left < location + n && right > location)
                .collect()
        };
        let mapped = if perf_flags::shadow_fast_lookup() {
            let into_vec_fast =
                crate::host::read_into_vec_fast((begin + location) as *const u8, title, n);
            if !into_vec_fast {
                // Unmapped fallback still uses `title` as initialized scratch in `merge_piece`.
                title.resize(n, 0);
            }
            into_vec_fast
        } else {
            title.clear();
            title.resize(n, 0);
            crate::host::read_into((begin + location) as *const u8, title)
        };
        let mut runs = Vec::new();
        for (left, right) in outside(location, location + n, skip) {
            let (left, right) = (left - location, right - location);
            // Title memory that is not mapped: the CPU's side keeps what
            // the card wrote, as before; `title` is scratch then.
            merge_piece(
                &gpu[left..right],
                &retained[left..right],
                &mut title[left..right],
                left,
                &mut runs,
            );
            retained[left..right].copy_from_slice(&gpu[left..right]);
        }
        if !mapped && !runs.is_empty() {
            let identifier = self.id;
            race(5, || {
                format!(
                    "copy {identifier} (card): merge of {:#x}+{n:#x} into its CPU side only, title memory not there",
                    begin + location
                )
            });
        }
        if !mapped {
            return 0;
        }
        store_runs(begin + location, title, &runs)
    }
}

/// Diagnostics. Nothing here changes a copy or counts as a use of it.
#[cfg(feature = "diagnostics")]
impl Shadow {
    /// Where shaders find the copy: "card" (a card side), "mapped" (the
    /// card's memory the CPU maps), "fed" (the graphics heap fed in the
    /// card's memory),
    /// "pcw" and "pcb" (a window, a title buffer's copy, in the PC's
    /// memory).
    pub(crate) fn placement(&self) -> &'static str {
        if self.pieces {
            "pieces"
        } else if self.uploaded.is_some() {
            "uploaded"
        } else if self.fed {
            "fed"
        } else if self.owned {
            "owned"
        } else if self.card.is_some() {
            "card"
        } else if self.mapped {
            "mapped"
        } else if self.window {
            "pcw"
        } else {
            "pcb"
        }
    }
}

struct Entry {
    end: u64,
    shadow: Option<Arc<Shadow>>,
    /// A buffer of the write-combined heap the GPU owns (`crate::wcheap`):
    /// its copy is made in the card's memory, never from title memory.
    taken: bool,
    /// Of such a buffer: title memory holds bytes the CPU wrote (initial
    /// data, a write lock closed) that go up to the copy once it is made.
    upload: bool,
    /// A buffer object of `crate::bufobj`, in its class or not: while in
    /// the class its copy is [`Shadow::uploaded_copy`], made at its first
    /// use; once it has left the class, a mirrored copy.
    object: Option<Arc<Object>>,
    /// Handle linking this entry to its slots in [`RADIX`].
    radix: radix::RadixHandle,
    /// Packed timestamp when this entry's card copy was last proactively trimmed (`0` if not).
    trimmed: u64,
    /// True once a proactively trimmed card copy had to be re-created.
    back: bool,
}

type Buffers = BTreeMap<(u64, usize), Entry>;

/// Authoritative title-buffer metadata paired with the writer-side allocators
/// for [`RADIX`]. All structural and shadow mutations go through methods on
/// `BufferTable` so [`RADIX`] stays strictly synchronized with `map`.
struct BufferTable {
    map: Buffers,
    writer: radix::RadixWriter,
    max_registered_len: u64,
}

impl BufferTable {
    const fn new() -> Self {
        Self {
            map: BTreeMap::new(),
            writer: radix::RadixWriter::new(),
            max_registered_len: 0,
        }
    }

    #[inline]
    fn map(&self) -> &Buffers {
        &self.map
    }

    fn insert(
        &mut self,
        lookup_key: (u64, usize),
        mut record: Entry,
    ) -> (Option<Entry>, Option<Arc<Shadow>>) {
        let previous = self.map.remove(&lookup_key);
        let old_radix_shadow = previous
            .as_ref()
            .and_then(|prev| self.writer.remove(&RADIX, prev.radix));
        let fed_kept = record.object.is_none()
            && record
                .shadow
                .as_ref()
                .is_some_and(|this_shadow| this_shadow.fed);
        record.radix = self.writer.insert(
            &RADIX,
            lookup_key.0,
            record.end,
            lookup_key.1,
            record.object.is_some(),
            record.shadow.clone(),
            fed_kept,
        );
        self.max_registered_len = self.max_registered_len.max(record.end - lookup_key.0);
        self.map.insert(lookup_key, record);
        (previous, old_radix_shadow)
    }

    fn remove(&mut self, lookup_key: &(u64, usize)) -> (Option<Entry>, Option<Arc<Shadow>>) {
        let Some(record) = self.map.remove(lookup_key) else {
            return (None, None);
        };
        if self.map.is_empty() {
            self.max_registered_len = 0;
        }
        let old_radix_shadow = self.writer.remove(&RADIX, record.radix);
        (Some(record), old_radix_shadow)
    }

    fn set_shadow(
        &mut self,
        lookup_key: (u64, usize),
        duplicate: Arc<Shadow>,
    ) -> (Option<Arc<Shadow>>, Option<Arc<Shadow>>, u64) {
        let Some(record) = self.map.get_mut(&lookup_key) else {
            return (None, None, 0);
        };
        let trimmed = mem::take(&mut record.trimmed);
        if trimmed != 0 {
            record.back = true;
        }
        let fed_kept = record.object.is_none() && duplicate.fed;
        let old_radix =
            self.writer
                .set_shadow(&RADIX, &mut record.radix, duplicate.clone(), fed_kept);
        let old_entry = record.shadow.replace(duplicate);
        (old_entry, old_radix, trimmed)
    }

    fn clear_shadow(
        &mut self,
        lookup_key: (u64, usize),
        trimmed_at: u64,
    ) -> (Option<Arc<Shadow>>, Option<Arc<Shadow>>) {
        let Some(record) = self.map.get_mut(&lookup_key) else {
            return (None, None);
        };
        let old_radix = self.writer.clear_shadow(&RADIX, &mut record.radix);
        let old_entry = record.shadow.take();
        if old_entry.is_some() {
            record.trimmed = trimmed_at;
        }
        (old_entry, old_radix)
    }

    fn clear_upload(&mut self, lookup_key: &(u64, usize)) {
        if let Some(record) = self.map.get_mut(lookup_key) {
            record.upload = false;
        }
    }

    fn mark_taken_upload(
        &mut self,
        begin: u64,
        require_readback: bool,
    ) -> Option<Option<Arc<Shadow>>> {
        let record = self
            .map
            .range_mut((begin, 0)..=(begin, usize::MAX))
            .map(|(_, e)| e)
            .find(|item| item.taken)?;
        let prepared = match &record.shadow {
            Some(shadow) if require_readback && shadow.readback.is_some() => Some(shadow.clone()),
            Some(shadow) if !require_readback && shadow.taken => Some(shadow.clone()),
            _ => None,
        };
        if let Some(shadow) = prepared {
            Some(Some(shadow))
        } else {
            record.upload = true;
            Some(None)
        }
    }
}

/// Lock-free 2-level 64 KiB direct radix page table mirroring [`BUFFERS`] for
/// `< 1 TiB` title VAs (`TOP_LEN = 256` x `65,536` `AtomicU64` leaves) with a
/// single monotonic even/odd `epoch: AtomicU64`.
static RADIX: radix::BufferRadix<Shadow> = radix::BufferRadix::new();

thread_local! {
    /// Per-thread direct-mapped `Weak<Shadow>` slot & split cache for [`RADIX`].
    static RADIX_TLS: std::cell::RefCell<radix::TlsCache<Shadow>> =
        const { std::cell::RefCell::new(radix::TlsCache::new()) };
}

/// Title buffers by (start address, resource), with their copy once made.
/// Hot lookups resolve lock-free through [`RADIX`]; this table is authoritative
/// for mutations, first-use copy creation, fed-heap span installation, and
/// `>= 1 TiB` / overflow fallback.
static BUFFERS: RwLock<BufferTable> = RwLock::new(BufferTable::new());

fn buffers() -> RwLockReadGuard<'static, BufferTable> {
    BUFFERS.read().unwrap_or_else(|error| error.into_inner())
}

struct BuffersWriteGuard {
    guard: RwLockWriteGuard<'static, BufferTable>,
}

impl ops::Deref for BuffersWriteGuard {
    type Target = BufferTable;

    #[inline]
    fn deref(&self) -> &BufferTable {
        &self.guard
    }
}

impl ops::DerefMut for BuffersWriteGuard {
    #[inline]
    fn deref_mut(&mut self) -> &mut BufferTable {
        &mut self.guard
    }
}

impl Drop for BuffersWriteGuard {
    #[inline]
    fn drop(&mut self) {
        // If a panic unwinds mid-mutation, permanently disable lock-free fast
        // paths so readers fall back to `BUFFERS.read()` instead of trusting a
        // partially updated radix table. Always balance the odd->even epoch
        // while still holding `BUFFERS.write()`.
        if thread::panicking() {
            RADIX.mark_poisoned();
        }
        RADIX.end_write();
    }
}

fn buffers_mut() -> BuffersWriteGuard {
    let lock_guard = BUFFERS.write().unwrap_or_else(|error| error.into_inner());
    // Under the lock, before anything changes: moves epoch even -> odd,
    // invalidating TLS kept answers ([`Kept`]) and routing concurrent readers
    // to `BUFFERS.read()` until `BuffersWriteGuard` drops.
    RADIX.begin_write();
    BuffersWriteGuard { guard: lock_guard }
}

fn try_buffers() -> Option<RwLockReadGuard<'static, BufferTable>> {
    BUFFERS.try_read().ok()
}

fn try_buffers_mut() -> Option<BuffersWriteGuard> {
    let lock_guard = BUFFERS.try_write().ok()?;
    RADIX.begin_write();
    Some(BuffersWriteGuard { guard: lock_guard })
}

fn made_again_whole(shadow: &Shadow) -> bool {
    let Some(card) = &shadow.card else {
        return false;
    };
    if shadow.owned
        || shadow.window
        || shadow.taken
        || shadow.pieces
        || shadow.fed
        || shadow.uploaded.is_some()
        || shadow.readback.is_some()
    {
        return false;
    }
    if card.has_dirty.load(Ordering::Acquire)
        || card.has_sent.load(Ordering::Acquire)
        || shadow.writes_pending()
    {
        return false;
    }
    card.before.try_lock().is_ok_and(|value| value.is_none())
}

fn copy_held(shadow: &Arc<Shadow>, record: &Entry) -> bool {
    let expected = 1 + usize::from(record.radix.has_shadow());
    Arc::strong_count(shadow) > expected || crate::host::references(&shadow.buffer) > 1
}

/// Offers idle card-backed title buffer copies to the proactive VRAM trimmer
/// (`Kind::Shadow`). Strictly non-blocking (`BUFFERS.try_read()`).
pub(crate) fn trim_offer(millis: u64, frames: u64, candidates: &mut Vec<Candidate>) {
    let Some(table) = try_buffers() else { return };
    for (lookup_key, record) in table.map().iter() {
        let Some(shadow) = &record.shadow else {
            continue;
        };
        if !made_again_whole(shadow) {
            continue;
        }
        let consumed = shadow.used.load(Ordering::Acquire);
        if !crate::host::long_ago(consumed, millis, frames) {
            continue;
        }
        let raw_bytes = shadow
            .card
            .as_ref()
            .map_or(shadow.len, |this_card| this_card.size);
        candidates.push(Candidate {
            kind: Kind::Shadow,
            key: [lookup_key.0, lookup_key.1 as u64],
            used: consumed,
            bytes: raw_bytes,
            held: copy_held(shadow, record),
            back: record.back,
        });
    }
}

/// Evicts chosen cold card-backed title buffer copies after re-verifying
/// re-creatability, TOCTOU `used == c.used`, and `!copy_held(s, entry)`.
/// Clears both `BUFFERS` and `RADIX`, invalidates the buffer address range in
/// `descriptor::stage::changed`, and drops/retires `Arc<Shadow>` strictly
/// outside `BUFFERS.write()`.
pub(crate) fn trim_let_go(chosen: &[Candidate]) -> Gone {
    let current_time = crate::host::moment().max(1);
    let mut missing = Gone::none();
    let mut dropped_radix: Vec<Arc<Shadow>> = Vec::new();
    let mut retired_shadows: Vec<(u64, Arc<Shadow>)> = Vec::new();
    {
        let Some(mut table) = try_buffers_mut() else {
            return missing;
        };
        for item in chosen {
            let lookup_key = (item.key[0], item.key[1] as usize);
            let Some(record) = table.map().get(&lookup_key) else {
                continue;
            };
            let entry_end = record.end;
            let free = record.shadow.as_ref().is_some_and(|this_shadow| {
                made_again_whole(this_shadow)
                    && this_shadow.used.load(Ordering::Acquire) == item.used
                    && !copy_held(this_shadow, record)
            });
            if !free {
                continue;
            }
            let (old_entry, old_radix) = table.clear_shadow(lookup_key, current_time);
            dropped_radix.extend(old_radix);
            if let Some(shadow) = old_entry {
                stage::changed(lookup_key.0, entry_end);
                let raw_bytes = shadow
                    .card
                    .as_ref()
                    .map_or(shadow.len, |this_card| this_card.size);
                retired_shadows.push((raw_bytes, shadow));
            }
        }
    }
    drop(dropped_radix);
    for (raw_bytes, shadow) in retired_shadows {
        missing.push(raw_bytes, shadow);
    }
    missing
}

/// An answer of [`lookup`] a thread keeps: while the table is as it was
/// (`opened`), every ask `[address, end)` with `from <= address < until` and
/// `end <= self.end` finds the same buffer, whose copy is `copy`, the fed
/// heap's.
///
/// The answer holds the copy (`copy`, counted on this thread alone): an ask
/// it answers takes a count of the thread's and writes nothing another
/// thread reads ([`Found`]). A copy the table has let go stays with the
/// thread until its next ask no answer meets ([`found`]): at most [`KEPT`]
/// copies, with a thread that asks no more.
///
/// Why the span answers alike ([`holding_span`]): the buffer that holds an
/// ask is the first, going down from the ask's address among the buffers
/// that start at or below it, that ends at or past the ask's end. From
/// `from` to `until` the buffers that start at or below the address are the
/// same ones in the same order, and those passed over before the holder end
/// at or below `from`, so they hold no ask that begins there.
struct Kept {
    opened: u64,
    from: u64,
    until: u64,
    end: u64,
    copy: Rc<Arc<Shadow>>,
}

/// A copy [`found`] gives. One a thread's kept answer gives ([`Kept`]) is
/// counted on that thread alone: taking it and letting it go write nothing
/// the other recording threads read, where a count on the copy itself is
/// one line of memory all of them write at every view made and every
/// address looked up. [`Found::shared`] takes the copy's own count, for
/// what outlives the ask or leaves the thread.
pub(crate) enum Found {
    Kept(Rc<Arc<Shadow>>),
    Shared(Arc<Shadow>),
}

impl ops::Deref for Found {
    type Target = Arc<Shadow>;

    fn deref(&self) -> &Arc<Shadow> {
        match self {
            Found::Kept(duplicate) => duplicate,
            Found::Shared(duplicate) => duplicate,
        }
    }
}

impl Found {
    /// The copy, counted on itself.
    pub(crate) fn shared(self) -> Arc<Shadow> {
        match self {
            Found::Kept(duplicate) => Arc::clone(&duplicate),
            Found::Shared(duplicate) => duplicate,
        }
    }
}

fn lock_shard_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let parse_opt = |name: &str| -> Option<bool> {
            let variable_result = env::var(name).ok()?;
            match variable_result.trim().to_ascii_lowercase().as_str() {
                "0" | "false" | "off" | "no" => Some(false),
                "1" | "true" | "on" | "yes" => Some(true),
                _ => None,
            }
        };
        let enabled = parse_opt("VELO_LOCK_SHARD")
            .or_else(|| parse_opt("W5-LOCK-SHARD"))
            .unwrap_or(true);
        if enabled {
            tracing::info!(
                "shadow: 32-entry table-validated TLS kept-answer cache enabled (VELO_LOCK_SHARD=1)"
            );
        }
        enabled
    })
}

/// Answers a thread keeps at a time (default vs `VELO_LOCK_SHARD=1`).
const KEPT: usize = 4;
const KEPT_SHARDED: usize = 32;

thread_local! {
    /// The thread's kept answers and the place of the next one.
    static KEPT_ANSWERS: std::cell::RefCell<(Vec<Kept>, usize)> = const { std::cell::RefCell::new((Vec::new(), 0)) };
}

/// Asks for the fed heap answered by a kept answer, and by the table
/// (diagnostics builds).
#[cfg(feature = "diagnostics")]
static KEPT_ASKS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// [`RADIX`] open count at the last report.
#[cfg(feature = "diagnostics")]
static OPENED_SEEN: AtomicU64 = AtomicU64::new(0);

/// The diagnostics report's line of [`KEPT_ASKS`] and [`LOST`].
#[cfg(feature = "diagnostics")]
pub(crate) fn kept_report(frames: f64) {
    let n = |number: usize| KEPT_ASKS[number].swap(0, Ordering::Relaxed) as f64 / frames;
    // Each `buffers_mut()` guard increments `epoch` twice (even -> odd -> even).
    let opened = RADIX.epoch_relaxed() / 2;
    tracing::debug!(
        "the fed heap's copy found by address per frame: {:.0} by an answer the thread kept, {:.0} by the table \
         of title buffers; the table opened for a change {:.1} times a frame; copies made and let go, another \
         thread's stored first or the buffer changed, {:.2} a frame",
        n(0),
        n(1),
        opened.abs_diff(OPENED_SEEN.swap(opened, Ordering::Relaxed)) as f64 / frames,
        LOST.swap(0, Ordering::Relaxed) as f64 / frames
    );
}

/// `f` of the copy a kept answer of the calling thread gives for `[address,
/// end)` at `opened`, if one does.
#[inline]
fn kept_at<R>(
    opened: u64,
    address: u64,
    finish: u64,
    callback: impl FnOnce(&Rc<Arc<Shadow>>) -> R,
) -> Option<R> {
    KEPT_ANSWERS.with_borrow(|(retained, _)| {
        retained
            .iter()
            .find(|this_retained| {
                this_retained.opened == opened
                    && this_retained.from <= address
                    && address < this_retained.until
                    && finish <= this_retained.end
            })
            .map(|this_retained| callback(&this_retained.copy))
    })
}

/// The calling thread keeps `answer`, and lets go the answers the table's
/// change has ended, with their copies; with none ended and no place free,
/// in the place of the oldest.
fn keep(answer: Kept) {
    let limit = if lock_shard_on() { KEPT_SHARDED } else { KEPT };
    KEPT_ANSWERS.with_borrow_mut(|(retained, following)| {
        retained.retain(|this_retained| this_retained.opened == answer.opened);
        if retained.len() < limit {
            retained.push(answer);
        } else {
            *following %= limit;
            retained[*following] = answer;
            *following = (*following + 1) % limit;
        }
    });
}

/// How the layer registers a title buffer (`crate::wcheap::registering`).
pub(crate) enum Registered {
    /// Mirrored, as any title memory.
    Mirrored,
    /// A buffer of the write-combined heap the GPU owns (`crate::wcheap`):
    /// with whether it has bytes the CPU wrote (initial data).
    Taken(bool),
    /// A buffer object of `crate::bufobj`.
    Uploaded(Arc<Object>),
}

/// A title buffer exists at `start` (`len` bytes). Inside the title's
/// creation of a buffer the write-combined heap gives to the GPU
/// (`crate::wcheap::registering`), it is taken here, before anything can
/// ask for its copy: a copy of another title buffer still registered over
/// its bytes (the buffer that had the address before, kept past its
/// release) is let go first, and windows outside buffers already over it
/// are counted (`crate::regions::Refused::WindowBefore`). Inside the
/// creation of a buffer object of `crate::bufobj` this registration is the
/// object's, and other title buffers still registered over its bytes are
/// let go the same way.
pub(crate) fn register(resource: usize, begin: u64, length: u64) {
    let class = wcheap::registering(begin as usize, length as usize);
    insert(resource, begin, length, class);
}

/// The buffer object `object` (`crate::bufobj`), which no resource of the
/// API registered inside its creation, at the creation's return: with
/// count x stride, under no resource (key 0).
pub(crate) fn register_object(object: Arc<Object>) {
    let (begin, length) = (object.start as u64, object.len as u64);
    insert(0, begin, length, Registered::Uploaded(object));
}

/// Whether a registered title buffer shares a byte with `[start, start +
/// len)`.
pub(crate) fn meets_registered(begin: usize, length: usize) -> bool {
    let (begin, finish) = (begin as u64, (begin + length.max(1)) as u64);
    buffers()
        .map()
        .range(..(finish, 0))
        .rev()
        .take(256)
        .any(|(_, e)| e.end > begin)
}

fn insert(resource: usize, begin: u64, length: u64, class: Registered) {
    let finish = begin + length;
    let take = match class {
        Registered::Taken(payload) => Some(payload),
        _ => None,
    };
    let uploaded = matches!(class, Registered::Uploaded(_));
    let mut stale: Vec<Arc<Shadow>> = Vec::new();
    let mut discarded: Vec<Arc<Shadow>> = Vec::new();
    let mut dropped_objects: Vec<Arc<Object>> = Vec::new();
    // The end of an entry this one replaces under the same key, if longer:
    // its range is told changed too.
    let mut told = finish;
    {
        let mut table = buffers_mut();
        // Another buffer registered over a buffer object in its class: its
        // entry is not the object's (counted, must be 0).
        if !uploaded
            && bufobj::any()
            && table
                .map()
                .range(..(finish, 0))
                .rev()
                .take(256)
                .any(|(_, e)| {
                    e.end > begin
                        && e.object
                            .as_ref()
                            .is_some_and(|this_object| this_object.in_class())
                })
        {
            bufobj::registered_over(begin as usize, length as usize);
        }
        if take.is_some() || uploaded {
            let over: Vec<(u64, usize)> = table
                .map()
                .range(..(finish, 0))
                .rev()
                .take(256)
                .filter(|(k, e)| e.end > begin && (k.1 != resource || uploaded))
                .map(|(k, _)| *k)
                .collect();
            for lookup_key in over {
                let (missing, radix_shadow) = table.remove(&lookup_key);
                discarded.extend(radix_shadow);
                let mut had_shadow = false;
                if let Some(record) = missing {
                    stage::changed(lookup_key.0, record.end);
                    if let Some(obj) = record.object {
                        dropped_objects.push(obj);
                    }
                    if let Some(shadow) = record.shadow {
                        had_shadow = true;
                        stale.push(shadow);
                    }
                }
                if take.is_some() {
                    wcheap::stale_entry(had_shadow);
                }
            }
        }
        let (claimed, upload, object) = match class {
            Registered::Mirrored => (false, false, None),
            Registered::Taken(payload) => (true, payload, None),
            Registered::Uploaded(object) => (false, false, Some(object)),
        };
        let (previous, radix_shadow) = table.insert(
            (begin, resource),
            Entry {
                end: finish,
                shadow: None,
                taken: claimed,
                upload,
                object,
                radix: radix::RadixHandle::Unindexed,
                trimmed: 0,
                back: false,
            },
        );
        discarded.extend(radix_shadow);
        if let Some(previous) = previous {
            told = told.max(previous.end);
            if let Some(obj) = previous.object {
                dropped_objects.push(obj);
            }
            if let Some(old_shadow) = previous.shadow {
                stale.push(old_shadow);
            }
        }
        // The buffer answers for its range from now on (and the one it
        // replaced no more for its own). Told under the lock, as every
        // other change is: no find sees the new map with the old count.
        stage::changed(begin, told);
    }
    drop(discarded);
    drop(dropped_objects);
    crate::host::retire_release_many(
        stale
            .into_iter()
            .map(|shadow| (shadow.len as usize, shadow)),
    );
    if take.is_some() {
        let windows = {
            let loose = LOOSE.lock().unwrap_or_else(|error| error.into_inner());
            loose
                .range((begin.saturating_sub(WINDOW), 0)..(finish, 0))
                .filter(|(k, _)| k.0 + k.1 > begin)
                .count()
        };
        for _ in 0..windows {
            regions::refused(
                crate::regions::Refused::WindowBefore,
                begin as usize,
                length as usize,
            );
        }
    }
}

/// The buffer object `object` (`crate::bufobj`) is released, or another
/// creation took its memory: its entries go, however they were registered,
/// with their copies, which the lists and uploads that hold them keep
/// alive.
pub(crate) fn let_go_object(object: &Arc<Object>) {
    let begin = object.start as u64;
    let mut discarded: Vec<Arc<Shadow>> = Vec::new();
    let missing: Vec<Arc<Shadow>> = {
        let mut table = buffers_mut();
        let keys: Vec<(u64, usize)> = table
            .map()
            .range((begin, 0)..=(begin, usize::MAX))
            .filter(|(_, e)| {
                e.object
                    .as_ref()
                    .is_some_and(|this_object| Arc::ptr_eq(this_object, object))
            })
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter()
            .filter_map(|lookup_key| {
                let (record, radix_shadow) = table.remove(&lookup_key);
                discarded.extend(radix_shadow);
                record
            })
            .filter_map(|item| {
                stage::changed(begin, item.end);
                item.shadow
            })
            .collect()
    };
    drop(discarded);
    crate::host::retire_release_many(
        missing
            .into_iter()
            .map(|shadow| (shadow.len as usize, shadow)),
    );
}

/// A write lock on the buffer object `object` (`crate::bufobj`) closed:
/// the whole object goes up from title memory to its copy, ordered before
/// the next submission ([`owned_sends`]); before its first use nothing
/// does (that use reads title memory).
pub(crate) fn object_written(object: &Arc<Object>) -> Closed {
    let begin = object.start as u64;
    let shadow = {
        let table = buffers();
        table
            .map()
            .range((begin, 0)..=(begin, usize::MAX))
            .find(|(_, e)| {
                e.object
                    .as_ref()
                    .is_some_and(|this_object| Arc::ptr_eq(this_object, object))
            })
            .and_then(|(_, e)| e.shadow.clone())
            .filter(|item| item.uploaded.is_some())
    };
    match shadow {
        Some(shadow) => {
            #[cfg(not(feature = "diagnostics"))]
            let dirty = perf_flags::opt_bufobj_dirty_upload();
            #[cfg(feature = "diagnostics")]
            let dirty = false;
            let _guard = (dirty || shadow.rebar()).then(|| {
                shadow
                    .bufobj_upload_lock
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
            });
            #[cfg(not(feature = "diagnostics"))]
            if dirty {
                let since = shadow.bufobj_asked.load(Ordering::Acquire);
                if since != 0 && since != u64::MAX {
                    match watch::dirty_4k_spans(shadow.start as usize, shadow.len as usize, since) {
                        Some((current_time, spans)) => {
                            shadow.bufobj_asked.store(current_time, Ordering::Release);
                            if spans.is_empty() {
                                return Closed::BeforeUse;
                            }
                            let dirty_bytes: usize =
                                spans.iter().map(|&(left, right)| right - left).sum();
                            if (dirty_bytes as u64) * 4 < shadow.len * 3 {
                                owned_upload_spans(
                                    &shadow,
                                    &spans,
                                    dirty_bytes as u64,
                                    Upload::Written,
                                );
                                return Closed::Sent;
                            }
                        }
                        None => {
                            shadow.bufobj_asked.store(u64::MAX, Ordering::Release);
                        }
                    }
                }
                owned_upload(&shadow, Upload::Written);
                return Closed::Sent;
            }
            owned_upload(&shadow, Upload::Written);
            Closed::Sent
        }
        None => Closed::BeforeUse,
    }
}

/// The taken buffer at `start` (`crate::wcheap`) closed a write lock: the
/// whole buffer goes up from title memory to its copy, ordered before the
/// next submission ([`owned_sends`]), or when the copy is made if it is not
/// yet. Some(true) if it went up now, Some(false) if it waits for the copy,
/// None if no taken buffer is registered there.
pub(crate) fn taken_written(begin: u64) -> Option<bool> {
    // Its copy made, as at most closes: found with the table left as it is.
    let created = buffers()
        .map()
        .range((begin, 0)..=(begin, usize::MAX))
        .map(|(_, e)| e)
        .find(|item| item.taken)
        .and_then(|value| value.shadow.clone().filter(|this_shadow| this_shadow.taken));
    if let Some(shadow) = created {
        owned_upload(&shadow, Upload::Written);
        return Some(true);
    }
    let shadow = {
        let mut table = buffers_mut();
        match table.mark_taken_upload(begin, false)? {
            Some(shadow) => shadow,
            None => return Some(false),
        }
    };
    owned_upload(&shadow, Upload::Written);
    Some(true)
}

/// The readback object at `start` (`crate::copyback`) holds a CPU write
/// found at a lock's close: the whole object goes up from title memory to
/// its copy ahead of the next submission, or when the copy is made if it is
/// not yet. True if it went up now.
pub(crate) fn readback_written(begin: u64) -> bool {
    let shadow = {
        let mut table = buffers_mut();
        match table.mark_taken_upload(begin, true) {
            Some(Some(shadow)) => shadow,
            _ => return false,
        }
    };
    owned_upload(&shadow, Upload::Readback);
    true
}

/// The taken buffer at `start` is released (`crate::wcheap`): out of the
/// table with its copy, which the lists that hold it keep alive. Returns
/// whether one was there.
pub(crate) fn let_go_taken(begin: u64) -> bool {
    let mut discarded: Vec<Arc<Shadow>> = Vec::new();
    let missing: Vec<Option<Arc<Shadow>>> = {
        let mut table = buffers_mut();
        let keys: Vec<(u64, usize)> = table
            .map()
            .range((begin, 0)..=(begin, usize::MAX))
            .filter(|(_, e)| e.taken)
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter()
            .filter_map(|lookup_key| {
                let (record, radix_shadow) = table.remove(&lookup_key);
                discarded.extend(radix_shadow);
                record
            })
            .map(|item| {
                stage::changed(begin, item.end);
                item.shadow
            })
            .collect()
    };
    drop(discarded);
    let any = !missing.is_empty();
    crate::host::retire_release_many(
        missing
            .into_iter()
            .flatten()
            .map(|shadow| (shadow.len as usize, shadow)),
    );
    any
}

/// Why a taken buffer's or a buffer object's bytes go up from title
/// memory.
#[derive(Clone, Copy)]
pub(crate) enum Upload {
    /// Its initial data, or a write lock closed before its copy was made
    /// (a buffer object: its first use).
    First,
    /// A write lock closed.
    Written,
    /// A readback object's CPU write, found at a lock's close
    /// (`crate::copyback`, which counts it).
    Readback,
}

/// An upload of title memory to a copy in the card's memory, waiting for
/// the next submission ([`owned_sends`]): the caller copies `len` bytes
/// from `offset` in `upload` to the start of `copy` ahead of the
/// submission's lists.
pub(crate) struct OwnedSend {
    pub(crate) copy: Arc<Shadow>,
    pub(crate) upload: ID3D12Resource,
    pub(crate) dst_at: u64,
    pub(crate) offset: u64,
    pub(crate) len: u64,
    /// The upload arena it was cut from (`crate::staging::Piece`); none for
    /// a buffer of its own, which the caller retires once it is on the queue.
    arena: Option<usize>,
}

impl OwnedSend {
    /// Whether `upload` is a buffer of its own (retired by the caller).
    pub(crate) fn own_buffer(&self) -> bool {
        self.arena.is_none()
    }
}

/// The uploads waiting, and the upload memory they are cut from.
struct Sends {
    sends: Vec<OwnedSend>,
    staging: Staging,
}

static OWNED_SENDS: Mutex<Sends> = Mutex::new(Sends {
    sends: Vec::new(),
    staging: Staging::new(
        "upload memory of buffer objects and taken buffers",
        bufobj::upload_memory,
    ),
});

pub(crate) fn trim_uploads(finished: u64, current_time: u64) {
    directslab::reclaim();
    let released = match OWNED_SENDS.try_lock() {
        Ok(mut sends) => sends.staging.trim(finished, current_time),
        Err(_) => return,
    };
    if !released.is_empty() {
        tracing::debug!(
            arenas = released.len(),
            "buffer objects: released idle upload arenas"
        );
    }
}

#[repr(align(64))]
struct AlignedBool(AtomicBool);

impl ops::Deref for AlignedBool {
    type Target = AtomicBool;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Whether [`OWNED_SENDS`] may hold any (asked at every submission).
/// Isolated on its own cache line away from [`OWNED_UPLOADS`].
static OWNED_WAITING: AlignedBool = AlignedBool(AtomicBool::new(false));
static OWNED_EPOCH: AtomicUsize = AtomicUsize::new(0);
static OWNED_IN_FLIGHT: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
static OWNED_WAITERS: AtomicUsize = AtomicUsize::new(0);
static OWNED_WAIT_MTX: Mutex<()> = Mutex::new(());
static OWNED_WAIT_CV: Condvar = Condvar::new();
static OWNED_DRAIN_LOCK: Mutex<()> = Mutex::new(());

#[inline]
fn owned_wait_in_flight(epoch: usize) {
    if OWNED_IN_FLIGHT[epoch].load(Ordering::Acquire) == 0 {
        return;
    }
    OWNED_WAITERS.fetch_add(1, Ordering::SeqCst);
    let mut lock_guard = OWNED_WAIT_MTX
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    while OWNED_IN_FLIGHT[epoch].load(Ordering::SeqCst) != 0 {
        lock_guard = OWNED_WAIT_CV
            .wait(lock_guard)
            .unwrap_or_else(|error| error.into_inner());
    }
    drop(lock_guard);
    OWNED_WAITERS.fetch_sub(1, Ordering::SeqCst);
}

/// Uploads of taken buffers' bytes since the start, by [`Upload`]: count
/// and bytes each, then those that found no upload buffer.
pub(crate) static OWNED_UPLOADS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// [`OWNED_SENDS`] taken for a copy's first upload ([`Upload::First`]) by
/// [`lookup`], with the piece of upload memory cut for it: under the table's
/// write lock, before the copy is stored in the table and before that lock
/// is let go. The caller stores the copy, lets the table go and queues the
/// upload ([`owned_upload_held`]). Another thread finds the copy only once
/// the table is let go, so its next submission ([`owned_sends`]) waits for
/// this lock and takes the upload, and a close's upload of the copy
/// ([`object_written`], [`taken_written`], [`readback_written`]) queues
/// behind it, with later bytes. A submission asks first whether any upload
/// waits ([`owned_sends_waiting`]): told so here, before the table is let
/// go.
///
/// The piece is cut here, before anything is stored: `Err` where upload
/// memory must be made first. The caller then stores nothing, lets both
/// locks go, makes it ([`crate::staging::Want::make`]) and tries the store
/// again with it (`made`), so that the copy is never in the table while its
/// first upload is not queued and [`OWNED_SENDS`] is free. What of `made`
/// is not used stays in it, for the caller to drop with no lock held.
///
/// The one place the two locks nest, in this order. Nothing done under
/// [`OWNED_SENDS`] takes the table's lock, waits for a thread that holds
/// it, or makes memory on the host: the cut from upload memory made
/// already, the store of the copy with what goes with it (the buffer
/// object's first use, the readback's note of its copy, the staged views'
/// change: locks of their own, under which nothing else is taken), the
/// read of title memory (it does not wait for a change of the mapping,
/// `crate::safecopy::read`), and the counts' and checks' own locks. Its
/// cost: the table's write lock, which every recording thread's
/// find waits for, is held while this waits for an upload under way on
/// another thread (a cut and a read of title memory), at a copy's first use
/// only; this copy's own bytes are read with the table let go.
fn first_sends(
    length: u64,
    created: &mut Option<Made>,
) -> Result<(MutexGuard<'static, Sends>, Piece), Want> {
    let mut sends = OWNED_SENDS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let piece = sends.staging.cut_from(length, created)?;
    OWNED_WAITING.store(true, Ordering::Release);
    Ok((sends, piece))
}

/// The bytes of title memory under the copy `shadow` (a taken buffer's, a
/// buffer object's), now, into upload memory that goes to the copy on the
/// card ahead of the next submission's lists ([`owned_sends`];
/// `Host::small_send`). The piece is cut, the bytes read and the upload
/// queued in one section of [`OWNED_SENDS`]: a later upload holds later
/// bytes, whichever threads make them. Upload memory is made with the lock
/// let go (`crate::staging`): the submitting thread waits for this lock.
fn owned_upload(shadow: &Arc<Shadow>, reason: Upload) {
    let mut created: Option<Made> = None;
    loop {
        let mut sends = OWNED_SENDS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match sends.staging.cut_from(shadow.len, &mut created) {
            Ok(piece) => {
                owned_upload_held(sends, piece, shadow, reason);
                // (Made for another length: dropped unlocked.)
                drop(created);
                return;
            }
            Err(error) => {
                drop(sends);
                drop(created.take());
                match error.make() {
                    Some(m) => created = Some(m),
                    None => {
                        no_upload(shadow);
                        return;
                    }
                }
            }
        }
    }
}

/// No upload memory could be made for the copy `shadow`'s upload: its bytes
/// did not go up (counted; said once).
fn no_upload(shadow: &Shadow) {
    if shadow.uploaded.is_some() {
        bufobj::no_upload();
    } else if OWNED_UPLOADS[4].fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::warn!(
            start = format_args!("{:#x}", shadow.start),
            len = shadow.len,
            "taken buffer: its bytes could not go up to its copy, no upload buffer"
        );
    }
}

/// [`owned_upload`] with [`OWNED_SENDS`] held already (`sends`) and the
/// piece of upload memory cut in that same section (`piece`, of
/// `shadow.len` bytes at least).
fn owned_upload_held(
    mut sends: MutexGuard<'static, Sends>,
    piece: Piece,
    shadow: &Arc<Shadow>,
    why: Upload,
) {
    let length = shadow.len;
    let Piece {
        buffer: upload,
        offset: displacement,
        data: payload,
        arena,
    } = piece;
    let epoch = OWNED_EPOCH.load(Ordering::Relaxed);
    OWNED_IN_FLIGHT[epoch].fetch_add(1, Ordering::AcqRel);
    sends.sends.push(OwnedSend {
        copy: shadow.clone(),
        upload,
        dst_at: shadow.buffer_offset(shadow.start),
        offset: displacement,
        len: length,
        arena,
    });
    OWNED_WAITING.store(true, Ordering::Release);
    drop(sends);

    // SAFETY: the upload memory's mapping, `len` bytes at least.
    let into = unsafe { slice::from_raw_parts_mut(payload, length as usize) };
    match &shadow.uploaded {
        Some(object) => {
            let reason = match why {
                Upload::First => Sent::First,
                Upload::Written | Upload::Readback => Sent::Close,
            };
            // Diagnostics builds' check hashes what goes up: read beside,
            // not from the upload memory (write-combined).
            #[cfg(feature = "diagnostics")]
            {
                let mut beside = vec![0u8; length as usize];
                if !crate::host::read_title(shadow.start as *const u8, &mut beside) {
                    beside.fill(0);
                }
                into.copy_from_slice(&beside);
                bufobj::sent(object, reason, &beside);
            }
            #[cfg(not(feature = "diagnostics"))]
            {
                if !crate::host::read_title(shadow.start as *const u8, into) {
                    into.fill(0);
                }
                bufobj::sent(object, reason, into);
            }
        }
        None => {
            // A readback object: what goes up is what the layer left on the
            // card, hashed beside (the upload memory is write-combined).
            if let Some(rb) = &shadow.readback {
                let mut beside = vec![0u8; length as usize];
                if !crate::host::read_title(shadow.start as *const u8, &mut beside) {
                    beside.fill(0);
                }
                into.copy_from_slice(&beside);
                readbacks::sent_up(rb, &beside);
            } else if !crate::host::read_title(shadow.start as *const u8, into) {
                // A page not readable reads as zeros.
                into.fill(0);
            }
            if !matches!(why, Upload::Readback) {
                let i = why as usize * 2;
                OWNED_UPLOADS[i].fetch_add(1, Ordering::Relaxed);
                OWNED_UPLOADS[i + 1].fetch_add(length, Ordering::Relaxed);
            }
        }
    }

    let previous = OWNED_IN_FLIGHT[epoch].fetch_sub(1, Ordering::SeqCst);
    if previous == 1 && OWNED_WAITERS.load(Ordering::SeqCst) > 0 {
        let _guard = OWNED_WAIT_MTX
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        OWNED_WAIT_CV.notify_all();
    }
}

/// Uploads only the dirty byte subranges `spans` (`(offset, end)` relative to
/// `shadow.start`) of an `uploaded` buffer object into one contiguous staging piece.
#[cfg(not(feature = "diagnostics"))]
fn owned_upload_spans(
    shadow: &Arc<Shadow>,
    spans: &[(usize, usize)],
    total_length: u64,
    reason: Upload,
) {
    let mut created: Option<Made> = None;
    loop {
        let mut sends = OWNED_SENDS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match sends.staging.cut_from(total_length, &mut created) {
            Ok(piece) => {
                let Piece {
                    buffer: upload,
                    offset: displacement,
                    data: payload,
                    arena,
                } = piece;
                let epoch = OWNED_EPOCH.load(Ordering::Relaxed);
                OWNED_IN_FLIGHT[epoch].fetch_add(1, Ordering::AcqRel);
                let mut cursor = 0u64;
                for &(left, right) in spans {
                    let span_length = (right - left) as u64;
                    sends.sends.push(OwnedSend {
                        copy: shadow.clone(),
                        upload: upload.clone(),
                        dst_at: shadow.buffer_offset(shadow.start + left as u64),
                        offset: displacement + cursor,
                        len: span_length,
                        arena,
                    });
                    cursor += span_length;
                }
                OWNED_WAITING.store(true, Ordering::Release);
                drop(sends);
                drop(created);

                // SAFETY: `data` points to `total_len` mapped bytes in the upload piece.
                let into = unsafe { slice::from_raw_parts_mut(payload, total_length as usize) };
                let mut target_off = 0usize;
                for &(left, right) in spans {
                    let span_length = right - left;
                    let target = &mut into[target_off..target_off + span_length];
                    if !crate::host::read_title((shadow.start as usize + left) as *const u8, target)
                    {
                        target.fill(0);
                    }
                    target_off += span_length;
                }
                if let Some(object) = &shadow.uploaded {
                    let reason = match reason {
                        Upload::First => Sent::First,
                        Upload::Written | Upload::Readback => Sent::Close,
                    };
                    bufobj::sent(object, reason, into);
                }

                let previous = OWNED_IN_FLIGHT[epoch].fetch_sub(1, Ordering::SeqCst);
                if previous == 1 && OWNED_WAITERS.load(Ordering::SeqCst) > 0 {
                    let _guard = OWNED_WAIT_MTX
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    OWNED_WAIT_CV.notify_all();
                }
                return;
            }
            Err(error) => {
                drop(sends);
                drop(created.take());
                match error.make() {
                    Some(m) => created = Some(m),
                    None => {
                        no_upload(shadow);
                        return;
                    }
                }
            }
        }
    }
}

/// Whether uploads of taken buffers or buffer objects wait for a
/// submission ([`owned_sends`]).
pub(crate) fn owned_sends_waiting() -> bool {
    OWNED_WAITING.load(Ordering::Acquire)
}

/// The uploads waiting, in the order they were made, taken by submission
/// `number`: the caller copies each ahead of the submission's lists and
/// retires the upload buffers of their own once they are on the queue. The
/// arenas they were cut from are used again once that submission has
/// finished.
pub(crate) fn owned_sends(number: u64) -> Vec<OwnedSend> {
    let _drain = OWNED_DRAIN_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (old_epoch, sends) = {
        let mut this_owned_sends = OWNED_SENDS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let old_epoch = OWNED_EPOCH.fetch_xor(1, Ordering::AcqRel);
        OWNED_WAITING.store(false, Ordering::Release);
        let sends = mem::take(&mut this_owned_sends.sends);
        for send in &sends {
            this_owned_sends.staging.taken(send.arena, number);
        }
        (old_epoch, sends)
    };
    owned_wait_in_flight(old_epoch);
    sends
}

/// The title released it; lists that still hold its copy keep it alive.
pub(crate) fn unregister(resource: usize, begin: u64) {
    let (removed, dropped_radix) = {
        let mut table = buffers_mut();
        let keep_taken = table.map().get(&(begin, resource)).is_some_and(|record| {
            record.taken
                && usize::try_from(begin)
                    .ok()
                    .zip(usize::try_from(record.end.saturating_sub(begin)).ok())
                    .is_some_and(|(s, length)| regions::in_taken(s, length))
        });
        if keep_taken {
            return;
        }
        // Another buffer or a window answers for its range from now on (told
        // under the lock).
        let (record, radix_shadow) = table.remove(&(begin, resource));
        if let Some(ref record) = record {
            stage::changed(begin, record.end);
        }
        (record, radix_shadow)
    };
    drop(dropped_radix);
    if let Some(record) = removed {
        let Entry { shadow, object, .. } = record;
        drop(object);
        if let Some(shadow) = shadow {
            crate::host::retire_release(shadow.len as usize, shadow);
        }
    }
}

/// Whether `buffer` is the copy of a title buffer that holds `address`. Makes
/// none.
pub(crate) fn copies(address: u64, buffer: &ID3D12Resource) -> bool {
    if gut_uma::existing_copy(address).is_some_and(|value| value.buffer == *buffer) {
        return true;
    }
    let epoch = RADIX.epoch();
    if let Some(ans) = RADIX_TLS.with_borrow_mut(|tls| {
        RADIX.any_copy_at_with_tls(tls, epoch, address, |s| s.buffer == *buffer)
    }) {
        return ans;
    }
    buffers()
        .map()
        .range(..=(address, usize::MAX))
        .rev()
        .any(|(_, e)| {
            e.end > address
                && e.shadow
                    .as_ref()
                    .is_some_and(|this_shadow| this_shadow.buffer == *buffer)
        })
}

/// The title buffer holding `address`, as (start, length), without making
/// its copy (diagnostics: which buffer a dropped program's root view names).
#[cfg(feature = "diagnostics")]
pub(crate) fn extent(address: u64) -> Option<(u64, u64)> {
    let finish = address.checked_add(1)?;
    let table = buffers();
    let mapping = table.map();
    let lookup_key = holding_radix(mapping, address, finish)?;
    let record = mapping.get(&lookup_key)?;
    Some((lookup_key.0, record.end - lookup_key.0))
}

/// The copy of the innermost title buffer holding `[address, address +
/// len)`, made on first use. A `len` of 0 or 1 is an ask without a length
/// (a root view: the caller reads on to the copy's end).
#[track_caller]
pub(crate) fn find(address: u64, length: u64) -> Option<Arc<Shadow>> {
    found(address, length).map(Found::shared)
}

/// Background-prefetch variant of [`find`] (`crate::bufahead`): resolves any
/// registered buffer or piece copy, but refuses to open a loose 4 MiB window
/// when that window falls in the null page or overlaps GPU-owned / taken memory.
#[track_caller]
pub(crate) fn find_ahead(address: u64, length: u64) -> Option<Arc<Shadow>> {
    found_inner(address, length, LooseAsk::Ahead).map(Found::shared)
}

/// Observe an existing bound copy without creating or promoting title memory (used by Mini-PIX).
pub(crate) fn peek_existing(address: u64, length: u64) -> Option<Arc<Shadow>> {
    let finish = address.checked_add(length.max(1))?;
    if pieces::holds(address, length) {
        return pieces::answer_found(address).map(Found::shared);
    }
    if let Some(duplicate) = gut_uma::existing_copy(address) {
        return Some(duplicate);
    }
    if let Some(duplicate) = kept_at(RADIX.epoch(), address, finish, |duplicate| {
        Arc::clone(duplicate)
    }) {
        return Some(duplicate);
    }
    let table = buffers();
    holding_entry_radix(table.map(), address, finish)?
        .1
        .shadow
        .clone()
}

/// [`find`], with the copy as the calling thread has it ([`Found`]): for an
/// ask that uses the copy and lets it go.
#[track_caller]
pub(crate) fn found(address: u64, length: u64) -> Option<Found> {
    found_inner(address, length, LooseAsk::Draw)
}

#[track_caller]
pub(crate) fn found_for_heap_pick(address: u64, length: u64) -> Option<Found> {
    found_inner(address, length, LooseAsk::HeapPick)
}

pub(crate) fn heap_pick_reaches_taken(address: u64, length: u64) -> bool {
    address
        .checked_add(length.max(1))
        .is_some_and(|finish| window_reaches_taken(address, finish, length))
}

fn window_reaches_taken(address: u64, finish: u64, length: u64) -> bool {
    let (begin, win_length) = window_of(address, finish, WINDOW);
    let (location, raw_bytes) = window_reach(address, finish, begin + win_length, length <= 1);
    regions::touches_taken(location as usize, raw_bytes as usize)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LooseAsk {
    Draw,
    Ahead,
    HeapPick,
}

#[track_caller]
fn found_inner(address: u64, length: u64, loose_ask: LooseAsk) -> Option<Found> {
    let finish = address.checked_add(length.max(1))?;
    // A piece's address (`crate::pieces`): its buffer's host copy object.
    if pieces::holds(address, length) {
        return pieces::answer_found(address);
    }
    if let Some(duplicate) = gut_uma::copy_for(address, length) {
        return Some(Found::Shared(duplicate));
    }
    // An address of the streaming allocator's arena reaching the card with
    // no piece: answered as any title memory, and counted with its asker.
    #[cfg(feature = "diagnostics")]
    if crate::pager::in_arena(address as usize, 1) {
        pieces::arena_asked(address, Location::caller());
    }
    // Single monotonic epoch load validates both TLS kept fed-heap answers
    // (`Rc<Arc<Shadow>>`, non-atomic) and the lock-free radix fast path.
    let epoch = RADIX.epoch();
    let mut stale_kept = false;
    if let Some(duplicate) = KEPT_ANSWERS.with_borrow(|(retained, _)| {
        for item in retained {
            if item.opened != epoch {
                stale_kept = true;
            } else if item.from <= address && address < item.until && finish <= item.end {
                return Some(Rc::clone(&item.copy));
            }
        }
        None
    }) {
        #[cfg(feature = "diagnostics")]
        KEPT_ASKS[0].fetch_add(1, Ordering::Relaxed);
        return Some(Found::Kept(duplicate));
    }
    // Not answered: the answers the table's change has ended go, with
    // their copies, whatever this ask finds.
    if stale_kept {
        KEPT_ANSWERS.with_borrow_mut(|(retained, _)| {
            retained.retain(|this_retained| this_retained.opened == epoch)
        });
    }
    // Lock-free 2-level 64 KiB direct radix lookup (`TOP_LEN = 256` x `65,536`
    // `AtomicU64` leaves, inline `SmallRuns` split fallback).
    match RADIX_TLS.with_borrow_mut(|tls| RADIX.lookup_with_tls(tls, epoch, address, finish)) {
        radix::FastLookup::Hit {
            copy: duplicate,
            has_object,
        } => {
            if has_object && let Some(object) = &duplicate.uploaded {
                if object.in_class() {
                    return Some(Found::Shared(duplicate));
                }
                // Buffer object left its class: replace its uploaded copy via slow path.
                return lookup(address, length, finish, loose_ask).map(Found::Shared);
            }
            note_small(&duplicate);
            Some(Found::Shared(duplicate))
        }
        radix::FastLookup::Miss { empty_granule } => {
            missed_fast(address, finish, length, empty_granule, loose_ask).map(Found::Shared)
        }
        radix::FastLookup::SlowPath => {
            lookup(address, length, finish, loose_ask).map(Found::Shared)
        }
    }
}

/// The first 64 KiB of the address space: never mapped on Windows (nor
/// under Wine), and no title memory on the console.
///
/// An ask for title memory there outside any buffer gets no copy, nor an
/// ask outside buffers whose window would begin there (`loose`): the caller
/// then does what it does for memory with no copy (a view is left null, a
/// vertex buffer unbound, an indexed draw dropped), and a root constant
/// buffer or shader resource view there is bound to a buffer of zeros
/// (`crate::draw`, [`zeros`]): what a null view reads. Such an ask would
/// otherwise make the 4 MiB window at 0, whose bytes are whatever the host
/// has from 0x10000 on (on Wine a thread's stack, read through its guard
/// page).
///
/// One run: the window at 0 refreshed 0.4-3.1 times a frame, each time all
/// 4 MiB from 0 (1.6-13 MB a frame, 1-45 ms): only a root shader
/// resource view brings a copy up to date from its address to the copy's
/// end (`crate::draw`'s `root_view`), so that is a root view at address 0.
/// The asks the diagnostics named were at 0 (lengths 0, 1, 32, 80, 96 and
/// 480), at 2 (480) and at 7 (48).
const NULL_PAGE: u64 = 0x1_0000;

/// Asks for a copy of memory in the first 64 KiB outside any buffer since
/// the start.
pub(crate) static NULL_ASKS: AtomicU64 = AtomicU64::new(0);

/// Whether `address` lies in the first 64 KiB, where nothing is mapped.
pub(crate) fn in_null_page(address: u64) -> bool {
    address < NULL_PAGE
}

/// A buffer of zeros of 64 KiB, made once, that nothing writes: what a
/// root view at a null address reads ([`NULL_PAGE`]). Its GPU address,
/// or `None` if it could not be made.
pub(crate) fn zeros() -> Option<u64> {
    static ZEROS: OnceLock<Option<(ID3D12Resource, u64)>> = OnceLock::new();
    ZEROS
        .get_or_init(|| {
            // A committed resource starts zeroed.
            let (buffer, _) = host()?.shared_buffer(Pool::Copies, NULL_PAGE)?;
            crate::host::name(&buffer, || "zeros for views at a null address".into());
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            Some((buffer, gpu))
        })
        .as_ref()
        .map(|or_initial| or_initial.1)
}

/// Diagnostics: asks in the first 64 KiB outside any buffer, by where in
/// our code they were made (`std::panic::Location` of the caller of
/// `find`; s1's backtraces had no symbols): the first of each
/// place said with its address and length, then every power of two.
#[cfg(feature = "diagnostics")]
fn say_null_ask(address: u64, len: u64, at: &'static Location<'static>) {
    static SAID: Mutex<Vec<(&'static Location<'static>, u64)>> = Mutex::new(Vec::new());
    let times = {
        let mut said = SAID.lock().unwrap_or_else(|error| error.into_inner());
        match said.iter_mut().find(|this_said| this_said.0 == at) {
            Some(this_said) => {
                this_said.1 += 1;
                this_said.1
            }
            None => {
                said.push((at, 1));
                1
            }
        }
    };
    if !times.is_power_of_two() {
        return;
    }
    tracing::warn!(
        address = format_args!("{address:#x}"),
        len,
        times,
        asked_at = %at,
        "host copy: of title memory asked for in the first 64 KiB, or outside buffers where its window would begin there, \
         none is made"
    );
}

/// The innermost title buffer holding `[address, end)` in a standalone
/// `BTreeMap` (unbounded reverse scan; matches [`RADIX`] semantics).
fn holding(buffers: &Buffers, address: u64, finish: u64) -> Option<(u64, usize)> {
    buffers
        .range(..=(address, usize::MAX))
        .rev()
        .find(|(_, e)| e.end >= finish)
        .map(|(k, _)| *k)
}

/// The innermost title buffer holding `[address, end)` resolved through
/// [`RADIX`] as the single source of truth while `BUFFERS` is locked, falling
/// back to an unbounded `BTreeMap` reverse scan only for `>= 1 TiB` or overflow.
fn holding_radix(buffers: &Buffers, address: u64, finish: u64) -> Option<(u64, usize)> {
    match RADIX.holding_locked(address, finish) {
        Ok(holder) => holder.map(|this_holder| this_holder.key),
        Err(()) => holding(buffers, address, finish),
    }
}

/// The outermost registered title buffer of the graphics heap that holds
/// the buffer `key`, as `[start, end)`: the heap's own title buffer (the
/// title's resource over its transient pool, frame heaps and pools), inside
/// which every other buffer of the heap lies. `None` if `key` is not in the
/// graphics heap.
fn heap_buffer(buffers: &Buffers, lookup_key: (u64, usize)) -> Option<(u64, u64)> {
    let finish = buffers.get(&lookup_key)?.end;
    if !regions::in_graphics_heap(lookup_key.0 as usize, finish as usize) {
        return None;
    }
    buffers
        .range(..=(lookup_key.0, usize::MAX))
        .filter(|(k, e)| e.end >= finish && regions::in_graphics_heap(k.0 as usize, e.end as usize))
        .map(|(k, e)| (k.0, e.end))
        .min_by_key(|&(begin, finish)| (begin, Reverse(finish)))
}

/// [`holding`], with the span of addresses whose asks ending at or below
/// the holder's end find the same holder while the table is as it is
/// ([`Kept`]): from the start of the first buffer at or below `address`, or
/// the furthest end of the buffers passed over if that is higher, up to the
/// start of the next buffer above `address`.
/// Single-descent lookup returning the entry reference, key, and `from` bound
/// directly from an unbounded `BTreeMap` walk. Call [`next_start_above`] lazily
/// only when populating the TLS `Kept` cache (`entry.object.is_none() && shadow.fed`).
fn holding_entry<'a>(
    buffers: &'a Buffers,
    address: u64,
    finish: u64,
) -> Option<((u64, usize), &'a Entry, u64)> {
    let mut none = None;
    let mut passed = 0;
    for (k, e) in buffers.range(..=(address, usize::MAX)).rev() {
        let or_insert = *none.get_or_insert(k.0);
        if e.end >= finish {
            return Some((*k, e, or_insert.max(passed)));
        }
        passed = passed.max(e.end);
    }
    None
}

/// [`holding_entry`] resolved through [`RADIX`] as the single source of truth
/// while `BUFFERS` is locked (unbounded `BTreeMap` fallback for `>= 1 TiB` or
/// overflow).
fn holding_entry_radix<'a>(
    buffers: &'a Buffers,
    address: u64,
    finish: u64,
) -> Option<((u64, usize), &'a Entry, u64)> {
    match RADIX.holding_locked(address, finish) {
        Ok(Some(holder)) => {
            let record = buffers.get(&holder.key)?;
            // `prev_start` ensures no entry starts in `(prev_start, until)`, and
            // `holder.min_from` (`>= g_start` and `>= end` of any passed-over run
            // overlapping granule `g`) ensures no higher-precedence entry holds any
            // ask starting in `[from, until)`.
            let previous_start = buffers
                .range(..=(address, usize::MAX))
                .next_back()
                .map_or(holder.key.0, |(k, _)| k.0);
            Some((holder.key, record, holder.min_from.max(previous_start)))
        }
        Ok(None) => None,
        Err(()) => holding_entry(buffers, address, finish),
    }
}

#[inline]
fn next_start_above(buffers: &Buffers, address: u64) -> u64 {
    buffers
        .range((Bound::Excluded((address, usize::MAX)), Bound::Unbounded))
        .next()
        .map_or(u64::MAX, |(k, _)| k.0)
}

#[cfg(test)]
fn holding_span(buffers: &Buffers, address: u64, finish: u64) -> Option<((u64, usize), u64, u64)> {
    let (k, _, origin) = holding_entry(buffers, address, finish)?;
    Some((k, origin, next_start_above(buffers, address)))
}

/// The bytes from `base` a buffer view described as `[base, base + width)`
/// is found by, the view's elements ending at `read_end`: `width`, or the
/// size of the buffer registered at `base` where the description pads it.
///
/// The title describes the placed views of its vertex and index buffers
/// with the buffer's count x stride rounded up to 16 B
/// (`desc_create_buffer_srv_r16_q` 0x1415E6C70, `desc_create_buffer_srv_raw_q`
/// 0x144EC5A70; `gbuf_create_resource` 0x14006DC20 sizes their API resource
/// so too), while their memory is count x stride, allocated on 16 B, and
/// such a buffer with no API resource is registered with count x stride
/// (`crate::bufobj`). The view's elements end inside count x stride; the 4
/// to 12 bytes past it are the allocation's alignment. Found by the padded
/// width, no registered buffer held the view and the lookup made a window
/// outside buffers over it. So when
/// no registered buffer holds `[base, base + width)`, `width` is the
/// longest buffer at `base` rounded up to 16 B and the view's elements end
/// inside that buffer, the view is that buffer's.
pub(crate) fn view_extent(base: u64, width: u64, read_end: u64) -> u64 {
    if width == 0 || !width.is_multiple_of(16) {
        return width;
    }
    let Some(finish) = base.checked_add(width) else {
        return width;
    };
    // (A kept answer: a registered buffer holds it.)
    let epoch = RADIX.epoch();
    if kept_at(epoch, base, finish, |_| ()).is_some() {
        return width;
    }
    match RADIX_TLS.with_borrow_mut(|tls| RADIX.check_held_with_tls(tls, epoch, base, finish)) {
        radix::FastViewExtent::Held => return width,
        #[cfg(not(feature = "diagnostics"))]
        radix::FastViewExtent::EmptyGranule => return width,
        #[cfg(feature = "diagnostics")]
        radix::FastViewExtent::EmptyGranule => {}
        radix::FastViewExtent::SlowPath => {}
    }
    let table = buffers();
    let mapping = table.map();
    if holding_radix(mapping, base, finish).is_some() {
        return width;
    }
    let Some((_, record)) = mapping
        .range((base, 0)..=(base, usize::MAX))
        .max_by_key(|(_, e)| e.end)
    else {
        return width;
    };
    let length = record.end - base;
    let padded = length.next_multiple_of(16) == width;
    let inside = read_end <= record.end;
    #[cfg(feature = "diagnostics")]
    {
        // Another buffer registered in the bytes the cut leaves out: they
        // would not be the allocation's alignment (must be 0).
        let tail_held = mapping.range((record.end, 0)..(finish, 0)).next().is_some();
        let chain = record
            .object
            .as_ref()
            .map(|this_object| this_object.chain());
        drop(table);
        padded::seen(base, length, width, padded, inside, tail_held, chain);
    }
    if padded && inside { length } else { width }
}

/// Diagnostics of [`view_extent`] and of the windows outside buffers in the
/// two heaps.
#[cfg(feature = "diagnostics")]
mod padded {
    use crate::writers;
    use std::array;
    use std::cmp::Reverse;
    use std::collections::{HashMap, HashSet};
    use std::mem;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::writers::DEPTH;

    /// Views found by their buffer cut to its size, by the bytes cut
    /// (1 to 15); left to the padded width: not the buffer rounded up to
    /// 16 B, the view's elements past the buffer's end; cut with another
    /// buffer registered in the bytes left out; windows outside buffers
    /// made for asks in the two heaps.
    const CUT: usize = 0;
    const NOT_PADDED: usize = 16;
    const READ_PAST: usize = 17;
    const TAIL_HELD: usize = 18;
    const WINDOWS: usize = 19;
    const N: usize = 20;
    static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
    /// The counts at the last report.
    static LAST: Mutex<[u64; N]> = Mutex::new([0; N]);

    /// Per creation chain of the buffer cut to (none: a buffer of the
    /// API's): views cut, distinct buffers, the most bytes cut.
    #[derive(Default)]
    struct Site {
        views: u64,
        buffers: u64,
        most: u64,
    }
    type Sites = HashMap<[u64; DEPTH], Site>;
    static SITES: Mutex<Option<Sites>> = Mutex::new(None);
    /// The buffers (start, bytes) cut to so far, at most [`BUFFERS_MOST`].
    static CUT_TO: Mutex<Option<HashSet<(u64, u64)>>> = Mutex::new(None);
    const BUFFERS_MOST: usize = 1 << 16;

    pub(super) fn seen(
        base: u64,
        length: u64,
        width: u64,
        padded: bool,
        inside: bool,
        tail_held: bool,
        chain: Option<[u64; DEPTH]>,
    ) {
        let add = |number: usize| COUNTS[number].fetch_add(1, Relaxed);
        if !padded {
            add(NOT_PADDED);
            return;
        }
        if !inside {
            add(READ_PAST);
            return;
        }
        let cut = width - length;
        add(CUT + cut as usize);
        if tail_held {
            add(TAIL_HELD);
        }
        let updated = {
            let mut cut_to = CUT_TO.lock().unwrap_or_else(|error| error.into_inner());
            let or_insert_with = cut_to.get_or_insert_with(HashSet::new);
            or_insert_with.len() < BUFFERS_MOST && or_insert_with.insert((base, length))
        };
        let mut sites = SITES.lock().unwrap_or_else(|error| error.into_inner());
        let site = sites
            .get_or_insert_with(HashMap::new)
            .entry(chain.unwrap_or([0; DEPTH]))
            .or_default();
        site.views += 1;
        site.buffers += u64::from(updated);
        site.most = site.most.max(cut);
    }

    /// A window outside buffers was made for an ask in the two heaps.
    pub(super) fn window_made() {
        COUNTS[WINDOWS].fetch_add(1, Relaxed);
    }

    pub(super) fn report(frames: f64) {
        let now: [u64; N] = array::from_fn(|i| COUNTS[i].load(Relaxed));
        let latest = mem::replace(
            &mut *LAST.lock().unwrap_or_else(|error| error.into_inner()),
            now,
        );
        let per = |number: usize| (now[number] - latest[number]) as f64 / frames.max(1.0);
        let cut_now: u64 = now[CUT..CUT + 16].iter().sum();
        let cut_last: u64 = latest[CUT..CUT + 16].iter().sum();
        let by_bytes: Vec<String> = (1..16)
            .filter(|&index| now[CUT + index] > 0)
            .map(|index| format!("{index} B {}", now[CUT + index]))
            .collect();
        let sites: Vec<String> = {
            let sites = SITES.lock().unwrap_or_else(|error| error.into_inner());
            let mut table_rows: Vec<(&[u64; DEPTH], &Site)> = sites.iter().flatten().collect();
            table_rows.sort_by_key(|table_row| Reverse(table_row.1.views));
            table_rows
                .iter()
                .take(12)
                .map(|(chain, s)| {
                    let by = if chain.iter().all(|&this_chain| this_chain == 0) {
                        "a buffer of the API's".to_owned()
                    } else {
                        writers::chain_text(chain)
                    };
                    format!(
                        "{} views, {} buffers, up to {} B cut: {by}",
                        s.views, s.buffers, s.most
                    )
                })
                .collect()
        };
        let (alive, alive_bytes) = super::windows_in_heaps();
        tracing::debug!(
            "  buffer views whose description pads their buffer (the width rounded up to 16 B past it), per frame: \
             found by the buffer cut to its size {:.1} ({cut_now} since the start; by the bytes cut: {}); left to the \
             padded width: not the buffer's size rounded up to 16 B {:.1} ({} since the start), elements past the \
             buffer's end {:.1} ({} since the start); cut with another buffer registered in the bytes left out (must \
             be 0) {} since the start; by the creation of the buffer cut to, since the start: {}. Windows outside \
             buffers for asks in the two heaps: made {:.2} a frame ({} since the start), alive {alive} ({:.1} MB)",
            (cut_now - cut_last) as f64 / frames.max(1.0),
            if by_bytes.is_empty() {
                "none".to_owned()
            } else {
                by_bytes.join(", ")
            },
            per(NOT_PADDED),
            now[NOT_PADDED],
            per(READ_PAST),
            now[READ_PAST],
            now[TAIL_HELD],
            if sites.is_empty() {
                "none".to_owned()
            } else {
                sites.join("; ")
            },
            per(WINDOWS),
            now[WINDOWS],
            alive_bytes as f64 / 1e6,
        );
    }
}

/// Diagnostics: the frame line of [`view_extent`] and of the windows
/// outside buffers in the two heaps.
#[cfg(feature = "diagnostics")]
pub(crate) fn padded_report(frames: f64) {
    padded::report(frames);
}

/// Diagnostics: the windows outside buffers alive whose lowest ask lies in
/// the two heaps, and their bytes.
#[cfg(feature = "diagnostics")]
fn windows_in_heaps() -> (u64, u64) {
    let loose = LOOSE.lock().unwrap_or_else(|error| error.into_inner());
    loose
        .values()
        .filter(|item| bufobj::counts_miss(item.asked[0].load(Ordering::Relaxed) as usize))
        .fold((0, 0), |(n, raw_bytes), s| (n + 1, raw_bytes + s.len))
}

/// Small copies asked for this frame, by placement ([`SMALL`]).
fn note_small(shadow: &Shadow) {
    if shadow.card.is_some() {
        crate::host::note_used(&shadow.used);
    }
    if !shadow.owned && !shadow.mapped && shadow.len.next_multiple_of(1 << 16) < CARD_LEAST {
        // Read first: most asks find it noted (a store each time made
        // every binding thread write the copy's line).
        let frame = frame::current();
        if shadow.seen.load(Ordering::Relaxed) != frame
            && shadow.seen.swap(frame, Ordering::Relaxed) != frame
        {
            SMALL[if shadow.card.is_some() { 1 } else { 2 }].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// How [`lookup`] makes a title buffer's copy: decided under the table's
/// read lock, made with no lock held.
enum Plan {
    /// A buffer object in its class (`crate::bufobj`): its copy
    /// ([`Shadow::uploaded_copy`]), to which title memory's bytes go up
    /// ahead of the next submission.
    Uploaded(Arc<Object>),
    /// Memory the GPU owns (`crate::regions::owned`): a copy in the card's
    /// memory and nothing else ([`Shadow::owned_copy`]).
    Owned,
    /// The title's graphics heap while it is fed (`crate::heapfeed`): the
    /// fed heap's copy, which the heap's title buffer `[.0, .1)` is made
    /// and filled as if it is not yet ([`fed_for`]).
    Fed(u64, u64),
    /// Any other title memory: a copy of its own ([`mirrored`]).
    Mirrored,
}

/// What [`lookup`] read of a table entry when it decided its [`Plan`]:
/// the copy made is stored only in an entry that is still so.
struct Seen {
    end: u64,
    taken: bool,
    object: Option<Arc<Object>>,
    in_class: bool,
}

impl Seen {
    fn of(record: &Entry) -> Seen {
        Seen {
            end: record.end,
            taken: record.taken,
            object: record.object.clone(),
            in_class: record
                .object
                .as_ref()
                .is_some_and(|this_object| this_object.in_class()),
        }
    }

    fn holds(&self, record: &Entry) -> bool {
        record.end == self.end
            && record.taken == self.taken
            && match (&record.object, &self.object) {
                (None, None) => true,
                (Some(current_time), Some(then)) => {
                    Arc::ptr_eq(current_time, then) && current_time.in_class() == self.in_class
                }
                _ => false,
            }
    }
}

/// Copies [`lookup`] made and let go because another thread stored one
/// first, or the entry changed meanwhile (diagnostics builds, for
/// [`kept_report`]).
#[cfg(feature = "diagnostics")]
static LOST: AtomicU64 = AtomicU64::new(0);

/// [`found`] by the table of title buffers.
///
/// The table's lock protects the table; the host's calls that make a copy
/// are made with no lock of the table held, since every recording thread's
/// find waits for its write lock. So an ask that finds no copy decides what
/// to make under the read lock ([`Plan`], [`Seen`]), makes it with no lock
/// held, and stores it under the write lock with the entry looked up again:
/// if the buffer that holds the ask, its end or its class changed
/// meanwhile, it starts over; if another thread stored a usable copy
/// first, that one is the answer. A copy made and not stored is dropped
/// with the table let go; no submission named it, so it is not retired.
/// What its making counted (the host's account of its memory, the copies
/// alive, the bytes of copies in the card's memory, the small copies) its
/// drop takes back (`impl Drop for Shadow`).
#[track_caller]
fn lookup(address: u64, length: u64, finish: u64, loose_ask: LooseAsk) -> Option<Arc<Shadow>> {
    // Upload memory made for a copy's first upload ([`first_sends`]),
    // carried to the next try. Declared before the table's guards: what is
    // left of it is dropped after they are let go.
    let mut upload: Option<Made> = None;
    let mut retry_staged = false;
    'ask: loop {
        // Most asks find the buffer's copy made and its class as it was:
        // under the read lock, which all recording threads share. Else what
        // to make is decided there.
        let (lookup_key, visited, plan, direct) = {
            let table = buffers();
            let mapping = table.map();
            let Some((lookup_key, record, origin)) = holding_entry_radix(mapping, address, finish)
            else {
                return missed(table, address, finish, length, loose_ask);
            };
            if let Some(shadow) = &record.shadow {
                // The fed heap, which is no buffer object's: its copy stands
                // until the table is opened, and the thread keeps the answer
                // (under the read lock: the count is the table's as read).
                if record.object.is_none() && shadow.fed {
                    let until = next_start_above(mapping, address);
                    #[cfg(feature = "diagnostics")]
                    KEPT_ASKS[1].fetch_add(1, Ordering::Relaxed);
                    keep(Kept {
                        opened: RADIX.epoch(),
                        from: origin,
                        until,
                        end: record.end,
                        copy: Rc::new(shadow.clone()),
                    });
                }
                match &record.object {
                    // A buffer object in its class: its copy as made.
                    Some(object) if object.in_class() => return Some(shadow.clone()),
                    // One that left its class: once its uploaded copy is
                    // replaced (below), the mirrored copy.
                    Some(_) if shadow.uploaded.is_some() => {}
                    _ => {
                        note_small(shadow);
                        return Some(shadow.clone());
                    }
                }
            }
            let raw_bytes = record.end - lookup_key.0;
            let chosen_plan = match &record.object {
                // A buffer object in its class: its copy is made at its first
                // use, and title memory's bytes go up to it ahead of the next
                // submission. Once it has left the class: its copy goes (the
                // lists and views holding it keep it) and another is made as
                // for any title buffer.
                Some(object) if object.in_class() => Plan::Uploaded(object.clone()),
                _ if regions::owned(lookup_key.0 as usize, raw_bytes as usize) => Plan::Owned,
                // The title's graphics heap, whatever the size: fed in the
                // card's memory, another title buffer inside it sharing its
                // copy. While the card buffer is not yet made, the heap's own
                // title buffer is what is fed, whichever buffer of the heap is
                // asked for first ([`heap_buffer`]).
                _ if regions::in_graphics_heap(
                    lookup_key.0 as usize,
                    (lookup_key.0 + raw_bytes) as usize,
                ) && heapfeed::feeding(lookup_key.0, raw_bytes) =>
                {
                    let heap = if heapfeed::on() && !heapfeed::made() {
                        heap_buffer(mapping, lookup_key)
                    } else {
                        None
                    };
                    let (origin, destination) =
                        heap.unwrap_or((lookup_key.0, lookup_key.0 + raw_bytes));
                    Plan::Fed(origin, destination)
                }
                _ => Plan::Mirrored,
            };
            let direct =
                !retry_staged && first_fill::planned(&table, lookup_key, record.end, &chosen_plan);
            (lookup_key, Seen::of(record), chosen_plan, direct)
        };
        let raw_bytes = visited.end - lookup_key.0;
        // `VELO_ONE_MAKER`: deduplicate concurrent copy creation for the same
        // buffer across recording threads (`Plan::Fed` has its own lock).
        let _maker = if matches!(plan, Plan::Fed(..)) {
            None
        } else {
            let object = visited
                .object
                .as_ref()
                .map_or(0, |this_object| Arc::as_ptr(this_object) as usize);
            match copyslab::turn(lookup_key.0, visited.end, object, visited.in_class) {
                Turn::Make(lock_guard) => lock_guard,
                Turn::Waited => continue 'ask,
            }
        };
        // Made with no lock held.
        bufahead::creating();
        let mut fill = None;
        let duplicate = match plan {
            Plan::Uploaded(object) => {
                let (shadow, first) = Shadow::uploaded_copy(object, direct)?;
                fill = first;
                Arc::new(shadow)
            }
            Plan::Owned => Arc::new(Shadow::owned_copy(lookup_key.0, raw_bytes, false)?),
            Plan::Fed(origin, destination) => {
                match fed_for(lookup_key.0, raw_bytes, origin, destination) {
                    Some(fed) => fed,
                    None => Arc::new(mirrored(lookup_key.0, raw_bytes)?),
                }
            }
            Plan::Mirrored => Arc::new(mirrored(lookup_key.0, raw_bytes)?),
        };
        // Register carded copies before publishing `entry.shadow` so concurrent
        // `card_dirty` sweeps cannot miss dirty ranges written right after `drop(table)`.
        if duplicate.card.is_some() {
            note_carded_in(&CARDED, &duplicate);
        }
        // Whether no upload memory could be made for its first upload: it
        // is stored without one.
        let mut no_memory = false;
        // Stored under the write lock, the entry found again.
        loop {
            let mut table = buffers_mut();
            let check = match holding_radix(table.map(), address, finish) {
                Some(k) if k == lookup_key => table
                    .map()
                    .get(&lookup_key)
                    .filter(|item| visited.holds(item))
                    .map(|item| (item.end, item.taken, item.upload, item.shadow.clone())),
                _ => None,
            };
            let Some((entry_end, entry_taken, entry_upload, existing_shadow)) = check else {
                drop(table);
                lost(duplicate);
                continue 'ask;
            };
            // An uploaded copy of a buffer object that left its class is
            // replaced; any other copy another thread stored is the answer.
            let stale = !visited.in_class
                && existing_shadow
                    .as_ref()
                    .is_some_and(|this_existing_shadow| this_existing_shadow.uploaded.is_some());
            if !stale && let Some(shadow) = existing_shadow {
                drop(table);
                lost(duplicate);
                note_small(&shadow);
                return Some(shadow);
            }
            // A taken buffer whose title memory holds bytes the CPU wrote
            // (read here: a close may have said so since the plan) and a
            // buffer object: their bytes go up once, ahead of the next
            // submission, queued before another thread can find the copy
            // ([`first_sends`]).
            let first =
                duplicate.uploaded.is_some() || (entry_taken && entry_upload && duplicate.taken);
            if fill.is_some()
                && (entry_taken
                    || !first_fill::still_exclusive(&table, lookup_key, entry_end, &duplicate))
            {
                drop(table);
                lost(duplicate);
                retry_staged = true;
                continue 'ask;
            }
            let order = fill.as_ref().map(|_| {
                duplicate
                    .bufobj_upload_lock
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
            });
            let producer = fill.take().map(|fill| {
                let sends = OWNED_SENDS
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                (fill, first_fill::Producer::begin(&sends))
            });
            let sends = if first && producer.is_none() && !no_memory {
                match first_sends(duplicate.len, &mut upload) {
                    Ok(sends) => Some(sends),
                    Err(error) => {
                        // Nothing stored: both locks let go while it is made.
                        drop(table);
                        drop(upload.take());
                        match error.make() {
                            Some(created) => upload = Some(created),
                            None => no_memory = true,
                        }
                        continue;
                    }
                }
            } else {
                None
            };
            if let Some(object) = &duplicate.uploaded {
                object.first_use();
            }
            if let Some(rb) = &duplicate.readback {
                rb.copy_made(&duplicate);
            }
            if first && duplicate.uploaded.is_none() {
                table.clear_upload(&lookup_key);
            }
            let (old_entry, old_radix, trimmed) = table.set_shadow(lookup_key, duplicate.clone());
            let previous = if stale { old_entry } else { None };
            if previous.is_some() {
                stage::changed(lookup_key.0, entry_end);
            }
            drop(table);
            drop(old_radix);
            if trimmed != 0 {
                trim::made_again(Kind::Shadow, trimmed);
            }
            match (producer, sends) {
                (Some((fill, ticket)), _) => first_fill::direct_first(&duplicate, fill, ticket),
                (None, Some((sends, piece))) => {
                    owned_upload_held(sends, piece, &duplicate, Upload::First);
                    if (direct || retry_staged) && duplicate.uploaded.is_some() {
                        directslab::first_fill_fallback();
                    }
                }
                (None, None) if first => no_upload(&duplicate),
                (None, None) => {}
            }
            drop(order);
            if let Some(previous) = previous {
                crate::host::retire_release(previous.len as usize, previous);
            }
            note_small(&duplicate);
            return Some(duplicate);
        }
    }
}

/// A copy [`lookup`] made and did not store, let go with no lock of the
/// table held (counted, diagnostics builds). The fed heap's copy is not
/// lost: the feed holds it.
fn lost(duplicate: Arc<Shadow>) {
    #[cfg(feature = "diagnostics")]
    if !duplicate.fed {
        LOST.fetch_add(1, Ordering::Relaxed);
    }
    drop(duplicate);
}

/// The fed heap's copy for the title buffer `[start, start + len)` of the
/// graphics heap, made and filled if it is not yet (`crate::heapfeed`
/// [`fill`](crate::heapfeed::fill)) as the copy of the heap's title buffer
/// `[from, to)`. `None` where the heap is not fed, or the card buffer is
/// made and does not hold the buffer: the buffer then has a copy of its own.
///
/// Made with no lock of the table held, under a lock of its own: it is made
/// once a run, and two threads would each make a card buffer of the heap's
/// size and the upload memory of its first fill.
fn fed_for(begin: u64, length: u64, origin: u64, destination: u64) -> Option<Arc<Shadow>> {
    static MAKING: Mutex<()> = Mutex::new(());
    let making = MAKING.lock().unwrap_or_else(|error| error.into_inner());
    if !heapfeed::feeding(begin, length) {
        return None;
    }
    if let Some(fed) = heapfeed::holding(begin, length) {
        return Some(fed);
    }
    if heapfeed::made() {
        heapfeed::beside(begin, length);
        return None;
    }
    let fed = Shadow::fed_copy(origin, destination - origin).map(Arc::new);
    if let Some(fed) = &fed
        && heapfeed::fill(fed)
    {
        return Some(fed.clone());
    }
    let filled = heapfeed::holding(begin, length);
    if filled.is_none() {
        heapfeed::refused(
            begin,
            length,
            "its card buffer, or upload memory for its first fill, could not be made",
        );
    }
    // What was made and not filled goes with the lock let go.
    drop(making);
    drop(fed);
    filled
}

/// A mirrored copy of the title buffer `[start, start + len)`: a buffer in
/// the PC's memory of its size on 64 KiB (views ending in the buffer's last
/// 256 bytes fit; shaders write some buffers, so not upload memory), and,
/// for a big one with `cards`, a buffer in the card's memory that shaders
/// see, the one in the PC's memory then the CPU's side ([`card_for`]).
fn mirrored(start: u64, len: u64) -> Option<Shadow> {
    let size = len.next_multiple_of(1 << 16);
    if size < CARD_LEAST
        && let Some(slab) = copyslab::take(size)
    {
        return Some(slab_copy(start, len, slab));
    }
    let (buffer, payload) = host()?.shared_buffer(Pool::Copies, size)?;
    crate::host::name(&buffer, || format!("title buffer {start:#x}+{len:#x}"));
    let (buffer, card) = match card_for(size) {
        Some(on_card) => {
            crate::host::name(&on_card, || {
                format!("title buffer {start:#x}+{len:#x} on the card")
            });
            tracing::debug!(
                start = format_args!("{start:#x}"),
                len,
                "host copy: a buffer's is in the card's memory"
            );
            let card = Card {
                staging: buffer,
                before: Mutex::default(),
                dirty: Mutex::default(),
                has_dirty: AtomicBool::new(false),
                sent: Mutex::default(),
                has_sent: AtomicBool::new(false),
                size,
            };
            (on_card, Some(card))
        }
        None => (buffer, None),
    };
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    if len >= 16 << 20 {
        tracing::debug!(
            start = format_args!("{start:#x}"),
            len,
            "host copy: a large buffer's made"
        );
    } else {
        tracing::trace!(
            start = format_args!("{start:#x}"),
            len,
            "host copy: a buffer's made"
        );
    }
    let mut shadow = Shadow::new(buffer, payload, gpu, start, len);
    // A small one in the PC's memory alone: counted alive until its drop.
    if card.is_none() && size < CARD_LEAST {
        SMALL[0].fetch_add(1, Ordering::Relaxed);
    }
    shadow.card = card;
    Some(shadow)
}

fn slab_copy(begin: u64, length: u64, slab: Slab) -> Shadow {
    let buffer = slab.resource().clone();
    let payload = slab.data();
    crate::host::name(&buffer, || {
        format!("title buffer {begin:#x}+{length:#x} (slab)")
    });
    // SAFETY: a live placed buffer from our standing slab heap.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, payload, gpu, begin, length);
    SMALL[0].fetch_add(1, Ordering::Relaxed);
    shadow.slab = Some(slab);
    shadow
}

/// An ask that no registered title buffer holds (`table`, the table as the
/// lookup read it, is let go first): no copy in the first 64 KiB, else the
/// window outside buffers ([`loose`]).
#[track_caller]
fn missed(
    table: RwLockReadGuard<'static, BufferTable>,
    address: u64,
    finish: u64,
    length: u64,
    loose_ask: LooseAsk,
) -> Option<Arc<Shadow>> {
    // The miss count (`crate::bufobj`): an ask in the two heaps that
    // finds no registered object, and whether it begins inside a
    // registered buffer and ends beyond it.
    #[cfg(feature = "diagnostics")]
    let crossing =
        (loose_ask != LooseAsk::Ahead && bufobj::counts_miss(address as usize)).then(|| {
            address
                .checked_add(1)
                .is_some_and(|one_end| holding_radix(table.map(), address, one_end).is_some())
        });
    drop(table);
    #[cfg(feature = "diagnostics")]
    return missed_finish(address, finish, length, loose_ask, crossing);
    #[cfg(not(feature = "diagnostics"))]
    missed_finish(address, finish, length, loose_ask)
}

/// Lock-free miss path from [`RADIX`]: avoids taking `BUFFERS.read()` on
/// guaranteed empty/unmatched granules.
#[track_caller]
fn missed_fast(
    address: u64,
    finish: u64,
    length: u64,
    empty_granule: bool,
    loose_ask: LooseAsk,
) -> Option<Arc<Shadow>> {
    #[cfg(feature = "diagnostics")]
    let crossing =
        (loose_ask != LooseAsk::Ahead && bufobj::counts_miss(address as usize)).then(|| {
            if empty_granule {
                false
            } else {
                address.checked_add(1).is_some_and(|one_end| {
                    holding_radix(buffers().map(), address, one_end).is_some()
                })
            }
        });
    #[cfg(not(feature = "diagnostics"))]
    let _ = empty_granule;
    #[cfg(feature = "diagnostics")]
    return missed_finish(address, finish, length, loose_ask, crossing);
    #[cfg(not(feature = "diagnostics"))]
    missed_finish(address, finish, length, loose_ask)
}

#[track_caller]
fn missed_finish(
    address: u64,
    finish: u64,
    length: u64,
    loose_ask: LooseAsk,
    #[cfg(feature = "diagnostics")] crossing: Option<bool>,
) -> Option<Arc<Shadow>> {
    // An ask in the first 64 KiB, which nothing maps (one run: a window
    // at 0 refreshed 2.2 times a frame, 15 ms, reaching a thread's
    // stack at 0x10000; a refresh of 0x0+0x20).
    if address < NULL_PAGE {
        if loose_ask != LooseAsk::Ahead {
            #[cfg(feature = "diagnostics")]
            say_null_ask(address, length, Location::caller());
            NULL_ASKS.fetch_add(1, Ordering::Relaxed);
        }
        return None;
    }
    match loose_ask {
        LooseAsk::Draw => {}
        LooseAsk::Ahead => {
            let (begin, win_length) = window_of(address, finish, WINDOW);
            if begin < NULL_PAGE
                || regions::owned(begin as usize, win_length as usize)
                || regions::touches_taken(begin as usize, win_length as usize)
            {
                return None;
            }
        }
        LooseAsk::HeapPick => {
            if window_reaches_taken(address, finish, length) {
                return None;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    if let Some(crossing) = crossing {
        use crate::bufobj::Miss;
        let subject = if crossing {
            Miss::Crossing
        } else {
            Miss::Unknown
        };
        bufobj::missed(
            address as usize,
            (finish - address) as usize,
            Location::caller(),
            subject,
        );
    }
    loose(address, finish, length <= 1)
}

/// Titles also use memory outside any buffer object as GPU memory (
/// the title's interface vertices, from its own allocator). Such memory
/// gets copies of the aligned windows it touches.
/// A window nothing names any more is let go ([`let_go_idle`]).
/// shortcut: a window is 4 MiB however little of it is read (the memory
/// line says how much was ever asked for, and how much was ever copied):
/// 803 windows held 3.3 GB in one run's gameplay, and all that was ever
/// asked for in them lay within 1.6 GB; of one run's 3,236 MB of windows,
/// 1,988 MB were ever copied, and 513 of its 782 windows (2,052 MB) were
/// asked for without a length, a root view that reads from its address to
/// the window's end. Cut on a 256 KiB grid, windows of draws that
/// bound different ranges of the same memory each copied their range: 350
/// MB copied per frame against 120 MB, 7,087 write-watch askings against
/// 2,600, and 5,263 windows (4.5 GB) let go in two minutes against 393 in
/// a whole run.
const WINDOW: u64 = 4 << 20;

/// The window (start, bytes) of title memory for an ask of `[address,
/// end)` on a grid of `grid` bytes.
fn window_of(address: u64, finish: u64, grid: u64) -> (u64, u64) {
    let begin = address & !(grid - 1);
    (begin, finish.next_multiple_of(grid) - begin)
}

/// For the memory line: the bytes of title memory the windows alive lie
/// over (each byte once), beside the windows' own bytes in
/// [`memory`]: the difference is memory that is in more than one window,
/// which is copied once for each.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_cover() -> u64 {
    let loose = LOOSE.lock().unwrap_or_else(|error| error.into_inner());
    cover(loose.keys().copied())
}

/// The bytes `windows` (start, bytes; in order of start) lie over, each
/// byte once.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn cover(windows: impl Iterator<Item = (u64, u64)>) -> u64 {
    let (mut covered, mut reached) = (0, 0);
    for (begin, raw_bytes) in windows {
        let finish = begin + raw_bytes;
        if finish > reached {
            covered += finish - begin.max(reached);
            reached = finish;
        }
    }
    covered
}

/// Copies of title memory outside buffers, by (start, length).
static LOOSE: Mutex<BTreeMap<(u64, u64), Arc<Shadow>>> = Mutex::new(BTreeMap::new());

/// The title memory an ask through a window reads, as (address, bytes):
/// its own range `[address, end)`, or, for an ask without a length (a root
/// view, which reads on to its copy's end), from its address to the
/// window's end.
fn window_reach(address: u64, finish: u64, window_end: u64, unsized_ask: bool) -> (u64, u64) {
    let until = if unsized_ask { window_end } else { finish };
    (address, until.max(address.saturating_add(1)) - address)
}

#[track_caller]
fn loose(address: u64, finish: u64, unsized_ask: bool) -> Option<Arc<Shadow>> {
    let (start, len) = window_of(address, finish, WINDOW);
    // A window that would begin in the first 64 KiB, for an ask above it
    // ([`NULL_PAGE`]): none either. One run refused every ask below
    // 0x10000 and still had the window at 0 (1.3 refreshes a frame, 5.6 MB,
    // 4.6 ms): an ask at 0x10000 or a little above, outside every buffer,
    // makes the 4 MiB window from 0 all the same. Such asks come from the
    // directory of title memory by address (`crate::memory`), which makes
    // a copy for a 64 KiB page a shader reached by a raw address (the
    // structure builder's stages reached page 0x10000) and asks for the page's start
    // without a length; on Wine 0x10000 holds a thread's stack ("a copy of
    // title memory spans a guard page ... copy=0x0+0x400000 region=0x11000").
    if start < NULL_PAGE {
        #[cfg(feature = "diagnostics")]
        say_null_ask(address, finish - address, Location::caller());
        NULL_ASKS.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // Under the lock, with the handing out: see `let_go_idle`.
    let note = |shadow: &Shadow| {
        crate::host::note_used(&shadow.used);
        shadow.asked[0].fetch_min(address, Ordering::Relaxed);
        shadow.asked[1].fetch_max(finish, Ordering::Relaxed);
        if unsized_ask {
            shadow.unsized_asks.fetch_add(1, Ordering::Relaxed);
        }
    };
    {
        let mapping = LOOSE.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(shadow) = mapping.get(&(start, len)) {
            // Every ask is checked here as when a window is made: a buffer
            // taken since the window was made may lie in its reach (an ask
            // without a length reads on to the window's end; a sized ask may
            // start below the buffer and run into it).
            let (location, raw_bytes) = window_reach(address, finish, start + len, unsized_ask);
            if regions::touches_taken(location as usize, raw_bytes as usize) {
                regions::ask_reaches_taken(
                    address as usize,
                    raw_bytes as usize,
                    start as usize,
                    len as usize,
                    Location::caller(),
                );
            }
            note(shadow);
            return Some(shadow.clone());
        }
    }
    // Perform D3D12 buffer creation outside `LOOSE` so concurrent recording
    // threads doing window lookups never stall behind kernel allocations (#100).
    let option = if regions::owned(start as usize, len as usize) {
        // Memory the GPU owns: a window of its own in the card's memory, kept
        // for the run. Outside buffers there it shows bytes no buffer's copy
        // shares (said once: no such ask is expected, the title's pool holds
        // buffer and texture objects only).
        regions::refused(
            crate::regions::Refused::Window,
            address as usize,
            (finish - address) as usize,
        );
        Arc::new(Shadow::owned_copy(start, len, true)?)
    } else {
        // Partly over a taken buffer (`crate::wcheap`): mirrored as any window,
        // its bytes there title memory's (counted). That is wrong only for an
        // ask that reads them: an ask inside a buffer gets the buffer's copy
        // (`lookup`), and a view through the window reads its own range alone,
        // so only an ask whose reach meets the taken buffer is said as an error.
        if regions::touches_taken(start as usize, len as usize) {
            regions::window_over_taken(
                address as usize,
                (finish - address) as usize,
                start as usize,
                len as usize,
                Location::caller(),
            );
            let (location, raw_bytes) = window_reach(address, finish, start + len, unsized_ask);
            if regions::touches_taken(location as usize, raw_bytes as usize) {
                regions::ask_reaches_taken(
                    address as usize,
                    raw_bytes as usize,
                    start as usize,
                    len as usize,
                    Location::caller(),
                );
            }
        }
        // Mapped in the card's memory, with room (`WINDOW_MAPPED_MOST`).
        bufahead::creating();
        let mapped = window_mapped_for(len);
        let is_mapped = mapped.is_some();
        let (buffer, payload) = match mapped {
            Some(created) => created,
            None => host()?.shared_buffer(Pool::Copies, len)?,
        };
        crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x}"));
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        tracing::trace!(
            start = format_args!("{start:#x}"),
            len,
            "host copy: of loose memory, made"
        );
        #[cfg(feature = "diagnostics")]
        if bufobj::counts_miss(address as usize) {
            padded::window_made();
        }
        let mut shadow = Shadow::new(buffer, payload, gpu, start, len);
        shadow.window = true;
        shadow.mapped = is_mapped;
        Arc::new(shadow)
    };
    let (winner, redundant) = {
        let mut mapping = LOOSE.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(existing) = mapping.get(&(start, len)) {
            note(existing);
            (existing.clone(), Some(option))
        } else {
            note(&option);
            mapping.insert((start, len), option.clone());
            stage::changed(start, start + len);
            (option, None)
        }
    };
    // Drop any losing race allocation outside `LOOSE`; `Shadow::drop` refunds
    // `LIVE`/`MAPPED`/`OWNED_LIVE` and no submission ever named it.
    drop(redundant);
    Some(winner)
}

const REPORT_LOCK_TRIES: usize = 64;

fn try_read_for_report<T>(lock: &RwLock<T>) -> Option<RwLockReadGuard<'_, T>> {
    for _ in 0..REPORT_LOCK_TRIES {
        match lock.try_read() {
            Ok(lock_guard) => return Some(lock_guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => thread::yield_now(),
        }
    }
    None
}

fn try_lock_for_report<T>(lock: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    for _ in 0..REPORT_LOCK_TRIES {
        match lock.try_lock() {
            Ok(lock_guard) => return Some(lock_guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => thread::yield_now(),
        }
    }
    None
}

/// For device-removed reports: the copy of title memory whose host range
/// starts closest below host GPU address `va`, and where `va` is in it.
pub(crate) fn near(va: u64) -> String {
    let Some(buffers) = try_read_for_report(&BUFFERS) else {
        return "; title memory copies unavailable (buffers held by another thread)".into();
    };
    let mut everything: Vec<(u64, u64, u64)> = buffers
        .map()
        .values()
        .filter_map(|item| {
            item.shadow
                .as_deref()
                .map(|this_shadow| (this_shadow.gpu, this_shadow.start, this_shadow.len))
        })
        .collect();
    drop(buffers);
    let Some(loose) = try_lock_for_report(&LOOSE) else {
        return "; title memory copies unavailable (loose copies held by another thread)".into();
    };
    everything.extend(loose.values().map(|item| (item.gpu, item.start, item.len)));
    drop(loose);
    let below = everything
        .iter()
        .filter(|this_everything| this_everything.0 <= va)
        .max();
    let above = everything
        .iter()
        .filter(|this_everything| this_everything.0 > va)
        .min();
    let mut contents = match below {
        Some(&(gpu, begin, length)) => format!(
            "; the nearest title memory copy below it: {begin:#x}+{length:#x} at host {gpu:#x}, offset {:#x}",
            va - gpu
        ),
        None => "; no title memory copy below it".into(),
    };
    if let Some(&(gpu, begin, length)) = above {
        contents.push_str(&format!(
            "; the nearest above: {begin:#x}+{length:#x} at host {gpu:#x} ({} copies in all)",
            everything.len()
        ));
    }
    contents
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_lookup_skips_either_busy_shadow_table() {
        let busy = BUFFERS.write().unwrap_or_else(|error| error.into_inner());
        assert!(near(1).contains("unavailable (buffers held by another thread)"));
        drop(busy);
        let busy = LOOSE.lock().unwrap_or_else(|error| error.into_inner());
        assert!(near(1).contains("unavailable (loose copies held by another thread)"));
        drop(busy);
    }

    #[test]
    fn snapshot_pool_caps_at_kept_and_rejects_oversized_single_buffers() {
        let _drain = std::mem::take(&mut *POOL.lock().unwrap_or_else(|error| error.into_inner()));
        // Single buffer > 64 MiB must be refused, not kept.
        give_back(Vec::with_capacity(SNAPSHOT_POOL_KEPT + 4096));
        assert!(POOL.lock().unwrap_or_else(|e| e.into_inner()).is_empty());

        // Returning 3 * 30 MiB = 90 MiB keeps total <= 64 MiB (at most 2 buffers = 60 MiB).
        for _ in 0..3 {
            give_back(Vec::with_capacity(30 << 20));
        }
        {
            let pool = POOL.lock().unwrap_or_else(|error| error.into_inner());
            let total: usize = pool.iter().map(Vec::capacity).sum();
            assert!(
                total <= SNAPSHOT_POOL_KEPT,
                "total {total} exceeded {SNAPSHOT_POOL_KEPT}"
            );
            assert_eq!(pool.len(), 2);
        }

        // Reuse pops a matching buffer.
        let reused = pooled(20 << 20);
        assert!(reused.capacity() >= (20 << 20));
        assert_eq!(
            POOL.lock().unwrap_or_else(|error| error.into_inner()).len(),
            1
        );
        drop(reused);
        let _drain = std::mem::take(&mut *POOL.lock().unwrap_or_else(|error| error.into_inner()));
    }

    /// The memory line's count of windows: each copy once, and apart those
    /// the sweep cannot let go, by what keeps them.
    #[test]
    fn windows_are_counted_once_and_by_what_keeps_them() {
        const MIB: u64 = 1 << 20;
        // Copy, bytes, holders of the `Arc`, references on the host buffer.
        let windows = [
            // Held by the table alone, shown by no slot: the sweep's to take.
            (0x1000, 4 * MIB, 1, 1),
            // A list, a pass or a numbering holds it too.
            (0x2000, 4 * MIB, 2, 1),
            // A view slot shows its buffer.
            (0x3000, 8 * MIB, 1, 2),
            // Both.
            (0x4000, 4 * MIB, 3, 5),
            // The first again, under another key.
            (0x1000, 4 * MIB, 1, 1),
        ];
        assert_eq!(
            windows_held(windows.into_iter()),
            [4, 20 * MIB, 2, 8 * MIB, 2, 12 * MIB]
        );
        assert_eq!(windows_held(std::iter::empty()), [0; 6]);
    }

    /// A window's place and size follow from the ask alone, so the same
    /// memory asked for again finds the same window and the table gains no
    /// entry: it grows only with the memory the title's asks reach.
    #[test]
    fn asks_in_one_window_share_its_key() {
        let first = window_of(0x4000_1000, 0x4000_1001, WINDOW);
        assert_eq!(first, (0x4000_0000, WINDOW));
        assert_eq!(window_of(0x403f_ff00, 0x4040_0000, WINDOW), first);
        // An ask that crosses the window's end takes the next one too,
        // under a key of its own.
        assert_eq!(
            window_of(0x403f_ff00, 0x4040_0001, WINDOW),
            (0x4000_0000, 2 * WINDOW)
        );
    }

    #[test]
    fn changed_runs_matches_scalar_across_edge_cases_and_fuzz() {
        // Empty, short, and exact-boundary lengths.
        for length in [
            0usize, 1, 7, 8, 15, 31, 32, 33, 63, 64, 65, 95, 96, 128, 257,
        ] {
            let first = vec![0x5Au8; length];
            let second = vec![0x5Au8; length];
            assert_eq!(
                changed_runs(&first, &second),
                changed_runs_scalar(&first, &second)
            );

            let c = vec![0xA5u8; length];
            assert_eq!(changed_runs(&first, &c), changed_runs_scalar(&first, &c));
        }

        // Single-byte diff at every offset 0..72 and unaligned sub-slice offsets 0..32.
        let base = vec![0x11u8; 104];
        for begin in 0..32 {
            let first = &base[begin..begin + 72];
            for position in 0..72 {
                let mut second = first.to_vec();
                second[position] ^= 0xFF;
                assert_eq!(
                    changed_runs(first, &second),
                    changed_runs_scalar(first, &second)
                );
                assert_eq!(changed_runs(first, &second), vec![(position, 1)]);
            }
        }

        // Unequal slice lengths: must stop at min(now.len(), was.len()).
        let short = vec![1u8; 40];
        let long = vec![2u8; 96];
        assert_eq!(
            changed_runs(&short, &long),
            changed_runs_scalar(&short, &long)
        );
        assert_eq!(
            changed_runs(&long, &short),
            changed_runs_scalar(&long, &short)
        );

        // Deterministic fuzz across 4 KiB buffers with sparse, dense, and alternating runs.
        let mut random_seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut following = || {
            random_seed ^= random_seed << 13;
            random_seed ^= random_seed >> 7;
            random_seed ^= random_seed << 17;
            random_seed
        };
        for case in 0..64 {
            let length = 4096 - (case % 33);
            let mut first = vec![0u8; length];
            for byte in &mut first {
                *byte = (following() & 0xFF) as u8;
            }
            let mut second = first.clone();
            match case % 4 {
                0 => {
                    // Sparse 1..64 byte runs.
                    for _ in 0..12 {
                        let off = (following() as usize) % length;
                        let run = 1 + ((following() as usize) % 64).min(length - off);
                        for index in off..off + run {
                            second[index] ^= 1;
                        }
                    }
                }
                1 => {
                    // Alternating equal/diff every few bytes (float-like pattern).
                    for index in (0..length).step_by(4) {
                        second[index] ^= 0x0F;
                        if index + 1 < length {
                            second[index + 1] ^= 0xF0;
                        }
                    }
                }
                2 => {
                    // Long contiguous diff crossing multiple 32-byte boundaries.
                    let off = 17 + (case % 31);
                    let finish = (length - 19).max(off);
                    for index in off..finish {
                        second[index] = second[index].wrapping_add(1);
                    }
                }
                _ => {
                    // Identical buffer (hot unchanged-page fast path).
                }
            }
            assert_eq!(
                changed_runs(&first, &second),
                changed_runs_scalar(&first, &second)
            );
        }
    }
}

#[cfg(test)]
mod window_reach_tests {
    use super::window_reach;
    use crate::regions::{take, touches_taken, untake};

    static TAKEN_ASKS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn unregister_preserves_live_taken_entry_until_untake() {
        const START_USIZE: usize = 0x7e00_4000_0000;
        const LEN_USIZE: usize = 0x2000;
        let begin = u64::try_from(START_USIZE).expect("address fits u64");
        let length = u64::try_from(LEN_USIZE).expect("length fits u64");
        let resource_key = 0xdead_beefusize;

        assert!(take(START_USIZE, LEN_USIZE));
        super::insert(resource_key, begin, length, super::Registered::Taken(false));

        super::unregister(resource_key, begin);
        assert!(super::buffers().map().contains_key(&(begin, resource_key)));

        assert!(untake(START_USIZE));
        assert!(super::let_go_taken(begin));
        assert!(!super::buffers().map().contains_key(&(begin, resource_key)));
    }

    /// Whether an ask through a window would be said as reading a taken
    /// buffer, as `loose` decides it.
    fn reaches_taken(address: u64, finish: u64, window_end: u64, unsized_ask: bool) -> bool {
        let (location, raw_bytes) = window_reach(address, finish, window_end, unsized_ask);
        touches_taken(location as usize, raw_bytes as usize)
    }

    #[test]
    fn a_sized_ask_reads_its_own_range() {
        assert_eq!(
            window_reach(0x1000, 0x1800, 0x40_0000, false),
            (0x1000, 0x800)
        );
    }

    #[test]
    fn an_unsized_ask_reads_to_the_window_end() {
        assert_eq!(
            window_reach(0x1000, 0x1001, 0x40_0000, true),
            (0x1000, 0x40_0000 - 0x1000)
        );
    }

    #[test]
    fn an_empty_ask_still_reads_a_byte() {
        assert_eq!(window_reach(0x1000, 0x1000, 0x40_0000, false), (0x1000, 1));
    }

    /// The first case a play run said as an error: a 2 KiB view through a
    /// 4 MiB window that holds a taken buffer 6.9 KB below it. Placed far
    /// from other tests' addresses.
    #[test]
    fn a_view_beside_a_taken_buffer_does_not_reach_it() {
        const BASE: u64 = 0x7e00_0000_0000;
        let (window, window_end) = (BASE + 0x15cc0_0000, BASE + 0x15cc0_0000 + 0x40_0000);
        let claimed = BASE + 0x15cc2_b980;
        assert!(take(claimed as usize, 0x158));
        // The window as a whole meets the taken buffer.
        assert!(touches_taken(
            window as usize,
            (window_end - window) as usize
        ));
        // The view does not: it reads 0x15cc2d5d0+2048.
        let resource_view = BASE + 0x15cc2_d5d0;
        assert!(!reaches_taken(
            resource_view,
            resource_view + 2048,
            window_end,
            false
        ));
        // A view over the taken buffer's end does.
        assert!(reaches_taken(
            claimed + 0x100,
            claimed + 0x200,
            window_end,
            false
        ));
        // An unsized ask below the buffer reads on into it; one above does not.
        assert!(reaches_taken(
            claimed - 0x40,
            claimed - 0x3f,
            window_end,
            true
        ));
        assert!(!reaches_taken(
            resource_view,
            resource_view + 1,
            window_end,
            true
        ));
        assert!(untake(claimed as usize));
    }

    /// A sized ask through a window made before a buffer in it was taken,
    /// starting below the buffer and running into it, reaches it: a
    /// reused window checks it as a new one does.
    #[test]
    fn a_sized_ask_into_a_buffer_taken_later_reaches_it() {
        const BASE: u64 = 0x7e00_0100_0000;
        let window_end = BASE + 0x40_0000;
        let ask = BASE + 0x1000;
        assert!(!reaches_taken(ask, ask + 0x200, window_end, false));
        let claimed = ask + 0x100;
        assert!(take(claimed as usize, 0x100));
        assert!(reaches_taken(ask, ask + 0x200, window_end, false));
        // One that ends below the buffer does not.
        assert!(!reaches_taken(ask, ask + 0x100, window_end, false));
        assert!(untake(claimed as usize));
    }

    #[test]
    fn find_ahead_skips_loose_window_touching_taken_while_find_still_reports() {
        use std::sync::atomic::Ordering;

        let _serial = TAKEN_ASKS.lock().unwrap_or_else(|error| error.into_inner());
        const BASE: u64 = 0x7e00_0200_0000;
        let claimed = BASE + 0x2000;
        assert!(take(claimed as usize, 0x1000));
        let earlier = crate::regions::WINDOW_READS_TAKEN.load(Ordering::Relaxed);

        assert!(super::find_ahead(claimed, 0x100).is_none());
        assert_eq!(
            crate::regions::WINDOW_READS_TAKEN.load(Ordering::Relaxed),
            earlier,
            "find_ahead must not enter loose() or report ask_reaches_taken over a taken window"
        );

        let _ = super::find(claimed, 0x100);
        assert_eq!(
            crate::regions::WINDOW_READS_TAKEN.load(Ordering::Relaxed),
            earlier + 1,
            "real draw/dispatch shadow::find must still report ask_reaches_taken"
        );
        assert!(untake(claimed as usize));
    }

    #[test]
    fn a_heap_pick_reaching_a_taken_buffer_finds_nothing_and_reports_nothing() {
        use crate::regions::{REFUSED, Refused, WINDOW_READS_TAKEN};
        use std::sync::atomic::Ordering::Relaxed;

        let _serial = TAKEN_ASKS.lock().unwrap_or_else(|error| error.into_inner());
        const BASE: u64 = 0x7e00_0300_0000;
        let claimed = BASE + 0x2000;
        assert!(take(claimed as usize, 0x1000));
        let reads = WINDOW_READS_TAKEN.load(Relaxed);

        assert!(super::found_for_heap_pick(claimed - 0x100, 0x200).is_none());
        assert!(super::found_for_heap_pick(claimed + 0x800, 0x100).is_none());
        assert!(super::found_for_heap_pick(claimed - 0x40, 1).is_none());
        assert_eq!(
            WINDOW_READS_TAKEN.load(Relaxed),
            reads,
            "a dead heap pick over a taken buffer must not report"
        );

        let windows_over_taken = REFUSED[Refused::WindowPart as usize].load(Relaxed);
        let _ = super::found_for_heap_pick(BASE + 0x8000, 0x100);
        assert!(
            REFUSED[Refused::WindowPart as usize].load(Relaxed) > windows_over_taken,
            "a view beside the taken buffer in the same window still opens the loose window"
        );
        assert_eq!(WINDOW_READS_TAKEN.load(Relaxed), reads);

        let _ = super::found(claimed - 0x100, 0x200);
        assert_eq!(
            WINDOW_READS_TAKEN.load(Relaxed),
            reads + 1,
            "real draw/dispatch shadow::found must still report ask_reaches_taken"
        );
        assert!(untake(claimed as usize));
    }

    #[test]
    fn taken_parts_clip_to_the_range_and_leave_the_copy_gaps_around_them() {
        use crate::regions::taken_parts;

        let _serial = TAKEN_ASKS.lock().unwrap_or_else(|error| error.into_inner());
        const BASE: usize = 0x7e00_0400_0000;
        let (origin, destination) = (BASE, BASE + 0x40_0000);
        let claimed = BASE + 0x1_0000;
        assert!(take(claimed, 0x1000));

        let busy = taken_parts(origin, destination);
        assert_eq!(busy, vec![(claimed, claimed + 0x1000)]);
        assert_eq!(
            super::outside(origin, destination, busy),
            vec![(origin, claimed), (claimed + 0x1000, destination)]
        );
        assert_eq!(
            taken_parts(claimed + 0x800, destination),
            vec![(claimed + 0x800, claimed + 0x1000)]
        );
        assert_eq!(
            taken_parts(origin, claimed + 0x10),
            vec![(claimed, claimed + 0x10)]
        );
        assert!(taken_parts(claimed + 0x1000, destination).is_empty());
        assert!(taken_parts(destination, origin).is_empty());
        assert!(untake(claimed));
    }

    #[test]
    fn a_window_update_copies_around_a_taken_buffer_inside_it() {
        use std::sync::atomic::Ordering::Relaxed;

        let _serial = TAKEN_ASKS.lock().unwrap_or_else(|error| error.into_inner());
        if crate::host::host().is_none() {
            eprintln!("skip: no D3D12 device");
            return;
        }
        let memory = vec![0x5au8; 3 * super::WINDOW as usize];
        let begin = (memory.as_ptr() as usize).next_multiple_of(super::WINDOW as usize);
        let claimed = begin + 0x1_0000;
        assert!(take(claimed, 0x1000));

        let window = super::found(begin as u64 + 0x2_0000, 0x100)
            .expect("a loose window beside the taken buffer")
            .shared();
        assert!(window.window);
        assert_eq!((window.start, window.len), (begin as u64, super::WINDOW));

        let stale = crate::regions::STALE[0].load(Relaxed);
        let copied = window.update(begin, super::WINDOW as usize);
        assert_eq!(copied, super::WINDOW as usize - 0x1000);
        assert_eq!(
            crate::regions::STALE[0].load(Relaxed),
            stale,
            "no copy may read the taken buffer"
        );
        assert!(untake(claimed));
        std::mem::forget(memory);
    }

    #[test]
    fn an_exact_window_refresh_copies_around_a_taken_buffer_inside_it() {
        use std::sync::atomic::Ordering::Relaxed;

        let _serial = TAKEN_ASKS.lock().unwrap_or_else(|error| error.into_inner());
        if crate::host::host().is_none() {
            eprintln!("skip: no D3D12 device");
            return;
        }
        let memory = vec![0x5au8; 3 * super::WINDOW as usize];
        let begin = (memory.as_ptr() as usize).next_multiple_of(super::WINDOW as usize);
        let claimed = begin + 0x1_0000;
        assert!(take(claimed, 0x1000));

        let window = super::found(begin as u64 + 0x2_0000, 0x100)
            .expect("a loose window beside the taken buffer")
            .shared();
        assert!(window.window);
        assert_eq!((window.start, window.len), (begin as u64, super::WINDOW));

        let stale = crate::regions::STALE[0].load(Relaxed);
        let exact = [
            (claimed - 0x800, claimed + 0x1800),
            (begin + 0x3_0000, begin + 0x3_0100),
        ];
        let (spans, copied, left) = window.take_exact(&exact);
        assert_eq!(spans, 2);
        assert_eq!(copied, 0x1000 + 0x100);
        assert_eq!(left, 0x1000);
        assert_eq!(
            crate::regions::STALE[0].load(Relaxed),
            stale,
            "an exact refresh may not read the taken buffer"
        );
        assert!(untake(claimed));
        std::mem::forget(memory);
    }

    #[test]
    fn a_heap_pass_leaves_unmade_a_slot_whose_buffer_the_pick_refuses_over_a_taken_buffer() {
        use crate::descriptor::View;
        use crate::descriptor::host::{HeapPickPeek, buffer_copy_watched};
        use crate::regions::WINDOW_READS_TAKEN;
        use std::sync::atomic::Ordering::Relaxed;

        fn placed_srv(address: u64, raw_bytes: u32) -> View {
            let resource = [1, 0, 0, 0, raw_bytes, 0, 1, 1 | (1 << 16), 0, 1, 0, 1, 0, 0];
            let desc = [
                0,
                1,
                0x1688,
                0,
                0,
                0,
                raw_bytes / 4,
                4,
                0,
                0,
                address as u32,
                (address >> 32) as u32,
                0,
                0,
                0,
                0,
            ];
            View::Placed(
                false,
                std::sync::Arc::new(resource),
                std::sync::Arc::new(desc),
            )
        }

        let _serial = TAKEN_ASKS.lock().unwrap_or_else(|error| error.into_inner());
        const BASE: u64 = 0x7e00_0500_0000;
        let claimed = BASE + 0x2000;
        assert!(take(claimed as usize, 0x1000));
        let reads = WINDOW_READS_TAKEN.load(Relaxed);

        let dead = placed_srv(claimed - 0x100, 0x200);
        let peek = HeapPickPeek::of(dead.clone()).expect("a buffer view");
        assert!(peek.skips_making());
        let (located, watch) = peek.pick(&dead).expect("a buffer pick");
        assert!(located.is_none());
        assert_eq!(watch, (claimed - 0x100, claimed + 0x100));
        assert_eq!(
            WINDOW_READS_TAKEN.load(Relaxed),
            reads,
            "the heap pass may not report a dead slot"
        );

        let beside = placed_srv(BASE + 0x8000, 0x100);
        assert!(
            !HeapPickPeek::of(beside)
                .expect("a buffer view")
                .skips_making()
        );
        assert_eq!(WINDOW_READS_TAKEN.load(Relaxed), reads);

        let _ = buffer_copy_watched(&dead);
        assert!(
            WINDOW_READS_TAKEN.load(Relaxed) > reads,
            "the draw's strict lookup of the same slot still reports"
        );
        assert!(untake(claimed as usize));
    }
}

#[cfg(test)]
mod grid_start_tests {
    use super::{LEAD, grid_start};

    const LINE: u64 = 1 << 16;

    /// The view's first byte lies a whole number of elements into the
    /// buffer from `from`, and inside the copy.
    fn on_grid(displacement: u64, element: u64, origin: u64) -> bool {
        let location = LEAD + displacement;
        origin != LEAD
            && origin % LINE == 0
            && origin <= location
            && (location - origin) % element == 0
    }

    /// The two views two play runs left null: 12-byte elements in the
    /// copy's first line, 8 and 4 bytes past an element.
    #[test]
    fn first_line_views_get_a_buffer_from_below_the_copy() {
        for displacement in [30_032, 8_656] {
            let origin = grid_start(displacement, 12, LEAD).expect("a line below the copy");
            assert!(origin < LEAD, "offset {displacement}: from {origin:#x}");
            assert!(on_grid(displacement, 12, origin), "offset {displacement}");
        }
    }

    /// Without the lines below, as before, they had none.
    #[test]
    fn without_a_lead_first_line_views_have_none() {
        assert_eq!(grid_start(30_032, 12, 0), None);
        assert_eq!(grid_start(8_656, 12, 0), None);
    }

    /// Views past the first lines keep the buffer above the copy's start
    /// they had before (one line up for 4 past an element, two for 8).
    #[test]
    fn later_views_keep_their_line_above() {
        let four_past = 3 * LINE + 4 * 12 + 4 - (3 * LINE) % 12;
        let origin = grid_start(four_past, 12, LEAD).unwrap();
        assert!(origin > LEAD && on_grid(four_past, 12, origin));
        assert_eq!(
            grid_start(four_past, 12, 0).map(|item| item + LEAD),
            Some(origin)
        );
    }

    /// Every dword of the copy's first lines is reached for 12-byte elements.
    #[test]
    fn every_dword_in_the_first_lines_is_reached() {
        for displacement in (0..2 * LINE).step_by(4) {
            if displacement % 12 == 0 {
                continue;
            }
            let origin = grid_start(displacement, 12, LEAD)
                .unwrap_or_else(|| panic!("offset {displacement}"));
            assert!(on_grid(displacement, 12, origin), "offset {displacement}");
        }
    }

    #[test]
    fn no_element_no_grid() {
        assert_eq!(grid_start(100, 0, LEAD), None);
    }
}

#[cfg(test)]
mod card_dirty_tests {
    use super::*;

    #[test]
    fn take_card_dirty_tracks_dirty_sent_and_active_counter_lifecycle() {
        let is_dirty = Mutex::new(Vec::new());
        let has_dirty = AtomicBool::new(false);
        let dispatched = Mutex::new(Vec::new());
        let has_sent = AtomicBool::new(false);
        let active_sent = AtomicUsize::new(0);

        // Idle fast path: neither hint set -> returns empty and leaves counter 0.
        assert!(
            take_card_dirty(
                &is_dirty,
                &has_dirty,
                &dispatched,
                &has_sent,
                &active_sent,
                0,
                1
            )
            .is_empty()
        );
        assert_eq!(active_sent.load(Ordering::Acquire), 0);

        // Mark dirty -> drains ranges, moves them to `sent` stamped with sent_as=5,
        // clears `has_dirty`, sets `has_sent`, and increments `active_sent` once.
        is_dirty.lock().unwrap().push((0, 64));
        is_dirty.lock().unwrap().push((128, 256));
        has_dirty.store(true, Ordering::Release);

        let drained = take_card_dirty(
            &is_dirty,
            &has_dirty,
            &dispatched,
            &has_sent,
            &active_sent,
            0,
            5,
        );
        assert_eq!(drained, vec![(0, 64), (128, 256)]);
        assert!(!has_dirty.load(Ordering::Acquire));
        assert!(has_sent.load(Ordering::Acquire));
        assert_eq!(active_sent.load(Ordering::Acquire), 1);

        // Second dirty while `has_sent` is already true must NOT double-increment `active_sent`.
        is_dirty.lock().unwrap().push((256, 320));
        has_dirty.store(true, Ordering::Release);
        let drained2 = take_card_dirty(
            &is_dirty,
            &has_dirty,
            &dispatched,
            &has_sent,
            &active_sent,
            4,
            6,
        );
        assert_eq!(drained2, vec![(256, 320)]);
        assert!(has_sent.load(Ordering::Acquire));
        assert_eq!(active_sent.load(Ordering::Acquire), 1);

        // Fetch advances to 5: entries at sent_as=5 expire, sent_as=6 remains -> active_sent stays 1.
        assert!(
            take_card_dirty(
                &is_dirty,
                &has_dirty,
                &dispatched,
                &has_sent,
                &active_sent,
                5,
                7
            )
            .is_empty()
        );
        assert_eq!(dispatched.lock().unwrap().len(), 1);
        assert!(has_sent.load(Ordering::Acquire));
        assert_eq!(active_sent.load(Ordering::Acquire), 1);

        // Fetch advances to 6: all `sent` entries expire -> clears `has_sent` and decrements back to 0.
        assert!(
            take_card_dirty(
                &is_dirty,
                &has_dirty,
                &dispatched,
                &has_sent,
                &active_sent,
                6,
                8
            )
            .is_empty()
        );
        assert!(dispatched.lock().unwrap().is_empty());
        assert!(!has_sent.load(Ordering::Acquire));
        assert_eq!(active_sent.load(Ordering::Acquire), 0);
    }

    /// Writers on several threads mark disjoint ranges of several cards
    /// ([`mark_card_dirty`], as `Shadow::card_changed`) while a sweeper runs
    /// [`card_dirty`]'s steps ([`card_sweep_due`], then [`card_dirty_from`] with
    /// [`take_card_dirty`]) as often as it can. With one more sweep after the
    /// writers are done, every range marked was taken exactly once: none was
    /// left behind a hint cleared under it, none taken twice. When the fetches
    /// catch up, the sent notes go and the active counter is back to 0.
    #[test]
    fn concurrent_marks_against_sweeps_lose_no_dirty_range() {
        struct TestCard {
            id: usize,
            dirty: Mutex<Vec<(usize, usize)>>,
            has_dirty: AtomicBool,
            sent: Mutex<Vec<(usize, usize, u64)>>,
            has_sent: AtomicBool,
        }
        const CARDS: usize = 4;
        const WRITERS: usize = 8;
        const MARKS: usize = 2_000;

        let any_dirty = AtomicBool::new(false);
        let active_sent = AtomicUsize::new(0);
        let cards: Vec<Arc<TestCard>> = (0..CARDS)
            .map(|index| {
                Arc::new(TestCard {
                    id: index,
                    dirty: Mutex::new(Vec::new()),
                    has_dirty: AtomicBool::new(false),
                    sent: Mutex::new(Vec::new()),
                    has_sent: AtomicBool::new(false),
                })
            })
            .collect();
        let carded = Mutex::new(Vec::new());
        for card in &cards {
            note_carded_in(&carded, card);
        }
        // One sweep as `card_dirty` makes it, sent as `sent_as`, the fetches
        // merged up to the sweep before: (card, range) taken.
        let sweep = |sent_as: u64| -> Vec<(usize, (usize, usize))> {
            if !card_sweep_due(&any_dirty, &active_sent) {
                return Vec::new();
            }
            card_dirty_from(&carded, |test_card: &TestCard| {
                take_card_dirty(
                    &test_card.dirty,
                    &test_card.has_dirty,
                    &test_card.sent,
                    &test_card.has_sent,
                    &active_sent,
                    sent_as - 1,
                    sent_as,
                )
            })
            .into_iter()
            .flat_map(|(c, spans)| spans.into_iter().map(move |span| (c.id, span)))
            .collect()
        };

        let finished = AtomicBool::new(false);
        // Writers and sweeper start together.
        let begin = std::sync::Barrier::new(WRITERS + 1);
        let (mut claimed, mut sweeps) = std::thread::scope(|s| {
            let writers: Vec<_> = (0..WRITERS)
                .map(|index| {
                    let (cards, any_dirty, begin) = (&cards, &any_dirty, &begin);
                    s.spawn(move || {
                        begin.wait();
                        for this_index in 0..MARKS {
                            let n = index * MARKS + this_index;
                            let this_card = &cards[n % CARDS];
                            mark_card_dirty(
                                &this_card.dirty,
                                &this_card.has_dirty,
                                any_dirty,
                                n * 64,
                                n * 64 + 16,
                            );
                        }
                    })
                })
                .collect();
            let sweeper = s.spawn(|| {
                let (mut claimed, mut sweeps) = (Vec::new(), 1u64);
                begin.wait();
                while !finished.load(Ordering::Acquire) {
                    sweeps += 1;
                    claimed.extend(sweep(sweeps));
                }
                (claimed, sweeps)
            });
            for writer in writers {
                writer.join().expect("writer");
            }
            finished.store(true, Ordering::Release);
            sweeper.join().expect("sweeper")
        });
        // The writers are done: the next sweep takes all that is left.
        sweeps += 1;
        claimed.extend(sweep(sweeps));

        // Disjoint, non-touching ranges: none is joined with another.
        let mut expected: Vec<(usize, (usize, usize))> = (0..WRITERS * MARKS)
            .map(|index| (index % CARDS, (index * 64, index * 64 + 16)))
            .collect();
        expected.sort_unstable();
        claimed.sort_unstable();
        assert_eq!(claimed.len(), expected.len(), "ranges lost or taken twice");
        assert_eq!(claimed, expected);
        assert!(!any_dirty.load(Ordering::Acquire));
        for this_card in &cards {
            assert!(!this_card.has_dirty.load(Ordering::Acquire));
            assert!(this_card.dirty.lock().unwrap().is_empty());
        }
        // Nothing was marked since: the next sweep finds nothing to take.
        assert!(sweep(sweeps + 1).is_empty());

        // Every fetch merged: the sent notes go, and the counter with them.
        assert!(
            card_dirty_from(&carded, |test_card: &TestCard| {
                take_card_dirty(
                    &test_card.dirty,
                    &test_card.has_dirty,
                    &test_card.sent,
                    &test_card.has_sent,
                    &active_sent,
                    u64::MAX,
                    u64::MAX,
                )
            })
            .is_empty()
        );
        assert_eq!(active_sent.load(Ordering::Acquire), 0);
        assert!(
            cards
                .iter()
                .all(|this_card| !this_card.has_sent.load(Ordering::Acquire)
                    && this_card.sent.lock().unwrap().is_empty())
        );
    }

    #[test]
    #[ignore]
    fn benchmark_card_dirty_clean_and_sparse_sweep() {
        use std::hint::black_box;
        use std::time::Instant;

        struct BenchCard {
            dirty: Mutex<Vec<(usize, usize)>>,
            has_dirty: AtomicBool,
            sent: Mutex<Vec<(usize, usize, u64)>>,
            has_sent: AtomicBool,
        }

        const CARDS: usize = 128;
        const CLEAN_ITERS: usize = 200_000;
        const SPARSE_ITERS: usize = 50_000;

        let any_dirty = AtomicBool::new(false);
        let active_sent = AtomicUsize::new(0);
        let cards: Vec<Arc<BenchCard>> = (0..CARDS)
            .map(|_| {
                Arc::new(BenchCard {
                    dirty: Mutex::new(Vec::new()),
                    has_dirty: AtomicBool::new(false),
                    sent: Mutex::new(Vec::new()),
                    has_sent: AtomicBool::new(false),
                })
            })
            .collect();
        let carded = Mutex::new(Vec::new());
        for card in &cards {
            note_carded_in(&carded, card);
        }

        // 1. Clean submission sweep (0 dirty, 0 active sent): old always locked CARDED + 2*N card mutexes.
        let t0 = Instant::now();
        let mut old_clean = 0usize;
        for step in 0..CLEAN_ITERS {
            let fetched = step as u64;
            let sent_as = fetched + 1;
            let resource = card_dirty_from(&carded, |bench_card: &BenchCard| {
                let mut is_dirty = bench_card
                    .dirty
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let spans = std::mem::take(&mut *is_dirty);
                let mut dispatched = bench_card
                    .sent
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                dispatched.retain(|this_dispatched| this_dispatched.2 > fetched);
                dispatched.extend(spans.iter().map(|&(left, right)| (left, right, sent_as)));
                spans
            });
            old_clean += black_box(resource.len());
        }
        let old_clean_millis = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let mut new_clean = 0usize;
        for step in 0..CLEAN_ITERS {
            let fetched = step as u64;
            let sent_as = fetched + 1;
            let resource = if !card_sweep_due(&any_dirty, &active_sent) {
                Vec::new()
            } else {
                card_dirty_from(&carded, |bench_card: &BenchCard| {
                    take_card_dirty(
                        &bench_card.dirty,
                        &bench_card.has_dirty,
                        &bench_card.sent,
                        &bench_card.has_sent,
                        &active_sent,
                        fetched,
                        sent_as,
                    )
                })
            };
            new_clean += black_box(resource.len());
        }
        let new_clean_millis = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_clean, new_clean);

        // 2. Sparse dirty sweep (2 of 128 cards marked dirty per submission): per-card hints skip 126 untouched cards.
        let t2 = Instant::now();
        let mut old_sparse = 0usize;
        for step in 1..=SPARSE_ITERS as u64 {
            for index in [0usize, 64] {
                let mut is_dirty = cards[index].dirty.lock().unwrap();
                is_dirty.push((0, 256));
            }
            let resource = card_dirty_from(&carded, |bench_card: &BenchCard| {
                let mut is_dirty = bench_card
                    .dirty
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let spans = std::mem::take(&mut *is_dirty);
                let mut dispatched = bench_card
                    .sent
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                dispatched.retain(|this_dispatched| this_dispatched.2 > step - 1);
                dispatched.extend(spans.iter().map(|&(left, right)| (left, right, step)));
                spans
            });
            old_sparse += black_box(resource.len());
        }
        let old_sparse_millis = t2.elapsed().as_secs_f64() * 1000.0;

        for card in &cards {
            card.sent.lock().unwrap().clear();
        }

        let t3 = Instant::now();
        let mut new_sparse = 0usize;
        for step in 1..=SPARSE_ITERS as u64 {
            for index in [0usize, 64] {
                mark_card_dirty(
                    &cards[index].dirty,
                    &cards[index].has_dirty,
                    &any_dirty,
                    0,
                    256,
                );
            }
            let resource = if !card_sweep_due(&any_dirty, &active_sent) {
                Vec::new()
            } else {
                card_dirty_from(&carded, |bench_card: &BenchCard| {
                    take_card_dirty(
                        &bench_card.dirty,
                        &bench_card.has_dirty,
                        &bench_card.sent,
                        &bench_card.has_sent,
                        &active_sent,
                        step - 1,
                        step,
                    )
                })
            };
            new_sparse += black_box(resource.len());
        }
        let new_sparse_millis = t3.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_sparse, new_sparse);

        println!(
            "shadow card_dirty clean sweep ({CARDS} cards x {CLEAN_ITERS}): old={old_clean_millis:.2} ms -> new={new_clean_millis:.2} ms ({:.2}x)",
            old_clean_millis / new_clean_millis
        );
        println!(
            "shadow card_dirty sparse sweep (2/{CARDS} dirty x {SPARSE_ITERS}): old={old_sparse_millis:.2} ms -> new={new_sparse_millis:.2} ms ({:.2}x)",
            old_sparse_millis / new_sparse_millis
        );
    }
}

#[cfg(test)]
mod whole_frame_tests {
    use super::{Unrefreshed, WholeGate};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};

    const SPAN: (u64, u64) = (0x100, 0x200);

    fn spans(gate: &WholeGate, frame: u64, origin: u64, destination: u64) -> Unrefreshed {
        let mut output = [None, None];
        gate.refresh_once(0, frame, 1, (origin, destination), |s| output = s);
        output
    }

    fn claim(gate: &WholeGate, frame: u64, every: u64) -> bool {
        let mut claimed = false;
        gate.refresh_once(0, frame, every, SPAN, |_| claimed = true);
        claimed
    }

    #[test]
    fn claim_whole_frame_succeeds_at_frame_zero_and_blocks_repeat() {
        let gate = WholeGate::new();
        assert!(claim(&gate, 0, 1));
        assert!(!claim(&gate, 0, 1));
        assert!(claim(&gate, 1, 1));
        assert!(!claim(&gate, 1, 1));
        assert_eq!(gate.frame.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn claim_whole_frame_ignores_stale_earlier_frame() {
        let gate = WholeGate::new();
        assert!(claim(&gate, 10, 1));
        assert!(!claim(&gate, 9, 1));
        assert_eq!(gate.frame.load(Ordering::Relaxed), 10);
        assert!(!claim(&gate, 10, 1));
        assert!(claim(&gate, 11, 1));
    }

    #[test]
    fn claim_whole_frame_respects_every_gt_one_and_saturates() {
        let gate = WholeGate::new();
        assert!(claim(&gate, 100, 3));
        assert!(!claim(&gate, 101, 3));
        assert!(!claim(&gate, 102, 3));
        assert!(claim(&gate, 103, 3));
        let near_end = WholeGate::new();
        assert!(claim(&near_end, u64::MAX - 2, 3));
        assert!(!claim(&near_end, u64::MAX - 1, 3));
        assert!(!claim(&near_end, u64::MAX - 2, 3));
        assert_eq!(near_end.frame.load(Ordering::Relaxed), u64::MAX - 2);
    }

    #[test]
    fn claim_whole_frame_takes_every_zero_as_one_and_never_claims_the_sentinel() {
        let gate = WholeGate::new();
        assert!(!claim(&gate, u64::MAX, 1));
        assert_eq!(gate.frame.load(Ordering::Relaxed), u64::MAX);
        assert!(claim(&gate, 7, 0));
        assert!(!claim(&gate, 7, 0));
        assert!(claim(&gate, 8, 0));
        assert!(!claim(&gate, u64::MAX, 0));
        assert_eq!(gate.frame.load(Ordering::Relaxed), 8);
        let near_end = WholeGate::new();
        assert!(claim(&near_end, u64::MAX - 1, 1));
        assert!(!claim(&near_end, u64::MAX, 1));
        assert_eq!(near_end.frame.load(Ordering::Relaxed), u64::MAX - 1);
    }

    #[test]
    fn refresh_whole_once_blocks_losers_until_winner_completes() {
        use std::sync::atomic::AtomicBool;
        let gate = Arc::new(WholeGate::new());
        let completed = Arc::new(AtomicBool::new(false));
        let runs = Arc::new(AtomicUsize::new(0));
        let begin = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let g = Arc::clone(&gate);
            let comp = Arc::clone(&completed);
            let r = Arc::clone(&runs);
            let b = Arc::clone(&begin);
            handles.push(std::thread::spawn(move || {
                b.wait();
                g.refresh_once(0, 7, 1, SPAN, |_| {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    r.fetch_add(1, Ordering::Relaxed);
                    comp.store(true, Ordering::Release);
                });
                assert!(
                    comp.load(Ordering::Acquire),
                    "loser proceeded before winner completed refresh"
                );
            }));
        }
        for raw_handle in handles {
            raw_handle.join().unwrap();
        }
        assert_eq!(runs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn claim_whole_frame_8_threads_exactly_one_winner_per_frame() {
        const THREADS: usize = 8;
        const FRAMES: u64 = 200;
        let gate = Arc::new(WholeGate::new());
        let wins: Arc<Vec<AtomicUsize>> =
            Arc::new((0..FRAMES).map(|_| AtomicUsize::new(0)).collect());
        let barrier = Arc::new(Barrier::new(THREADS));
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let (gate, wins, barrier) = (gate.clone(), wins.clone(), barrier.clone());
                std::thread::spawn(move || {
                    for frame in 0..FRAMES {
                        barrier.wait();
                        for _ in 0..4 {
                            if claim(&gate, frame, 1) {
                                wins[frame as usize].fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        barrier.wait();
                    }
                })
            })
            .collect();
        for raw_handle in handles {
            raw_handle.join().unwrap();
        }
        for (frame, win) in wins.iter().enumerate() {
            assert_eq!(win.load(Ordering::Relaxed), 1, "frame {frame}");
        }
    }

    #[test]
    fn the_same_span_twice_in_a_frame_refreshes_once() {
        let gate = WholeGate::new();
        assert_eq!(spans(&gate, 5, 0x100, 0x200), [Some((0x100, 0x200)), None]);
        assert_eq!(spans(&gate, 5, 0x100, 0x200), [None, None]);
        assert_eq!(spans(&gate, 5, 0x140, 0x180), [None, None]);
    }

    #[test]
    fn a_grown_span_refreshes_only_its_new_tail() {
        let gate = WholeGate::new();
        assert_eq!(spans(&gate, 5, 0x100, 0x200), [Some((0x100, 0x200)), None]);
        assert_eq!(spans(&gate, 5, 0x100, 0x280), [None, Some((0x200, 0x280))]);
        assert_eq!(spans(&gate, 5, 0x80, 0x280), [Some((0x80, 0x100)), None]);
        assert_eq!(
            spans(&gate, 5, 0x40, 0x300),
            [Some((0x40, 0x80)), Some((0x280, 0x300))]
        );
        assert_eq!(spans(&gate, 5, 0x380, 0x400), [None, Some((0x300, 0x400))]);
        assert_eq!(spans(&gate, 5, 0x40, 0x400), [None, None]);
    }

    #[test]
    fn the_next_frame_refreshes_the_whole_span_again() {
        let gate = WholeGate::new();
        assert_eq!(spans(&gate, 5, 0x100, 0x280), [Some((0x100, 0x280)), None]);
        assert_eq!(spans(&gate, 6, 0x100, 0x200), [Some((0x100, 0x200)), None]);
        assert_eq!(spans(&gate, 6, 0x100, 0x280), [None, Some((0x200, 0x280))]);
        assert_eq!(spans(&gate, 6, 0x100, 0x280), [None, None]);
    }

    #[test]
    fn a_covered_span_is_answered_without_the_lock() {
        const BASE: u64 = 0x7000_0000_0000;
        let gate = WholeGate::new();
        gate.refresh_once(BASE, 5, 1, (BASE + 0x100, BASE + 0x200), |_| {});
        let _held = gate.lock.lock().unwrap();
        assert!(gate.covers(BASE, 5, 1, BASE + 0x140, BASE + 0x180));
        assert!(gate.covers(BASE, 5, 1, BASE + 0x100, BASE + 0x200));
        assert!(!gate.covers(BASE, 5, 1, BASE + 0x100, BASE + 0x240));
        assert!(!gate.covers(BASE, 6, 1, BASE + 0x140, BASE + 0x180));
    }

    #[test]
    fn a_cover_past_four_gib_of_its_base_takes_the_lock() {
        let gate = WholeGate::new();
        assert_eq!(spans(&gate, 5, 0, 1 << 33), [Some((0, 1 << 33)), None]);
        assert!(!gate.covers(0, 5, 1, 0, 0x100));
        assert_eq!(spans(&gate, 5, 0, 0x100), [None, None]);
    }
}

#[cfg(test)]
mod fast_lookup_tests {
    use super::*;

    #[test]
    fn holding_entry_matches_holding_span_across_overlaps_and_misses() {
        let mut buffers = Buffers::new();
        buffers.insert(
            (0x1000, 1),
            Entry {
                end: 0x5000,
                shadow: None,
                taken: false,
                upload: false,
                object: None,
                radix: radix::RadixHandle::Unindexed,
                trimmed: 0,
                back: false,
            },
        );
        buffers.insert(
            (0x2000, 2),
            Entry {
                end: 0x3000,
                shadow: None,
                taken: false,
                upload: false,
                object: None,
                radix: radix::RadixHandle::Unindexed,
                trimmed: 0,
                back: false,
            },
        );
        buffers.insert(
            (0x6000, 3),
            Entry {
                end: 0x7000,
                shadow: None,
                taken: false,
                upload: false,
                object: None,
                radix: radix::RadixHandle::Unindexed,
                trimmed: 0,
                back: false,
            },
        );

        for (address, finish) in [
            (0x0800, 0x0900),
            (0x1000, 0x1800),
            (0x2000, 0x2800),
            (0x2000, 0x4000),
            (0x3500, 0x4500),
            (0x6000, 0x7000),
            (0x6000, 0x8000),
        ] {
            let legacy = holding_span(&buffers, address, finish);
            let fast = holding_entry(&buffers, address, finish).map(|(k, e, origin)| {
                assert_eq!(e.end, buffers[&k].end);
                (k, origin, next_start_above(&buffers, address))
            });
            assert_eq!(fast, legacy, "mismatch at {address:#x}..{finish:#x}");
        }
    }

    /// Regression test (U1 P1-1): an outer buffer with >64 smaller inner buffers
    /// preceding a gap must resolve identically across `holding_radix`,
    /// `holding_entry_radix`, `holding`, `view_extent`, and `found` (both before
    /// and after materializing the outer buffer).
    #[test]
    fn outer_buffer_behind_over_64_inner_buffers_resolves_consistently_in_live_table() {
        const BASE: u64 = 0x70_0000_0000; // Isolated 448 GiB VA inside 1 TiB radix aperture.
        const OUTER_LEN: u64 = 8 * radix::GRANULE_SIZE;
        const INNER_COUNT: usize = 80;
        const OUTER_RES: usize = 0x7001;

        register(OUTER_RES, BASE, OUTER_LEN);
        for index in 0..INNER_COUNT {
            let s = BASE + 0x1000 + (index as u64) * 0x800;
            register(0x7100 + index, s, 0x3FC); // 1020 B (padded to 1024 B = multiple of 16)
        }

        let gap = BASE + 4 * radix::GRANULE_SIZE + 0x400;
        let gap_end = gap + 0x100;
        // Also place a short unpadded inner buffer at `BASE + 5 * GRANULE_SIZE` to test `view_extent`
        // inside an outer buffer that holds `[s, s + 0x100)` (must return width `0x100`, not cut!).
        let padded_inner = BASE + 5 * radix::GRANULE_SIZE;
        register(0x7200, padded_inner, 0xF4); // 244 B -> rounded up to 256 B (0x100)

        {
            let table = buffers();
            let mapping = table.map();
            assert_eq!(
                holding_radix(mapping, gap, gap_end),
                Some((BASE, OUTER_RES))
            );
            assert_eq!(holding(mapping, gap, gap_end), Some((BASE, OUTER_RES)));
            let (k, e, origin) =
                holding_entry_radix(mapping, gap, gap_end).expect("outer holder in gap");
            assert_eq!(k, (BASE, OUTER_RES));
            assert_eq!(e.end, BASE + OUTER_LEN);
            assert!(origin <= gap);
        }
        // Outer buffer holds `[padded_inner, padded_inner + 0x100)` so `view_extent` returns `0x100`.
        assert_eq!(view_extent(padded_inner, 0x100, padded_inner + 0xF0), 0x100);
        // If `found` creates a D3D12 copy under Wine, fast & slow paths must agree on outer buffer.
        if let Some(first) = find(gap, 0x100) {
            assert_eq!(first.start, BASE);
            assert_eq!(first.len, OUTER_LEN);
            let second = found(gap, 0x100).expect("second fast-path lookup");
            assert!(Arc::ptr_eq(&first, &second));
            assert!(copies(gap, &first.buffer));
        }

        unregister(0x7200, padded_inner);
        for index in 0..INNER_COUNT {
            let s = BASE + 0x1000 + (index as u64) * 0x800;
            unregister(0x7100 + index, s);
        }
        unregister(OUTER_RES, BASE);
    }

    #[test]
    fn back_piece_uninit_matches_back_piece_on_success_and_failure() {
        let previous = vec![1u8, 2, 3, 4, 5, 6, 7, 8];
        let mut host_a = vec![1u8, 2, 99, 4, 5, 88, 7, 8];
        let mut host_b = host_a.clone();
        let source_title = [30u8, 40, 50, 60];

        let (mut title_a, mut runs_a) = (Vec::new(), Vec::new());
        let (mut title_b, mut runs_b) = (Vec::new(), Vec::new());
        let fa = back_piece(
            &mut host_a,
            &previous,
            &mut title_a,
            &mut runs_a,
            |_first, target| {
                target.copy_from_slice(&source_title);
                true
            },
        );
        let fb = unsafe {
            back_piece_uninit(
                &mut host_b,
                &previous,
                &mut title_b,
                &mut runs_b,
                |_first, target| {
                    for (slot, &b) in target.iter_mut().zip(&source_title) {
                        slot.write(b);
                    }
                    true
                },
            )
        };
        assert_eq!(fa, fb);
        assert_eq!(host_a, host_b);
        assert_eq!(title_a, title_b);
        assert_eq!(runs_a, runs_b);

        // Failure leaves title empty and returns None without reading uninit memory.
        let mut fail_title = Vec::with_capacity(64);
        let mut fail_runs = Vec::new();
        let mut host_c = vec![1u8, 2, 99, 4, 5, 88, 7, 8];
        let fc = unsafe {
            back_piece_uninit(
                &mut host_c,
                &previous,
                &mut fail_title,
                &mut fail_runs,
                |_, _| false,
            )
        };
        assert_eq!(fc, None);
        assert!(fail_title.is_empty());
    }
}

#[cfg(test)]
pub(crate) mod copy_memo_precedence_tests {
    use super::*;
    use crate::heapfeed;
    use crate::regions;
    use std::env;
    use std::process::Command;
    use std::thread;

    const CHILD: &str = "VELO_TEST_COPY_MEMO_PRECEDENCE_CHILD";
    const NAME: &str = "shadow::copy_memo_precedence_tests::an_owned_buffer_inside_the_fed_heap_answers_the_same_through_the_list_memo_as_through_the_table";
    const HEAP: usize = 0x1_0000;
    const OUTER: u64 = 0x1000;
    const INNER: (u64, u64) = (0x100, 0x100);
    const LIST: usize = 0x1234;

    fn low_memory() -> usize {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
        };
        (0x20..0x40usize)
            .map(|index| index << 32)
            .find(|&location| {
                !unsafe {
                    VirtualAlloc(
                        location as *const _,
                        HEAP,
                        MEM_RESERVE | MEM_COMMIT,
                        PAGE_READWRITE,
                    )
                }
                .is_null()
            })
            .expect("memory below the record's 40 address bits")
    }

    fn answer(duplicate: Option<&Arc<Shadow>>, base: u64, address: u64) -> Option<(u64, u64, u64)> {
        duplicate.map(|this_duplicate| {
            let (begin, length) = this_duplicate.span();
            (
                begin - base,
                length,
                this_duplicate
                    .offset_in(address)
                    .expect("the ask lies in its copy"),
            )
        })
    }

    fn asked(base: u64, fed: &Arc<Shadow>, address: u64, length: u64, memo_first: bool) -> String {
        let through_memo = || {
            let _scope = crate::descriptor::host::memo_scope(LIST);
            let first = crate::descriptor::host::find_in_list(address, length);
            let again = crate::descriptor::host::find_in_list(address, length);
            (first, again)
        };
        let (canonical, (memo, again)) = if memo_first {
            let memo = through_memo();
            (find(address, length), memo)
        } else {
            let canonical = find(address, length);
            (canonical, through_memo())
        };
        let canonical = canonical.expect("the table answers every ask in a registered buffer");
        for (file_path, duplicate) in [("first memo ask", &memo), ("memo hit", &again)] {
            let duplicate = duplicate
                .as_ref()
                .unwrap_or_else(|| panic!("{file_path} found no copy"));
            assert!(
                Arc::ptr_eq(duplicate, &canonical),
                "{file_path} of {:#x}+{length:#x} answers a copy {:?} the table does not ({:?})",
                address - base,
                answer(Some(duplicate), base, address),
                answer(Some(&canonical), base, address)
            );
        }
        let is_fed = Arc::ptr_eq(&canonical, fed);
        let (begin, size, displacement) = answer(Some(&canonical), base, address).expect("a copy");
        format!(
            "ask {:#x}+{length:#x}: copy {begin:#x}+{size:#x} at {displacement:#x}, fed {is_fed}",
            address - base
        )
    }

    pub(crate) fn fed_heap() -> Option<(u64, Arc<Shadow>)> {
        let Some(_) = crate::host::host() else {
            assert!(
                env::var_os("VELO_TEST_REQUIRE_GPU").is_none(),
                "VELO_TEST_REQUIRE_GPU is set and no D3D12 device"
            );
            println!("skip: no D3D12 device");
            return None;
        };
        let base = low_memory();
        let location = base as u64;
        regions::reserved(base, HEAP, 0, 0x27, 4, true);
        register(1, location, OUTER);
        let fed = Arc::new(Shadow::fed_copy(location, OUTER).expect("the fed heap's card buffer"));
        assert!(heapfeed::fill(&fed), "the fed heap filled");
        Some((location, fed))
    }

    fn child() {
        let Some((location, fed)) = fed_heap() else {
            return;
        };
        let base = location as usize;
        let memo_on = crate::descriptor::host::copy_memo();
        let (pool_kind, pool_flags, pool_protect) = crate::regions::POOL;
        regions::reserved(
            base + INNER.0 as usize,
            INNER.1 as usize,
            pool_kind,
            pool_flags,
            pool_protect,
            true,
        );
        register(2, location + INNER.0, INNER.1);
        assert!(
            regions::owned(base + INNER.0 as usize, INNER.1 as usize),
            "the inner buffer is memory the GPU owns"
        );
        assert!(
            heapfeed::holds(location + INNER.0, INNER.1),
            "the fed heap's range holds the inner buffer too"
        );

        let asks = [
            (INNER.0 + 0x10, 0x10),
            (INNER.0, INNER.1),
            (INNER.0, 0),
            (INNER.0 + INNER.1 - 1, 1),
            (0x10, 0x10),
            (INNER.0 + INNER.1, 0x10),
            (OUTER - 0x10, 0x10),
        ];
        let mut lines = Vec::new();
        for memo_first in [true, false] {
            let fed = fed.clone();
            let answers = thread::spawn(move || {
                asks.iter()
                    .map(|&(off, length)| asked(location, &fed, location + off, length, memo_first))
                    .collect::<Vec<_>>()
            })
            .join()
            .expect("asks on a fresh thread");
            lines.push(answers);
        }
        assert_eq!(
            lines[0], lines[1],
            "memo first or table first, the same answers"
        );
        let answers = &lines[0];
        for (index, text_line) in answers.iter().enumerate().take(4) {
            assert!(
                text_line.ends_with("fed false"),
                "the owned inner buffer has a copy of its own: {text_line} (ask {index})"
            );
            assert!(
                text_line.contains("copy 0x100+0x100"),
                "the owned inner buffer's own copy: {text_line}"
            );
        }
        for text_line in &answers[4..] {
            assert!(
                text_line.ends_with("fed true"),
                "the fed heap answers outside the inner buffer: {text_line}"
            );
        }
        for text_line in answers {
            println!("answer: {text_line}");
        }
        println!("copy memo {}", if memo_on { "on" } else { "off" });
    }

    fn run(memo: &str) -> Vec<String> {
        let out = Command::new(env::current_exe().expect("test executable"))
            .args(["--exact", NAME, "--test-threads=1", "--nocapture"])
            .env(CHILD, "1")
            .env("VELO_COPY_MEMO", memo)
            .output()
            .expect("precedence test child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        eprintln!(
            "VELO_COPY_MEMO={memo} child:\n{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.status.success(),
            "the VELO_COPY_MEMO={memo} child failed"
        );
        stdout
            .lines()
            .filter_map(|text_line| {
                ["answer: ", "skip: ", "copy memo "]
                    .iter()
                    .filter_map(|item| text_line.find(item))
                    .min()
                    .map(|location| text_line[location..].to_owned())
            })
            .collect()
    }

    #[test]
    fn an_owned_buffer_inside_the_fed_heap_answers_the_same_through_the_list_memo_as_through_the_table()
     {
        if env::var_os(CHILD).is_some() {
            child();
            return;
        }
        let enabled = run("1");
        let off = run("0");
        if enabled
            .iter()
            .any(|this_enabled| this_enabled.starts_with("skip: "))
        {
            return;
        }
        assert_eq!(enabled.last().map(String::as_str), Some("copy memo on"));
        assert_eq!(off.last().map(String::as_str), Some("copy memo off"));
        assert_eq!(
            enabled[..enabled.len() - 1],
            off[..off.len() - 1],
            "VELO_COPY_MEMO=1 answers every ask as VELO_COPY_MEMO=0 does"
        );
        assert_eq!(enabled.len(), 8);
    }
}

#[cfg(test)]
mod zero_frame_alloc_shadow_tests {
    use super::*;

    #[test]
    fn flights_done_into_handles_inline_and_spilled_ranges() {
        let mut flights = Flights::default();
        for index in 0..12usize {
            let r = (index * 64, (index + 1) * 64);
            flights.0.insert(r, (1, 1));
        }
        flights.0.insert((9000, 9064), (2, 1));
        let mut ask: Vec<(usize, usize)> = (0..12)
            .map(|index| (index * 64, (index + 1) * 64))
            .collect();
        ask.push((9000, 9064));

        // First 4 ranges fit inline (<= 8).
        let mut inline = [(0, 0); 8];
        let mut spilled = Vec::new();
        let done_into_result = flights.done_into(&ask[..4], &mut inline, &mut spilled);
        assert!(spilled.is_empty());
        assert_eq!(&inline[..done_into_result], &ask[..4]);

        // Remaining 9 ranges (8 freed + 1 still held at count=1 -> 8 freed, plus 1 uncounted -> 9 freed) spill.
        let mut ask2 = ask[4..].to_vec();
        ask2.push((9999, 10064));
        let mut inline2 = [(0, 0); 8];
        let mut spilled2 = Vec::new();
        let _ = flights.done_into(&ask2, &mut inline2, &mut spilled2);
        assert_eq!(spilled2.len(), 9);
        assert_eq!(&spilled2[..8], &ask[4..12]);
        assert_eq!(spilled2[8], (9999, 10064));
        assert_eq!(flights.0.get(&(9000, 9064)).copied(), Some((1, 1)));
    }
}
