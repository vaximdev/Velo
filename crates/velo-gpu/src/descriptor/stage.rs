//! Host views made once per record, for the lists of view slots a draw's
//! tables are read through (`crate::draw`, `table_lists`).
//!
//! The title makes a view once, when it makes the resource, and a draw
//! copies its 32-byte record into the draw's table. None of the making of
//! the record's host view depends on the draw: here a record's host view is
//! made once, in a slot of the staged region of the shader-visible view
//! heap made first ([`use_region`]), and a list names that slot itself.
//! The staged slot holds its host resource. A list takes no hold of the
//! staged views it names: a view that ends waits, its slot and its host
//! resource kept, until every list that could have named it has ended (the
//! order of lists, below).
//!
//! A staged view is the view [`super::host::make`] makes for its record
//! until one of these, which are all there is:
//! - the title releases the resource a table entry's view names
//!   ([`forgot`]): the entry's generation moves;
//! - the host copy a buffer view found by address stops being the answer
//!   for that address ([`changed`]: a title buffer registered or
//!   unregistered there, a taken copy let go, a window made).
//!   A window of memory outside buffers and a texture's host copy are let
//!   go only when nothing holds their host resource, and a staged view
//!   holds it: they do not change under one;
//! - with `crate::texevents` or `crate::formatviews` on, the texture a
//!   placed texture's view shows changes: its entry is made, replaced or
//!   removed at the title's events, or a texture object comes to lie or
//!   lies no more at its address ([`changed`] of the address, by
//!   `crate::texevents` and `crate::resource`).
//!
//! Each is told at its event, and the views it meets answer no more from
//! then on: a bind finds none and makes the view again, in another slot
//! (the old one ends, below, when it is let go). Nothing is checked at a
//! use.
//!
//! **The order of lists.** A draw state that names staged slots is *live*
//! ([`Live`]) from its first bind of tables through lists, with a serial of
//! a count that only grows, until its submission has run or it is reset or
//! dropped (`crate::draw`'s `State`: the title's list, with every host list
//! it was cut into). A staged view ends in one of these ways, which are all
//! there are: a kept view of a table's entry let go or replaced in its
//! entry ([`sweep`], a making); a view kept by address taken out of its map
//! (a change met it, [`sweep`]); a view made at a bind that a change met
//! while it was made (it was never put where another finds it); a set of
//! views of per-frame memory let go by its thread ([`FrameSet`]). Each first
//! makes the view answer no more (the entry's word cleared or replaced and
//! its place in the entry with it, the map's entry removed, the set's slots'
//! owners cleared), and only then reads the count as its stamp and waits
//! ([`retire`]); its slots go back and its host resources are let go when no
//! live list has a serial at or below the stamp. The serial is given and the
//! stamp read under one lock ([`ORDER`]): a list made live after the stamp
//! sees the view answer no more at its first look, and every list that may
//! have looked before is live with a serial at or below the stamp. So what a
//! live list found stands until it ends: a slot it named shows the same
//! view, and the view (its record, its resolved copy or texture) is read
//! through a plain reference, with no lock and no reference count taken for
//! the list ([`take`], [`find`]). A list that stays live holds back every view that
//! ends after it was made live (the report gives the age of the oldest).
//!
//! A view the title made of no resource (its own null views, shown where a
//! pass binds nothing) is staged as the host's null view of its kind.
//!
//! Views not staged, made at a single slot of the list's own: views whose
//! making is refused (they may be made later), and views when no staging
//! slot is free.
//!
//! **Views of resources** (records of a table entry, `super::Views`) are
//! kept in a table by the entry's index: one word answers the generation
//! it was made for and its slot ([`quick`]). A record's entry is locked
//! while its view is made, so it is made once.
//!
//! **Views of placed memory whose end the layer is told** are kept the
//! same way, in a table of their own ([`PLACED_TABLE`]): shader views of
//! placed textures and of mip handles, and views of the buffers of
//! streamed memory (`crate::pieces`: a view the title makes of a buffer
//! object placed in a streamed resource names the object's piece). Their
//! records name the view whole and have no index of `super::Views`; the
//! entry is given at the title's write of the view ([`carry`], [`named`])
//! and its number and generation ride in the record's carried words, which
//! the title's fills and copies take along. A record is not written again
//! when its view's slot changes (a change of what lies at the address, the
//! view let go as idle), so it cannot carry the slot: it carries the entry,
//! whose word gives the slot of the moment. An entry ends when what lies at
//! its address leaves ([`left`]: the registry's entry removed, a mip handle
//! released, `crate::texevents`; a piece released, `crate::pieces`), which
//! is what bounds the table: a title writes views of placed memory without
//! end, and nothing else says when the last record naming one is gone. A
//! view placed at the memory of a texture object ends so only where that
//! memory is released; elsewhere its entry stays, as its texture does
//! (`crate::resource` `PLACED_TEXTURES`). A record whose entry ended names
//! its view by the path below.
//!
//! Other views of placed memory that outlive a frame (placed buffers
//! outside the graphics heap and the pieces' range, whose end nothing
//! tells; a record that carries no entry, or one that ended) are kept in
//! maps by the record's words ([`SHARED`]), and a change finds those it
//! meets by their range ([`RANGED_PLACED`]) and says so on the view. All
//! let a view go that no list used for [`IDLE_FRAMES`] frames ([`sweep`]).
//!
//! **Views of per-frame memory** are not kept so. A placed buffer view
//! whose memory lies in the title's graphics heap (the transient pool and
//! the frame heaps: memory the title hands out anew every frame, with a
//! view made over it by a device call at each use) is made when the title makes it ([`carry`]), by the
//! calling thread, in a staging slot of that thread's set for the frame
//! ([`FrameSet`]); the record carries the slot, the set and the view's
//! place in it, and a bind takes the slot, and the view there
//! ([`Heap::framed`]), while the set has it ([`Heap::owner`]). A record
//! without one (made before the staging region was, or met by a change
//! since) is made by the thread that binds it, in its set, and found again
//! by that thread in that frame only. A set ends when its thread has begun
//! another frame, and its slots wait together as a staged view's does.
//!
//! **Views of bytes of the fed heap** are not made at all: a placed shader
//! view the title describes as raw or structured, whose buffer and bytes
//! lie in the graphics heap fed in the card's memory (`crate::heapfeed`),
//! reads the fed heap's one copy at a place that stands for the run,
//! whatever the title registers or releases (`super::host::fed_bytes` says
//! why). Its record carries the bytes' address and length
//! ([`carried_bytes`]), and a table's list names them by their place in the
//! heap view (`crate::draw`'s `bytes_word`): no slot, no view, nothing to
//! end. Typed and unordered views, views outside the fed heap, and all of
//! them before the fed heap's card buffer is made keep the path above (counted by why,
//! [`ways`]); so does one whose bytes a list cannot name so, and one read
//! by a stage whose program takes its entry as a slot alone, made at a bind.

use super::GENERATIONS;
use super::history_window;
use super::host;
use super::host::NotFed;
use super::host::Shifts;
use super::host::TextureUse;
use super::placed_address;
use super::v2_fast;
use super::v2_fast::AtomicChangeRing;
use crate::directslab;
use crate::directslab::DirectLease;
use crate::draw;
use crate::frame;
use crate::mini_pix;
use crate::mini_pix::OpKind;
use crate::mips;
use crate::pieces;
use crate::poolheap;
use crate::regions;
use crate::resource;
use crate::resource::PlacedPin;
use crate::shadow::Shadow;
use crate::shows;
use crate::w4;
use crate::w4::Count;
use std::any;
use std::collections::BTreeMap;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::env;
use std::hash;
use std::hash::{BuildHasherDefault, Hasher};
use std::hint;
use std::iter;
use std::mem;
use std::ops;
use std::ptr;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::TryLockError;
use std::sync::atomic::{
    AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::AcqRel,
    Ordering::Acquire, Ordering::Relaxed,
};
use std::sync::atomic::{Ordering::Release, Ordering::SeqCst};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};
use std::thread;

use windows::Win32::Graphics::Direct3D12::*;

use super::{KIND_SHIFT, MIP, PLACED, Record, View, view_at};
use crate::object::This;

/// Slots a thread takes from the region at a time.
const BLOCK: u32 = 256;
/// Frames after its last use at which a kept view is let go, and how often
/// the submitting thread looks.
const IDLE_FRAMES: u64 = 4;
const SWEEP_FRAMES: u64 = 4;
/// The views of per-frame memory a thread has in one set at most: past it
/// the thread begins another set within the frame (a title that presents
/// nothing for a long time has no frames to end one).
const FRAMED_MOST: usize = 1 << 15;
/// Changes of host copies kept for those that ask what was told since a
/// count ([`met_since`], [`changes_in`]).
const LOG: usize = 4096;
/// Extended change-log capacity (`VIKING_CHANGE_LOG`, default 2^18 entries =
/// ~6 MiB) so heavy world-streaming bursts (>4,096 copy changes between two
/// frames) do not overflow `changes_in` and force a full-heap buffer-view scan.
fn log_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| log_most_of(env::var("VIKING_CHANGE_LOG").ok().as_deref()))
}

fn log_most_of(requested: Option<&str>) -> usize {
    requested
        .and_then(|this_requested| this_requested.trim().parse::<usize>().ok())
        .map_or(1 << 18, |value| value.clamp(LOG, 1 << 22))
}

/// Whether a change told after `stamp` met `[start, end)` in `log`, bounded to
/// the newest [`LOG`] entries so per-view lookups stay O(LOG) even with a
/// longer log.
fn met_in(log: &VecDeque<(u64, u64, u64)>, timestamp: u64, (begin, finish): (u64, u64)) -> bool {
    let oldest = log.get(log.len().saturating_sub(LOG));
    oldest.is_some_and(|this_oldest| this_oldest.0 > timestamp.saturating_add(1))
        || log
            .iter()
            .rev()
            .take(LOG)
            .take_while(|this_log| this_log.0 > timestamp)
            .any(|this_log| this_log.1 < finish && begin < this_log.2)
}
const BUFFER: u32 = 1;

/// On lines of memory of its own (64 bytes each): what recording threads
/// write, kept off the lines of what every one of them reads at each view
/// it names (a write to a line sends it from the other processors' caches).
#[repr(align(64))]
struct Apart<T>(T);

impl<T> ops::Deref for Apart<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// Metadata bits per staging slot for zero-`Create*View` `space4` static-view copies.
const STATIC_META_VALID: u8 = 1 << 0;
const STATIC_META_UAV: u8 = 1 << 1;
const STATIC_META_BUFFER: u8 = 1 << 2;

/// Outcome of probing a staged view slot for a promoted `space4` `StaticView`.
pub(crate) enum StagedStaticCpu {
    /// Staged slot holds a valid non-null descriptor matching `(uav, require_buffer)`
    /// in the CPU-only shadow heap; safe to copy via `CopyDescriptors*` while `Live` holds.
    Match(D3D12_CPU_DESCRIPTOR_HANDLE),
    /// Slot is in the staging region and its CPU shadow is enabled, but the staged
    /// descriptor is null, wrong SRV/UAV polarity, or non-buffer for a raw `shape == 11` view.
    NullOrMismatch,
    /// Slot is outside the staging region or CPU shadow heap is unavailable; caller falls back.
    NotStaged,
}

fn static_slot_meta(view: &View) -> u8 {
    let is_uav = matches!(view, View::Unordered(..) | View::Placed(true, ..));
    let is_buffer = match view {
        View::Placed(_, resource, _) => resource[0] == BUFFER,
        View::Shader(r, _) | View::Unordered(r, _, _) => {
            resource::buffer_bytes(*r as This).is_some()
        }
        _ => false,
    };
    STATIC_META_VALID
        | if is_uav { STATIC_META_UAV } else { 0 }
        | if is_buffer { STATIC_META_BUFFER } else { 0 }
}

struct Heap {
    /// Held for its slots.
    _heap: ID3D12DescriptorHeap,
    cpu: usize,
    /// Matching CPU-only (`D3D12_DESCRIPTOR_HEAP_FLAG_NONE`) shadow heap so
    /// `space4` static-view tables can copy already-built descriptors via
    /// `CopyDescriptors*` instead of re-invoking `CreateSRV`/`CreateUAV`.
    _shadow_heap: Option<ID3D12DescriptorHeap>,
    shadow_cpu: usize,
    step: usize,
    /// The heap's slot of staging slot 0 (the region's first slot in the
    /// shader-visible view heap), and how many staging slots there are.
    base: u32,
    slots: u32,
    /// Slots never handed out start here.
    next: Apart<AtomicU32>,
    /// The heap's table of raw view shifts (`super::host::write_shift`).
    shifts: Option<Arc<Shifts>>,
    /// Slots given back.
    free: Apart<Mutex<Vec<u32>>>,
    /// Per-slot `STATIC_META_*` bits published with `Release` after `shadow_cpu` is written.
    slot_meta: Box<[AtomicU8]>,
    /// Of each staging slot, the serial of the set of views of per-frame
    /// memory ([`FrameSet`]) that has it while the view there stands; 0:
    /// none (a slot of a kept view, a free one, or a view a change met).
    owner: Box<[AtomicU64]>,
    /// Of each staging slot, the view of per-frame memory a set made there
    /// ([`FrameSet::add`], stored before the owner): what a record that
    /// carries the slot is found by while its owner is the record's set.
    /// Null once the slot went back.
    framed: Box<[AtomicPtr<Framed>]>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Heap {}
// SAFETY: as above.
unsafe impl Sync for Heap {}

/// The region of the shader-visible view heap made first
/// (`super::host::HostHeap::new`).
static REGION: Apart<OnceLock<Heap>> = Apart(OnceLock::new());

/// Staging slots `base..base + slots` of the
/// shader-visible view heap `heap` (its slot 0 at `cpu`, `step` bytes
/// apart) hold the staged views; its table of raw view shifts is
/// `shifts`. The first view heap made gives them; a later one is told
/// nothing.
pub(crate) fn use_region(
    heap: &ID3D12DescriptorHeap,
    cpu: usize,
    step: u32,
    base: u32,
    slots: u32,
    shifts: Option<Arc<Shifts>>,
) {
    let (shadow_heap, shadow_cpu) = crate::host::host()
        .and_then(|value| {
            // SAFETY: plain non-shader-visible CPU descriptor heap matching `slots`.
            let descriptor_heap: ID3D12DescriptorHeap = unsafe {
                value
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: slots,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                        NodeMask: 0,
                    })
            }
            .ok()?;
            // SAFETY: live CPU-only descriptor heap.
            let begin = unsafe { descriptor_heap.GetCPUDescriptorHandleForHeapStart().ptr };
            Some((Some(descriptor_heap), begin))
        })
        .unwrap_or((None, 0));
    let created = REGION.set(Heap {
        _heap: heap.clone(),
        cpu: cpu + base as usize * step as usize,
        _shadow_heap: shadow_heap,
        shadow_cpu,
        step: step as usize,
        next: Apart(AtomicU32::new(0)),
        shifts,
        free: Apart(Mutex::new(Vec::new())),
        base,
        slots,
        slot_meta: (0..slots).map(|_| AtomicU8::new(0)).collect(),
        owner: (0..slots).map(|_| AtomicU64::new(0)).collect(),
        framed: (0..slots)
            .map(|_| AtomicPtr::new(ptr::null_mut()))
            .collect(),
    });
    if created.is_err() {
        tracing::warn!(
            "staged views: a second shader-visible view heap, the lists of its tables name single slots, not staged views"
        );
    }
}

/// Whether `heap` is the view heap that holds the staged views.
pub(crate) fn region_in(heap: &ID3D12DescriptorHeap) -> bool {
    REGION.get().is_some_and(|value| {
        windows::core::Interface::as_raw(&value._heap) == windows::core::Interface::as_raw(heap)
    })
}

fn heap() -> Option<&'static Heap> {
    REGION.get()
}

/// The staging slot heap slot `index` is, numbered from 0 (`crate::draw`'s
/// bits per slot); none outside the region.
pub(crate) fn numbered(index: u32) -> Option<usize> {
    let heap = heap()?;
    index
        .checked_sub(heap.base)
        .filter(|&item| item < heap.slots)
        .map(|item| item as usize)
}

/// Where staging slot `slot` is.
fn cpu(heap: &Heap, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
    D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: heap.cpu + slot as usize * heap.step,
    }
}

/// Where staging slot `slot` sits in the CPU-only shadow heap, if present.
#[inline]
fn shadow_cpu(heap: &Heap, slot: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
    (heap.shadow_cpu != 0).then_some(D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: heap.shadow_cpu + slot as usize * heap.step,
    })
}

/// Looks up the CPU-only shadow descriptor for shader-visible heap index `heap_index`
/// when `heap_index` lies in the staging region. Caller must hold an active [`Live`]
/// guard so the slot and its backing resource stay alive for the command list.
#[inline]
pub(crate) fn static_view_cpu(heap_index: u32, uav: bool, require_buffer: bool) -> StagedStaticCpu {
    let Some(heap) = heap() else {
        return StagedStaticCpu::NotStaged;
    };
    if heap.shadow_cpu == 0 {
        return StagedStaticCpu::NotStaged;
    }
    let Some(slot) = heap_index
        .checked_sub(heap.base)
        .filter(|&item| item < heap.slots)
    else {
        return StagedStaticCpu::NotStaged;
    };
    let metadata = heap.slot_meta[slot as usize].load(Acquire);
    if (metadata & STATIC_META_VALID) == 0
        || ((metadata & STATIC_META_UAV) != 0) != uav
        || (require_buffer && (metadata & STATIC_META_BUFFER) == 0)
    {
        return StagedStaticCpu::NullOrMismatch;
    }
    StagedStaticCpu::Match(D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: heap.shadow_cpu + slot as usize * heap.step,
    })
}

/// Builds `view` into `heap`'s staging slot `slot` (CPU shadow first + 1-slot
/// `CopyDescriptorsSimple` into the shader-visible heap when the CPU shadow exists).
#[inline]
fn make_staged_descriptor(
    heap: &Heap,
    slot: u32,
    resource_view: &View,
) -> (
    Option<(Option<ID3D12Resource>, u32)>,
    Option<Arc<DirectLease>>,
) {
    let gpu_at = cpu(heap, slot);
    if let Some(sh_at) = shadow_cpu(heap, slot) {
        let (created, direct_lease) =
            directslab::capture_view_lease(|| host::make(resource_view, sh_at));
        if let Some((ref resource, _)) = created {
            if let Some(h) = crate::host::host() {
                // SAFETY: `sh_at` is an initialized CPU-only descriptor slot and `gpu_at`
                // is the corresponding shader-visible staging slot.
                unsafe {
                    h.device.CopyDescriptorsSimple(
                        1,
                        gpu_at,
                        sh_at,
                        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    );
                }
            }
            shows::wrote(gpu_at, resource.as_ref(), "a staged view");
            heap.slot_meta[slot as usize].store(static_slot_meta(resource_view), Release);
        } else {
            heap.slot_meta[slot as usize].store(0, Release);
        }
        (created, direct_lease)
    } else {
        heap.slot_meta[slot as usize].store(0, Release);
        directslab::capture_view_lease(|| host::make(resource_view, gpu_at))
    }
}

/// A host view in a staging slot, with the host resource it shows. Its
/// slot is given back and its resource let go when its kept view is
/// dropped, which only the order of lists does ([`retire`]).
pub(crate) struct Staged {
    slot: u32,
    /// The slot's index in its heap.
    index: u32,
    resource: Option<ID3D12Resource>,
    _direct_lease: Option<Arc<DirectLease>>,
    /// Diagnostics: what its making noted (`crate::nullviews::last`), for
    /// the stages that read it.
    #[cfg(feature = "diagnostics")]
    why: u8,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Staged {}
// SAFETY: as above.
unsafe impl Sync for Staged {}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(heap) = heap() {
            heap.slot_meta[self.slot as usize].store(0, Relaxed);
            heap.free
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(self.slot);
        }
        // A running submission may still read it.
        if let Some(resource) = self.resource.take() {
            crate::host::retire_release(0, resource);
        }
    }
}

