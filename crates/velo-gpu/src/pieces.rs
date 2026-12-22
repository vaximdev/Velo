//! Buffers of streamed memory on the card: pieces of the layer's own
//! buffers, named by addresses of the layer's.
//!
//! **What the title does.** A buffer object (`title_gpu_buffer`) holds its
//! CPU memory at +0x18 and the address the GPU reads at +0x38 (for bind & 4
//! a constant-view record made from it). The title's `gbuf_create_resource`
//! is the one writer of both for the buffers it creates and those placed in
//! a streamed resource; on the console the two are the same bytes. The
//! streaming allocator's arena (`crate::pager`) holds the system copy of
//! every streamed buffer: the bytes the loader read, final from the place
//! to the release (`crate::streamed`), and a vertex copy's bytes, written
//! at each of its fills.
//!
//! **What is done with it.** The front end replaces `gbuf_create_resource`
//! (`apps/velo` `pieces.rs`): a buffer whose memory lies in the arena
//! gets a piece here ([`make`]), its +0x18 stays the system copy and its
//! +0x38 is the piece's address, and the title's readers of +0x38 as a GPU
//! address (the root view setters, the ray-tracing geometry, its views and
//! resource objects, made from it by the title's own callers) name the
//! piece. Its readers of +0x18 as one are rewritten to read +0x38.
//!
//! - **The address.** A range the front end reserves beside the arena at
//!   start-up, by the same call, and never backs with memory ([`open`]): a
//!   piece's address is a number under the title's 40 bits, held wherever
//!   the title and the layer hold a title address (views, records, the
//!   raw-view directory), told apart by a range test ([`holds`]), and a CPU
//!   access through one faults at once. Each [`LARGE`] bytes of the range
//!   is a slot: a large buffer's, or one of an own buffer's.
//! - **The buffers.** Large buffers: buffers on the card of [`LARGE`]
//!   bytes (one raw-view section, `crate::memory`), which shaders may write
//!   (the compute graph's constants are written by programs), made as they
//!   are needed; pieces take their first [`LARGE`] - [`TAIL`] bytes, so a
//!   read rounded up past a piece at the end (a constant view's size to
//!   256, the packed indices' estimate) stays inside the buffer. A piece
//!   over half of one gets a committed buffer of its own, of its size and
//!   the tail.
//! - **A large buffer's memory** is where its pieces lie. The buffer is a
//!   reserved one (`crate::sparse`, class `Geometry`), its memory mapped in
//!   chunks of [`CHUNK`]: a piece holds the chunks it lies on from its
//!   making until its space is free again, and a chunk no piece holds is
//!   unmapped after the reserved buffers' idle time. So the card holds the
//!   pieces' bytes on [`CHUNK`], not [`LARGE`] bytes a buffer: one drive
//!   had 611 MB of pieces in four large buffers, 1,024 MB. Pieces
//!   are placed first fit, which keeps them low and the chunks few. Where
//!   the host cannot do it (`crate::sparse` has from which tier and why)
//!   the buffer is committed whole.
//! - **A piece** is a range of one: on 256 bytes (a constant view's
//!   alignment), its length the buffer's count times stride rounded up to
//!   256. Free space per large buffer: a first-fit list in 256-byte units.
//! - **Bytes up.** At the making the system copy's bytes are read into
//!   upload memory on the making thread (a placed buffer's are final then);
//!   a vertex copy's go up again at each fill ([`filled`]). The copies go
//!   to the copy queue ahead of the next host submission, which runs behind
//!   them (`Host::pieces_send`, [`take`]). Upload bytes waiting are bounded
//!   ([`MOST`]): a making past the bound waits for a submission to take
//!   them, at most a second. The table's lock protects the table: upload
//!   memory is made with no lock held and installed under the lock
//!   afterwards ([`upload`]).
//! - **A piece lives as long as its buffer object.** It is made where the
//!   title makes the object's resource (`gbuf_create_resource`) and
//!   released where the title ends it: `gbuf_release`, which every buffer
//!   class's destructor reaches while the object has memory or a resource,
//!   and which the title also calls on an object it will make again
//!   ([`ended`], told by the front end's detour). Some placed objects the
//!   title never ends: their headers are file data in a chunk, gone when
//!   the chunk is used again.
//!   Those are released
//!   with the system copy: every piece whose system range meets memory the
//!   streaming allocator takes back, a block or a small page's slots
//!   (`crate::pager`, [`released`]), whatever the memory was handed out
//!   for. A released piece's space, and an own buffer's slots, are free
//!   again once the host submissions started before the release have
//!   finished. The title releases memory and waits for no GPU work, and
//!   nothing of its ties a release to the lists that name the buffer:
//!   a list it recorded before a release and sends after the rest reads
//!   what the space holds by then, as the console's card reads memory the
//!   title has freed.
//! - **Several buffer objects over the same bytes.** The title makes more
//!   than one buffer object over one range, or over a part of another's (a
//!   geometry's vertex buffer and its meshlet descriptors' buffers; the
//!   instance lists of map data, each a part of the data another object
//!   holds). Each object has a piece of its own, with the bytes as they
//!   are at its making: nothing is concluded from two objects' addresses
//!   meeting, as nothing tells whether the earlier one is still the
//!   title's. The title's CPU code writes no placed buffer's bytes after
//!   the load, so the copies are equal; a program's write through one
//!   object is not seen through another (the compute graph's constants,
//!   the one place the title does that, name their source's piece:
//!   [`alias_source`]). The makings over bytes a live piece has are
//!   counted, with those bytes.
//! - **Found** by address (a bind; the layer's reads, [`system`]), by
//!   system range (the release, the fills) and by buffer object (the
//!   compute graph's constants, [`alias_source`]).
//!
//! **A bind.** Each large or own buffer has one host copy object
//! (`Shadow::pieces`), owned (the card's memory is the only holder) and
//! never refreshed; `crate::shadow` `found` answers an address in the range
//! with it ([`answer`]) before anything else, so every path that reaches
//! the card through a title address serves pieces with no change. Shader
//! writes declared into one mark the piece ([`gpu_written`]): it is the
//! GPU's from then on, and nothing is copied back.
//!
//! **Where the layer itself reads or writes memory at an address it was
//! given**, a piece's address is not memory. A read goes to the piece's
//! system copy ([`readable`]), counted when a program was declared to
//! write the piece; a write is refused and counted ([`refused`]); none is
//! expected. A copy to or from a piece is made on the card (`crate::list`
//! `copy_owned`).
//!
//! Diagnostics builds count it in the frame lines ([`report`]), with the
//! title's premises the design rests on.

use crate::cardmem;
use crate::descriptor::stage;
use crate::host;
use crate::host::CopyClass;
use crate::host::CopyUp;
use crate::host::FastMap;
use crate::host::PooledUpload;
use crate::hostmem::Pool;
use crate::pager;
use crate::perf_flags;
use crate::shadow::Found;
use crate::sparse;
use crate::sparse::Class;
use crate::sparse::Sparse;
use std::collections::{BTreeMap, VecDeque};
use std::mem;
use std::slice;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::RwLockReadGuard;
use std::sync::RwLockWriteGuard;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use windows::Win32;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::shadow::Shadow;

/// A large buffer's bytes, and a slot of the address range.
pub(crate) const LARGE: u64 = 256 << 20;
/// The bytes at the end of every buffer no piece takes.
const TAIL: u64 = 1 << 20;
/// A piece's alignment and unit.
const UNIT: u64 = 256;
/// The units of a large buffer pieces may take.
const UNITS: u32 = ((LARGE - TAIL) / UNIT) as u32;
/// Match the dedicated-memory threshold in `sparse::Sparse::new`.
const WARM_SPARE_VRAM: u64 = 19_968 << 20;
const WARM_SPARE_GRACE: Duration = Duration::from_secs(5);
const RECLAIM_FLAG: &str = "VELO_PIECES_RECLAIM";
static AMPLE_CARD: OnceLock<bool> = OnceLock::new();
/// A piece over this many bytes gets a buffer of its own.
const OWN: u64 = LARGE / 2;
/// The bytes of a large buffer that get their memory together: large enough
/// that the pieces made and released each frame map and unmap few of them
/// (a mapping is an operation on the graphics queue, which the copy queue
/// then waits for: `Host::copies_behind_tiles`), small against what a
/// buffer holds.
const CHUNK: u64 = 4 << 20;
/// Upload memory is cut from buffers of this size; a request over
/// [`OWN_UPLOAD`] gets a buffer of its own.
const UPLOAD: u64 = 32 << 20;
const OWN_UPLOAD: u64 = 8 << 20;
/// The most upload bytes that wait for a submission before a making waits.
const MOST: u64 = 256 << 20;
/// The arena's bytes one entry of the index by system copy stands for.
const REACH: usize = 1 << 16;

/// The reserved range: start and length (0 before [`open`]).
static RANGE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The address range `[base, base + len)` was reserved for pieces (by the
/// front end, beside the arena, before the title runs).
pub fn open(base: usize, len: usize) {
    let slots = len as u64 / LARGE;
    RANGE[0].store(base as u64, Relaxed);
    RANGE[1].store(slots * LARGE, Relaxed);
    let previous = SHADOWS.reset(slots as usize);
    drop(previous);
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{:#x}", slots * LARGE),
        slots,
        "pieces: buffers of streamed memory are named by addresses in this range"
    );
}

/// The address range could not be reserved: no buffer gets a piece (said).
pub fn not_reserved(len: usize) {
    tracing::warn!(
        len = format_args!("{len:#x}"),
        "pieces: their address range could not be reserved; streamed buffers are served from title memory"
    );
}

/// Whether `[at, at + len)` starts in the range of pieces' addresses.
#[inline]
pub fn holds(location: u64, length: u64) -> bool {
    let _ = length;
    let (base, size) = (RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
    location.wrapping_sub(base) < size
}

/// The classes of buffer objects a piece is counted by: the vtables of a
/// buffer placed in a streamed resource (`gbuf_place_from_resource`) and of
/// a vertex buffer (`gbuf_vertex_buffer_create`; in the arena, a vertex
/// copy's). Set by the front end before the title runs.
static CLASSES: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

pub fn classes(positioned: usize, vertex: usize) {
    CLASSES[0].store(positioned, Relaxed);
    CLASSES[1].store(vertex, Relaxed);
}

/// A piece's kind, by its buffer object's class; for the report only.
/// The class of placed buffers is also that of the title's plain buffer
/// objects whose bind has no vertex, index or constant bit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Placed = 0,
    VertexCopy = 1,
    Other = 2,
}

#[cfg(feature = "diagnostics")]
const KINDS: [&str; 3] = ["placed", "vertex copy", "other"];

fn kind_of(vtable: usize) -> Kind {
    if vtable != 0 && vtable == CLASSES[0].load(Relaxed) {
        Kind::Placed
    } else if vtable != 0 && vtable == CLASSES[1].load(Relaxed) {
        Kind::VertexCopy
    } else {
        Kind::Other
    }
}

struct Piece {
    /// Which making this is (a copy queued for an older one is dropped).
    id: u64,
    /// The slot of its buffer, its offset there and its bytes (on 256).
    slot: u32,
    offset: u64,
    len: u64,
    /// The system copy: the buffer object's memory, and the bytes it uses
    /// (count x stride).
    system: usize,
    used: usize,
    object: usize,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    bind: u16,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    kind: Kind,
    /// A program was declared to write it.
    written: bool,
    /// The chunks of its buffer it lies on, where the buffer is a reserved
    /// one: they keep their memory while this is held.
    span: Option<crate::sparse::Span>,
    /// A bind was answered from it (diagnostics).
    #[cfg(feature = "diagnostics")]
    bound: bool,
}

impl Piece {
    fn meets(&self, number: usize, this_number: usize) -> bool {
        self.system < this_number && number < self.system + self.used.max(1)
    }
}

/// A buffer of pieces: a large one (its free units) or one of its own.
struct Buffer {
    resource: ID3D12Resource,
    /// The slots it takes.
    slots: u32,
    /// A large buffer's free units: first unit → units, apart.
    free: Option<BTreeMap<u32, u32>>,
    /// A large buffer that is a reserved one: its memory follows its
    /// pieces' spans.
    sparse: Option<Arc<Sparse>>,
    /// Units removed from the free list by a make running outside STATE.
    reserved_units: u32,
    live_units: u32,
    resting_units: u32,
    empty_since: Option<Instant>,
}

impl Buffer {
    fn is_empty_whole(&self) -> bool {
        self.reserved_units == 0
            && self.live_units == 0
            && self.resting_units == 0
            && self.sparse.is_none()
            && self
                .free
                .as_ref()
                .is_some_and(|free| free.get(&0) == Some(&UNITS))
    }
}

/// What waits for the submissions started at a release to finish.
enum Rest {
    /// Units of a large buffer, with the chunks the piece held: a list
    /// started before the release may still read them.
    Units(u32, u32, u32, Option<crate::sparse::Span>),
    /// An own buffer's slots.
    Own(u32),
}

struct Upload {
    upload: Arc<PooledUpload>,
    used: u64,
}

/// Objects removed from `State` during [`State::settle`] to be dropped
/// after releasing `STATE` (and offloaded to `velo-reaper` on the submit path).
#[allow(dead_code)]
enum SettledDrop {
    Span(crate::sparse::Span),
    Shadows(Vec<ShadowSlot>),
    Buffer(Buffer, Vec<ShadowSlot>),
}
// SAFETY: `ID3D12Resource`, `Sparse`, and `Span` are free-threaded / Send.
unsafe impl Send for SettledDrop {}

struct RawOwn {
    slot: u32,
    buffer: Buffer,
    pins: Vec<Arc<RawBacking>>,
}

#[derive(Default)]
struct State {
    /// By first slot.
    buffers: BTreeMap<u32, Buffer>,
    /// Slots taken, by any buffer.
    taken: Vec<bool>,
    /// By address.
    pieces: BTreeMap<u64, Piece>,
    /// By each [`REACH`] bytes of the arena its system copy meets (pieces'
    /// system ranges may meet each other's).
    by_system: FastMap<usize, Vec<u64>>,
    /// A buffer object's piece.
    by_object: FastMap<usize, u64>,
    resting: VecDeque<(u64, Rest)>,
    /// Slots that just became empty, the warm spare, or raw-mapped empties.
    empty_whole: Vec<u32>,
    /// Newly settled own buffers, ready to detach.
    settled_own: Vec<u32>,
    /// Detached own buffers whose directory entries still reserve their slots.
    raw_own: Vec<RawOwn>,
    /// A new candidate or warm spare needs a submission to check it.
    check_empty: bool,
    /// Detached buffers and their slots, waiting for the last readers.
    retiring: VecDeque<(u64, u32, u32, SettledDrop)>,
    /// Copies waiting for the next submission.
    copies: Vec<CopyUp>,
    /// Bytes in queued copies plus bytes reserved by upload writers.
    bytes: u64,
    /// The part of `bytes` that has yet to become a queued copy.
    reserved_bytes: u64,
    upload: Option<Upload>,
    next_id: u64,
    large_made: u64,
    own_made: u64,
    /// Units reserved for large-buffer takes that have not published a piece yet.
    reserved_units: u64,
}
// SAFETY: D3D12 objects are free-threaded; the upload mapping is written
// only by the thread that cut its range.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Lock-free mirrors so [`take`] skips `STATE` when idle.
static HAS_COPIES: AtomicBool = AtomicBool::new(false);
static NEXT_REST: AtomicU64 = AtomicU64::new(u64::MAX);
static CHECK_EMPTY: AtomicBool = AtomicBool::new(false);
static RAW_PINS_CHANGED: AtomicBool = AtomicBool::new(false);
/// Signalled when a submission drains copies or a writer cancels an upload.
static DRAINED: Condvar = Condvar::new();

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Default)]
pub(crate) struct VramSnapshot {
    pub(crate) whole_256m_total: usize,
    pub(crate) whole_256m_empty: usize,
    pub(crate) reserved_units: u64,
}

