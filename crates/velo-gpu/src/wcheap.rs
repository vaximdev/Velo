//! The title's write-combined heap: a buffer there is final from the end
//! of a write of the title's to the next one. The mechanism is
//! `crate::finals` (class [`Class::WcHeap`]); this module holds what the
//! title's calls say.
//!
//! **What the title says.** A buffer
//! lies in the heap when its creator's cpu_kind (mem_flags & 3) is 0 or 1
//! and `gbuf_create_resource` (0x14006DC20) allocated its memory
//! (`xmem_alloc_gpu_memory` 0x142474690 -> `xmem_alloc_from_wc_heap`;
//! mem_flags bit 2 says so). Every CPU write to such a buffer the analysis
//! found is inside a window that ends at `tex_unlock` (0x144E8ABE0): a
//! `gbuf_ring_lock_write` (0x145121550) or a `tex_lock` (0x145121690)
//! window, or the initial-data copy inside `gbuf_create_resource`. The
//! unlock carries the whole locked range (the lock's pointer and size, the
//! whole buffer); its written range is never set. A buffer's memory goes
//! back to the heap through `gbuf_release_parts` (0x144FAFE10), which names
//! it.
//!
//! **What is done with it.** The front end detours those functions
//! (`velo_game::hooks`, per build). A write lock opened over the heap
//! ends what is final there and is noted open ([`locked`]); its unlock
//! ([`unlocking`]) makes the locked part of the buffer final with a new
//! generation, if the lock was seen open, it was a write lock (mode 2)
//! and this was its last opener. A creation with initial data makes the
//! buffer final ([`created`]); one without, and a release ([`released`]),
//! end what is final there. Only
//! ranges in the heap's reservation (`crate::regions::in_wc_heap`) are
//! touched; ranges that never had an event are as before.
//!
//! Diagnostics builds count the events and classify the heap's refreshes
//! in the frame lines ([`report`]); `VELO_WCHEAP_FINAL_CHECK=1` checks
//! that a final range's bytes do not change (`crate::finals`).
//!
//! **Buffers the GPU writes** (with the hooks above). A buffer
//! `gbuf_create_resource` allocates in the heap with the unordered-access
//! bind (0x80) or a copy-destination bind (0x104, 0x108), that is not a
//! readback ring (bit 2 of the GPU's kind, `(mem_flags >> 3) & 2`) and not
//! a ring member (made inside `gbuf_ring_fill` 0x1424959D0, through which
//! every buffer ring makes its members, whatever their bind), is the GPU's
//! from its creation to its release, as the alias pool is
//! (`crate::regions::take`): its host copy is a buffer in the card's memory
//! that nothing refreshes, snapshots, compares or writes back. So are the
//! members with that bind of the rings made inside three functions
//! ([`taken_rings_making`]):
//! the shallow-water simulation's two rings (`sub_145D158A0`), which no CPU
//! code writes or locks after their creation; the ray-tracing scene
//! objects' instance rings (`gbuf_rtobj_create_instance_rings_q`); and the
//! rings of `gbuf_ring_create_rw_uav3_q`, ring 14AB1A5A8+0x10 and the
//! per-view record writer's ring. The CPU writes the last three under the
//! ring lock and unlocks before the work that reads them is recorded,
//! shaders rewrite them in place and later shaders read them, and no CPU
//! code reads them. The members of the rings made inside
//! [`object_rings_making`]'s functions (the rec64 ring,
//! `gbuf_rec64_ring_create`: bind 0x108, written whole by the CPU under the
//! ring lock, only read by the GPU) are buffer objects of `crate::bufobj`'s
//! class, their copy-destination bind notwithstanding. Every other ring
//! member is not taken. A buffer is taken
//! where the layer registers its resource, inside the title's creation
//! ([`creating`] at its entry, [`taking`] from `crate::shadow::register`),
//! so no copy or view of it is made before. Its initial data, and the whole
//! buffer at the close of each write lock on it ([`unlocking`]), go up from
//! title memory to the copy ahead of the next submission
//! (`crate::shadow::owned_sends`). Its release ([`released`]) gives the
//! range back and lets the copy go.
//!
//! The registry of the heap's buffers (bind, initial data, write locks,
//! ring membership, creation chain: [`registry`]) is kept in diagnostics
//! builds (`crate::askwhy` reads it). In diagnostics builds the taken ring
//! members' title bytes are hashed at their creation and at
//! each write lock's close and again each frame where no lock is open
//! ([`check`]): a difference is a CPU write with no event.

use crate::bufobj;
use crate::bufobj::Heap;
use crate::bufobj::Leave;
use crate::bufobj::Object;
use crate::copyback::readbacks;
use crate::finals;
use crate::regions;
use crate::shadow;
use crate::uma_harvest;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};

use crate::finals::{Class, Ended};

/// What the title's creation of a buffer under way on this thread says
/// ([`creating`]), and what was taken inside it.
#[derive(Clone, Copy)]
struct Creating {
    bind: u16,
    mem_flags: u16,
    /// The creation allocates the memory (from the heap for cpu_kind 0/1).
    allocates: bool,
    initial_data: bool,
    /// Inside `gbuf_ring_fill`: a ring member.
    ring: bool,
    /// Inside the creation of rings whose members are taken
    /// ([`taken_rings_making`]).
    taken_ring: bool,
    /// Inside the creation of rings whose members are buffer objects
    /// ([`object_rings_making`]).
    object_ring: bool,
    /// The resource the layer registered inside it: (start, bytes), and
    /// whether it was taken.
    registered: Option<(usize, usize, bool)>,
    /// Taken as a readback object (`crate::copyback::readbacks`).
    readback: bool,
    /// The class's rule for it (`crate::bufobj`), once its memory is
    /// known (the heap, or why it is left out).
    decided: Option<Result<Heap, crate::bufobj::Out>>,
}