/// The staging slots of the views one thread made of per-frame memory
/// while it had this set (one frame of its views, or [`FRAMED_MOST`]),
/// the views, and the host resources they show, each once. The thread
/// holds its current set (and a change looking through the sets, for the
/// while it looks): when it lets go, the set ends, its slots answering no
/// more, and its slots, views and resources wait together as a staged
/// view does ([`retire`]).
pub(crate) struct FrameSet {
    /// Its number, never 0 and never another set's: what a record that
    /// carries one of its slots names it by.
    serial: u64,
    inner: Mutex<SetInner>,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for FrameSet {}
// SAFETY: as above.
unsafe impl Sync for FrameSet {}

#[derive(Default)]
struct SetInner {
    slots: Vec<u32>,
    resources: Vec<ID3D12Resource>,
    /// Its views, by their place in the set (what a record carries).
    framed: Vec<Arc<Framed>>,
}

/// Sets not yet ended, now (the slots they hold are counted from
/// [`OPEN_SETS`] when asked, not at each view made); sets given back after
/// they ended and slots they held, since the start.
static SETS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static SERIALS: AtomicU64 = AtomicU64::new(1);
/// The sets not ended: what a change looks through ([`changed`]).
static OPEN_SETS: Mutex<Vec<Weak<FrameSet>>> = Mutex::new(Vec::new());
/// The memory every set's views lie in, since the start: from the lowest
/// start to the highest end. A change outside it looks through no set
/// ([`changed`]).
static FRAMED_FROM: AtomicU64 = AtomicU64::new(u64::MAX);
static FRAMED_TO: AtomicU64 = AtomicU64::new(0);

impl FrameSet {
    fn new() -> Arc<Self> {
        SETS[0].fetch_add(1, Relaxed);
        let set = Arc::new(FrameSet {
            serial: SERIALS.fetch_add(1, Relaxed),
            inner: Mutex::default(),
        });
        let mut open = OPEN_SETS.lock().unwrap_or_else(|error| error.into_inner());
        open.retain(|this_open| this_open.strong_count() > 0);
        open.push(Arc::downgrade(&set));
        set
    }

    /// The set has `framed`, in its slot, showing `resource`: its place in
    /// the set. The slot is the set's from here on ([`Heap::owner`]), and
    /// the view is found there ([`Heap::framed`], stored first: a bind
    /// that finds the owner finds the view).
    fn add(
        &self,
        heap: &Heap,
        framed: Framed,
        resource: Option<ID3D12Resource>,
    ) -> (Arc<Framed>, u32) {
        use windows::core::Interface;
        let slot = framed.slot;
        // Before it is among the set's views: a change that does not find
        // it there, or that found its memory outside all the sets' views,
        // was told before the making's check ([`Mine::frame`]).
        // (Each only ever moves outward: one that holds the range already
        // is left unwritten, as nearly every view finds it.)
        if framed.range.0 < FRAMED_FROM.load(SeqCst) {
            FRAMED_FROM.fetch_min(framed.range.0, SeqCst);
        }
        if framed.range.1 > FRAMED_TO.load(SeqCst) {
            FRAMED_TO.fetch_max(framed.range.1, SeqCst);
        }
        let framed = Arc::new(framed);
        heap.framed[slot as usize].store(Arc::as_ptr(&framed).cast_mut(), Release);
        heap.owner[slot as usize].store(self.serial, Release);
        let mut nested = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        nested.slots.push(slot);
        if let Some(resource) = resource
            && !nested
                .resources
                .iter()
                .any(|this_resource| this_resource.as_raw() == resource.as_raw())
        {
            nested.resources.push(resource);
        }
        nested.framed.push(framed.clone());
        (framed, nested.framed.len() as u32 - 1)
    }

    /// The slots it has.
    #[cfg(feature = "diagnostics")]
    fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .slots
            .len()
    }
}

impl Drop for FrameSet {
    /// The set ends: its slots answer no more (their owners cleared), and
    /// only then do they wait, with its views and resources ([`retire`]).
    fn drop(&mut self) {
        let nested = mem::take(
            self.inner
                .get_mut()
                .unwrap_or_else(|error| error.into_inner()),
        );
        SETS[0].fetch_sub(1, Relaxed);
        if nested.slots.is_empty() && nested.framed.is_empty() && nested.resources.is_empty() {
            count(N::EndedSets);
            drop(Ended::Set(nested));
            return;
        }
        if let Some(heap) = heap() {
            for &slot in &nested.slots {
                heap.owner[slot as usize].store(0, Release);
            }
        }
        retire(Ended::Set(nested));
    }
}

/// A view of per-frame memory in a slot of a set ([`FrameSet`]).
pub(crate) struct Framed {
    view: View,
    /// Its staging slot, and the slot's index in its heap.
    slot: u32,
    index: u32,
    /// The view's memory: a change told that meets it makes the view again.
    range: (u64, u64),
    /// [`SEQ`] when its making began.
    stamp: u64,
    /// The host copy it reads, resolved at its making after `stamp` was
    /// taken (as [`Kept::resolved`]).
    resolved: Option<Resolved>,
    _direct_lease: Option<Arc<DirectLease>>,
    #[cfg(feature = "diagnostics")]
    why: u8,
}

/// The count of lists made live, the live lists, and what ended and waits
/// for them ([`Live`], [`retire`]; the module notes, "The order of lists").
/// The serial is given and the stamp read under this lock, which is what
/// orders a list made live against a view that ended: whichever took the
/// lock first, the other sees what it did. It is taken once per live list
/// at each end of its life, and once per staged view or set that ends;
/// what is given back is dropped after it is let go.
struct Order {
    /// The last serial given (0: none yet).
    serial: u64,
    /// The serials of the live lists.
    live: BTreeSet<u64>,
    /// What ended, with its stamp (`serial` when it ended), in the order of
    /// the stamps.
    ended: VecDeque<(u64, Ended)>,
}

static ORDER: Mutex<Order> = Mutex::new(Order {
    serial: 0,
    live: BTreeSet::new(),
    ended: VecDeque::new(),
});

impl Order {
    /// Stamps and records `ended` under `ORDER`, returning any entries whose
    /// stamp is already below every live list's serial.
    fn retire_batch(&mut self, ended: impl IntoIterator<Item = Ended>) -> Vec<Ended> {
        let timestamp = self.serial;
        for ended in ended {
            count(match ended {
                Ended::Kept(_) | Ended::Later(_) => N::EndedViews,
                Ended::Set(_) => N::EndedSets,
            });
            self.ended.push_back((timestamp, ended));
        }
        self.ready()
    }

    /// What may be given back now: what ended with a stamp below every
    /// live list's serial (no list that could have found it is live).
    fn ready(&mut self) -> Vec<Ended> {
        let oldest = self.live.first().copied().unwrap_or(u64::MAX);
        let mut prepared = Vec::new();
        while self
            .ended
            .front()
            .is_some_and(|(timestamp, _)| *timestamp < oldest)
        {
            if let Some((_, ended)) = self.ended.pop_front() {
                prepared.push(ended);
            }
        }
        prepared
    }
}

/// What ended and waits ([`retire`]): a kept view (its staged slot and host
/// resource go when it is dropped, [`Staged`]), or a set of views of
/// per-frame memory with its slots and resources. Dropped when the last
/// list that may name it has ended: the slots are given back and the
/// resources let go then.
enum Ended {
    Kept(#[allow(dead_code)] Arc<Kept>),
    Set(SetInner),
    Later(#[allow(dead_code)] Box<dyn any::Any + Send>),
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Ended {}

impl Drop for Ended {
    fn drop(&mut self) {
        let Ended::Set(nested) = self else { return };
        let SetInner {
            slots,
            resources,
            framed,
        } = mem::take(nested);
        SETS[2].fetch_add(1, Relaxed);
        SETS[3].fetch_add(slots.len() as u64, Relaxed);
        if let Some(heap) = heap()
            && !slots.is_empty()
        {
            for item in &framed {
                // A null view in the slot before it goes back free, so a
                // slot handed out again never shows the resource let go.
                // Per-frame views describe placed memory inline: no title
                // object is read.
                host::null_for(&item.view, cpu(heap, item.slot));
                host::write_shift(heap.shifts.as_deref(), item.index, 0);
                heap.framed[item.slot as usize].store(ptr::null_mut(), Relaxed);
                heap.slot_meta[item.slot as usize].store(0, Relaxed);
            }
            heap.free
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .extend(slots);
        }
        drop(framed);
        // A running submission may still read them.
        for resource in resources {
            crate::host::retire_release(0, resource);
        }
    }
}

/// `ended`, which answers no more to any look begun from now on (the
/// caller made it so before this call: the module notes, "The order of
/// lists"), waits from now on: stamped with the last serial given, it is
/// given back once no live list has a serial at or below the stamp (at
/// once if none has). An `Arc<Kept>` that leaves the last place a look
/// finds it is let go here and nowhere else.
fn retire(ended: Ended) {
    retire_all(iter::once(ended));
}

pub(crate) fn retire_after_lists(thing: Box<dyn any::Any + Send>) {
    retire(Ended::Later(thing));
}

#[inline(never)]
pub(crate) fn retire_released(released: &[(u32, u32)]) {
    let mut retired = Vec::new();
    for &(item, generation) in released {
        let Some(e) = entry_made(item) else { continue };
        let Ok(mut retained) = e.kept.try_lock() else {
            continue;
        };
        let data_words = u64::from(generation) << 32 | u64::from(item);
        if !retained.as_ref().is_some_and(|kept| kept.key == data_words)
            || answers(e.key.load(Acquire), generation)
        {
            continue;
        }
        e.used.store(0, Relaxed);
        e.view.store(ptr::null_mut(), Release);
        if let Some(kept) = retained.take() {
            count(N::LetGo);
            if kept.range.is_some()
                && let Some(ranged) = RANGED
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .as_mut()
            {
                ranged.remove(item);
            }
            retired.push(Ended::Kept(kept));
        }
    }
    if !retired.is_empty() {
        retire_all(retired);
    }
}

/// [`retire`] of each of `ended`, under one lock.
fn retire_all(ended: impl IntoIterator<Item = Ended>) {
    let prepared = {
        let mut order = ORDER.lock().unwrap_or_else(|error| error.into_inner());
        let prepared = order.retire_batch(ended);
        // (A list that stays live holds back everything that ends after
        // it: said once.)
        if order.ended.len() > WAITING_MOST {
            static ONCE: Once = Once::new();
            let age = order.serial - order.live.first().copied().unwrap_or(order.serial);
            ONCE.call_once(|| {
                tracing::warn!(
                    waiting = order.ended.len(),
                    lists = age,
                    "staged views: ended views and sets wait for a list made live that many lists ago, their slots \
                     are not given back while it is live"
                )
            });
        }
        prepared
    };
    let_go(prepared);
}

/// Lets go the ended views and sets no live list can find any more: a
/// burst (a sweep's, #889: 65,537 waited at once) on the releasing thread,
/// not on the thread that records or submits.
#[inline(never)]
fn let_go(prepared: Vec<Ended>) {
    if prepared.len() >= REAPED_FROM {
        crate::host::reap_now(0, prepared);
    } else {
        drop(prepared);
    }
}

/// From this many at once the ended are released by the reaper ([`let_go`]).
const REAPED_FROM: usize = 32;

/// Ended views and sets waiting past which [`retire`] says so once.
const WAITING_MOST: usize = 1 << 16;

/// A draw state's place in the order of lists (the module notes, "The
/// order of lists"): its serial while it is live, 0 otherwise. Made live
/// at its first bind of tables through lists ([`Live::begin`], before any
/// look at a staged view), it ends when its submission has run or it is
/// reset or dropped ([`Live::end`]). While it is live, what [`take`] and
/// [`find`] gave it stands: the slots stay with their views, and the
/// views' records may be read.
#[derive(Default)]
pub(crate) struct Live(u64);

impl Live {
    /// Its serial, given now if it is not live: the next of the count, its
    /// place among the live lists taken under the same lock.
    pub(crate) fn begin(&mut self) -> u64 {
        if self.0 == 0 {
            let mut order = ORDER.lock().unwrap_or_else(|error| error.into_inner());
            order.serial += 1;
            self.0 = order.serial;
            let serial = self.0;
            order.live.insert(serial);
        }
        self.0
    }

    /// Its serial, 0 if it is not live.
    pub(crate) fn serial(&self) -> u64 {
        self.0
    }

    /// It is live no more: what ended and waited only for it is given back.
    #[inline(never)]
    pub(crate) fn end(&mut self) {
        if self.0 == 0 {
            return;
        }
        let prepared = {
            let mut order = ORDER.lock().unwrap_or_else(|error| error.into_inner());
            order.live.remove(&self.0);
            order.ready()
        };
        self.0 = 0;
        let_go(prepared);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.end();
    }
}

/// Buffer backing changes and placed texture notifications: a count and
/// the last [`LOG`] of them as (count after it, start, end).
static SEQ: AtomicU64 = AtomicU64::new(0);
/// Only changes that can affect shadow::find. Keep texture traffic off
/// the cache line read for each vertex, index and root buffer lookup.
static BUFFER_SEQ: Apart<AtomicU64> = Apart(AtomicU64::new(0));
static CHANGES: Mutex<VecDeque<(u64, u64, u64)>> = Mutex::new(VecDeque::new());
static ALL_RING: LazyLock<AtomicChangeRing> =
    LazyLock::new(|| AtomicChangeRing::with_capacity(log_most()));
static BUFFER_RING: LazyLock<AtomicChangeRing> =
    LazyLock::new(|| AtomicChangeRing::with_capacity(log_most()));

/// Mip handles are names with bit 62 set, never buffer addresses. Keep
/// their exchanges out of the shared history and draw's bind cache.
/// These stripes protect only views being made. A collision can cause a
/// concurrent making to be retried, never clear a published unrelated view.
static MIP_VERSIONS: [AtomicU64; 1 << 14] = [const { AtomicU64::new(0) }; 1 << 14];

fn mip_version(raw_handle: u64) -> &'static AtomicU64 {
    &MIP_VERSIONS[raw_handle as usize % MIP_VERSIONS.len()]
}

static PLACED_MIP_VERSIONS: [AtomicU64; 1 << 12] = [const { AtomicU64::new(0) }; 1 << 12];

fn placed_mip_version(address: u64) -> &'static AtomicU64 {
    let mut key_hasher = KeyHasher::default();
    key_hasher.write_u64(address);
    &PLACED_MIP_VERSIONS[(key_hasher.finish() >> 40) as usize % PLACED_MIP_VERSIONS.len()]
}

fn making_version(begin: u64) -> &'static AtomicU64 {
    if mips::is_handle(begin) {
        mip_version(begin)
    } else {
        placed_mip_version(begin)
    }
}

/// After a registry transaction, once per distinct changed handle. Publish
/// all stamps first, then take each index once, never nested. A making
/// either sees the exchange, fails its stamp check under the index lock,
/// or has already published its key where we clear it. Every key change
/// still advances MOVED immediately, including during a large drain.
pub(crate) fn mips_changed(handles: &[u64]) {
    if handles.is_empty() {
        return;
    }
    count_n(N::MipChanges, handles.len() as u64);
    count_n(N::PastFrames, handles.len() as u64);
    for &raw_handle in handles {
        debug_assert!(mips::is_handle(raw_handle));
        mip_version(raw_handle).fetch_add(1, SeqCst);
    }
    for (index, table, counter) in [
        (&RANGED, &TABLE, N::Looked),
        (&RANGED_ENTRIES, &PLACED_TABLE, N::LookedPlaced),
    ] {
        if let Some(ranged) = index
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
        {
            let (looked, searched) = ranged.meeting_mips(handles, |i, &generation| {
                clear_answer(table.made(i), generation);
            });
            count_n(counter, looked);
            count_n(N::Searched, searched);
        }
    }
    if let Some(ranged) = RANGED_PLACED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
    {
        let (looked, searched) = ranged.meeting_mips(handles, |_, retained| mark_met(retained));
        count_n(N::LookedPlaced, looked);
        count_n(N::Searched, searched);
    }
}

fn clear_answer(record: Option<&Entry>, generation: u32) {
    if let Some(this_record) = record {
        let lookup_key = this_record.key.load(Acquire);
        if answers(lookup_key, generation)
            && this_record
                .key
                .compare_exchange(lookup_key, 0, AcqRel, Relaxed)
                .is_ok()
        {
            moved_now();
            count(N::Cleared);
        }
    }
}

fn mark_met(retained: &Kept) {
    if !retained.met.swap(true, AcqRel) {
        moved_now();
        count(N::MetPlaced);
    }
}

/// The host copy that answers for addresses in `[start, end)` may be
/// another from now on (`crate::shadow`): the staged buffer views there
/// answer no more and are made again at their next use, and the answers
/// the draw states keep (`crate::draw`'s `Memo`) are dropped. Called with
/// the copies' table locked: it takes no lock a making holds while it
/// finds a copy.
pub(crate) fn changed(begin: u64, finish: u64) {
    invalidate(begin, finish, true);
}

pub(crate) fn buffers_moved() {
    BUFFER_SEQ.fetch_add(1, SeqCst);
}

/// A texture registry or object change cannot change the buffer backing,
/// even at the same address. Keep the full history and all range checks:
/// staged views can watch that address through either kind of entry.
pub(crate) fn placed_texture_changed(address: u64) {
    invalidate(address, address.saturating_add(1), false);
}

#[inline(never)]
pub(crate) fn placed_mip_changed(address: u64) {
    let finish = address.saturating_add(1);
    placed_mip_version(address).fetch_add(1, SeqCst);
    count(N::MipChanges);
    meet_ranged(address, finish);
    left(address, finish);
    if mini_pix::active() {
        mini_pix::record_global_op(
            0,
            OpKind::Invalidate {
                kind: "placed_mip",
                addr: address,
                seq_after: seq(),
            },
        );
    }
}

/// Targeted range invalidation when a cold title texture's host copy is
/// proactively trimmed (`crate::resource::trim_let_go`). Clears only views
/// overlapping `[start, end)` via the placed-mip version stripe, ranged
/// index, and named placed table — never bumping global `SEQ`, `BUFFER_SEQ`,
/// or `ALL_RING` (preserving ADS zero-hitch behavior).
#[inline(never)]
pub(crate) fn texture_trimmed(begin: u64, finish: u64) {
    let finish = finish.max(begin.saturating_add(1));
    placed_mip_version(begin).fetch_add(1, SeqCst);
    meet_ranged(begin, finish);
    left(begin, finish);
}

fn invalidate(begin: u64, finish: u64, buffer: bool) {
    if finish <= begin {
        return;
    }
    if v2_fast::env_enabled() {
        if buffer {
            // The ring cursor is independent of the optional draw memo sequence.
            BUFFER_RING.push(begin, finish);
            BUFFER_SEQ.fetch_add(1, SeqCst);
        }
        ALL_RING.push_with_seq(begin, finish, &SEQ);
    } else {
        let mut log = CHANGES.lock().unwrap_or_else(|error| error.into_inner());
        // Under the lock: the log's counts are in order. (After the change
        // itself: a making that began after this count saw the change.)
        // Publish the buffer change first. A bind that snapshots the new
        // SEQ must never reuse a memo from before this change.
        if buffer {
            BUFFER_SEQ.fetch_add(1, SeqCst);
        }
        let sequence = SEQ.fetch_add(1, SeqCst) + 1;
        if log.len() >= log_most() {
            log.pop_front();
        }
        log.push_back((sequence, begin, finish));
    }
    if mini_pix::active() {
        mini_pix::record_global_op(
            0,
            OpKind::Invalidate {
                kind: "all_ring",
                addr: begin,
                seq_after: seq(),
            },
        );
    }
    meet_ranged(begin, finish);
    // The views of per-frame memory it meets: their slots are their sets'
    // no more. None lies outside the memory the sets' views have lain in.
    // (Read after the count: a view made there meanwhile sees the change
    // in the log, [`FrameSet::add`].)
    if FRAMED_FROM.load(SeqCst) >= finish || FRAMED_TO.load(SeqCst) <= begin {
        count(N::PastFrames);
        return;
    }
    let Some(heap) = heap() else { return };
    let sets: Vec<Arc<FrameSet>> = OPEN_SETS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    for set in sets {
        let nested = set.inner.lock().unwrap_or_else(|error| error.into_inner());
        count_n(N::LookedFramed, nested.framed.len() as u64);
        for item in nested
            .framed
            .iter()
            .filter(|this_framed| this_framed.range.0 < finish && begin < this_framed.range.1)
        {
            if heap.owner[item.slot as usize]
                .compare_exchange(set.serial, 0, AcqRel, Relaxed)
                .is_ok()
            {
                moved_now();
                count(N::Cleared);
            }
        }
    }
}