pub(crate) fn vram_snapshot() -> VramSnapshot {
    let lock_guard = state();
    let Some(current_state) = lock_guard.as_ref() else {
        return VramSnapshot::default();
    };
    current_state.vram_snapshot()
}

struct ShadowSlot<T = Shadow> {
    shadow: Arc<T>,
    raw: OnceLock<Arc<RawBacking>>,
    /// True only for permanent sparse large arenas (`large && sparse.is_some()`),
    /// which `reclaim_empty` never detaches. Reclaimable whole 256 MiB buffers
    /// (`sparse.is_none()`) and transient `Own` buffers (`!large`) stay `false`
    /// so idle threads never pin reclaimable VRAM in TLS.
    cacheable: bool,
}

#[derive(Default)]
struct RawBacking {
    pins: AtomicUsize,
}

impl RawBacking {
    fn is_mapped(&self) -> bool {
        self.pins.load(Ordering::Acquire) != 0
    }
}

/// Kept until the raw directory clears its pages for this backing. The
/// token has no lock-taking destructor.
pub(crate) struct RawPin {
    backing: Arc<RawBacking>,
}

impl Drop for RawPin {
    fn drop(&mut self) {
        if self.backing.pins.fetch_sub(1, Ordering::AcqRel) == 1 {
            RAW_PINS_CHANGED.store(true, Ordering::Release);
        }
    }
}

#[repr(align(64))]
struct Aligned<T>(T);

#[cfg(any(not(feature = "diagnostics"), test))]
const SHADOW_CACHE_SLOTS: usize = 64;

#[cfg(any(not(feature = "diagnostics"), test))]
enum CachedShadow<T> {
    Permanent(std::rc::Rc<Arc<T>>),
    Transient(std::sync::Weak<T>),
    Empty,
}

#[cfg(any(not(feature = "diagnostics"), test))]
struct CachedShadowSlot<T> {
    slot: u32,
    shadow: CachedShadow<T>,
}

#[cfg(any(not(feature = "diagnostics"), test))]
struct PieceShadowCache<T> {
    epoch: u64,
    slots: [Option<CachedShadowSlot<T>>; SHADOW_CACHE_SLOTS],
}

#[cfg(any(not(feature = "diagnostics"), test))]
impl<T> PieceShadowCache<T> {
    const fn new(epoch: u64) -> Self {
        Self {
            epoch,
            slots: [const { None }; SHADOW_CACHE_SLOTS],
        }
    }
}

#[cfg(any(not(feature = "diagnostics"), test))]
#[derive(Debug)]
enum ShadowHit<T> {
    Kept(std::rc::Rc<Arc<T>>),
    Shared(Arc<T>),
}

/// Epoch-validated slot table for piece buffer host copies.
///
/// Permanent sparse large arenas (`cacheable == true`) are cached per-thread
/// in TLS as `Rc<Arc<Shadow>>` so the 8 Subrender threads avoid both the
/// global `RwLock` and shared `Arc` refcount cache-line bouncing on every
/// `shadow::found()`. Reclaimable whole buffers and transient `Own` buffers
/// (`cacheable == false`) return `Found::Shared` without pinning in TLS.
struct PieceShadowTable<T = Shadow> {
    slots: RwLock<Vec<Option<ShadowSlot<T>>>>,
    epoch: Aligned<AtomicU64>,
}

impl<T> Default for PieceShadowTable<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> PieceShadowTable<T> {
    const fn new() -> Self {
        Self {
            slots: RwLock::new(Vec::new()),
            epoch: Aligned(AtomicU64::new(1)),
        }
    }