thread_local! {
    static CREATING: Cell<Option<Creating>> = const { Cell::new(None) };
    /// The buffer object of `crate::bufobj` the layer registered inside the
    /// creation under way on this thread.
    static OBJECT: std::cell::RefCell<Option<std::sync::Arc<crate::bufobj::Object>>> =
        const { std::cell::RefCell::new(None) };
    /// `gbuf_ring_fill` calls open on this thread.
    static RING_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// Calls open on this thread of the functions that make the rings whose
    /// members are taken.
    static TAKEN_RING_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// Calls open on this thread of the functions that make the rings whose
    /// members are buffer objects.
    static OBJECT_RING_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// `gbuf_ring_fill` begins (`entering`) or ends on this thread: the buffers
/// made between are ring members.
pub fn ring_filling(entering: bool) {
    RING_DEPTH.with(|d| {
        d.set(if entering {
            d.get() + 1
        } else {
            d.get().saturating_sub(1)
        })
    });
}

/// Diagnostics: the creation under way on this thread, as [`creating`]
/// read it: bind flags, mem_flags, a ring member.
#[cfg(feature = "diagnostics")]
pub(crate) fn creation_under_way() -> Option<(u16, u16, bool)> {
    CREATING
        .with(Cell::get)
        .map(|item| (item.bind, item.mem_flags, item.ring))
}

pub(crate) fn creation_tag() -> u32 {
    CREATING.with(Cell::get).map_or(0, |value| {
        u32::from(value.bind) << 16 | u32::from(value.mem_flags)
    })
}

/// A function that makes rings whose members are taken (the shallow-water
/// rings, the ray-tracing instance rings, the rings of
/// `gbuf_ring_create_rw_uav3_q`) begins (`entering`) or ends on
/// this thread: the ring members with a GPU-write bind made between are
/// taken as the GPU's.
pub fn taken_rings_making(entering: bool) {
    TAKEN_RING_DEPTH.with(|d| {
        d.set(if entering {
            d.get() + 1
        } else {
            d.get().saturating_sub(1)
        })
    });
}

/// A function that makes rings whose members are buffer objects of
/// `crate::bufobj`'s class despite their copy-destination bind (the rec64
/// ring) begins (`entering`) or ends on this thread: the ring members made
/// between are in the class if its other rules hold. The title's code
/// gives no member of such a ring to a copy or an unordered view; were one
/// to write it, the object leaves the class as any other does
/// (`crate::bufobj::Leave`).
pub fn object_rings_making(entering: bool) {
    OBJECT_RING_DEPTH.with(|d| {
        d.set(if entering {
            d.get() + 1
        } else {
            d.get().saturating_sub(1)
        })
    });
}

/// The bind flags the take is for: unordered access, or a copy destination.
fn take_bind(bind: u16) -> bool {
    bind & 0x80 != 0 || bind == 0x104 || bind == 0x108
}

/// The bind the class's rule (`crate::bufobj::decide`) is asked with for
/// the creation `c`: a member of a ring made inside
/// [`object_rings_making`]'s functions is asked without its
/// copy-destination bit (0x100), which no GPU write of the title's uses on
/// it.
fn class_bind(creating: &Creating) -> u16 {
    if creating.object_ring && creating.bind & 0x80 == 0 {
        creating.bind & !0x100
    } else {
        creating.bind
    }
}

/// `gbuf_create_resource` is about to run for a buffer with these bind
/// flags and mem_flags; `allocates`: its init has no memory, so it
/// allocates; `initial_data`: it copies initial data in.
pub fn creating(bind: u16, memory_flags: u16, allocates: bool, initial_data: bool) {
    let ring = RING_DEPTH.with(Cell::get) > 0;
    let taken_ring = ring && TAKEN_RING_DEPTH.with(Cell::get) > 0;
    let object_ring = ring && OBJECT_RING_DEPTH.with(Cell::get) > 0;
    CREATING.with(|c| {
        c.set(Some(Creating {
            bind,
            mem_flags: memory_flags,
            allocates,
            initial_data,
            ring,
            taken_ring,
            object_ring,
            registered: None,
            readback: false,
            decided: None,
        }))
    });
    OBJECT.with(|o| o.borrow_mut().take());
}

/// Why a candidate of the creation under way is not taken (diagnostics).
#[derive(Clone, Copy)]
#[repr(u8)]
enum Left {
    /// A ring member of a ring whose members are not taken.
    Ring,
    /// A readback ring.
    Readback,
    /// Its range is the GPU's in part already.
    Overlap,
}

#[cfg(feature = "diagnostics")]
const LEFTS: usize = 3;

/// The layer registers a buffer resource over `[start, start + len)`
/// (`crate::shadow::register`): if it is the buffer the title is creating
/// on this thread and the take's rule holds, the range is the GPU's from
/// now on (taken, with whether it has initial data); else, with the
/// class's rule of `crate::bufobj` holding, it is that object's
/// registration.
pub(crate) fn registering(begin: usize, length: usize) -> crate::shadow::Registered {
    use crate::shadow::Registered;
    let Some(mut c) = CREATING.with(Cell::get) else {
        return Registered::Mirrored;
    };
    if c.registered.is_some() {
        return Registered::Mirrored;
    }
    let owning = (c.allocates && length > 0).then(|| {
        let owning = ownership();
        clear_stale_takes(begin, length, c.bind, None, &owning);
        owning
    });
    // A readback object (`crate::copyback::readbacks`), in either heap: the
    // readback mark and a GPU-write bind, memory the creation allocated.
    // The GPU's from now on; title memory gets what the lists declare
    // written, copied back behind their submissions. Its title bytes go up
    // once when its copy is made.
    if c.allocates
        && c.bind & 0x80 != 0
        && (c.mem_flags >> 3) & 2 != 0
        && c.mem_flags & 0x1F80 != 0x980
        && length > 0
    {
        let coherent = regions::in_coherent(begin, length);
        if (coherent || regions::in_wc_heap(begin, length)) && regions::take(begin, length) {
            drop(owning);
            c.registered = Some((begin, length, true));
            c.readback = true;
            c.decided = Some(Err(crate::bufobj::Out::ReadbackObject));
            CREATING.with(|cell| cell.set(Some(c)));
            readbacks::created(begin, length, coherent);
            return Registered::Taken(true);
        }
    }
    let option = c.allocates
        && take_bind(class_bind(&c))
        && c.mem_flags & 3 <= 1
        && c.mem_flags & 0x1F80 != 0x980
        && regions::in_wc_heap(begin, length);
    let left = if !option {
        None
    } else if c.ring && !c.taken_ring {
        Some(Left::Ring)
    } else if (c.mem_flags >> 3) & 2 != 0 {
        Some(Left::Readback)
    } else if !regions::take(begin, length) {
        Some(Left::Overlap)
    } else {
        None
    };
    drop(owning);
    let claimed = option && left.is_none();
    c.registered = Some((begin, length, claimed));
    // A buffer object of `crate::bufobj` (the API's creation is its
    // registration). A taken buffer is left out of that class for its
    // GPU-write bind.
    let object = if claimed {
        c.decided = Some(Err(crate::bufobj::Out::GpuWrite));
        None
    } else if c.allocates && length > 0 && c.mem_flags & 0x1F80 != 0x980 {
        let decided = bufobj::decide(class_bind(&c), c.mem_flags, begin, length);
        c.decided = Some(decided);
        decided.ok().map(|heap| {
            Object::new(
                begin,
                length,
                c.bind,
                c.mem_flags,
                heap,
                true,
                false,
                c.ring,
                c.initial_data,
            )
        })
    } else {
        None
    };
    CREATING.with(|cell| cell.set(Some(c)));
    #[cfg(feature = "diagnostics")]
    if let Some(reason) = left {
        counts::add(counts::LEFT + reason as usize, 1);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = left;
    if let Some(object) = object {
        OBJECT.with(|o| *o.borrow_mut() = Some(object.clone()));
        return Registered::Uploaded(object);
    }
    if claimed {
        Registered::Taken(c.initial_data)
    } else {
        Registered::Mirrored
    }
}

/// At the return of a creation that allocated `resource`'s memory: the
/// object of `crate::bufobj`'s class, if the creation made one,
/// goes into its registry at the start its registration gave (registered
/// now, with count x stride, if no resource of the API was), and objects
/// still registered over its memory whose release was not seen are let
/// go. Whether it is of the class and at the buffer's memory.
fn object_created(resource: &Resource) -> bool {
    let Some(mut c) = CREATING.with(Cell::get) else {
        return false;
    };
    let object = match OBJECT.with(|o| o.borrow_mut().take()) {
        Some(object) => {
            if object.start != resource.memory {
                static SAID: Once = Once::new();
                SAID.call_once(|| {
                    tracing::warn!(
                        registered = format_args!("{:#x}", object.start),
                        memory = format_args!("{:#x}", resource.memory),
                        "buffer objects: the resource registered inside a creation is not at the buffer's memory (said once)"
                    );
                });
            }
            Some(object)
        }
        None if c.registered.is_none()
            && resource.memory != 0
            && resource.len > 0
            && !resource.texture() =>
        {
            let decided =
                bufobj::decide(class_bind(&c), c.mem_flags, resource.memory, resource.len);
            c.decided = Some(decided);
            CREATING.with(|cell| cell.set(Some(c)));
            decided.ok().map(|heap| {
                let object = Object::new(
                    resource.memory,
                    resource.len,
                    c.bind,
                    c.mem_flags,
                    heap,
                    false,
                    false,
                    c.ring,
                    c.initial_data,
                );
                shadow::register_object(object.clone());
                object
            })
        }
        None => None,
    };
    // Diagnostics: the creation, with what became of it.
    #[cfg(feature = "diagnostics")]
    if regions::in_wc_heap(resource.memory, 0) || regions::in_coherent(resource.memory, 0) {
        use crate::bufobj::seen::Verdict;
        let verdict = match c.decided {
            Some(Ok(heap)) => Verdict::Registered(heap),
            Some(Err(reason)) => Verdict::Out(reason),
            None if resource.texture() => Verdict::Texture,
            None => Verdict::Undecided,
        };
        crate::bufobj::seen::seen(
            resource.memory,
            resource.len,
            false,
            verdict,
            object.as_deref(),
        );
    }
    let stale = match &object {
        Some(object) => bufobj::created(object),
        None => bufobj::allocated_over(resource.memory, resource.len),
    };
    for missing in stale {
        shadow::let_go_object(&missing);
    }
    object.is_some_and(|this_object| this_object.start == resource.memory)
}

/// `gbuf_create_resource` returned (`ok`: it succeeded) on this thread: a
/// take inside a creation that failed is given back.
pub fn create_ended(succeeded: bool) {
    // An object registered inside a creation that failed: its resource's
    // release takes its entry out.
    OBJECT.with(|o| o.borrow_mut().take());
    let Some(c) = CREATING.with(Cell::take) else {
        return;
    };
    if succeeded && let Some(Err(reason)) = c.decided {
        bufobj::left_out(reason);
    }
    if let Some((begin, length, true)) = c.registered {
        if c.readback {
            // Counted as readback objects, not as taken buffers.
            if !succeeded {
                readbacks::released(begin);
                regions::untake(begin);
                shadow::let_go_taken(begin as u64);
            }
            let _ = length;
        } else if succeeded {
            #[cfg(feature = "diagnostics")]
            {
                let class = usize::from(c.bind & 0x80 == 0) * 2 + usize::from(c.initial_data);
                counts::add(counts::TAKEN + class, 1);
                counts::add(counts::TAKEN_BYTES + class, length as u64);
                if c.ring {
                    TAKEN_RINGS.fetch_add(1, Relaxed);
                    TAKEN_RING_BYTES.fetch_add(length as u64, Relaxed);
                }
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = length;
        } else {
            regions::untake(begin);
            shadow::let_go_taken(begin as u64);
            #[cfg(feature = "diagnostics")]
            counts::add(counts::FAILED, 1);
        }
    } else if succeeded
        && c.registered.is_none()
        && c.allocates
        && take_bind(class_bind(&c))
        && c.mem_flags & 3 <= 1
    {
        // A candidate the layer registered no resource for.
        #[cfg(feature = "diagnostics")]
        counts::add(counts::UNREGISTERED, 1);
    }
}

/// `gbuf_create_resource` returned true for `resource` without allocating:
/// its memory is the caller's (the init's memory field). With the memory
/// starting in one of the two heaps, it is a candidate of `crate::bufobj`'s
/// class by the same rule as one that allocated
/// ([`crate::bufobj::decide`]: no GPU-write bind, no readback mark, all of it
/// in one heap), and two more: no resource of the API was registered
/// inside the creation (it stays a mirrored buffer, as before), and no
/// registered buffer or object holds a byte of it (an alias over a live
/// owner, whose events say when the bytes change; nothing is let go). In
/// the class it is registered at the return with count x stride, and its
/// release is seen at `gbuf_release` ([`buffer_releasing`]).
pub fn created_borrowed(resource: Resource) {
    use crate::bufobj::Out;
    if !BORROWED_RELEASES.load(Relaxed)
        || resource.memory == 0
        || resource.len == 0
        || resource.texture()
    {
        return;
    }
    let (begin, length) = (resource.memory, resource.len);
    if !regions::in_wc_heap(begin, 0) && !regions::in_coherent(begin, 0) {
        return;
    }
    let Some(c) = CREATING.with(Cell::get) else {
        return;
    };
    let decided = if c.registered.is_some() {
        Err(Out::Api)
    } else {
        bufobj::decide(class_bind(&c), c.mem_flags, begin, length).and_then(|heap| {
            if shadow::meets_registered(begin, length) || bufobj::meets(begin, length) {
                Err(Out::Over)
            } else {
                Ok(heap)
            }
        })
    };
    let object = decided.ok().map(|heap| {
        Object::new(
            begin,
            length,
            c.bind,
            c.mem_flags,
            heap,
            false,
            true,
            c.ring,
            c.initial_data,
        )
    });
    let decided = match &object {
        Some(object) if bufobj::created_borrowed(object) => {
            shadow::register_object(object.clone());
            decided
        }
        Some(_) => Err(Out::Over),
        None => decided,
    };
    if let Err(reason) = decided {
        bufobj::borrowed_out(reason);
    }
    #[cfg(feature = "diagnostics")]
    {
        use crate::bufobj::seen::Verdict;
        let verdict = match decided {
            Ok(heap) => Verdict::Registered(heap),
            Err(reason) => Verdict::Out(reason),
        };
        crate::bufobj::seen::seen(
            begin,
            length,
            true,
            verdict,
            object.as_deref().filter(|_| decided.is_ok()),
        );
    }
}

/// Whether the releases of buffers on borrowed memory are seen
/// ([`buffer_releasing`]): without them none is registered.
static BORROWED_RELEASES: AtomicBool = AtomicBool::new(false);

/// The hook that tells [`buffer_releasing`] is placed.
pub fn borrowed_releases_seen() {
    BORROWED_RELEASES.store(true, Relaxed);
}

/// `gbuf_release(buffer)` is about to run for `resource`: if its memory is
/// borrowed (the creation did not allocate it, so `gbuf_release_parts`
/// is not told it), the object of `crate::bufobj` on it, if any, goes.
pub fn buffer_releasing(resource: Resource) {
    if resource.memory == 0 || resource.mem_flags & 4 != 0 {
        return;
    }
    if let Some(object) = bufobj::released_borrowed(resource.memory) {
        shadow::let_go_object(&object);
    }
    #[cfg(feature = "diagnostics")]
    crate::bufobj::seen::gone(resource.memory, true);
}

/// Where the title keeps what the ring functions read of the calling
/// thread, and nothing else: read by the open-lock diagnostic of the two
/// rings locked across the render frame (`crate::bufobj`, diagnostics).
#[derive(Clone, Copy, Debug)]
pub struct RingWatch {
    /// The slot of the thread's TLS array holding the title's static TLS
    /// block (`velo_loader::title_tls_index`).
    pub tls_index: Option<u32>,
    /// The thread's flags byte in that block (+0x12D8) and the bits the
    /// ring functions test (6: the snapshot count, else the live one).
    pub flags_at: usize,
    pub flags_mask: u8,
    /// The live game tick count (a dword), and the pointer to the snapshot
    /// count, as addresses.
    pub live_counter: usize,
    pub snapshot_counter: usize,
}

/// The open-lock diagnostic's thread state is read as `watch` says (once,
/// before the title runs).
pub fn watch_rings(watch: RingWatch) {
    #[cfg(feature = "diagnostics")]
    crate::bufobj::rings::watch(watch);
    #[cfg(not(feature = "diagnostics"))]
    let _ = watch;
}

/// `gbuf_ring_lock_write` returned true on one of the two watched rings
/// (its global at image offset `name`, the ring object `ring`): `member`
/// the index of the member locked, if it is one of the `count` members
/// whose memory is `members`, and the ring's counter (ring+0x20) after the
/// lock. Diagnostics.
pub fn watched_ring_locked(
    name: usize,
    ring: usize,
    member: Option<u8>,
    members: [usize; 3],
    total: u8,
    counter: u64,
) {
    #[cfg(feature = "diagnostics")]
    crate::bufobj::rings::opened(name, ring, member, members, total, counter);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (name, ring, member, members, total, counter);
}

/// Whether `resource` is a taken buffer (its range is the GPU's).
fn is_taken(resource: &Resource) -> bool {
    resource.len > 0
        && regions::touches_taken(resource.memory, resource.len)
        && regions::in_taken(resource.memory, resource.len)
}

/// Read locks on taken buffers since the start (must be 0).
static READ_LOCKS_TAKEN: AtomicU64 = AtomicU64::new(0);

/// Ring members taken since the start, and their bytes (diagnostics).
#[cfg(feature = "diagnostics")]
static TAKEN_RINGS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static TAKEN_RING_BYTES: AtomicU64 = AtomicU64::new(0);

/// Creations over a taken buffer whose release was not seen, since the
/// start (must be 0): [`created`] gives the old one back.
static STALE_TAKES: AtomicU64 = AtomicU64::new(0);

static OWNERSHIP: Mutex<()> = Mutex::new(());

fn ownership() -> MutexGuard<'static, ()> {
    OWNERSHIP.lock().unwrap_or_else(|error| error.into_inner())
}

/// Another title buffer was still registered over a buffer being taken,
/// and was let go (`crate::shadow::register`); `copy`: it had a host copy.
pub(crate) fn stale_entry(duplicate: bool) {
    #[cfg(feature = "diagnostics")]
    {
        counts::add(counts::STALE_ENTRIES, 1);
        counts::add(counts::STALE_COPIES, u64::from(duplicate));
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = duplicate;
}

// ----- The registry of the heap's buffers -----

/// A buffer the creation hook saw in the heap (read by the diagnostics).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) struct Buf {
    pub(crate) len: usize,
    pub(crate) bind: u16,
    pub(crate) initial_data: bool,
    /// Write locks opened on it.
    pub(crate) write_locks: u64,
    /// The GPU's from its creation ([`taking`]).
    pub(crate) taken: bool,
    /// Of a taken buffer: write locks closed, each sending it up whole.
    pub(crate) lock_uploads: u64,
    /// Made inside `gbuf_ring_fill`: a ring member.
    pub(crate) ring: bool,
    #[cfg(feature = "diagnostics")]
    pub(crate) chain: [u64; crate::writers::DEPTH],
    /// The check's hash of a taken ring member's title bytes and the events
    /// (write locks opened and closed) it was taken at; `None` inside when
    /// its bytes could not be read ([`check`]).
    #[cfg(feature = "diagnostics")]
    pub(crate) check: Option<(u64, Option<u64>)>,
}

/// By memory; they do not overlap.
static REGISTRY: Mutex<BTreeMap<usize, Buf>> = Mutex::new(BTreeMap::new());
/// Whether any creation was seen.
static ANY_BUFFER: AtomicBool = AtomicBool::new(false);

/// Whether the registry is kept: in diagnostics builds. Nothing but the
/// diagnostics reads it.
fn registry_on() -> bool {
    cfg!(feature = "diagnostics")
}

/// The registry of the heap's buffers.
pub(crate) fn registry() -> MutexGuard<'static, BTreeMap<usize, Buf>> {
    REGISTRY.lock().unwrap_or_else(|error| error.into_inner())
}

/// Whether the creation hook saw any buffer.
#[cfg(feature = "diagnostics")]
pub(crate) fn any_buffer() -> bool {
    ANY_BUFFER.load(Relaxed)
}

/// The buffers of `map` sharing a byte with `[from, to)`, by memory.
pub(crate) fn meeting(
    b_tree_map: &BTreeMap<usize, Buf>,
    origin: usize,
    destination: usize,
) -> impl Iterator<Item = (usize, &Buf)> {
    let earlier = b_tree_map
        .range(..origin)
        .next_back()
        .filter(|(m, b)| *m + b.len > origin);
    earlier
        .into_iter()
        .chain(b_tree_map.range(origin..destination))
        .map(|(&m, b)| (m, b))
}

/// A title resource as its object says (`title_gpu_buffer`: mem_flags at
/// +0x10, memory at +0x18, count at +8 and stride at +0xC give `len`, the
/// bind flags at +0xE).
#[derive(Clone, Copy, Debug)]
pub struct Resource {
    pub mem_flags: u16,
    /// The bind flags (0x80: unordered access, written by shaders).
    /// Read by the diagnostics only (`crate::askwhy`).
    pub bind: u16,
    pub memory: usize,
    /// count * stride: the buffer's bytes.
    pub len: usize,
}

impl Resource {
    /// `mem_flags & 0x1F80` (format << 7) is 0x980 for textures; `tex_lock`
    /// and `tex_unlock` dispatch on it.
    fn texture(&self) -> bool {
        self.mem_flags & 0x1F80 == 0x980
    }

    /// Memory `gbuf_create_resource` allocated (bit 2), from the
    /// write-combined heap (cpu_kind 0 or 1).
    fn owned_here(&self) -> bool {
        self.mem_flags & 4 != 0 && self.mem_flags & 3 <= 1
    }
}

/// A title lock (`title_tex_lock`: ptr +0, size +0x18, resource +0x30,
/// mode +0x3C) as it is at a call.
#[derive(Clone, Copy, Debug)]
pub struct Lock {
    pub ptr: usize,
    pub size: usize,
    /// 1 read, 2 write, 3 read-write, 4 discard, 5 no-overwrite.
    pub mode: u8,
    /// `None` for a null resource.
    pub resource: Option<Resource>,
}

/// A write lock seen open, by its pointer.
struct Open {
    end: usize,
    /// Locks opened on the range and not yet unlocked.
    openers: u32,
}

static OPEN: Mutex<BTreeMap<usize, Open>> = Mutex::new(BTreeMap::new());

fn open() -> MutexGuard<'static, BTreeMap<usize, Open>> {
    OPEN.lock().unwrap_or_else(|error| error.into_inner())
}