fn meet_ranged(begin: u64, finish: u64) {
    // The kept views whose range it meets: their entries answer no more.
    // (After the count: a making that does not find this here sees it in
    // the log, [`take_kept`].)
    if let Some(ranged) = RANGED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
    {
        let (looked, searched) = ranged.meeting(begin, finish, |i, &generation| {
            clear_answer(entry_made(i), generation);
        });
        count_n(N::Looked, looked);
        count_n(N::Searched, searched);
    }
    // The same for the entries of placed textures and mip handles.
    if let Some(ranged) = RANGED_ENTRIES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
    {
        let (looked, searched) = ranged.meeting(begin, finish, |i, &generation| {
            clear_answer(PLACED_TABLE.made(i), generation);
        });
        count_n(N::LookedPlaced, looked);
        count_n(N::Searched, searched);
    }
    // The views kept by address whose range it meets: said on the view,
    // which answers no more ([`take_placed`] makes it again at its next
    // use), and counted after, as a cleared key is: a list whose word names
    // its slot is taken again at its next bind (`crate::draw`'s `Built`).
    // Once a view: one met already was counted by the change that met it.
    // (After the count, as above. Nothing is dropped here: the index lets
    // go of a view only where its map does.)
    if let Some(ranged) = RANGED_PLACED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
    {
        let (looked, searched) = ranged.meeting(begin, finish, |_, retained| mark_met(retained));
        count_n(N::LookedPlaced, looked);
        count_n(N::Searched, searched);
    }
}

/// How often a record's staged slot as [`quick`] gives it, or as [`take`]
/// finds it by the record's words ([`SHARED`]), may have stopped being that
/// slot: an entry's key cleared or replaced, a slot's set owner cleared, a
/// view kept by address met by a change ([`changed`]), a view met by a
/// change while it was made (its bind's word), each counted after the
/// store. While the count is the same, a slot `quick` gave for a record
/// is the one it gives, and a view kept by address `take` found answers
/// still (`crate::draw`'s `Built`: a table's list walked again when it
/// moved). A set that ends clears its slots' owners uncounted, and a view
/// kept by address let go as idle ([`sweep`]) ends uncounted: a slot a live
/// list named shows the same view until the list ends ([`Live`]), and
/// nothing met it, so the list's word for it stands.
static MOVED: AtomicU64 = AtomicU64::new(0);

fn moved_now() {
    MOVED.fetch_add(1, Release);
}

/// [`MOVED`], read before the [`quick`] loads it is to stand for.
pub(crate) fn moved() -> u64 {
    MOVED.load(Acquire)
}

/// For pure shadow::find caches only. Never use this as a history cursor.
#[inline]
pub(crate) fn buffer_seq() -> u64 {
    static ISOLATE: OnceLock<bool> = OnceLock::new();
    if *ISOLATE.get_or_init(|| {
        !env::var("VELO_BUFFER_SEQ_ISOLATE").is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false"
            )
        })
    }) {
        BUFFER_SEQ.load(SeqCst)
    } else {
        seq()
    }
}

/// Sequence for mixed bindings and the shared range history.
pub(crate) fn seq() -> u64 {
    SEQ.load(SeqCst)
}

fn buffer_met_since(timestamp: u64, span: (u64, u64)) -> bool {
    BUFFER_RING.seq() != timestamp && BUFFER_RING.met_since(timestamp, span)
}

/// The changes told with counts in `(after, upto]` as (start, end); `None`
/// if the log no longer has them all. With `upto` a count read before a
/// copy was found ([`seq`]), the changes that copy does not show are those
/// of later counts.
pub(crate) fn changes_in(later: u64, upto: u64) -> Option<Vec<(u64, u64)>> {
    if v2_fast::env_enabled() {
        return ALL_RING.changes_in(later, upto);
    }
    if upto <= later {
        return Some(Vec::new());
    }
    let log = CHANGES.lock().unwrap_or_else(|error| error.into_inner());
    let span = history_window(log.front()?.0, log.len(), later, upto)?;
    Some(log.range(span).rev().map(|item| (item.1, item.2)).collect())
}

/// A buffer view's host copy as `super::host::buffer_copy` resolved it: the
/// copy, and the title range (address, bytes) the view reads there.
pub(crate) type Resolved = (Arc<Shadow>, u64, u64);

/// A staged view's resolved copy (as [`Resolved`]), with the [`SEQ`] of its
/// making and the range whose changes make it again: what `readable` uses
/// in place of resolving the view again (`crate::draw`). It stands while
/// the view answers: a change that meets the range is told at its event.
pub(crate) type Answer<'a> = ((&'a Arc<Shadow>, u64, u64), u64, (u64, u64));

/// Whether a change told after `stamp` met `[start, end)`; true too if the
/// log no longer has them all.
pub(crate) fn met_since(timestamp: u64, span: (u64, u64)) -> bool {
    if v2_fast::env_enabled() {
        return ALL_RING.met_since(timestamp, span);
    }
    let log = CHANGES.lock().unwrap_or_else(|error| error.into_inner());
    met_in(&log, timestamp, span)
}

/// Hashes a record's two words; and the keys of the per-list maps
/// (`crate::host::FastMap`): pointers, addresses and small numbers, each
/// word mixed once (no SipHash).
#[derive(Default)]
pub(crate) struct KeyHasher(u64);

impl Hasher for KeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, mut raw_bytes: &[u8]) {
        self.write_u64((raw_bytes.len() as u64).wrapping_add(1));
        while let Some((chunk, remainder)) = raw_bytes.split_first_chunk::<8>() {
            self.write_u64(u64::from_le_bytes(*chunk));
            raw_bytes = remainder;
        }
        if !raw_bytes.is_empty() {
            let mut tail = 0u64;
            for (shift, &byte) in raw_bytes.iter().enumerate() {
                tail |= u64::from(byte) << (shift * 8);
            }
            self.write_u64(tail | (1u64 << (raw_bytes.len() * 8)));
        }
    }
    fn write_u64(&mut self, x: u64) {
        let wrapping_mul_result = (self.0 ^ x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = wrapping_mul_result ^ (wrapping_mul_result >> 29);
    }
    fn write_usize(&mut self, x: usize) {
        self.write_u64(x as u64);
    }
    fn write_u32(&mut self, x: u32) {
        self.write_u64(u64::from(x));
    }
    fn write_u8(&mut self, x: u8) {
        self.write_u64(u64::from(x));
    }
}

/// A kept view: a record's staged view, the one all threads name.
pub(crate) struct Kept {
    staged: Staged,
    view: View,
    /// The record's words (generation above, `i` below).
    key: u64,
    /// The addresses whose changes the view is made again for ([`range`]).
    range: Option<(u64, u64)>,
    /// [`SEQ`] when its making began: every change up to it was there for
    /// the making to see.
    stamp: u64,
    buf_stamp: u64,
    is_buffer: bool,
    /// Kept by address ([`SHARED`]): a change told since its making met
    /// `range` ([`changed`], which finds the view in [`RANGED_PLACED`]). It
    /// answers no more.
    met: AtomicBool,
    /// Mutually exclusive buffer resolution ([`Resolved`]) or texture host
    /// side ([`super::host::TextureUse`]), captured at making after `stamp`.
    target: KeptTarget,
    /// Kept by address: the frame of its last use plus one.
    used: AtomicU64,
}

enum KeptTarget {
    None,
    Buffer(Resolved),
    Texture(Box<KeptTexture>),
}

struct KeptTexture {
    texture: TextureUse,
    _pin: Option<PlacedPin>,
}

impl KeptTarget {
    #[inline]
    fn resolved(&self) -> Option<&Resolved> {
        match self {
            Self::Buffer(buffer) => Some(buffer),
            _ => None,
        }
    }

    #[inline]
    fn texture(&self) -> Option<&TextureUse> {
        match self {
            Self::Texture(this_texture) => Some(&this_texture.texture),
            _ => None,
        }
    }
}

#[cfg(not(feature = "diagnostics"))]
const _: () = assert!(mem::size_of::<Kept>() <= 160);

impl Drop for Kept {
    /// Overwrites the staged descriptor with a matching null view before
    /// `Staged::drop` returns the slot to `heap.free` and retires its
    /// resource, so a returned staging slot never retains a dangling
    /// descriptor to a destroyed host resource.
    fn drop(&mut self) {
        if self.staged.resource.is_some()
            && let Some(heap) = heap()
        {
            host::null_for(&self.view, cpu(heap, self.staged.slot));
            host::write_shift(heap.shifts.as_deref(), heap.base + self.staged.slot, 0);
        }
    }
}

/// The kept views of table entries, by the entry's index, in pages made at
/// their first use.
#[derive(Default)]
struct Entry {
    /// The record words it answers and its slot: the generation (with
    /// [`TEXTURE`] for what it views) above, the heap slot below; 0 none.
    key: AtomicU64,
    /// The frame of its last use plus one (written at most once a frame,
    /// [`touch`]); 0: it holds no view.
    used: AtomicU64,
    /// Its kept view, made and let go under this lock.
    kept: Mutex<Option<Arc<Kept>>>,
    /// Where `kept` is, for a bind to read with no lock ([`kept_answering`]):
    /// stored before the key that names its slot, and cleared or replaced
    /// before the view is let go ([`retire`]); null none.
    view: AtomicPtr<Kept>,
    /// Of an entry of [`PLACED_TABLE`]: the generation it is given out at
    /// (0: never given), moved when it ends ([`left`]).
    generation: AtomicU32,
}
const PAGE: usize = 1 << 12;
const PAGES: usize = 1 << 10;

/// Entries by index, in pages made at their first use.
struct Table([OnceLock<Box<[Entry]>>; PAGES]);

impl Table {
    /// Entry `i`, its page made now if it is not yet; none past the table.
    #[inline]
    fn entry(&self, number: u32) -> Option<&Entry> {
        let slot = self.0.get(number as usize / PAGE)?;
        let page = match slot.get() {
            Some(page) => page,
            None => Self::init_page(slot),
        };
        page.get(number as usize % PAGE)
    }

    #[cold]
    #[inline(never)]
    fn init_page(slot: &OnceLock<Box<[Entry]>>) -> &[Entry] {
        slot.get_or_init(|| (0..PAGE).map(|_| Entry::default()).collect())
    }

    /// Entry `i`, if its page is made.
    #[inline]
    fn made(&self, number: u32) -> Option<&Entry> {
        self.0
            .get(number as usize / PAGE)?
            .get()?
            .get(number as usize % PAGE)
    }
}

static TABLE: Table = Table([const { OnceLock::new() }; PAGES]);
/// The entries of the views of placed memory whose end is told (shader
/// views of placed textures and of mip handles, views of the pieces of
/// streamed buffers), by the number their records carry ([`named`]).
static PLACED_TABLE: Table = Table([const { OnceLock::new() }; PAGES]);
/// The flag of [`Entry::key`] in the generation's kind bits (0 for a
/// table entry): the view is of a texture.
const TEXTURE: u32 = 1 << 31;

/// The table's entry `i`, its page made now if it is not yet; none past the
/// table.
fn entry(number: u32) -> Option<&'static Entry> {
    TABLE.entry(number)
}

/// The table's entry `i`, if its page is made.
fn entry_made(number: u32) -> Option<&'static Entry> {
    TABLE.made(number)
}

/// Whether the entry key `key` answers for records of `generation`.
fn answers(lookup_key: u64, generation: u32) -> bool {
    lookup_key != 0 && (lookup_key >> 32) as u32 & !TEXTURE == generation
}

/// The ranges of the kept views that have one, for [`changed`]: by the
/// view's id (`K`, whose default is its least value) what is kept with it
/// and the range, and by the bit length of the range's size the (start, id)
/// pairs in order, so a change looks in each size only at the starts that
/// can reach it.
struct Ranged<K, T> {
    by_id: HashMap<K, (T, u64, u64), BuildHasherDefault<KeyHasher>>,
    by_start: Vec<BTreeSet<(u64, K)>>,
    /// Per class, the blocks of 2^class bytes a range of the class touches
    /// (two at most: it is shorter than a block), each with the number of
    /// ranges that touch it. A change that touches none of them meets no
    /// range of the class, and the class's starts are not searched for it:
    /// most changes meet nothing, and a search of every class at each was
    /// what a change cost.
    near: HashMap<(usize, u64), u32, BuildHasherDefault<KeyHasher>>,
}

impl<K, T> Default for Ranged<K, T> {
    fn default() -> Self {
        Ranged {
            by_id: HashMap::default(),
            by_start: Vec::new(),
            near: HashMap::default(),
        }
    }
}

impl<K: Copy + Ord + hash::Hash + Default, T> Ranged<K, T> {
    /// A range of this class is shorter than 2^class bytes.
    fn class(origin: u64, destination: u64) -> usize {
        (u64::BITS - destination.saturating_sub(origin).max(1).leading_zeros()) as usize
    }

    /// The first and the last of `class`'s blocks that `[from, to)` touches.
    fn blocks(class: usize, origin: u64, destination: u64) -> (u64, u64) {
        let block = |location: u64| location.checked_shr(class as u32).unwrap_or(0);
        (
            block(origin),
            block(destination.saturating_sub(1).max(origin)),
        )
    }

    /// What was kept with `id` before, if it had a range.
    fn insert(&mut self, identifier: K, with: T, origin: u64, destination: u64) -> Option<T> {
        let was = self.remove(identifier);
        let class = Self::class(origin, destination);
        if self.by_start.len() <= class {
            self.by_start.resize_with(class + 1, BTreeSet::new);
        }
        self.by_start[class].insert((origin, identifier));
        let (first, latest) = Self::blocks(class, origin, destination);
        for block in first..=latest {
            *self.near.entry((class, block)).or_default() += 1;
        }
        self.by_id.insert(identifier, (with, origin, destination));
        was
    }

    /// What was kept with `id`, if it had a range.
    fn remove(&mut self, identifier: K) -> Option<T> {
        let (with, origin, destination) = self.by_id.remove(&identifier)?;
        let class = Self::class(origin, destination);
        self.by_start[class].remove(&(origin, identifier));
        let (first, latest) = Self::blocks(class, origin, destination);
        for block in first..=latest {
            if let Some(n) = self.near.get_mut(&(class, block)) {
                *n -= 1;
                if *n == 0 {
                    self.near.remove(&(class, block));
                }
            }
        }
        Some(with)
    }

    /// A mip view has range `[handle, handle + 1)` (`range`), hence class 1.
    /// No real memory, including a frame set, can overlap a handle. Use
    /// the same near filter as `meeting`, then look up only this exact key.
    fn meeting_mips(&self, handles: &[u64], mut callback: impl FnMut(K, &T)) -> (u64, u64) {
        let Some(starts) = self.by_start.get(1).filter(|item| !item.is_empty()) else {
            return (0, 0);
        };
        let (mut looked, mut searched) = (0, 0);
        for &raw_handle in handles {
            if !self.near.contains_key(&(1, raw_handle >> 1)) {
                continue;
            }
            searched += 1;
            for &(begin, identifier) in starts.range((raw_handle, K::default())..) {
                if begin != raw_handle {
                    break;
                }
                looked += 1;
                if let Some((with, _, _)) = self.by_id.get(&identifier) {
                    callback(identifier, with);
                }
            }
        }
        (looked, searched)
    }

    /// `f` for the ids whose range meets `[start, end)`, with what is kept
    /// with them; the number of ids looked at, and of classes searched.
    fn meeting(&self, begin: u64, finish: u64, mut callback: impl FnMut(K, &T)) -> (u64, u64) {
        /// A change over more of a class's blocks than this is not asked
        /// block by block: the class's starts are searched.
        const FEW: u64 = 4;
        let (mut looked, mut searched) = (0, 0);
        for (class, starts) in self.by_start.iter().enumerate() {
            if starts.is_empty() {
                continue;
            }
            // (A range that meets the change shares an address with it, so
            // a block of the class: one counted in `near`.)
            let (first, latest) = Self::blocks(class, begin, finish);
            if latest - first < FEW
                && (first..=latest).all(|block| !self.near.contains_key(&(class, block)))
            {
                continue;
            }
            searched += 1;
            let reach = 1u64
                .checked_shl(class as u32)
                .map_or(u64::MAX, |value| value - 1);
            for &(_, identifier) in
                starts.range((begin.saturating_sub(reach), K::default())..(finish, K::default()))
            {
                looked += 1;
                if let Some((with, _, destination)) = self.by_id.get(&identifier)
                    && begin < *destination
                {
                    callback(identifier, with);
                }
            }
        }
        (looked, searched)
    }

    #[cfg(feature = "diagnostics")]
    fn len(&self) -> usize {
        self.by_id.len()
    }
}
/// The table's kept views with a range: by entry index, with the generation
/// the view answers.
static RANGED: Mutex<Option<Ranged<u32, u32>>> = Mutex::new(None);
/// The same of [`PLACED_TABLE`]'s.
static RANGED_ENTRIES: Mutex<Option<Ranged<u32, u32>>> = Mutex::new(None);

/// Which records name which entries of [`PLACED_TABLE`].
#[derive(Default)]
struct Named {
    /// By the record's words (generation above, `i` below): the entry and
    /// the generation it was given out at.
    by_record: Map<(u32, u32)>,
    /// By the address the view names (a mip handle's value, for a view of
    /// one): the entries given out there, with their records' words.
    by_place: BTreeMap<u64, Vec<(u32, u64)>>,
    free: Vec<u32>,
    /// Entries never given out start here.
    next: u32,
}
static NAMED: Mutex<Option<Named>> = Mutex::new(None);

/// The entry of [`PLACED_TABLE`] for the record words `key` of a view of
/// what lies at `place` (a placed texture, a mip handle, a piece of a
/// streamed buffer), given now if the record has none: its number and
/// generation. Called at the title's write of the
/// view; none when the table is full.
fn named(lookup_key: u64, place: u64) -> Option<(u32, u32)> {
    let mut named = NAMED.lock().unwrap_or_else(|error| error.into_inner());
    let named = named.get_or_insert_with(Named::default);
    if let Some(&located) = named.by_record.get(&lookup_key) {
        count(N::NamedAgain);
        return Some(located);
    }
    let i = match named.free.pop() {
        Some(i) => i,
        None => {
            let this_next = named.next;
            PLACED_TABLE.entry(this_next)?;
            named.next += 1;
            this_next
        }
    };
    let entry_result = PLACED_TABLE.entry(i)?;
    // (Moved under this lock alone, here and in [`left`]: 1 at the first.)
    let generation = entry_result.generation.load(Acquire).max(1);
    entry_result.generation.store(generation, Release);
    named.by_record.insert(lookup_key, (i, generation));
    named
        .by_place
        .entry(place)
        .or_default()
        .push((i, lookup_key));
    count(N::Named);
    Some((i, generation))
}