    #[cfg(test)]
    fn from_slots(slots: Vec<Option<ShadowSlot<T>>>) -> Self {
        Self {
            slots: RwLock::new(slots),
            epoch: Aligned(AtomicU64::new(1)),
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, Vec<Option<ShadowSlot<T>>>> {
        self.slots.read().unwrap_or_else(|error| error.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, Vec<Option<ShadowSlot<T>>>> {
        self.slots
            .write()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn reset(&self, total: usize) -> Vec<Option<ShadowSlot<T>>> {
        let mut slots = self.write();
        let previous = mem::replace(&mut *slots, (0..total).map(|_| None).collect());
        invalidate_shadow_cache(&self.epoch.0);
        previous
    }

    fn set_range_with(
        &self,
        begin: u32,
        total: u32,
        value: Arc<T>,
        cacheable: bool,
        after_write: impl FnOnce(),
    ) -> Vec<ShadowSlot<T>> {
        let mut displaced = Vec::new();
        let mut slots = self.write();
        for index in begin..begin + total {
            if let Some(slot) = slots.get_mut(index as usize)
                && let Some(previous) = slot.replace(ShadowSlot {
                    shadow: Arc::clone(&value),
                    raw: OnceLock::new(),
                    cacheable,
                })
            {
                displaced.push(previous);
            }
        }
        invalidate_shadow_cache(&self.epoch.0);
        after_write();
        displaced
    }

    fn detach_locked(
        &self,
        shadows: &mut [Option<ShadowSlot<T>>],
        slot: u32,
        slots: u32,
    ) -> Vec<ShadowSlot<T>> {
        detach_shadows(shadows, &self.epoch.0, slot, slots)
    }

    fn get_shared(&self, slot: u32) -> Option<Arc<T>> {
        self.read()
            .get(slot as usize)?
            .as_ref()
            .map(|record| Arc::clone(&record.shadow))
    }

    #[cfg(any(not(feature = "diagnostics"), test))]
    #[inline]
    fn lookup(
        &self,
        slot: u32,
        tls: &std::cell::RefCell<PieceShadowCache<T>>,
    ) -> Option<ShadowHit<T>> {
        let epoch = self.epoch.0.load(Ordering::Acquire);
        let index = slot as usize & (SHADOW_CACHE_SLOTS - 1);
        {
            let cache = tls.borrow();
            if epoch != u64::MAX
                && cache.epoch == epoch
                && let Some(record) = &cache.slots[index]
                && record.slot == slot
            {
                match &record.shadow {
                    CachedShadow::Permanent(permanent) => {
                        return Some(ShadowHit::Kept(std::rc::Rc::clone(permanent)));
                    }
                    CachedShadow::Transient(weak) => {
                        let shadow = weak.upgrade();
                        drop(cache);
                        if let Some(shadow) = shadow
                            && self.epoch.0.load(Ordering::Acquire) == epoch
                        {
                            return Some(ShadowHit::Shared(shadow));
                        }
                    }
                    CachedShadow::Empty => return None,
                }
            }
        }
        self.lookup_miss(slot, index, tls)
    }

    #[cfg(any(not(feature = "diagnostics"), test))]
    #[cold]
    #[inline(never)]
    fn lookup_miss(
        &self,
        slot: u32,
        index: usize,
        tls: &std::cell::RefCell<PieceShadowCache<T>>,
    ) -> Option<ShadowHit<T>> {
        let (record, read_epoch) = {
            let slots = self.read();
            let read_epoch = self.epoch.0.load(Ordering::Acquire);
            let record = slots
                .get(slot as usize)
                .and_then(|this_slot| this_slot.as_ref())
                .map(|record| (Arc::clone(&record.shadow), record.cacheable));
            (record, read_epoch)
        };
        let (shadow, hit) = match record {
            Some((shadow, true)) => {
                let rc = std::rc::Rc::new(shadow);
                (
                    CachedShadow::Permanent(std::rc::Rc::clone(&rc)),
                    Some(ShadowHit::Kept(rc)),
                )
            }
            Some((shadow, false)) => (
                CachedShadow::Transient(Arc::downgrade(&shadow)),
                Some(ShadowHit::Shared(shadow)),
            ),
            None => (CachedShadow::Empty, None),
        };
        let (stale, displaced) = {
            let mut cache = tls.borrow_mut();
            // Release the previous generation's permanent owners on the first
            // miss after a mutation, even if their slots are never looked up again.
            let stale = (cache.epoch != read_epoch)
                .then(|| mem::replace(&mut *cache, PieceShadowCache::new(read_epoch)));
            let displaced = cache.slots[index].replace(CachedShadowSlot { slot, shadow });
            (stale, displaced)
        };
        drop((stale, displaced));
        hit
    }
}

type ShadowSlots = PieceShadowTable<Shadow>;
/// The host copy of each slot, read at binds without the state's lock.
static SHADOWS: ShadowSlots = PieceShadowTable::new();

#[cfg(not(feature = "diagnostics"))]
thread_local! {
    static PIECE_CACHE: std::cell::RefCell<PieceShadowCache<Shadow>> =
        const { std::cell::RefCell::new(PieceShadowCache::new(0)) };
}

pub(crate) fn pin_raw(address: u64, shadow: &Arc<Shadow>) -> Option<RawPin> {
    if !holds(address, 1) {
        return None;
    }
    pin_raw_slot(&SHADOWS, slot_of(address), shadow)
}

fn pin_raw_slot(shadows: &ShadowSlots, slot: u32, shadow: &Arc<Shadow>) -> Option<RawPin> {
    let shadows = shadows.read();
    let record = shadows.get(slot as usize)?.as_ref()?;
    // The raw directory may have found this copy just before it detached.
    // The read lock prevents detachment between this check and taking a pin.
    Arc::ptr_eq(&record.shadow, shadow).then(|| {
        let backing = record.raw.get_or_init(Arc::default).clone();
        backing.pins.fetch_add(1, Ordering::Release);
        RawPin { backing }
    })
}

fn slot_of(address: u64) -> u32 {
    ((address - RANGE[0].load(Relaxed)) / LARGE) as u32
}

fn slot_address(slot: u32) -> u64 {
    RANGE[0].load(Relaxed) + u64::from(slot) * LARGE
}

fn reclaim_grace(ample: bool, space_left: Option<u64>) -> Option<Duration> {
    static ON: OnceLock<bool> = OnceLock::new();
    perf_flags::env_bool_default_on(&ON, RECLAIM_FLAG, "empty whole geometry buffer reclaim")
        .then_some(
            if ample && space_left.is_some_and(|raw_bytes| raw_bytes >= LARGE) {
                WARM_SPARE_GRACE
            } else {
                Duration::ZERO
            },
        )
}

fn raw_mapped(shadows: &[Option<ShadowSlot>], slot: u32, slots: u32) -> bool {
    (slot..slot + slots).any(|index| {
        shadows
            .get(index as usize)
            .and_then(Option::as_ref)
            .and_then(|record| record.raw.get())
            .is_some_and(|backing| backing.is_mapped())
    })
}

// Writers hold the slots write lock. At saturation, permanently bypass TLS
// hits so that even a dormant reader can never match a recycled generation.
fn invalidate_shadow_cache(epoch: &AtomicU64) {
    epoch.store(
        epoch.load(Ordering::Relaxed).saturating_add(1),
        Ordering::Release,
    );
}

fn detach_shadows<T>(
    shadows: &mut [Option<ShadowSlot<T>>],
    epoch: &AtomicU64,
    slot: u32,
    slots: u32,
) -> Vec<ShadowSlot<T>> {
    let detached = (slot..slot + slots)
        .filter_map(|index| shadows.get_mut(index as usize)?.take())
        .collect();
    invalidate_shadow_cache(epoch);
    let begin = slot_address(slot);
    stage::changed(begin, begin + u64::from(slots) * LARGE);
    detached
}

impl State {
    fn vram_snapshot(&self) -> VramSnapshot {
        let mut snapshot = VramSnapshot {
            reserved_units: self.reserved_units,
            ..VramSnapshot::default()
        };
        for buffer in self
            .buffers
            .values()
            .filter(|this_buffer| this_buffer.sparse.is_none() && this_buffer.free.is_some())
        {
            snapshot.whole_256m_total += 1;
            snapshot.whole_256m_empty += usize::from(buffer.is_empty_whole());
        }
        snapshot
    }

    /// The piece holding `address`.
    fn at(&self, address: u64) -> Option<(&u64, &Piece)> {
        self.pieces
            .range(..=address)
            .next_back()
            .filter(|(a, p)| address < **a + p.len.max(UNIT))
    }

    /// Live pieces whose system range meets `[a, b)`, by address.
    fn meeting(&self, number: usize, this_number: usize) -> Vec<u64> {
        let mut located = Vec::new();
        for part in number / REACH..=(this_number.max(number + 1) - 1) / REACH {
            let Some(there) = self.by_system.get(&part) else {
                continue;
            };
            located.extend(there.iter().copied().filter(|address| {
                self.pieces
                    .get(address)
                    .is_some_and(|piece| piece.meets(number, this_number))
            }));
        }
        located.sort_unstable();
        located.dedup();
        located
    }

    fn take_for_release(&mut self, number: usize, this_number: usize) -> Vec<u64> {
        if !number.is_multiple_of(REACH)
            || !this_number.is_multiple_of(REACH)
            || this_number <= number
        {
            return self.meeting(number, this_number);
        }
        let mut located = Vec::new();
        for piece in number / REACH..this_number / REACH {
            if let Some(page) = self.by_system.remove(&piece) {
                located.extend(page);
            }
        }
        located.sort_unstable();
        located.dedup();
        located
    }

    /// What waited for submissions that have now finished is free again.
    /// Returns detached buffers/spans so the caller drops them outside `STATE`.
    fn settle(&mut self, trim_whole: bool) -> Vec<SettledDrop> {
        let raw_changed = trim_whole && RAW_PINS_CHANGED.swap(false, Ordering::AcqRel);
        let finished = host::finished();
        let mut discarded = Vec::new();
        self.settle_rests(finished, &mut discarded);
        if !self.settled_own.is_empty() {
            self.settle_own(&SHADOWS, host::started, &mut discarded);
        }
        if raw_changed {
            self.retire_unmapped_own(host::started);
        }
        if trim_whole && (self.check_empty || raw_changed) && !self.empty_whole.is_empty() {
            // The cached budget snapshot is lock-free. Adapter memory was
            // queried off-lock at whole-buffer creation.
            let grace = reclaim_grace(AMPLE_CARD.get() == Some(&true), cardmem::room().1);
            self.check_empty = self.reclaim_empty(Instant::now(), grace, &SHADOWS, host::started);
        }
        self.finish_retiring(finished, &mut discarded);
        self.publish_next_rest();
        self.publish_check_empty();
        discarded
    }

    fn settle_rests(&mut self, finished: u64, discarded: &mut Vec<SettledDrop>) {
        while self
            .resting
            .front()
            .is_some_and(|value| value.0 <= finished)
        {
            let Some((_, remainder)) = self.resting.pop_front() else {
                break;
            };
            add(SETTLED, 1);
            match remainder {
                Rest::Units(slot, first, n, span) => {
                    let buffer = self
                        .buffers
                        .get_mut(&slot)
                        .expect("resting units hold their buffer");
                    give(
                        buffer
                            .free
                            .as_mut()
                            .expect("resting units belong to a large buffer"),
                        first,
                        n,
                    );
                    buffer.resting_units -= n;
                    if buffer.is_empty_whole() {
                        self.empty_whole.push(slot);
                        self.check_empty = true;
                    }
                    if let Some(span) = span {
                        discarded.push(SettledDrop::Span(span));
                    }
                }
                Rest::Own(slot) => self.settled_own.push(slot),
            }
        }
    }

    fn settle_own(
        &mut self,
        shadows: &ShadowSlots,
        started: impl Fn() -> u64,
        discarded: &mut Vec<SettledDrop>,
    ) {
        let mut lock_guard = shadows.write();
        for slot in self.settled_own.drain(..) {
            let remove_result = self.buffers.remove(&slot).expect("settled own buffer");
            let slots = remove_result.slots;
            let detached = shadows.detach_locked(&mut lock_guard, slot, slots);
            let bindings = detached.iter().filter_map(|record| record.raw.get());
            let was_raw = bindings.clone().next().is_some();
            let pins: Vec<_> = bindings
                .filter(|backing| backing.is_mapped())
                .cloned()
                .collect();
            if !pins.is_empty() {
                // The old directory entries keep their backing. Let go of
                // the table's shadows so Memory can still give back orphans.
                self.raw_own.push(RawOwn {
                    slot,
                    buffer: remove_result,
                    pins,
                });
                discarded.push(SettledDrop::Shadows(detached));
            } else if was_raw {
                self.retiring.push_back((
                    started(),
                    slot,
                    slots,
                    SettledDrop::Buffer(remove_result, detached),
                ));
            } else {
                self.taken[slot as usize..(slot + slots) as usize].fill(false);
                discarded.push(SettledDrop::Buffer(remove_result, detached));
            }
        }
    }

    fn retire_unmapped_own(&mut self, started: impl Fn() -> u64) {
        for owned in self
            .raw_own
            .extract_if(.., |owned| owned.pins.iter().all(|pin| !pin.is_mapped()))
        {
            // Once detached, this backing cannot gain any new raw pins.
            self.retiring.push_back((
                started(),
                owned.slot,
                owned.buffer.slots,
                SettledDrop::Buffer(owned.buffer, Vec::new()),
            ));
        }
    }

    fn reclaim_empty(
        &mut self,
        current_time: Instant,
        grace: Option<Duration>,
        shadows: &ShadowSlots,
        started: impl Fn() -> u64,
    ) -> bool {
        let Some(grace) = grace else {
            self.empty_whole.clear();
            return false;
        };
        // This runs under STATE after settling completed spans. Recheck
        // all three counts before stamping or detaching any candidate.
        self.empty_whole.retain(|slot| {
            let buffer = self
                .buffers
                .get_mut(slot)
                .expect("an empty candidate has a buffer");
            if buffer.is_empty_whole() {
                buffer.empty_since.get_or_insert(current_time);
                true
            } else {
                buffer.empty_since = None;
                false
            }
        });
        let warm = |slot: &u32| {
            let since = self.buffers[slot]
                .empty_since
                .expect("stamped empty buffer");
            current_time.saturating_duration_since(since) < grace
        };
        {
            let lock_guard = shadows.read();
            let mut eligible = self
                .empty_whole
                .iter()
                .filter(|slot| !raw_mapped(&lock_guard, **slot, 1));
            let Some(first) = eligible.next() else {
                return false;
            };
            if warm(first) && eligible.next().is_none() {
                return true;
            }
        }
        // Memory can pin a slot under a read lock, but never while we
        // decide what to detach. This path never takes the Memory lock.
        let mut lock_guard = shadows.write();
        self.empty_whole
            .sort_unstable_by_key(|slot| (self.buffers[slot].empty_since, *slot));
        let spare = self
            .empty_whole
            .iter()
            .rev()
            .copied()
            .find(|slot| warm(slot) && !raw_mapped(&lock_guard, *slot, 1));
        self.empty_whole.retain(|&slot| {
            if spare == Some(slot) || raw_mapped(&lock_guard, slot, 1) {
                return true;
            }
            let remove_result = self
                .buffers
                .remove(&slot)
                .expect("reclaiming an empty buffer");
            let detached = SettledDrop::Buffer(
                remove_result,
                shadows.detach_locked(&mut lock_guard, slot, 1),
            );
            // Readers can start while a spare is warm. Take their stamp
            // after invalidating the old backing, before freeing its slot.
            self.retiring.push_back((started(), slot, 1, detached));
            false
        });
        spare.is_some()
    }

    fn finish_retiring(&mut self, finished: u64, discarded: &mut Vec<SettledDrop>) {
        while self
            .retiring
            .front()
            .is_some_and(|value| value.0 <= finished)
        {
            let Some((_, slot, slots, buffer)) = self.retiring.pop_front() else {
                break;
            };
            self.unreserve_slots(slot, slots);
            discarded.push(buffer);
        }
    }

    fn next_rest(&self) -> u64 {
        self.resting
            .front()
            .map_or(u64::MAX, |value| value.0)
            .min(self.retiring.front().map_or(u64::MAX, |value| value.0))
    }

    fn publish_next_rest(&self) {
        NEXT_REST.store(self.next_rest(), Ordering::Release);
    }

    fn publish_check_empty(&self) {
        CHECK_EMPTY.store(
            self.check_empty && !self.empty_whole.is_empty(),
            Ordering::Release,
        );
    }

    /// The first run of `n` free slots.
    fn free_slots(&self, number: u32) -> Option<u32> {
        let mut run = 0;
        for (index, &t) in self.taken.iter().enumerate() {
            run = if t { 0 } else { run + 1 };
            if run == number {
                return Some(index as u32 + 1 - number);
            }
        }
        None
    }

    /// Reserves `slots` contiguous slots in `self.taken` so the D3D12 buffer
    /// can be created without holding `STATE` (#100).
    fn reserve_slots(&mut self, slots: u32) -> Option<u32> {
        if self.taken.is_empty() {
            self.taken = vec![false; (RANGE[1].load(Relaxed) / LARGE) as usize];
        }
        let Some(slot) = self.free_slots(slots) else {
            add(NO_SLOT, 1);
            said_once(
                &SAID_SLOTS,
                "pieces: their address range is full; buffers made from now on are served from title memory (said once; counted)",
            );
            return None;
        };
        for index in slot..slot + slots {
            self.taken[index as usize] = true;
        }
        Some(slot)
    }

    fn unreserve_slots(&mut self, slot: u32, slots: u32) {
        for index in slot..slot + slots {
            if let Some(t) = self.taken.get_mut(index as usize) {
                *t = false;
            }
        }
    }

    /// Publishes an already-allocated buffer into `SHADOWS` and `self.buffers`,
    /// taking `take_n` initial units when `large` is true.
    fn publish_buffer(
        &mut self,
        slot: u32,
        slots: u32,
        resource: ID3D12Resource,
        shadow: Arc<Shadow>,
        sparse: Option<Arc<Sparse>>,
        large: bool,
        take_n: u32,
    ) {
        let cacheable = large && sparse.is_some();
        let begin = slot_address(slot);
        let displaced = SHADOWS.set_range_with(slot, slots, shadow, cacheable, || {
            for index in slot..slot + slots {
                self.taken[index as usize] = true;
            }
            stage::changed(begin, begin + u64::from(slots) * LARGE);
        });
        drop(displaced);
        let free = large.then(|| {
            let mut mapping = BTreeMap::from([(0, UNITS)]);
            if take_n > 0 {
                let first = take_units(&mut mapping, take_n);
                debug_assert_eq!(first, Some(0));
            }
            mapping
        });
        self.buffers.insert(
            slot,
            Buffer {
                resource,
                slots,
                free,
                sparse,
                reserved_units: 0,
                live_units: take_n,
                resting_units: 0,
                empty_since: None,
            },
        );
        if large {
            self.large_made += 1;
            add(LARGE_MADE, 1);
        } else {
            self.own_made += 1;
            add(OWN_MADE, 1);
        }
    }

    /// Tries to reserve `n` contiguous units inside an existing large buffer,
    /// returning `(slot, first, sparse)` so any sparse tile-heap allocation runs
    /// outside `STATE` (#100).
    fn reserve_existing_units(&mut self, number: u32) -> Option<(u32, u32, Option<Arc<Sparse>>)> {
        for (&slot, b) in &mut self.buffers {
            let was_empty = b.is_empty_whole();
            let Some(free) = b.free.as_mut() else {
                continue;
            };
            if let Some(first) = take_units(free, number) {
                b.reserved_units += number;
                self.reserved_units += u64::from(number);
                b.empty_since = None;
                if was_empty {
                    self.empty_whole.retain(|&empty| empty != slot);
                }
                return Some((slot, first, b.sparse.clone()));
            }
        }
        None
    }

    fn cancel_units(&mut self, slot: u32, first: u32, number: u32) {
        let buffer = self
            .buffers
            .get_mut(&slot)
            .expect("reserved units hold their buffer");
        give(
            buffer
                .free
                .as_mut()
                .expect("reserved units belong to a large buffer"),
            first,
            number,
        );
        buffer.reserved_units -= number;
        self.reserved_units -= u64::from(number);
        if buffer.is_empty_whole() {
            self.empty_whole.push(slot);
            self.check_empty = true;
        }
    }

    fn publish_units(&mut self, slot: u32, number: u32) {
        let buffer = self
            .buffers
            .get_mut(&slot)
            .expect("reserved units hold their buffer");
        buffer.reserved_units -= number;
        buffer.live_units += number;
        self.reserved_units -= u64::from(number);
    }

    /// The piece at `address` is released: its space rests until the
    /// submissions started now have finished, and the staged views' entries
    /// of the views the title made of it end
    /// (`crate::descriptor::stage::left`).
    fn release(&mut self, address: u64) {
        self.release_at(address, host::started);
        self.publish_next_rest();
    }

    fn release_at(&mut self, address: u64, started: impl FnOnce() -> u64) {
        let Some(p) = self.pieces.remove(&address) else {
            return;
        };
        stage::left(address, address + p.len.max(1));
        for piece in p.system / REACH..=(p.system + p.used.max(1) - 1) / REACH {
            if let Some(there) = self.by_system.get_mut(&piece) {
                there.retain(|&this_there| this_there != address);
                if there.is_empty() {
                    self.by_system.remove(&piece);
                }
            }
        }
        if self.by_object.get(&p.object) == Some(&address) {
            self.by_object.remove(&p.object);
        }
        let started = started();
        let buffer = self
            .buffers
            .get_mut(&p.slot)
            .expect("a live piece holds its buffer");
        let remainder = if buffer.free.is_none() {
            Rest::Own(p.slot)
        } else {
            let n = (p.len / UNIT) as u32;
            buffer.live_units -= n;
            buffer.resting_units += n;
            Rest::Units(p.slot, (p.offset / UNIT) as u32, n, p.span)
        };
        self.resting.push_back((started, remainder));
    }

    /// `len` bytes of upload memory, cut from the current upload buffer, or
    /// what must be made first. `made`, memory made for an earlier `Want`
    /// of the same `len`: a buffer of its own is taken; an upload buffer
    /// replaces the current one only if that still lacks room. What is not
    /// used any more (the made buffer, or the one it replaced) is handed
    /// back, to be let go after the lock.
    fn cut(&mut self, length: u64, created: Option<Made>) -> Result<(Cut, Option<Made>), Want> {
        if length > OWN_UPLOAD {
            return match created {
                Some(Made::Own(upload)) => {
                    let payload = upload.data();
                    Ok(((upload, 0, payload), None))
                }
                _ => Err(Want::Own(length)),
            };
        }
        let len16 = length.next_multiple_of(16);
        let spare = if self
            .upload
            .as_ref()
            .is_none_or(|this_upload| this_upload.used + len16 > UPLOAD)
        {
            match created {
                Some(Made::Upload(this_upload)) => {
                    self.upload.replace(this_upload).map(Made::Upload)
                }
                _ => return Err(Want::Upload),
            }
        } else {
            created
        };
        let ok_or_result = self.upload.as_mut().ok_or(Want::Upload)?;
        let location = ok_or_result.used;
        ok_or_result.used += len16;
        // SAFETY: inside the upload buffer's mapping (`UPLOAD` bytes).
        Ok((
            (ok_or_result.upload.clone(), location, unsafe {
                ok_or_result.upload.data().add(location as usize)
            }),
            spare,
        ))
    }
}

/// Upload memory a cut lacks ([`State::cut`]): a buffer of its own of that
/// many bytes, or a new upload buffer.
enum Want {
    Own(u64),
    Upload,
}

/// Upload memory made for a [`Want`], with no lock held ([`make_upload`]).
enum Made {
    Own(Arc<PooledUpload>),
    Upload(Upload),
}

/// A cut of upload memory: the pooled upload handle, the offset in it, where
/// the CPU writes the bytes.
type Cut = (Arc<PooledUpload>, u64, *mut u8);

/// The upload memory `want` asks for. Called with no lock held: a creation
/// is a driver call. Routed through `UPLOAD_POOL` (Loom C60).
fn make_upload(expected: Want) -> Option<Made> {
    let host = host::host()?;
    Some(match expected {
        Want::Own(length) => {
            let upload = host::take_pooled_upload_arc(host, Pool::Upload, length, "")?;
            Made::Own(upload)
        }
        Want::Upload => {
            let upload = host::take_pooled_upload_arc(
                host,
                Pool::Upload,
                UPLOAD,
                "the pieces' upload memory",
            )?;
            Made::Upload(Upload { upload, used: 0 })
        }
    })
}

/// `len` bytes of upload memory: the buffer, the offset in it, where the
/// CPU writes them. `STATE` protects the table only: memory to be made (a
/// new upload buffer, or a buffer of its own over [`OWN_UPLOAD`]) is made
/// with the lock let go ([`make_upload`]), so that a submission's [`take`]
/// is not held up by a creation; then the lock is taken again and the cut
/// made with the new memory, which replaces the current buffer only if that
/// still lacks room (another cut may have made one meanwhile; the spare is
/// let go after the lock).
fn upload(length: u64) -> Option<Cut> {
    let expected = {
        let mut state_result = state();
        match state_result
            .get_or_insert_with(State::default)
            .cut(length, None)
        {
            Ok((cut, _)) => return Some(cut),
            Err(error) => error,
        }
    };
    let created = make_upload(expected)?;
    let mut state_result = state();
    let (cut, spare) = state_result
        .get_or_insert_with(State::default)
        .cut(length, Some(created))
        .ok()?;
    drop(state_result);
    drop(spare);
    Some(cut)
}

/// `n` units from the first free run that has them.
fn take_units(free: &mut BTreeMap<u32, u32>, number: u32) -> Option<u32> {
    let (&first, &length) = free.iter().find(|&(_, &length)| length >= number)?;
    free.remove(&first);
    if length > number {
        free.insert(first + number, length - number);
    }
    Some(first)
}

/// Units `[first, first + n)` free again, joined with their neighbours.
fn give(free: &mut BTreeMap<u32, u32>, mut first: u32, mut number: u32) {
    if let Some((&a, &length)) = free.range(..first).next_back()
        && a + length == first
    {
        free.remove(&a);
        first = a;
        number += length;
    }
    if let Some(&length) = free.get(&(first + number)) {
        free.remove(&(first + number));
        number += length;
    }
    free.insert(first, number);
}

static SAID_SLOTS: Once = Once::new();
static SAID_BUFFER: Once = Once::new();
static SAID_UPLOAD: Once = Once::new();

fn said_once(once: &'static Once, text: &'static str) {
    once.call_once(|| tracing::warn!("{text}"));
}

/// The title creates buffer object `object` (its vtable `vtable`, bind
/// `bind`) over `len` bytes of memory at `system` (`gbuf_create_resource`,
/// replaced by the front end). Memory in the arena gets a piece: its
/// address, which the object's +0x38 holds from now on, its bytes as they
/// are now on their way up. None for memory outside the arena, and
/// (counted) when the card or the range has no room: the buffer is then
/// served from title memory as any other.
pub fn make(object: usize, vtable: usize, system: usize, length: usize, bind: u16) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    if !pager::in_arena(system, length.max(1)) {
        // The object was made before, over memory in the arena, and not
        // ended since: that piece is not its any more.
        if let Some(s) = state().as_mut()
            && let Some(previous) = s.by_object.get(&object).copied()
        {
            s.release(previous);
            add(REMADE, 1);
        }
        return None;
    }
    let _zone = velo_tracy::zone!("pieces: made");
    #[cfg(feature = "diagnostics")]
    let began = Instant::now();
    let category = kind_of(vtable);
    let plen = (length as u64).max(1).next_multiple_of(UNIT);
    let reserved_units = if plen <= OWN { plen / UNIT } else { 0 };
    // Allocate any new D3D12 buffer or sparse tile span outside `STATE` so
    // concurrent geometry/recording threads never stall behind kernel calls (#100).
    enum RoomPlan {
        Existing {
            slot: u32,
            first: u32,
            n: u32,
            sparse: Option<Arc<Sparse>>,
        },
        NewBuffer {
            slot: u32,
            slots: u32,
            size: u64,
            large: bool,
            n: u32,
        },
    }
    let (settled_drop, chosen_plan) = {
        let mut state_result = state();
        let or_insert_with = state_result.get_or_insert_with(State::default);
        // Let this allocation reuse units returned by the fence, including
        // a whole buffer that the next submission would otherwise trim.
        let settled = or_insert_with.settle(false);
        let plan = if plen > OWN {
            let size = (plen + TAIL).next_multiple_of(1 << 16);
            let slots = size.div_ceil(LARGE) as u32;
            or_insert_with
                .reserve_slots(slots)
                .map(|slot| RoomPlan::NewBuffer {
                    slot,
                    slots,
                    size,
                    large: false,
                    n: 0,
                })
        } else {
            let n = (plen / UNIT) as u32;
            if let Some((slot, first, sparse)) = or_insert_with.reserve_existing_units(n) {
                Some(RoomPlan::Existing {
                    slot,
                    first,
                    n,
                    sparse,
                })
            } else {
                or_insert_with
                    .reserve_slots(1)
                    .map(|slot| RoomPlan::NewBuffer {
                        slot,
                        slots: 1,
                        size: LARGE,
                        large: true,
                        n,
                    })
            }
        };
        if matches!(plan, Some(RoomPlan::NewBuffer { .. })) {
            or_insert_with.reserved_units += reserved_units;
        }
        (settled, plan)
    };
    if !settled_drop.is_empty() {
        host::reap_now(0, settled_drop);
    }
    let Some(chosen_plan) = chosen_plan else {
        add(REFUSED, 1);
        return None;
    };
    let allocated = match chosen_plan {
        RoomPlan::Existing {
            slot,
            first,
            n,
            sparse,
        } => {
            let displacement = u64::from(first) * UNIT;
            let span = match sparse {
                Some(ref this_sparse) => match this_sparse.span(displacement, plen) {
                    Some(span) => Some(span),
                    None => {
                        let mut state_result = state();
                        if let Some(current_state) = state_result.as_mut() {
                            current_state.cancel_units(slot, first, n);
                            current_state.publish_check_empty();
                        }
                        add(NO_BUFFER, 1);
                        add(REFUSED, 1);
                        return None;
                    }
                },
                None => None,
            };
            (slot, displacement, span, None)
        }
        RoomPlan::NewBuffer {
            slot,
            slots,
            size,
            large,
            n,
        } => {
            let created = (|| {
                let host = host::host()?;
                let sparse = if large {
                    let sparse = Sparse::new(
                        size,
                        CHUNK,
                        Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON,
                        Class::Geometry,
                    );
                    if sparse.is_none() {
                        sparse::whole(Class::Geometry);
                        AMPLE_CARD.get_or_init(|| host.adapter_memory() >= WARM_SPARE_VRAM);
                    }
                    sparse
                } else {
                    None
                };
                let resource = match &sparse {
                    Some(this_sparse) => {
                        host::note_buffer(
                            "streamed geometry's pieces, reserved",
                            this_sparse.resource(),
                            size,
                        );
                        Some(this_sparse.resource().clone())
                    }
                    None => host.uav_buffer(Pool::Geometry, size),
                };
                let Some(resource) = resource else {
                    add(NO_BUFFER, 1);
                    said_once(
                        &SAID_BUFFER,
                        "pieces: no buffer on the card for more pieces; buffers made from now on are served from title memory (said once; counted)",
                    );
                    return None;
                };
                let span = match &sparse {
                    Some(this_sparse) => match this_sparse.span(0, plen) {
                        Some(span) => Some(span),
                        None => {
                            add(NO_BUFFER, 1);
                            return None;
                        }
                    },
                    None => None,
                };
                let begin = slot_address(slot);
                host::name(&resource, || {
                    format!(
                        "pieces {begin:#x}+{size:#x}, {}",
                        if large { "large" } else { "a piece's own" }
                    )
                });
                let shadow = Arc::new(Shadow::pieces(resource.clone(), begin, size));
                Some((resource, shadow, sparse, span))
            })();
            let Some((resource, shadow, sparse, span)) = created else {
                let mut state_result = state();
                if let Some(current_state) = state_result.as_mut() {
                    current_state.unreserve_slots(slot, slots);
                    current_state.reserved_units -= reserved_units;
                }
                add(REFUSED, 1);
                return None;
            };
            (
                slot,
                0u64,
                span,
                Some((slots, resource, shadow, sparse, large, n)),
            )
        }
    };
    let (slot, displacement, span, new_buffer) = allocated;
    let (address, identifier) = {
        let mut state_result = state();
        let or_insert_with = state_result.get_or_insert_with(State::default);
        if let Some((slots, resource, shadow, sparse, large, n)) = new_buffer {
            or_insert_with.reserved_units -= reserved_units;
            or_insert_with.publish_buffer(slot, slots, resource, shadow, sparse, large, n);
        } else {
            or_insert_with.publish_units(slot, reserved_units as u32);
        }
        // The same object made again with no end between: its piece is
        // not the title's any more.
        if let Some(&previous) = or_insert_with.by_object.get(&object) {
            or_insert_with.release(previous);
            add(REMADE, 1);
        }
        let meeting = or_insert_with.meeting(system, system + length.max(1));
        let over = !meeting.is_empty();
        if over {
            add(OVER_LIVE, 1);
            let twice: usize = meeting
                .iter()
                .filter_map(|this_meeting| or_insert_with.pieces.get(this_meeting))
                .map(|item| {
                    (system + length)
                        .min(item.system + item.used)
                        .saturating_sub(system.max(item.system))
                })
                .max()
                .unwrap_or(0);
            add(OVER_BYTES, twice as u64);
            #[cfg(feature = "diagnostics")]
            for previous in &meeting {
                if let Some(piece) = or_insert_with.pieces.get(previous) {
                    made_over(
                        *previous,
                        piece,
                        or_insert_with.next_id,
                        object,
                        vtable,
                        system,
                        length,
                        bind,
                    );
                }
            }
        }
        let address = slot_address(slot) + displacement;
        or_insert_with.next_id += 1;
        let identifier = or_insert_with.next_id;
        or_insert_with.pieces.insert(
            address,
            Piece {
                id: identifier,
                slot,
                offset: displacement,
                len: plen,
                system,
                used: length,
                object,
                bind,
                kind: category,
                written: false,
                span,
                #[cfg(feature = "diagnostics")]
                bound: false,
            },
        );
        for part in system / REACH..=(system + length.max(1) - 1) / REACH {
            or_insert_with
                .by_system
                .entry(part)
                .or_default()
                .push(address);
        }
        or_insert_with.by_object.insert(object, address);
        (address, identifier)
    };
    add(MADE + category as usize, 1);
    #[cfg(feature = "diagnostics")]
    made_bind(bind, category, vtable);
    go_up(address, identifier, system, length, 0);
    add(MADE_BYTES, length as u64);
    #[cfg(feature = "diagnostics")]
    add(MADE_US, began.elapsed().as_micros() as u64);
    Some(address)
}

/// The piece made at `address` was not used after all (the title's
/// creation failed after it): released at once.
pub fn unmade(address: u64) {
    let mut state_result = state();
    if let Some(this_state_result) = state_result.as_mut() {
        this_state_result.release(address);
    }
}

/// The title ends buffer object `object`, whose memory is at `system`
/// (`gbuf_release`, before it runs): its piece is released. An object in
/// the arena with no piece is counted (one refused a piece, or one over a
/// piece's address: the compute graph's).
pub fn ended(object: usize, system: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut state_result = state();
    let Some(this_state_result) = state_result.as_mut() else {
        return;
    };
    match this_state_result.by_object.get(&object).copied() {
        Some(address) => {
            this_state_result.release(address);
            add(ENDED, 1);
        }
        None if pager::in_arena(system, 1) => add(ENDED_NO_PIECE, 1),
        None => {}
    }
}

/// `len` bytes of the system copy at `system` go up to `at` bytes into the
/// piece `id` at `address`, queued for the next submission; dropped if the
/// piece is gone by then.
fn go_up(address: u64, identifier: u64, system: usize, length: usize, location: u64) {
    if length == 0 {
        return;
    }
    let raw_bytes = length as u64;
    wait_for_room(state(), &DRAINED, raw_bytes);
    let upload = upload(raw_bytes);
    let Some((buffer, displacement, payload)) = upload else {
        release_room(state(), &DRAINED, raw_bytes);
        add(NO_UPLOAD, 1);
        said_once(
            &SAID_UPLOAD,
            "pieces: no upload memory; a piece's bytes did not go up (said once; counted)",
        );
        return;
    };
    // SAFETY: the upload memory cut for these `len` bytes.
    let into = unsafe { slice::from_raw_parts_mut(payload, length) };
    if !host::read_title(system as *const u8, into) {
        add(UNREADABLE, 1);
    }
    let mut state_result = state();
    let or_insert_with = state_result.get_or_insert_with(State::default);
    let Some(destination) = or_insert_with
        .pieces
        .get(&address)
        .filter(|piece| piece.id == identifier)
        .and_then(|piece| {
            Some((
                or_insert_with.buffers.get(&piece.slot)?.resource.clone(),
                piece.offset,
            ))
        })
    else {
        release_room(state_result, &DRAINED, raw_bytes);
        return;
    };
    let (destination, offset_in) = destination;
    or_insert_with.queue_upload(CopyUp {
        class: CopyClass::Pieces,
        to: destination,
        from: buffer.resource().clone(),
        offset: displacement,
        at: offset_in + location,
        len: raw_bytes,
        upload_guard: Some(buffer),
    });
    HAS_COPIES.store(true, Ordering::Release);
}

/// Waits, if upload bytes over the bound wait for a submission, until one
/// took them (at most a second, counted); then counts `len` with them.
fn wait_for_room(mut current_state: MutexGuard<'_, Option<State>>, drained: &Condvar, length: u64) {
    let busy = |current_state: &Option<State>| {
        current_state.as_ref().is_some_and(|this_state| {
            this_state.bytes > 0 && this_state.bytes.saturating_add(length) > MOST
        })
    };
    if busy(&current_state) {
        add(WAITS, 1);
        let until = Instant::now() + Duration::from_secs(1);
        while busy(&current_state) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                add(WAIT_TIMEOUTS, 1);
                break;
            }
            current_state = drained
                .wait_timeout(current_state, left)
                .unwrap_or_else(|error| error.into_inner())
                .0;
        }
    }
    current_state
        .get_or_insert_with(State::default)
        .reserve_upload(length);
}

fn release_room(mut current_state: MutexGuard<'_, Option<State>>, drained: &Condvar, length: u64) {
    let this_state = current_state
        .as_mut()
        .expect("an upload reservation has a piece state");
    this_state.finish_reservation(length);
    debug_assert!(this_state.bytes >= length);
    this_state.bytes = this_state.bytes.saturating_sub(length);
    drop(current_state);
    drained.notify_all();
}

impl State {
    fn reserve_upload(&mut self, length: u64) {
        self.bytes += length;
        self.reserved_bytes += length;
    }

    fn finish_reservation(&mut self, length: u64) {
        debug_assert!(self.reserved_bytes >= length);
        self.reserved_bytes = self.reserved_bytes.saturating_sub(length);
    }

    fn queue_upload(&mut self, duplicate: CopyUp) {
        self.finish_reservation(duplicate.len);
        self.copies.push(duplicate);
    }

    fn take_uploads(&mut self) -> Vec<CopyUp> {
        let copies = mem::take(&mut self.copies);
        let drained: u64 = copies.iter().map(|duplicate| duplicate.len).sum();
        debug_assert_eq!(self.bytes.checked_sub(self.reserved_bytes), Some(drained));
        self.bytes = self.bytes.saturating_sub(drained);
        copies
    }
}

#[cfg(test)]
pub(crate) fn queue_for_test(duplicate: CopyUp) {
    let mut state_result = state();
    let or_insert_with = state_result.get_or_insert_with(State::default);
    or_insert_with.reserve_upload(duplicate.len);
    or_insert_with.queue_upload(duplicate);
    HAS_COPIES.store(true, Ordering::Release);
}

/// The copies waiting for the submission about to start (`Host::pieces_send`,
/// ahead of its lists).
pub(crate) fn take() -> Vec<CopyUp> {
    if !HAS_COPIES.load(Ordering::Acquire)
        && !CHECK_EMPTY.load(Ordering::Acquire)
        && !RAW_PINS_CHANGED.load(Ordering::Acquire)
        && NEXT_REST.load(Ordering::Acquire) > host::submissions().1
    {
        return Vec::new();
    }
    let mut state_result = state();
    let Some(this_state_result) = state_result.as_mut() else {
        return Vec::new();
    };
    let settled_drop = this_state_result.settle(true);
    let copies = this_state_result.take_uploads();
    HAS_COPIES.store(false, Ordering::Release);
    drop(state_result);
    if !copies.is_empty() {
        DRAINED.notify_all();
    }
    if !settled_drop.is_empty() {
        host::reap_now(0, settled_drop);
    }
    copies
}

#[cfg(test)]
mod whole_reclaim_tests {
    use super::*;
    use crate::host;
    use crate::hostmem::Pool;
    use std::sync::mpsc::channel;

    fn resource() -> ID3D12Resource {
        // The free lists model 256 MiB buffers. A small real resource is
        // enough to exercise the ownership paths without that commitment.
        host::host()
            .expect("D3D12 test adapter")
            .uav_buffer(Pool::Geometry, 64)
            .expect("test buffer")
    }

    fn whole_buffers(total: u32) -> State {
        let resource = resource();
        let buffers = (0..total)
            .map(|slot| {
                (
                    slot,
                    Buffer {
                        resource: resource.clone(),
                        slots: 1,
                        free: Some(BTreeMap::from([(0, UNITS)])),
                        sparse: None,
                        reserved_units: 0,
                        live_units: 0,
                        resting_units: 0,
                        empty_since: None,
                    },
                )
            })
            .collect();
        State {
            buffers,
            taken: vec![true; total as usize],
            ..State::default()
        }
    }

    fn make_piece(current_state: &mut State, number: u32) -> u64 {
        let (slot, first, sparse) = current_state
            .reserve_existing_units(number)
            .expect("free units");
        assert!(sparse.is_none());
        current_state.publish_units(slot, number);
        let displacement = u64::from(first) * UNIT;
        let address = slot_address(slot) + displacement;
        current_state.pieces.insert(
            address,
            Piece {
                id: address,
                slot,
                offset: displacement,
                len: u64::from(number) * UNIT,
                system: 0,
                used: 0,
                object: 0,
                bind: 0,
                kind: Kind::Placed,
                written: false,
                span: None,
                #[cfg(feature = "diagnostics")]
                bound: false,
            },
        );
        address
    }

    fn snapshot(current_state: &State) -> (usize, usize, u64) {
        let vram_snapshot_result = current_state.vram_snapshot();
        (
            vram_snapshot_result.whole_256m_total,
            vram_snapshot_result.whole_256m_empty,
            vram_snapshot_result.reserved_units,
        )
    }

    #[test]
    fn unlocked_reservation_prevents_reclaim_until_cancelled() {
        let current_state = Mutex::new(whole_buffers(1));
        let shadows = ShadowSlots::default();
        let current_time = Instant::now();
        let (reserved, wait_reserved) = channel();
        std::thread::scope(|scope| {
            let (cancel, wait_cancel) = channel();
            let current_state = &current_state;
            scope.spawn(move || {
                let (slot, first, _) = current_state
                    .lock()
                    .unwrap()
                    .reserve_existing_units(4)
                    .unwrap();
                reserved.send(slot).unwrap();
                if wait_cancel.recv().is_ok() {
                    current_state.lock().unwrap().cancel_units(slot, first, 4);
                }
            });
            let slot = wait_reserved.recv().unwrap();
            let mut this_state = current_state.lock().unwrap();
            let buffer = &this_state.buffers[&slot];
            assert_eq!(
                (
                    buffer.reserved_units,
                    buffer.live_units,
                    buffer.resting_units
                ),
                (4, 0, 0)
            );
            assert_eq!(snapshot(&this_state), (1, 0, 4));
            // Also exercise the at-detach recheck with a stale candidate.
            this_state.empty_whole.push(slot);
            this_state.reclaim_empty(current_time, Some(Duration::ZERO), &shadows, || {
                panic!("reserved buffer detached")
            });
            assert_eq!(this_state.buffers[&slot].empty_since, None);
            assert!(this_state.empty_whole.is_empty());
            drop(this_state);
            cancel.send(()).unwrap();
        });
        let mut nested = current_state.into_inner().unwrap();
        assert_eq!(snapshot(&nested), (1, 1, 0));
        nested.reclaim_empty(current_time, Some(Duration::ZERO), &shadows, || 0);
        assert_eq!(snapshot(&nested), (0, 0, 0));
    }

    #[test]
    fn settling_resting_units_starts_the_spare_clock_and_reuse_clears_it() {
        let mut whole_buffers_result = whole_buffers(1);
        let shadows = ShadowSlots::default();
        let current_time = Instant::now();
        let address = make_piece(&mut whole_buffers_result, 4);
        assert_eq!(whole_buffers_result.buffers[&0].live_units, 4);
        whole_buffers_result.release_at(address, || 5);
        let buffer = &whole_buffers_result.buffers[&0];
        assert_eq!(
            (
                buffer.reserved_units,
                buffer.live_units,
                buffer.resting_units
            ),
            (0, 0, 4)
        );
        let mut discarded = Vec::new();
        whole_buffers_result.settle_rests(4, &mut discarded);
        // Reclamation is safe even if a candidate was collected too early.
        whole_buffers_result.empty_whole.push(0);
        whole_buffers_result.reclaim_empty(current_time, Some(Duration::ZERO), &shadows, || {
            panic!("resting buffer detached")
        });
        assert_eq!(snapshot(&whole_buffers_result), (1, 0, 0));
        assert_eq!(whole_buffers_result.buffers[&0].empty_since, None);

        whole_buffers_result.settle_rests(5, &mut discarded);
        whole_buffers_result.reclaim_empty(current_time, Some(WARM_SPARE_GRACE), &shadows, || {
            panic!("warm spare detached")
        });
        assert_eq!(
            whole_buffers_result.buffers[&0].empty_since,
            Some(current_time)
        );
        assert_eq!(snapshot(&whole_buffers_result), (1, 1, 0));

        let before_expiry = current_time + WARM_SPARE_GRACE - Duration::from_millis(1);
        whole_buffers_result.reclaim_empty(before_expiry, Some(WARM_SPARE_GRACE), &shadows, || {
            panic!("warm spare expired early")
        });
        let resource = whole_buffers_result.buffers[&0].resource.clone();
        assert_eq!(make_piece(&mut whole_buffers_result, 4), address);
        assert_eq!(whole_buffers_result.buffers[&0].resource, resource);
        assert_eq!(whole_buffers_result.buffers[&0].empty_since, None);
        assert!(whole_buffers_result.empty_whole.is_empty());
        whole_buffers_result.reclaim_empty(
            current_time + WARM_SPARE_GRACE,
            Some(WARM_SPARE_GRACE),
            &shadows,
            || panic!("reused buffer detached"),
        );
        assert_eq!(snapshot(&whole_buffers_result), (1, 0, 0));
    }

    #[test]
    fn make_reuses_a_newly_settled_buffer_before_pressure_trimming() {
        let mut whole_buffers_result = whole_buffers(1);
        let address = make_piece(&mut whole_buffers_result, 4);
        whole_buffers_result.release_at(address, || 0);
        assert!(whole_buffers_result.settle(false).is_empty());
        assert_eq!(snapshot(&whole_buffers_result), (1, 1, 0));
        assert_eq!(make_piece(&mut whole_buffers_result, 4), address);
        assert_eq!(snapshot(&whole_buffers_result), (1, 0, 0));
        assert!(whole_buffers_result.empty_whole.is_empty());
        assert!(whole_buffers_result.retiring.is_empty());
    }

    #[test]
    fn a_six_buffer_burst_drains_to_one_spare_then_zero_or_to_zero_under_pressure() {
        let current_time = Instant::now();
        let shadows = ShadowSlots::default();
        for grace in [WARM_SPARE_GRACE, Duration::ZERO] {
            let mut whole_buffers_result = whole_buffers(6);
            let addresses: Vec<_> = (0..12)
                .map(|_| make_piece(&mut whole_buffers_result, UNITS / 2))
                .collect();
            assert_eq!(snapshot(&whole_buffers_result), (6, 0, 0));
            for &address in &addresses[..2] {
                whole_buffers_result.release_at(address, || 1);
            }
            for &address in &addresses[2..] {
                whole_buffers_result.release_at(address, || 2);
            }
            let mut discarded = Vec::new();
            whole_buffers_result.settle_rests(1, &mut discarded);
            whole_buffers_result.reclaim_empty(current_time, Some(grace), &shadows, || 1);
            whole_buffers_result.finish_retiring(1, &mut discarded);
            let later = current_time + Duration::from_secs(1);
            whole_buffers_result.settle_rests(2, &mut discarded);
            whole_buffers_result.reclaim_empty(later, Some(grace), &shadows, || 2);
            let detached: Vec<_> = whole_buffers_result
                .retiring
                .iter()
                .map(|this_retiring| this_retiring.1)
                .collect();
            whole_buffers_result.finish_retiring(2, &mut discarded);
            if grace.is_zero() {
                assert_eq!(detached, [1, 2, 3, 4, 5]);
                assert_eq!(snapshot(&whole_buffers_result), (0, 0, 0));
            } else {
                assert_eq!(detached, [0, 1, 2, 3, 4]);
                assert_eq!(snapshot(&whole_buffers_result), (1, 1, 0));
                assert_eq!(whole_buffers_result.buffers[&5].empty_since, Some(later));
                whole_buffers_result.reclaim_empty(later + grace, Some(grace), &shadows, || 3);
                assert_eq!(whole_buffers_result.retiring.front().unwrap().1, 5);
                whole_buffers_result.finish_retiring(3, &mut discarded);
            }
            assert_eq!(snapshot(&whole_buffers_result), (0, 0, 0));
            assert_eq!(discarded.len(), 6);
            assert_eq!(whole_buffers_result.free_slots(6), Some(0));
        }
    }

    #[test]
    fn detaching_invalidates_the_entire_slot_and_defers_shadow_and_va_reuse() {
        let mut whole_buffers_result = whole_buffers(1);
        let resource = whole_buffers_result.buffers[&0].resource.clone();
        let begin = slot_address(0);
        let shadow = Arc::new(Shadow::pieces(resource, begin, LARGE));
        let weak = Arc::downgrade(&shadow);
        let shadows = ShadowSlots::from_slots(vec![Some(ShadowSlot {
            shadow,
            raw: OnceLock::new(),
            cacheable: false,
        })]);
        let address = make_piece(&mut whole_buffers_result, 1);
        whole_buffers_result.release_at(address, || 5);
        let mut discarded = Vec::new();
        whole_buffers_result.settle_rests(5, &mut discarded);

        let timestamp = crate::descriptor::stage::seq();
        whole_buffers_result.reclaim_empty(Instant::now(), Some(Duration::ZERO), &shadows, || 8);
        assert!(shadows.read()[0].is_none());
        assert!(crate::descriptor::stage::met_since(
            timestamp,
            (begin + LARGE - 1, begin + LARGE)
        ));
        assert_eq!(snapshot(&whole_buffers_result), (0, 0, 0));
        assert_eq!(whole_buffers_result.next_rest(), 8);
        whole_buffers_result.finish_retiring(7, &mut discarded);
        assert!(discarded.is_empty());
        assert_eq!(whole_buffers_result.free_slots(1), None);
        assert!(weak.upgrade().is_some());

        whole_buffers_result.finish_retiring(8, &mut discarded);
        assert_eq!(whole_buffers_result.next_rest(), u64::MAX);
        assert_eq!(whole_buffers_result.free_slots(1), Some(0));
        assert!(weak.upgrade().is_some());
        drop(discarded);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn raw_mapped_slots_hold_their_backing_until_the_mapping_and_last_reader_leave() {
        let mut whole_buffers_result = whole_buffers(2);
        let shadow = Arc::new(Shadow::pieces(
            whole_buffers_result.buffers[&0].resource.clone(),
            slot_address(0),
            LARGE,
        ));
        let shadows = ShadowSlots::from_slots(vec![
            Some(ShadowSlot {
                shadow: shadow.clone(),
                raw: OnceLock::new(),
                cacheable: false,
            }),
            None,
        ]);
        let pin = pin_raw_slot(&shadows, 0, &shadow).expect("registered raw backing");
        let addresses: Vec<_> = (0..4)
            .map(|_| make_piece(&mut whole_buffers_result, UNITS / 2))
            .collect();
        for address in addresses {
            whole_buffers_result.release_at(address, || 4);
        }
        let mut discarded = Vec::new();
        whole_buffers_result.settle_rests(4, &mut discarded);
        let current_time = Instant::now();
        assert!(whole_buffers_result.reclaim_empty(
            current_time,
            Some(WARM_SPARE_GRACE),
            &shadows,
            || panic!("spare or raw buffer detached")
        ));
        assert_eq!(snapshot(&whole_buffers_result), (2, 2, 0)); // One raw mapping and one ordinary spare.

        let later = current_time + WARM_SPARE_GRACE;
        // A raw pin alone needs no periodic checks while it is held.
        assert!(!whole_buffers_result.reclaim_empty(later, Some(Duration::ZERO), &shadows, || 6));
        whole_buffers_result.finish_retiring(6, &mut discarded);
        assert_eq!(snapshot(&whole_buffers_result), (1, 1, 0));
        assert_eq!(whole_buffers_result.free_slots(1), Some(1));
        assert!(shadows.read()[0].is_some());

        drop(pin);
        whole_buffers_result.reclaim_empty(later, Some(Duration::ZERO), &shadows, || 8);
        assert!(pin_raw_slot(&shadows, 0, &shadow).is_none());
        assert!(shadows.read()[0].is_none());
        assert_eq!(snapshot(&whole_buffers_result), (0, 0, 0));
        whole_buffers_result.finish_retiring(7, &mut discarded);
        assert_eq!(whole_buffers_result.free_slots(1), Some(1));
        whole_buffers_result.finish_retiring(8, &mut discarded);
        assert_eq!(whole_buffers_result.free_slots(2), Some(0));
    }

    #[test]
    fn raw_mapped_own_slot_cannot_be_reassigned_to_a_whole_buffer() {
        let mut whole_buffers_result = whole_buffers(1);
        whole_buffers_result.buffers.get_mut(&0).unwrap().free = None;
        let shadow = Arc::new(Shadow::pieces(
            whole_buffers_result.buffers[&0].resource.clone(),
            slot_address(0),
            LARGE,
        ));
        let shadows = ShadowSlots::from_slots(vec![Some(ShadowSlot {
            shadow: shadow.clone(),
            raw: OnceLock::new(),
            cacheable: false,
        })]);
        let pin = pin_raw_slot(&shadows, 0, &shadow).unwrap();
        whole_buffers_result.resting.push_back((4, Rest::Own(0)));
        let mut discarded = Vec::new();
        whole_buffers_result.settle_rests(4, &mut discarded);
        whole_buffers_result.settle_own(
            &shadows,
            || panic!("raw-mapped own buffer fence stamped early"),
            &mut discarded,
        );
        assert!(shadows.read()[0].is_none());
        assert!(pin_raw_slot(&shadows, 0, &shadow).is_none());
        discarded.clear();
        assert_eq!(Arc::strong_count(&shadow), 1); // The raw directory can give back this orphan.
        whole_buffers_result.retire_unmapped_own(|| panic!("raw-mapped own buffer retired"));
        assert_eq!(whole_buffers_result.free_slots(1), None);
        drop(pin);
        whole_buffers_result.retire_unmapped_own(|| 6);
        assert_eq!(whole_buffers_result.free_slots(1), None);
        whole_buffers_result.finish_retiring(6, &mut discarded);
        assert_eq!(whole_buffers_result.free_slots(1), Some(0));
        assert_eq!(discarded.len(), 1);
    }

    #[test]
    fn spare_policy_tracks_budget_and_the_kill_switch_preserves_legacy_retention() {
        use crate::perf_flags::{flag_on_default_on, with_forced};
        for off in ["0", "off", "FALSE", " no "] {
            assert!(!flag_on_default_on(Some(off)));
        }
        assert!(flag_on_default_on(None));
        with_forced(RECLAIM_FLAG, true, || {
            assert_eq!(reclaim_grace(true, Some(LARGE)), Some(WARM_SPARE_GRACE));
            assert_eq!(reclaim_grace(true, Some(LARGE - 1)), Some(Duration::ZERO));
            assert_eq!(reclaim_grace(true, None), Some(Duration::ZERO));
            assert_eq!(reclaim_grace(false, Some(LARGE)), Some(Duration::ZERO));
        });
        with_forced(RECLAIM_FLAG, false, || {
            let mut whole_buffers_result = whole_buffers(2);
            let shadows = ShadowSlots::default();
            for _ in 0..4 {
                make_piece(&mut whole_buffers_result, UNITS / 2);
            }
            let addresses: Vec<_> = whole_buffers_result.pieces.keys().copied().collect();
            for address in addresses {
                whole_buffers_result.release_at(address, || 1);
            }
            let mut discarded = Vec::new();
            whole_buffers_result.settle_rests(1, &mut discarded);
            whole_buffers_result.reclaim_empty(
                Instant::now() + WARM_SPARE_GRACE,
                reclaim_grace(false, Some(0)),
                &shadows,
                || panic!("kill switch allowed a buffer to detach"),
            );
            assert_eq!(snapshot(&whole_buffers_result), (2, 2, 0));
            assert!(
                whole_buffers_result
                    .buffers
                    .values()
                    .all(|buffer| buffer.empty_since.is_none())
            );
            assert!(whole_buffers_result.retiring.is_empty());
            assert!(discarded.is_empty());
        });
    }
}

#[cfg(test)]
mod upload_reservation_tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn draining_queued_copies_preserves_a_concurrent_writers_reservation() {
        let Some(host) = crate::host::host() else {
            eprintln!("skip: no D3D12 adapter available");
            return;
        };
        let buffer = host
            .uav_buffer(crate::hostmem::Pool::Geometry, 64)
            .expect("test buffer");
        let duplicate = |length| crate::host::CopyUp {
            class: crate::host::CopyClass::Pieces,
            to: buffer.clone(),
            from: buffer.clone(),
            offset: 0,
            at: 0,
            len: length,
            upload_guard: None,
        };
        let current_state = Mutex::new(Some(State::default()));
        let drained = Condvar::new();
        for length in [17, 23] {
            wait_for_room(current_state.lock().unwrap(), &drained, length);
            current_state
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .queue_upload(duplicate(length));
        }

        std::thread::scope(|scope| {
            let (reserved, after_reserve) = channel();
            let (publish, after_drain) = channel();
            let (writer_state, writer_drained, writer_copy) =
                (&current_state, &drained, duplicate(41));
            let writer = scope.spawn(move || {
                wait_for_room(
                    writer_state.lock().unwrap(),
                    writer_drained,
                    writer_copy.len,
                );
                reserved.send(()).unwrap();
                after_drain.recv().unwrap();
                writer_state
                    .lock()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .queue_upload(writer_copy);
            });
            after_reserve.recv().unwrap();
            {
                let mut this_state = current_state.lock().unwrap();
                let this_this_state = this_state.as_mut().unwrap();
                assert_eq!(this_this_state.bytes, 81);
                let claimed = this_this_state.take_uploads();
                assert_eq!(
                    claimed.iter().map(|duplicate| duplicate.len).sum::<u64>(),
                    40
                );
                assert!(this_this_state.take_uploads().is_empty());
                assert_eq!(
                    (this_this_state.bytes, this_this_state.reserved_bytes),
                    (41, 41)
                );
            }
            publish.send(()).unwrap();
            writer.join().unwrap();
        });

        let mut this_state = current_state.lock().unwrap();
        let this_this_state = this_state.as_mut().unwrap();
        assert_eq!(this_this_state.take_uploads()[0].len, 41);
        assert_eq!(
            (this_this_state.bytes, this_this_state.reserved_bytes),
            (0, 0)
        );
    }

    #[test]
    fn cancelling_an_upload_wakes_a_parked_writer() {
        let current_state = Mutex::new(Some(State::default()));
        let drained = Condvar::new();
        wait_for_room(current_state.lock().unwrap(), &drained, MOST);

        std::thread::scope(|scope| {
            let (locked, after_lock) = channel();
            let (reserved, after_reserve) = channel();
            let (writer_state, writer_drained) = (&current_state, &drained);
            scope.spawn(move || {
                let this_writer_state = writer_state.lock().unwrap();
                locked.send(()).unwrap();
                wait_for_room(this_writer_state, writer_drained, 1);
                reserved.send(()).unwrap();
            });
            after_lock.recv().unwrap();
            // The reservation fills the bound. The waiter releases the
            // mutex only when it parks in wait_for_room.
            release_room(current_state.lock().unwrap(), &drained, MOST);
            after_reserve
                .recv_timeout(Duration::from_millis(50))
                .expect("cancelled upload did not wake waiter");
        });

        {
            let this_state = current_state.lock().unwrap();
            let this_this_state = this_state.as_ref().unwrap();
            assert_eq!(
                (this_this_state.bytes, this_this_state.reserved_bytes),
                (1, 1)
            );
        }
        release_room(current_state.lock().unwrap(), &drained, 1);
        assert_eq!(current_state.lock().unwrap().as_ref().unwrap().bytes, 0);
    }
}

/// The title finished writing a vertex copy whose vertex buffer uses `len`
/// bytes at `system` (`crate::streamed::filled`): those bytes of its pieces
/// go up again.
pub(crate) fn filled(system: usize, length: usize) {
    if RANGE[1].load(Relaxed) == 0 || length == 0 {
        return;
    }
    let located: Vec<(u64, u64, usize, usize, u64)> = {
        let mut state_result = state();
        let Some(this_state_result) = state_result.as_mut() else {
            return;
        };
        let (left, right) = (system, system + length);
        let meeting = this_state_result.meeting(left, right);
        meeting
            .into_iter()
            .filter_map(|address| {
                let piece = this_state_result.pieces.get_mut(&address)?;
                #[cfg(feature = "diagnostics")]
                if piece.bound {
                    add(FILLED_BOUND, 1);
                    piece.bound = false;
                }
                let origin = left.max(piece.system);
                let destination = right.min(piece.system + piece.used);
                (destination > origin).then(|| {
                    (
                        address,
                        piece.id,
                        origin,
                        destination - origin,
                        (origin - piece.system) as u64,
                    )
                })
            })
            .collect()
    };
    if located.is_empty() {
        add(FILLS_NO_PIECE, 1);
    }
    for (address, identifier, origin, n, location) in located {
        go_up(address, identifier, origin, n, location);
        add(FILLS, 1);
        add(FILL_BYTES, n as u64);
    }
}

/// The streaming allocator takes the memory `[system, system + len)` back
/// (`crate::pager`): the pieces whose system copies meet it are released.
pub(crate) fn released(system: usize, length: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut state_result = state();
    let Some(this_state_result) = state_result.as_mut() else {
        return;
    };
    for address in this_state_result.take_for_release(system, system + length.max(1)) {
        this_state_result.release(address);
        add(RELEASED, 1);
    }
}

#[cfg(test)]
mod release_pages_tests {
    use super::*;

    fn index(current_state: &mut State, address: u64, system: usize, consumed: usize) {
        current_state.pieces.insert(
            address,
            Piece {
                id: address,
                slot: 0,
                offset: address,
                len: (consumed as u64).max(1).next_multiple_of(UNIT),
                system,
                used: consumed,
                object: address as usize,
                bind: 0,
                kind: Kind::Placed,
                written: false,
                span: None,
                #[cfg(feature = "diagnostics")]
                bound: false,
            },
        );
        for piece in system / REACH..=(system + consumed.max(1) - 1) / REACH {
            current_state
                .by_system
                .entry(piece)
                .or_default()
                .push(address);
        }
    }

    #[test]
    fn whole_pages_are_taken_once_in_address_order_and_leave_their_neighbours() {
        let mut current_state = State::default();
        index(&mut current_state, 3 * UNIT, REACH - 1, 2);
        index(&mut current_state, UNIT, 2 * REACH - 1, 2);
        index(&mut current_state, 2 * UNIT, 2 * REACH, 0);
        index(&mut current_state, 4 * UNIT, 3 * REACH, 1);
        let expected = current_state.meeting(REACH, 3 * REACH);
        assert_eq!(expected, [UNIT, 2 * UNIT, 3 * UNIT]);
        assert_eq!(current_state.take_for_release(REACH, 3 * REACH), expected);
        assert!(!current_state.by_system.contains_key(&1));
        assert!(!current_state.by_system.contains_key(&2));
        assert_eq!(current_state.by_system[&0], [3 * UNIT]);
        assert_eq!(current_state.by_system[&3], [4 * UNIT]);
    }

    #[test]
    fn a_partial_page_release_filters_like_meeting_and_keeps_the_page() {
        let mut current_state = State::default();
        index(&mut current_state, UNIT, 0, 4096);
        index(&mut current_state, 32 * UNIT, 4096, 4096);
        index(&mut current_state, 64 * UNIT, 8192, 4096);
        assert_eq!(current_state.take_for_release(0, 4096), [UNIT]);
        assert_eq!(current_state.take_for_release(8192, REACH), [64 * UNIT]);
        assert_eq!(current_state.take_for_release(4096, 8192), [32 * UNIT]);
        assert_eq!(current_state.by_system[&0], [UNIT, 32 * UNIT, 64 * UNIT]);
    }

    #[test]
    fn dense_and_empty_pages_select_the_same_pieces_as_meeting() {
        let mut current_state = State::default();
        for this_index in (0..2048).rev() {
            index(
                &mut current_state,
                (this_index as u64 + 1) * UNIT,
                REACH + 32 * this_index,
                32,
            );
        }
        let expected = current_state.meeting(0, 3 * REACH);
        assert_eq!(expected.len(), 2048);
        assert_eq!(current_state.take_for_release(0, 3 * REACH), expected);
        assert!(current_state.by_system.is_empty());
        assert!(current_state.take_for_release(0, 3 * REACH).is_empty());
    }
}

/// The host copy object of the buffer that holds `address`, a piece's
/// address (`crate::shadow` `found`, before anything else); None outside the
/// range or in a slot with no buffer.
///
/// Permanent sparse large arenas return `Found::Kept(Rc<Arc<Shadow>>)` from
/// TLS without taking `SHADOWS.read()` or bouncing the `Arc` refcount cache
/// line. Reclaimable whole buffers and transient `Own` buffers return
/// `Found::Shared` through a cached weak reference, allowing idle-thread reclaim.
#[track_caller]
pub(crate) fn answer_found(address: u64) -> Option<Found> {
    if !holds(address, 1) {
        return None;
    }
    #[cfg(feature = "diagnostics")]
    {
        let shadow = SHADOWS.get_shared(slot_of(address))?;
        ANSWERED.note(std::panic::Location::caller(), 1);
        if let Some(s) = state().as_mut()
            && let Some(address) = s.at(address).map(|(a, _)| *a)
            && let Some(piece) = s.pieces.get_mut(&address)
        {
            piece.bound = true;
        }
        Some(Found::Shared(shadow))
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let slot = slot_of(address);
        PIECE_CACHE
            .try_with(|tls| match SHADOWS.lookup(slot, tls)? {
                ShadowHit::Kept(shadow) => Some(Found::Kept(shadow)),
                ShadowHit::Shared(shadow) => Some(Found::Shared(shadow)),
            })
            .unwrap_or_else(|_| SHADOWS.get_shared(slot).map(Found::Shared))
    }
}

/// Diagnostics: an address of the arena reached the card with no piece
/// behind it (`crate::shadow` `found`): answered as any title memory, and
/// counted with its asker.
#[cfg(feature = "diagnostics")]
pub(crate) fn arena_asked(address: u64, location: &'static std::panic::Location<'static>) {
    ARENA_ASKERS.note(location, 1);
    let mut first = FIRST_ARENA
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if first.len() < 8 && !first.contains(&(address >> 16)) {
        first.push(address >> 16);
    }
}

/// The system copy of piece address `address`: where the CPU finds the
/// bytes the piece was made from. None for an address with no live piece.
pub fn system(address: u64) -> Option<u64> {
    if !holds(address, 1) {
        return None;
    }
    let state_result = state();
    let (a, p) = state_result.as_ref()?.at(address)?;
    Some(p.system as u64 + (address - a))
}

/// Who reads at an address it was given ([`readable`]).
#[derive(Clone, Copy)]
pub(crate) enum Reader {
    /// A fill of constants or of a list's scratch memory (`HostList::defer_fill`).
    Fill = 0,
    /// A table's constant view off 256 bytes inside a piece (`crate::draw`).
    Constants = 1,
    /// Rectangle expansion (`crate::draw`).
    Rects = 2,
    /// The ray-tracing input's vertex header (`crate::rt`).
    Header = 3,
    /// The packed indices of format 53 (`crate::bvh`).
    PackedIndices = 4,
    /// A `Map` of a resource object at a piece (`crate::resource`).
    Map = 5,
}

#[cfg(feature = "diagnostics")]
const READERS: [&str; 6] = [
    "fills",
    "constant views",
    "rectangles",
    "vertex headers",
    "packed indices",
    "maps",
];

/// Where the layer reads `[at, at + len)` (an address it was given): a
/// piece's system copy for a piece's address (counted by reader, and apart
/// where a program was declared to write the piece: its bytes on the card
/// are not the system copy's), else `at`.
pub(crate) fn readable(location: u64, length: u64, reader: Reader) -> u64 {
    if !holds(location, length) {
        return location;
    }
    let state_result = state();
    let Some((a, p)) = state_result.as_ref().and_then(|value| value.at(location)) else {
        add(READ_NO_PIECE, 1);
        return location;
    };
    add(READS + reader as usize, 1);
    if p.written {
        add(READS_WRITTEN + reader as usize, 1);
    }
    p.system as u64 + (location - a)
}

/// [`readable`] for a piece no program was declared to write: None for
/// the address of one that was (its bytes on the card are not the system
/// copy's).
pub(crate) fn readable_unwritten(location: u64, length: u64, reader: Reader) -> Option<u64> {
    if !holds(location, length) {
        return Some(location);
    }
    let state_result = state();
    let Some((a, p)) = state_result.as_ref().and_then(|value| value.at(location)) else {
        add(READ_NO_PIECE, 1);
        return Some(location);
    };
    if p.written {
        return None;
    }
    add(READS + reader as usize, 1);
    Some(p.system as u64 + (location - a))
}

/// Shaders were declared to write `[address, address + len)`, piece
/// addresses (`Shadow::gpu_writes`): the piece is the GPU's from now on.
/// Counted by asker, kind and bind.
#[track_caller]
pub(crate) fn gpu_written(address: u64, length: u64) {
    let mut state_result = state();
    let Some(this_state_result) = state_result.as_mut() else {
        return;
    };
    let Some(a) = this_state_result.at(address).map(|(a, _)| *a) else {
        add(WRITES_NO_PIECE, 1);
        return;
    };
    let Some(piece) = this_state_result.pieces.get_mut(&a) else {
        return;
    };
    piece.written = true;
    #[cfg(feature = "diagnostics")]
    {
        WRITERS.note(std::panic::Location::caller(), 1);
        add(WRITES + piece.kind as usize, 1);
        add(WRITE_BYTES, length);
        let bind = piece.bind;
        drop(state_result);
        let mut binds = WRITE_BINDS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *binds.entry(bind).or_default() += 1;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = length;
}

/// A write the layer would make itself at a piece's address.
#[derive(Clone, Copy)]
pub(crate) enum Refused {
    /// The ray-tracing post-build size (`crate::rt`).
    PostBuild = 0,
    /// A list's write of a value (`crate::list` `defer_write_on`).
    ListWrite = 1,
    /// A title copy made in memory, to or from a piece (`crate::host`
    /// `copy_mapped`).
    TitleCopy = 2,
}

const REFUSALS: [&str; 3] = ["post-build sizes", "list writes", "title copies in memory"];

/// A write at a piece's address is refused: counted, the first of each
/// kind said.
pub(crate) fn refused(what: Refused, at: u64, len: u64) {
    add(REFUSED_WRITES + what as usize, 1);
    static SAID: [Once; 3] = [const { Once::new() }; 3];
    SAID[what as usize].call_once(|| {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            len,
            "pieces: a write of the layer's own at a piece's address is refused ({}; said once per kind, counted)",
            REFUSALS[what as usize]
        )
    });
}

/// A write of ours into title memory the layer makes for the card's work.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
pub(crate) enum Ours {
    /// A list's bottom-of-pipe write (`crate::queue`).
    BottomOfPipe = 0,
    /// A title copy carried out in memory (`crate::host` `copy_mapped`).
    TitleCopy = 1,
}

/// Diagnostics: a write of ours into `[at, at + len)` that meets a live
/// piece's system copy is counted (none expected: the piece does not see
/// it).
#[cfg(feature = "diagnostics")]
pub(crate) fn ours(location: usize, length: usize, category: Ours) {
    if RANGE[1].load(Relaxed) == 0 || !pager::in_arena(location, length.max(1)) {
        return;
    }
    let meets = state()
        .as_ref()
        .is_some_and(|value| !value.meeting(location, location + length.max(1)).is_empty());
    if meets {
        add(OURS + category as usize, 1);
    }
}

/// The compute graph's source object `object` (`gbuf_uav_alias_slot_create_q`,
/// replaced by the front end) asks for `size` bytes over its buffer: its
/// piece's address, the memory the title's new buffer is made at. None
/// (counted) for a source with no piece; a size past the piece's end is
/// counted and the piece's address given.
pub fn alias_source(object: usize, size: u64) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    let state_result = state();
    let this_state_result = state_result.as_ref()?;
    let Some(&address) = this_state_result.by_object.get(&object) else {
        add(ALIAS_NO_PIECE, 1);
        return None;
    };
    if this_state_result
        .at(address)
        .is_some_and(|(a, p)| address - a + size > p.len)
    {
        add(ALIAS_PAST_END, 1);
    }
    Some(address)
}

/// Diagnostics: the ray-tracing input reads the 32 bytes before the vertex
/// buffer at `vb` from `header` (`crate::rt`): counted when `vb` is a
/// piece's and the header lies outside that piece (the format's header is
/// shorter than the input reads).
pub(crate) fn header(header: u64, vb: u64) {
    if !holds(vb, 1) {
        return;
    }
    let state_result = state();
    let Some(this_state_result) = state_result.as_ref() else {
        return;
    };
    let same = match (this_state_result.at(header), this_state_result.at(vb)) {
        (Some((left, _)), Some((right, _))) => left == right,
        _ => false,
    };
    if !same {
        add(HEADER_OUTSIDE, 1);
    }
}

// ---- counts (diagnostics) ----

mod at {
    pub(super) const MADE: usize = 0; // by kind, 3
    pub(super) const MADE_BYTES: usize = 3;
    #[cfg(feature = "diagnostics")]
    pub(super) const MADE_US: usize = 4;
    pub(super) const OVER_LIVE: usize = 5;
    pub(super) const REFUSED: usize = 6;
    pub(super) const NO_SLOT: usize = 7;
    pub(super) const NO_BUFFER: usize = 8;
    pub(super) const LARGE_MADE: usize = 9;
    pub(super) const OWN_MADE: usize = 10;
    pub(super) const RELEASED: usize = 11;
    pub(super) const SETTLED: usize = 12;
    pub(super) const FILLS: usize = 13;
    pub(super) const FILL_BYTES: usize = 14;
    pub(super) const FILLS_NO_PIECE: usize = 15;
    #[cfg(feature = "diagnostics")]
    pub(super) const FILLED_BOUND: usize = 16;
    pub(super) const NO_UPLOAD: usize = 17;
    pub(super) const UNREADABLE: usize = 18;
    pub(super) const WAITS: usize = 19;
    pub(super) const WAIT_TIMEOUTS: usize = 20;
    pub(super) const READS: usize = 21; // by reader, 6
    pub(super) const READS_WRITTEN: usize = 27; // by reader, 6
    pub(super) const READ_NO_PIECE: usize = 33;
    #[cfg(feature = "diagnostics")]
    pub(super) const WRITES: usize = 34; // by kind, 3
    #[cfg(feature = "diagnostics")]
    pub(super) const WRITE_BYTES: usize = 37;
    pub(super) const WRITES_NO_PIECE: usize = 38;
    pub(super) const REFUSED_WRITES: usize = 39; // by kind, 3
    #[cfg(feature = "diagnostics")]
    pub(super) const OURS: usize = 42; // by kind, 2
    pub(super) const ALIAS_NO_PIECE: usize = 44;
    pub(super) const ALIAS_PAST_END: usize = 45;
    pub(super) const HEADER_OUTSIDE: usize = 46;
    #[cfg(feature = "diagnostics")]
    pub(super) const VERTEX_CONSTANT: usize = 47;
    pub(super) const UPLOADED: usize = 48;
    pub(super) const UPLOADED_BYTES: usize = 49;
    pub(super) const REMADE: usize = 50;
    pub(super) const OVER_BYTES: usize = 51;
    pub(super) const ENDED: usize = 52;
    pub(super) const ENDED_NO_PIECE: usize = 53;
    pub(super) const COPY_WAITS: usize = 54;
    pub(super) const RECTS_GONE: usize = 55;
    pub(super) const COUNTS: usize = 56;
}
use at::*;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(number: usize, this_number: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[number].fetch_add(this_number, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (number, this_number, &FRAME);
}

/// The copy queue was told to wait for tile mappings of the pieces'
/// buffers before a submission's copies (`Host::copies_behind_tiles`).
pub(crate) fn copies_waited() {
    add(COPY_WAITS, 1);
}

/// The rectangle expansion found a piece's system copy gone at submission
/// (`crate::draw`): its vertices were zeroed.
pub(crate) fn rects_gone() {
    add(RECTS_GONE, 1);
}

/// The copies a submission sent up (`Host::pieces_send`).
pub(crate) fn sent(copies: &[CopyUp]) {
    add(UPLOADED, copies.len() as u64);
    add(
        UPLOADED_BYTES,
        copies.iter().map(|duplicate| duplicate.len).sum(),
    );
}

/// Counts by where in our code they were asked: the place (a `&'static
/// Location` as an address, 0 while free) and its count. No lock.
#[cfg(feature = "diagnostics")]
struct Askers([(AtomicUsize, AtomicU64); 32]);

#[cfg(feature = "diagnostics")]
impl Askers {
    const fn new() -> Askers {
        Askers([const { (AtomicUsize::new(0), AtomicU64::new(0)) }; 32])
    }

    fn note(&self, location: &'static std::panic::Location<'static>, number: u64) {
        let lookup_key = std::ptr::from_ref(location) as usize;
        for slot in &self.0 {
            let retained = slot.0.load(Relaxed);
            let ours = retained == lookup_key
                || (retained == 0
                    && slot
                        .0
                        .compare_exchange(0, lookup_key, Relaxed, Relaxed)
                        .map_or_else(|current_time| current_time == lookup_key, |_| true));
            if ours {
                slot.1.fetch_add(number, Relaxed);
                return;
            }
        }
    }

    /// The counts since the last take, largest first, as "where n".
    fn take(&self, frames: f64) -> (f64, String) {
        let mut v: Vec<(String, u64)> = self
            .0
            .iter()
            .filter_map(|slot| {
                let (lookup_key, n) = (slot.0.load(Relaxed), slot.1.swap(0, Relaxed));
                // SAFETY: a key is the address of the `&'static Location` it was stored from.
                (lookup_key != 0 && n > 0).then(|| {
                    (
                        unsafe { &*(lookup_key as *const std::panic::Location<'static>) }
                            .to_string(),
                        n,
                    )
                })
            })
            .collect();
        v.sort_by(|x, y| y.1.cmp(&x.1));
        let everything = v.iter().map(|item| item.1).sum::<u64>() as f64 / frames;
        let named = v
            .iter()
            .take(8)
            .map(|(location, n)| format!("{location} {:.1}", *n as f64 / frames))
            .collect::<Vec<_>>()
            .join(", ");
        (everything, named)
    }
}

#[cfg(feature = "diagnostics")]
static ANSWERED: Askers = Askers::new();
#[cfg(feature = "diagnostics")]
static ARENA_ASKERS: Askers = Askers::new();
#[cfg(feature = "diagnostics")]
static WRITERS: Askers = Askers::new();
/// The first 64 KiB blocks of the arena asked for with no piece since the
/// last line.
#[cfg(feature = "diagnostics")]
static FIRST_ARENA: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// Pieces made by bind bit, since the last line.
#[cfg(feature = "diagnostics")]
static BIND_BITS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
/// Shader writes declared by the piece's bind, since the last line.
#[cfg(feature = "diagnostics")]
static WRITE_BINDS: Mutex<BTreeMap<u16, u64>> = Mutex::new(BTreeMap::new());
/// The classes of the pieces of kind "other" seen, each named once.
#[cfg(feature = "diagnostics")]
static OTHER_CLASSES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Diagnostics, since the start: buffer objects made over bytes of a live
/// piece, by whether the bytes are the first object's exactly or only meet
/// them, and by whether the first object's header is still as it was made.
#[cfg(feature = "diagnostics")]
static OVER: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The first of them, named.
#[cfg(feature = "diagnostics")]
static OVER_NAMED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Diagnostics: buffer object `object` is made over bytes of the live
/// piece `old` at `address`: counted by what the two are, the first 24
/// named with the title's chain at the second making. A live piece's
/// object was not ended by the title (`ended`); whether it is still there
/// is read from its header: its memory (+0x18) the piece's system copy
/// and, unless it is a constant buffer (whose +0x38 is a view record), its
/// +0x38 the piece's address. A header that changed is a placed object
/// whose chunk was used again with no end.
#[cfg(feature = "diagnostics")]
#[allow(clippy::too_many_arguments)]
fn made_over(
    address: u64,
    piece: &Piece,
    created: u64,
    object: usize,
    vtable: usize,
    system: usize,
    length: usize,
    bind: u16,
) {
    let data_word = |location: usize| {
        let mut retained = [0u8; 8];
        host::read_title((piece.object + location) as *const u8, &mut retained)
            .then(|| u64::from_le_bytes(retained))
    };
    let as_made = data_word(0x18) == Some(piece.system as u64)
        && (piece.bind & 4 != 0 || data_word(0x38) == Some(address));
    let same_bytes = piece.system == system && piece.used == length;
    let case = usize::from(!same_bytes) * 2 + usize::from(!as_made);
    OVER[case].fetch_add(1, Relaxed);
    static NAMED: AtomicU64 = AtomicU64::new(0);
    if NAMED.fetch_add(1, Relaxed) < 24 {
        OVER_NAMED.lock().unwrap_or_else(|error| error.into_inner()).push(format!(
            "first: object {:#x} {:?} bind {:#x} memory {:#x}+{:#x} made {} makings ago, its header {}; second: \
             object {object:#x} {:?} bind {bind:#x} memory {system:#x}+{length:#x}; by {}",
            piece.object,
            piece.kind,
            piece.bind,
            piece.system,
            piece.used,
            created.saturating_sub(piece.id),
            if as_made { "as it was made" } else { "changed" },
            kind_of(vtable),
            crate::writers::chain_text(&crate::writers::title_chain()),
        ));
    }
}

/// Diagnostics: a piece made with bind `bind`: counted by bit; one with a
/// vertex or index bit and the constant-buffer bit (its +0x38 a record,
/// which the rewritten loads would bind as an address) is named once; a
/// class of kind "other" is named once.
#[cfg(feature = "diagnostics")]
fn made_bind(bind: u16, category: Kind, vtable: usize) {
    for (bit, bind_bit) in BIND_BITS.iter().enumerate() {
        if bind >> bit & 1 != 0 {
            bind_bit.fetch_add(1, Relaxed);
        }
    }
    if bind & 3 != 0 && bind & 4 != 0 {
        add(VERTEX_CONSTANT, 1);
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                bind = format_args!("{bind:#x}"),
                vtable = format_args!("{vtable:#x}"),
                "pieces: a buffer with a vertex or index bind and the constant-buffer bit has a piece; its +0x38 is a \
                 view record, which the root view loads take for an address (said once; counted)"
            )
        });
    }
    if category == Kind::Other {
        let mut visited = OTHER_CLASSES
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !visited.contains(&vtable) {
            visited.push(vtable);
            tracing::debug!(
                vtable = format_args!("{vtable:#x}"),
                bind = format_args!("{bind:#x}"),
                "pieces: a piece of a buffer object of another class than placed buffers and vertex buffers (said once \
                 per class)"
            );
        }
    }
}

/// The frame lines (diagnostics), with the range open.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let c: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let per = |number: usize| c[number] as f64 / frames;
    let mb = |number: usize| c[number] as f64 / 1e6 / frames;
    let (live, live_bytes, large, own, resting, waiting) =
        state().as_ref().map_or((0, 0, 0, 0, 0, 0), |value| {
            (
                value.pieces.len(),
                value
                    .pieces
                    .values()
                    .map(|this_piece| this_piece.len)
                    .sum::<u64>(),
                value
                    .buffers
                    .values()
                    .filter(|this_buffer| this_buffer.free.is_some())
                    .count(),
                value
                    .buffers
                    .values()
                    .filter(|this_buffer| this_buffer.free.is_none())
                    .count(),
                value.resting.len(),
                value.bytes,
            )
        });
    tracing::debug!(
        "  pieces per frame: made {:.2} placed, {:.2} vertex copies, {:.2} other ({:.2} MB, {:.2} ms on the making \
         threads); vertex copies' fills {:.2} ({:.3} MB), fills with no piece {:.2}; copies sent up {:.2} ({:.2} MB); \
         released by the allocator {:.2}, at their object's end {:.2} (ends of objects in the arena with no piece \
         {:.2}), at their object's making again {:.2}; spaces free again once the submissions started at their \
         release finished {:.2}; buffer objects made over bytes a live piece has {:.2} ({:.3} MB of such bytes); large \
         buffers made {:.3}, own buffers made {:.3}; now \
         {live} pieces ({} MB), {large} large buffers, {own} own buffers, {resting} spaces waiting, {:.1} MB up \
         waiting; refused (served from title memory) {}: no slot {}, no buffer {}; upload memory refused {}, reads \
         not all there {}, waits for upload memory {:.2} ({:.2} gave up after 1 s)",
        per(MADE),
        per(MADE + 1),
        per(MADE + 2),
        mb(MADE_BYTES),
        c[MADE_US] as f64 / 1e3 / frames,
        per(FILLS),
        mb(FILL_BYTES),
        per(FILLS_NO_PIECE),
        per(UPLOADED),
        mb(UPLOADED_BYTES),
        per(RELEASED),
        per(ENDED),
        per(ENDED_NO_PIECE),
        per(REMADE),
        per(SETTLED),
        per(OVER_LIVE),
        mb(OVER_BYTES),
        per(LARGE_MADE),
        per(OWN_MADE),
        live_bytes >> 20,
        waiting as f64 / 1e6,
        c[REFUSED],
        c[NO_SLOT],
        c[NO_BUFFER],
        c[NO_UPLOAD],
        c[UNREADABLE],
        per(WAITS),
        per(WAIT_TIMEOUTS),
    );
    let n = sparse::counts(Class::Geometry);
    let mib = |number: u64| number as f64 / (1 << 20) as f64;
    // What the live pieces would hold with memory in steps of each size:
    // the steps any piece lies on (the pieces are in address order).
    const STEPS: [u64; 4] = [64 << 10, 256 << 10, 1 << 20, 4 << 20];
    let on_steps: [u64; 4] = state().as_ref().map_or([0; 4], |value| {
        let mut retained = [0u64; 4];
        let mut following = [0u64; 4];
        for (&address, p) in &value.pieces {
            for (this_index, step) in STEPS.iter().enumerate() {
                let first = (address / step).max(following[this_index]);
                let finish = (address + p.len).div_ceil(*step);
                if finish > first {
                    retained[this_index] += (finish - first) * step;
                    following[this_index] = finish;
                }
            }
        }
        retained
    });
    tracing::debug!(
        "  pieces, the large buffers as reserved buffers with memory where pieces lie (tiled resources tier {}; from \
         tier 2): {} alive ({:.0} MB reserved, {:.1} MB with memory in {} chunks mapped); per frame: chunks mapped \
         {:.2}, unmapped {:.2}, the copy queue told to wait for mappings {:.2}; since the start: pieces refused for \
         want of a chunk's memory {} (expected 0), large buffers made whole instead {}; the live pieces lie on {:.0} \
         MB in steps of 64 KiB, {:.0} of 256 KiB, {:.0} of 1 MiB, {:.0} of 4 MiB (own buffers with them)",
        n.tier,
        n.buffers,
        mib(n.reserved),
        mib(n.held),
        n.mapped,
        n.maps as f64 / frames,
        n.unmaps as f64 / frames,
        per(COPY_WAITS),
        n.refused,
        n.whole,
        mib(on_steps[0]),
        mib(on_steps[1]),
        mib(on_steps[2]),
        mib(on_steps[3]),
    );
    let (answered, answerers) = ANSWERED.take(frames);
    let (arena, arena_askers) = ARENA_ASKERS.take(frames);
    let first: Vec<u64> = mem::take(
        &mut *FIRST_ARENA
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
    );
    tracing::debug!(
        "  pieces per frame, lookups answered from pieces {answered:.0} ({answerers}; a bind kept by a draw's memo or \
         a staged view asks once); arena addresses with no piece \
         answered as title memory {arena:.1} ({arena_askers}; the first blocks: {})",
        first
            .iter()
            .map(|b| format!("{:#x}", b << 16))
            .collect::<Vec<_>>()
            .join(", "),
    );
    let (writes, writers) = WRITERS.take(frames);
    let binds: BTreeMap<u16, u64> = mem::take(
        &mut *WRITE_BINDS
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
    );
    tracing::debug!(
        "  pieces per frame, shader writes declared into pieces {writes:.2} ({writers}; {:.2} MB), by kind {}, by bind \
         {}; into the range with no piece {:.2}",
        mb(WRITE_BYTES),
        KINDS
            .iter()
            .enumerate()
            .map(|(i, k)| format!("{k} {:.2}", per(WRITES + i)))
            .collect::<Vec<_>>()
            .join(", "),
        binds
            .iter()
            .map(|(b, n)| format!("{b:#x} {:.2}", *n as f64 / frames))
            .collect::<Vec<_>>()
            .join(", "),
        per(WRITES_NO_PIECE),
    );
    tracing::debug!(
        "  pieces per frame, the layer's reads at a piece's address, from its system copy: {}; of pieces a program was \
         declared to write (the card's bytes differ): {}; at an address of the range with no piece {:.2}; rectangles \
         whose system copy was gone at submission (not drawn) {:.2}; writes of ours refused (expected 0): {}; \
         writes of ours into a live piece's system copy (expected 0): bottom-of-pipe \
         {:.2}, title copies {:.2}",
        READERS
            .iter()
            .enumerate()
            .map(|(i, r)| format!("{r} {:.2}", per(READS + i)))
            .collect::<Vec<_>>()
            .join(", "),
        READERS
            .iter()
            .enumerate()
            .map(|(i, r)| format!("{r} {:.2}", per(READS_WRITTEN + i)))
            .collect::<Vec<_>>()
            .join(", "),
        per(READ_NO_PIECE),
        per(RECTS_GONE),
        REFUSALS
            .iter()
            .enumerate()
            .map(|(i, r)| format!("{r} {:.2}", per(REFUSED_WRITES + i)))
            .collect::<Vec<_>>()
            .join(", "),
        per(OURS),
        per(OURS + 1),
    );
    let bits: Vec<String> = BIND_BITS
        .iter()
        .enumerate()
        .filter_map(|(bit, bind_bit)| {
            let swap_result = bind_bit.swap(0, Relaxed);
            (swap_result > 0)
                .then(|| format!("{:#x} {:.2}", 1u32 << bit, swap_result as f64 / frames))
        })
        .collect();
    tracing::debug!(
        "  pieces per frame, the title's premises: pieces made by bind bit {}; with a vertex or index bit and the \
         constant-buffer bit {:.2} (expected 0); vertex copies filled again after a lookup answered from them {:.2} (expected 0); \
         ray-tracing vertex headers outside the vertex buffer's piece {:.2}; compute graph sources with no piece \
         {:.2}, asking past their piece's end {:.2}",
        if bits.is_empty() {
            "none".to_owned()
        } else {
            bits.join(", ")
        },
        per(VERTEX_CONSTANT),
        per(FILLED_BOUND),
        per(HEADER_OUTSIDE),
        per(ALIAS_NO_PIECE),
        per(ALIAS_PAST_END),
    );
    let over: Vec<u64> = OVER
        .iter()
        .map(|this_over| this_over.load(Relaxed))
        .collect();
    if over.iter().any(|&this_over| this_over > 0) {
        tracing::debug!(
            "  pieces, buffer objects made over bytes of a live piece since the start: over the same bytes, the first \
             object's header as it was made {}, changed {}; over other bytes that meet them, as it was made {}, \
             changed {}",
            over[0],
            over[1],
            over[2],
            over[3],
        );
        for line in
            mem::take(&mut *OVER_NAMED.lock().unwrap_or_else(|error| error.into_inner())).iter()
        {
            tracing::debug!("  pieces, a buffer object made over bytes of a live piece: {line}");
        }
    }
}