/// `tex_lock` returned true for `lock`: a lock that may write (any mode
/// but read) over the heap ends what is final there before the title has
/// its pointer, and is noted open.
pub fn locked(lock: Lock) {
    if lock.ptr == 0 || lock.size == 0 {
        return;
    }
    if lock.mode != 1 && uma_harvest::on() {
        uma_harvest::window_opened();
    }
    // A readback object: a read lock finds the newest copy landed, counted
    // by what that is (`crate::copyback::readbacks`).
    if let Some(rb) = lock
        .resource
        .and_then(|this_resource| readbacks::at(this_resource.memory))
    {
        readbacks::locked(&rb, lock.mode == 1);
        return;
    }
    // A buffer object of `crate::bufobj`: a read lock takes it out of the
    // class (the CPU reads GPU output there); a write lock is noted open on
    // it. Nothing is final in it.
    if let Some(object) = lock_object(&lock) {
        if lock.mode == 1 {
            object.leave(Leave::ReadLock);
        } else {
            bufobj::lock_opened(&object);
        }
        return;
    }
    // A read lock on a buffer the GPU owns: the title reads GPU output
    // there, which title memory does not hold (must be 0).
    if lock.mode == 1 {
        if let Some(resource) = lock.resource
            && is_taken(&resource)
        {
            if READ_LOCKS_TAKEN.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(
                    memory = format_args!("{:#x}", resource.memory),
                    len = resource.len,
                    bind = format_args!("{:#x}", resource.bind),
                    "a read lock on a buffer the GPU owns: the title reads GPU output that \
                     title memory does not hold (said once; counted)"
                );
            }
        }
        return;
    }
    let Some(finish) = lock.ptr.checked_add(lock.size) else {
        return;
    };
    if !regions::meets_wc_heap(lock.ptr, lock.size) {
        return;
    }
    finals::end(lock.ptr, finish, Ended::LockOpened);
    #[cfg(feature = "diagnostics")]
    {
        counts::add(counts::LOCKS, 1);
        forget_ended(lock.ptr, finish);
    }
    if registry_on()
        && let Some(resource) = lock.resource
        && let Some(b) = registry().get_mut(&resource.memory)
    {
        b.write_locks += 1;
        #[cfg(feature = "diagnostics")]
        if b.taken {
            counts::add(counts::TAKEN_LOCKS, 1);
        }
    }
    let mut open = open();
    let record = open.entry(lock.ptr).or_insert(Open {
        end: finish,
        openers: 0,
    });
    record.end = record.end.max(finish);
    record.openers += 1;
}