/// What lay in `[start, end)` lies there no more (`crate::texevents`: the
/// registry's entries there removed, a mip handle released;
/// `crate::pieces`: a piece released): the entries of [`PLACED_TABLE`]
/// given out for views that begin there end. Their numbers are given
/// out again at another generation, so a record that still carries one
/// finds it ended and names its view by its words ([`take_placed`]). Takes
/// no lock a making holds: the view an entry holds goes at the next
/// [`sweep`], or when the entry's next view is made.
pub(crate) fn left(begin: u64, finish: u64) {
    resource::placed_left(begin, finish);
    let mut named = NAMED.lock().unwrap_or_else(|error| error.into_inner());
    let Some(named) = named.as_mut() else { return };
    let places: Vec<u64> = named
        .by_place
        .range(begin..finish)
        .map(|(place, _)| *place)
        .collect();
    for place in places {
        for (i, lookup_key) in named.by_place.remove(&place).unwrap_or_default() {
            named.by_record.remove(&lookup_key);
            if let Some(e) = PLACED_TABLE.made(i) {
                // The generation first: a making that stores its view after
                // this looks at it again and clears what it stored
                // ([`take_entry`]).
                let generation = e.generation.load(Acquire);
                e.generation.store(
                    if generation >= GENERATIONS {
                        1
                    } else {
                        generation + 1
                    },
                    Release,
                );
                if e.key.swap(0, AcqRel) != 0 {
                    moved_now();
                }
            }
            named.free.push(i);
            count(N::NamedEnded);
        }
    }
}

/// The kept views of placed memory, in [`SHARDS`] maps by the record's
/// hash. A record's map is locked while its view is made, so it is made
/// once.
const SHARDS: usize = 64;
type Map<T> = HashMap<u64, T, BuildHasherDefault<KeyHasher>>;
static SHARED: [Mutex<Option<Map<Arc<Kept>>>>; SHARDS] = [const { Mutex::new(None) }; SHARDS];
/// The views of [`SHARED`] with a range: by the record's words, with the
/// view. A view is put here and taken out with its map locked, where it is
/// put into and taken out of the map (the map's lock first, then this one;
/// [`changed`] takes this one alone). A view taken out is let go once this
/// lock is let go, after it ended out of its map ([`retire`]).
static RANGED_PLACED: Mutex<Option<Ranged<u64, Arc<Kept>>>> = Mutex::new(None);

/// Takes the view kept under record words `key` out of [`RANGED_PLACED`],
/// for the caller to let go. Called with the record's map locked.
fn unranged(lookup_key: u64) -> Option<Arc<Kept>> {
    RANGED_PLACED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_mut()?
        .remove(lookup_key)
}

/// The map of [`SHARED`] the record `key` is in.
fn shard(lookup_key: u64) -> &'static Mutex<Option<Map<Arc<Kept>>>> {
    let mut key_hasher = KeyHasher::default();
    key_hasher.write_u64(lookup_key);
    &SHARED[(key_hasher.finish() >> 40) as usize % SHARDS]
}

/// Diagnostics: where the memory `[start, end)` of a placed buffer view
/// lies, by whose lifetime it has in the title: 0 the transient pool (a
/// page is used again only once the GPU passed the submission that
/// released it), 1 elsewhere in the graphics heap (`heap`, its runs: the
/// frame heaps, dead at the flip that selects their buffer again, and the
/// pools and record regions beside them, which stay), 2 anywhere else
/// (buffer objects' memory, streamed data).
#[cfg(feature = "diagnostics")]
fn memory_class(heap: &[(u64, u64)], (begin, finish): (u64, u64)) -> usize {
    if regions::in_execute_read(begin as usize, (finish - begin) as usize) {
        0
    } else if within(heap, begin, finish) {
        1
    } else {
        2
    }
}

/// Whether `[start, end)` lies in one of `runs`.
fn within(runs: &[(u64, u64)], begin: u64, finish: u64) -> bool {
    runs.iter()
        .any(|&(origin, destination)| begin >= origin && finish <= destination)
}

/// What a record's slot is, found with no lookup: its heap slot, whether
/// it views a texture.
#[derive(Clone, Copy)]
pub(crate) struct Quick {
    pub(crate) index: u32,
    pub(crate) texture: bool,
    /// The slot was carried in the record (else the table answered).
    pub(crate) carried: bool,
}

/// The slot of the view record `r` names, if a kept view of the table
/// answers for it or it carries the slot of a view of per-frame memory
/// whose set still has it: one load each. (A bind whose list named the
/// slot already names it so; the first use in a list asks [`take`].)
#[inline]
pub(crate) fn quick(record: &Record) -> Option<Quick> {
    match record.generation >> KIND_SHIFT {
        0 => {
            let lookup_key = entry_made(record.i)?.key.load(Acquire);
            let flag_bits = (lookup_key >> 32) as u32;
            answers(lookup_key, record.generation).then_some(Quick {
                index: lookup_key as u32,
                texture: flag_bits & TEXTURE != 0,
                carried: false,
            })
        }
        PLACED | MIP => {
            if record.generation >> KIND_SHIFT == PLACED
                && let Some(c) = carried(record)
            {
                return Some(Quick {
                    index: c.index,
                    texture: false,
                    carried: true,
                });
            }
            let (i, generation) = carried_entry(record)?;
            let lookup_key = PLACED_TABLE.made(i)?.key.load(Acquire);
            let flag_bits = (lookup_key >> 32) as u32;
            answers(lookup_key, generation).then_some(Quick {
                index: lookup_key as u32,
                texture: flag_bits & TEXTURE != 0,
                carried: false,
            })
        }
        _ => None,
    }
}

/// A slot carried in a record ([`carry`]).
struct Carried {
    index: u32,
    slot: u32,
    serial: u64,
    /// Its view's place in the set (below [`FRAMED_MOST`]).
    position: u32,
}

/// The words a record carries for a view of per-frame memory: its staging
/// slot, its set's serial (two words), its place in the set, and a check of
/// them all with the record's own.
#[inline]
fn carried_words(record: &Record, carried: &Carried) -> [u32; 5] {
    let data_words = [
        carried.slot,
        carried.serial as u32,
        (carried.serial >> 32) as u32,
        carried.position,
    ];
    let mut key_hasher = KeyHasher::default();
    key_hasher.write_u64(u64::from(record.generation) << 32 | u64::from(record.i));
    key_hasher.write_u64(u64::from(data_words[0]) | u64::from(data_words[1]) << 32);
    key_hasher.write_u64(u64::from(data_words[2]) | u64::from(data_words[3]) << 32);
    [
        data_words[0],
        data_words[1],
        data_words[2],
        data_words[3],
        (key_hasher.finish() >> 32) as u32 | 1,
    ]
}

/// The place a record carries for an entry of [`PLACED_TABLE`] in place of
/// a slot: the words before it are the entry's number and its generation.
/// Above a set's places.
const ENTRY: u32 = 0xFFFF_FE00;

/// The words a record carries for entry `i` of [`PLACED_TABLE`] at
/// `generation`, in the form of [`carried_words`].
#[inline]
fn entry_words(record: &Record, number: u32, generation: u32) -> [u32; 5] {
    carried_words(
        record,
        &Carried {
            index: 0,
            slot: number,
            serial: u64::from(generation),
            position: ENTRY,
        },
    )
}

/// The entry of [`PLACED_TABLE`] record `r` carries and its generation, if
/// it carries one.
#[inline]
fn carried_entry(record: &Record) -> Option<(u32, u32)> {
    let [i, generation, high, position, check] = record.carried;
    if check == 0 || position != ENTRY || high != 0 {
        return None;
    }
    (entry_words(record, i, generation)[4] == check).then_some((i, generation))
}

/// The place a record carries for bytes of the fed heap in place of a
/// slot: the words before it are their length and their address.
const BYTES: u32 = 0xFFFF_FD00;

/// The words a record carries for a view of the `len` bytes at `at` of the
/// fed heap (`super::host::fed_bytes`), in the form of [`carried_words`].
fn bytes_words(record: &Record, location: u64, length: u32) -> [u32; 5] {
    carried_words(
        record,
        &Carried {
            index: 0,
            slot: length,
            serial: location,
            position: BYTES,
        },
    )
}

/// The bytes of the fed heap record `r` carries, their address and length,
/// if it carries any: a list names them by their place in the heap view
/// (`crate::draw`, `velo_shader::emit::BYTES_IN_HEAP`).
pub(crate) fn carried_bytes(record: &Record) -> Option<(u64, u32)> {
    let [length, low, high, position, check] = record.carried;
    if check == 0 || position != BYTES {
        return None;
    }
    let location = u64::from(low) | u64::from(high) << 32;
    (bytes_words(record, location, length)[4] == check).then_some((location, length))
}

#[cfg(test)]
pub(crate) fn test_bytes_record(
    number: u32,
    generation: u32,
    location: u64,
    length: u32,
) -> [u64; 4] {
    let record = Record {
        i: number,
        generation,
        carried: [0; 5],
    };
    let [left, right, c, d, e] = bytes_words(&record, location, length);
    // SAFETY: both arrays are 32 bytes with every bit pattern valid.
    unsafe {
        mem::transmute::<[u32; 8], [u64; 4]>([
            super::VIEW_TAG,
            number,
            generation,
            left,
            right,
            c,
            d,
            e,
        ])
    }
}

/// The slot record `r` carries, if it carries one whose set has it still.
fn carried(record: &Record) -> Option<Carried> {
    let [slot, low, high, position, check] = record.carried;
    if check == 0 || position == ENTRY || position == BYTES {
        return None;
    }
    let heap = heap()?;
    let this_carried = Carried {
        index: heap.base.checked_add(slot)?,
        slot,
        serial: u64::from(low) | u64::from(high) << 32,
        position,
    };
    if carried_words(record, &this_carried)[4] != check || this_carried.serial == 0 {
        return None;
    }
    (heap.owner.get(slot as usize)?.load(Acquire) == this_carried.serial).then_some(this_carried)
}

/// Diagnostics: whether heap slot `index` is a slot of the sets' whose set
/// ended and which still waits with its view (its owner cleared by
/// [`FrameSet`]'s drop, its view not yet let go by [`Ended`]'s): it waits
/// until no list live at the end is live ([`retire`]), so a list live
/// since before reads the same view at it.
#[cfg(feature = "diagnostics")]
pub(crate) fn of_ended_set(index: u32) -> bool {
    let Some(heap) = heap() else { return false };
    let Some(slot) = index
        .checked_sub(heap.base)
        .map(|item| item as usize)
        .filter(|&item| item < heap.owner.len())
    else {
        return false;
    };
    heap.owner[slot].load(Acquire) == 0 && !heap.framed[slot].load(Acquire).is_null()
}

/// Where a staged slot was found.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    /// The kept views of table entries.
    Table,
    /// The record carried it.
    Carried,
    /// The binding thread's own views of per-frame memory, or the kept
    /// views of placed memory.
    Fallback,
}

/// A staged view's slot as a live list takes it ([`take`], [`find`]), and
/// what the view is. It is used within the bind that took it.
pub(crate) struct Taken {
    shows: Shows,
    /// Where it was found ([`Found`]); whether it was made now.
    pub(crate) found: Found,
    pub(crate) made: bool,
}

/// What a taken slot shows: a kept view or a view of per-frame memory by
/// where it lies, with no reference count taken. What a live list took is
/// let go only after the list ends ([`Live`]).
enum Shows {
    Kept(*const Kept),
    Framed(*const Framed),
}

/// The view at `p`, which a live list took ([`Shows`]).
fn live_ref<'a, T>(p: *const T) -> &'a T {
    // SAFETY: what a live list found is let go only after the list ends
    // (the module notes, "The order of lists"), and a [`Taken`] is used
    // within the bind that took it, while its list is live.
    unsafe { &*p }
}

impl Taken {
    fn kept(retained: &Arc<Kept>, located: Found, created: bool) -> Self {
        Taken {
            shows: Shows::Kept(Arc::as_ptr(retained)),
            found: located,
            made: created,
        }
    }

    fn framed(framed: *const Framed, located: Found, created: bool) -> Self {
        Taken {
            shows: Shows::Framed(framed),
            found: located,
            made: created,
        }
    }

    /// The slot's index in the shader-visible view heap, which a list
    /// names.
    pub(crate) fn index(&self) -> u32 {
        match &self.shows {
            Shows::Kept(retained) => live_ref(*retained).staged.index,
            Shows::Framed(framed) => live_ref(*framed).index,
        }
    }

    pub(crate) fn view(&self) -> &View {
        match &self.shows {
            Shows::Kept(retained) => &live_ref(*retained).view,
            Shows::Framed(framed) => &live_ref(*framed).view,
        }
    }

    /// Its resolved copy, if it has one.
    pub(crate) fn answer(&self) -> Option<Answer<'_>> {
        fn r((duplicate, location, length): &Resolved) -> (&Arc<Shadow>, u64, u64) {
            (duplicate, *location, *length)
        }
        match &self.shows {
            Shows::Kept(retained) => {
                let retained: &Kept = live_ref(*retained);
                retained
                    .target
                    .resolved()
                    .zip(retained.range)
                    .map(|(c, span)| (r(c), retained.stamp, span))
            }
            Shows::Framed(framed) => {
                let framed: &Framed = live_ref(*framed);
                framed
                    .resolved
                    .as_ref()
                    .map(|this_resolved| (r(this_resolved), framed.stamp, framed.range))
            }
        }
    }

    /// Of a texture view, what a use of it finds it to be, if its making
    /// kept that ([`Kept::texture`]).
    pub(crate) fn texture(&self) -> Option<&TextureUse> {
        match &self.shows {
            Shows::Kept(retained) => live_ref(*retained).target.texture(),
            Shows::Framed(_) => None,
        }
    }

    /// Diagnostics: what the making of the view noted
    /// (`crate::nullviews::last`; 0: nothing).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn why(&self) -> u8 {
        match &self.shows {
            Shows::Kept(retained) => live_ref(*retained).staged.why,
            Shows::Framed(framed) => live_ref(*framed).why,
        }
    }
}

/// What a record's entry of a table's list is.
pub(crate) enum Got {
    /// A staged view.
    Staged(Taken),
    /// A view to make at a single slot of the list's (no staging slot).
    Direct(View),
    /// A view the host refused: a null view of its kind at a single slot.
    Refused(View),
    /// No view: the null slot.
    Gone,
    /// A view the list makes itself: a constant buffer view (its memory is
    /// the draw's own), or a sampler.
    Other(View),
}

const _: () = assert!(mem::size_of::<Got>() <= 40);

/// The entry of a table's list for record `r` (no constant buffer view:
/// those are the draw's): its staged view, found or made now, for the list
/// `live`, which is live ([`Live::begin`]): what it gives stands until that
/// list ends. Nothing is taken for the list: no lock of what is found, no
/// reference count.
#[inline(never)]
pub(crate) fn take(record: &Record, alive: &Live) -> Got {
    debug_assert!(
        alive.serial() != 0,
        "a staged view taken for a list not live"
    );
    match record.generation >> KIND_SHIFT {
        0 => take_kept(record.i, record.generation),
        PLACED => {
            if let Some(c) = carried(record)
                && let Some(claimed) = take_carried(&c)
            {
                return Got::Staged(claimed);
            }
            take_entry(record, true)
        }
        MIP => take_entry(record, true),
        _ => Got::Gone,
    }
}

/// The staged view record `r` names, if there is one now; none made. For
/// the list `live`, as [`take`].
pub(crate) fn find(record: &Record, alive: &Live) -> Option<Taken> {
    debug_assert!(
        alive.serial() != 0,
        "a staged view found for a list not live"
    );
    match record.generation >> KIND_SHIFT {
        0 => {
            let entry_made_result = entry_made(record.i)?;
            let retained = kept_answering(
                entry_made_result,
                entry_made_result.key.load(Acquire),
                record.generation,
                None,
            )?;
            Some(Taken {
                shows: Shows::Kept(retained),
                found: Found::Table,
                made: false,
            })
        }
        PLACED => match carried(record).and_then(|value| take_carried(&value)) {
            Some(claimed) => Some(claimed),
            None => match take_entry(record, false) {
                Got::Staged(claimed) => Some(claimed),
                _ => None,
            },
        },
        MIP => match take_entry(record, false) {
            Got::Staged(claimed) => Some(claimed),
            _ => None,
        },
        _ => None,
    }
}

/// The view of per-frame memory in carried slot `c` of a record, whose
/// set had it at [`carried`]'s look. That look was a live list's: the slot
/// and the view there stay until the list ends ([`Live`]), so the view
/// found by the slot ([`Heap::framed`], stored before the owner) is the
/// set's.
fn take_carried(carried: &Carried) -> Option<Taken> {
    let heap = heap()?;
    let framed = heap
        .framed
        .get(carried.slot as usize)?
        .load(Acquire)
        .cast_const();
    (!framed.is_null() && live_ref(framed).slot == carried.slot)
        .then(|| Taken::framed(framed, Found::Carried, false))
}

/// The frame number a use is noted at.
fn now() -> u64 {
    frame::current() + 1
}

/// `VELO_STAGE_FAST=0` disables coarsened `touch` writes and inline hints (default ON).
#[inline]
fn stage_fast_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VELO_STAGE_FAST")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

/// A use at frame `now` noted in `used`: written at most once every 8 frames
/// when `stage_fast_on()` (else once per frame) to avoid cross-core MESI
/// invalidations on shared `TABLE`/`PLACED_TABLE` cache lines.
#[inline]
fn touch(consumed: &AtomicU64, current_time: u64) {
    let previous = consumed.load(Relaxed);
    if stage_fast_on() {
        if current_time.wrapping_sub(previous) >= 8 || previous == 0 {
            consumed.store(current_time, Relaxed);
        }
    } else if previous != current_time {
        consumed.store(current_time, Relaxed);
    }
}

/// Whether kept view `k` is the one an entry whose key is `key` answers
/// with for records of `generation` (`words`: of an entry of
/// [`PLACED_TABLE`], the record's words, whose view it must be).
fn kept_answers(
    retained: &Kept,
    lookup_key: u64,
    generation: u32,
    data_words: Option<u64>,
) -> bool {
    answers(lookup_key, generation)
        && retained.staged.index == lookup_key as u32
        && match data_words {
            Some(data_words) => retained.key == data_words,
            None => (retained.key >> 32) as u32 == generation,
        }
}

/// The kept view entry `e` answers with, its key being `key`, as
/// [`kept_answers`]: read from the entry's place for it ([`Entry::view`])
/// with no lock. For a live list's look ([`take`], [`find`]): a view whose
/// place it read is let go only after it ends.
fn kept_answering(
    record: &Entry,
    lookup_key: u64,
    generation: u32,
    data_words: Option<u64>,
) -> Option<*const Kept> {
    if !answers(lookup_key, generation) {
        return None;
    }
    let retained = record.view.load(Acquire).cast_const();
    (!retained.is_null() && kept_answers(live_ref(retained), lookup_key, generation, data_words))
        .then_some(retained)
}

/// Puts `kept`, made under entry `e`'s lock (`held`), in the entry under
/// key `new`: its place first, then the key, so a bind that reads the key
/// finds the place. The view it replaces, if any: it answers no more once
/// this returns, and the caller retires it ([`retire`]).
fn put_kept(
    record: &Entry,
    retained: &mut Option<Arc<Kept>>,
    kept: &Arc<Kept>,
    updated: u64,
    current_time: u64,
) -> Option<Arc<Kept>> {
    let previous = retained.replace(kept.clone());
    record.view.store(Arc::as_ptr(kept).cast_mut(), Release);
    record.used.store(current_time, Relaxed);
    let was = record.key.swap(updated, AcqRel);
    if was != 0 && was != updated {
        moved_now();
    }
    previous
}

const ENTRY_SPINS: usize = 96;

enum EntryTurn<'a> {
    Held(MutexGuard<'a, Option<Arc<Kept>>>),
    Answered(*const Kept),
    Busy,
}