#[cfg(test)]
mod shadow_table_tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn sparse_large_slots_hit_tls_while_reclaimable_and_own_slots_never_pin() {
        let table: PieceShadowTable<u64> = PieceShadowTable::new();
        let _ = table.reset(4);
        let tls = RefCell::new(PieceShadowCache::new(0));

        let sparse_large = Arc::new(111u64);
        let reclaimable_or_own = Arc::new(222u64);
        let displaced = table.set_range_with(0, 1, Arc::clone(&sparse_large), true, || {});
        assert!(displaced.is_empty());
        let displaced = table.set_range_with(2, 2, Arc::clone(&reclaimable_or_own), false, || {});
        assert!(displaced.is_empty());

        // First lookup of sparse large slot populates TLS (table + local + TLS = 3 refs).
        let first = table.lookup(0, &tls).unwrap();
        assert!(matches!(first, ShadowHit::Kept(_)));
        assert_eq!(Arc::strong_count(&sparse_large), 3);

        // Subsequent lookups hit TLS without touching RwLock or bumping Arc strong count.
        {
            let _hold_write = table.write();
            let second = table.lookup(0, &tls).unwrap();
            assert!(matches!(second, ShadowHit::Kept(_)));
            assert_eq!(Arc::strong_count(&sparse_large), 3);
        }