/// The buffer object of `crate::bufobj`'s class that `lock` is on: the
/// object at the lock's resource's memory, else the one holding its
/// pointer.
fn lock_object(lock: &Lock) -> Option<Arc<Object>> {
    let object = lock
        .resource
        .and_then(|resource| bufobj::at(resource.memory))
        .or_else(|| bufobj::holding(lock.ptr))?;
    object.in_class().then_some(object)
}

/// Why an unlock in the heap made nothing final (diagnostics).
#[derive(Clone, Copy)]
#[repr(u8)]
enum NotFinal {
    /// No lock was seen open at its pointer (a lock that failed).
    NoLock,
    /// Another lock on the range is still open.
    StillOpen,
    /// Not a write lock (mode other than 2).
    NotWrite,
    /// A texture.
    Texture,
    /// Not memory the buffer owns from this heap, or the range lies
    /// outside the buffer or the heap.
    NotOwned,
}

#[cfg(feature = "diagnostics")]
const NOT_FINALS: usize = 5;

/// `tex_unlock(lock)` is about to run: the end of a write window. The
/// locked part of the buffer becomes final with a new generation if
/// nothing says otherwise ([`NotFinal`]).
pub fn unlocking(lock: Lock) {
    if lock.ptr == 0 || lock.size == 0 {
        return;
    }
    if lock.mode != 1 && uma_harvest::on() {
        uma_harvest::window_closed(lock.ptr, lock.size);
    }
    // A readback object: a CPU write found at the close goes up whole.
    if let Some(rb) = lock
        .resource
        .and_then(|this_resource| readbacks::at(this_resource.memory))
    {
        readbacks::closing(&rb);
        return;
    }
    // A buffer object of `crate::bufobj`: the whole object goes up from
    // title memory, whether the lock's opening was seen or not; before its
    // first use nothing does.
    if lock.mode != 1
        && let Some(object) = lock_object(&lock)
    {
        bufobj::lock_closing(&object);
        let how = shadow::object_written(&object);
        bufobj::closed(&object, how);
        return;
    }
    let Some(resource) = lock.resource else {
        return;
    };
    if !regions::meets_wc_heap(lock.ptr, lock.size) {
        return;
    }
    let visited = {
        let mut open = open();
        match open.get_mut(&lock.ptr) {
            None => None,
            Some(record) => {
                record.openers -= 1;
                let latest = record.openers == 0;
                if latest {
                    open.remove(&lock.ptr);
                }
                Some(latest)
            }
        }
    };
    // A taken buffer: no final range; the whole buffer goes up from title
    // memory to its copy ahead of the next submission.
    if visited.is_some() && lock.mode != 1 && is_taken(&resource) {
        let current_time = shadow::taken_written(resource.memory as u64);
        if registry_on()
            && let Some(b) = registry().get_mut(&resource.memory)
        {
            b.lock_uploads += 1;
        }
        // The member's bytes as the close leaves them (diagnostics).
        #[cfg(feature = "diagnostics")]
        check::now(resource.memory);
        #[cfg(feature = "diagnostics")]
        counts::add(
            if current_time.is_some() {
                counts::TAKEN_UNLOCKS
            } else {
                counts::TAKEN_UNLOCKS_LOST
            },
            1,
        );
        #[cfg(not(feature = "diagnostics"))]
        let _ = current_time;
        return;
    }
    let (begin, finish) = (
        lock.ptr.max(resource.memory),
        lock.ptr
            .saturating_add(lock.size)
            .min(resource.memory.saturating_add(resource.len)),
    );
    let reason = match visited {
        None => Some(NotFinal::NoLock),
        Some(false) => Some(NotFinal::StillOpen),
        _ if lock.mode != 2 => Some(NotFinal::NotWrite),
        _ if resource.texture() => Some(NotFinal::Texture),
        _ if !resource.owned_here()
            || begin >= finish
            || !regions::in_wc_heap(begin, finish - begin) =>
        {
            Some(NotFinal::NotOwned)
        }
        _ => None,
    };
    match reason {
        Some(reason) => {
            #[cfg(feature = "diagnostics")]
            counts::add(counts::NOT_FINAL + reason as usize, 1);
            #[cfg(not(feature = "diagnostics"))]
            let _ = reason;
        }
        None => {
            finals::make(Class::WcHeap, begin, finish, resource.memory, "an unlock");
            #[cfg(feature = "diagnostics")]
            {
                counts::add(counts::UNLOCK_FINAL, 1);
                counts::add(counts::UNLOCK_FINAL_BYTES, (finish - begin) as u64);
                forget_ended(begin, finish);
            }
        }
    }
}