/// Only a live list can use an answer read without the entry lock.
/// Default-ON (`VELO_ENTRY_BUSY_DIRECT=0` disables and blocks on the mutex).
fn entry_turn(record: &Entry, generation: u32, data_words: Option<u64>) -> EntryTurn<'_> {
    static DIRECT: OnceLock<bool> = OnceLock::new();
    if !*DIRECT.get_or_init(|| draw::opt_flag("VELO_ENTRY_BUSY_DIRECT")) {
        return EntryTurn::Held(
            record
                .kept
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
    }
    for spin in 0..ENTRY_SPINS {
        match record.kept.try_lock() {
            Ok(g) => return EntryTurn::Held(g),
            Err(TryLockError::Poisoned(poisoned)) => {
                return EntryTurn::Held(poisoned.into_inner());
            }
            Err(TryLockError::WouldBlock) => {}
        }
        if let Some(retained) =
            kept_answering(record, record.key.load(Acquire), generation, data_words)
        {
            return EntryTurn::Answered(retained);
        }
        if spin == ENTRY_SPINS / 2 {
            thread::yield_now();
        } else {
            hint::spin_loop();
        }
    }
    EntryTurn::Busy
}

fn table_answer(record: &Entry, retained: *const Kept) -> Got {
    touch(&record.used, now());
    Got::Staged(Taken {
        shows: Shows::Kept(retained),
        found: Found::Table,
        made: false,
    })
}

/// A contended maker keeps exclusive publication rights. This list uses
/// its own dynamic slot, just as when there is no free staging slot.
fn busy_entry(resource_view: Option<View>) -> Got {
    count(N::EntryBusy);
    match resource_view {
        Some(resource_view) if is_other(&resource_view) => Got::Other(resource_view),
        Some(resource_view) => Got::Direct(resource_view),
        None => Got::Gone,
    }
}

/// The kept view of table entry `i` at `generation`, found or made now.
fn take_kept(number: u32, generation: u32) -> Got {
    let current_time = now();
    let Some(e) = entry(number) else {
        // Past the table: made at a single slot of the list's.
        return match view_at(number, generation) {
            Some(resource_view) if is_other(&resource_view) => Got::Other(resource_view),
            Some(resource_view) => {
                count(N::Direct);
                Got::Direct(resource_view)
            }
            None => Got::Gone,
        };
    };
    if let Some(retained) = kept_answering(e, e.key.load(Acquire), generation, None) {
        return table_answer(e, retained);
    }
    let resource_view = view_at(number, generation);
    let turn = entry_turn(e, generation, None);
    let current = e.generation.load(Acquire);
    if current != 0 && current != generation {
        count(N::Gone);
        return Got::Gone;
    }
    let mut held = match turn {
        EntryTurn::Held(retained) => retained,
        EntryTurn::Answered(retained) => return table_answer(e, retained),
        EntryTurn::Busy => return busy_entry(resource_view),
    };
    let lookup_key = e.key.load(Acquire);
    if let Some(retained) = held
        .as_ref()
        .filter(|this_held| kept_answers(this_held, lookup_key, generation, None))
    {
        touch(&e.used, current_time);
        return Got::Staged(Taken::kept(retained, Found::Table, false));
    }
    let Some(resource_view) = resource_view else {
        count(N::Gone);
        return Got::Gone;
    };
    if is_other(&resource_view) {
        return Got::Other(resource_view);
    }
    let (retained, mip_stamp) = match make_kept(
        resource_view,
        u64::from(generation) << 32 | u64::from(number),
    ) {
        Ok(retained) => retained,
        Err(error) => return error,
    };
    let mut flag_bits = 0;
    if host::is_texture_view(&retained.view) {
        flag_bits |= TEXTURE;
    }
    let updated = u64::from(generation | flag_bits) << 32 | u64::from(retained.staged.index);
    let previous = {
        let mut ranged = RANGED.lock().unwrap_or_else(|error| error.into_inner());
        let ranged = ranged.get_or_insert_with(Ranged::default);
        // A change told while it was made (after the stamp) that meets it:
        // this bind uses it, no other finds it, and it ends now, counted as
        // moved ([`MOVED`]: the list that takes its word is taken again at
        // its next bind). (A change told after this look finds it in
        // `ranged` and clears the key.)
        if retained
            .range
            .is_some_and(|span| met_while_making(&retained, span, mip_stamp))
        {
            moved_now();
            count(N::MetWhileMade);
            retire(Ended::Kept(retained.clone()));
            return Got::Staged(Taken::kept(&retained, Found::Table, true));
        }
        match retained.range {
            Some((begin, finish)) => ranged.insert(number, generation, begin, finish),
            None => ranged.remove(number),
        };
        put_kept(e, &mut held, &retained, updated, current_time)
    };
    drop(held);
    if let Some(previous) = previous {
        retire(Ended::Kept(previous));
    }
    // Its resource released while it was made (`forgot` found its key
    // not yet there): forgotten here.
    if view_at(number, generation).is_none()
        && e.key.compare_exchange(updated, 0, AcqRel, Relaxed).is_ok()
    {
        moved_now();
    }
    Got::Staged(Taken::kept(&retained, Found::Table, true))
}

/// The staged view of placed record `r`, which carries no slot of a view of
/// per-frame memory: the kept view of the entry it carries
/// ([`PLACED_TABLE`]), found, or with `make` made now, as [`take_kept`]
/// does a table entry's; by the record's words ([`take_placed`]) if it
/// carries no entry or one that ended.
fn take_entry(record: &Record, make: bool) -> Got {
    let Some((i, generation)) = carried_entry(record) else {
        return take_placed(record.i, record.generation, make);
    };
    let Some(e) = PLACED_TABLE.made(i) else {
        return take_placed(record.i, record.generation, make);
    };
    let data_words = u64::from(record.generation) << 32 | u64::from(record.i);
    let current_time = now();
    if let Some(retained) = kept_answering(e, e.key.load(Acquire), generation, Some(data_words)) {
        return table_answer(e, retained);
    }
    // PLACED/MIP decode via immutable shapes or the atomic name ring.
    // Unlike take_kept, this never needs the VIEWS lock under e.kept.
    let mut held = match entry_turn(e, generation, Some(data_words)) {
        EntryTurn::Held(retained) => retained,
        EntryTurn::Answered(retained) => return table_answer(e, retained),
        EntryTurn::Busy => {
            if e.generation.load(Acquire) != generation {
                count(N::NamedGone);
                return take_placed(record.i, record.generation, make);
            }
            return if make {
                busy_entry(view_at(record.i, record.generation))
            } else {
                Got::Gone
            };
        }
    };
    let lookup_key = e.key.load(Acquire);
    if let Some(retained) = held
        .as_ref()
        .filter(|this_held| kept_answers(this_held, lookup_key, generation, Some(data_words)))
    {
        touch(&e.used, current_time);
        return Got::Staged(Taken::kept(retained, Found::Table, false));
    }
    // The entry ended since the record was written ([`left`]): the record
    // names its view by its words.
    if e.generation.load(Acquire) != generation {
        drop(held);
        count(N::NamedGone);
        return take_placed(record.i, record.generation, make);
    }
    if !make {
        return Got::Gone;
    }
    let Some(resource_view) = view_at(record.i, record.generation) else {
        count(N::Gone);
        return Got::Gone;
    };
    let (retained, mip_stamp) = match make_kept(resource_view, data_words) {
        Ok(retained) => retained,
        Err(error) => return error,
    };
    let mut flag_bits = 0;
    if host::is_texture_view(&retained.view) {
        flag_bits |= TEXTURE;
    }
    let updated = u64::from(generation | flag_bits) << 32 | u64::from(retained.staged.index);
    let previous = {
        let mut ranged = RANGED_ENTRIES
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let ranged = ranged.get_or_insert_with(Ranged::default);
        // A change told while it was made (after the stamp) that meets it:
        // this bind uses it, no other finds it, and it ends now, counted as
        // moved ([`MOVED`]: the list that takes its word is taken again at
        // its next bind). (A change told after this look finds it in
        // `ranged` and clears the key.)
        if retained
            .range
            .is_some_and(|span| met_while_making(&retained, span, mip_stamp))
        {
            moved_now();
            count(N::MetWhileMade);
            retire(Ended::Kept(retained.clone()));
            return Got::Staged(Taken::kept(&retained, Found::Table, true));
        }
        match retained.range {
            Some((begin, finish)) => ranged.insert(i, generation, begin, finish),
            None => ranged.remove(i),
        };
        put_kept(e, &mut held, &retained, updated, current_time)
    };
    drop(held);
    if let Some(previous) = previous {
        retire(Ended::Kept(previous));
    }
    // The entry ended while its view was made ([`left`] found its key not
    // yet there): forgotten here.
    if e.generation.load(Acquire) != generation
        && e.key.compare_exchange(updated, 0, AcqRel, Relaxed).is_ok()
    {
        moved_now();
    }
    Got::Staged(Taken::kept(&retained, Found::Table, true))
}

/// Whether `view` is one the list makes itself ([`Got::Other`]).
fn is_other(view: &View) -> bool {
    matches!(
        view,
        View::Constant(..) | View::Sampler(_) | View::ConsoleSampler(_)
    )
}

/// The staged view of placed record `i`, `generation` that carries no slot
/// (or one its set has no more): of per-frame memory, the binding thread's
/// own view in its set, else a kept view of placed memory; found, or with
/// `make` made now.
fn take_placed(number: u32, generation: u32, make: bool) -> Got {
    let lookup_key = u64::from(generation) << 32 | u64::from(number);
    let framed = with_mine(|m| {
        m.begin();
        let address = placed_address(number, generation)?;
        if !within(&m.heap, address, address + 1) {
            return None;
        }
        let heap = heap()?;
        if let Some(f) = m.fallback.get(&lookup_key)
            && heap.owner[f.slot as usize].load(Acquire) == m.set.serial
        {
            count(N::FallbackFound);
            return Some(Got::Staged(Taken::framed(
                Arc::as_ptr(f),
                Found::Fallback,
                false,
            )));
        }
        if !make {
            return Some(Got::Gone);
        }
        // Made again in another slot if a change met it (the old one stays
        // its set's until the set goes).
        let view = view_at(number, generation)?;
        let span = range(&view).filter(|item| within(&m.heap, item.0, item.1))?;
        if !matches!(&view, View::Placed(_, resource, _) if resource[0] == BUFFER) {
            return None;
        }
        Some(match m.frame(heap, view, span) {
            Ok((framed, _)) => {
                count(N::FallbackMade);
                let claimed = Taken::framed(Arc::as_ptr(&framed), Found::Fallback, true);
                m.fallback.insert(lookup_key, framed);
                Got::Staged(claimed)
            }
            Err(error) => error,
        })
    });
    if let Some(actual) = framed {
        return actual;
    }
    // (A placed texture, or a view that runs past the heap: kept across
    // frames, by address.)
    let current_time = now();
    let mut shared = shard(lookup_key)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let shared = shared.get_or_insert_with(Map::default);
    if let Some(located) = shared.get(&lookup_key) {
        // (A change that met its range said so on it, [`changed`].)
        if !located.met.load(Acquire) {
            touch(&located.used, current_time);
            return Got::Staged(Taken::kept(located, Found::Fallback, false));
        }
        // Out of its map and its index, it ends.
        let stale = shared.remove(&lookup_key);
        let ranged = unranged(lookup_key);
        if let Some(stale) = stale {
            retire(Ended::Kept(stale));
        }
        drop(ranged);
        count(N::Stale);
    }
    if !make {
        return Got::Gone;
    }
    let Some(resource_view) = view_at(number, generation) else {
        count(N::Gone);
        return Got::Gone;
    };
    match make_kept(resource_view, lookup_key) {
        Ok((retained, mip_stamp)) => {
            if let Some((start, finish)) = retained.range {
                let mut ranged = RANGED_PLACED
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                // A change told while it was made (after the stamp) that
                // meets it: this bind uses it, no other finds it, and it
                // ends now, counted as moved ([`MOVED`]: the list that takes
                // its word is taken again at its next bind). (A change told
                // after this look finds it in `ranged` and says so on it.)
                if met_while_making(&retained, (start, finish), mip_stamp) {
                    moved_now();
                    count(N::MetWhileMade);
                    retire(Ended::Kept(retained.clone()));
                    return Got::Staged(Taken::kept(&retained, Found::Fallback, true));
                }
                // (One left in the index under the record's words is in no
                // map: no look finds it.)
                let was = ranged.get_or_insert_with(Ranged::default).insert(
                    lookup_key,
                    retained.clone(),
                    start,
                    finish,
                );
                drop(ranged);
                if let Some(was) = was {
                    retire(Ended::Kept(was));
                }
            }
            retained.used.store(current_time, Relaxed);
            // (None is there: the map was found without one, under its lock.)
            if let Some(was) = shared.insert(lookup_key, retained.clone()) {
                retire(Ended::Kept(was));
            }
            Got::Staged(Taken::kept(&retained, Found::Fallback, true))
        }
        Err(error) => error,
    }
}

/// Checked under the relevant range index lock, before publishing a key.
/// Preserve the ordinary change check as well for every kind of view.
fn met_while_made(span: (u64, u64), timestamp: u64, mip_stamp: u64) -> bool {
    mip_moved(span, mip_stamp) || (SEQ.load(SeqCst) != timestamp && met_since(timestamp, span))
}

fn mip_moved(span: (u64, u64), mip_stamp: u64) -> bool {
    making_version(span.0).load(SeqCst) != mip_stamp
}

fn met_while_making(retained: &Kept, span: (u64, u64), mip_stamp: u64) -> bool {
    if v2_fast::env_enabled() && retained.is_buffer {
        mip_moved(span, mip_stamp) || buffer_met_since(retained.buf_stamp, span)
    } else {
        met_while_made(span, retained.stamp, mip_stamp)
    }
}

/// Makes `view`'s host view in a staging slot, as a kept view of record
/// words `key`; what the list's entry is instead if it cannot. The mip
/// stamp is needed only until publication, so keep it out of `Kept`.
fn make_kept(view: View, lookup_key: u64) -> Result<(Arc<Kept>, u64), Got> {
    let Some(heap) = heap() else {
        count(N::Direct);
        return Err(Got::Direct(view));
    };
    let Some(slot) = with_mine(|m| m.slot(heap)) else {
        count(N::Direct);
        return Err(Got::Direct(view));
    };
    let location = cpu(heap, slot);
    let span = range(&view);
    // Before the making: a change it does not see comes after.
    let timestamp = seq();
    let mip_stamp = span.map_or(0, |(begin, _)| making_version(begin).load(SeqCst));
    let buffer = span.is_some()
        && !matches!(&view, View::Placed(false, resource, _) if resource[0] != BUFFER);
    let buffer_stamp = if buffer && v2_fast::env_enabled() {
        BUFFER_RING.seq()
    } else {
        0
    };
    let null = of_nothing(&view);
    #[cfg(feature = "diagnostics")]
    {
        crate::nullviews::clear();
        crate::nullviews::path(crate::nullviews::PATH_LIST);
    }
    // With the bytes its raw view begins early by, for the slot's entry in
    // the heap's table of shifts.
    let (created, direct_lease) = make_staged_descriptor(heap, slot, &view);
    let resource = match created {
        Some((resource, shift)) => {
            host::write_shift(heap.shifts.as_deref(), heap.base + slot, shift);
            #[cfg(feature = "diagnostics")]
            if let Some(resource) = &resource {
                crate::host::shown_after_let_go(resource, heap.base + slot, "a staged view");
            }
            resource
        }
        // The title's own null view: the host's null view of its kind,
        // staged like any other.
        None if null => {
            host::null_for(&view, location);
            host::write_shift(heap.shifts.as_deref(), heap.base + slot, 0);
            None
        }
        None => {
            with_mine(|m| m.slots.push(slot));
            count(N::Refused + refused_kind(&view));
            return Err(Got::Refused(view));
        }
    };
    let positioned = matches!(view, View::Placed(..));
    if null {
        count(N::Nulls);
    } else {
        count(N::Made + usize::from(positioned) * 2 + usize::from(!buffer));
    }
    #[cfg(feature = "diagnostics")]
    if let Some(span) = span
        && positioned
        && buffer
        && !null
    {
        let class = with_mine(|m| memory_class(&m.heap, span));
        count(N::PlacedClass + class);
    }
    // The bind path's finds (`drawstat::FINDS`): a buffer view's making
    // finds its copy, and resolving it below again.
    #[cfg(feature = "diagnostics")]
    if buffer {
        use super::host::drawstat;
        drawstat::add(drawstat::FINDS + drawstat::FIND_KINDS - 1, 1);
    }
    // The copy the view reads, as `readable` would resolve it now (after
    // `stamp`: a change it does not see comes after), if the memory it was
    // found by lies in `range`, whose changes make the view again (not so
    // for a view that begins past its buffer's end, found by its own
    // range).
    let resolved = match span {
        Some((begin, finish)) if buffer => host::buffer_copy_by(&view)
            .filter(|(_, (location, length))| {
                *location >= begin && location.saturating_add((*length).max(1)) <= finish
            })
            .map(|((duplicate, location, length), _)| (duplicate.shared(), location, length)),
        _ => None,
    };
    // Of a texture view, what a use of it finds it to be, as `readable`
    // would find it now (after `stamp`, and after its host view made its
    // host copy): kept if it holds no host resource but the one the view's
    // own holds.
    let shows = resource.as_ref().map(windows::core::Interface::as_raw);
    let texture = if buffer || null {
        None
    } else {
        host::texture_use(&view)
    };
    let texture = texture.filter(|this_texture| {
        this_texture.side.twin.is_none()
            && this_texture.side.copy.as_ref().is_none_or(|this_copy| {
                Some(windows::core::Interface::as_raw(&this_copy.texture)) == shows
            })
    });
    let staged = Staged {
        slot,
        index: heap.base + slot,
        resource,
        _direct_lease: direct_lease,
        #[cfg(feature = "diagnostics")]
        why: crate::nullviews::last(),
    };
    let target = match (resolved, texture) {
        (Some(r), _) => KeptTarget::Buffer(r),
        (None, Some(t)) => {
            let pin = match t.placed.as_deref() {
                Some(View::Shader(positioned, _)) => resource::pin_placed(*positioned as This),
                _ => None,
            };
            KeptTarget::Texture(Box::new(KeptTexture {
                texture: t,
                _pin: pin,
            }))
        }
        (None, None) => KeptTarget::None,
    };
    let retained = Arc::new(Kept {
        staged,
        view,
        key: lookup_key,
        range: span,
        stamp: timestamp,
        buf_stamp: buffer_stamp,
        is_buffer: buffer,
        met: AtomicBool::new(false),
        target,
        used: AtomicU64::new(0),
    });
    Ok((retained, mip_stamp))
}

/// (`VELO_VIEW_SHAPES`, `super::setnames`) Whether `view`, a placed buffer
/// view, lies in the title's graphics heap (per-frame memory, as [`carry`]
/// makes its slot).
pub(super) fn per_frame(resource_view: &View) -> bool {
    let Some((start, finish)) = range(resource_view) else {
        return false;
    };
    with_mine(|m| {
        m.begin();
        within(&m.heap, start, finish)
    })
}

pub(super) fn per_frame_placed(
    unordered: bool,
    resource: &[u32; 14],
    descriptor: &[u32; 16],
) -> bool {
    let Some((start, finish)) = range_placed(unordered, resource, descriptor) else {
        return false;
    };
    with_mine(|m| {
        m.begin();
        within(&m.heap, start, finish)
    })
}