        // Transient slots hit without the read lock and hold only a weak reference in TLS.
        for _ in 0..2 {
            let got = table.lookup(2, &tls).unwrap();
            assert!(
                matches!(got, ShadowHit::Shared(ref shadow) if Arc::ptr_eq(shadow, &reclaimable_or_own))
            );
            assert_eq!(Arc::strong_count(&reclaimable_or_own), 4);
        }
        {
            let _hold_write = table.write();
            assert!(
                matches!(table.lookup(2, &tls), Some(ShadowHit::Shared(shadow))
                if Arc::ptr_eq(&shadow, &reclaimable_or_own))
            );
        }
        assert_eq!(Arc::strong_count(&reclaimable_or_own), 3);

        // Detaching returns ShadowSlots to drop outside the write lock; strong count drops to 1 immediately
        // even without the reader thread ever calling lookup() again.
        let detached = {
            let mut lock_guard = table.write();
            table.detach_locked(&mut lock_guard, 2, 2)
        };
        assert_eq!(detached.len(), 2);
        drop(detached);
        assert_eq!(Arc::strong_count(&reclaimable_or_own), 1);
        let reclaimed = Arc::downgrade(&reclaimable_or_own);
        drop(reclaimable_or_own);
        assert!(reclaimed.upgrade().is_none());