/// `gbuf_create_resource` returned true for `resource`, having allocated
/// its memory; `initial_data`: it copied initial data in. With it the
/// buffer is final with a new generation; without, what is final there
/// ends (a fresh allocation: a final range there was another buffer's,
/// which [`released`] should have ended).
pub fn created(resource: Resource, initial_data: bool) {
    // A buffer object of `crate::bufobj`: no final range is made for it.
    let uploaded = object_created(&resource);
    let mine = stale_takes(&resource);
    if resource.memory == 0 || resource.len == 0 || !resource.owned_here() {
        return;
    }
    let Some(finish) = resource.memory.checked_add(resource.len) else {
        return;
    };
    if !regions::in_wc_heap(resource.memory, resource.len) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    forget_ended(resource.memory, finish);
    let claimed = mine.is_some() && regions::in_taken(resource.memory, resource.len);
    let ring = CREATING.with(Cell::get).is_some_and(|value| value.ring);
    if registry_on() {
        let mut mapping = registry();
        let missing: Vec<usize> = meeting(&mapping, resource.memory, finish)
            .map(|(m, _)| m)
            .collect();
        for item in missing {
            mapping.remove(&item);
        }
        mapping.insert(
            resource.memory,
            Buf {
                len: resource.len,
                bind: resource.bind,
                initial_data,
                write_locks: 0,
                taken: claimed,
                lock_uploads: 0,
                ring,
                #[cfg(feature = "diagnostics")]
                chain: crate::writers::title_chain(),
                #[cfg(feature = "diagnostics")]
                check: None,
            },
        );
        ANY_BUFFER.store(true, Relaxed);
    }
    // A taken ring member's bytes as its creation leaves them (diagnostics).
    #[cfg(feature = "diagnostics")]
    if claimed && ring {
        check::now(resource.memory);
    }
    // A taken buffer and a buffer object have no final range: nothing
    // refreshes their copies.
    if claimed || uploaded {
        finals::end(resource.memory, finish, Ended::Allocated);
        return;
    }
    if initial_data {
        finals::make(
            Class::WcHeap,
            resource.memory,
            finish,
            resource.memory,
            "a creation with initial data",
        );
        #[cfg(feature = "diagnostics")]
        {
            counts::add(counts::CREATE_FINAL, 1);
            counts::add(counts::CREATE_FINAL_BYTES, resource.len as u64);
        }
    } else {
        finals::end(resource.memory, finish, Ended::Allocated);
        #[cfg(feature = "diagnostics")]
        counts::add(counts::CREATE_PLAIN, 1);
    }
}

/// `gbuf_release_parts` is about to give the buffer memory at `memory`
/// (cpu_kind `cpu_kind`) back to its heap: the buffer's final ranges end.
pub fn released(memory: usize, cpu_kind: u8) {
    if memory == 0 {
        return;
    }
    // A buffer object of `crate::bufobj` (either heap, in the class or
    // not): its entry goes, however it was registered.
    if let Some(object) = bufobj::released(memory) {
        shadow::let_go_object(&object);
    }
    #[cfg(feature = "diagnostics")]
    crate::bufobj::seen::gone(memory, false);
    // A readback object (either heap): no longer the GPU's.
    if readbacks::released(memory) {
        regions::untake(memory);
        shadow::let_go_taken(u64::try_from(memory).unwrap_or(u64::MAX));
        if registry_on() {
            registry().remove(&memory);
        }
        return;
    }
    if regions::untake(memory) {
        shadow::let_go_taken(u64::try_from(memory).unwrap_or(u64::MAX));
        #[cfg(feature = "diagnostics")]
        counts::add(counts::TAKEN_RELEASED, 1);
    }
    if cpu_kind > 1 {
        return;
    }
    if registry_on() {
        registry().remove(&memory);
    }
    #[cfg(feature = "diagnostics")]
    {
        counts::add(counts::RELEASES, 1);
        let mut ended = ended_notes();
        let missing: Vec<usize> = ended
            .range(memory..)
            .take_while(|(_, v)| v.1 == memory)
            .map(|(&s, _)| s)
            .collect();
        for item in missing {
            ended.remove(&item);
        }
    }
    finals::end_origin(Class::WcHeap, memory, Ended::BufferReleased);
}

/// At the return of a creation that allocated `resource`'s memory (mem_flags
/// bit 2: `gbuf_create_resource` sets it only when it allocates),
/// in either heap: the take this
/// creation made, if any ([`registering`]), returned. Takes exist only in
/// the write-combined heap (taken buffers, readback objects) and the
/// coherent heap (readback objects), and the title allocates a buffer's
/// memory only from memory no live buffer holds; so another take still
/// standing over memory just allocated is one whose release was not seen:
/// the title has handed its memory out again, and it is given back
/// (counted; must not happen). A creation that did not allocate may lie
/// over a take rightly (its memory is the caller's), and is left alone.
fn stale_takes(resource: &Resource) -> Option<usize> {
    let mine = CREATING
        .with(Cell::get)
        .and_then(|value| value.registered)
        .filter(|item| item.2)
        .map(|item| item.0);
    if resource.memory == 0 || resource.len == 0 || resource.mem_flags & 4 == 0 {
        return mine;
    }
    let owning = ownership();
    clear_stale_takes(resource.memory, resource.len, resource.bind, mine, &owning);
    mine
}

fn clear_stale_takes(
    memory: usize,
    len: usize,
    bind: u16,
    mine: Option<usize>,
    _owning: &MutexGuard<'_, ()>,
) {
    let meeting = regions::taken_meeting(memory, len);
    #[cfg(test)]
    taken_overlap_tests::snapshot_taken();
    for start in meeting {
        if Some(start) == mine {
            continue;
        }
        // A readback object's entry goes with its take, as at its release.
        readbacks::released(start);
        regions::untake(start);
        shadow::let_go_taken(u64::try_from(start).unwrap_or(u64::MAX));
        if STALE_TAKES.fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                taken = format_args!("{start:#x}"),
                memory = format_args!("{memory:#x}"),
                len,
                bind = format_args!("{bind:#x}"),
                "a buffer was created over a buffer the GPU owns whose release was not seen: the old one is given \
                 back (said once; counted)"
            );
        }
    }
}

/// Diagnostics: the heap's final ranges a write of ours ended, by start:
/// (end, the buffer's memory), until an event or a lock over them.
#[cfg(feature = "diagnostics")]
static ENDED: Mutex<BTreeMap<usize, (usize, usize)>> = Mutex::new(BTreeMap::new());

#[cfg(feature = "diagnostics")]
fn ended_notes() -> MutexGuard<'static, BTreeMap<usize, (usize, usize)>> {
    ENDED.lock().unwrap_or_else(|error| error.into_inner())
}

/// Diagnostics: a write of ours ended `f` (`crate::finals`).
#[cfg(feature = "diagnostics")]
pub(crate) fn ended_by_us(f: &crate::finals::Final) {
    ended_notes().insert(f.start, (f.end, f.origin));
}

/// Diagnostics: notes of ended ranges sharing a byte with `[from, to)`
/// are gone (an event or a lock there).
#[cfg(feature = "diagnostics")]
fn forget_ended(origin: usize, destination: usize) {
    let mut ended = ended_notes();
    let missing: Vec<usize> = ended
        .range(..destination)
        .rev()
        .take_while(|(_, v)| v.0 > origin)
        .map(|(&s, _)| s)
        .collect();
    for item in missing {
        ended.remove(&item);
    }
}

/// Diagnostics: the bytes of `[from, to)` inside the ranges of `map`
/// (by start, apart; `end_of` gives each one's end).
#[cfg(feature = "diagnostics")]
fn inside<V>(
    b_tree_map: &BTreeMap<usize, V>,
    origin: usize,
    destination: usize,
    end_of: impl Fn(&V) -> usize,
) -> usize {
    b_tree_map
        .range(..destination)
        .rev()
        .take_while(|(_, v)| end_of(*v) > origin)
        .map(|(&s, v)| end_of(v).min(destination) - s.max(origin))
        .sum()
}

/// Diagnostics (`crate::askwhy`): per piece of `pieces` (in order, apart,
/// in the heap), its bytes in final ranges of the heap, inside an open
/// lock, and ended by a write of ours since their event. Each lock is
/// taken once for all of them.
#[cfg(feature = "diagnostics")]
pub(crate) fn states(pieces: &[(usize, usize)]) -> Vec<[usize; 3]> {
    let (Some(&(origin, _)), Some(&(_, destination))) = (pieces.first(), pieces.last()) else {
        return Vec::new();
    };
    let finals: Vec<(usize, usize)> = finals::meeting(origin, destination)
        .iter()
        .filter(|item| item.class == Class::WcHeap)
        .map(|item| (item.start, item.end))
        .collect();
    let finals: BTreeMap<usize, usize> = finals.into_iter().collect();
    let open = open();
    let ended = ended_notes();
    pieces
        .iter()
        .map(|&(left, right)| {
            [
                inside(&finals, left, right, |&e| e),
                inside(&open, left, right, |v| v.end),
                inside(&ended, left, right, |v| v.0),
            ]
        })
        .collect()
}