/// At the title's making of `view`, a placed view whose record words are
/// `i`, `generation`: a view of per-frame memory (a placed buffer view
/// whose memory lies in the graphics heap) is made now, by the calling
/// thread, in a slot of its set, unless it reads bytes of the fed heap,
/// of which none is made ([`bytes_words`]); the words its record carries
/// for either ([`super::Record::carried`]). A
/// shader view of a placed texture or of a mip handle, and a view of a
/// piece of a streamed buffer (`crate::pieces`), is given its entry of
/// [`PLACED_TABLE`], and its record carries that ([`named`]; its host view
/// is made at its first use). Zero words for any other view, or one not
/// made (no staging region yet, no slot free, refused).
pub(crate) fn carry(resource_view: &View, number: u32, generation: u32) -> [u32; 5] {
    let View::Placed(unordered, resource, descriptor) = resource_view else {
        return [0; 5];
    };
    let entry = |place: u64| {
        let record = Record {
            i: number,
            generation,
            carried: [0; 5],
        };
        match named(u64::from(generation) << 32 | u64::from(number), place) {
            Some((entry, location)) => entry_words(&record, entry, location),
            None => [0; 5],
        }
    };
    if resource[0] != BUFFER {
        let category = generation >> KIND_SHIFT;
        return match range(resource_view)
            .filter(|_| !*unordered && (category == PLACED || category == MIP))
        {
            Some((place, _)) => entry(place),
            None => [0; 5],
        };
    }
    if generation >> KIND_SHIFT != PLACED {
        return [0; 5];
    }
    let Some(span) = range(resource_view) else {
        return [0; 5];
    };
    // A view of a piece: the piece's release ends it (`crate::pieces`).
    if pieces::holds(span.0, 1) {
        count(N::NamedPieces);
        return entry(span.0);
    }
    // A view of bytes of the fed heap: the record carries where they lie,
    // and no view of them is made here.
    let way = if *unordered {
        Way::Unordered
    } else {
        match host::fed_bytes(resource, descriptor) {
            Ok((location, length)) => {
                ways::add(Way::Bytes);
                return bytes_words(
                    &Record {
                        i: number,
                        generation,
                        carried: [0; 5],
                    },
                    location,
                    length,
                );
            }
            Err(NotFed::Typed) => Way::Typed,
            Err(NotFed::Outside) => Way::Outside,
        }
    };
    ways::add(way);
    let Some(heap) = heap() else { return [0; 5] };
    with_mine(|m| {
        m.begin();
        if !within(&m.heap, span.0, span.1) {
            return [0; 5];
        }
        let record = Record {
            i: number,
            generation,
            carried: [0; 5],
        };
        let reuse = w4::placed_srv_cache();
        if reuse && let Some(retained) = m.kept(heap, resource_view) {
            return carried_words(&record, &retained);
        }
        let Ok((framed, position)) = m.frame(heap, resource_view.clone(), span) else {
            return [0; 5];
        };
        count(N::Carried);
        #[cfg(feature = "diagnostics")]
        count(N::CarriedClass + memory_class(&m.heap, span));
        if reuse {
            m.keep(resource_view, &framed, framed.slot, position);
        }
        carried_words(
            &record,
            &Carried {
                index: framed.index,
                slot: framed.slot,
                serial: m.set.serial,
                position,
            },
        )
    })
}

/// Zero-`Arc` placed-buffer variant of [`carry`] (`VELO_PLACED_BUFFER_FAST=1`).
/// Returns `(carried_words, is_fed_bytes)` and constructs `View::placed` only on
/// a per-frame non-fed staging cache miss.
pub(crate) fn carry_placed_buffer(
    unordered: bool,
    resource: &[u32; 14],
    descriptor: &[u32; 16],
    number: u32,
    generation: u32,
) -> ([u32; 5], bool) {
    debug_assert_eq!(resource[0], BUFFER);
    if generation >> KIND_SHIFT != PLACED {
        return ([0; 5], false);
    }
    let Some(span) = range_placed(unordered, resource, descriptor) else {
        return ([0; 5], false);
    };
    if pieces::holds(span.0, 1) {
        count(N::NamedPieces);
        let record = Record {
            i: number,
            generation,
            carried: [0; 5],
        };
        let data_words = match named(u64::from(generation) << 32 | u64::from(number), span.0) {
            Some((entry, location)) => entry_words(&record, entry, location),
            None => [0; 5],
        };
        return (data_words, false);
    }
    let way = if unordered {
        Way::Unordered
    } else {
        match host::fed_bytes(resource, descriptor) {
            Ok((location, length)) => {
                ways::add(Way::Bytes);
                return (
                    bytes_words(
                        &Record {
                            i: number,
                            generation,
                            carried: [0; 5],
                        },
                        location,
                        length,
                    ),
                    true,
                );
            }
            Err(NotFed::Typed) => Way::Typed,
            Err(NotFed::Outside) => Way::Outside,
        }
    };
    ways::add(way);
    let Some(heap) = heap() else {
        return ([0; 5], false);
    };
    let data_words = with_mine(|m| {
        m.begin();
        if !within(&m.heap, span.0, span.1) {
            return [0; 5];
        }
        let record = Record {
            i: number,
            generation,
            carried: [0; 5],
        };
        let reuse = w4::placed_srv_cache();
        if reuse && let Some(retained) = m.kept_placed(heap, unordered, resource, descriptor) {
            return carried_words(&record, &retained);
        }
        let resource_view = View::placed(unordered, *resource, *descriptor);
        let Ok((framed, position)) = m.frame(heap, resource_view, span) else {
            return [0; 5];
        };
        count(N::Carried);
        #[cfg(feature = "diagnostics")]
        count(N::CarriedClass + memory_class(&m.heap, span));
        if reuse {
            m.keep(&framed.view, &framed, framed.slot, position);
        }
        carried_words(
            &record,
            &Carried {
                index: framed.index,
                slot: framed.slot,
                serial: m.set.serial,
                position,
            },
        )
    });
    (data_words, false)
}

/// A thread's own: the staging slots it took and has not used, its set of
/// views of per-frame memory, and the views it made at a bind in that set.
struct Mine {
    slots: Vec<u32>,
    set: Arc<FrameSet>,
    /// The frame it began `set` in.
    framed_in: u64,
    /// The views of per-frame memory it made at a bind since it began
    /// `set`, by record words.
    fallback: Map<Arc<Framed>>,
    /// The views it made in `set`.
    made: usize,
    /// The graphics heap's runs (`crate::regions::graphics_heap`), as of
    /// `heap_told` reservations told.
    heap: Vec<(u64, u64)>,
    heap_told: u64,
    kept: Option<Box<[KeptView]>>,
}

const KEPT_VIEWS: usize = 1 << 11;

#[derive(Clone, Default)]
struct KeptView {
    key: u64,
    serial: u64,
    slot: u32,
    position: u32,
    framed: Option<Arc<Framed>>,
}

#[cfg(test)]
pub(super) static KEPT_KEYS_ALIKE: AtomicBool = AtomicBool::new(false);

fn kept_key_placed(unordered: bool, resource: &[u32; 14], descriptor: &[u32; 16]) -> u64 {
    #[cfg(test)]
    if KEPT_KEYS_ALIKE.load(Relaxed) {
        return 1;
    }
    let mut key_hasher = KeyHasher::default();
    key_hasher.write_u64(u64::from(unordered));
    for pair in resource.chunks_exact(2).chain(descriptor.chunks_exact(2)) {
        key_hasher.write_u64(u64::from(pair[0]) | u64::from(pair[1]) << 32);
    }
    key_hasher.finish()
}

fn kept_key(resource_view: &View) -> u64 {
    let View::Placed(unordered, resource, descriptor) = resource_view else {
        return 0;
    };
    kept_key_placed(*unordered, resource, descriptor)
}

static MINES: Mutex<Vec<Arc<Mutex<Mine>>>> = Mutex::new(Vec::new());

thread_local! {
    static MINE: Arc<Mutex<Mine>> = {
        let mine = Arc::new(Mutex::new(Mine {
            slots: Vec::new(),
            set: FrameSet::new(),
            framed_in: 0,
            fallback: Map::default(),
            made: 0,
            heap: Vec::new(),
            heap_told: u64::MAX,
            kept: None,
        }));
        MINES.lock().unwrap_or_else(|e| e.into_inner()).push(mine.clone());
        mine
    };
}

/// `f` with the calling thread's own locked (by that thread, and by the
/// submitting thread's sweep, which only tries).
fn with_mine<R>(callback: impl FnOnce(&mut Mine) -> R) -> R {
    MINE.with(|m| callback(&mut m.lock().unwrap_or_else(|error| error.into_inner())))
}

impl Mine {
    /// Before a view of per-frame memory is made or looked for: another set
    /// at a new frame, and the graphics heap's runs as told.
    fn begin(&mut self) {
        let frame = frame::current();
        if frame != self.framed_in || self.made >= FRAMED_MOST {
            self.next_set(frame);
        }
        let told = regions::told();
        if told != self.heap_told {
            self.heap_told = told;
            self.heap = regions::graphics_heap();
        }
    }

    /// Ends the thread's set of views of per-frame memory and begins
    /// another: the old set ends when the thread lets go of it (its slots
    /// wait for the lists that may name them, [`retire`]), and a record that
    /// carries none of the new set's is made again in it.
    fn next_set(&mut self, frame: u64) {
        self.framed_in = frame;
        if self.made == 0 {
            return;
        }
        self.made = 0;
        self.fallback.clear();
        if let Some(retained) = self.kept.as_mut() {
            retained.fill(KeptView::default());
        }
        self.set = FrameSet::new();
        count(N::Sets);
    }

    /// Makes `view`, a placed buffer view of per-frame memory `range`, in a
    /// slot of the thread's set: it and its place in the set; what the
    /// list's entry is instead if it cannot.
    fn frame(
        &mut self,
        heap: &Heap,
        resource_view: View,
        span: (u64, u64),
    ) -> Result<(Arc<Framed>, u32), Got> {
        let Some(slot) = self.slot(heap) else {
            count(N::Direct);
            return Err(Got::Direct(resource_view));
        };
        // Before the making: a change it does not see comes after.
        let timestamp = seq();
        let fast = v2_fast::env_enabled();
        let buffer_stamp = if fast { BUFFER_RING.seq() } else { 0 };
        #[cfg(feature = "diagnostics")]
        {
            crate::nullviews::clear();
            crate::nullviews::path(crate::nullviews::PATH_LIST);
        }
        let (created, direct_lease) = make_staged_descriptor(heap, slot, &resource_view);
        let Some((resource, shift)) = created else {
            self.slots.push(slot);
            count(N::Refused + refused_kind(&resource_view));
            return Err(Got::Refused(resource_view));
        };
        host::write_shift(heap.shifts.as_deref(), heap.base + slot, shift);
        #[cfg(feature = "diagnostics")]
        if let Some(resource) = &resource {
            crate::host::shown_after_let_go(resource, heap.base + slot, "a staged view");
        }
        #[cfg(feature = "diagnostics")]
        {
            use super::host::drawstat;
            drawstat::add(drawstat::FINDS + drawstat::FIND_KINDS - 1, 1);
        }
        // As for a kept view ([`make_kept`]).
        let resolved = host::buffer_copy_by(&resource_view)
            .filter(|(_, (location, length))| {
                *location >= span.0 && location.saturating_add((*length).max(1)) <= span.1
            })
            .map(|((duplicate, location, length), _)| (duplicate.shared(), location, length));
        let framed = Framed {
            view: resource_view,
            slot,
            index: heap.base + slot,
            range: span,
            stamp: timestamp,
            resolved,
            _direct_lease: direct_lease,
            #[cfg(feature = "diagnostics")]
            why: crate::nullviews::last(),
        };
        let (framed, position) = self.set.add(heap, framed, resource);
        self.made += 1;
        // A change told while it was made that meets it: its slot is not
        // its set's. (A change told after this look finds it in its set.)
        let met = if fast {
            buffer_met_since(buffer_stamp, span)
        } else {
            seq() != timestamp && met_since(timestamp, span)
        };
        if met {
            if heap.owner[slot as usize]
                .compare_exchange(self.set.serial, 0, AcqRel, Relaxed)
                .is_ok()
            {
                moved_now();
            }
            count(N::MetWhileMade);
        }
        Ok((framed, position))
    }

    #[inline(never)]
    fn kept(&self, heap: &Heap, resource_view: &View) -> Option<Carried> {
        let lookup_key = kept_key(resource_view);
        let serial = self.set.serial;
        let location = self
            .kept
            .as_deref()?
            .get((lookup_key >> 40) as usize % KEPT_VIEWS)?;
        if location.key != lookup_key || location.serial != serial {
            return None;
        }
        let nested;
        let framed = if v2_fast::enabled() {
            location.framed.as_deref()?
        } else {
            nested = self
                .set
                .inner
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            nested.framed.get(location.position as usize)?.as_ref()
        };
        if framed.slot != location.slot || framed.view != *resource_view {
            return None;
        }
        if heap.owner.get(location.slot as usize)?.load(Acquire) != serial {
            return None;
        }
        w4::count(Count::PlacedSrvKept);
        Some(Carried {
            index: framed.index,
            slot: location.slot,
            serial,
            position: location.position,
        })
    }

    #[inline(never)]
    fn kept_placed(
        &self,
        heap: &Heap,
        unordered: bool,
        resource: &[u32; 14],
        desc: &[u32; 16],
    ) -> Option<Carried> {
        let lookup_key = kept_key_placed(unordered, resource, desc);
        let serial = self.set.serial;
        let location = self
            .kept
            .as_deref()?
            .get((lookup_key >> 40) as usize % KEPT_VIEWS)?;
        if location.key != lookup_key || location.serial != serial {
            return None;
        }
        let nested;
        let framed = if v2_fast::enabled() {
            location.framed.as_deref()?
        } else {
            nested = self
                .set
                .inner
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            nested.framed.get(location.position as usize)?.as_ref()
        };
        if framed.slot != location.slot
            || !matches!(&framed.view, View::Placed(u, r, d) if *u == unordered && r.as_ref() == resource && d.as_ref() == desc)
        {
            return None;
        }
        if heap.owner.get(location.slot as usize)?.load(Acquire) != serial {
            return None;
        }
        w4::count(Count::PlacedSrvKept);
        Some(Carried {
            index: framed.index,
            slot: location.slot,
            serial,
            position: location.position,
        })
    }

    #[inline(never)]
    fn keep(&mut self, resource_view: &View, framed: &Arc<Framed>, slot: u32, position: u32) {
        let lookup_key = kept_key(resource_view);
        let serial = self.set.serial;
        let retained = self
            .kept
            .get_or_insert_with(|| vec![KeptView::default(); KEPT_VIEWS].into_boxed_slice());
        retained[(lookup_key >> 40) as usize % KEPT_VIEWS] = KeptView {
            key: lookup_key,
            serial,
            slot,
            position,
            framed: Some(framed.clone()),
        };
        w4::count(Count::PlacedSrvMade);
    }

    /// A staging slot: one of the thread's, or of a block newly taken.
    fn slot(&mut self, heap: &Heap) -> Option<u32> {
        if let Some(slot) = self.slots.pop() {
            return Some(slot);
        }
        {
            let mut free = heap.free.lock().unwrap_or_else(|error| error.into_inner());
            let n = free.len().min(BLOCK as usize);
            let location = free.len() - n;
            self.slots.extend(free.drain(location..));
        }
        if self.slots.is_empty() {
            let first = heap.next.fetch_add(BLOCK, Relaxed);
            if first
                .checked_add(BLOCK)
                .is_none_or(|finish| finish > heap.slots)
            {
                heap.next.fetch_sub(BLOCK, Relaxed);
                static ONCE: Once = Once::new();
                ONCE.call_once(|| {
                    tracing::warn!(
                        slots = heap.slots,
                        "staged views: the staged region is full; views are made at single slots of their lists"
                    )
                });
                return None;
            }
            self.slots.extend(first..first + BLOCK);
        }
        self.slots.pop()
    }
}

/// The title released a resource whose views were table entries
/// (`super::forget`): entry `i`'s view of `generation` answers no more.
/// Called with the view table locked.
pub(crate) fn forgot(number: u32, generation: u32) {
    count(N::Releases);
    if let Some(e) = entry_made(number) {
        e.generation
            .store(((generation + 1) & GENERATIONS).max(1), Release);
        let lookup_key = e.key.load(Acquire);
        if answers(lookup_key, generation)
            && e.key
                .compare_exchange(lookup_key, 0, AcqRel, Relaxed)
                .is_ok()
        {
            moved_now();
            count(N::Cleared);
        }
    }
}

/// Whether `view` is one the title made of no resource: a null view of its
/// own. It keeps one for each kind of view a shader declares (shader and
/// unordered views of 1D, 2D, cube or 2D array, and 3D textures and of
/// buffers), and its tables show them where a pass binds nothing.
pub(crate) fn of_nothing(view: &View) -> bool {
    matches!(view, View::Shader(0, _) | View::Unordered(0, ..))
}

/// What a view whose making was refused views, for the report: a shader
/// view of a texture (0) or of a buffer (1), an unordered view of a texture
/// (2) or of a buffer (3), a placed buffer view (4), a placed texture view
/// (5).
fn refused_kind(resource_view: &View) -> usize {
    let buffer = |number: &usize| usize::from(resource::buffer_bytes(*number as This).is_some());
    match resource_view {
        View::Shader(r, _) => buffer(r),
        View::Unordered(r, ..) => 2 + buffer(r),
        View::Placed(_, resource, _) if resource[0] == BUFFER => 4,
        _ => 5,
    }
}

/// The addresses whose changes ([`changed`]) `view` is made again for: the
/// title memory a buffer view's host copy is found by; the address of a
/// placed texture (for the title's texture events, and for
/// `crate::formatviews`: a view in another format there is a view of the
/// texture the host writes there, while one does); none for another view
/// of a texture.
fn range_placed(
    unordered: bool,
    resource: &[u32; 14],
    descriptor: &[u32; 16],
) -> Option<(u64, u64)> {
    if resource[0] == BUFFER {
        let length = u64::from(resource[4]) | u64::from(resource[5]) << 32;
        let address = u64::from(descriptor[10]) | u64::from(descriptor[11]) << 32;
        Some((address, address.saturating_add(length.max(1))))
    } else if !unordered {
        let address = u64::from(descriptor[10]) | u64::from(descriptor[11]) << 32;
        Some((address, address.saturating_add(1)))
    } else {
        None
    }
}

fn range(resource_view: &View) -> Option<(u64, u64)> {
    match resource_view {
        View::Placed(unordered, resource, descriptor) => {
            range_placed(*unordered, resource, descriptor)
        }
        View::Shader(r, _) | View::Unordered(r, _, _) => {
            let (payload, length) = resource::buffer_bytes(*r as This)?;
            Some((
                payload as u64,
                (payload as u64).saturating_add(length.max(1)),
            ))
        }
        _ => None,
    }
}

/// Sweeps up to `ceil(allocated / 4)` allocated pages of `table` starting at
/// `*cursor` (wrapping around `0..PAGES`), collecting expired `Ended::Kept`
/// entries into `retired` outside `e.kept` locks while synchronizing
/// `ranged.remove()` under `e.kept` only when `kept.range.is_some()`.
fn sweep_table_incremental(
    table: &Table,
    ranged: &Mutex<Option<Ranged<u32, u32>>>,
    let_go: N,
    cursor: &AtomicUsize,
    current_time: u64,
    retired: &mut Vec<Ended>,
) -> usize {
    let allocation_count = table.0.iter().filter(|item| item.get().is_some()).count();
    if allocation_count == 0 {
        return 0;
    }
    let allowance = allocation_count.div_ceil(4);
    let begin = cursor.load(Relaxed) % PAGES;
    let mut swept = 0usize;
    let mut next_cursor = begin;
    for displacement in 0..PAGES {
        let p = (begin + displacement) % PAGES;
        next_cursor = (p + 1) % PAGES;
        let Some(page) = table.0[p].get() else {
            continue;
        };
        for (index, e) in page.iter().enumerate() {
            let consumed = e.used.load(Relaxed);
            if consumed == 0 {
                continue;
            }
            let lookup_key = e.key.load(Acquire);
            if lookup_key != 0
                && (consumed + IDLE_FRAMES >= current_time
                    || e.key
                        .compare_exchange(lookup_key, 0, AcqRel, Relaxed)
                        .is_err())
            {
                continue;
            }
            if lookup_key != 0 {
                moved_now();
            }
            // (Busy: a making; looked at again next time.)
            let Ok(mut retained) = e.kept.try_lock() else {
                continue;
            };
            if e.key.load(Acquire) != 0 {
                continue;
            }
            e.used.store(0, Relaxed);
            // Its key cleared, then its place: it answers no more, and
            // ends.
            e.view.store(ptr::null_mut(), Release);
            if let Some(kept) = retained.take() {
                count(let_go);
                if kept.range.is_some()
                    && let Some(ranged) = ranged
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .as_mut()
                {
                    ranged.remove((p * PAGE + index) as u32);
                }
                retired.push(Ended::Kept(kept));
            }
        }
        swept += 1;
        if swept >= allowance {
            break;
        }
    }
    cursor.store(next_cursor, Relaxed);
    swept
}