        // Epoch bump from detach_locked invalidated TLS; next lookup reloads sparse large slot cleanly.
        drop(first);
        let reloaded = table.lookup(0, &tls).unwrap();
        assert!(matches!(reloaded, ShadowHit::Kept(_)));
        assert_eq!(Arc::strong_count(&sparse_large), 3);

        // Reset invalidates TLS and releases the cached Arc on next lookup.
        let previous = table.reset(4);
        drop(previous);
        drop(reloaded);
        assert!(table.lookup(0, &tls).is_none());
        assert_eq!(Arc::strong_count(&sparse_large), 1);
    }

    #[test]
    fn direct_mapped_collisions_check_the_full_slot_tag() {
        let table = PieceShadowTable::new();
        let alias = SHADOW_CACHE_SLOTS as u32;
        let _ = table.reset(alias as usize + 1);
        let _ = table.set_range_with(0, 1, Arc::new(10), true, || {});
        let _ = table.set_range_with(alias, 1, Arc::new(20), false, || {});
        let tls = RefCell::new(PieceShadowCache::new(0));

        assert!(matches!(table.lookup(0, &tls), Some(ShadowHit::Kept(shadow)) if **shadow == 10));
        assert!(
            matches!(table.lookup(alias, &tls), Some(ShadowHit::Shared(shadow)) if *shadow == 20)
        );
        assert!(matches!(table.lookup(0, &tls), Some(ShadowHit::Kept(shadow)) if **shadow == 10));

        let empty_alias = 2 * alias;
        assert!(table.lookup(empty_alias, &tls).is_none());
        {
            let _hold_write = table.write();
            assert!(table.lookup(empty_alias, &tls).is_none());
        }
        assert!(
            matches!(table.lookup(alias, &tls), Some(ShadowHit::Shared(shadow)) if *shadow == 20)
        );
    }

    #[test]
    fn detached_transient_is_never_used_for_a_recycled_slot() {
        let table = PieceShadowTable::new();
        let _ = table.reset(1);
        let old = Arc::new(10);
        let _ = table.set_range_with(0, 1, Arc::clone(&old), false, || {});
        let tls = RefCell::new(PieceShadowCache::new(0));
        assert!(
            matches!(table.lookup(0, &tls), Some(ShadowHit::Shared(shadow)) if Arc::ptr_eq(&shadow, &old))
        );

        let detached = {
            let mut lock_guard = table.write();
            table.detach_locked(&mut lock_guard, 0, 1)
        };
        drop(detached);
        assert!(table.lookup(0, &tls).is_none());

        let new = Arc::new(20);
        let _ = table.set_range_with(0, 1, Arc::clone(&new), false, || {});
        assert!(
            matches!(table.lookup(0, &tls), Some(ShadowHit::Shared(shadow)) if Arc::ptr_eq(&shadow, &new))
        );
    }

    #[test]
    fn replacement_invalidates_another_threads_live_weak_and_empty_hits() {
        let table = PieceShadowTable::new();
        drop(table.reset(2));
        let tls = RefCell::new(PieceShadowCache::new(0));
        let previous = Arc::new(11);
        drop(table.set_range_with(0, 1, previous.clone(), false, || {}));
        drop(table.lookup(0, &tls).unwrap());
        assert!(table.lookup(1, &tls).is_none());
        std::thread::scope(|scope| {
            scope.spawn(|| drop(table.set_range_with(0, 2, Arc::new(22), false, || {})));
        });
        for slot in 0..2 {
            assert!(matches!(table.lookup(slot, &tls), Some(ShadowHit::Shared(s)) if *s == 22));
        }
        assert_eq!(Arc::strong_count(&previous), 1);
    }

    #[test]
    fn exhausted_generation_cannot_reuse_a_cached_answer() {
        let table = PieceShadowTable::new();
        drop(table.reset(1));
        let tls = RefCell::new(PieceShadowCache::new(0));
        table.epoch.0.store(u64::MAX - 1, Ordering::Relaxed);
        drop(table.set_range_with(0, 1, Arc::new(11), true, || {}));
        drop(table.lookup(0, &tls).unwrap());
        drop(table.reset(1));
        assert_eq!(table.epoch.0.load(Ordering::Acquire), u64::MAX);
        assert!(table.lookup(0, &tls).is_none());
    }

    #[test]
    fn expired_weak_cache_hit_falls_back_to_the_table() {
        let table = PieceShadowTable::new();
        let _ = table.reset(1);
        let _ = table.set_range_with(0, 1, Arc::new(20), false, || {});
        let mut cache = PieceShadowCache::new(table.epoch.0.load(Ordering::Acquire));
        let expired = Arc::downgrade(&Arc::new(10));
        cache.slots[0] = Some(CachedShadowSlot {
            slot: 0,
            shadow: CachedShadow::Transient(expired),
        });
        let tls = RefCell::new(cache);

        assert!(matches!(table.lookup(0, &tls), Some(ShadowHit::Shared(shadow)) if *shadow == 20));
    }

    #[test]
    fn detach_and_reset_never_drop_under_write_lock() {
        struct DropChecksUnlocked {
            table: Arc<PieceShadowTable<DropChecksUnlocked>>,
            dropped_unlocked: Arc<AtomicBool>,
        }
        impl Drop for DropChecksUnlocked {
            fn drop(&mut self) {
                assert!(
                    self.table.slots.try_write().is_ok(),
                    "Shadow must never drop while SHADOWS.write() is held"
                );
                self.dropped_unlocked.store(true, Ordering::Release);
            }
        }

        let table = Arc::new(PieceShadowTable::<DropChecksUnlocked>::new());
        let _ = table.reset(2);
        let dropped_unlocked = Arc::new(AtomicBool::new(false));
        let item = Arc::new(DropChecksUnlocked {
            table: Arc::clone(&table),
            dropped_unlocked: Arc::clone(&dropped_unlocked),
        });
        let _ = table.set_range_with(0, 1, item, false, || {});

        let detached = {
            let mut lock_guard = table.write();
            table.detach_locked(&mut lock_guard, 0, 1)
        };
        assert!(!dropped_unlocked.load(Ordering::Acquire));
        drop(detached);
        assert!(dropped_unlocked.load(Ordering::Acquire));
    }
}