/// Diagnostics: a refresh of a host copy over `gaps` (where no shader
/// writes, in order): its bytes in the heap are counted by class (final
/// and held by the copy, final and not held, inside an open lock, ended by
/// a write of ours since their event, never had an event).
#[cfg(feature = "diagnostics")]
pub(crate) fn refresh(retained: &crate::finals::Held, gaps: &[(usize, usize)]) {
    use counts::*;
    let mut raw_bytes = [0usize; 5];
    let mut by_holder = [[0usize; 3]; HOLDERS];
    let mut met = false;
    for &(origin, destination) in gaps {
        for (left, right) in regions::wc_heap_parts(origin, destination) {
            met = true;
            let mut location = left;
            let mut plain: Vec<(usize, usize)> = Vec::new();
            for item in finals::meeting(left, right) {
                let (x, y) = (item.start.max(left), item.end.min(right));
                if location < x {
                    plain.push((location, x));
                }
                if item.class == Class::WcHeap {
                    let retained = retained.holds(&item, x, y);
                    raw_bytes[0] += retained;
                    raw_bytes[1] += (y - x) - retained;
                } else {
                    plain.push((x, y));
                }
                location = y;
            }
            if location < right {
                plain.push((location, right));
            }
            let pieces: Vec<(usize, usize, Holder)> = plain
                .iter()
                .flat_map(|&(item, this_item)| holders(item, this_item))
                .collect();
            let open = open();
            let ended = ended_notes();
            for (x, y, holder) in pieces {
                let inside_result = inside(&open, x, y, |v| v.end);
                let result = inside(&ended, x, y, |v| v.0);
                let saturating_sub_result = (y - x).saturating_sub(inside_result + result);
                raw_bytes[2] += inside_result;
                raw_bytes[3] += result;
                raw_bytes[4] += saturating_sub_result;
                for (index, v) in [inside_result, result, saturating_sub_result]
                    .into_iter()
                    .enumerate()
                {
                    by_holder[holder as usize][index] += v;
                }
            }
        }
    }
    if !met {
        return;
    }
    add(REFRESHES, 1);
    for (index, &byte) in raw_bytes.iter().enumerate() {
        add(REFRESH_BYTES + index, byte as u64);
    }
    let total: usize = raw_bytes.iter().sum();
    if total > 0 && raw_bytes[0] == total {
        add(REFRESHES_HELD, 1);
    }
    if raw_bytes[2] > 0 {
        add(REFRESHES_OPEN, 1);
    }
    if total > 0 && raw_bytes[4] == total {
        add(REFRESHES_NEVER, 1);
    }
    for (index, requested) in by_holder.iter().enumerate() {
        for (this_index, &n) in requested.iter().enumerate() {
            add(HOLDER_BYTES + 3 * index + this_index, n as u64);
        }
        if requested.iter().any(|&this_requested| this_requested > 0) {
            add(HOLDER_REFRESHES + index, 1);
        }
    }
}

/// What a byte of the heap a refresh asked about lies in (diagnostics), by
/// the registry of the heap's buffers.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
#[repr(u8)]
enum Holder {
    /// A ring member with a GPU-write bind (left to title memory: the
    /// taken ones are never refreshed).
    GpuWriteRing = 0,
    /// Another ring member.
    Ring = 1,
    /// A buffer that is no ring member.
    Buffer = 2,
    /// No buffer the creation hook saw.
    Nothing = 3,
}

#[cfg(feature = "diagnostics")]
const HOLDERS: usize = 4;

/// Diagnostics: `[from, to)` split by what its bytes lie in.
#[cfg(feature = "diagnostics")]
fn holders(origin: usize, destination: usize) -> Vec<(usize, usize, Holder)> {
    let mapping = registry();
    let mut output = Vec::new();
    let mut location = origin;
    for (m, b) in meeting(&mapping, origin, destination) {
        let (x, y) = (m.max(origin), (m + b.len).min(destination));
        if location < x {
            output.push((location, x, Holder::Nothing));
        }
        let holder = match (b.ring, take_bind(b.bind)) {
            (true, true) => Holder::GpuWriteRing,
            (true, false) => Holder::Ring,
            _ => Holder::Buffer,
        };
        output.push((x, y, holder));
        location = y;
    }
    if location < destination {
        output.push((location, destination, Holder::Nothing));
    }
    output
}

#[cfg(feature = "diagnostics")]
mod counts {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::{HOLDERS, LEFTS, NOT_FINALS};

    pub(super) const LOCKS: usize = 0;
    pub(super) const UNLOCK_FINAL: usize = 1;
    pub(super) const UNLOCK_FINAL_BYTES: usize = 2;
    /// By `NotFinal` ([`NOT_FINALS`]).
    pub(super) const NOT_FINAL: usize = 3;
    pub(super) const CREATE_FINAL: usize = NOT_FINAL + NOT_FINALS;
    pub(super) const CREATE_FINAL_BYTES: usize = CREATE_FINAL + 1;
    pub(super) const CREATE_PLAIN: usize = CREATE_FINAL_BYTES + 1;
    pub(super) const RELEASES: usize = CREATE_PLAIN + 1;
    /// Refreshes over the heap, and their bytes by class (five: final and
    /// held, final and not held, inside an open lock, ended by a write of
    /// ours, never had an event).
    pub(super) const REFRESHES: usize = RELEASES + 1;
    pub(super) const REFRESH_BYTES: usize = REFRESHES + 1;
    /// Refreshes all of whose bytes were final and held; with bytes inside
    /// an open lock; all of whose bytes never had an event.
    pub(super) const REFRESHES_HELD: usize = REFRESH_BYTES + 5;
    pub(super) const REFRESHES_OPEN: usize = REFRESHES_HELD + 1;
    pub(super) const REFRESHES_NEVER: usize = REFRESHES_OPEN + 1;
    /// Taken buffers ([`super::taking`]) by class (unordered-access bind
    /// without initial data, with; copy-destination bind without, with):
    /// count, then bytes.
    pub(super) const TAKEN: usize = REFRESHES_NEVER + 1;
    pub(super) const TAKEN_BYTES: usize = TAKEN + 4;
    /// Candidates left to the CPU's side, by `Left` ([`LEFTS`]).
    pub(super) const LEFT: usize = TAKEN_BYTES + 4;
    /// Takes given back: the creation failed.
    pub(super) const FAILED: usize = LEFT + LEFTS;
    /// Candidates the layer registered no resource for.
    pub(super) const UNREGISTERED: usize = FAILED + 1;
    /// Registrations of other buffers over a buffer being taken, let go;
    /// those of them with a host copy made.
    pub(super) const STALE_ENTRIES: usize = UNREGISTERED + 1;
    pub(super) const STALE_COPIES: usize = STALE_ENTRIES + 1;
    /// Write locks opened on taken buffers; closed, sending the buffer up
    /// (now, or when its copy is made); closed with no taken buffer
    /// registered (nothing sent).
    pub(super) const TAKEN_LOCKS: usize = STALE_COPIES + 1;
    pub(super) const TAKEN_UNLOCKS: usize = TAKEN_LOCKS + 1;
    pub(super) const TAKEN_UNLOCKS_LOST: usize = TAKEN_UNLOCKS + 1;
    /// Taken buffers released.
    pub(super) const TAKEN_RELEASED: usize = TAKEN_UNLOCKS_LOST + 1;
    /// The asked bytes of the refreshes (inside an open lock, ended by a
    /// write of ours, never had an event) by the buffer they lie in
    /// (`Holder`, [`HOLDERS`] x 3), and the refreshes with asked bytes in
    /// each.
    pub(super) const HOLDER_BYTES: usize = TAKEN_RELEASED + 1;
    pub(super) const HOLDER_REFRESHES: usize = HOLDER_BYTES + 3 * HOLDERS;
    pub(super) const N: usize = HOLDER_REFRESHES + HOLDERS;

    pub(super) static FRAME: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

    pub(super) fn add(subject: usize, number: u64) {
        FRAME[subject].fetch_add(number, Relaxed);
    }
}