/// Every [`SWEEP_FRAMES`] frames: lets go of the kept views no list used
/// for [`IDLE_FRAMES`] frames and of those that answer no more, and ends
/// the sets of threads that make views no more. Called before a submission
/// starts, by the thread that submits.
pub(crate) fn sweep() {
    static SWEPT: AtomicU64 = AtomicU64::new(0);
    static TABLE_CURSOR: AtomicUsize = AtomicUsize::new(0);
    static PLACED_CURSOR: AtomicUsize = AtomicUsize::new(0);
    let frame = frame::current();
    let latest = SWEPT.load(Relaxed);
    if frame < latest + SWEEP_FRAMES
        || SWEPT
            .compare_exchange(latest, frame, Relaxed, Relaxed)
            .is_err()
    {
        return;
    }
    let current_time = frame + 1;
    let mut retired: Vec<Ended> = Vec::new();
    for (table, ranged, let_go, cursor) in [
        (&TABLE, &RANGED, N::LetGo, &TABLE_CURSOR),
        (
            &PLACED_TABLE,
            &RANGED_ENTRIES,
            N::LetGoPlaced,
            &PLACED_CURSOR,
        ),
    ] {
        sweep_table_incremental(table, ranged, let_go, cursor, current_time, &mut retired);
    }
    for shared in &SHARED {
        // (Retired and let go after the locks, batched with table sweeps.)
        let mut missing: Vec<Arc<Kept>> = Vec::new();
        let mut unindexed: Vec<Arc<Kept>> = Vec::new();
        if let Some(shared) = shared
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_mut()
        {
            let idle: Vec<u64> = shared
                .iter()
                .filter(|(_, resource_view)| {
                    resource_view.used.load(Relaxed) + IDLE_FRAMES < current_time
                })
                .map(|(lookup_key, _)| *lookup_key)
                .collect();
            missing.extend(
                idle.iter()
                    .filter_map(|lookup_key| shared.remove(lookup_key)),
            );
            if missing
                .iter()
                .any(|resource_view| resource_view.range.is_some())
                && let Some(ranged) = RANGED_PLACED
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .as_mut()
            {
                unindexed.extend(
                    missing
                        .iter()
                        .filter(|resource_view| resource_view.range.is_some())
                        .filter_map(|resource_view| ranged.remove(resource_view.key)),
                );
            }
            count_n(N::LetGoPlaced, missing.len() as u64);
        }
        // Out of their map and its index, move into `retired` before dropping `unindexed`
        // so the last `Arc` ref stays alive until the batched `retire_all` below.
        retired.extend(missing.into_iter().map(Ended::Kept));
        drop(unindexed);
    }
    if !retired.is_empty() {
        retire_all(retired);
    }
    sweep_mines(frame);
    resource::sweep_placed();
}

fn kept_placed_in(retained: &Kept, heaps: &[usize]) -> bool {
    let in_heaps =
        |res: &ID3D12Resource| poolheap::heap_of(res).is_some_and(|heap| heaps.contains(&heap));
    if retained.staged.resource.as_ref().is_some_and(in_heaps) {
        return true;
    }
    match &retained.target {
        KeptTarget::None => false,
        KeptTarget::Buffer((shadow, _, _)) => in_heaps(&shadow.buffer),
        KeptTarget::Texture(tex) => tex
            .texture
            .side
            .copy
            .as_ref()
            .is_some_and(|duplicate| in_heaps(&duplicate.texture)),
    }
}

pub(crate) fn purge_placed_in(heaps: &[usize]) -> usize {
    if heaps.is_empty() {
        return 0;
    }
    let mut retired: Vec<Ended> = Vec::new();
    for (table, ranged, let_go) in [
        (&TABLE, &RANGED, N::LetGo),
        (&PLACED_TABLE, &RANGED_ENTRIES, N::LetGoPlaced),
    ] {
        for (index, page_cell) in table.0.iter().enumerate() {
            let Some(page) = page_cell.get() else {
                continue;
            };
            for (this_index, e) in page.iter().enumerate() {
                if e.used.load(Relaxed) == 0 && e.key.load(Acquire) == 0 {
                    continue;
                }
                let Ok(mut retained) = e.kept.try_lock() else {
                    continue;
                };
                if !retained
                    .as_ref()
                    .is_some_and(|kept| kept_placed_in(kept, heaps))
                {
                    continue;
                }
                if e.key.swap(0, AcqRel) != 0 {
                    moved_now();
                }
                e.used.store(0, Relaxed);
                e.view.store(ptr::null_mut(), Release);
                if let Some(kept) = retained.take() {
                    count(let_go);
                    if kept.range.is_some()
                        && let Some(ranged) = ranged
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .as_mut()
                        && let Ok(slot_index) = u32::try_from(index * PAGE + this_index)
                    {
                        ranged.remove(slot_index);
                    }
                    retired.push(Ended::Kept(kept));
                }
            }
        }
    }
    for shared in &SHARED {
        let mut missing: Vec<Arc<Kept>> = Vec::new();
        let mut unindexed: Vec<Arc<Kept>> = Vec::new();
        if let Some(shared) = shared
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_mut()
        {
            let matched: Vec<u64> = shared
                .iter()
                .filter(|(_, resource_view)| kept_placed_in(resource_view, heaps))
                .map(|(lookup_key, _)| *lookup_key)
                .collect();
            missing.extend(
                matched
                    .iter()
                    .filter_map(|lookup_key| shared.remove(lookup_key)),
            );
            if missing
                .iter()
                .any(|resource_view| resource_view.range.is_some())
                && let Some(ranged) = RANGED_PLACED
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .as_mut()
            {
                unindexed.extend(
                    missing
                        .iter()
                        .filter(|resource_view| resource_view.range.is_some())
                        .filter_map(|resource_view| ranged.remove(resource_view.key)),
                );
            }
            if let Ok(n) = u64::try_from(missing.len()) {
                count_n(N::LetGoPlaced, n);
            }
        }
        retired.extend(missing.into_iter().map(Ended::Kept));
        drop(unindexed);
    }
    let purged_views = retired.len();
    if !retired.is_empty() {
        retire_all(retired);
    }
    let frame = frame::current();
    let mut rotated = 0usize;
    let mines = MINES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    for mine in mines {
        let Ok(mut mine) = mine.try_lock() else {
            continue;
        };
        if mine.made != 0 {
            mine.next_set(frame);
            rotated += 1;
        }
    }
    purged_views + rotated
}

/// A dead producer's last set has entered normal list retirement. While a
/// list can name the set, or its slots are still being returned by the
/// reaper, keep the Mine registered.
struct DeadMine {
    list_serial: u64,
    submission: u64,
    last_view: Option<Weak<Framed>>,
}

fn sweep_mines(frame: u64) {
    static DEAD: LazyLock<Mutex<HashMap<usize, DeadMine>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    let mines = MINES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let mut prepared = Vec::new();
    for mine in mines {
        // The registry and this sweep's snapshot each hold one reference.
        let dead = Arc::strong_count(&mine) == 2;
        let identifier = Arc::as_ptr(&mine) as usize;
        let Ok(mut mine) = mine.try_lock() else {
            continue;
        };
        if !dead {
            if frame >= mine.framed_in + 4 * SWEEP_FRAMES {
                mine.next_set(frame);
            }
            continue;
        }

        let mut dead = DEAD.lock().unwrap_or_else(|error| error.into_inner());
        let current_state = dead.entry(identifier).or_insert_with(|| {
            // Ended::Set returns every slot before dropping its view Arcs.
            // This also covers a concurrent reader that still holds the set.
            let last_view = mine
                .set
                .inner
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .framed
                .last()
                .map(Arc::downgrade);
            mine.next_set(frame);
            DeadMine {
                list_serial: ORDER
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .serial,
                submission: crate::host::started(),
                last_view,
            }
        });
        if current_state
            .last_view
            .as_ref()
            .is_some_and(|resource_view| resource_view.strong_count() > 0)
            || crate::host::finished() < current_state.submission
        {
            continue;
        }
        let order = ORDER.lock().unwrap_or_else(|error| error.into_inner());
        if order
            .live
            .first()
            .is_none_or(|&serial| serial > current_state.list_serial)
            && order
                .ended
                .front()
                .is_none_or(|(timestamp, _)| *timestamp > current_state.list_serial)
        {
            prepared.push(identifier);
        }
    }
    if prepared.is_empty() {
        return;
    }

    let missing: Vec<_> = MINES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .extract_if(.., |mine| {
            Arc::strong_count(mine) == 1 && prepared.contains(&(Arc::as_ptr(mine) as usize))
        })
        .collect();
    for mine in missing {
        let identifier = Arc::as_ptr(&mine) as usize;
        DEAD.lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&identifier);
        // The producer's cached spare slots were never published. The set's
        // used slots went back through Ended::Set, so only return the spares.
        if let Some(heap) = heap() {
            let mut mine = mine.lock().unwrap_or_else(|error| error.into_inner());
            heap.free
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .append(&mut mine.slots);
        }
    }
}

#[cfg(test)]
mod mine_sweep_tests {
    use super::*;
    use std::thread;

    #[test]
    fn empty_frame_set_queues_nothing_behind_a_live_list() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::empty_frame_set_queues_nothing_behind_a_live_list"
            ),
            None,
            check_empty_frame_set_retirement,
        );
    }

    fn check_empty_frame_set_retirement() {
        let mut alive = Live::default();
        alive.begin();
        let ended_sets = SETS[2].load(Relaxed);
        drop(FrameSet::new());
        let queued = ORDER
            .lock()
            .unwrap()
            .ended
            .iter()
            .any(|(_, ended)| matches!(ended, Ended::Set(inner) if inner.slots.is_empty()));
        assert!(!queued);
        assert_eq!(SETS[2].load(Relaxed), ended_sets + 1);
        alive.end();
    }

    #[test]
    fn dead_producer_is_pruned_after_its_last_set_retires() {
        // Other libtest cases can hold process-global Live list serials.
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::dead_producer_is_pruned_after_its_last_set_retires"
            ),
            None,
            check_dead_producer_retirement,
        );
    }

    fn check_dead_producer_retirement() {
        let mut live = Live::default();
        live.begin();
        let (dead, resource_view) = thread::spawn(|| {
            let resource_view = Arc::new(Framed {
                view: View::Constant(0, 0),
                slot: 0,
                index: 0,
                range: (0, 1),
                stamp: 0,
                resolved: None,
                _direct_lease: None,
                #[cfg(feature = "diagnostics")]
                why: 0,
            });
            // Model the set's view ownership without publishing a D3D12 slot.
            with_mine(|mine| {
                mine.made = 1;
                mine.set
                    .inner
                    .lock()
                    .unwrap()
                    .framed
                    .push(resource_view.clone());
            });
            (MINE.with(Arc::downgrade), Arc::downgrade(&resource_view))
        })
        .join()
        .unwrap();
        let alive = MINE.with(Arc::downgrade);
        let registered = |mine: &Weak<Mutex<Mine>>| {
            MINES
                .lock()
                .unwrap()
                .iter()
                .any(|record| Arc::as_ptr(record) == mine.as_ptr())
        };

        sweep_mines(SWEEP_FRAMES);
        assert!(registered(&dead));
        assert_eq!(resource_view.strong_count(), 1);
        assert!(registered(&alive));

        live.end();
        sweep_mines(2 * SWEEP_FRAMES);
        assert_eq!(resource_view.strong_count(), 0);
        assert!(!registered(&dead));
        assert!(registered(&alive));
    }
}

#[cfg(test)]
mod released_retire_tests {
    use super::*;

    struct Flag(Arc<AtomicBool>);

    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.store(true, SeqCst);
        }
    }

    fn kept_with(lookup_key: u64) -> Arc<Kept> {
        Arc::new(Kept {
            staged: Staged {
                slot: 0,
                index: 0,
                resource: None,
                _direct_lease: None,
                #[cfg(feature = "diagnostics")]
                why: 0,
            },
            view: View::Constant(0, 0),
            key: lookup_key,
            range: None,
            stamp: 0,
            buf_stamp: 0,
            is_buffer: false,
            met: AtomicBool::new(false),
            target: KeptTarget::None,
            used: AtomicU64::new(0),
        })
    }

    fn hold(number: u32, generation: u32) -> Weak<Kept> {
        let entry_result = entry(number).expect("entry");
        let retained = kept_with(u64::from(generation) << 32 | u64::from(number));
        let weak = Arc::downgrade(&retained);
        entry_result
            .key
            .store(u64::from(generation) << 32 | 1, SeqCst);
        entry_result.used.store(1, SeqCst);
        entry_result
            .view
            .store(Arc::as_ptr(&retained).cast_mut(), SeqCst);
        *entry_result.kept.lock().unwrap() = Some(retained);
        weak
    }

    #[test]
    fn a_released_entry_lets_go_of_its_kept_view_behind_live_lists() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::a_released_entry_lets_go_of_its_kept_view_behind_live_lists"
            ),
            None,
            check_released_entry,
        );
    }

    fn check_released_entry() {
        let (i, generation) = (3 * PAGE as u32 + 5, 7);
        let weak = hold(i, generation);
        let mut alive = Live::default();
        alive.begin();
        forgot(i, generation);
        retire_released(&[(i, generation)]);
        let entry_made_result = entry_made(i).unwrap();
        assert!(entry_made_result.kept.lock().unwrap().is_none());
        assert!(entry_made_result.view.load(SeqCst).is_null());
        assert_eq!(entry_made_result.used.load(SeqCst), 0);
        assert!(weak.upgrade().is_some(), "a live list may still name it");
        alive.end();
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn a_reused_or_still_answering_entry_is_left_alone() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::a_reused_or_still_answering_entry_is_left_alone"
            ),
            None,
            check_left_alone,
        );
    }

    fn check_left_alone() {
        let reused = 3 * PAGE as u32 + 6;
        let weak_reused = hold(reused, 9);
        forgot(reused, 8);
        retire_released(&[(reused, 8)]);
        assert!(entry_made(reused).unwrap().kept.lock().unwrap().is_some());
        assert!(weak_reused.upgrade().is_some());

        let answering = 3 * PAGE as u32 + 7;
        let weak_answering = hold(answering, 4);
        retire_released(&[(answering, 4)]);
        assert!(
            entry_made(answering)
                .unwrap()
                .kept
                .lock()
                .unwrap()
                .is_some()
        );
        assert!(weak_answering.upgrade().is_some());

        retire_released(&[(PAGES as u32 * PAGE as u32 + 1, 1)]);
    }

    #[test]
    fn a_thing_retired_after_lists_waits_for_every_list_live_now() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::a_thing_retired_after_lists_waits_for_every_list_live_now"
            ),
            None,
            check_after_lists,
        );
    }

    fn check_after_lists() {
        let missing = Arc::new(AtomicBool::new(false));
        let mut first = Live::default();
        let mut second = Live::default();
        first.begin();
        second.begin();
        retire_after_lists(Box::new(Flag(missing.clone())));
        let mut later = Live::default();
        later.begin();
        first.end();
        assert!(!missing.load(SeqCst));
        second.end();
        assert!(
            missing.load(SeqCst),
            "a list begun after the retirement does not hold it"
        );
        later.end();

        let at_once = Arc::new(AtomicBool::new(false));
        retire_after_lists(Box::new(Flag(at_once.clone())));
        assert!(at_once.load(SeqCst));
    }
}

/// What [`carry`] made of a placed buffer view named whole in its record,
/// at the title's call: bytes of the fed heap, or why not.
#[derive(Clone, Copy)]
pub(crate) enum Way {
    /// Bytes of the fed heap: the record carries their place and no view
    /// is made.
    Bytes,
    /// Made as a view: typed; unordered access; its buffer or bytes not
    /// wholly in the fed heap (outside the graphics heap, or no heap fed).
    Typed,
    Unordered,
    Outside,
}

/// The counts of [`Way`]. The title's recording threads make tens of
/// thousands of these views a frame: each thread counts for itself and adds
/// to the totals [`ways::TOGETHER`] at a time (a report is short of what
/// threads still hold), and only where a report is printed (a diagnostics
/// build, or with the card's time, `crate::cardzones::times`), as
/// `crate::tablefill` counts.
pub(crate) mod ways {
    use crate::cardzones;
    use std::array;
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Way;

    const N: usize = Way::Outside as usize + 1;
    static TOTAL: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

    struct Local {
        counts: [Cell<u64>; N],
        adds: Cell<u32>,
    }

    thread_local! {
        static LOCAL: Local = const { Local { counts: [const { Cell::new(0) }; N], adds: Cell::new(0) } };
    }

    /// A thread's counts go to the totals after this many.
    pub(crate) const TOGETHER: u32 = 256;

    #[inline(always)]
    pub(crate) fn add(way: Way) {
        if !(cfg!(feature = "diagnostics") || cardzones::times()) {
            return;
        }
        add_slow(way);
    }

    #[cold]
    #[inline(never)]
    fn add_slow(way: Way) {
        LOCAL.with(|l| {
            let count = &l.counts[way as usize];
            count.set(count.get() + 1);
            l.adds.set(l.adds.get() + 1);
            if l.adds.get() == TOGETHER {
                l.adds.set(0);
                for (total, mine) in TOTAL.iter().zip(&l.counts) {
                    match mine.replace(0) {
                        0 => {}
                        v => {
                            total.fetch_add(v, Relaxed);
                        }
                    }
                }
            }
        });
    }

    /// The counts since the last call with `seen`, per frame, as text.
    fn text(visited: &Mutex<[u64; N]>, frames: f64) -> String {
        let v: [f64; N] = {
            let mut visited = visited.lock().unwrap_or_else(|error| error.into_inner());
            array::from_fn(|i| {
                let current_time = TOTAL[i].load(Relaxed);
                let wrapping_sub_result = current_time.wrapping_sub(visited[i]);
                visited[i] = current_time;
                wrapping_sub_result as f64 / frames.max(1.0)
            })
        };
        let location = |way: Way| v[way as usize];
        format!(
            "{:.0} of bytes of the fed heap, no view made (their records carry the bytes' place); made as views: {:.0} \
             typed, {:.0} unordered, {:.0} outside the fed heap",
            location(Way::Bytes),
            location(Way::Typed),
            location(Way::Unordered),
            location(Way::Outside),
        )
    }

    /// The diagnostics report's line.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn line(frames: f64) {
        static SEEN: Mutex<[u64; N]> = Mutex::new([0; N]);
        tracing::debug!(
            "  placed buffer views at the title's making per frame: {}",
            text(&SEEN, frames)
        );
    }

    /// Behind the report of the card's time (`VELO_CARD_TIMES`): the
    /// counts since the last report, `frames` being the frames of that time.
    pub(crate) fn report(frames: f64) {
        static SEEN: Mutex<[u64; N]> = Mutex::new([0; N]);
        tracing::info!(
            "placed buffer views at the title's making (VELO_CARD_TIMES), per frame over {frames:.0} frames: {}",
            text(&SEEN, frames)
        );
    }
}

/// Counts for the report (diagnostics builds; nothing otherwise).
#[derive(Clone, Copy)]
#[allow(dead_code)]
enum N {
    /// Kept views made: table entries' buffer views, their texture views,
    /// placed buffer views, placed texture views (kept by address); the
    /// title's null views.
    Made = 0,
    Nulls = 4,
    /// Not staged: no staging slot free; the view's making refused, by
    /// what it views ([`refused_kind`]).
    Direct = 5,
    Refused = 6,
    /// The record names no view (any more); a kept view of placed memory
    /// found at a use with a change having met it.
    Gone = 12,
    Stale = 13,
    /// Changes and releases told; views they cleared; views met by a
    /// change while they were made.
    Releases = 14,
    Cleared = 15,
    MetWhileMade = 16,
    /// Let go by the sweep: kept views of the table, of placed memory.
    LetGo = 17,
    LetGoPlaced = 18,
    /// Views of per-frame memory: made at the title's making, its record
    /// carrying the slot; found and made at a bind (none carried); sets
    /// begun.
    Carried = 19,
    FallbackFound = 20,
    FallbackMade = 21,
    Sets = 22,
    /// Placed buffer views made, by [`memory_class`]: kept, carried.
    PlacedClass = 23,
    CarriedClass = 26,
    /// What the changes told looked at: kept views of the table with a
    /// range, views of per-frame memory; changes outside the memory of
    /// every view of per-frame memory; views kept by address and entries
    /// of placed textures with a range; the size classes of the range
    /// indexes searched (a class none of
    /// whose blocks a change touches is not).
    Looked = 29,
    LookedFramed = 30,
    PastFrames = 31,
    LookedPlaced = 32,
    Searched = 33,
    /// Entries of [`PLACED_TABLE`]: given at a view's write, a write of a
    /// record that had one, ended at their texture's leaving; binds of a
    /// record whose entry had ended.
    Named = 34,
    NamedAgain = 35,
    NamedEnded = 36,
    NamedGone = 37,
    /// Of those given or written again: views of pieces of streamed
    /// buffers.
    NamedPieces = 38,
    /// Ended and waiting for the lists that may name them ([`retire`]):
    /// kept views, sets of views of per-frame memory.
    EndedViews = 39,
    EndedSets = 40,
    /// Views kept by address a change met at its event ([`changed`]): each
    /// moved [`MOVED`].
    MetPlaced = 41,
    /// Changes of mip handles, tracked separately from SEQ.
    MipChanges = 42,
    /// Contended entry lock fell back to a direct dynamic slot (`VELO_ENTRY_BUSY_DIRECT`).
    EntryBusy = 43,
    End = 44,
}

#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; N::End as usize] = [const { AtomicU64::new(0) }; N::End as usize];

fn count(n: impl Into<usize>) {
    count_n(n, 1);
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_n(n: impl Into<usize>, by: u64) {
    #[cfg(feature = "diagnostics")]
    COUNTS[n.into()].fetch_add(by, Relaxed);
}

impl From<N> for usize {
    fn from(n: N) -> usize {
        n as usize
    }
}

impl ops::Add<usize> for N {
    type Output = usize;
    fn add(self, number: usize) -> usize {
        self as usize + number
    }
}

/// The report's lines (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    host::shifts_line(frames);
    super::shapes_line(frames);
    super::records_line(frames);
    let c: Vec<u64> = COUNTS
        .iter()
        .map(|this_count| this_count.swap(0, Relaxed))
        .collect();
    let per = |number: usize| c[number] as f64 / frames;
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let changes = SEQ.load(Relaxed);
    let changes = changes - SEEN.swap(changes, Relaxed) + c[N::MipChanges as usize];
    let mut kept = 0;
    for page in TABLE.0.iter().filter_map(OnceLock::get) {
        kept += page
            .iter()
            .filter(|this_page| this_page.key.load(Relaxed) != 0)
            .count();
    }
    let mut kept_named = 0;
    for page in PLACED_TABLE.0.iter().filter_map(OnceLock::get) {
        kept_named += page
            .iter()
            .filter(|this_page| this_page.key.load(Relaxed) != 0)
            .count();
    }
    let named = NAMED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .map_or(0, |this_named| this_named.by_record.len());
    tracing::debug!(
        "  entries of views of placed memory whose end is told (placed textures, mip handles, pieces of streamed \
         buffers) per frame: {:.1} given at a view's write and {:.1} writes of a record that had one ({:.1} of both \
         views of pieces), {:.1} ended at the leaving of what they view, {:.1} binds of a record whose entry had \
         ended (named by its words); now {named} entries, {kept_named} with a kept view",
        per(N::Named.into()),
        per(N::NamedAgain.into()),
        per(N::NamedPieces.into()),
        per(N::NamedEnded.into()),
        per(N::NamedGone.into()),
    );
    // The views kept by address, by what they view and where: these are
    // the ones a bind still searches for ([`take_placed`]).
    {
        let mut views: Vec<(bool, bool, Option<u64>, [bool; 3])> = Vec::new();
        let mut in_pieces = 0u32;
        for shared in &SHARED {
            if let Some(shared) = shared
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
            {
                views.extend(shared.values().map(|k| {
                    let texture = host::is_texture_view(&k.view);
                    let unordered = matches!(k.view, View::Placed(true, ..));
                    let duplicate = k.target.resolved().map(|(duplicate, ..)| {
                        [duplicate.window(), duplicate.owned(), duplicate.fed()]
                    });
                    (
                        texture,
                        unordered,
                        k.range.map(|this_range| this_range.0),
                        duplicate.unwrap_or([false; 3]),
                    )
                }));
            }
        }
        let [
            mut textures,
            mut unordered,
            mut in_buffer,
            mut window,
            mut owned,
            mut fed,
            mut unresolved,
        ] = [0u32; 7];
        for (texture, is_unordered, location, [is_window, is_owned, is_fed]) in &views {
            textures += u32::from(*texture);
            unordered += u32::from(*is_unordered);
            in_buffer += u32::from(
                location.is_some_and(|location| crate::shadow::extent(location).is_some()),
            );
            in_pieces += u32::from(location.is_some_and(|location| pieces::holds(location, 1)));
            window += u32::from(*is_window);
            owned += u32::from(*is_owned);
            fed += u32::from(*is_fed);
            unresolved += u32::from(!(*is_window || *is_owned || *is_fed) && !*texture);
        }
        tracing::debug!(
            "  views kept by address now (a bind searches for each): {} in all, {textures} of textures, {unordered} \
             unordered; {in_buffer} begin inside a title buffer registered at its address, {in_pieces} in the range of \
             the streamed buffers' pieces; by their host copy: \
             {window} a window of memory outside buffers, {owned} a buffer the GPU owns, {fed} the fed heap's, \
             {unresolved} of buffers with another copy or none resolved",
            views.len()
        );
    }
    let ranged = RANGED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .map_or(0, Ranged::len);
    let ranged_placed = RANGED_PLACED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .map_or(0, Ranged::len);
    let placed: usize = SHARED
        .iter()
        .map(|this_shared| {
            this_shared
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
                .map_or(0, HashMap::len)
        })
        .sum();
    let (taken, back, slots) = heap().map_or((0, 0, 0), |value| {
        (
            value.next.load(Relaxed),
            value
                .free
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .len(),
            value.slots,
        )
    });
    let refused: u64 = c[N::Refused as usize..N::Refused as usize + 6].iter().sum();
    tracing::debug!(
        "  staged views per frame: {:.0} kept views made (table entries' buffer views {:.0} and texture views {:.0}, \
         placed buffer views {:.0} and placed texture views {:.0} kept by address, the title's null views {:.0}), {:.0} \
         made at a single slot (no staging slot), {:.0} refused by their making (shader views of textures {:.0} and of \
         buffers {:.0}, unordered views of textures {:.0} and of buffers {:.0}, placed buffer views {:.0}, placed \
         texture views {:.0}), {:.0} records naming no view; {:.1} changes and {:.1} releases of resources with views \
         told ({:.1} of the changes outside the memory of all views of per-frame memory; the changes searched {:.1} size \
         classes of the kept views' ranges and looked at {:.1} \
         kept views of table entries, {:.1} kept by address and {:.1} views of per-frame memory), {:.1} staged views \
         they cleared at the event and {:.1} kept by address they met at the event, {:.1} met by one while made, {:.1} \
         kept by address found met at a use; let go {:.1} \
         kept views of table entries and {:.1} kept by address (idle {IDLE_FRAMES} frames, or cleared); now {kept} kept \
         views of table entries ({ranged} with a range), {placed} kept by address ({ranged_placed} with a range), {taken} of \
         {slots} staging slots handed out ({back} given back)",
        per(N::Made + 0)
            + per(N::Made + 1)
            + per(N::Made + 2)
            + per(N::Made + 3)
            + per(N::Nulls.into()),
        per(N::Made + 0),
        per(N::Made + 1),
        per(N::Made + 2),
        per(N::Made + 3),
        per(N::Nulls.into()),
        per(N::Direct.into()),
        refused as f64 / frames,
        per(N::Refused + 0),
        per(N::Refused + 1),
        per(N::Refused + 2),
        per(N::Refused + 3),
        per(N::Refused + 4),
        per(N::Refused + 5),
        per(N::Gone.into()),
        changes as f64 / frames,
        per(N::Releases.into()),
        per(N::PastFrames.into()),
        per(N::Searched.into()),
        per(N::Looked.into()),
        per(N::LookedPlaced.into()),
        per(N::LookedFramed.into()),
        per(N::Cleared.into()),
        per(N::MetPlaced.into()),
        per(N::MetWhileMade.into()),
        per(N::Stale.into()),
        per(N::LetGo.into()),
        per(N::LetGoPlaced.into()),
    );
    let [alive, _, given_back, given] = SETS.each_ref().map(|item| item.load(Relaxed));
    let held: usize = {
        let open: Vec<Arc<FrameSet>> = OPEN_SETS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        open.iter().map(|set| set.len()).sum()
    };
    tracing::debug!(
        "  views of per-frame memory per frame (placed buffer views in the title's graphics heap, in a slot of a \
         thread's set for the frame): {:.0} made at the title's making of the view, its record carrying the slot (in \
         the transient pool {:.0}, elsewhere in the graphics heap {:.0}); {:.0} made at a bind (no slot carried, or one \
         a change met) and {:.0} found again so; placed buffer views kept by address, by where their memory lies: \
         transient pool {:.0}, elsewhere in the graphics heap {:.0}, anywhere else {:.0}; {:.1} sets begun; now \
         {alive} sets not ended with {held} slots; since the start {given_back} sets given back with {given} slots",
        per(N::Carried.into()),
        per(N::CarriedClass + 0),
        per(N::CarriedClass + 1),
        per(N::FallbackMade.into()),
        per(N::FallbackFound.into()),
        per(N::PlacedClass + 0),
        per(N::PlacedClass + 1),
        per(N::PlacedClass + 2),
        per(N::Sets.into()),
    );
    let (waiting, live, oldest, serial) = {
        let order = ORDER.lock().unwrap_or_else(|error| error.into_inner());
        (
            order.ended.len(),
            order.live.len(),
            order.live.first().copied(),
            order.serial,
        )
    };
    let oldest = oldest.map_or_else(
        || "none".to_owned(),
        |first| format!("made live {} lists ago", serial - first),
    );
    static SERIAL_SEEN: AtomicU64 = AtomicU64::new(0);
    let made_live = serial - SERIAL_SEEN.swap(serial, Relaxed);
    tracing::debug!(
        "  the order of lists (staged views are given back only when no list that may name them is live) per frame: \
         {:.0} lists made live, {:.0} kept views and {:.1} sets of views of per-frame memory ended; now {waiting} \
         wait, {live} lists are live, the oldest {oldest}",
        made_live as f64 / frames,
        per(N::EndedViews.into()),
        per(N::EndedSets.into()),
    );
    ways::line(frames);
}

/// Install just the published key and its range in an isolated test process.
#[cfg(test)]
pub(crate) fn test_placed_record(address: u64) -> Record {
    let mut record = Record {
        i: 1,
        generation: PLACED << KIND_SHIFT,
        carried: [0; 5],
    };
    let (i, generation) = named(u64::from(record.generation) << 32 | 1, address).unwrap();
    record.carried = entry_words(&record, i, generation);
    let lookup_key = u64::from(generation | TEXTURE) << 32 | 7;
    let mut ranged = RANGED_ENTRIES.lock().unwrap();
    ranged
        .get_or_insert_with(Ranged::default)
        .insert(i, generation, address, address + 1);
    PLACED_TABLE
        .entry(i)
        .unwrap()
        .key
        .store(lookup_key, Release);
    record
}

#[cfg(test)]
mod mip_change_tests {
    use super::*;

    #[test]
    fn texture_trimmed_clears_placed_entry_without_bumping_seq_or_buffer_seq() {
        let address = 0x0000_6666_0080_0000u64;
        let rec = test_placed_record(address);
        let index = rec.carried[0];
        let record = PLACED_TABLE.made(index).expect("installed placed entry");
        assert_ne!(
            record.key.load(Acquire),
            0,
            "placed entry must be live before trim"
        );

        let sequence_before = seq();
        let bseq_before = buffer_seq();
        texture_trimmed(address, address + 1);

        assert_eq!(
            record.key.load(Acquire),
            0,
            "texture_trimmed must clear overlapping placed view"
        );
        assert_eq!(
            seq(),
            sequence_before,
            "texture_trimmed must NOT bump global SEQ"
        );
        assert_eq!(
            buffer_seq(),
            bseq_before,
            "texture_trimmed must NOT bump BUFFER_SEQ"
        );
    }

    #[test]
    fn batched_mip_index_matches_point_changes_for_sparse_and_reused_handles() {
        let base = crate::mips::HANDLE | (1 << 24);
        let next_generation = base + (1 << 24);
        let mut index = Ranged::<u32, u32>::default();
        index.insert(1, 1, 0x1000, 0x2000);
        index.insert(2, 2, base, base + 1);
        index.insert(3, 3, base, base + 1);
        index.insert(4, 4, base + 1, base + 2);
        index.insert(5, 5, next_generation, next_generation + 1);
        index.insert(6, 6, base, base + 1);
        index.insert(6, 7, base + 7, base + 8);
        index.remove(2);
        let handles = [next_generation, base + 6, base];
        let mut expected = Vec::new();
        for raw_handle in handles {
            index.meeting(raw_handle, raw_handle + 1, |identifier, &generation| {
                expected.push((identifier, generation))
            });
        }
        let mut actual = Vec::new();
        index.meeting_mips(&handles, |identifier, &generation| {
            actual.push((identifier, generation))
        });
        assert_eq!(actual, expected);
        assert_eq!(actual, [(5, 5), (3, 3)]);
    }

    #[test]
    fn mip_exchange_catches_concurrent_making_without_flushing_buffer_history() {
        let raw_handle = crate::mips::HANDLE | (1 << 24) | 37;
        let timestamp = seq();
        let earlier = mip_version(raw_handle).load(SeqCst);
        let neighbor = mip_version(raw_handle + 1).load(SeqCst);
        mips_changed(&[raw_handle]);
        assert_eq!(seq(), timestamp);
        assert!(met_while_made(
            (raw_handle, raw_handle + 1),
            timestamp,
            earlier
        ));
        assert!(!met_while_made(
            (raw_handle + 1, raw_handle + 2),
            timestamp,
            neighbor
        ));
        let later = mip_version(raw_handle).load(SeqCst);
        assert!(!met_while_made(
            (raw_handle, raw_handle + 1),
            timestamp,
            later
        ));
    }

    #[test]
    fn placed_mip_fill_ends_its_views_without_moving_the_shared_history() {
        const CHILD: &str = "VELO_TEST_PLACED_MIP_FILL_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "descriptor::stage::mip_change_tests::placed_mip_fill_ends_its_views_without_moving_the_shared_history"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let memory = vec![0u32; 16384];
        let location = memory.as_ptr() as u64;
        let record = test_placed_record(location);
        assert!(quick(&record).is_some());
        let timestamp = seq();
        let buffer = BUFFER_SEQ.load(SeqCst);
        let ring = BUFFER_RING.seq();
        let moved_before = moved();
        let making = making_version(location).load(SeqCst);
        placed_mip_changed(location);
        assert!(quick(&record).is_none());
        assert!(moved() > moved_before);
        assert_eq!(seq(), timestamp);
        assert_eq!(BUFFER_SEQ.load(SeqCst), buffer);
        assert_eq!(BUFFER_RING.seq(), ring);
        assert_eq!(changes_in(timestamp, seq()), Some(Vec::new()));
        assert!(!met_since(timestamp, (location, location + 1)));
        assert!(met_while_made((location, location + 1), timestamp, making));
        assert!(!met_while_made(
            (location, location + 1),
            timestamp,
            making_version(location).load(SeqCst)
        ));
        placed_texture_changed(location);
        assert!(seq() > timestamp);
        assert!(met_since(timestamp, (location, location + 1)));
    }
}

#[cfg(test)]
#[test]
fn v2_fast_texture_point_events_do_not_bump_buffer_seq() {
    let address = 0xFA00_0000_0000_0100;
    let earlier = seq();
    let ring_before = BUFFER_RING.seq();
    for _ in 0..100 {
        placed_texture_changed(address);
    }
    let after_points = seq();
    assert!(after_points >= earlier + 100);
    let everything =
        changes_in(earlier, after_points).expect("point events in the all-changes history");
    assert_eq!(
        everything
            .iter()
            .filter(|&&event| event == (address, address + 1))
            .count(),
        100
    );
    assert!(!buffer_met_since(ring_before, (address, address + 1)));

    // A real backing change can also be a single byte.
    let ring_after_points = BUFFER_RING.seq();
    let buffer_after_points = BUFFER_SEQ.load(SeqCst);
    changed(address, address + 1);
    assert!(seq() > after_points);
    assert!(BUFFER_SEQ.load(SeqCst) > buffer_after_points);
    assert!(met_since(after_points, (address, address + 1)));
    if v2_fast::env_enabled() {
        assert!(buffer_met_since(ring_after_points, (address, address + 1)));
    }
}

#[cfg(test)]
mod key_hasher_tests {
    use super::KeyHasher;
    use std::hash::Hasher;

    fn hash_bytes(raw_bytes: &[u8]) -> u64 {
        let mut key_hasher = KeyHasher::default();
        key_hasher.write(raw_bytes);
        key_hasher.finish()
    }

    #[test]
    fn chunked_write_distinguishes_lengths_and_payloads() {
        let samples: &[&[u8]] = &[
            b"",
            b"\0",
            b"\0\0",
            b"\0\0\0\0\0\0\0",
            b"\0\0\0\0\0\0\0\x01",
            b"\0\0\0\0\0\0\0\0",
            b"\0\0\0\0\0\0\0\0\0",
            b"velo-key",
            b"velo-key-extended-15",
            b"0123456789abcdef0123456789abcdef",
        ];
        for (index, sample) in samples.iter().enumerate() {
            for item in &samples[index + 1..] {
                assert_ne!(
                    hash_bytes(sample),
                    hash_bytes(item),
                    "collision between {sample:?} and {item:?}"
                );
            }
        }
    }
}

#[cfg(test)]
mod entry_busy_direct_tests {
    use super::*;

    #[test]
    fn a_poisoned_entry_lock_is_taken() {
        let e = Entry::default();
        assert!(
            std::panic::catch_unwind(|| {
                let _held = e.kept.lock().unwrap();
                panic!("maker unwound");
            })
            .is_err()
        );
        assert!(matches!(entry_turn(&e, 1, None), EntryTurn::Held(_)));
    }

    #[test]
    fn busy_entry_routes_direct_other_and_gone() {
        assert!(matches!(
            busy_entry(Some(View::Shader(7, None))),
            Got::Direct(View::Shader(7, None))
        ));
        assert!(matches!(
            busy_entry(Some(View::Constant(1, 2))),
            Got::Other(View::Constant(1, 2))
        ));
        assert!(matches!(busy_entry(None), Got::Gone));
    }

    #[test]
    fn busy_entry_spin_falls_back_when_maker_holds_lock() {
        let record = Entry::default();
        let _held = record.kept.lock().unwrap();
        let turn = entry_turn(&record, 1, None);
        assert!(matches!(turn, EntryTurn::Busy));
    }

    #[test]
    fn forgot_advances_entry_generation_for_stale_release_detection() {
        let [i, generation] = crate::descriptor::words_for(&View::Shader(987654, None));
        let entry_result = TABLE.entry(i).unwrap();
        assert_eq!(entry_result.generation.load(Acquire), 0);
        crate::descriptor::forget(987654);
        let expected = ((generation + 1) & super::super::GENERATIONS).max(1);
        assert_eq!(entry_result.generation.load(Acquire), expected);
        assert!(matches!(take_kept(i, generation), Got::Gone));
    }
}