/// The frame lines (diagnostics; `crate::finals::report`).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    use crate::finals::Reader;
    use crate::finals::counts::*;
    use std::sync::atomic::Ordering::Relaxed;
    let take_result = take(Class::WcHeap);
    let w: [u64; counts::N] = std::array::from_fn(|i| counts::FRAME[i].swap(0, Relaxed));
    let per = |number: usize| take_result[number] as f64 / frames;
    let mb = |number: usize| take_result[number] as f64 / 1e6 / frames;
    let wper = |number: usize| w[number] as f64 / frames;
    let wmb = |number: usize| w[number] as f64 / 1e6 / frames;
    let (now, now_bytes) = now(Class::WcHeap);
    let open = open().len();
    tracing::debug!(
        "  write-combined heap: now {} final ranges, {:.1} MB, {} write locks open; per frame \
         made final: by an unlock {:.1} ({:.2} MB), by a creation with initial data {:.1} ({:.2} MB); {:.1} write \
         locks opened; unlocks made nothing final: no lock seen {:.1}, another lock still open {:.1}, not a write \
         lock {:.1}, a texture {:.1}, not a buffer owned in the heap {:.1}; {:.1} creations without initial data, \
         {:.1} releases",
        now,
        now_bytes as f64 / 1e6,
        open,
        wper(counts::UNLOCK_FINAL),
        wmb(counts::UNLOCK_FINAL_BYTES),
        wper(counts::CREATE_FINAL),
        wmb(counts::CREATE_FINAL_BYTES),
        wper(counts::LOCKS),
        wper(counts::NOT_FINAL + NotFinal::NoLock as usize),
        wper(counts::NOT_FINAL + NotFinal::StillOpen as usize),
        wper(counts::NOT_FINAL + NotFinal::NotWrite as usize),
        wper(counts::NOT_FINAL + NotFinal::Texture as usize),
        wper(counts::NOT_FINAL + NotFinal::NotOwned as usize),
        wper(counts::CREATE_PLAIN),
        wper(counts::RELEASES),
    );
    tracing::debug!(
        "  write-combined heap per frame, final ranges ended by: an event over them {:.1}, a write lock opened {:.1}, \
         the buffer's release {:.1}, a fresh allocation over them {:.2} (expected 0), a copy-back of shader writes \
         {:.2}, another write of ours {:.2}; {:.2} remaps of the runtime's over final ranges (nothing ended); since \
         the start {} ranges ended by copy-backs (final ranges the GPU wrote)",
        per(ENDED + Ended::Replaced as usize),
        per(ENDED + Ended::LockOpened as usize),
        per(ENDED + Ended::BufferReleased as usize),
        per(ENDED + Ended::Allocated as usize),
        per(ENDED + Ended::CopiedBack as usize),
        per(ENDED + Ended::Written as usize),
        per(REMAPS),
        ever(Class::WcHeap, EVER_COPIED_BACK),
    );
    tracing::debug!(
        "  write-combined heap per frame, refreshes of host copies over it: {:.0}, their bytes (where no shader \
         writes) by class: final and held, passed over {:.2} MB; final, copied once {:.2} MB; inside an open lock \
         {:.2} MB; ended by a write of ours since their event {:.2} MB; never had an event {:.2} MB; refreshes all \
         final and held {:.0}, with bytes inside an open lock {:.0}, all never had an event {:.0}; not asked and not \
         copied because final: buffer refreshes {:.0} pieces {:.2} MB ({:.0} refreshes with nothing else to do), root \
         views by size {:.0} pieces {:.2} MB; copied once: buffer refreshes {:.0} ({:.2} MB), root views by size {:.0} \
         ({:.2} MB); read from title memory inside final ranges: buffer refreshes and root views by size {:.2} MB, once per generation {:.2} MB, by \
         the check {:.2} MB",
        wper(counts::REFRESHES),
        wmb(counts::REFRESH_BYTES),
        wmb(counts::REFRESH_BYTES + 1),
        wmb(counts::REFRESH_BYTES + 2),
        wmb(counts::REFRESH_BYTES + 3),
        wmb(counts::REFRESH_BYTES + 4),
        wper(counts::REFRESHES_HELD),
        wper(counts::REFRESHES_OPEN),
        wper(counts::REFRESHES_NEVER),
        per(SKIPS),
        mb(SKIP_BYTES),
        per(SKIPPED_WHOLE),
        per(SKIPS + 1),
        mb(SKIP_BYTES + 1),
        per(UPLOADS),
        mb(UPLOAD_BYTES),
        per(UPLOADS + 1),
        mb(UPLOAD_BYTES + 1),
        mb(READ_INSIDE + Reader::Refresh as usize) + mb(READ_INSIDE + Reader::BySize as usize),
        mb(READ_INSIDE + Reader::Once as usize),
        mb(READ_INSIDE + Reader::Check as usize),
    );
    let holder = |this_holder: Holder| {
        let location = counts::HOLDER_BYTES + 3 * this_holder as usize;
        format!(
            "{:.0} refreshes, {:.2} / {:.2} / {:.2} MB",
            wper(counts::HOLDER_REFRESHES + this_holder as usize),
            wmb(location),
            wmb(location + 1),
            wmb(location + 2)
        )
    };
    tracing::debug!(
        "  write-combined heap per frame, the bytes those refreshes asked about (inside an open lock / ended by a write \
         of ours since their event / never had an event) by what they lie in: ring members with a GPU-write bind left \
         to title memory {}; other ring members {}; buffers that are no ring member {}; no buffer the creation hook saw \
         {}",
        holder(Holder::GpuWriteRing),
        holder(Holder::Ring),
        holder(Holder::Buffer),
        holder(Holder::Nothing),
    );
    if crate::finals::check::on(Class::WcHeap) {
        tracing::debug!(
            "  write-combined heap checked (VELO_WCHEAP_FINAL_CHECK) per frame: {:.0} ranges checksummed again \
             ({:.1} MB read for checksums in all); since the start {} ranges whose title bytes changed while final \
             with no lock open (expected 0), {} whose bytes could not be read at their first copy (not checked)",
            per(CHECKS),
            mb(CHECK_BYTES),
            ever(Class::WcHeap, EVER_CHANGED),
            ever(Class::WcHeap, EVER_UNREADABLE),
        );
    }
    report_taken(frames, &w);
    bufobj::report(frames);
}

/// The lines of the buffers the GPU writes.
#[cfg(feature = "diagnostics")]
fn report_taken(frames: f64, w: &[u64; counts::N]) {
    use counts::*;
    let wper = |number: usize| w[number] as f64 / frames;
    let wmb = |number: usize| w[number] as f64 / 1e6 / frames;
    let taken: u64 = (0..4).map(|index| w[TAKEN + index]).sum();
    let taken_bytes: u64 = (0..4).map(|index| w[TAKEN_BYTES + index]).sum();
    // The uploads since the start; per frame against the last report.
    static LAST: Mutex<[u64; 5]> = Mutex::new([0; 5]);
    let ups: [u64; 5] = std::array::from_fn(|i| crate::shadow::OWNED_UPLOADS[i].load(Relaxed));
    let up = {
        let mut latest = LAST.lock().unwrap_or_else(|error| error.into_inner());
        let from_fn_result: [u64; 5] = std::array::from_fn(|i| ups[i] - latest[i]);
        *latest = ups;
        from_fn_result
    };
    let [copies, copy_bytes] = shadow::taken_copies();
    let [ranges, range_bytes] = regions::taken_now();
    tracing::debug!(
        "  write-combined heap, buffers the GPU writes per frame: taken {:.1} ({:.2} MB): \
         unordered-access bind without initial data {:.1} ({:.2} MB), with {:.1} ({:.2} MB), copy-destination bind \
         without {:.1} ({:.2} MB), with {:.1} ({:.2} MB); left to title memory: ring members {:.1}, readback rings \
         {:.1}, over a range the GPU owns already {:.1}; takes given back (creation \
         failed) {:.1}; candidates with no resource registered {:.1}; found at the take: other buffers' registrations \
         over it {:.1}, with a host copy made {:.1}; uploads from title memory to the copies: first (initial data, or \
         a write before the copy) {:.1} ({:.2} MB), at a write lock's close {:.1} ({:.2} MB), with no upload buffer \
         {:.1}; write locks on taken buffers opened {:.1}, closed {:.1}, closed with no buffer registered {:.1}; \
         released {:.1}; read locks on taken buffers since the start {} (expected 0); creations over a taken buffer whose release was \
         not seen since the start {} (expected 0); now {} taken ranges ({:.1} MB), \
         {} copies holding {:.1} MB of the card's memory (the first uploads, the taken ranges and the copies include \
         the readback objects of both heaps); ring members of the rings whose members are taken (the \
         shallow-water rings, the ray-tracing instance rings, ring 14AB1A5A8+0x10, the per-view record writer's ring, ring 1498FB580) \
         taken since the start {} ({:.2} MB), now {} live",
        taken as f64 / frames,
        taken_bytes as f64 / 1e6 / frames,
        wper(TAKEN),
        wmb(TAKEN_BYTES),
        wper(TAKEN + 1),
        wmb(TAKEN_BYTES + 1),
        wper(TAKEN + 2),
        wmb(TAKEN_BYTES + 2),
        wper(TAKEN + 3),
        wmb(TAKEN_BYTES + 3),
        wper(LEFT + Left::Ring as usize),
        wper(LEFT + Left::Readback as usize),
        wper(LEFT + Left::Overlap as usize),
        wper(FAILED),
        wper(UNREGISTERED),
        wper(STALE_ENTRIES),
        wper(STALE_COPIES),
        up[0] as f64 / frames,
        up[1] as f64 / 1e6 / frames,
        up[2] as f64 / frames,
        up[3] as f64 / 1e6 / frames,
        up[4] as f64 / frames,
        wper(TAKEN_LOCKS),
        wper(TAKEN_UNLOCKS),
        wper(TAKEN_UNLOCKS_LOST),
        wper(TAKEN_RELEASED),
        READ_LOCKS_TAKEN.load(Relaxed),
        STALE_TAKES.load(Relaxed),
        ranges,
        range_bytes as f64 / 1e6,
        copies,
        copy_bytes as f64 / 1e6,
        TAKEN_RINGS.load(Relaxed),
        TAKEN_RING_BYTES.load(Relaxed) as f64 / 1e6,
        registry().values().filter(|b| b.taken && b.ring).count(),
    );
    check::report(frames);
    // The live taken buffers sent up most at write locks' close.
    let mut top: Vec<(usize, usize, u16, u64, String)> = registry()
        .iter()
        .filter(|(_, second)| second.taken && second.lock_uploads > 0)
        .map(|(&m, second)| {
            (
                m,
                second.len,
                second.bind,
                second.lock_uploads,
                crate::writers::chain_text(&second.chain),
            )
        })
        .collect();
    if !top.is_empty() {
        top.sort_by(|a, second| second.3.cmp(&a.3));
        let total = top.len();
        top.truncate(10);
        let rows: Vec<String> = top
            .iter()
            .map(|(m, length, bind, n, chain)| {
                format!("{m:#x} {length} bytes bind {bind:#x}: {n}, created by {chain}")
            })
            .collect();
        tracing::debug!(
            "  write-combined heap, taken buffers now live sent up whole at write locks' close since their creation \
             ({total} buffers; the 10 most): {}",
            rows.join("; ")
        );
    }
}

/// Diagnostics builds, for the taken
/// ring members: their title bytes change only at their events. The CPU
/// writes them only inside write locks (the instance rings, the rings of
/// `gbuf_ring_create_rw_uav3_q`) or not at all after the creation (the
/// shallow-water rings), and shaders' writes stay
/// on the card, so a hash of the title bytes taken at the creation and at
/// each write lock's close holds until the next event; the whole set is
/// hashed again once a frame where no write lock is open. A difference is
/// a CPU write with no event, said once per creation chain.
#[cfg(feature = "diagnostics")]
pub(crate) mod check {
    use crate::host;
    use crate::writers::DEPTH;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::{inside, open, registry};

    static CHECKS: AtomicU64 = AtomicU64::new(0);
    static CHECK_BYTES: AtomicU64 = AtomicU64::new(0);
    static CHANGED: AtomicU64 = AtomicU64::new(0);
    static UNREADABLE: AtomicU64 = AtomicU64::new(0);

    /// The hash of `[memory, memory + len)` of title memory now; `None` if a
    /// page of it cannot be read.
    fn read(memory: usize, length: usize) -> Option<u64> {
        let mut raw_bytes = vec![0u8; length];
        if !host::read_title(memory as *const u8, &mut raw_bytes) {
            return None;
        }
        CHECK_BYTES.fetch_add(length as u64, Relaxed);
        Some(crate::bufobj::check::hash(&raw_bytes))
    }

    /// Whether a write lock open now shares a byte with `[memory, memory + len)`.
    fn locked(memory: usize, length: usize) -> bool {
        inside(&open(), memory, memory + length, |v| v.end) > 0
    }

    /// The taken ring member at `memory` holds the bytes of its last event:
    /// hashed now.
    pub(super) fn now(memory: usize) {
        let Some((length, events)) = registry()
            .get(&memory)
            .filter(|item| item.taken && item.ring)
            .map(|item| (item.len, item.write_locks + item.lock_uploads))
        else {
            return;
        };
        let running_sum = read(memory, length);
        if running_sum.is_none() {
            UNREADABLE.fetch_add(1, Relaxed);
        }
        if let Some(b) = registry().get_mut(&memory) {
            b.check = Some((events, running_sum));
        }
    }

    /// Once a frame (`crate::bufobj::check::sweep`): each taken ring member
    /// with no write lock open is hashed again and held against the hash of
    /// its last event. A lock or an event while hashing leaves it unjudged.
    pub(crate) fn sweep() {
        let todo: Vec<(usize, usize, u64, u64)> = registry()
            .iter()
            .filter(|(_, b)| b.taken && b.ring)
            .filter_map(|(&m, b)| match b.check {
                Some((events, Some(retained))) => Some((m, b.len, events, retained)),
                _ => None,
            })
            .collect();
        for (memory, length, events, retained) in todo {
            if locked(memory, length) {
                continue;
            }
            let running_sum = read(memory, length);
            CHECKS.fetch_add(1, Relaxed);
            let same = registry()
                .get(&memory)
                .is_some_and(|value| value.write_locks + value.lock_uploads == events);
            if !same || locked(memory, length) {
                continue;
            }
            if running_sum.is_some_and(|running_sum| running_sum != retained) {
                changed(memory);
            }
        }
    }

    /// The taken ring member at `memory` changed with no event: counted, said
    /// once per creation chain, and hashed again.
    fn changed(memory: usize) {
        CHANGED.fetch_add(1, Relaxed);
        let Some((len, bind, chain)) = registry()
            .get(&memory)
            .map(|item| (item.len, item.bind, item.chain))
        else {
            return;
        };
        now(memory);
        static SAID: std::sync::Mutex<Vec<[u64; DEPTH]>> = std::sync::Mutex::new(Vec::new());
        let first = {
            let mut said = SAID.lock().unwrap_or_else(|error| error.into_inner());
            let first = !said.contains(&chain);
            if first {
                said.push(chain);
            }
            first
        };
        if first {
            tracing::warn!(
                address = format_args!("{memory:#x}"),
                size = len,
                bind = format_args!("{bind:#x}"),
                created_by = crate::writers::chain_text(&chain),
                "write-combined heap: a ring member the GPU owns changed in title memory with no event of the title's \
                 (a CPU write with no lock; said once per creation chain; counted)"
            );
        }
    }

    /// The check's line (with the taken buffers' lines).
    pub(super) fn report(frames: f64) {
        tracing::debug!(
            "  write-combined heap, taken ring members checked per frame: {:.1} hashed \
             again ({:.2} MB read for hashes in all); since the start {} whose title bytes changed with no event (expected \
             0), {} hashes not taken (bytes not readable)",
            CHECKS.swap(0, Relaxed) as f64 / frames,
            CHECK_BYTES.swap(0, Relaxed) as f64 / 1e6 / frames,
            CHANGED.load(Relaxed),
            UNREADABLE.load(Relaxed),
        );
    }
}

#[cfg(test)]
mod taken_overlap_tests {
    use super::*;
    use crate::copyback::readbacks;
    use crate::regions;
    use crate::shadow;
    use std::cell::RefCell;
    use std::sync::TryLockError;
    use std::sync::mpsc::channel;
    use std::thread;
    use std::time::Duration;

    const PAGE: usize = 0x1000;
    const READBACK: u16 = 0x10;
    const PLAIN: u16 = 0x4;

    thread_local! {
        static AFTER_SNAPSHOT: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    pub(super) fn snapshot_taken() {
        if let Some(pause) = AFTER_SNAPSHOT.with_borrow_mut(Option::take) {
            pause();
        }
    }

    fn wc_heap_pages() -> usize {
        let pages = Box::leak(vec![0u8; 3 * PAGE].into_boxed_slice());
        let base = (pages.as_ptr() as usize).next_multiple_of(PAGE);
        regions::reserved(base, 2 * PAGE, 0x2000_3000, 0x283, 0x2404, false);
        base
    }

    fn create(resource: usize, begin: usize, length: usize, memory_flags: u16) {
        creating(0x80, memory_flags, true, false);
        shadow::register(resource, begin as u64, length as u64);
        create_ended(true);
    }

    struct Survived {
        cleanup_held_ownership: bool,
        lower_taken: bool,
        lower_readback: bool,
        lower_shadow: bool,
    }

    fn lower_owner_against_paused_upper_cleanup(
        upper: impl FnOnce(usize) + Send + 'static,
    ) -> Survived {
        let base = wc_heap_pages();
        create(base, base, 2 * PAGE, READBACK);
        assert!(regions::in_taken(base, 2 * PAGE));

        let (snapshotted, at_snapshot) = channel();
        let (resume, resumed) = channel::<()>();
        let cleanup = thread::spawn(move || {
            AFTER_SNAPSHOT.with_borrow_mut(|pause| {
                *pause = Some(Box::new(move || {
                    snapshotted
                        .send(())
                        .expect("test thread waits for the snapshot");
                    resumed.recv().expect("test thread resumes the cleanup");
                }));
            });
            upper(base + PAGE);
        });
        at_snapshot
            .recv_timeout(Duration::from_secs(30))
            .expect("upper cleanup reaches its snapshot");

        let cleanup_held_ownership = matches!(OWNERSHIP.try_lock(), Err(TryLockError::WouldBlock));
        if cleanup_held_ownership {
            resume.send(()).expect("cleanup is parked");
            create(base + 1, base, PAGE, READBACK);
        } else {
            create(base + 1, base, PAGE, READBACK);
            resume.send(()).expect("cleanup is parked");
        }
        cleanup.join().expect("upper cleanup finishes");

        let survived = Survived {
            cleanup_held_ownership,
            lower_taken: regions::in_taken(base, PAGE),
            lower_readback: readbacks::of(base, PAGE).is_some(),
            lower_shadow: shadow::let_go_taken(base as u64),
        };
        released(base, 0);
        released(base + PAGE, 0);
        survived
    }

    fn assert_lower_survived(survived: &Survived) {
        assert!(survived.lower_taken, "upper cleanup revoked the lower take");
        assert!(
            survived.lower_readback,
            "upper cleanup discarded the lower readback"
        );
        assert!(
            survived.lower_shadow,
            "upper cleanup let go the lower shadow"
        );
        assert!(
            survived.cleanup_held_ownership,
            "cleanup paused at its snapshot without the lock"
        );
    }

    #[test]
    fn split_stale_take_lower_owner_survives_upper_registering_cleanup() {
        let survived = lower_owner_against_paused_upper_cleanup(|upper| {
            create(upper + 2, upper, PAGE, PLAIN);
            assert!(regions::in_taken(upper, PAGE));
        });
        assert_lower_survived(&survived);
    }

    #[test]
    fn split_stale_take_lower_owner_survives_upper_created_cleanup() {
        let survived = lower_owner_against_paused_upper_cleanup(|upper| {
            creating(0x80, PLAIN, true, false);
            created(
                Resource {
                    mem_flags: PLAIN,
                    bind: 0x80,
                    memory: upper,
                    len: PAGE,
                },
                false,
            );
            create_ended(true);
        });
        assert_lower_survived(&survived);
    }

    #[test]
    fn registering_clears_stale_overlapping_take_and_released_untakes_any_cpu_kind() {
        const BASE: usize = 0x7e00_3000_0000;
        const LEN: usize = 0x4000;
        regions::reserved(BASE, 0x10_0000, 0x2000_3000, 0x283, 0x2404, false);
        assert!(regions::take(BASE, 0x2000));
        assert!(regions::take(BASE + 0x2000, 0x2000));

        creating(0x80, 0x4, true, false);
        let reg = registering(BASE, LEN);
        assert!(matches!(reg, crate::shadow::Registered::Taken(false)));
        create_ended(true);
        assert!(regions::in_taken(BASE, LEN));

        released(BASE, 2);
        assert!(!regions::touches_taken(BASE, LEN));
    }
}
