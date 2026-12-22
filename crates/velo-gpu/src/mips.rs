//! Streamed mip levels held on the card only, under handles.
//!
//! The title's mip streaming kept the address of a range of its memory in a
//! texture's memory field (+0x18) and in a job entry, read the levels' bytes
//! into that range and made its views at the address. Its functions that did
//! so are replaced whole (`apps/velo` `mips.rs`) and ask this module for a
//! handle where they asked the pager for a range: the levels' bytes pass
//! through a buffer of this module's for the time of their read, are detiled
//! into upload memory and copied into a host texture, and the title's views
//! of the texture are host views of the handle's texture.
//!
//! A mip handle is one range of the title's: a level set the title loads whole
//! into a range of its own ([`Kind::Whole`]: one handle per load), or a
//! texture's in-place memory from its first in-place residency to its
//! release ([`Kind::InPlace`]: the handle stays while the level set changes
//! under it, [`set_levels`]). A piece of a range is named by its offset from
//! the value the title's memory field held for the range; nothing is added
//! to a handle.
//!
//! Every function here may be called on any thread and takes no lock of the
//! title's; none calls into the title. The title's mip functions call them
//! on the stream tick's thread under `g_tex_mip_lock`, the view writers on
//! whatever thread makes or views a texture.
//!
//! **Handles.** Bit 62 ([`HANDLE`]), a generation of 16 bits and an index of
//! 24 bits (bits 24-39 and 0-23); the bits between are 0, as a view's
//! record carries the 40 below them where a placed view has its address
//! (`crate::descriptor` `MIP`). An index goes back to the end of a queue at
//! its handle's release and its generation moves on (never to 0), so a
//! handle used after its release names no record (counted), and generation
//! 0 names none ever: a value of another shape is recorded so.
//!
//! **Changes.** A handle's level set changes only through a change: the
//! hand-out's (the levels from `first`), or one [`set_levels`] opens. Each
//! has a host texture of its own (`crate::texevents::Hosted`, made by the
//! first that needs it) of the levels from its first on, and the new levels
//! (those the handle did not hold before it: all of a hand-out's). A read
//! of the change ([`read_into`]) gets a buffer of the read's size; when all
//! its bytes have landed, the levels of the change whose bytes lie whole in
//! it (by the class layout's offsets, slice after slice) are detiled into
//! upload memory and their uploads into the change's texture queued, on the
//! thread that landed the last bytes. A change is complete when it was
//! [`issued`] and all its buffers are detiled, and the changes of a handle
//! complete in the order they were opened (the first waits for none; a
//! later one for the one before): at completion the levels it keeps are
//! copied on the card from the texture the handle shows (the one before
//! it), its texture becomes the handle's (the registry's entry at the
//! handle, `crate::texevents::handle_shows`), and the slots showing the
//! handle are made again at the next drain, after its copies.
//!
//! A texture per change, where the console mapped pages into one range: a
//! host texture whose levels come and go in place would be a reserved
//! (tiled) one, which Direct3D 12 guarantees at this layer's floor only for
//! a single 2D texture (an array or cube with a full chain needs tier 4, a
//! volume tier 3; vkd3d-proton refuses the same). One path serves every
//! kind. The bytes are detiled on the CPU: detiling on the card would save
//! the CPU's second pass over them, not the buffer.
//!
//! **Completion.** A buffer's bytes land in pieces (a read is cut into
//! requests that finish on several workers in any order): each request
//! that names memory in a buffer says so when it ends ([`landed`], with the
//! bytes of its destination), and the buffer is complete when every byte of
//! it has landed. A byte two requests bring (requests that overlap, or one
//! said twice) counts once, and is said: the sizes said adding up to the
//! buffer's is no completion, as bytes no request has written yet would be
//! detiled. The storage queue writes a request's status entry after that
//! call, so a change is complete, and its copies queued, before the title's
//! poll can see its reads done.
//!
//! **Order.** The uploads, card copies and exchanges are one list in the
//! order they were queued (`Host::texture_send`, ahead of the submission's
//! lists): a change's uploads come before its completion, which comes after
//! the completion of the change before it, so a card copy follows its
//! source's uploads. Until the drain that sends a new texture's copies, a
//! making of a slot showing the handle finds the texture before it
//! (`crate::texevents::handle_shows`), whose copies are ahead of every list
//! sent since; a slot made again is held on its old texture until the
//! new one's copies run before every list that can read it
//! (`crate::texevents::hold`).
//!
//! **Locks.** One lock over the handles and their buffers, taken before the
//! registry's and the upload queue's, never under either. The detiling runs
//! with no lock; what it made is queued under the handles' lock, with the
//! completion that may follow.
//!
//! **Release.** The record goes, and the entry with it
//! (`crate::texevents::handle_released`): the slots showing its texture keep
//! it until their lists have finished (`crate::texevents::linger`), and the
//! texture is retired when no list, slot or queued copy holds it
//! (`crate::host::retire`). Buffers of a released handle are kept until
//! their bytes have landed, and dropped then.
//!
//! A buffer's memory is not dropped with the buffer: what holds it is the
//! buffer (until every byte has landed) and each storage request that names
//! memory in it, from the request's enqueue, where its destination is asked
//! ([`destination`], a [`Hold`]), to its end ([`landed`], or the request
//! dropped unrun). It is freed with the last of them, so a request still to
//! start or still writing never writes memory that is gone, whatever the
//! bytes said landed; and while a request holds it no other buffer is made
//! at its address, so a request's end names its own buffer.
//!
//! **Kept textures.** A mip handle's texture is named by its content
//! ([`Name`]): the hash of its mip file's path (the file record's +36), the
//! texinfo's index in that file, and the first title level it holds; what
//! names the bytes of a level set for the whole run.
//! Not the file's index or the texinfo's address (reused
//! after an unregister), not the texture's key alone (two files may hold
//! it). The name has no kind: a level's texels on the card are the same
//! whichever read brought them, whole or in place, shifted or not (the
//! host texture of a description and first level is one shape,
//! `crate::texevents::handle_shape`; the kind and `shifted` change only
//! where the read's bytes lie, which the detiling undoes). That is a
//! premise, checked by `VELO_KEPT_CHECK` ([`kept_check`]).
//!
//! The store ([`Store`], under the handles' lock) indexes every complete
//! such texture on the card by its name, with its users: the handles that
//! show it and the open changes that took it. A texture enters it when a
//! change that made it completes with every piece of its levels in it (its
//! own reads and the card copies of the levels it keeps, from a texture
//! that was whole too); one of a name whose texture a handle shows already
//! is shown, not indexed, and retired as before. A texture whose users are
//! gone is kept (the kept side): where it was retired before, at its
//! handle's release and when a completed change puts another texture in
//! its place. One the host never made is not kept; one the title's CPU
//! reads (`cpu_read`) is never named. Loaded handles have no name.
//!
//! Where a change is opened ([`hand_out`], [`set_levels`]) the store is
//! asked for the name at the change's first level. Found (shown, or kept:
//! the kept one goes back to the shown side), the change takes that
//! texture as a user: no buffer, no read, no detiling, no upload, no card
//! copy, and it is complete when it is [`issued`] (in its turn among the
//! handle's changes, as a drop in place is). The front end asks
//! ([`wants_reads`]) and makes no storage read for such a change; the
//! job's stamp, lists and the pool's count stay the title's. Not found, the
//! change is as before.
//!
//! The order that makes a found texture safe to show: a texture is in the
//! store only once the change that made it completed, and that change
//! queued every op that writes the texture (its uploads, the card copies
//! into it) before its own exchange, under the queue's lock; nothing writes
//! a texture after that. The found change's exchange is queued after them,
//! so the drain sends the texture's copies (if they are still queued: a
//! texture shown, or kept, before its first drain) ahead of the exchange
//! and of the slots it makes again; the texture's `sent` is its first
//! drain's, kept (`crate::texevents::Hosted::set_sent`), so a slot made
//! to show a texture drained long ago is not held, and one drained in the
//! same submission is held until that submission's lists are behind it, as
//! any new texture. A texture shown by two handles is two registry entries
//! of one `Hosted` (`crate::texevents::handle_shows`): the `Arc` is the
//! card resource and its drain state, shared; what is per entry (its
//! slots, their holds and lingers) is the registry's, by handle.
//!
//! **The limit.** The kept textures are a cache of the card's budget
//! (`crate::cardmem`): they may hold what the target leaves. While the
//! card's use is far under the target nothing is dropped, and the host
//! textures' heaps grow as they fill (`crate::texheap`). Near it they stop
//! growing, and the kept side is dropped least recently kept first until
//! the heaps' free space is the budget's reserve and what the use is past
//! the target less the reserve: `free >= use + reserve - target`, so that
//! what is in use and not free space fits under the target with the
//! reserve, which the next textures take. With the use past the target
//! from other pools that asks for more free space than the reserve, down
//! to nothing kept: a heap all of whose textures went is given back to the
//! system by the allocator. The measure is the heaps' free space and not
//! the system's figure alone, because a dropped texture's piece goes back
//! to its heap and the heap stays while a texture is in it: the memory in
//! use does not fall at once, and dropping while it is above a limit
//! emptied the store (in a driven run with a limit of 15 GB, 3.4 GB of kept
//! textures went in six seconds with the use unchanged, and nothing was
//! kept after). Looked
//! at once a frame, where a texture is kept or a submission is sent
//! ([`submission`]); the bytes dropped count as free until their textures
//! can have gone. Nothing a user holds is dropped. The title's pool count never holds a kept texture: the release
//! counts as before.
//!
//! **Loaded handles.** A third kind beside the two above: a loaded
//! texture's (one whose place constructor is `tex_init_loaded_q`, replaced
//! whole in the front end), from its place to its release. Its bytes come
//! with its resource's physical chunk, read into the arena before the place,
//! so the handle is handed out with them ([`hand_out_loaded`]): they are
//! detiled there, on the placing thread, by the full layout of the
//! description, its upload queued with the handle's exchange, and the handle
//! is complete at once and never changes its level set (the mip handles'
//! calls refuse it, counted). Its views are the handle's as for the other
//! kinds. Its texture rests in the shader-read and copy-source states
//! (`crate::texevents::Hosted::for_loaded`): a view and a copy out of it
//! both read it there with no move.
//!
//! The handle lives while the texture's memory field or a resource object
//! of the layer's names it: the field by the front end's word
//! ([`field_names`]: once `tex_create_d3d_resource` returned, and at the
//! replaced `tex_release`), an object from its making at the handle
//! ([`object_asked`], `crate::resource` `at_handle`: its texture is the
//! handle's, which a list moves for a use its resting state does not hold
//! and back before it closes, `HostList::own_use`) to its last Release
//! ([`object_gone`]). One that nothing names when the field is first said
//! is released there, counted.
//!
//! A CPU reader's image of a level ([`level_image`]) is made when it
//! asks, since which textures are read is known only then: from the
//! upload memory while the upload has not gone to the queue, else by a copy
//! on the card into a read-back buffer that the asking thread waits for. A
//! texture with an object is refused there (said): its state between lists
//! is the title's lists' to change.
//!
//! The arena pages that hold nothing but loaded textures' bytes are given
//! up at the end of the place ([`placed_pages`], `crate::streamed::placed`):
//! the ranges handed out on the placing thread are noted until then.
//!
//! **Premises.** What the design takes from the title and could be wrong is
//! counted and said once per kind in every build, with the counts in the
//! periodic line ([`line`]): a handle not known, or used after its release;
//! a view or object of another description than the handle's; bytes
//! landing past a buffer, at a handle, or twice in a buffer (requests that
//! overlap); a buffer never completed (a view naming levels whose
//! reads have not landed, a release with reads still to land, a read that
//! failed); a level's place in the layout disagreeing with a read's or a
//! loaded texture's bytes or size; a read with no change open; a handle of
//! one kind used as the other; an object at a loaded handle in a layout
//! that writes, or mapped; a texture view or object in a resource's chunk
//! of the streaming arena;
//! a CPU reader's texture with an object; a level not read back; pages the
//! system would not take back; of the kept textures: a mip texture with no
//! name; a name found with another description than the change's (the name
//! does not name one texture); a read made for a change answered from the
//! store; levels detiled again that differ from what filled the found
//! texture (`VELO_KEPT_CHECK`); no budget reported for the card.

use crate::cardmem;
use crate::cardmem::KEPT_DROPPED;
use crate::cardmem::KEPT_DROPPED_BYTES;
use crate::cardmem::trim;
use crate::cardmem::trim::Candidate;
use crate::cardmem::trim::Gone;
use crate::descriptor;
use crate::finals;
use crate::finals::Class;
use crate::frame;
use crate::heaps;
use crate::heaps::TINY_CARD;
use crate::host;
use crate::host::FastSet;
use crate::host::PooledUpload;
use crate::keptagain;
use crate::keptagain::Guard;
use crate::keptagain::HOLDING;
use crate::nvtex_store;
use crate::nvtex_store::LookupResult;
use crate::nvtex_store::TextureKey;
use crate::pager;
use crate::perf_flags;
use crate::resource;
use crate::texevents;
use crate::texevents::DirectWriteGuard;
use crate::texevents::Maker;
use crate::texheap;
use crate::texture::Part;
use crate::untile_sw4kb;
use crate::untile_sw4kb::Batch;
use crate::untile_sw4kb::Mode;
use std::array;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::env;
use std::iter;
use std::mem;
use std::ptr;
use std::ptr::NonNull;
use std::slice;
use std::sync::Condvar;
use std::sync::LazyLock;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::TryLockError;
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::mpsc;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::thread::Builder;
use velo_formats::texture;
use velo_formats::texture::Layout;

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;
use crate::texevents::{Hosted, Shape};

/// The bit every handle has set and no address has.
pub const HANDLE: u64 = 1 << 62;

/// Whether `value`, read where the title keeps a texture's memory, is a
/// handle (of this module's making or not: [`view`] and the others count one
/// they do not know).
pub const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

/// Bits of a handle's index, and of its generation above it.
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
/// The bits of a handle a view's record carries (`crate::descriptor`).
pub(crate) const RECORD_BITS: u32 = INDEX_BITS + GENERATION_BITS;
const RECORD_MASK: u64 = (1 << RECORD_BITS) - 1;

fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

/// The index and generation of `value`, if it has a handle's shape.
fn parts(value: u64) -> Option<(u32, u16)> {
    if !is_handle(value) || value & !(HANDLE | RECORD_MASK) != 0 {
        return None;
    }
    Some((
        (value & ((1 << INDEX_BITS) - 1)) as u32,
        (value >> INDEX_BITS) as u16,
    ))
}

/// The bits a view's record carries for `value` (a handle where a view's
/// address was): a value of another shape is recorded with generation 0,
/// which no handle has.
pub(crate) fn to_record(value: u64) -> u64 {
    match parts(value) {
        Some(_) => value & RECORD_MASK,
        None => value & ((1 << INDEX_BITS) - 1),
    }
}

/// The handle a view's record names by [`to_record`]'s bits.
pub(crate) fn from_record(bit_pattern: u64) -> u64 {
    HANDLE | bit_pattern & RECORD_MASK
}

/// What a handle stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A level set read whole into a range of its own (the title's fresh
    /// range): the levels from `first` on, laid out from offset 0.
    Whole,
    /// A texture's in-place memory: every level at its place in the full
    /// layout, per slice, of which the levels from `first` on are resident.
    InPlace,
}

/// A range the title asks for.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub kind: Kind,
    /// The title's texinfo (its address: a name for the diagnostics).
    pub texinfo: usize,
    /// The class's key (the class table entry's first qword).
    pub class: u64,
    /// The console description of the class's full texture, as the title's
    /// `tex_desc_to_d3d_desc_thunk(class + 8, bind 8, allow_swizzle 1)`
    /// writes it and as the title's views of the texture carry it.
    pub desc: [u32; 14],
    /// The first title level (of `desc`'s levels) the range will hold when
    /// its reads have landed.
    pub first: u32,
    /// The bytes the title asked its allocator for.
    pub size: u64,
    /// The title's CPU reads this texture's finest level
    /// ([`cpu_image`]): a plain image of level 0 is kept when it is detiled.
    pub cpu_read: bool,
    /// A whole range whose bytes are the image of the description shifted
    /// to start at `first` (width and height halved `first` times, `first`
    /// levels fewer), not a prefix of the full description's image: the
    /// title's cube view of a whole range (`desc_rewrite_texture_srv_mip_range`
    /// 0x144ECC6C6), whose faces lie one such image apart.
    pub shifted: bool,
    /// What names its content but the first level ([`Name`]); none where
    /// the front end found no file record for the texinfo.
    pub content: Option<Content>,
}

/// A mip texture's content but its first level: the hash of its mip file's
/// path (the file record's +36) and the texinfo's index in that file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub path: u32,
    pub index: u32,
}

/// What names a mip handle's texture: its content and the first title level
/// it holds (module comment, "Kept textures").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Name {
    path: u32,
    index: u32,
    first: u32,
}

/// With [`kept_check`]: a hash of the detiled bytes of each (level, slice)
/// piece of a texture, with the kind and `shifted` of the handle whose read
/// brought it.
type Hashes = BTreeMap<(u32, u32), (u64, Kind, bool)>;

/// A change of a handle's level set ([`hand_out`], [`set_levels`]).
struct Change {
    /// Its number in the handle's changes.
    id: u64,
    /// The first title level the handle holds once it is complete.
    first: u32,
    /// The title levels it brings, `[from, to)`: those the handle did not
    /// hold before it (none for a drop).
    new: (u32, u32),
    /// The texture of its levels; none where the layout library does not
    /// know the description, or the host makes no such texture.
    shape: Option<Arc<Shape>>,
    hosted: Option<Arc<Hosted>>,
    /// Its buffers not yet landed and detiled.
    open: u32,
    issued: bool,
    /// The new levels' pieces detiled from its buffers, (level, slice).
    done: BTreeSet<(u32, u32)>,
    /// The name of its texture, if the handle's content has one.
    name: Option<Name>,
    /// Its texture was found in the store ([`Store::find`]): the change is
    /// one of its users and reads nothing (but with [`kept_check`]); with
    /// the texture's hashes.
    found: bool,
    found_hashes: Option<Arc<Hashes>>,
    /// With [`kept_check`]: the hashes of the pieces its reads brought.
    hashes: Hashes,
}

/// A handle's record.
struct Record {
    range: Range,
    /// `range.desc` as the views' descriptions are compared
    /// (`crate::resource::placed_desc_key`).
    key: [u32; 14],
    /// The texture the handle shows (the registry's entry at the handle):
    /// its first title level, shape and texture. None before the first
    /// change is complete.
    shown: Option<(u32, Arc<Shape>, Arc<Hosted>)>,
    /// The name under which the store has the texture shown, if it is the
    /// store's (the handle is one of its users); whether it holds every
    /// piece of its levels; with [`kept_check`], its pieces' hashes.
    shown_name: Option<Name>,
    shown_whole: bool,
    shown_hashes: Option<Arc<Hashes>>,
    /// The first level of the last change opened.
    target: u32,
    /// Changes not complete, oldest first.
    changes: VecDeque<Change>,
    next_change: u64,
    /// With `range.cpu_read`: level 0's slices detiled so far, and the
    /// image once they all are.
    cpu_slices: BTreeMap<u32, Vec<u8>>,
    cpu_image: Option<CpuImage>,
    /// A loaded handle's own ([`hand_out_loaded`]); none for a mip handle.
    /// A loaded handle's `range` is its texture as one load: the texture
    /// object for the texinfo, no class, kind [`Kind::Whole`] from level 0,
    /// its bytes' size; it has no changes, and shows its one texture from
    /// its hand-out on.
    loaded: Option<Box<Loading>>,
}

/// A transient buffer: the destination of one read of a handle.
struct Buffer {
    handle: u64,
    /// The change it was asked for; none: its bytes are dropped (a handle
    /// not known, or with no change open).
    change: Option<u64>,
    /// Its place in the range's image (from the value of the memory field).
    offset: u64,
    /// Its bytes: the map's reference, given up when every byte has landed
    /// (module comment, "Release").
    memory: Arc<Memory>,
    /// The pieces said landed ([`landed`]): disjoint ranges from its start,
    /// start to end, those that meet or touch joined; the bytes they cover;
    /// whether a request into it failed.
    landed: BTreeMap<usize, usize>,
    covered: usize,
    failed: bool,
    /// With [`kept_check`], a read of a change answered from the store:
    /// what its bytes are compared with.
    check: Option<Box<Check>>,
}

/// A transient buffer's bytes, freed with the last reference to them: the
/// map's, and one per storage request that names memory in them, from the
/// request's enqueue to its end ([`Hold`]).
///
/// With the pool (`VELO_MIPS_READ_POOL`, default on) the bytes are a block of
/// a power-of-two size class, taken from blocks earlier buffers gave back where
/// there is one, and given back at the end (up to [`POOL_BYTES`]); reused
/// blocks need no clearing: the storage queue writes every byte of a request's
/// destination, zeroing any tail its decode does not reach (`velo_hle` dstorage
/// `into_destination`), and a buffer is read only once every byte has landed
/// from requests that did not fail. Allocated outside `with_mips` so the
/// handles' lock is never held across page faults or zeroing.
struct Memory {
    at: *mut u8,
    len: usize,
    /// The block's size: a class's ([`class_of`]) for a pooled one, else `len.max(1)`.
    cap: usize,
    pooled: bool,
}

// SAFETY: plain heap memory, written by the storage workers through their
// requests' destinations (each request its own bytes) and read by the
// detiling once every byte has landed.
unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

/// The alignment of a buffer's bytes.
const MEMORY_ALIGN: usize = 64;
/// The smallest size class of the pool: 4 KiB.
const POOL_MIN_SHIFT: u32 = 12;
/// The classes, 4 KiB to 128 MiB ([`POOL_BYTES`]); any larger buffer bypasses
/// the pool so large reads never over-allocate power-of-two blocks.
const POOL_CLASSES: usize = 16;
/// The most bytes the pool keeps for later buffers.
const POOL_BYTES: usize = 128 << 20;

/// The class of a buffer of `len` bytes and its block's size; `None` past
/// [`POOL_BYTES`].
fn class_of(length: usize) -> Option<(usize, usize)> {
    if length > POOL_BYTES {
        return None;
    }
    let limit = length
        .max(1)
        .checked_next_power_of_two()?
        .max(1 << POOL_MIN_SHIFT);
    if limit > POOL_BYTES {
        return None;
    }
    let class = (limit.trailing_zeros() - POOL_MIN_SHIFT) as usize;
    (class < POOL_CLASSES).then_some((class, limit))
}

/// Idle blocks by class, ordered by return time, and their bytes.
struct Pool {
    free: [VecDeque<(usize, std::time::Instant)>; POOL_CLASSES],
    bytes: usize,
    trimmed: u64,
}

impl Pool {
    const fn new() -> Pool {
        Pool {
            free: [const { VecDeque::new() }; POOL_CLASSES],
            bytes: 0,
            trimmed: 0,
        }
    }

    /// A block of `class` given back before.
    fn take(&mut self, class: usize, limit: usize) -> Option<usize> {
        let (location, _) = self.free.get_mut(class)?.pop_back()?;
        self.bytes -= limit;
        Some(location)
    }

    /// Keeps the block at `at` of `class` for a later buffer; false (the
    /// caller frees it) when the pool holds [`POOL_BYTES`] already.
    fn give(&mut self, class: usize, limit: usize, location: usize) -> bool {
        self.give_at(class, limit, location, std::time::Instant::now())
    }

    fn give_at(
        &mut self,
        class: usize,
        limit: usize,
        location: usize,
        current_time: std::time::Instant,
    ) -> bool {
        if self.bytes + limit > POOL_BYTES {
            return false;
        }
        let Some(free) = self.free.get_mut(class) else {
            return false;
        };
        free.push_back((location, current_time));
        self.bytes += limit;
        true
    }

    fn expired(
        &mut self,
        current_time: std::time::Instant,
        ttl: std::time::Duration,
    ) -> Vec<(usize, usize)> {
        let mut expired = Vec::new();
        for (class, free) in self.free.iter_mut().enumerate() {
            let limit = 1 << (POOL_MIN_SHIFT as usize + class);
            // Keep at most one warm block for small classes (<= 1 MiB); release
            // all expired multi-MiB blocks so idle large buffers don't pin ~128 MiB.
            let minimum_keep = usize::from(limit <= (1 << 20));
            while free.len() > minimum_keep
                && free.front().is_some_and(|(_, location)| {
                    current_time.saturating_duration_since(*location) >= ttl
                })
            {
                let (location, _) = free.pop_front().expect("nonempty size class");
                self.bytes -= limit;
                self.trimmed += 1;
                expired.push((location, limit));
            }
        }
        expired
    }
}

static POOL: Mutex<Pool> = Mutex::new(Pool::new());
/// Buffers given a block from the pool, and given one of their own (diagnostics).
static POOL_HITS: AtomicU64 = AtomicU64::new(0);
static POOL_MISSES: AtomicU64 = AtomicU64::new(0);

/// Runs on the reaper so returning these pages never decommits on submit.
pub(crate) fn trim_idle(current_time: std::time::Instant, ttl: std::time::Duration) {
    if !perf_flags::mips_read_pool() {
        return;
    }
    let expired = POOL
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .expired(current_time, ttl);
    for (location, limit) in expired {
        let layout =
            std::alloc::Layout::from_size_align(limit, MEMORY_ALIGN).expect("a class's layout");
        // SAFETY: the pool owned this idle allocation, made with this class's layout.
        unsafe { std::alloc::dealloc(location as *mut u8, layout) };
    }
}

/// Idle blocks, idle bytes and blocks trimmed since startup.
pub(crate) fn read_pool_summary() -> (usize, usize, u64) {
    let pool = POOL.lock().unwrap_or_else(|error| error.into_inner());
    (
        pool.free.iter().map(VecDeque::len).sum(),
        pool.bytes,
        pool.trimmed,
    )
}

#[cfg(test)]
mod read_pool_idle_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn idle_trim_keeps_the_newest_block_and_accounts_for_each_class() {
        let mut pool = Pool::new();
        let begin = Instant::now();
        let ttl = Duration::from_secs(60);
        let (small, small_cap) = class_of(4096).unwrap();
        let (large, large_cap) = class_of(8192).unwrap();
        assert!(pool.give_at(small, small_cap, 1, begin));
        assert!(pool.give_at(small, small_cap, 2, begin));
        assert!(pool.give_at(large, large_cap, 3, begin));
        assert!(
            pool.expired(begin + ttl - Duration::from_millis(1), ttl)
                .is_empty()
        );

        assert_eq!(pool.take(small, small_cap), Some(2));
        assert_eq!(pool.bytes, small_cap + large_cap);
        assert!(pool.give_at(small, small_cap, 2, begin + ttl));
        assert_eq!(pool.expired(begin + ttl, ttl), [(1, small_cap)]);
        assert_eq!(pool.bytes, small_cap + large_cap);
        assert_eq!(pool.trimmed, 1);
        assert!(pool.expired(begin + ttl * 2, ttl).is_empty());
        assert_eq!(pool.take(small, small_cap), Some(2));
        assert_eq!(pool.take(large, large_cap), Some(3));
        assert_eq!(pool.bytes, 0);
    }

    #[test]
    fn idle_trim_releases_all_expired_multi_mib_blocks() {
        let mut pool = Pool::new();
        let begin = Instant::now();
        let ttl = Duration::from_secs(60);
        let (big, big_cap) = class_of(4 << 20).unwrap();
        assert!(pool.give_at(big, big_cap, 99, begin));
        assert!(
            pool.expired(begin + ttl - Duration::from_millis(1), ttl)
                .is_empty()
        );
        assert_eq!(pool.expired(begin + ttl, ttl), [(99, big_cap)]);
        assert_eq!(pool.bytes, 0);
        assert_eq!(pool.trimmed, 1);
    }
}

impl Memory {
    /// `len` bytes (not 0) for a read: a pooled block (`VELO_MIPS_READ_POOL`)
    /// or zeroed bytes of their own. Call with no lock of this module's held.
    fn for_read(length: usize) -> Arc<Memory> {
        if perf_flags::mips_read_pool()
            && let Some((class, limit)) = class_of(length)
        {
            let reused = POOL
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take(class, limit);
            let location = match reused {
                Some(location) => {
                    POOL_HITS.fetch_add(1, Relaxed);
                    location as *mut u8
                }
                None => {
                    POOL_MISSES.fetch_add(1, Relaxed);
                    let layout = std::alloc::Layout::from_size_align(limit, MEMORY_ALIGN)
                        .expect("a class's layout");
                    // SAFETY: a layout of non-zero size.
                    let location = unsafe { std::alloc::alloc_zeroed(layout) };
                    if location.is_null() {
                        std::alloc::handle_alloc_error(layout);
                    }
                    location
                }
            };
            let n = POOL_HITS.load(Relaxed) + POOL_MISSES.load(Relaxed);
            if n.is_power_of_two() && n >= 1024 {
                tracing::debug!(
                    hits = POOL_HITS.load(Relaxed),
                    misses = POOL_MISSES.load(Relaxed),
                    "mips: read buffers from the pool"
                );
            }
            return Arc::new(Memory {
                at: location,
                len: length,
                cap: limit,
                pooled: true,
            });
        }
        Memory::zeroed(length)
    }

    /// `len` zeroed bytes.
    fn zeroed(length: usize) -> Arc<Memory> {
        let limit = length.max(1);
        let layout =
            std::alloc::Layout::from_size_align(limit, MEMORY_ALIGN).expect("a buffer's layout");
        // SAFETY: a layout of non-zero size.
        let location = unsafe { std::alloc::alloc_zeroed(layout) };
        if location.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        Arc::new(Memory {
            at: location,
            len: length,
            cap: limit,
            pooled: false,
        })
    }

    /// The bytes, to read.
    ///
    /// # Safety
    /// Every byte has landed: no request writes them but one that brings
    /// bytes already landed again (said, [`OUTSIDE`]).
    unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: the allocation lives as long as `self`. The caller guarantees completion.
        unsafe { slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // No request holds the bytes any more (this was the last reference):
        // a pooled block goes back for a later buffer.
        if self.pooled
            && let Some((class, limit)) = class_of(self.len)
            && POOL.lock().unwrap_or_else(|error| error.into_inner()).give(
                class,
                limit,
                self.at as usize,
            )
        {
            return;
        }
        let layout =
            std::alloc::Layout::from_size_align(self.cap, MEMORY_ALIGN).expect("a buffer's layout");
        // SAFETY: the block `for_read` or `zeroed` allocated with this layout,
        // freed only here.
        unsafe { std::alloc::dealloc(self.at, layout) };
    }
}

/// What a storage request whose destination lies in a transient buffer
/// holds, from its enqueue ([`destination`]) to its end ([`landed`], or the
/// request dropped unrun): the buffer's memory, and the bytes of it the
/// request writes, `[from, from + len)` from its start.
pub struct Hold {
    memory: Arc<Memory>,
    from: usize,
    len: usize,
}

/// A read made only for [`kept_check`]: the found texture and what filled
/// it, and what the read brings had the change not been found.
struct Check {
    name: Name,
    key: [u32; 14],
    kind: Kind,
    shifted: bool,
    first: u32,
    new: (u32, u32),
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    expected: Option<Arc<Hashes>>,
}

/// An index of handles: its next handle's generation and its record.
struct Slot {
    generation: u16,
    record: Option<Record>,
}

#[derive(Default)]
struct Mips {
    slots: Vec<Slot>,
    free: VecDeque<u32>,
    /// By the address of their bytes.
    buffers: BTreeMap<usize, Buffer>,
    store: Store,
}

static MIPS: Mutex<Option<Mips>> = Mutex::new(None);

thread_local! {
    static HELD_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct HeldHere(bool);

impl HeldHere {
    fn mark() -> Self {
        Self(HELD_HERE.with(|h| h.replace(true)))
    }
}

impl Drop for HeldHere {
    fn drop(&mut self) {
        HELD_HERE.with(|h| h.set(self.0));
    }
}

pub(crate) fn held_here() -> bool {
    HELD_HERE.with(Cell::get)
}

fn lock_mips() -> (MutexGuard<'static, Option<Mips>>, HeldHere) {
    let mips = MIPS.lock().unwrap_or_else(|error| error.into_inner());
    (mips, HeldHere::mark())
}

fn with_mips<R>(callback: impl FnOnce(&mut Mips) -> R) -> R {
    let (mut g, retained) = lock_mips();
    let or_insert_with = g.get_or_insert_with(Mips::default);
    let released = drain_sent(or_insert_with);
    let result = callback(or_insert_with);
    drop(g);
    drop(retained);
    drop(released);
    result
}

pub(crate) fn trim_kept_now() {
    let mut g = match MIPS.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    let _held = HeldHere::mark();
    if let Some(m) = g.as_mut()
        && !m.store.kept.is_empty()
    {
        m.store.trim_forced();
    }
}

/// Buffers registered and not landed: with none, a request's destination
/// is title memory, with no look at the map ([`destination`]).
static BUFFERS: AtomicU64 = AtomicU64::new(0);

/// What a drain puts on the queue for the handles (`Host::texture_send`),
/// in the order queued.
pub(crate) enum Op {
    /// Detiled levels into a change's texture: per subresource, the
    /// footprint of its bytes in `buffer`.
    Upload {
        into: Arc<Hosted>,
        buffer: Arc<PooledUpload>,
        copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
        direct_guard: Option<DirectWriteGuard>,
    },
    /// Host-owned streaming data converted to copy footprints on the direct list.
    Untile { into: Arc<Hosted>, batch: Batch },
    /// Out-of-band background `COMPUTE` untile into a `COMMON` texture, gated by `into.untile_ready`.
    BgUntile { into: Arc<Hosted> },
    /// Levels a change keeps, from the texture the handle showed into the
    /// change's: (source subresource, destination subresource).
    Copy {
        from: Arc<Hosted>,
        into: Arc<Hosted>,
        subresources: Vec<(u32, u32)>,
    },
    /// `hosted` is the handle's texture from now on: the copies before
    /// this go ahead of the submission whose drain has it, and the slots
    /// showing the handle are made again after them.
    Shows { handle: u64, hosted: Arc<Hosted> },
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Op {}

impl Op {
    #[inline]
    fn awaits_untile(&self, completed: u64) -> bool {
        match self {
            Op::Upload { into, .. } | Op::Untile { into, .. } | Op::BgUntile { into } => {
                !into.untile_ready(completed)
            }
            Op::Copy {
                from: origin, into, ..
            } => !origin.untile_ready(completed) || !into.untile_ready(completed),
            Op::Shows { hosted, .. } => !hosted.untile_ready(completed),
        }
    }
}

struct OpQueue {
    ops: Mutex<Vec<Op>>,
    pending: AtomicBool,
    fresh: AtomicBool,
    trimmed: AtomicU64,
}

impl OpQueue {
    const fn new() -> Self {
        Self {
            ops: Mutex::new(Vec::new()),
            pending: AtomicBool::new(false),
            fresh: AtomicBool::new(false),
            trimmed: AtomicU64::new(u64::MAX),
        }
    }

    fn publish(&self, operations: impl IntoIterator<Item = Op>, show: impl FnOnce()) {
        let mut queued = self.ops.lock().unwrap_or_else(|error| error.into_inner());
        // Advertise before the registry can expose the new handle. A drain
        // that sees true takes this lock and gets the entire exchange.
        self.fresh.store(true, Release);
        self.pending.store(true, Release);
        show();
        queued.extend(operations);
    }

    fn take_ready(&self, completed: u64) -> Vec<Op> {
        let mut queued = self.ops.lock().unwrap_or_else(|error| error.into_inner());
        if queued.is_empty() {
            self.pending.store(false, Release);
            return Vec::new();
        }
        let first_blocked = if completed == u64::MAX {
            None
        } else {
            queued
                .iter()
                .position(|operation| operation.awaits_untile(completed))
        };
        let Some(first) = first_blocked else {
            let operations = mem::take(&mut *queued);
            self.pending.store(false, Release);
            return operations;
        };
        let tail = queued.split_off(first);
        let mut prepared = mem::take(&mut *queued);
        let mut deferred = Vec::with_capacity(tail.len());
        let mut blocked_textures = FastSet::default();
        let mut blocked_handles = FastSet::default();
        let texture_key = |this_hosted: &Arc<Hosted>| Arc::as_ptr(this_hosted) as usize;
        for operation in tail {
            let blocked = match &operation {
                Op::Upload { into, .. } | Op::Untile { into, .. } | Op::BgUntile { into } => {
                    if !into.untile_ready(completed)
                        || blocked_textures.contains(&texture_key(into))
                    {
                        blocked_textures.insert(texture_key(into));
                        true
                    } else {
                        false
                    }
                }
                Op::Copy {
                    from: origin, into, ..
                } => {
                    let (fk, ik) = (texture_key(origin), texture_key(into));
                    if !origin.untile_ready(completed)
                        || !into.untile_ready(completed)
                        || blocked_textures.contains(&fk)
                        || blocked_textures.contains(&ik)
                    {
                        blocked_textures.insert(fk);
                        blocked_textures.insert(ik);
                        true
                    } else {
                        false
                    }
                }
                Op::Shows {
                    handle: raw_handle,
                    hosted,
                } => {
                    let hk = texture_key(hosted);
                    if !hosted.untile_ready(completed)
                        || blocked_textures.contains(&hk)
                        || blocked_handles.contains(raw_handle)
                    {
                        blocked_textures.insert(hk);
                        blocked_handles.insert(*raw_handle);
                        true
                    } else {
                        false
                    }
                }
            };
            if blocked {
                deferred.push(operation);
            } else {
                prepared.push(operation);
            }
        }
        *queued = deferred;
        self.pending.store(!queued.is_empty(), Release);
        prepared
    }

    #[cfg(test)]
    fn submission(
        &self,
        fast: bool,
        frame: u64,
        trim: impl FnOnce(),
        compact: impl FnOnce(),
    ) -> Vec<Op> {
        self.submission_ready(fast, frame, u64::MAX, trim, compact)
    }

    fn submission_ready(
        &self,
        fast: bool,
        frame: u64,
        completed: u64,
        trim: impl FnOnce(),
        compact: impl FnOnce(),
    ) -> Vec<Op> {
        let has_fresh = self.fresh.swap(false, std::sync::atomic::Ordering::AcqRel);
        let need_trim = !fast || self.trimmed.load(Acquire) != frame || has_fresh;
        if need_trim {
            trim();
            self.trimmed.store(frame, Release);
        }
        compact();
        if !need_trim && !self.pending.load(Acquire) {
            Vec::new()
        } else {
            self.take_ready(completed)
        }
    }
}

static OPS: OpQueue = OpQueue::new();

/// Help the drain resolve large bursts without waiting for a single
/// thread to create every texture. The drain visits ops front to back,
/// so helpers work from the back. `Hosted::texture` uses a `OnceLock`.
/// The drain still resolves every reference and owns the command order.
/// Upload buffer and relocated texture release.
pub(crate) fn prepare_burst(operations: &[Op]) {
    const MIN_BATCH: usize = 64;
    if operations.len() < MIN_BATCH {
        return;
    }
    let mut visited = FastSet::default();
    let mut waiting = Vec::new();
    let mut note = |this_hosted: &Arc<Hosted>| {
        if this_hosted.made().is_none()
            && !this_hosted.unmade()
            && visited.insert(Arc::as_ptr(this_hosted) as usize)
        {
            waiting.push(this_hosted.clone());
        }
    };
    for operation in operations.iter().rev() {
        match operation {
            Op::Copy {
                from: origin, into, ..
            } => {
                note(into);
                note(origin);
            }
            Op::Upload { into, .. } | Op::Untile { into, .. } | Op::BgUntile { into } => note(into),
            Op::Shows { hosted, .. } => note(hosted),
        }
    }
    if waiting.len() < MIN_BATCH {
        return;
    }

    // One bounded queue per helper. On a small CPU, a full queue or a
    // failed thread start, normal inline resolution covers the remainder.
    static HELPERS: OnceLock<Vec<SyncSender<Vec<Arc<Hosted>>>>> = OnceLock::new();
    let helpers = HELPERS.get_or_init(|| {
        let cpus = thread::available_parallelism().map_or(1, |value| value.get());
        (0..burst_workers(cpus))
            .filter_map(|_| {
                let (tx, rx) = mpsc::sync_channel::<Vec<Arc<Hosted>>>(1);
                Builder::new()
                    .name("velo-mips-burst".into())
                    .spawn(move || {
                        host::frame_thread();
                        for batch in rx {
                            for item in batch {
                                let _ = item.texture(Maker::Drain);
                            }
                        }
                    })
                    .ok()
                    .map(|_| tx)
            })
            .collect()
    });
    if helpers.is_empty() {
        return;
    }
    let share = waiting.len().div_ceil(helpers.len() + 1);
    for (helper, chunk) in helpers.iter().zip(waiting.chunks(share)) {
        let _ = helper.try_send(chunk.to_vec());
    }
}

fn burst_workers(cpus: usize) -> usize {
    (cpus / 2).saturating_sub(1).min(3)
}

#[test]
fn burst_workers_leave_capacity_for_gameplay_and_the_drain() {
    assert_eq!(burst_workers(1), 0);
    assert_eq!(burst_workers(2), 0);
    assert_eq!(burst_workers(4), 1);
    assert_eq!(burst_workers(6), 2);
    assert_eq!(burst_workers(12), 3);
    assert_eq!(burst_workers(64), 3);
}

/// What waits for the submission about to start, in order.
#[cfg(test)]
pub(crate) fn take() -> Vec<Op> {
    OPS.take_ready(u64::MAX)
}

/// The record of `handle`, or the premise its use breaks: not of a
/// handle's shape or never handed out ([`UNKNOWN`]), released ([`STALE`]).
fn record(mips: &mut Mips, raw_handle: u64) -> Result<&mut Record, usize> {
    record_in(&mut mips.slots, raw_handle)
}

/// [`record`], in the handles' slots alone (beside the store).
fn record_in(slots: &mut [Slot], raw_handle: u64) -> Result<&mut Record, usize> {
    let (index, generation) = parts(raw_handle).ok_or(UNKNOWN)?;
    let slot = slots.get_mut(index as usize).ok_or(UNKNOWN)?;
    if generation == 0 {
        return Err(UNKNOWN);
    }
    if slot.generation != generation {
        return Err(STALE);
    }
    slot.record.as_mut().ok_or(STALE)
}

/// Opens a change of `r` to the levels from `first` on, bringing `new`:
/// with the store's texture of its name if it has one (no read), else a
/// texture of its own.
fn open_change(store: &mut Store, record: &mut Record, first: u32, updated: (u32, u32)) {
    let shape = texevents::handle_shape(&record.key, first);
    let name = record
        .range
        .content
        .filter(|_| !record.range.cpu_read)
        .map(|this_content| Name {
            path: this_content.path,
            index: this_content.index,
            first,
        });
    let located = match (&shape, name) {
        (Some(_), Some(name)) => store.find(name, &record.key, record.range.texinfo),
        _ => None,
    };
    let (hosted, located, found_hashes) = match located {
        Some((hosted, hashes)) => (Some(hosted), true, hashes),
        None => (shape.as_deref().and_then(Hosted::for_handle), false, None),
    };
    if shape.is_none() {
        premise(PLACE, || {
            format!(
                "the layout library knows no console layout of texinfo {:#x}'s description (class {:#x}): its levels \
                 are not uploaded",
                record.range.texinfo, record.range.class
            )
        });
    }
    let identifier = record.next_change;
    record.next_change += 1;
    record.target = first;
    record.changes.push_back(Change {
        id: identifier,
        first,
        new: updated,
        shape,
        hosted,
        open: 0,
        issued: false,
        done: BTreeSet::new(),
        name,
        found: located,
        found_hashes,
        hashes: Hashes::new(),
    });
}

/// The levels of `r`'s description.
fn levels_of(record: &Record) -> u32 {
    texevents::handle_shape(&record.key, 0).map_or(0, |value| value.layout().desc.mips)
}

/// A handle for `range`, with a host texture of its levels being filled: the
/// change is open until [`issued`]. Never 0.
pub fn hand_out(span: &Range) -> u64 {
    add(
        if span.kind == Kind::Whole {
            HANDED_WHOLE
        } else {
            HANDED_IN_PLACE
        },
        1,
    );
    let lookup_key = resource::placed_desc_key(&span.desc);
    if span.content.is_none() && !span.cpu_read {
        let texinfo = span.texinfo;
        premise(KEPT_UNNAMED, || {
            format!("texinfo {texinfo:#x} handed out with no name: its textures are not kept")
        });
    }
    let mut record = Record {
        range: *span,
        key: lookup_key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: span.first,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: None,
    };
    let mips = levels_of(&record);
    with_mips(|m| {
        open_change(
            &mut m.store,
            &mut record,
            span.first,
            (span.first, mips.max(span.first)),
        );
        insert(m, record)
    })
}

/// `record` under a handle of its own: [`HANDLE`] (no record's) when every
/// index is in use.
fn insert(mips: &mut Mips, record: Record) -> u64 {
    let index = match mips.free.pop_front() {
        Some(i) => i,
        None if mips.slots.len() < 1 << INDEX_BITS => {
            mips.slots.push(Slot {
                generation: 1,
                record: None,
            });
            mips.slots.len() as u32 - 1
        }
        None => {
            premise(UNKNOWN, || {
                "every handle index is in use: a handle of no record is handed out".into()
            });
            let_go(&mut mips.store, &record);
            return HANDLE;
        }
    };
    let slot = &mut mips.slots[index as usize];
    slot.record = Some(record);
    handle_of(index, slot.generation)
}

/// The record of a mip handle, or the premise its use breaks ([`record`]'s,
/// or [`OTHER_KIND`] for a loaded handle).
fn mip_record(mips: &mut Mips, raw_handle: u64) -> Result<&mut Record, usize> {
    record(mips, raw_handle).and_then(|value| {
        if value.loaded.is_some() {
            Err(OTHER_KIND)
        } else {
            Ok(value)
        }
    })
}

/// `handle`'s record goes and its index is free: a handle used from now on
/// names no record. Its registry entry leaves with it
/// (`crate::texevents::handle_released`, under the handles' lock: a change
/// that completes on a worker finds the record gone, and shows nothing at
/// the handle again).
fn free(mips: &mut Mips, raw_handle: u64) {
    let Some((index, _)) = parts(raw_handle) else {
        return;
    };
    let Some(slot) = mips.slots.get_mut(index as usize) else {
        return;
    };
    slot.record = None;
    slot.generation = slot.generation.wrapping_add(1).max(1);
    mips.free.push_back(index);
    texevents::handle_released(raw_handle);
}

// A volume read must supply the entire suffix if a failed or queued change
// could leave a gap between the requested delta and the shown levels.
fn level_delta(record: &Record, first: u32) -> (u32, u32) {
    let earlier = record.target;
    if first < earlier
        && record.key[0] == D3D12_RESOURCE_DIMENSION_TEXTURE3D.0 as u32
        && (!record.shown_whole
            || record
                .shown
                .as_ref()
                .is_none_or(|(base, ..)| *base > earlier)
            || record.changes.iter().any(|change| change.first > earlier))
    {
        return (first, levels_of(record).max(first));
    }
    (first, earlier.max(first))
}

// A complete, unshifted 2D read can replace missing retained mips or slices.
// Keep the normal delta until all replacement pieces have landed.
fn read_levels(
    record: &Record,
    change: &Change,
    shape: &Shape,
    displacement: u64,
    length: usize,
) -> (u32, u32) {
    let layout = shape.layout();
    if displacement == 0
        && length as u64 >= layout.size
        && record.range.kind == Kind::InPlace
        && !record.range.shifted
        && !change.found
        && change.new.0 < change.new.1
        && change.new.1 < layout.desc.mips
        && layout.desc.dimension == velo_formats::texture::Dimension::Tex2d
        && (!record.shown_whole
            || record
                .shown
                .as_ref()
                .is_none_or(|(base, ..)| *base > change.new.1)
            || record
                .changes
                .front()
                .is_some_and(|front| front.id != change.id))
    {
        return (change.first, layout.desc.mips);
    }
    change.new
}

fn missing_pieces(
    finished: &BTreeSet<(u32, u32)>,
    (first, finish): (u32, u32),
    slices: u32,
) -> usize {
    (first..finish)
        .flat_map(|level| (0..slices).map(move |slice| (level, slice)))
        .filter(|item| !finished.contains(item))
        .count()
}

fn record_pieces(change: &mut Change, updated: (u32, u32), slices: u32, pieces: Vec<(u32, u32)>) {
    change.done.extend(pieces);
    if updated.1 > change.new.1 && missing_pieces(&change.done, updated, slices) == 0 {
        change.new = updated;
    }
}

/// The in-place handle's level set becomes the levels from `first` on
/// (fewer than it holds: a growth, whose new levels' reads follow; more: a
/// drop, with no read). The change is open until [`issued`]; the handle
/// shows its levels as before until the change is complete. A change may be
/// opened while an earlier one of the handle still waits for its reads: they
/// complete in the order they were opened.
pub fn set_levels(raw_handle: u64, first: u32) {
    with_mips(|m| {
        if let Err(category) = mip_record(m, raw_handle).map(|_| ()) {
            return premise(category, || format!("set_levels({raw_handle:#x}, {first})"));
        }
        let Ok(r) = record_in(&mut m.slots, raw_handle) else {
            return;
        };
        let earlier = r.target;
        add(if first < earlier { GROWN } else { SHRUNK }, 1);
        let delta = level_delta(r, first);
        open_change(&mut m.store, r, first, delta);
    });
}

/// Whether the front end makes the storage reads of the handle's open
/// change: not for one whose texture was found in the store (but with
/// [`kept_check`], which reads it to compare). A handle not known reads, as
/// before ([`read_into`] counts it).
pub fn wants_reads(raw_handle: u64) -> bool {
    with_mips(|m| match mip_record(m, raw_handle) {
        Ok(r) => {
            kept_check()
                || !r
                    .changes
                    .back()
                    .is_some_and(|value| !value.issued && value.found)
        }
        Err(_) => true,
    })
}

/// The front end made no read of `len` bytes for a change answered from
/// the store (counted).
pub fn not_read(length: u64) {
    add(READS_SAVED, 1);
    add(READ_BYTES_SAVED, length);
}

/// The destination of one read of the handle's open change: real memory of
/// `len` bytes, for the bytes the title's memory held from `offset` (from
/// the value of the memory field) on. The title's read is issued with this
/// address; the bytes that land in it are this module's. Never null: for a
/// handle not known, or with no open change, the bytes are dropped when they
/// have landed (counted, said once).
pub fn read_into(raw_handle: u64, displacement: u64, length: u64) -> *mut u8 {
    if length == 0 {
        return NonNull::<u8>::dangling().as_ptr();
    }
    add(READS, 1);
    add(READ_BYTES, length);
    // Made before the handles' lock is taken: other threads wait for that.
    let memory = Memory::for_read(length as usize);
    with_mips(|m| {
        let mut check = None;
        let change = match mip_record(m, raw_handle) {
            Err(category) => {
                premise(category, || {
                    format!("read_into({raw_handle:#x}, {displacement:#x}, {length:#x})")
                });
                None
            }
            Ok(r) => {
                if displacement.saturating_add(length) > r.range.size {
                    let size = r.range.size;
                    premise(PLACE, || {
                        format!(
                            "a read {displacement:#x}+{length:#x} of handle {raw_handle:#x} runs past its range of {size:#x} bytes"
                        )
                    });
                }
                let (lookup_key, category, shifted) = (r.key, r.range.kind, r.range.shifted);
                match r.changes.back_mut().filter(|item| !item.issued) {
                    // A change answered from the store: read only for the
                    // check, which the change does not wait for.
                    Some(c) if c.found => {
                        if let (true, Some(name), Some(shape), Some(hosted)) =
                            (kept_check(), c.name, c.shape.clone(), c.hosted.clone())
                        {
                            check = Some(Box::new(Check {
                                name,
                                key: lookup_key,
                                kind: category,
                                shifted,
                                first: c.first,
                                new: c.new,
                                shape,
                                hosted,
                                expected: c.found_hashes.clone(),
                            }));
                        } else {
                            premise(KEPT_READ, || {
                                format!(
                                    "read_into({raw_handle:#x}, {displacement:#x}, {length:#x}) of a change answered from the store"
                                )
                            });
                        }
                        None
                    }
                    Some(c) => {
                        c.open += 1;
                        Some(c.id)
                    }
                    None => {
                        premise(NO_CHANGE, || {
                            format!(
                                "read_into({raw_handle:#x}, {displacement:#x}, {length:#x}) with no change open"
                            )
                        });
                        None
                    }
                }
            }
        };
        let location = memory.at;
        m.buffers.insert(
            location as usize,
            Buffer {
                handle: raw_handle,
                change,
                offset: displacement,
                memory,
                landed: BTreeMap::new(),
                covered: 0,
                failed: false,
                check,
            },
        );
        BUFFERS.fetch_add(1, Relaxed);
        location
    })
}

/// Every read of the handle's open change has been asked for
/// ([`read_into`]): the change is complete when they have all landed, at
/// once if there is none.
pub fn issued(raw_handle: u64) {
    with_mips(|m| {
        if let Err(category) = mip_record(m, raw_handle).map(|_| ()) {
            return premise(category, || format!("issued({raw_handle:#x})"));
        }
        let Ok(r) = record_in(&mut m.slots, raw_handle) else {
            return;
        };
        match r
            .changes
            .iter_mut()
            .rev()
            .find(|this_change| !this_change.issued)
        {
            Some(this_changes) => this_changes.issued = true,
            None => {
                return premise(NO_CHANGE, || {
                    format!("issued({raw_handle:#x}) with no change open")
                });
            }
        }
        advance(&mut m.store, raw_handle, r);
    });
}

/// Whether a read into the handle is still to land (the title's question
/// before it releases or drops: `tex_mip_release_ready_q`,
/// `tex_mip_drop_ready_q` are true when this is false).
pub fn reads_pending(raw_handle: u64) -> bool {
    with_mips(|m| match mip_record(m, raw_handle) {
        Ok(r) => r.changes.iter().any(|change| change.open > 0),
        Err(category) => {
            premise(category, || format!("reads_pending({raw_handle:#x})"));
            false
        }
    })
}

/// The handle is the title's no longer. Its texture is freed when no
/// submission in flight can read it and no slot shows it.
pub fn release(raw_handle: u64) {
    with_mips(|m| {
        let waiting = match mip_record(m, raw_handle) {
            Ok(r) => r.changes.iter().any(|change| change.open > 0),
            Err(category) => return premise(category, || format!("release({raw_handle:#x})")),
        };
        if waiting {
            premise(UNLANDED, || {
                format!(
                    "handle {raw_handle:#x} released with reads still to land (dropped as they land)"
                )
            });
        }
        add(RELEASED, 1);
        if let Ok(r) = record_in(&mut m.slots, raw_handle) {
            let_go(&mut m.store, r);
        }
        free(m, raw_handle);
    });
}

/// The store's textures `r` uses (its found changes', the one it shows) are
/// let go: those no other user holds are kept ([`Store::release`]).
fn let_go(store: &mut Store, record: &Record) {
    for change in record.changes.iter().filter(|change| change.found) {
        if let (Some(name), Some(hosted)) = (change.name, &change.hosted) {
            store.release(name, hosted);
        }
    }
    if let (Some(name), Some((_, _, hosted))) = (record.shown_name, &record.shown) {
        store.release(name, hosted);
    }
}

/// The title's view write for a texture whose memory field is a handle: the
/// arguments of the console's device method 0x230 as the title's view writer
/// built them (`resource` the texture's description, `desc` the view's, with
/// the handle where the address was: words 10 and 11), and the slot. The
/// slot is made at the next submission after the texture's copies; a handle
/// with no texture yet, or not known, gets a null slot.
///
/// # Safety
/// `resource` and `desc` are readable for the call; `slot` is a descriptor
/// slot the title owns, or 0.
pub unsafe extern "system" fn view(
    resource: *const [u32; 14],
    descriptor: *const [u32; 16],
    slot: u64,
) {
    if resource.is_null() || descriptor.is_null() {
        premise(UNKNOWN, || "a view of a handle with no description".into());
        return;
    }
    // SAFETY: the caller's descriptions.
    let (resource, descriptor) =
        unsafe { (resource.read_unaligned(), descriptor.read_unaligned()) };
    view_of(&resource, &descriptor, slot, false);
}

/// [`view`], also for device method 0x230 called with a handle
/// (`via_device`: a view writer the front end does not replace; counted).
pub(crate) fn view_of(resource: &[u32; 14], desc: &[u32; 16], slot: u64, via_device: bool) {
    let _zone = velo_tracy::zone_fine!("mips: a view of a handle");
    let raw_handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    add(if via_device { VIEWS_DEVICE } else { VIEWS }, 1);
    let first = resource::first_mip(desc);
    with_mips(|m| match record(m, raw_handle) {
        Err(category) => premise(category, || {
            format!("a view of {raw_handle:#x} at slot {slot:#x}")
        }),
        Ok(r) => {
            if resource::placed_desc_key(resource) != r.key {
                let (texinfo, class) = (r.range.texinfo, r.range.class);
                premise(OTHER_DESC, || {
                    format!(
                        "a view of handle {raw_handle:#x} (texinfo {texinfo:#x}, class {class:#x}) with description \
                         {resource:x?}, not the handle's {:x?}",
                        r.key
                    )
                });
            }
            // Levels below those shown that a change still on its way
            // brings: the title swapped them in before their reads landed.
            if let Some((displayed, ..)) = r.shown
                && first < displayed
                && r.changes.iter().any(|change| change.first <= first)
            {
                premise(UNLANDED, || {
                    format!(
                        "a view of handle {raw_handle:#x} from level {first}, whose reads have not all landed (shown from {displayed})"
                    )
                });
            }
        }
    });
    if slot != 0 {
        descriptor::write_mip_view(slot, View::placed(false, *resource, *desc));
    }
}

/// Where a storage request's destination `[at, at + len)` lies.
pub enum Destination {
    /// In title memory (none of this module's).
    Title,
    /// Inside a transient buffer ([`read_into`]): written there, in the
    /// memory the hold keeps until the request has ended ([`landed`]).
    Buffer(Hold),
    /// At a handle, or partly inside a buffer: no memory to write (counted,
    /// said once).
    Refused,
}

/// Where the storage queue writes a request's bytes, asked when the request
/// is enqueued and kept with it to its end (`velo_hle` dstorage
/// `enqueue_request`, `into_destination`, [`landed`]): from then on the
/// request names the memory, so a buffer's memory is held from then on.
pub fn destination(location: usize, length: usize) -> Destination {
    if is_handle(location as u64) {
        premise(OUTSIDE, || {
            format!("a read names {location:#x}+{length:#x}: a handle, as its destination")
        });
        return Destination::Refused;
    }
    if BUFFERS.load(Relaxed) == 0 {
        return Destination::Title;
    }
    let finish = location.saturating_add(length);
    let located = with_mips(|m| {
        let earlier = m
            .buffers
            .range(..=location)
            .next_back()
            .filter(|&(&left, right)| left + right.memory.len > location);
        let later = m
            .buffers
            .range(location..finish)
            .next()
            .filter(|&(&item, _)| item > location);
        match (earlier, later) {
            (Some((&left, right)), None) if finish <= left + right.memory.len => {
                Some(Destination::Buffer(Hold {
                    memory: right.memory.clone(),
                    from: location - left,
                    len: length,
                }))
            }
            (None, None) => Some(Destination::Title),
            _ => None,
        }
    });
    located.unwrap_or_else(|| {
        premise(OUTSIDE, || {
            format!("a read into {location:#x}+{length:#x} runs past a mip handle's buffer")
        });
        Destination::Refused
    })
}

/// Adds `[from, to)` to `landed` (a buffer's pieces landed: disjoint ranges,
/// start to end), joined with those it meets or touches: the bytes it adds
/// to those covered, and whether it meets bytes already landed.
fn cover(landed: &mut BTreeMap<usize, usize>, origin: usize, destination: usize) -> (usize, bool) {
    let joined: Vec<(usize, usize)> = landed
        .range(..=destination)
        .rev()
        .take_while(|&(_, &finish)| finish >= origin)
        .map(|(&s, &e)| (s, e))
        .collect();
    let (mut begin, mut finish, mut earlier, mut twice) = (origin, destination, 0, false);
    for (s, e) in joined {
        landed.remove(&s);
        twice |= s < destination && e > origin;
        earlier += e - s;
        begin = begin.min(s);
        finish = finish.max(e);
    }
    landed.insert(begin, finish);
    (finish - begin - earlier, twice)
}

/// A storage request into `into` ended, `ok` or failed (`velo_hle`
/// dstorage, on the worker, before the status entry after it is written).
/// If that lies in a transient buffer, the bytes it names are landed; the
/// buffer whose every byte has then landed is detiled here and its uploads
/// queued, and the changes this completes are completed here. The request's
/// hold on the buffer's memory goes at the end.
pub fn landed(into: Destination, succeeded: bool) {
    let Destination::Buffer(hold) = into else {
        return;
    };
    if hold.len == 0 {
        return;
    }
    // The buffer, once all its bytes have landed, with what its change
    // needs for the detiling (or, a read for the check, the found texture).
    enum Work {
        Change {
            id: u64,
            shape: Arc<Shape>,
            hosted: Arc<Hosted>,
            new: (u32, u32),
            cpu: bool,
            image: Image,
            origin: (Kind, bool),
        },
        Check(Box<Check>, Image),
    }
    type Image = Option<(Option<Layout>, u32)>;
    let complete = with_mips(|m| {
        // The hold keeps the memory, so no other buffer starts at its
        // address: the entry there, if any, is the hold's buffer. None: every
        // byte of it had landed before, all this request's among them.
        let begin = hold.memory.at as usize;
        let (from, length) = (hold.from, hold.len);
        let Some(this_buffer) = m.buffers.get_mut(&begin) else {
            premise(OUTSIDE, || {
                format!(
                    "a request of {length:#x} bytes at {from:#x} of a buffer at {begin:#x} landed after all its bytes had"
                )
            });
            return None;
        };
        let size = this_buffer.memory.len;
        if from + length > size {
            // (Not by `destination`, which refuses it: its bytes are not
            // counted.)
            let raw_handle = this_buffer.handle;
            premise(OUTSIDE, || {
                format!(
                    "a request of {length:#x} bytes at {from:#x} of handle {raw_handle:#x}'s buffer of {size:#x} runs past it"
                )
            });
            return None;
        }
        let (added, twice) = cover(&mut this_buffer.landed, from, from + length);
        this_buffer.covered += added;
        this_buffer.failed |= !succeeded;
        if twice {
            let raw_handle = this_buffer.handle;
            premise(OUTSIDE, || {
                format!(
                    "a request of {length:#x} bytes at {from:#x} of handle {raw_handle:#x}'s buffer of {size:#x} brings bytes \
                     that had landed (requests that overlap): counted once"
                )
            });
        }
        if this_buffer.covered < size {
            return None;
        }
        let mut remove_result = m.buffers.remove(&begin)?;
        BUFFERS.fetch_sub(1, Relaxed);
        let raw_handle = remove_result.handle;
        if remove_result.failed {
            premise(UNLANDED, || {
                format!(
                    "a read into handle {raw_handle:#x}'s buffer failed: its levels are not uploaded"
                )
            });
        }
        // A read for the check alone: compared whether the handle lives or
        // not, with no change to wait for it.
        if let Some(check) = remove_result.check.take() {
            if remove_result.failed {
                return None;
            }
            let picture = (check.shifted && check.first > 0)
                .then(|| (shifted_layout(&check.key, check.first), check.first));
            return Some((remove_result, Work::Check(check, picture)));
        }
        let Ok(r) = record_in(&mut m.slots, raw_handle) else {
            return None;
        };
        let identifier = remove_result.change?;
        let cpu = r.range.cpu_read;
        let origin = (r.range.kind, r.range.shifted);
        let position_result = r
            .changes
            .iter()
            .position(|this_change| this_change.id == identifier)?;
        let this_change = &r.changes[position_result];
        if let (Some(shape), Some(hosted), false) = (
            this_change.shape.clone(),
            this_change.hosted.clone(),
            remove_result.failed,
        ) {
            let picture = (r.range.shifted && this_change.first > 0)
                .then(|| (shifted_layout(&r.key, this_change.first), this_change.first));
            let updated = read_levels(
                r,
                this_change,
                &shape,
                remove_result.offset,
                remove_result.memory.len,
            );
            return Some((
                remove_result,
                Work::Change {
                    id: identifier,
                    shape,
                    hosted,
                    new: updated,
                    cpu,
                    image: picture,
                    origin,
                },
            ));
        }
        // (Nothing to detile: the change goes on without it.)
        r.changes[position_result].open -= 1;
        advance(&mut m.store, raw_handle, r);
        None
    });
    let Some((second, workload)) = complete else {
        return;
    };
    let raw_handle = second.handle;
    let shifted_image = |picture: Image| match picture {
        Some((Some(layout), first)) => Some((layout, first)),
        Some((None, first)) => {
            premise(PLACE, || {
                format!(
                    "the layout library knows no console layout of handle {raw_handle:#x}'s description shifted to level \
                     {first}: its read is detiled by the full one"
                )
            });
            None
        }
        None => None,
    };
    // SAFETY: every byte of it has landed.
    let raw_bytes = unsafe { second.memory.bytes() };
    let (identifier, d, shape, updated, origin) = match workload {
        Work::Check(check, picture) => {
            let picture = shifted_image(picture);
            let detile_result = detile(
                &check.shape,
                &check.hosted,
                check.new,
                second.offset,
                raw_bytes,
                false,
                picture.as_ref(),
                DETILED_BYTES,
                true,
                false,
            );
            // (Its upload is not queued: the found texture stays as it is.)
            compare(&check, raw_handle, &detile_result.hashes);
            return;
        }
        Work::Change {
            id: identifier,
            shape,
            hosted,
            new: updated,
            cpu,
            image: picture,
            origin,
        } => {
            let picture = shifted_image(picture);
            let detile_result = detile(
                &shape,
                &hosted,
                updated,
                second.offset,
                raw_bytes,
                cpu,
                picture.as_ref(),
                DETILED_BYTES,
                kept_check(),
                true,
            );
            if (detile_result.upload.is_some() || detile_result.untile.is_some())
                && mips_precreate_enabled()
            {
                let _ = hosted.texture(Maker::Thread);
            }
            (identifier, detile_result, shape, updated, origin)
        }
    };
    if d.misplaced {
        let (displacement, size) = (second.offset, second.memory.len);
        premise(PLACE, || {
            format!(
                "a read {displacement:#x}+{size:#x} of handle {raw_handle:#x} does not hold whole the levels {}..{} it brings where \
                 the layout puts them (size {:#x}, slice size {:#x}, {} slices, {:?}, thick {}, {} samples): what it \
                 does not hold whole is not uploaded",
                updated.0,
                updated.1,
                shape.layout().size,
                shape.layout().slice_size,
                shape.layout().slices,
                shape.layout().desc.dimension,
                shape.layout().thick,
                shape.layout().desc.samples,
            )
        });
    }
    // The buffer goes here, its bytes in upload memory: the map's reference
    // to its memory with it, which the memory outlives while a request still
    // holds it.
    drop(second);
    with_mips(|m| {
        let Ok(r) = record_in(&mut m.slots, raw_handle) else {
            return;
        };
        // Queued under the handles' lock, before a completion it allows.
        if d.upload.is_some() || d.untile.is_some() {
            OPS.publish(d.upload.into_iter().chain(d.untile), || {});
        }
        for (slice, picture) in d.cpu {
            r.cpu_slices.insert(slice, picture);
        }
        if r.range.cpu_read && r.cpu_image.is_none() {
            r.cpu_image = cpu_image_of(r, &shape);
        }
        let Some(this_changes) = r
            .changes
            .iter_mut()
            .find(|this_change| this_change.id == identifier)
        else {
            return;
        };
        let layout = shape.layout();
        let slices = if layout.desc.dimension == velo_formats::texture::Dimension::Tex3d {
            1
        } else {
            layout.slices
        };
        record_pieces(this_changes, updated, slices, d.done);
        this_changes.hashes.extend(
            d.hashes
                .into_iter()
                .map(|(piece, digest)| (piece, (digest, origin.0, origin.1))),
        );
        this_changes.open -= 1;
        advance(&mut m.store, raw_handle, r);
    });
}

/// Whole-texture 2D metadata for a streamed mip buffer eligible for `NVTEX1`
/// request-log recording (`VELO_NVTEX_RECORD`) or zero-detile store bypass
/// (`VELO_NVTEX_STORE`).
#[derive(Debug, Clone, Copy)]
pub struct NvTexBufferMeta {
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub mips: u32,
    pub swizzle_mode: u32,
    pub tiled_size: u64,
    pub cpu_read: bool,
}

/// Inspects a DirectStorage `Hold` into a transient mip buffer and returns its
/// 2D whole-texture metadata if eligible for `NVTEX1` record/bypass.
///
/// Callers should gate this behind `crate::nvtex_store::is_active()` so
/// default-OFF runs take zero locks.
pub fn nvtex_buffer_meta(hold: &Hold) -> Option<NvTexBufferMeta> {
    if hold.from != 0 || hold.len == 0 || hold.len != hold.memory.len {
        return None;
    }
    let begin = hold.memory.at as usize;
    with_mips(|m| {
        let buffer = m.buffers.get(&begin)?;
        if buffer.offset != 0 || buffer.covered != 0 || buffer.failed || buffer.check.is_some() {
            return None;
        }
        let identifier = buffer.change?;
        let record_in_result = record_in(&mut m.slots, buffer.handle).ok()?;
        let this_changes = record_in_result
            .changes
            .iter()
            .find(|this_change| this_change.id == identifier)?;
        let shape = this_changes.shape.as_ref()?;
        let hosted = this_changes.hosted.as_ref()?;
        let format = hosted.desc().Format.0 as u32;
        if texture::format(format).is_none() {
            return None;
        }
        let layout = if record_in_result.range.shifted && this_changes.first > 0 {
            shifted_layout(&record_in_result.key, this_changes.first)?
        } else {
            shape.layout().clone()
        };
        if layout.desc.dimension != velo_formats::texture::Dimension::Tex2d
            || layout.slices != 1
            || layout.desc.samples != 1
            || layout.thick
            || !layout.addressable()
            || (buffer.memory.len as u64) < layout.size
        {
            return None;
        }
        Some(NvTexBufferMeta {
            format,
            width: layout.desc.width,
            height: layout.desc.height,
            mips: layout.mips.len() as u32,
            swizzle_mode: layout.desc.swizzle.0,
            tiled_size: layout.size,
            cpu_read: record_in_result.range.cpu_read,
        })
    })
}

/// Attempts to satisfy a whole-texture streamed mip buffer directly from the
/// active `NVTEX1` store (`VELO_NVTEX_STORE`), bypassing archive read, zlib
/// inflate, BCPack decode, and Xbox `Layout::detile` / `untile_sw4kb`.
///
/// Returns `true` iff every requested mip level was verified, copied into D3D12
/// upload memory, and published on `OPS` (completing the transient buffer
/// identically to [`landed`]). Returns `false` on miss, disabled store,
/// footprint mismatch, or any integrity error — leaving `m.buffers` completely
/// untouched so the caller fails closed cleanly to the stock Xbox path.
pub fn try_land_from_nvtex(hold: &Hold, lookup_key: &TextureKey, had_bcpack: bool) -> bool {
    let Some(store) = nvtex_store::global_store() else {
        return false;
    };
    if hold.from != 0 || hold.len == 0 || hold.len != hold.memory.len || kept_check() {
        return false;
    }
    let begin = hold.memory.at as usize;

    // Phase 1: brief metadata snapshot without mutating `m.buffers`.
    let option = with_mips(|m| {
        let this_buffer = m.buffers.get(&begin)?;
        if this_buffer.offset != 0
            || this_buffer.covered != 0
            || this_buffer.failed
            || this_buffer.check.is_some()
        {
            return None;
        }
        let raw_handle = this_buffer.handle;
        let identifier = this_buffer.change?;
        let record_in_result = record_in(&mut m.slots, raw_handle).ok()?;
        if record_in_result.range.cpu_read {
            return None;
        }
        let this_changes = record_in_result
            .changes
            .iter()
            .find(|this_change| this_change.id == identifier)?;
        let (shape, hosted) = (this_changes.shape.clone()?, this_changes.hosted.clone()?);
        let (layout, shift) = if record_in_result.range.shifted && this_changes.first > 0 {
            (
                shifted_layout(&record_in_result.key, this_changes.first)?,
                this_changes.first,
            )
        } else {
            (shape.layout().clone(), 0)
        };
        if layout.desc.dimension != velo_formats::texture::Dimension::Tex2d
            || layout.slices != 1
            || layout.desc.samples != 1
            || layout.thick
            || !layout.addressable()
            || (this_buffer.memory.len as u64) < layout.size
        {
            return None;
        }
        Some((
            raw_handle,
            identifier,
            shape,
            hosted,
            this_changes.new,
            layout,
            shift,
        ))
    });
    let Some((raw_handle, identifier, shape, hosted, updated, layout, shift)) = option else {
        return false;
    };

    // Phase 2: lock-free NVTEX1 lookup, BLAKE3 verification, footprint check,
    // and direct copy into D3D12 upload memory.
    let (record, linear) = match store.lookup_verified(lookup_key) {
        LookupResult::Miss => {
            nvtex_store::record_miss();
            return false;
        }
        LookupResult::CorruptOrUnsupported(reason) => {
            nvtex_store::record_corrupt_fallback(&reason);
            return false;
        }
        LookupResult::Hit {
            entry: record,
            linear,
        } => (record, linear),
    };

    let levels_start = updated.0.max(shift);
    let levels_end = updated.1.min(layout.desc.mips + shift);
    if levels_start >= levels_end {
        nvtex_store::record_miss();
        return false;
    }

    let mut pieces = Vec::with_capacity((levels_end - levels_start) as usize);
    let mut total = 0u64;
    for level in levels_start..levels_end {
        let mip_in_store = level - shift;
        let Some(fp) = record.footprints.get(mip_in_store as usize) else {
            nvtex_store::record_corrupt_fallback("missing NVTEX1 mip footprint");
            return false;
        };
        let Some(sub) = subresource(&shape, &hosted, level, 0) else {
            nvtex_store::record_miss();
            return false;
        };
        let Some((mut f, table_rows, row_bytes, n)) = footprint(hosted.desc(), sub) else {
            nvtex_store::record_miss();
            return false;
        };
        if fp.mip_level != mip_in_store
            || fp.height_blocks != table_rows
            || u64::from(fp.width_blocks) * u64::from(layout.desc.element_bytes) != row_bytes
        {
            nvtex_store::record_corrupt_fallback(
                "NVTEX1 mip footprint disagrees with host D3D12 texture",
            );
            return false;
        }
        total = total.next_multiple_of(PLACEMENT);
        f.Offset = total;
        total += n;
        pieces.push((level, sub, f, table_rows, row_bytes, n, *fp));
    }

    let Some((buffer, location, payload)) = texevents::upload_memory(total) else {
        nvtex_store::record_miss();
        return false;
    };

    let mut copies = Vec::with_capacity(pieces.len());
    let mut finished = Vec::with_capacity(pieces.len());
    let mut bytes_served = 0u64;
    for &(level, sub, mut item, table_rows, row_bytes, this_item, ref fp) in &pieces {
        // SAFETY: `upload_memory(total)` allocated `data` for `total` bytes and
        // `f.Offset + n <= total`.
        let copied = unsafe {
            nvtex_store::copy_mip_into_upload(
                fp,
                linear.as_ref(),
                payload.add(item.Offset as usize),
                item.Footprint.RowPitch,
                table_rows,
                row_bytes,
                this_item,
            )
        };
        let Ok(copied) = copied else {
            nvtex_store::record_corrupt_fallback("NVTEX1 copy_mip_into_upload validation failed");
            return false;
        };
        bytes_served += copied;
        finished.push((level, 0u32));
        item.Offset += location;
        copies.push((sub, item));
    }

    if mips_precreate_enabled() {
        let _ = hosted.texture(Maker::Thread);
    }
    let direct_guard =
        untile_sw4kb::background_enabled().then(|| Hosted::begin_direct_write(&hosted));
    let upload_operation = Op::Upload {
        into: hosted,
        buffer,
        copies,
        direct_guard,
    };

    // Phase 3: atomically retire the transient buffer and publish `Op::Upload`.
    let committed = with_mips(|m| {
        if !m.buffers.get(&begin).is_some_and(|this_buffer| {
            this_buffer.covered == 0
                && !this_buffer.failed
                && this_buffer.change == Some(identifier)
        }) {
            return false;
        }
        let Some(_b) = m.buffers.remove(&begin) else {
            return false;
        };
        BUFFERS.fetch_sub(1, Relaxed);
        if let Ok(r) = record_in(&mut m.slots, raw_handle) {
            OPS.publish(iter::once(upload_operation), || {});
            if let Some(this_changes) = r
                .changes
                .iter_mut()
                .find(|this_change| this_change.id == identifier)
            {
                this_changes.done.extend(finished);
                this_changes.open -= 1;
                advance(&mut m.store, raw_handle, r);
            }
        }
        true
    });

    if committed {
        nvtex_store::record_hit(bytes_served, had_bcpack);
    } else {
        nvtex_store::record_miss();
    }
    committed
}

/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;

/// What a buffer's detiling made.
struct Detiled {
    upload: Option<Op>,
    untile: Option<Op>,
    /// The upload memory's mapping, from the start of its buffer (the
    /// footprints' offsets are from there): null with no upload.
    base: *const u8,
    /// The pieces detiled, (level, slice).
    done: Vec<(u32, u32)>,
    /// A level the change brings lies partly in the buffer, or none whole.
    misplaced: bool,
    /// Level 0's slices as plain images, for [`cpu_image`].
    cpu: Vec<(u32, Vec<u8>)>,
    /// Asked for ([`kept_check`]): a hash of each piece detiled, (level,
    /// slice).
    hashes: Vec<((u32, u32), u64)>,
}

/// A hash of a piece detiled into upload memory at `data` (its footprint's
/// offset from there): the bytes of its rows, not the rows' padding.
///
/// # Safety
/// `data` holds the footprint.
unsafe fn piece_hash(
    payload: *const u8,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    table_rows: u32,
    row_bytes: u64,
) -> u64 {
    let mut hasher = blake3::Hasher::new();
    let (table_rows, pitch) = (table_rows as usize, footprint.Footprint.RowPitch as usize);
    for table_row in 0..footprint.Footprint.Depth as usize * table_rows {
        // SAFETY: the caller's.
        hasher.update(unsafe {
            slice::from_raw_parts(
                payload.add(footprint.Offset as usize + table_row * pitch),
                row_bytes as usize,
            )
        });
    }
    let raw_bytes = hasher.finalize();
    u64::from_le_bytes(raw_bytes.as_bytes()[..8].try_into().expect("eight bytes"))
}

/// The console layout of the description `key` shifted to start at level
/// `first`, as the title shifts it (`desc_rewrite_texture_srv_mip_range`
/// 0x144ECC6C6: the width and the height shifted right by `first`, `first`
/// levels fewer).
fn shifted_layout(lookup_key: &[u32; 14], first: u32) -> Option<Layout> {
    let mut this_lookup_key = *lookup_key;
    let width =
        ((u64::from(this_lookup_key[5]) << 32) | u64::from(this_lookup_key[4])) >> (first & 0x3F);
    this_lookup_key[4] = width as u32;
    this_lookup_key[5] = (width >> 32) as u32;
    this_lookup_key[6] >>= first & 0x1F;
    let levels = ((this_lookup_key[7] >> 16) as u16).wrapping_sub(first as u16);
    this_lookup_key[7] = (this_lookup_key[7] & 0xFFFF) | (u32::from(levels) << 16);
    resource::placed_layout(&this_lookup_key)
}

/// Where the layout puts level `level` of slice `slice` in the range's
/// image: `[start, end)`.
fn place(layout: &Layout, level: u32, slice: u32) -> (u64, u64) {
    let mip_level = &layout.mips[level as usize];
    let begin = u64::from(slice) * layout.slice_size + mip_level.offset;
    let extent = match mip_level.tail {
        Some(_) => layout.alignment,
        None => {
            u64::from(mip_level.pitch)
                * u64::from(mip_level.rows)
                * u64::from(layout.desc.element_bytes)
        }
    };
    (begin, begin + extent)
}

/// The subresource of `hosted` (of `shape`) that holds title level `level`
/// of slice `slice`, if it holds it.
fn subresource(shape: &Shape, hosted: &Hosted, level: u32, slice: u32) -> Option<u32> {
    let (base, retained) = shape.levels();
    if level < retained.max(base) {
        return None;
    }
    let descriptor_result = hosted.desc();
    let mips = u32::from(descriptor_result.MipLevels).max(1);
    let slices = if descriptor_result.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(descriptor_result.DepthOrArraySize).max(1)
    };
    (level - base < mips && slice < slices).then_some(slice * mips + level - base)
}

/// The footprint of subresource `sub` of a texture of description `d`, its
/// rows, the bytes of a row with no padding, and its bytes.
fn footprint(
    descriptor: &D3D12_RESOURCE_DESC,
    sub: u32,
) -> Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> {
    let host = host::host()?;
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut table_rows, mut row_bytes, mut raw_bytes) = (0u32, 0u64, 0u64);
    // SAFETY: outputs for one subresource.
    unsafe {
        host.device.GetCopyableFootprints(
            descriptor,
            sub,
            1,
            0,
            Some(&mut footprint),
            Some(&mut table_rows),
            Some(&mut row_bytes),
            Some(&mut raw_bytes),
        );
    }
    (raw_bytes != u64::MAX && raw_bytes > 0)
        .then_some((footprint, table_rows, row_bytes, raw_bytes))
}

/// `layout` with the levels `pieces` names of slice `slice` placed where they
/// lie in a buffer that holds the range's image from `offset`, `len` bytes:
/// one slice of the buffer's size, those levels at their offsets in it (the
/// others at 0, never detiled from it). Its detiling of a level reads the
/// level's bytes where the full layout's would read them in the image.
fn relocated(
    layout: &Layout,
    slice: u32,
    displacement: u64,
    length: u64,
    pieces: &[(u32, u32)],
    shift: u32,
) -> Layout {
    let mut this_layout = layout.clone();
    this_layout.slices = 1;
    this_layout.slice_size = length;
    this_layout.size = length;
    for (level, mip_level) in this_layout.mips.iter_mut().enumerate() {
        mip_level.offset = if pieces.contains(&(level as u32 + shift, slice)) {
            place(layout, level as u32, slice).0 - displacement
        } else {
            0
        };
    }
    this_layout
}

/// Detiles the levels of `new` whose bytes lie whole in a buffer holding the
/// range's image from `offset` (`bytes`) into upload memory, as uploads into
/// `hosted`, of `shape`. A buffer that holds the whole image is detiled by
/// the layout as it is, whatever its kind (a volume's one level set, read
/// whole). A buffer that holds a part of it is cut by the levels' places,
/// for which the layout's slices must be the title's: one after the other,
/// every level of a slice in it (not 3D, thick or several samples).
///
/// `image`: the layout the range's bytes are in and the title level its
/// level 0 is, where that is not the texture's own ([`Range::shifted`]).
/// The bytes detiled are counted in `count`. With `hashes`, each piece
/// detiled is hashed ([`Detiled::hashes`]).
#[allow(clippy::too_many_arguments)]
fn detile(
    shape: &Shape,
    hosted: &Arc<Hosted>,
    updated: (u32, u32),
    displacement: u64,
    raw_bytes: &[u8],
    cpu: bool,
    picture: Option<&(Layout, u32)>,
    count: usize,
    hashes: bool,
    streamed: bool,
) -> Detiled {
    let _zone = velo_tracy::zone!("mips: detile a read");
    let mut detiled = Detiled {
        upload: None,
        untile: None,
        base: ptr::null(),
        done: Vec::new(),
        misplaced: false,
        cpu: Vec::new(),
        hashes: Vec::new(),
    };
    let (layout, shift) = match picture {
        Some((layout, shift)) => (layout, *shift),
        None => (shape.layout(), 0),
    };
    let three_d = layout.desc.dimension == velo_formats::texture::Dimension::Tex3d;
    let length = raw_bytes.len() as u64;
    let finish = displacement + length;
    let entire = displacement == 0 && length >= layout.size;
    if !entire && (layout.thick || three_d || layout.desc.samples != 1) {
        detiled.misplaced = true;
        return detiled;
    }
    let slices = if three_d { 1 } else { layout.slices };
    let mut pieces = Vec::new();
    for level in updated.0.max(shift)..updated.1.min(layout.desc.mips + shift) {
        for slice in 0..slices {
            if entire {
                pieces.push((level, slice));
                continue;
            }
            let (left, right) = place(layout, level - shift, slice);
            if left >= displacement && right <= finish {
                pieces.push((level, slice));
            } else if left < finish && right > displacement {
                detiled.misplaced = true;
            }
        }
    }
    if pieces.is_empty() {
        detiled.misplaced = true;
        return detiled;
    }
    // Each piece's footprint in the upload memory, from its start.
    let mut parts = Vec::with_capacity(pieces.len());
    for &(level, slice) in &pieces {
        let Some(sub) = subresource(shape, hosted, level, slice) else {
            detiled.misplaced = true;
            continue;
        };
        let Some((f, table_rows, row_bytes, n)) = footprint(hosted.desc(), sub) else {
            detiled.misplaced = true;
            continue;
        };
        parts.push((level, slice, sub, f, table_rows, row_bytes, n));
    }
    let untile_mode = if streamed {
        untile_sw4kb::mode()
    } else {
        Mode::Off
    };
    let untile_enabled = untile_mode != Mode::Off;
    if untile_enabled && !cpu && !hashes {
        match untile_mode {
            Mode::Background if hosted.common_layout() => {
                let plans = parts
                    .iter()
                    .filter_map(|&(level, slice, sub, item, table_rows, row_bytes, _)| {
                        untile_sw4kb::plan_mip(
                            layout,
                            level - shift,
                            slice,
                            displacement,
                            raw_bytes.len(),
                            sub,
                            item,
                            table_rows,
                            row_bytes,
                        )
                    })
                    .collect();
                if let Some(prepared) = untile_sw4kb::submit_background(raw_bytes, plans, hosted) {
                    let prepared: BTreeSet<_> = prepared.into_iter().collect();
                    parts.retain(|&(level, slice, sub, item, table_rows, _, _)| {
                        if !prepared.contains(&sub) {
                            return true;
                        }
                        detiled.done.push((level, slice));
                        add(
                            count,
                            u64::from(item.Footprint.RowPitch) * u64::from(table_rows),
                        );
                        false
                    });
                    detiled.untile = Some(Op::BgUntile {
                        into: hosted.clone(),
                    });
                }
            }
            Mode::Background => {}
            Mode::Direct => {
                let plans = parts
                    .iter()
                    .filter_map(|&(level, slice, sub, item, table_rows, row_bytes, _)| {
                        crate::untile_sw4kb::Mip::new(
                            layout,
                            level - shift,
                            slice,
                            displacement,
                            raw_bytes.len(),
                            sub,
                            item,
                            table_rows,
                            row_bytes,
                        )
                    })
                    .collect();
                if let Some(batch) = Batch::prepare(raw_bytes, plans) {
                    let prepared: BTreeSet<_> =
                        batch.copies().map(|(subresource, _)| subresource).collect();
                    parts.retain(|&(level, slice, sub, item, table_rows, _, _)| {
                        if !prepared.contains(&sub) {
                            return true;
                        }
                        detiled.done.push((level, slice));
                        add(
                            count,
                            u64::from(item.Footprint.RowPitch) * u64::from(table_rows),
                        );
                        false
                    });
                    hosted.lock_for_direct();
                    detiled.untile = Some(Op::Untile {
                        into: hosted.clone(),
                        batch,
                    });
                }
            }
            Mode::Off => {}
        }
    }
    if parts.is_empty() {
        return detiled;
    }
    let mut total = 0u64;
    for piece in &mut parts {
        total = total.next_multiple_of(PLACEMENT);
        piece.3.Offset = total;
        total += piece.6;
    }
    let Some((buffer, location, payload)) = texevents::upload_memory(total) else {
        add(NO_UPLOAD, 1);
        return detiled;
    };
    let mut copies = Vec::with_capacity(parts.len());
    let slices: BTreeSet<u32> = parts.iter().map(|this_part| this_part.1).collect();
    for slice in slices {
        // (The title's slice in the layout as it is; the one slice of a
        // relocated one.)
        // Whole reads already use the full layout. Borrow it instead of
        // cloning its mip metadata once per array/cube slice.
        let relocated_layout;
        let (r, in_layout) = if entire {
            (layout, slice)
        } else {
            relocated_layout = relocated(layout, slice, displacement, length, &pieces, shift);
            (&relocated_layout, 0)
        };
        let these: Vec<_> = parts
            .iter()
            .filter(|this_part| this_part.1 == slice)
            .collect();
        let detile_parts: Vec<Part> = these
            .iter()
            .map(|&&(mip_level, _, _, footprint, table_rows, _, _)| Part {
                mip: mip_level - shift,
                slice: in_layout,
                footprint,
                rows: table_rows,
            })
            .collect();
        if !crate::texture::detile_into(r, raw_bytes, payload, &detile_parts) {
            add(NOT_DETILED, 1);
            continue;
        }
        for &&(level, slice, sub, item, table_rows, row_bytes, _) in &these {
            detiled.done.push((level, slice));
            if hashes {
                // SAFETY: the upload memory holds the footprint, written by
                // the detiling just now.
                detiled.hashes.push(((level, slice), unsafe {
                    piece_hash(payload, &item, table_rows, row_bytes)
                }));
            }
            add(
                count,
                u64::from(item.Footprint.RowPitch)
                    * u64::from(table_rows)
                    * u64::from(item.Footprint.Depth),
            );
            let mut this_item = item;
            this_item.Offset += location;
            copies.push((sub, this_item));
        }
        // The title's CPU reads level 0: a plain image of it, tight rows.
        if cpu && these.iter().any(|this_these| this_these.0 == 0) {
            let this_mip = &layout.mips[0];
            let row_bytes = this_mip.width as usize * layout.desc.element_bytes as usize;
            let mut picture = vec![0u8; row_bytes * this_mip.height as usize];
            let slice_bytes = picture.len();
            if r.detile(
                raw_bytes,
                0,
                in_layout,
                &mut picture,
                row_bytes,
                slice_bytes,
            )
            .is_ok()
            {
                detiled.cpu.push((slice, picture));
            }
        }
    }
    if !copies.is_empty() {
        let direct_guard = (streamed && untile_sw4kb::background_enabled())
            .then(|| Hosted::begin_direct_write(hosted));
        if untile_enabled {
            untile_sw4kb::cpu_mips(copies.len() as u64);
        }
        detiled.upload = Some(Op::Upload {
            into: hosted.clone(),
            buffer,
            copies,
            direct_guard,
        });
        detiled.base = payload.wrapping_sub(location as usize).cast_const();
    }
    detiled
}

/// The plain image of level 0 of `r` (of `shape`'s layout), once each of its
/// slices was detiled.
fn cpu_image_of(record: &mut Record, shape: &Shape) -> Option<CpuImage> {
    let layout = shape.layout();
    if (record.cpu_slices.len() as u32) < layout.slices {
        return None;
    }
    let mip_level = layout.mips.first()?;
    let slices = mem::take(&mut record.cpu_slices);
    let raw_bytes: Vec<u8> = slices.into_values().flatten().collect();
    Some(CpuImage {
        bytes: raw_bytes.into(),
        width: layout.desc.width,
        height: layout.desc.height,
        depth: layout.slices,
        row_bytes: mip_level.width * layout.desc.element_bytes,
        rows: mip_level.height,
    })
}

/// Completes `r`'s changes that are complete, oldest first: each only once
/// the one before it is.
fn advance(store: &mut Store, raw_handle: u64, record: &mut Record) {
    while record
        .changes
        .front()
        .is_some_and(|value| value.issued && value.open == 0)
    {
        let Some(c) = record.changes.pop_front() else {
            break;
        };
        complete(store, raw_handle, record, c, exchange);
    }
}

/// The change `c` of `handle` is complete: the levels it keeps are copied on
/// the card from the texture the handle shows into its own, which the
/// handle shows from now on, and the drain makes the slots showing the
/// handle again after those copies. Its texture enters the store if it
/// holds every piece of its levels; the texture shown before is let go
/// ([`Store::release`]). A change found in the store shows its texture with
/// no copy (module comment, "Kept textures": the order).
fn complete(
    store: &mut Store,
    raw_handle: u64,
    record: &mut Record,
    this_change: Change,
    show: impl FnOnce(u64, [u32; 14], u32, Arc<Shape>, Arc<Hosted>, Vec<Op>),
) {
    let (Some(shape), Some(hosted)) = (this_change.shape, this_change.hosted) else {
        return;
    };
    if this_change.found {
        let Some(name) = this_change.name else { return };
        // The texture it shows already: the change's hold is let go.
        if record
            .shown
            .as_ref()
            .is_some_and(|(_, _, h)| Arc::ptr_eq(h, &hosted))
        {
            store.release(name, &hosted);
            return;
        }
        show(
            raw_handle,
            record.key,
            this_change.first,
            shape.clone(),
            hosted.clone(),
            Vec::new(),
        );
        if let (Some(old_name), Some((_, _, previous))) = (record.shown_name, &record.shown) {
            store.release(old_name, previous);
        }
        record.shown = Some((this_change.first, shape, hosted));
        (record.shown_name, record.shown_whole, record.shown_hashes) =
            (Some(name), true, this_change.found_hashes);
        return;
    }
    let layout = shape.layout();
    let three_d = layout.desc.dimension == velo_formats::texture::Dimension::Tex3d;
    let slices = if three_d { 1 } else { layout.slices };
    let missing = missing_pieces(
        &this_change.done,
        (this_change.new.0, this_change.new.1.min(layout.desc.mips)),
        slices,
    );
    if missing > 0 {
        premise(PLACE, || {
            format!(
                "handle {raw_handle:#x}: {missing} of the (level, slice) pieces of levels {}..{} it brings were in no read \
                 whole: not uploaded",
                this_change.new.0, this_change.new.1
            )
        });
    }
    // The levels it holds already, with nothing brought: no change.
    if this_change.new.0 == this_change.new.1
        && record
            .shown
            .as_ref()
            .is_some_and(|(first, ..)| *first == this_change.first)
    {
        return;
    }
    // Whether it will hold every piece of its levels, and their hashes.
    let mut entire = missing == 0;
    let mut hashes = this_change.hashes;
    let mut duplicate = None;
    let retained: Vec<u32> = (this_change.first..layout.desc.mips)
        .filter(|index| !(this_change.new.0..this_change.new.1).contains(index))
        .collect();
    if !retained.is_empty() {
        match &record.shown {
            Some((_, old_shape, previous)) => {
                entire &= record.shown_whole;
                let mut subresources = Vec::new();
                let mut lacking = 0;
                for &level in &retained {
                    for slice in 0..slices {
                        match (
                            subresource(old_shape, previous, level, slice),
                            subresource(&shape, &hosted, level, slice),
                        ) {
                            (Some(origin), Some(destination)) => {
                                subresources.push((origin, destination));
                                if let Some(&h) =
                                    record.shown_hashes.as_ref().and_then(|this_shown_hashes| {
                                        this_shown_hashes.get(&(level, slice))
                                    })
                                {
                                    hashes.insert((level, slice), h);
                                }
                            }
                            _ => lacking += 1,
                        }
                    }
                }
                if lacking > 0 {
                    entire = false;
                    premise(PLACE, || {
                        format!(
                            "handle {raw_handle:#x}: {lacking} pieces of the levels it keeps are not in its texture"
                        )
                    });
                }
                if !subresources.is_empty() {
                    duplicate = Some((previous, subresources));
                }
            }
            None => {
                entire = false;
                premise(PLACE, || {
                    format!(
                        "handle {raw_handle:#x} keeps levels {retained:?} it never held (its first change brought none): not uploaded"
                    )
                });
            }
        }
    }
    // Preserve the complete source for later retained copies if this
    // growth missed a level or slice. Initial 2D uploads can still show.
    if (three_d || record.shown_whole) && (!entire || this_change.first >= layout.desc.mips) {
        return;
    }
    let mut operations = Vec::new();
    if let Some((previous, subresources)) = duplicate {
        add(CARD_COPIES, subresources.len() as u64);
        #[cfg(feature = "diagnostics")]
        add(
            CARD_BYTES,
            subresources
                .iter()
                .map(|&(_, destination)| {
                    footprint(hosted.desc(), destination).map_or(0, |value| value.3)
                })
                .sum(),
        );
        hosted.lock_for_direct();
        hosted.inherit_bg_wait(previous);
        operations.push(Op::Copy {
            from: previous.clone(),
            into: hosted.clone(),
            subresources,
        });
    }
    show(
        raw_handle,
        record.key,
        this_change.first,
        shape.clone(),
        hosted.clone(),
        operations,
    );
    let hashes = kept_check().then(|| Arc::new(hashes));
    let indexed = match this_change.name {
        Some(name) if entire => store
            .enter(name, record.key, &hosted, hashes.clone())
            .then_some(name),
        _ => None,
    };
    if let (Some(old_name), Some((_, _, previous))) = (record.shown_name, &record.shown) {
        store.release(old_name, previous);
    }
    record.shown = Some((this_change.first, shape, hosted));
    (record.shown_name, record.shown_whole, record.shown_hashes) = (indexed, entire, hashes);
}

/// `hosted` (of `shape`, from title level `first`) is `handle`'s texture
/// from now on, after `ops`: the registry's entry and the ops under the
/// queue's lock, so a drain takes both or neither (its making of the
/// handle's slots finds the new entry). A texture no drain has sent waits
/// behind the handle's entry until the drain that takes these ops has
/// sent them (`crate::texevents::handle_shows`, `handle_sent`): that drain
/// finds it waiting, as the registry has it before the ops are queued.
pub(crate) fn exchange(
    raw_handle: u64,
    lookup_key: [u32; 14],
    first: u32,
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    mut operations: Vec<Op>,
) {
    operations.push(Op::Shows {
        handle: raw_handle,
        hosted: hosted.clone(),
    });
    add(EXCHANGED, 1);
    OPS.publish(operations, || {
        texevents::handle_shows(raw_handle, lookup_key, first, shape, hosted)
    });
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::resource;

    fn texture(slices: u32) -> Record {
        // RGBA8 with seven mip levels, SW_64KB_S.
        let lookup_key = [
            3,
            0,
            0,
            0,
            64,
            0,
            64,
            (7 << 16) | slices,
            28,
            1,
            0,
            0x109,
            0,
            0,
        ];
        let layout = resource::placed_layout(&lookup_key).unwrap();
        Record {
            range: Range {
                kind: Kind::InPlace,
                texinfo: 0,
                class: 0,
                desc: lookup_key,
                first: 2,
                size: layout.size,
                cpu_read: false,
                shifted: false,
                content: Some(Content { path: 3, index: 2 }),
            },
            key: lookup_key,
            shown: None,
            shown_name: None,
            shown_whole: false,
            shown_hashes: None,
            target: 2,
            changes: VecDeque::new(),
            next_change: 0,
            cpu_slices: BTreeMap::new(),
            cpu_image: None,
            loaded: None,
        }
    }

    fn publish(store: &mut Store, record: &mut Record) {
        let change = record.changes.pop_front().unwrap();
        complete(
            store,
            HANDLE,
            record,
            change,
            |_, _, _, _, _, operations| assert!(operations.is_empty()),
        );
    }

    #[test]
    fn a_full_in_place_read_repairs_an_incomplete_or_coarser_texture() {
        for (slices, partial) in [(1, true), (2, true), (1, false)] {
            let mut store = Store::default();
            let mut texture_result = texture(slices);
            let levels = levels_of(&texture_result);
            open_change(&mut store, &mut texture_result, 2, (2, levels));
            let initial = texture_result.changes.front_mut().unwrap();
            initial.done.extend(
                (2..levels)
                    .flat_map(|index| (0..slices).map(move |this_index| (index, this_index))),
            );
            if partial {
                initial.done.remove(&(levels - 1, slices - 1));
            }
            publish(&mut store, &mut texture_result);
            assert_eq!(texture_result.shown.as_ref().unwrap().0, 2);
            assert_eq!(texture_result.shown_whole, !partial);
            if !partial {
                // A failed growth left the previous target ahead of the shown base.
                texture_result.target = 1;
            }

            let delta = level_delta(&texture_result, 0);
            open_change(&mut store, &mut texture_result, 0, delta);
            let front_result = texture_result.changes.front().unwrap();
            let shape = front_result.shape.clone().unwrap();
            let raw_bytes = shape.layout().size as usize;
            assert_eq!(
                read_levels(&texture_result, front_result, &shape, 0, raw_bytes - 1),
                delta
            );
            let updated = read_levels(&texture_result, front_result, &shape, 0, raw_bytes);
            assert_eq!(updated, (0, levels));

            let mut pieces: Vec<_> = (0..levels)
                .flat_map(|index| (0..slices).map(move |this_index| (index, this_index)))
                .collect();
            let latest = pieces.pop().unwrap();
            let front_mut_result = texture_result.changes.front_mut().unwrap();
            record_pieces(front_mut_result, updated, slices, pieces);
            assert_eq!(front_mut_result.new, delta);
            record_pieces(front_mut_result, updated, slices, vec![latest]);
            assert_eq!(front_mut_result.new, updated);

            publish(&mut store, &mut texture_result);
            assert!(texture_result.shown_whole);
            assert_eq!(texture_result.shown.as_ref().unwrap().0, 0);
        }
    }

    #[test]
    fn incomplete_growth_keeps_the_complete_texture_and_its_store_entry() {
        let mut store = Store::default();
        let mut texture_result = texture(2);
        let levels = levels_of(&texture_result);
        open_change(&mut store, &mut texture_result, 2, (2, levels));
        texture_result
            .changes
            .front_mut()
            .unwrap()
            .done
            .extend((2..levels).flat_map(|index| [(index, 0), (index, 1)]));
        publish(&mut store, &mut texture_result);
        let previous = texture_result.shown.as_ref().unwrap().2.clone();
        let name = texture_result.shown_name.unwrap();

        let delta = level_delta(&texture_result, 1);
        assert_eq!(delta, (1, 2));
        open_change(&mut store, &mut texture_result, 1, delta);
        texture_result
            .changes
            .front_mut()
            .unwrap()
            .done
            .insert((1, 0));
        let growth = texture_result.changes.pop_front().unwrap();
        complete(
            &mut store,
            HANDLE,
            &mut texture_result,
            growth,
            |_, _, _, _, _, _| panic!("published partial growth"),
        );

        assert!(
            texture_result.shown_whole
                && Arc::ptr_eq(&texture_result.shown.as_ref().unwrap().2, &previous)
        );
        assert_eq!(texture_result.shown_name, Some(name));
        assert_eq!(store.by_name[&name].users, 1);
    }
}

/// A plain image of a texture's level ([`cpu_image`]: level 0;
/// [`level_image`]: the level asked for): tight rows (of blocks for a
/// block-compressed format), slices in order.
#[derive(Clone, Debug)]
pub struct CpuImage {
    pub bytes: Arc<[u8]>,
    /// The level's width and height in texels, and its depth (a volume's)
    /// or slices.
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The bytes of one row (of blocks) in `bytes`, and the rows of a slice.
    pub row_bytes: u32,
    pub rows: u32,
}

/// The plain image of level 0 kept for a handle handed out with
/// [`Range::cpu_read`]; none while level 0 has not been detiled for it.
pub fn cpu_image(raw_handle: u64) -> Option<CpuImage> {
    with_mips(|m| match mip_record(m, raw_handle) {
        Ok(r) => r.cpu_image.clone(),
        Err(category) => {
            premise(category, || format!("cpu_image({raw_handle:#x})"));
            None
        }
    })
}

// ---------------------------------------------------------------------------
// Kept textures (module comment).

/// Frames after a drop when its bytes are taken to be free space of the
/// heaps by the allocator's own count: the slots that showed the texture keep it for up to
/// `crate::texevents`' two frames of linger, and its memory goes when the
/// submissions running at the drop have finished (`crate::host::retire`).
const GOING_FRAMES: u64 = 3;

fn going_at(finished: u64, frame: u64, started: u64, location: u64) -> bool {
    finished < started || frame < location + GOING_FRAMES
}

fn free_block_bytes(
    large: bool,
    raw_bytes: impl FnOnce() -> Option<[u64; 2]>,
    empty: impl FnOnce() -> u64,
) -> Option<u64> {
    if large {
        raw_bytes().map(|[heaps, claimed]| heaps.saturating_sub(claimed))
    } else {
        Some(empty())
    }
}

fn kept_deficit(requested: u64, going: u64, empty: u64) -> u64 {
    requested.saturating_sub(going.saturating_add(empty))
}

#[cfg(test)]
mod ledger_credit_tests {
    use super::*;

    #[test]
    fn holes_in_used_blocks_are_not_credited_as_free() {
        let gib = 1u64 << 30;
        let requested = 64 << 20;
        assert_eq!(kept_deficit(requested, 0, 0), requested);
        assert_eq!(kept_deficit(requested, 16 << 20, 0), 48 << 20);
        assert_eq!(kept_deficit(requested, 16 << 20, 48 << 20), 0);
        assert_eq!(kept_deficit(requested, gib, gib), 0);
        assert_eq!(kept_deficit(requested, u64::MAX, 1), 0);
    }

    #[test]
    fn a_large_card_keeps_crediting_holes_and_a_smaller_one_only_empty_blocks() {
        let heaps_and_taken = || Some([512 << 20, 448 << 20]);
        assert_eq!(
            free_block_bytes(true, heaps_and_taken, || 32 << 20),
            Some(64 << 20)
        );
        assert_eq!(
            free_block_bytes(false, heaps_and_taken, || 32 << 20),
            Some(32 << 20)
        );
        assert_eq!(free_block_bytes(true, || None, || 32 << 20), None);
        assert_eq!(
            free_block_bytes(false, || None, || 32 << 20),
            Some(32 << 20)
        );
    }

    #[test]
    fn going_bytes_follow_the_queue_and_prune_from_the_front() {
        let mut store = Store::default();
        store.push_going(10, 100, 4 << 20);
        store.push_going(11, 101, 8 << 20);
        store.push_going(12, 103, 16 << 20);
        assert_eq!(store.going_bytes, 28 << 20);
        store.prune_going(9, 200);
        assert_eq!((store.going.len(), store.going_bytes), (3, 28 << 20));
        store.prune_going(11, 104);
        assert_eq!((store.going.len(), store.going_bytes), (1, 16 << 20));
        store.prune_going(12, 106);
        assert_eq!((store.going.len(), store.going_bytes), (0, 0));
        store.prune_going(12, 106);
        assert_eq!(store.going_bytes, 0);
    }

    #[test]
    fn going_bytes_stay_equal_to_the_sum_of_what_is_going() {
        let mut store = Store::default();
        for index in 0..1_000u64 {
            store.push_going(index, index, (index % 7 + 1) << 20);
            if index % 3 == 0 {
                store.prune_going(index / 2, index);
            }
            assert_eq!(
                store.going_bytes,
                store
                    .going
                    .iter()
                    .map(|this_going| this_going.2)
                    .sum::<u64>()
            );
        }
    }

    #[test]
    fn compaction_moves_only_what_the_destination_holds() {
        assert!(destination_fits(64 << 20, Some(64 << 20)));
        assert!(!destination_fits(64 << 20, Some((64 << 20) + 1)));
        assert!(!destination_fits(64 << 20, None));
        assert!(!destination_fits(0, Some(1)));
    }

    #[test]
    fn the_handles_lock_marks_its_thread_and_restores_on_release() {
        assert!(!held_here());
        with_mips(|_| assert!(held_here()));
        assert!(!held_here());
        hold_telemetry_lock_for_test(|| {
            assert!(held_here());
            std::thread::scope(|s| {
                s.spawn(|| {
                    assert!(!held_here());
                    trim_kept_now();
                });
            });
        });
        assert!(!held_here());
    }
}

#[cfg(test)]
#[test]
fn dropped_mips_count_until_age_and_submission_have_both_passed() {
    assert!(!going_at(42, 103, 42, 100));
    assert!(going_at(41, 103, 42, 100));
    assert!(going_at(42, 102, 42, 100));
}

/// A texture of the store.
struct Stored {
    hosted: Arc<Hosted>,
    /// The description it is of: a name found with another is not taken.
    key: [u32; 14],
    /// The handles that show it and the open changes that took it; none:
    /// kept, at `since` in [`Store::kept`], of `bytes`.
    users: u32,
    since: u64,
    bytes: u64,
    /// Packed `crate::host::moment()` when this texture became kept (`users == 0`).
    kept_moment: u64,
    /// True if this kept texture was previously evicted by proactive trim and re-requested.
    back: bool,
    /// With [`kept_check`]: its pieces' hashes.
    hashes: Option<Arc<Hashes>>,
}

static KEPT_BYTES_APPROX: AtomicU64 = AtomicU64::new(0);
const TRIMMED_RECENT_CAP: usize = 2048;

/// Every complete mip texture on the card by its name (module comment,
/// "Kept textures"). Under the handles' lock.
#[derive(Default)]
struct Store {
    by_name: HashMap<Name, Stored>,
    /// The kept side, least recently kept first: by when, the name.
    kept: BTreeMap<u64, Name>,
    tick: u64,
    kept_bytes: u64,
    /// Recently proactively-trimmed kept textures (`Name -> trimmed_moment`)
    /// for `made_again` thrash-backoff feedback.
    trimmed_recent: HashMap<Name, u64>,
    /// Bytes dropped that the system may count still: submissions started
    /// and the frame at the drop, the bytes.
    going: VecDeque<(u64, u64, u64)>,
    going_bytes: u64,
    /// The frame of the last look at the card's memory ([`Store::trim`]).
    looked: Option<u64>,
    recheck: bool,
    /// The kept-side ceiling at that look (zero without a budget).
    limit: u64,
    again: Guard,
    passes: (u64, usize),
}

impl Store {
    /// The texture of `name` for a change of a handle of description `key`
    /// (texinfo `texinfo`, for the premise), now one of its users, with its
    /// hashes; none: not on the card (counted).
    fn find(
        &mut self,
        name: Name,
        lookup_key: &[u32; 14],
        texinfo: usize,
    ) -> Option<(Arc<Hosted>, Option<Arc<Hashes>>)> {
        let Some(s) = self.by_name.get_mut(&name) else {
            add(NOT_FOUND, 1);
            if let Some(trimmed_at) = self.trimmed_recent.remove(&name) {
                trim::made_again(crate::cardmem::trim::Kind::Mips, trimmed_at);
                self.trimmed_recent.insert(name, 0);
            }
            if self.again.active() {
                let limit = keptagain::limit(self.kept.len());
                self.again.asked(
                    (name.path, name.index, name.first),
                    keptagain::now_ms(),
                    limit,
                );
            }
            return None;
        };
        if s.key != *lookup_key {
            let another = s.key;
            premise(KEPT_OTHER_DESC, || {
                format!(
                    "{name:?} (texinfo {texinfo:#x}) asked for with description {lookup_key:x?}; the store's is of {another:x?}"
                )
            });
            add(NOT_FOUND, 1);
            return None;
        }
        if s.hosted.unmade() {
            add(NOT_FOUND, 1);
            return None;
        }
        if s.users == 0 {
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            KEPT_BYTES_APPROX.store(self.kept_bytes, Relaxed);
            add(FROM_KEPT, 1);
        } else {
            add(FROM_SHOWN, 1);
        }
        s.users += 1;
        let located = (s.hosted.clone(), s.hashes.clone());
        if self.again.active() {
            self.again
                .found((name.path, name.index, name.first), keptagain::now_ms());
        }
        self.hold_share();
        Some(located)
    }

    /// `hosted`, a complete texture of `name` that a handle shows from now
    /// on, made by a change that was not found: the store's, with that
    /// handle its user, unless a texture of the name has users already (it
    /// was read again while another was on its way: shown, not indexed). A
    /// kept one of the name is dropped for it.
    fn enter(
        &mut self,
        name: Name,
        lookup_key: [u32; 14],
        hosted: &Arc<Hosted>,
        hashes: Option<Arc<Hashes>>,
    ) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                add(NOT_INDEXED, 1);
                return false;
            }
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            KEPT_BYTES_APPROX.store(self.kept_bytes, Relaxed);
            add(SUPERSEDED, 1);
        }
        let back = match self.trimmed_recent.remove(&name) {
            Some(0) => true,
            Some(trimmed_at) => {
                trim::made_again(crate::cardmem::trim::Kind::Mips, trimmed_at);
                true
            }
            None => false,
        };
        self.by_name.insert(
            name,
            Stored {
                hosted: hosted.clone(),
                key: lookup_key,
                users: 1,
                since: 0,
                bytes: 0,
                kept_moment: 0,
                back,
                hashes,
            },
        );
        self.hold_share();
        true
    }

    /// One user of `name`'s texture `hosted` lets it go (a handle released,
    /// another texture shown in its place, a found change discarded). With
    /// none left it is kept, if the host made it; else it leaves the store.
    fn release(&mut self, name: Name, hosted: &Arc<Hosted>) {
        let Some(s) = self
            .by_name
            .get_mut(&name)
            .filter(|item| Arc::ptr_eq(&item.hosted, hosted))
        else {
            return;
        };
        s.users = s.users.saturating_sub(1);
        if s.users > 0 {
            return;
        }
        let Some(raw_bytes) = s.hosted.bytes() else {
            self.by_name.remove(&name);
            return;
        };
        self.tick += 1;
        (s.since, s.bytes, s.kept_moment) = (self.tick, raw_bytes, host::moment());
        self.kept.insert(self.tick, name);
        self.kept_bytes += raw_bytes;
        KEPT_BYTES_APPROX.store(self.kept_bytes, Relaxed);
        add(KEPT_ENTERED, 1);
        self.trim();
    }

    /// Drops kept textures, least recently kept first, until the host
    /// textures' heaps have the free space the card's budget asks for
    /// (module comment, "The limit"; the bytes dropped whose textures may
    /// not have gone yet count as free). With no budget reported, nothing
    /// is kept. The card is queried once a frame. The ceiling is enforced
    /// at every keep because a frame can release tens of textures.
    fn trim(&mut self) {
        self.trim_inner(false);
    }

    fn trim_forced(&mut self) {
        self.trim_inner(true);
    }

    fn trim_inner(&mut self, force: bool) {
        if self.kept.is_empty() {
            return;
        }
        let frame = frame::current();
        if self.again.active() {
            self.hold_share();
            HOLDING.store(self.again.holding() as u64, Relaxed);
        }
        let ram_limited =
            self.limit == KEPT_LARGE_CARD && kept_cap().is_none() && !kept_large_card_ram_ok();
        if should_skip_look(force, self.looked, frame, ram_limited) {
            self.trim_to_limit(frame);
            return;
        }
        self.looked = Some(frame);
        let finished = host::finished();
        self.prune_going(finished, frame);
        let Some(f) = cardmem::figures() else {
            premise(KEPT_NO_BUDGET, || {
                "the system reports no budget for the card's memory: nothing is kept".into()
            });
            self.limit = 0;
            self.trim_to_limit(frame);
            return;
        };
        self.recheck = cardmem::empty_trim_pending();
        let dedicated = heaps::host_vram().unwrap_or(0);
        self.limit = kept_limit(
            f.target(),
            kept_cap(),
            heaps::large_card(dedicated) && kept_large_card_ram_ok(),
            dedicated,
        );
        self.trim_to_limit(frame);
        let requested = f
            .used
            .saturating_add(f.reserve())
            .saturating_sub(f.target());
        if requested == 0 {
            return;
        }
        let large = heaps::large_card(dedicated);
        let Some(free) = free_block_bytes(large, texheap::bytes, texheap::empty_bytes) else {
            return;
        };
        let short = kept_deficit(requested, self.going_bytes, free);
        let floor = kept_floor().min(self.limit);
        self.drop_for(frame, short, floor);
    }

    fn drop_for(&mut self, frame: u64, mut short: u64, floor: u64) -> u64 {
        let mut discarded = 0;
        while short > 0 && self.kept_bytes > floor {
            let Some(raw_bytes) = self.drop_oldest(frame) else {
                break;
            };
            short = short.saturating_sub(raw_bytes);
            discarded += raw_bytes;
        }
        discarded
    }

    fn prune_going(&mut self, finished: u64, frame: u64) {
        while let Some(&(started, location, raw_bytes)) = self.going.front()
            && !going_at(finished, frame, started, location)
        {
            self.going.pop_front();
            self.going_bytes = self.going_bytes.saturating_sub(raw_bytes);
        }
    }

    fn push_going(&mut self, started: u64, frame: u64, raw_bytes: u64) {
        self.going.push_back((started, frame, raw_bytes));
        self.going_bytes = self.going_bytes.saturating_add(raw_bytes);
    }

    fn owes_a_look(&self) -> bool {
        !self.kept.is_empty() && (self.recheck || self.looked != Some(frame::current()))
    }

    fn trim_after_drain(&mut self) {
        if mem::take(&mut self.recheck) {
            self.looked = None;
        }
        self.trim();
    }

    fn trim_to_limit(&mut self, frame: u64) {
        while self.limit == 0 || self.kept_bytes > self.limit {
            if self.drop_oldest(frame).is_none() {
                break;
            }
        }
    }

    fn drop_where(&mut self, frame: u64, which: impl Fn(&Stored) -> bool) -> Vec<Stored> {
        let picked: Vec<u64> = self
            .kept
            .iter()
            .filter(|(_, name)| self.by_name.get(name).is_some_and(&which))
            .map(|(&since, _)| since)
            .collect();
        let mut discarded = Vec::with_capacity(picked.len());
        let current_time = keptagain::now_ms();
        for since in picked {
            if let Some(name) = self.kept.remove(&since)
                && let Some(named) = self.take_named(frame, name)
            {
                if self.again.active() {
                    self.again
                        .dropped((name.path, name.index, name.first), current_time);
                }
                discarded.push(named);
            }
        }
        self.hold_share();
        discarded
    }

    /// The least recently kept texture leaves the store (counted): its
    /// bytes, none with nothing kept.
    fn drop_oldest(&mut self, frame: u64) -> Option<u64> {
        let (&since, &name) = self.kept.first_key_value()?;
        if self.again.active() && self.pass_over(name, since, frame) {
            return Some(0);
        }
        let (_, name) = self.kept.pop_first()?;
        let raw_bytes = self.drop_named(frame, name)?;
        if self.again.active() {
            self.again
                .dropped((name.path, name.index, name.first), keptagain::now_ms());
            self.hold_share();
        }
        Some(raw_bytes)
    }

    fn hold_share(&mut self) {
        if self.again.active() {
            self.again.hold_to(keptagain::limit(self.kept.len()));
        }
    }

    fn pass_over(&mut self, name: Name, since: u64, frame: u64) -> bool {
        if self.limit == 0 {
            return false;
        }
        if self.passes.0 != frame {
            self.passes = (frame, 0);
        }
        if self.passes.1 >= self.kept.len() {
            return false;
        }
        self.hold_share();
        let Some(raw_bytes) = self.by_name.get(&name).map(|item| item.bytes) else {
            return false;
        };
        if !self.again.pass_over(
            (name.path, name.index, name.first),
            raw_bytes,
            keptagain::now_ms(),
        ) {
            return false;
        }
        self.passes.1 += 1;
        self.kept.remove(&since);
        self.tick += 1;
        let tick = self.tick;
        if let Some(s) = self.by_name.get_mut(&name) {
            s.since = tick;
        }
        self.kept.insert(tick, name);
        true
    }

    fn drop_named(&mut self, frame: u64, name: Name) -> Option<u64> {
        self.take_named(frame, name).map(|named| named.bytes)
    }

    fn take_named(&mut self, frame: u64, name: Name) -> Option<Stored> {
        let remove_result = self.by_name.remove(&name)?;
        self.kept_bytes = self.kept_bytes.saturating_sub(remove_result.bytes);
        KEPT_BYTES_APPROX.store(self.kept_bytes, Relaxed);
        self.push_going(host::started(), frame, remove_result.bytes);
        add(DROPPED, 1);
        add(DROPPED_BYTES, remove_result.bytes);
        cardmem::add(KEPT_DROPPED, 1);
        cardmem::add(KEPT_DROPPED_BYTES, remove_result.bytes);
        Some(remove_result)
    }

    fn trim_offer(&self, millis: u64, frames: u64, candidates: &mut Vec<Candidate>) {
        for (&since, &name) in &self.kept {
            let Some(s) = self.by_name.get(&name) else {
                continue;
            };
            if s.users != 0 || s.bytes == 0 || !host::long_ago(s.kept_moment, millis, frames) {
                continue;
            }
            let retained = Arc::strong_count(&s.hosted) > 1 || s.hosted.is_busy();
            candidates.push(Candidate {
                kind: crate::cardmem::trim::Kind::Mips,
                key: [since, s.hosted.heap()],
                used: s.kept_moment,
                bytes: s.bytes,
                held: retained,
                back: s.back,
            });
        }
    }

    fn trim_let_go(&mut self, chosen: &[Candidate], frame: u64, current_time: u64) -> Vec<Stored> {
        let mut evicted = Vec::new();
        for item in chosen {
            let since = item.key[0];
            let Some(&name) = self.kept.get(&since) else {
                continue;
            };
            let eligible = self.by_name.get(&name).is_some_and(|value| {
                value.users == 0
                    && value.kept_moment == item.used
                    && Arc::strong_count(&value.hosted) == 1
                    && !value.hosted.is_busy()
            });
            if !eligible {
                continue;
            }
            self.kept.remove(&since);
            if let Some(named) = self.take_named(frame, name) {
                if self.trimmed_recent.len() >= TRIMMED_RECENT_CAP {
                    self.trimmed_recent.clear();
                }
                self.trimmed_recent.insert(name, current_time);
                if self.again.active() {
                    self.again
                        .dropped((name.path, name.index, name.first), keptagain::now_ms());
                }
                evicted.push(named);
            }
        }
        self.hold_share();
        evicted
    }
}

static KEPT_RAM_OK: AtomicBool = AtomicBool::new(false);

fn kept_ram_gate_enabled() -> bool {
    static GATE: OnceLock<bool> = OnceLock::new();
    perf_flags::env_bool_default_on(
        &GATE,
        "VELO_KEPT_RAM_GATE",
        "gate the large kept mip cache on RAM and commit",
    )
}

fn kept_large_card_ram_ok() -> bool {
    !kept_ram_gate_enabled() || KEPT_RAM_OK.load(std::sync::atomic::Ordering::Acquire)
}

fn kept_ram_hysteresis(was_healthy: bool, physical: u64, available: u64, commit: u64) -> bool {
    let (ram_floor, commit_floor) = if was_healthy {
        (6 << 30, 256 << 20)
    } else {
        (8 << 30, 512 << 20)
    };
    physical > 30 << 30 && available >= ram_floor && commit >= commit_floor
}

/// Samples outside MIPS. One caller owns the sample until publication.
fn sample_kept_ram() {
    use std::sync::atomic::Ordering::{Acquire, Release};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let current_time = host::now_ms();
    let following = NEXT.load(Relaxed);
    if current_time < following
        || kept_cap().is_some()
        || !kept_ram_gate_enabled()
        || NEXT
            .compare_exchange(following, u64::MAX, Acquire, Relaxed)
            .is_err()
    {
        return;
    }
    if !heaps::host_vram().is_some_and(heaps::large_card) {
        NEXT.store(current_time + 250, Release);
        return;
    }
    // SAFETY: zeroed status with the structure's length, filled by Windows.
    let mut memory: MEMORYSTATUSEX = unsafe { mem::zeroed() };
    memory.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    let earlier = KEPT_RAM_OK.load(Relaxed);
    let ok = unsafe { GlobalMemoryStatusEx(&mut memory) } != 0
        && kept_ram_hysteresis(
            earlier,
            memory.ullTotalPhys,
            memory.ullAvailPhys,
            memory.ullAvailPageFile,
        );
    KEPT_RAM_OK.store(ok, Release);
    NEXT.store(current_time + 250, Release);
    if earlier != ok {
        tracing::info!(
            large_kept_limit = ok,
            physical_mib = memory.ullTotalPhys >> 20,
            available_mib = memory.ullAvailPhys >> 20,
            commit_mib = memory.ullAvailPageFile >> 20,
            "kept mip levels: host memory tier changed"
        );
    }
}

/// An explicit launch limit takes precedence over the target-based ceiling.
fn kept_limit(target: u64, limit: Option<u64>, large_card: bool, dedicated: u64) -> u64 {
    limit.unwrap_or_else(|| {
        if large_card {
            KEPT_LARGE_CARD
        } else if dedicated != 0 && dedicated < TINY_CARD {
            TINY_CARD_KEPT_LIMIT
        } else {
            (target / 24).clamp(128 << 20, 512 << 20)
        }
    })
}

const KEPT_LARGE_CARD: u64 = 2048 << 20;
const TINY_CARD_KEPT_LIMIT: u64 = 192 << 20;

/// `VELO_MIPS_PRECREATE` (default ON): pre-create host D3D12 textures for
/// mip handles and loaded handles on the detiling worker (`dstorage` / placing
/// thread) with no locks held, instead of synchronously on `Host::submit`
/// (`mips_send`).
fn mips_precreate_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_precreate_flag(env::var("VELO_MIPS_PRECREATE").ok().as_deref()))
}

fn parse_precreate_flag(value: Option<&str>) -> bool {
    value
        .map(|v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
        })
        .unwrap_or(true)
}

/// `VELO_KEPT_MIPS_MB=<n>`: an optional override of [`kept_limit`], in MiB.
fn kept_cap() -> Option<u64> {
    static CAP: OnceLock<Option<u64>> = OnceLock::new();
    *CAP.get_or_init(|| {
        let limit = parse_kept_cap(env::var("VELO_KEPT_MIPS_MB").ok().as_deref());
        if let Some(bytes) = limit {
            tracing::info!(
                mb = bytes >> 20,
                "kept mip levels: no more than this kept (VELO_KEPT_MIPS_MB)"
            );
        }
        limit
    })
}

fn parse_kept_cap(value: Option<&str>) -> Option<u64> {
    let megabytes: u64 = value?.trim().parse().ok()?;
    Some(megabytes.min(1 << 20) << 20)
}

/// Minimum kept mip textures retained even while over the VRAM target
/// (`VELO_KEPT_FLOOR_MB`, default `0` MiB — full cache eviction under VRAM
/// pressure; previously `384` MiB >= `kept_limit` on 8-10 GB cards, which
/// disabled over-budget eviction completely).
fn kept_floor() -> u64 {
    static FLOOR: OnceLock<u64> = OnceLock::new();
    *FLOOR.get_or_init(|| {
        let bytes = parse_kept_floor(env::var("VELO_KEPT_FLOOR_MB").ok().as_deref());
        if bytes > 0 {
            tracing::info!(
                mb = bytes >> 20,
                "kept mip levels: over-budget retention floor (VELO_KEPT_FLOOR_MB)"
            );
        }
        bytes
    })
}

fn parse_kept_floor(value: Option<&str>) -> u64 {
    let megabytes = value
        .and_then(|this_value| this_value.trim().parse::<u64>().ok())
        .unwrap_or(0);
    megabytes.min(1 << 20) << 20
}

#[cfg(test)]
mod kept_cap_tests {
    use super::{kept_limit, parse_kept_cap, parse_kept_floor, parse_precreate_flag};

    #[test]
    fn large_kept_limit_requires_ram_and_commit_with_hysteresis() {
        use super::kept_ram_hysteresis as healthy;
        let ram = 32 << 30;
        let enter = (8 << 30, 512 << 20);
        let stay = (6 << 30, 256 << 20);
        assert!(!healthy(false, 30 << 30, enter.0, enter.1));
        assert!(!healthy(false, ram, enter.0 - 1, enter.1));
        assert!(!healthy(false, ram, enter.0, enter.1 - 1));
        assert!(healthy(false, ram, enter.0, enter.1));
        assert!(!healthy(false, ram, stay.0, stay.1));
        assert!(healthy(true, ram, stay.0, stay.1));
        assert!(!healthy(true, ram, stay.0 - 1, stay.1));
        assert!(!healthy(true, ram, stay.0, stay.1 - 1));
        let has_room = healthy(false, ram, enter.0, enter.1);
        let dedicated = 24 << 30;
        assert_eq!(kept_limit(20 << 30, None, has_room, dedicated), 2048 << 20);
        assert_eq!(kept_limit(20 << 30, None, !has_room, dedicated), 512 << 20);
    }

    #[test]
    fn kept_floor_defaults_to_zero_so_over_budget_eviction_drains_on_all_cards() {
        assert_eq!(parse_kept_floor(None), 0);
        assert_eq!(parse_kept_floor(Some("0")), 0);
        assert_eq!(parse_kept_floor(Some(" 256 ")), 256 << 20);
        assert_eq!(parse_kept_floor(Some("invalid")), 0);
        // 8 GB and 10 GB cards must have a positive evictable window under target/24.
        let limit_8g = kept_limit(6750 << 20, None, false, 8 << 30);
        let limit_10g = kept_limit(8532 << 20, None, false, 10 << 30);
        assert!(
            parse_kept_floor(None) < limit_8g,
            "8 GB floor must not disable eviction"
        );
        assert!(
            parse_kept_floor(None) < limit_10g,
            "10 GB floor must not disable eviction"
        );
    }

    #[test]
    fn mips_precreate_flag_defaults_on_and_respects_disable() {
        assert!(parse_precreate_flag(None));
        assert!(parse_precreate_flag(Some("1")));
        assert!(parse_precreate_flag(Some("true")));
        assert!(!parse_precreate_flag(Some("0")));
        assert!(!parse_precreate_flag(Some(" false ")));
        assert!(!parse_precreate_flag(Some("OFF")));
        assert!(!parse_precreate_flag(Some("no")));
    }

    #[test]
    fn the_mip_ceiling_scales_with_the_target_and_honours_explicit_limits() {
        assert_eq!(kept_limit(0, None, false, 0), 128 << 20);
        assert_eq!(kept_limit(7680 << 20, None, false, 0), 320 << 20);
        assert_eq!(kept_limit(u64::MAX, None, false, 0), 512 << 20);
        assert_eq!(kept_limit(7680 << 20, Some(0), false, 0), 0);
        assert_eq!(
            kept_limit(7680 << 20, Some(1024 << 20), false, 0),
            1024 << 20
        );
        assert_eq!(kept_limit(14 << 30, None, true, 0), 2048 << 20);
        assert_eq!(kept_limit(0, None, true, 0), 2048 << 20);
        assert_eq!(kept_limit(14 << 30, Some(512 << 20), true, 0), 512 << 20);
        assert_eq!(kept_limit(14 << 30, Some(0), true, 0), 0);
    }

    #[test]
    fn cards_under_seven_gib_keep_at_most_192_mib_unless_a_cap_is_set() {
        assert_eq!(kept_limit(4830 << 20, None, false, 6 << 30), 192 << 20);
        assert_eq!(
            kept_limit(4830 << 20, None, false, (7 << 30) - 1),
            192 << 20
        );
        assert_eq!(
            kept_limit(6750 << 20, None, false, 7 << 30),
            (6750u64 << 20) / 24
        );
        assert_eq!(kept_limit(4830 << 20, None, false, 0), (4830u64 << 20) / 24);
        assert_eq!(kept_limit(2048 << 20, None, false, 0), 128 << 20);
        assert_eq!(
            kept_limit(4830 << 20, Some(64 << 20), false, 6 << 30),
            64 << 20
        );
        assert_eq!(kept_limit(4830 << 20, Some(0), false, 6 << 30), 0);
    }

    #[test]
    fn the_cap_is_megabytes_and_unset_or_unreadable_is_no_cap() {
        assert_eq!(parse_kept_cap(None), None);
        assert_eq!(parse_kept_cap(Some("")), None);
        assert_eq!(parse_kept_cap(Some("lots")), None);
        assert_eq!(parse_kept_cap(Some("-1")), None);
        assert_eq!(parse_kept_cap(Some(" 512 ")), Some(512 << 20));
        assert_eq!(parse_kept_cap(Some("0")), Some(0));
        // Never overflows.
        assert_eq!(parse_kept_cap(Some("18446744073709551615")), Some(1 << 40));
    }
}
/// The bytes of the kept textures (`crate::hostmem`'s line), under the
/// handles' lock.
pub(crate) fn kept_bytes() -> u64 {
    with_mips(|m| m.store.kept_bytes)
}

/// Lock-free approximate kept mip bytes for background trimmer diagnostics.
pub(crate) fn kept_bytes_approx() -> u64 {
    KEPT_BYTES_APPROX.load(Relaxed)
}

/// Offers cold kept mip textures to the proactive VRAM trimmer (`Kind::Mips`).
/// Strictly non-blocking (`MIPS.try_lock()`).
pub(crate) fn trim_offer(millis: u64, frames: u64, candidates: &mut Vec<Candidate>) {
    let Ok(g) = MIPS.try_lock() else { return };
    if let Some(m) = g.as_ref() {
        m.store.trim_offer(millis, frames, candidates);
    }
}

/// Evicts chosen cold kept mip textures and returns their `Arc<Hosted>`
/// payloads for fence-gated retirement strictly outside `MIPS` lock.
pub(crate) fn trim_let_go(chosen: &[Candidate]) -> Gone {
    let mut missing = Gone::none();
    let frame = frame::current();
    let current_time = host::moment().max(1);
    let evicted = {
        let Ok(mut g) = MIPS.try_lock() else {
            return missing;
        };
        let Some(m) = g.as_mut() else { return missing };
        m.store.trim_let_go(chosen, frame, current_time)
    };
    for item in evicted {
        missing.push(item.bytes, item.hosted);
    }
    missing
}

#[derive(Default)]
pub(crate) struct VramSnapshot {
    pub(crate) kept: u64,
    pub(crate) shown: u64,
    pub(crate) going: u64,
}

/// Bytes of cached complete mip textures and recent drops, read under MIPS alone.
pub(crate) fn vram_snapshot() -> VramSnapshot {
    let (mut mips, _held) = lock_mips();
    let Some(mips) = mips.as_mut() else {
        return VramSnapshot::default();
    };
    let store = &mut mips.store;
    store.prune_going(host::finished(), frame::current());
    VramSnapshot {
        kept: store.kept_bytes,
        shown: store
            .by_name
            .values()
            .filter(|item| item.users != 0)
            .map(|item| item.bytes)
            .sum(),
        going: store.going_bytes,
    }
}

#[cfg(test)]
pub(crate) fn hold_telemetry_lock_for_test(callback: impl FnOnce()) {
    let _mips = lock_mips();
    callback();
}

fn should_skip_look(force: bool, looked: Option<u64>, frame: u64, ram_limited: bool) -> bool {
    !force && looked == Some(frame) && !ram_limited
}

/// Periodic 1 Hz sweep hook (`host::sweep`): trims kept mip textures when
/// VRAM approaches or exceeds the card budget target, even if no mip handle
/// was released since the last frame.
pub(crate) fn trim_if_needed() {
    sample_kept_ram();
    keptagain::second();
    compaction_line();
    trim_kept_if_tight();
    cardmem::run_deferred_trims();
}

pub(crate) fn trim_kept_if_tight() {
    cardmem::look_then_drain();
    let tight = cardmem::figures()
        .is_some_and(|value| value.used.saturating_add(value.reserve()) >= value.target());
    let ram_limited = kept_cap().is_none()
        && !kept_large_card_ram_ok()
        && heaps::host_vram().is_some_and(heaps::large_card);
    if !tight && !ram_limited {
        return;
    }
    with_mips(|m| {
        if !m.store.kept.is_empty() && (tight || m.store.limit == KEPT_LARGE_CARD) {
            let _ = mem::take(&mut m.store.recheck);
            m.store.trim_forced();
        }
    });
}

/// Non-blocking pressure trim invoked before growing texture heaps over budget.
/// Uses `try_lock` on `MIPS` so it can never deadlock regardless of caller lock order.
pub(crate) fn try_trim_for_pressure() {
    let mut lock_guard = match MIPS.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    let _held = HeldHere::mark();
    if let Some(this_lock_guard) = lock_guard.as_mut()
        && !this_lock_guard.store.kept.is_empty()
    {
        this_lock_guard.store.trim_forced();
    }
}

/// Keep the first submission's budget check each frame. Store::release
/// still trims every addition to the kept set. Compaction counts even
/// submissions with no work, independently of the budget check.
pub(crate) fn submission() -> Vec<Op> {
    static FAST: OnceLock<bool> = OnceLock::new();
    let fast = perf_flags::env_bool(&FAST, "VELO_MIPS_FAST_EMPTY_DRAIN", "skip idle mip drains");
    let trim = || {
        sample_kept_ram();
        if with_mips(|m| m.store.owes_a_look()) {
            cardmem::look_then_drain();
        }
        with_mips(|m| m.store.trim_after_drain());
    };
    let completed = if untile_sw4kb::background_enabled() {
        untile_sw4kb::poll_completed()
    } else {
        u64::MAX
    };
    let operations = OPS.submission_ready(fast, frame::current(), completed, trim, || {
        if texheap::compacting()
            && COMPACT_LOOKS
                .fetch_add(1, Relaxed)
                .is_multiple_of(COMPACT_EVERY)
        {
            compact_soon();
        }
    });
    cardmem::run_deferred_trims();
    operations
}

#[test]
fn op_queue_defers_dependent_ops_and_preserves_handle_order_without_blocking_peers() {
    let queue = OpQueue::new();
    let (h1, h2) = (0x8000_0001u64, 0x8000_0002u64);
    let t1_a = Hosted::for_test(0);
    t1_a.set_untile_ticket(10);
    let t1_b = Hosted::for_test(0); // dependent swap-in copying from t1_a, ready on its own
    let t2 = Hosted::for_test(0);
    t2.set_untile_ticket(5);

    // Batch 1: h1 starts ticket 10 (not ready at fence=5), h2 starts ticket 5 (ready at fence=5),
    // and h1 immediately queues a follow-up Copy(t1_a -> t1_b) + Shows(h1, t1_b) whose target
    // t1_b has ticket=0. Neither Copy nor the second Shows on h1 may overtake ticket 10!
    queue.publish(
        [
            Op::BgUntile { into: t1_a.clone() },
            Op::Shows {
                handle: h1,
                hosted: t1_a.clone(),
            },
            Op::BgUntile { into: t2.clone() },
            Op::Shows {
                handle: h2,
                hosted: t2.clone(),
            },
            Op::Copy {
                from: t1_a.clone(),
                into: t1_b.clone(),
                subresources: vec![(0, 0)],
            },
            Op::Shows {
                handle: h1,
                hosted: t1_b.clone(),
            },
        ],
        || {},
    );

    // At fence=5: ONLY h2 drains; h1's BgUntile, first Shows, dependent Copy, and second Shows all stay queued.
    let ready_at_5 = queue.take_ready(5);
    assert_eq!(ready_at_5.len(), 2);
    assert!(matches!(&ready_at_5[0], Op::BgUntile { into } if Arc::ptr_eq(into, &t2)));
    assert!(
        matches!(&ready_at_5[1], Op::Shows { handle, hosted } if *handle == h2 && Arc::ptr_eq(hosted, &t2))
    );
    assert!(
        queue.pending.load(Acquire),
        "deferred h1 ops must keep queue.pending == true"
    );

    // Also verify a subsequent ready Shows on h1 (t1_c, ticket=0) cannot overtake h1's deferred Shows!
    let t1_c = Hosted::for_test(0);
    queue.publish(
        [Op::Shows {
            handle: h1,
            hosted: t1_c.clone(),
        }],
        || {},
    );
    assert!(queue.take_ready(9).is_empty());
    assert!(queue.pending.load(Acquire));

    // Once fence reaches 10: all deferred h1 ops drain in exact FIFO publication order.
    let ready_at_10 = queue.take_ready(10);
    assert_eq!(ready_at_10.len(), 5);
    assert!(matches!(&ready_at_10[0], Op::BgUntile { into } if Arc::ptr_eq(into, &t1_a)));
    assert!(
        matches!(&ready_at_10[1], Op::Shows { handle, hosted } if *handle == h1 && Arc::ptr_eq(hosted, &t1_a))
    );
    assert!(
        matches!(&ready_at_10[2], Op::Copy { from, into, .. } if Arc::ptr_eq(from, &t1_a) && Arc::ptr_eq(into, &t1_b))
    );
    assert!(
        matches!(&ready_at_10[3], Op::Shows { handle, hosted } if *handle == h1 && Arc::ptr_eq(hosted, &t1_b))
    );
    assert!(
        matches!(&ready_at_10[4], Op::Shows { handle, hosted } if *handle == h1 && Arc::ptr_eq(hosted, &t1_c))
    );
    assert!(!queue.pending.load(Acquire));
}

#[test]
fn empty_mip_drain_observes_registry_publication_and_frame_changes() {
    let queue = OpQueue::new();
    let trims = Cell::new(0);
    let checks = Cell::new(0);
    let submit = |fast, frame| {
        queue.submission(
            fast,
            frame,
            || trims.set(trims.get() + 1),
            || checks.set(checks.get() + 1),
        )
    };
    assert!(submit(true, 7).is_empty());
    assert!(submit(true, 7).is_empty());
    assert_eq!(trims.get(), 1);
    let published = std::sync::Barrier::new(2);
    thread::scope(|scope| {
        scope.spawn(|| {
            queue.publish(
                [Op::Shows {
                    handle: 17,
                    hosted: Hosted::for_test(0),
                }],
                || {
                    published.wait();
                    published.wait();
                },
            );
        });
        published.wait();
        // Enter the actual drain while show() still holds the queue lock.
        // Only let the publisher append once the drain has checked pending.
        let ops = queue.submission(
            true,
            7,
            || trims.set(trims.get() + 1),
            || {
                checks.set(checks.get() + 1);
                let locked = queue.ops.try_lock().is_err();
                published.wait();
                assert!(locked);
            },
        );
        assert!(matches!(&ops[..], [Op::Shows { handle: 17, .. }]));
    });
    assert!(submit(true, 7).is_empty());
    assert_eq!(trims.get(), 2);
    assert!(submit(true, 8).is_empty());
    assert!(submit(false, 8).is_empty());
    assert_eq!(trims.get(), 4);
    assert_eq!(checks.get(), 6);
}

static COMPACT_DUE: Mutex<bool> = Mutex::new(false);
static COMPACT_TOLD: Condvar = Condvar::new();

fn compact_soon() {
    static THREAD: Once = Once::new();
    THREAD.call_once(|| {
        let spawned = Builder::new().name("velo-mip-compaction".into()).spawn(|| {
            loop {
                {
                    let mut due = COMPACT_DUE.lock().unwrap_or_else(|this_error| this_error.into_inner());
                    while !*due {
                        due = COMPACT_TOLD.wait(due).unwrap_or_else(|this_error| this_error.into_inner());
                    }
                    *due = false;
                }
                compact_look();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "kept mip levels: no thread for the heaps' compaction; none is done");
        }
    });
    *COMPACT_DUE
        .lock()
        .unwrap_or_else(|this_error| this_error.into_inner()) = true;
    COMPACT_TOLD.notify_one();
}

const COMPACT_MOST_BYTES: u64 = 32 << 20;
const COMPACT_MOST_TEXTURES: usize = 48;
const COMPACT_HEAPS: usize = 64;
const SPARSE_MILLI: u64 = 500;
const COMPACT_EVERY: u64 = 24;
const COMPACT_MOST_REFUSED: u32 = 4;
const COMPACT_HEAP_COOLDOWN: u64 = 120;

static COMPACT_LOOKS: AtomicU64 = AtomicU64::new(0);
static COMPACTED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn single_plane_subresources(descriptor: &D3D12_RESOURCE_DESC) -> Option<u32> {
    use windows::Win32::Graphics::Dxgi::Common::*;
    const PLANES: [DXGI_FORMAT; 13] = [
        DXGI_FORMAT_R32G8X24_TYPELESS,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
        DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_X32_TYPELESS_G8X24_UINT,
        DXGI_FORMAT_R24G8_TYPELESS,
        DXGI_FORMAT_D24_UNORM_S8_UINT,
        DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_X24_TYPELESS_G8_UINT,
        DXGI_FORMAT_NV12,
        DXGI_FORMAT_P010,
        DXGI_FORMAT_P016,
        DXGI_FORMAT_420_OPAQUE,
        DXGI_FORMAT_NV11,
    ];
    if PLANES.contains(&descriptor.Format) || descriptor.SampleDesc.Count != 1 {
        return None;
    }
    let slices = if descriptor.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(descriptor.DepthOrArraySize)
    };
    Some(u32::from(descriptor.MipLevels) * slices)
}

struct Group {
    rank: usize,
    hosted: Arc<Hosted>,
    name: Option<Name>,
    handles: Vec<u64>,
}

#[derive(Default)]
struct CompactLook {
    moved: usize,
    bytes: u64,
    refused: u32,
}

impl CompactLook {
    fn done(&self) -> bool {
        self.moved >= COMPACT_MOST_TEXTURES
            || self.bytes >= COMPACT_MOST_BYTES
            || self.refused >= COMPACT_MOST_REFUSED
    }

    fn cooling(cooled: &HashMap<u64, u64>, heap: u64, current_time: u64) -> bool {
        heap != 0 && cooled.get(&heap).is_some_and(|&until| until > current_time)
    }

    fn refuse(&mut self, cooled: &mut HashMap<u64, u64>, heap: u64, current_time: u64) {
        self.refused += 1;
        COMPACTED[3].fetch_add(1, Relaxed);
        if heap != 0 {
            cooled.insert(heap, current_time.saturating_add(COMPACT_HEAP_COOLDOWN));
        }
    }

    fn futile(&self) -> bool {
        self.moved == 0 && self.refused > 0
    }
}

fn compact_look() {
    static COOLDOWN: LazyLock<Mutex<HashMap<u64, u64>>> = LazyLock::new(Default::default);
    let Some(host) = host::host_if_initialized() else {
        return;
    };
    let Some((sparse, free)) = sparse_heaps() else {
        return;
    };
    let (order, discarded) = with_mips(|m| compact(m, &sparse));
    drop(discarded);
    if order.is_empty() {
        return;
    }
    let current_time = host::started();
    let mut cooled = COOLDOWN.lock().unwrap_or_else(|error| error.into_inner());
    cooled.retain(|_, &mut until| until > current_time);
    let mut look = CompactLook::default();
    let mut positioned = Vec::new();
    let mut destination_free = free;
    for item in order {
        if look.done() {
            break;
        }
        let heap = item.hosted.heap();
        if CompactLook::cooling(&cooled, heap, current_time) {
            continue;
        }
        let Some(previous) = item.hosted.made() else {
            continue;
        };
        if !destination_fits(destination_free, item.hosted.bytes()) {
            continue;
        }
        let Some(total) = single_plane_subresources(item.hosted.desc()) else {
            continue;
        };
        let Some((texture, size)) = texheap::relocate(host, previous, item.hosted.common_layout())
        else {
            look.refuse(&mut cooled, heap, current_time);
            continue;
        };
        destination_free = destination_free.saturating_sub(size);
        let updated = item.hosted.moved(texture, size);
        look.moved += 1;
        look.bytes += size;
        positioned.push((item, updated, total, size));
    }
    drop(cooled);
    if look.futile() {
        texheap::compaction_cool_down();
    }
    if positioned.is_empty() {
        return;
    }
    let (moved, raw_bytes, owners) = with_mips(|m| {
        let (mut moved, mut raw_bytes) = (0u64, 0u64);
        let mut owners = Vec::with_capacity(positioned.len());
        for (g, updated, total, size) in positioned {
            if still_movable(m, &g) {
                relocate_shown(m, &g, &updated, total);
                moved += 1;
                raw_bytes += size;
            }
            owners.push((g, updated));
        }
        (moved, raw_bytes, owners)
    });
    drop(owners);
    COMPACTED[0].fetch_add(moved, Relaxed);
    COMPACTED[1].fetch_add(raw_bytes, Relaxed);
}

fn relocate_shown(mips: &mut Mips, group: &Group, updated: &Arc<Hosted>, total: u32) {
    let mut operations = vec![Op::Copy {
        from: group.hosted.clone(),
        into: updated.clone(),
        subresources: (0..total).map(|index| (index, index)).collect(),
    }];
    for &raw_handle in &group.handles {
        let Ok(r) = record_in(&mut mips.slots, raw_handle) else {
            continue;
        };
        let Some((first, shape, _)) = r.shown.clone() else {
            continue;
        };
        if let Some(this_loaded) = r.loaded.as_mut() {
            this_loaded.relocating(group.hosted.clone());
        }
        exchange(
            raw_handle,
            r.key,
            first,
            shape.clone(),
            updated.clone(),
            mem::take(&mut operations),
        );
        r.shown = Some((first, shape, updated.clone()));
    }
    if let Some(s) = group
        .name
        .and_then(|name| mips.store.by_name.get_mut(&name))
        && Arc::ptr_eq(&s.hosted, &group.hosted)
    {
        s.hosted = updated.clone();
    }
}

fn still_movable(mips: &mut Mips, group: &Group) -> bool {
    let all_show = group.handles.iter().all(|&raw_handle| {
        record_in(&mut mips.slots, raw_handle).is_ok_and(|value| {
            value
                .shown
                .as_ref()
                .is_some_and(|(_, _, h)| Arc::ptr_eq(h, &group.hosted))
                && movable(value, &group.hosted)
        })
    });
    all_show && users_all_shown(&mips.store, group)
}

fn movable(record: &Record, hosted: &Hosted) -> bool {
    movable_parts(
        !record.changes.is_empty(),
        hosted.settled(),
        record.loaded.as_deref().map(|this_loaded| {
            (
                this_loaded.objects,
                this_loaded.unsent.is_some(),
                this_loaded.sent && this_loaded.relocated_from.is_none(),
            )
        }),
    )
}

fn movable_parts(changing: bool, settled: bool, loaded: Option<(u32, bool, bool)>) -> bool {
    !changing
        && settled
        && loaded.is_none_or(|(objects, unsent, dispatched)| objects == 0 && !unsent && dispatched)
}

fn users_all_shown(store: &Store, group: &Group) -> bool {
    match group.name {
        Some(name) => store.by_name.get(&name).is_some_and(|value| {
            Arc::ptr_eq(&value.hosted, &group.hosted) && value.users as usize == group.handles.len()
        }),
        None => group.handles.len() == 1,
    }
}

fn destination_fits(destination_free: u64, raw_bytes: Option<u64>) -> bool {
    raw_bytes.is_some_and(|raw_bytes| raw_bytes <= destination_free)
}

fn sparse_heaps() -> Option<(Vec<u64>, u64)> {
    if !texheap::compacting() {
        return None;
    }
    let (Some([_, pooled, everything, _]), Some([_, taken_all])) =
        (texheap::blocks(), texheap::bytes())
    else {
        return None;
    };
    let claimed = taken_all.saturating_sub(everything.saturating_sub(pooled));
    let over_target = cardmem::figures().is_some_and(|value| value.used > value.target());
    if !texheap::compaction_hysteresis(pooled, claimed, texheap::block(), over_target) {
        return None;
    }
    let (sparse, free) = texheap::sparse(SPARSE_MILLI, COMPACT_HEAPS)?;
    (!sparse.is_empty() && free != 0).then_some((sparse, free))
}

fn compact(mips: &mut Mips, sparse: &[u64]) -> (Vec<Group>, Vec<Stored>) {
    let rank = |heap: u64| sparse.iter().position(|&this_sparse| this_sparse == heap);
    let discarded = mips
        .store
        .drop_where(frame::current(), |s| rank(s.hosted.heap()).is_some());
    COMPACTED[2].fetch_add(discarded.len() as u64, Relaxed);
    (shown_in(mips, rank), discarded)
}

fn shown_in(mips: &Mips, rank: impl Fn(u64) -> Option<usize>) -> Vec<Group> {
    let mut groups: HashMap<*const Hosted, Group> = HashMap::new();
    let mut blocked: HashSet<*const Hosted> = HashSet::new();
    for (index, slot) in mips.slots.iter().enumerate() {
        let Some(this_record) = slot.record.as_ref() else {
            continue;
        };
        let Some((_, _, hosted)) = this_record.shown.as_ref() else {
            continue;
        };
        let Some(location) = rank(hosted.heap()) else {
            continue;
        };
        let lookup_key = Arc::as_ptr(hosted);
        if !movable(this_record, hosted) {
            blocked.insert(lookup_key);
            continue;
        }
        groups
            .entry(lookup_key)
            .or_insert_with(|| Group {
                rank: location,
                hosted: hosted.clone(),
                name: this_record.shown_name,
                handles: Vec::new(),
            })
            .handles
            .push(handle_of(index as u32, slot.generation));
    }
    let mut order: Vec<Group> = groups
        .into_iter()
        .filter(|(lookup_key, g)| !blocked.contains(lookup_key) && users_all_shown(&mips.store, g))
        .map(|(_, g)| g)
        .collect();
    order.sort_by_key(|this_order| this_order.rank);
    order
}

pub(crate) fn compacted() -> [u64; 4] {
    array::from_fn(|i| COMPACTED[i].load(Relaxed))
}

fn compaction_line() {
    if !texheap::compacting() {
        return;
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    {
        let mut latest = LAST.lock().unwrap_or_else(|error| error.into_inner());
        let or_insert_with = latest.get_or_insert_with(std::time::Instant::now);
        if or_insert_with.elapsed() < std::time::Duration::from_secs(30) {
            return;
        }
        *or_insert_with = std::time::Instant::now();
    }
    let [moved, moved_bytes, dropped, refused] = compacted();
    if moved + dropped + refused == 0 {
        return;
    }
    tracing::info!(
        moved,
        moved_mb = moved_bytes >> 20,
        kept_dropped = dropped,
        refused,
        "texture heaps' compaction since the start: textures moved out of sparse heaps, kept ones dropped there, moves \
         refused for room"
    );
}

#[cfg(test)]
mod compaction_tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    fn desc(
        format: DXGI_FORMAT,
        samples: u32,
        dimension: D3D12_RESOURCE_DIMENSION,
        depth: u16,
        levels: u16,
    ) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: dimension,
            Width: 256,
            Height: 256,
            DepthOrArraySize: depth,
            MipLevels: levels,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: samples,
                Quality: 0,
            },
            ..Default::default()
        }
    }

    #[test]
    fn several_plane_and_multisampled_textures_are_never_moved() {
        let d2 = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        for format in [
            DXGI_FORMAT_D24_UNORM_S8_UINT,
            DXGI_FORMAT_R24G8_TYPELESS,
            DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            DXGI_FORMAT_R32G8X24_TYPELESS,
            DXGI_FORMAT_NV12,
            DXGI_FORMAT_P010,
        ] {
            assert_eq!(
                single_plane_subresources(&desc(format, 1, d2, 1, 1)),
                None,
                "{format:?}"
            );
        }
        assert_eq!(
            single_plane_subresources(&desc(DXGI_FORMAT_R8G8B8A8_UNORM, 4, d2, 1, 1)),
            None
        );
        assert_eq!(
            single_plane_subresources(&desc(DXGI_FORMAT_BC7_UNORM, 2, d2, 1, 1)),
            None
        );
        assert_eq!(
            single_plane_subresources(&desc(DXGI_FORMAT_BC7_UNORM, 1, d2, 6, 9)),
            Some(54)
        );
        assert_eq!(
            single_plane_subresources(&desc(
                DXGI_FORMAT_R8G8B8A8_UNORM,
                1,
                D3D12_RESOURCE_DIMENSION_TEXTURE3D,
                32,
                6
            )),
            Some(6)
        );
        assert_eq!(
            single_plane_subresources(&desc(DXGI_FORMAT_D32_FLOAT, 1, d2, 1, 1)),
            Some(1)
        );
    }

    #[test]
    fn a_texture_a_layer_object_holds_or_a_change_is_on_is_never_moved() {
        assert!(movable_parts(false, true, None));
        assert!(movable_parts(false, true, Some((0, false, true))));
        assert!(!movable_parts(false, true, Some((1, false, true))));
        assert!(!movable_parts(false, true, Some((3, false, true))));
        assert!(!movable_parts(false, true, Some((0, true, true))));
        assert!(!movable_parts(false, true, Some((0, false, false))));
        assert!(!movable_parts(true, true, None));
        assert!(!movable_parts(false, false, None));
    }

    #[test]
    fn a_relocated_loaded_handle_reads_its_old_texture_until_the_copy_is_sent() {
        let previous = Hosted::for_test(1);
        let updated = Hosted::for_test(2);
        let mut loading = Loading {
            field: false,
            told: false,
            objects: 0,
            row_prefix: None,
            unsent: None,
            sent: true,
            relocated_from: None,
        };
        assert!(Arc::ptr_eq(
            &loading.card_source(&previous).unwrap(),
            &previous
        ));
        loading.relocating(previous.clone());
        assert!(
            Arc::ptr_eq(&loading.card_source(&updated).unwrap(), &previous),
            "queued relocation"
        );
        let third = Hosted::for_test(3);
        loading.relocating(updated.clone());
        assert!(
            Arc::ptr_eq(&loading.card_source(&third).unwrap(), &previous),
            "a second exchange before the send keeps the readable one"
        );
        assert!(!movable_parts(
            false,
            true,
            Some((
                loading.objects,
                loading.unsent.is_some(),
                loading.sent && loading.relocated_from.is_none()
            ))
        ));
        assert!(
            Arc::ptr_eq(&loading.card_source(&updated).unwrap(), &previous),
            "WDDM-deferred send"
        );
        let (_, released) = loading.mark_sent();
        let released = released.expect("the old texture is handed back once sent");
        assert!(Arc::ptr_eq(&released, &previous));
        assert!(Arc::ptr_eq(
            &loading.card_source(&updated).unwrap(),
            &updated
        ));
        assert!(movable_parts(
            false,
            true,
            Some((
                loading.objects,
                loading.unsent.is_some(),
                loading.sent && loading.relocated_from.is_none()
            ))
        ));
        loading.sent = false;
        assert!(loading.card_source(&updated).is_none());
    }

    fn relocated_loaded_record(hosted: Arc<Hosted>) -> Record {
        Record {
            range: Range {
                kind: Kind::Whole,
                texinfo: 0,
                class: 0,
                desc: [0; 14],
                first: 0,
                size: 0,
                cpu_read: false,
                shifted: false,
                content: None,
            },
            key: [0; 14],
            shown: None,
            shown_name: None,
            shown_whole: false,
            shown_hashes: None,
            target: 0,
            changes: VecDeque::new(),
            next_change: 0,
            cpu_slices: BTreeMap::new(),
            cpu_image: None,
            loaded: Some(Box::new(Loading {
                field: false,
                told: false,
                objects: 0,
                row_prefix: None,
                unsent: None,
                sent: false,
                relocated_from: Some(hosted),
            })),
        }
    }

    fn is_sent(mips: &mut Mips, raw_handle: u64) -> bool {
        record(mips, raw_handle)
            .unwrap()
            .loaded
            .as_ref()
            .unwrap()
            .sent
    }

    #[test]
    fn sent_returns_while_the_handles_lock_is_held_and_the_next_holder_applies_it() {
        let raw_handle = with_mips(|m| insert(m, relocated_loaded_record(Hosted::for_test(1))));
        let (done, returned) = std::sync::mpsc::channel();
        {
            let (mut g, _held) = lock_mips();
            let submit = std::thread::spawn(move || {
                sent(&[raw_handle]);
                done.send(()).unwrap();
            });
            let finished = returned.recv_timeout(std::time::Duration::from_secs(5));
            if finished.is_err() {
                drop(g);
                submit.join().unwrap();
                panic!("sent waited for the handles' lock");
            }
            submit.join().unwrap();
            assert!(
                !is_sent(g.as_mut().unwrap(), raw_handle),
                "applied only under the handles' lock"
            );
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !MIPS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_mut()
            .is_some_and(|mips| is_sent(mips, raw_handle))
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the drainer applied the queued exchange"
            );
            std::thread::yield_now();
        }
        with_mips(|m| free(m, raw_handle));
    }

    #[test]
    fn a_drained_exchange_releases_its_old_texture_only_after_the_handles_lock() {
        let previous = Hosted::for_test(1);
        let missing = Arc::downgrade(&previous);
        let raw_handle = with_mips(|m| insert(m, relocated_loaded_record(previous)));
        let (mut g, retained) = lock_mips();
        let m = g.as_mut().unwrap();
        queue_sent(&[raw_handle]);
        let released = drain_sent(m);
        assert!(is_sent(m, raw_handle));
        drop(g);
        drop(retained);
        assert!(
            missing.upgrade().is_some(),
            "the old texture outlives the handles' lock"
        );
        drop(released);
        assert!(missing.upgrade().is_none());
        with_mips(|m| free(m, raw_handle));
    }

    #[test]
    fn a_look_ends_after_four_refusals_and_each_refused_heap_cools_down() {
        let mut cooled = HashMap::new();
        let mut look = CompactLook::default();
        let current_time = 1_000;
        for heap in 1..=COMPACT_MOST_REFUSED as u64 {
            assert!(!look.done(), "refusal {heap}");
            assert!(!CompactLook::cooling(&cooled, heap, current_time));
            look.refuse(&mut cooled, heap, current_time);
        }
        assert!(look.done());
        assert!(look.futile());
        assert_eq!(cooled.len(), COMPACT_MOST_REFUSED as usize);
        assert!(CompactLook::cooling(
            &cooled,
            1,
            current_time + COMPACT_HEAP_COOLDOWN - 1
        ));
        assert!(!CompactLook::cooling(
            &cooled,
            1,
            current_time + COMPACT_HEAP_COOLDOWN
        ));
        assert!(!CompactLook::cooling(&cooled, 9, current_time));
        look.refuse(&mut cooled, 0, current_time);
        assert!(!CompactLook::cooling(&cooled, 0, current_time));
        assert_eq!(cooled.len(), COMPACT_MOST_REFUSED as usize);

        let moved = CompactLook {
            moved: 1,
            bytes: 0,
            refused: COMPACT_MOST_REFUSED,
        };
        assert!(moved.done() && !moved.futile());
        assert!(
            CompactLook {
                moved: COMPACT_MOST_TEXTURES,
                ..Default::default()
            }
            .done()
        );
        assert!(
            CompactLook {
                bytes: COMPACT_MOST_BYTES,
                ..Default::default()
            }
            .done()
        );
        assert!(
            !CompactLook {
                moved: COMPACT_MOST_TEXTURES - 1,
                bytes: COMPACT_MOST_BYTES - 1,
                refused: COMPACT_MOST_REFUSED - 1
            }
            .done()
        );
    }

    fn stored(store: &mut Store, name: Name, heap: u64, users: u32, raw_bytes: u64) -> Arc<Hosted> {
        let hosted = Hosted::for_test(heap);
        store.tick += 1;
        let since = if users == 0 { store.tick } else { 0 };
        store.by_name.insert(
            name,
            Stored {
                hosted: hosted.clone(),
                key: [0; 14],
                users,
                since,
                bytes: raw_bytes,
                kept_moment: 0,
                back: false,
                hashes: None,
            },
        );
        if users == 0 {
            store.kept.insert(since, name);
            store.kept_bytes += raw_bytes;
        }
        hosted
    }

    #[test]
    fn kept_textures_in_sparse_heaps_are_dropped_and_shown_ones_stay_for_the_copy() {
        let mut store = Store::default();
        let callback = |file_path| Name {
            path: file_path,
            index: 0,
            first: 0,
        };
        stored(&mut store, callback(1), 7, 0, 1 << 20);
        stored(&mut store, callback(2), 8, 0, 2 << 20);
        let displayed = stored(&mut store, callback(3), 7, 2, 0);
        stored(&mut store, callback(4), 7, 0, 4 << 20);
        let discarded = store.drop_where(0, |s| s.hosted.heap() == 7);
        assert_eq!(discarded.len(), 2);
        assert!(!store.by_name.contains_key(&callback(1)));
        assert!(!store.by_name.contains_key(&callback(4)));
        assert!(store.by_name.contains_key(&callback(2)));
        assert!(Arc::ptr_eq(&store.by_name[&callback(3)].hosted, &displayed));
        assert_eq!(
            store.kept.values().copied().collect::<Vec<_>>(),
            vec![callback(2)]
        );
        assert_eq!(store.kept_bytes, 2 << 20);

        let this_callback = |handles: usize| Group {
            rank: 0,
            hosted: displayed.clone(),
            name: Some(callback(3)),
            handles: vec![0; handles],
        };
        assert!(users_all_shown(&store, &this_callback(2)));
        assert!(!users_all_shown(&store, &this_callback(1)));
        let group = Group {
            rank: 0,
            hosted: Hosted::for_test(7),
            name: Some(callback(3)),
            handles: vec![0; 2],
        };
        assert!(!users_all_shown(&store, &group));
    }

    #[test]
    fn protections_shrink_with_the_kept_textures_a_find_takes_out() {
        let mut store = Store {
            again: crate::keptagain::Guard::forced(true),
            ..Store::default()
        };
        let callback = |file_path| Name {
            path: file_path,
            index: 0,
            first: 0,
        };
        for file_path in 0..8 {
            stored(&mut store, callback(file_path), 1, 0, 1 << 20);
            store.again.dropped((file_path, 0, 0), 0);
            store
                .again
                .asked((file_path, 0, 0), 1, crate::keptagain::limit(8));
        }
        assert_eq!(store.again.holding(), 6);
        for file_path in 0..4 {
            assert!(store.find(callback(file_path), &[0; 14], 0).is_some());
            assert!(store.again.holding() <= crate::keptagain::limit(store.kept.len()));
        }
        assert_eq!(store.kept.len(), 4);
        assert_eq!(store.again.holding(), 3);
    }

    #[test]
    fn a_compaction_drop_ends_protection_and_counts_as_a_drop() {
        let mut store = Store {
            again: crate::keptagain::Guard::forced(true),
            ..Store::default()
        };
        let callback = |file_path| Name {
            path: file_path,
            index: 0,
            first: 0,
        };
        for file_path in 0..4 {
            stored(
                &mut store,
                callback(file_path),
                if file_path < 2 { 7 } else { 8 },
                0,
                1 << 20,
            );
            store.again.dropped((file_path, 0, 0), 0);
            store
                .again
                .asked((file_path, 0, 0), 1, crate::keptagain::limit(4));
        }
        assert_eq!(store.again.holding(), 3);
        let discarded = store.drop_where(0, |s| s.hosted.heap() == 7);
        assert_eq!(
            discarded
                .iter()
                .map(|this_dropped| this_dropped.bytes)
                .sum::<u64>(),
            2 << 20
        );
        assert_eq!(store.kept.len(), 2);
        assert_eq!(
            store.again.holding(),
            1,
            "the dropped ones lose protection and the share follows two kept"
        );
        store.again.asked((0, 0, 0), 2, 10);
        assert_eq!(
            store.again.holding(),
            2,
            "a compaction drop is remembered: asked again soon, it is protected"
        );
    }

    #[test]
    fn mips_trim_offer_and_let_go_enforce_age_held_toctou_and_made_again() {
        let mut store = Store {
            again: crate::keptagain::Guard::forced(false),
            ..Store::default()
        };
        let callback = |file_path| Name {
            path: file_path,
            index: 0,
            first: 0,
        };
        // Ensure host::moment() is ahead of our synthetic kept_moment timestamps.
        let current_time = crate::host::moment().max((10_000u64 << 32) | 10_000);
        let old_ts = 0u64;

        let h_cold = stored(&mut store, callback(1), 7, 0, 4 << 20);
        let h_held = stored(&mut store, callback(2), 7, 0, 4 << 20);
        let h_toctou = stored(&mut store, callback(3), 7, 0, 4 << 20);
        let _h_shown = stored(&mut store, callback(4), 7, 1, 4 << 20);

        // Set timestamps so all three kept entries look arbitrarily old, and release our local clone of h_cold & h_toctou.
        for file_path in [1u32, 2, 3] {
            store
                .by_name
                .get_mut(&callback(file_path))
                .unwrap()
                .kept_moment = old_ts;
        }
        drop(h_cold);
        drop(h_toctou);
        // Keep `h_held` alive so Arc::strong_count == 2 -> held!

        let mut offered = Vec::new();
        // Zero threshold tests candidate collection & held tagging directly.
        store.trim_offer(0, 0, &mut offered);
        assert_eq!(
            offered.len(),
            3,
            "only kept (users==0) textures are offered, never shown"
        );
        let c_cold = offered
            .iter()
            .find(|this_offered| store.kept.get(&this_offered.key[0]) == Some(&callback(1)))
            .copied()
            .unwrap();
        let c_held = offered
            .iter()
            .find(|this_offered| store.kept.get(&this_offered.key[0]) == Some(&callback(2)))
            .copied()
            .unwrap();
        let c_toctou = offered
            .iter()
            .find(|this_offered| store.kept.get(&this_offered.key[0]) == Some(&callback(3)))
            .copied()
            .unwrap();
        assert!(!c_cold.held);
        assert!(
            c_held.held,
            "extra Arc reference must mark kept mip candidate held"
        );
        assert!(!c_toctou.held);

        // Mutate TOCTOU entry's kept_moment before trim_let_go.
        store.by_name.get_mut(&callback(3)).unwrap().kept_moment = current_time;

        let evicted = store.trim_let_go(&[c_cold, c_held, c_toctou], 100, current_time);
        assert_eq!(
            evicted.len(),
            1,
            "only cold, unheld, untouched kept mip may be evicted"
        );
        assert!(!store.by_name.contains_key(&callback(1)));
        assert!(
            store.by_name.contains_key(&callback(2)),
            "held kept mip must survive"
        );
        assert!(
            store.by_name.contains_key(&callback(3)),
            "TOCTOU-touched kept mip must survive"
        );
        assert!(store.trimmed_recent.contains_key(&callback(1)));

        // Re-requesting the evicted mip records made_again and marks re-entered Stored `back = true`.
        let earlier =
            crate::cardmem::trim::stats().made_again[crate::cardmem::trim::Kind::Mips as usize];
        assert!(store.find(callback(1), &[0; 14], 0).is_none());
        let later =
            crate::cardmem::trim::stats().made_again[crate::cardmem::trim::Kind::Mips as usize];
        assert_eq!(later, earlier + 1);
        let re_hosted = Hosted::for_test(7);
        assert!(store.enter(callback(1), [0; 14], &re_hosted, None));
        assert!(
            store.by_name[&callback(1)].back,
            "re-entered trimmed mip must carry back=true protection"
        );
        drop(h_held);
    }

    #[test]
    fn trim_forced_bypasses_same_frame_look_skip_and_try_trim_is_non_blocking() {
        let frame = crate::frame::current();
        assert!(should_skip_look(false, Some(frame), frame, false));
        assert!(!should_skip_look(true, Some(frame), frame, false));
        assert!(!should_skip_look(
            false,
            Some(frame.wrapping_sub(1)),
            frame,
            false
        ));
        assert!(!should_skip_look(false, Some(frame), frame, true));

        let mut store = Store {
            again: crate::keptagain::Guard::forced(false),
            limit: 16 << 20,
            looked: Some(frame),
            ..Store::default()
        };
        let name = Name {
            path: 99,
            index: 0,
            first: 0,
        };
        let stored_result = stored(&mut store, name, 7, 0, 4 << 20);
        drop(stored_result);

        // Normal same-frame trim skips card re-check and respects existing limit.
        store.trim();
        assert_eq!(store.limit, 16 << 20);
        assert!(
            store.by_name.contains_key(&name),
            "same-frame unforced trim must skip card re-check"
        );

        // try_trim_for_pressure must never block if MIPS is already held.
        let _guard = MIPS.lock().unwrap_or_else(|error| error.into_inner());
        try_trim_for_pressure();
    }

    #[test]
    fn protected_kept_textures_never_pass_three_quarters_and_one_pass_over_each_a_frame() {
        let mut store = Store {
            again: crate::keptagain::Guard::forced(true),
            ..Store::default()
        };
        store.limit = 64 << 20;
        let callback = |file_path| Name {
            path: file_path,
            index: 0,
            first: 0,
        };
        for file_path in 0..8 {
            let lookup_key = (file_path, 0, 0);
            store.again.dropped(lookup_key, 0);
            store.again.asked(lookup_key, 1, crate::keptagain::limit(8));
        }
        assert_eq!(store.again.holding(), 6);
        assert!(
            store.again.holding() * crate::keptagain::PROTECTED_SHARE.1
                <= 8 * crate::keptagain::PROTECTED_SHARE.0
        );
        for file_path in 0..8 {
            stored(&mut store, callback(file_path), 1, 0, 1 << 20);
        }
        let frame = 5;
        let mut passes = 0;
        let mut drops = 0;
        while drops < 8 {
            let Some(raw_bytes) = store.drop_oldest(frame) else {
                break;
            };
            if raw_bytes == 0 {
                passes += 1;
            } else {
                drops += 1;
            }
            assert!(
                passes <= 8,
                "pass-overs a frame are bounded by the kept count"
            );
            assert!(
                store.again.holding() <= crate::keptagain::limit(store.kept.len()),
                "the share follows the kept count"
            );
        }
        assert!(store.kept.is_empty());
        assert!(passes <= 8);
        assert_eq!(drops, 8);
    }
}

/// Diagnostics builds with `VELO_KEPT_CHECK=1` (read once): a change
/// answered from the store is still read and detiled as before, and the
/// hash of each piece it detiles is compared with the hash of what filled
/// the found texture there ([`Stored::hashes`], made at its fill and
/// carried through the card copies of the levels a change keeps). The
/// found texture is the one shown all the same.
fn kept_check() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| env::var_os("VELO_KEPT_CHECK").is_some_and(|value| value == "1"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

/// How many differences [`compare`] says, each with its piece.
const DIFFERENCES_SAID: u64 = 8;
static DIFFERENCES: AtomicU64 = AtomicU64::new(0);

/// The pieces a read for the check detiled (`hashes`) against what filled
/// the found texture: counted compared and different, the first few said.
fn compare(check: &Check, raw_handle: u64, hashes: &[((u32, u32), u64)]) {
    for &((level, slice), digest) in hashes {
        let Some(&(expected, category, shifted)) = check
            .expected
            .as_ref()
            .and_then(|this_expected| this_expected.get(&(level, slice)))
        else {
            add(CHECK_UNCOMPARED, 1);
            continue;
        };
        add(CHECK_COMPARED, 1);
        if expected == digest {
            continue;
        }
        add(CHECK_DIFFERENT, 1);
        let what = || {
            format!(
                "{:?}: level {level} slice {slice} read by handle {raw_handle:#x} ({:?}, shifted {}) differs from what filled \
                 the found texture there (read by a handle {category:?}, shifted {shifted})",
                check.name, check.kind, check.shifted
            )
        };
        if DIFFERENCES.fetch_add(1, Relaxed) < DIFFERENCES_SAID {
            tracing::debug!("kept mip textures: the check: {}", what());
        }
        premise(KEPT_DIFFERENT, what);
    }
}

// ---------------------------------------------------------------------------
// Loaded handles.

/// A loaded texture at its place (`tex_init_loaded_q`, replaced whole in
/// the front end): what [`hand_out_loaded`] takes.
#[derive(Clone, Copy, Debug)]
pub struct Loaded {
    /// The title's texture object (its address: a name for the
    /// diagnostics).
    pub texture: usize,
    /// The console description as it stands when the title creates the
    /// texture's resource (the level count cut to what its bytes hold).
    pub desc: [u32; 14],
    /// The texture's bytes in title memory, whole there (a resource's
    /// chunks are read before its place), and their size.
    pub memory: usize,
    pub size: u64,
    /// Maximum prefix the title's CPU row reader can address for this width.
    pub row_prefix_len: usize,
}

/// A loaded handle's own part of its record.
struct Loading {
    /// The texture's memory field names the handle ([`field_names`]), and
    /// whether the front end has said so once (before that the handle lives
    /// whatever names it: the title is creating its resource).
    field: bool,
    told: bool,
    /// The layer's resource objects at the handle that live
    /// (`crate::resource` `at_handle`).
    objects: u32,
    /// Original bytes, including tile padding that no GPU readback can supply.
    /// Discarded when a resource object can start changing the texture.
    row_prefix: Option<Arc<[u8]>>,
    /// Its upload while the drain has not sent it ([`sent`]): where
    /// [`level_image`] reads its levels; and whether the drain has sent its
    /// upload and exchange (its texture is in its resting state from then).
    unsent: Option<Unsent>,
    sent: bool,
    relocated_from: Option<Arc<Hosted>>,
}

impl Loading {
    fn relocating(&mut self, hosted: Arc<Hosted>) {
        self.relocated_from.get_or_insert(hosted);
    }

    fn mark_sent(&mut self) -> (Option<Unsent>, Option<Arc<Hosted>>) {
        let unsent = self.unsent.take();
        self.sent = true;
        (unsent, self.relocated_from.take())
    }

    fn card_source(&self, displayed: &Arc<Hosted>) -> Option<Arc<Hosted>> {
        self.sent.then(|| {
            self.relocated_from
                .clone()
                .unwrap_or_else(|| displayed.clone())
        })
    }
}

/// A loaded handle's upload memory, kept until its upload is on the queue.
struct Unsent {
    /// Keeps the memory mapped.
    buffer: Arc<PooledUpload>,
    /// The mapping's start: the footprints' offsets are from there.
    base: *const u8,
    copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}
// SAFETY: detiling finishes before publication. The upload allocation is
// dedicated or cut from an append-only arena, and the card only reads it.
unsafe impl Send for Unsent {}

thread_local! {
    /// The loaded textures handed out on this thread since its last place
    /// ended ([`placed_pages`]): handle, memory, bytes.
    static NOTES: std::cell::RefCell<Vec<(u64, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A handle for loaded texture `l`, its texture complete at once: the bytes
/// at `l.memory` are detiled here, on the calling thread, into upload
/// memory by the full layout of `l.desc` (the levels and places the texture
/// events take for the description, `crate::texevents::handle_shape`), and
/// their upload is queued for the next submission's drain; the handle shows
/// that texture from now on, and its level set never changes. The texture
/// rests in the shader-read and copy-source states
/// (`crate::texevents::Hosted::for_loaded`). Its range is noted for this
/// thread's place ([`placed_pages`]). Never 0.
pub fn hand_out_loaded(this_loaded: &Loaded) -> u64 {
    let _zone = velo_tracy::zone!("mips: a loaded texture handed out");
    add(LOADED_HANDED, 1);
    let lookup_key = resource::placed_desc_key(&this_loaded.desc);
    let shape = texevents::handle_shape(&lookup_key, 0);
    let hosted = shape.as_deref().and_then(Hosted::for_loaded);
    let texture = this_loaded.texture;
    let raw_bytes: &[u8] = if this_loaded.memory == 0 || this_loaded.size == 0 {
        &[]
    } else {
        // SAFETY: the title's storage read filled this range before placement.
        unsafe { slice::from_raw_parts(this_loaded.memory as *const u8, this_loaded.size as usize) }
    };
    let prefix_length = this_loaded.row_prefix_len.min(raw_bytes.len());
    let row_prefix = (prefix_length != 0).then(|| Arc::from(&raw_bytes[..prefix_length]));
    let span = Range {
        kind: Kind::Whole,
        texinfo: this_loaded.texture,
        class: 0,
        desc: this_loaded.desc,
        first: 0,
        size: this_loaded.size,
        cpu_read: false,
        shifted: false,
        content: None,
    };
    let mut record = Record {
        range: span,
        key: lookup_key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: 0,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: Some(Box::new(Loading {
            field: false,
            told: false,
            objects: 0,
            row_prefix,
            unsent: None,
            sent: false,
            relocated_from: None,
        })),
    };
    let mut operations = Vec::new();
    match (&shape, &hosted) {
        (Some(shape), Some(hosted)) if !raw_bytes.is_empty() => {
            let mips = shape.layout().desc.mips;
            let detile_result = detile(
                shape,
                hosted,
                (0, mips),
                0,
                raw_bytes,
                false,
                None,
                LOADED_BYTES,
                false,
                false,
            );
            if detile_result.upload.is_some() && mips_precreate_enabled() {
                let _ = hosted.texture(Maker::Thread);
            }
            let layout = shape.layout();
            let slices = if layout.desc.dimension == velo_formats::texture::Dimension::Tex3d {
                1
            } else {
                layout.slices
            };
            let missing =
                (mips * slices) as usize - detile_result.done.len().min((mips * slices) as usize);
            if detile_result.misplaced || missing > 0 {
                premise(PLACE, || {
                    format!(
                        "loaded texture {texture:#x}: {missing} of its (level, slice) pieces are not in its {:#x} bytes \
                         where the layout puts them (size {:#x}): not uploaded",
                        this_loaded.size, layout.size
                    )
                });
            }
            if let Some(Op::Upload { buffer, copies, .. }) = &detile_result.upload
                && let Some(loading) = record.loaded.as_mut()
            {
                loading.unsent = Some(Unsent {
                    buffer: buffer.clone(),
                    base: detile_result.base,
                    copies: copies.clone(),
                });
            }
            operations.extend(detile_result.upload);
            operations.push(Op::Shows {
                handle: 0,
                hosted: hosted.clone(),
            });
            record.shown = Some((0, shape.clone(), hosted.clone()));
        }
        _ => premise(PLACE, || {
            format!(
                "the layout library knows no console layout of loaded texture {texture:#x}'s description, or it has \
                 no bytes: it is not uploaded"
            )
        }),
    }
    let raw_handle = with_mips(|m| {
        let raw_handle = insert(m, record);
        if raw_handle == HANDLE {
            return raw_handle;
        }
        // The entry and the ops under the queue's lock, as at a change's
        // completion: a drain takes both or neither.
        if let (Some(shape), Some(hosted)) = (&shape, &hosted)
            && let Some(Op::Shows {
                handle: this_handle,
                ..
            }) = operations.last_mut()
        {
            *this_handle = raw_handle;
            OPS.publish(operations, || {
                texevents::handle_shows(raw_handle, lookup_key, 0, shape.clone(), hosted.clone())
            });
        }
        raw_handle
    });
    if raw_handle != HANDLE {
        NOTES.with(|n| {
            n.borrow_mut()
                .push((raw_handle, this_loaded.memory, this_loaded.size as usize))
        });
    }
    raw_handle
}

/// Whether `handle` is a loaded handle that lives.
pub fn is_loaded(raw_handle: u64) -> bool {
    with_mips(|m| record(m, raw_handle).is_ok_and(|value| value.loaded.is_some()))
}

/// Whether the texture's memory field names loaded handle `handle`: true
/// when `tex_create_d3d_resource` has returned and kept it there, false
/// when it has not (it kept 0, or took a committed way) and from the
/// replaced `tex_release`. The handle is released when neither the field
/// nor an object of the layer's names it any more; one that nothing names
/// when the front end first says is counted. Idempotent; a handle of the
/// other kind, or one not known, is left alone.
pub fn field_names(raw_handle: u64, names: bool) {
    with_mips(|m| {
        let Ok(r) = record(m, raw_handle) else { return };
        let Some(this_loaded) = r.loaded.as_mut() else {
            return;
        };
        let first = !this_loaded.told;
        this_loaded.told = true;
        this_loaded.field = names;
        if this_loaded.field || this_loaded.objects > 0 {
            return;
        }
        if first {
            add(UNNAMED, 1);
        }
        add(LOADED_RELEASED, 1);
        free(m, raw_handle);
    });
}

/// The answer to an object asked for at a handle (`crate::resource`
/// `create_at_address`, device method 0x428).
pub(crate) enum AtHandle {
    /// A mip handle, or one not known: success with no object, as before.
    Mip,
    /// A loaded handle: an object whose texture is this one, in this
    /// resting state (a host resource state).
    Loaded(ID3D12Resource, u32),
    /// Refused (said).
    Refused,
}

/// An object of description `words` in initial layout `layout` (the title's
/// barrier layout) asked for at `handle`. At a loaded handle the object
/// names the handle from here until [`object_gone`] (also when its texture
/// cannot be made: then it is gone here).
pub(crate) fn object_asked(raw_handle: u64, data_words: &[u32; 14], layout: u32) -> AtHandle {
    let hosted = with_mips(|m| {
        let r = match record(m, raw_handle) {
            Ok(r) => r,
            Err(category) => {
                add(OBJECTS_ASKED, 1);
                premise(category, || {
                    format!("a resource object asked for at {raw_handle:#x}")
                });
                return Err(AtHandle::Mip);
            }
        };
        if r.loaded.is_none() {
            add(OBJECTS_ASKED, 1);
            return Err(AtHandle::Mip);
        }
        let texinfo = r.range.texinfo;
        // The description's layout word (11) names how the memory at the
        // address is tiled. The title leaves it 0 where the place named
        // one, in the place's own tracked path (`tex_create_d3d_resource`,
        // its description made with no swizzle allowed, 0x14193E066) and in
        // the promotion of a placed texture
        // (`tex_ensure_d3d_resource_at_address` 0x1456F7FC0): the object is
        // of the same texels, which the handle's texture holds detiled, so
        // a 0 there is the handle's own.
        let mut requested = resource::placed_desc_key(data_words);
        if requested[11] == 0 {
            requested[11] = r.key[11];
        }
        if requested != r.key {
            premise(OTHER_DESC, || {
                format!(
                    "a resource object asked for at loaded handle {raw_handle:#x} (texture {texinfo:#x}) with description \
                     {data_words:x?}, not the handle's {:x?}: refused",
                    r.key
                )
            });
            return Err(AtHandle::Refused);
        }
        // The layouts that write: render target, unordered access, depth
        // write, copy and resolve destination, and the queue-specific
        // unordered access and copy destination ones.
        const WRITES: [u32; 9] = [2, 3, 4, 8, 10, 20, 23, 26, 29];
        if WRITES.contains(&layout) {
            premise(LAYOUT, || {
                format!(
                    "a resource object asked for at loaded handle {raw_handle:#x} (texture {texinfo:#x}) in layout {layout}, \
                     which writes"
                )
            });
        }
        let Some((_, _, hosted)) = r.shown.clone() else {
            premise(PLACE, || {
                format!(
                    "a resource object asked for at loaded handle {raw_handle:#x}, which has no texture: refused"
                )
            });
            return Err(AtHandle::Refused);
        };
        if let Some(this_loaded) = r.loaded.as_mut() {
            this_loaded.objects += 1;
        }
        Ok(hosted)
    });
    let hosted = match hosted {
        Ok(hosted) => hosted,
        Err(answer) => return answer,
    };
    // Made outside the handles' lock (the object names the handle already,
    // so it lives meanwhile).
    match hosted.texture(Maker::Slot) {
        Some(texture) => {
            // The reference acquired above pins the record. Invalidate before
            // publishing the object, even if it starts in a read-only layout.
            with_mips(|m| {
                if let Ok(r) = record(m, raw_handle)
                    && let Some(this_loaded) = r.loaded.as_mut()
                {
                    this_loaded.row_prefix = None;
                }
            });
            add(OBJECTS_MADE, 1);
            AtHandle::Loaded(texture.clone(), hosted.rest().0 as u32)
        }
        None => {
            premise(PLACE, || {
                format!(
                    "a resource object asked for at loaded handle {raw_handle:#x}, whose texture the host did not make: refused"
                )
            });
            object_gone(raw_handle);
            AtHandle::Refused
        }
    }
}

/// The layer's object at loaded handle `handle` is gone (the title's last
/// Release landed, or the object was refused): it names the handle no
/// more.
pub(crate) fn object_gone(raw_handle: u64) {
    with_mips(|m| {
        let Ok(r) = record(m, raw_handle) else { return };
        let Some(this_loaded) = r.loaded.as_mut() else {
            return;
        };
        this_loaded.objects = this_loaded.objects.saturating_sub(1);
        if !this_loaded.told || this_loaded.field || this_loaded.objects > 0 {
            return;
        }
        add(LOADED_RELEASED, 1);
        free(m, raw_handle);
    });
}

/// The title mapped the layer's object at loaded handle `handle`: it is
/// given the handle, which faults where it is used as an address.
pub(crate) fn object_mapped(raw_handle: u64) {
    premise(MAPPED, || {
        format!("the resource object at loaded handle {raw_handle:#x} was mapped: given the handle")
    });
}

/// A texture view (`view`) or object of the title's, of description `desc`,
/// at `address` in the streaming arena. A resource's texture there is a
/// loaded texture, at its handle; the title's kind-3 external allocations
/// are in the arena too and hold textures of their own at their address
/// (the video planes, the composed sets, the render targets made in them),
/// which no place
/// covers. So the premise is broken by a texture in a resource's physical
/// chunk: one already placed (a streamed final range,
/// `crate::streamed::placed`), or one this thread's place is making, which
/// is known only at its end ([`placed_arena_textures`]): the texture is
/// noted for this thread until then.
pub(crate) fn arena_texture(address: u64, resource_view: bool, descriptor: &[u32; 14]) {
    if finals::in_class(Class::Streamed, address as usize) {
        in_chunk(address, resource_view, descriptor);
        return;
    }
    ARENA_NOTES.with(|n| {
        let mut n = n.borrow_mut();
        if n.len() == ARENA_NOTED {
            n.pop_front();
        }
        n.push_back((address, resource_view, *descriptor));
    });
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's physical chunks): the arena textures noted on this thread
/// since its last place that lie in one of them break the premise; the
/// notes go, whatever they were.
pub(crate) fn placed_arena_textures(chunks: &[(usize, usize)]) {
    let notes = ARENA_NOTES.with(|n| mem::take(&mut *n.borrow_mut()));
    for (address, resource_view, descriptor) in notes {
        let location = address as usize;
        if chunks
            .iter()
            .any(|&(item, this_item)| location >= item && location - item < this_item)
        {
            in_chunk(address, resource_view, &descriptor);
        }
    }
}

/// A texture of the title's in a resource's chunk ([`arena_texture`]).
/// Beside the premise's count, each kind and description is said the first
/// time it is seen, so a run names what the title makes there (the first
/// [`ARENA_SAID`] of them).
fn in_chunk(address: u64, resource_view: bool, desc: &[u32; 14]) {
    let kind = if resource_view { "view" } else { "object" };
    premise(ARENA, || {
        format!("a texture {kind} at {address:#x}, in a resource's chunk, of description {desc:x?}")
    });
    let mut seen = ARENA_SEEN.lock().unwrap_or_else(|error| error.into_inner());
    if seen.len() < ARENA_SAID && seen.insert((resource_view, *desc)) {
        tracing::debug!(
            "mip handles: a texture {kind} in a resource's chunk of a description not seen there before \
             (number {} of at most {ARENA_SAID} said): at {address:#x}, description {desc:x?}",
            seen.len()
        );
    }
}

/// How many distinct textures in a resource's chunk [`in_chunk`] says.
const ARENA_SAID: usize = 64;
static ARENA_SEEN: Mutex<BTreeSet<(bool, [u32; 14])>> = Mutex::new(BTreeSet::new());

/// The arena textures a thread notes at most until its next place ends:
/// the oldest go first (a thread that never places, a view writer, holds
/// no more).
const ARENA_NOTED: usize = 256;

thread_local! {
    /// The arena textures not in a placed chunk made on this thread since
    /// its last place ended ([`arena_texture`]): address, view, description.
    static ARENA_NOTES: std::cell::RefCell<VecDeque<(u64, bool, [u32; 14])>> =
        const { std::cell::RefCell::new(VecDeque::new()) };
}

type Released = Vec<(Option<Unsent>, Option<Arc<Hosted>>)>;

static SENT_QUEUE: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static SENT_PENDING: AtomicBool = AtomicBool::new(false);

fn queue_sent(handles: &[u64]) {
    let mut sent_queue = SENT_QUEUE.lock().unwrap_or_else(|error| error.into_inner());
    sent_queue.extend_from_slice(handles);
    SENT_PENDING.store(true, Release);
}

fn drain_sent(mips: &mut Mips) -> Released {
    if !SENT_PENDING.load(Acquire) {
        return Vec::new();
    }
    let handles = {
        let mut sent_queue = SENT_QUEUE.lock().unwrap_or_else(|error| error.into_inner());
        SENT_PENDING.store(false, Relaxed);
        mem::take(&mut *sent_queue)
    };
    let mut released = Vec::new();
    for raw_handle in handles {
        if let Ok(r) = record(mips, raw_handle)
            && let Some(this_loaded) = r.loaded.as_mut()
        {
            let pair = this_loaded.mark_sent();
            if pair.0.is_some() || pair.1.is_some() {
                released.push(pair);
            }
        }
    }
    released
}

fn try_drain_sent() -> bool {
    let mut g = match MIPS.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return false,
    };
    let retained = HeldHere::mark();
    let released = drain_sent(g.get_or_insert_with(Mips::default));
    drop(g);
    drop(retained);
    drop(released);
    true
}

fn wake_sent_drainer() {
    static WAKE: OnceLock<Option<SyncSender<()>>> = OnceLock::new();
    let wake = WAKE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        Builder::new()
            .name("velo-mip-sent".into())
            .spawn(move || {
                for () in rx {
                    with_mips(|_| ());
                }
            })
            .ok()
            .map(|_| tx)
    });
    match wake {
        Some(tx) => {
            let _ = tx.try_send(());
        }
        None => with_mips(|_| ()),
    }
}

pub(crate) fn sent(handles: &[u64]) {
    if handles.is_empty() {
        return;
    }
    queue_sent(handles);
    if !try_drain_sent() {
        wake_sent_drainer();
    }
}

/// A reader's plain image of title level `level` of loaded handle
/// `handle`'s texture: tight rows (of blocks), slices in order. From its
/// upload memory while the drain has not sent its upload; else copied on
/// the card into a read-back buffer by a list of the layer's own on the
/// graphics queue, behind the upload, with a fence of its own, which this
/// thread waits for (`Host::read_now`). The texture is in its resting
/// state, which a copy reads, as no list moves a texture with no object.
/// None, with the premise said: not a live loaded handle, a texture with a
/// resource object (its state is the title's lists'), a level not held.
pub fn level_image(raw_handle: u64, level: u32) -> Option<CpuImage> {
    let _zone = velo_tracy::zone!("mips: a loaded level's image");
    enum Got {
        Upload(Arc<PooledUpload>, *const u8, Plan),
        Card(Arc<Hosted>, Plan),
    }
    let actual = with_mips(|m| {
        let r = match record(m, raw_handle) {
            Ok(r) => r,
            Err(category) => {
                premise(category, || {
                    format!("level_image({raw_handle:#x}, {level})")
                });
                return None;
            }
        };
        let texinfo = r.range.texinfo;
        let Some(this_loaded) = r.loaded.as_ref() else {
            premise(OTHER_KIND, || {
                format!("level_image({raw_handle:#x}, {level}) of a mip handle")
            });
            return None;
        };
        if this_loaded.objects > 0 {
            premise(READ_OBJECT, || {
                format!(
                    "level {level} of loaded texture {texinfo:#x} (handle {raw_handle:#x}) asked for: it has a resource object"
                )
            });
            return None;
        }
        let Some((_, shape, displayed)) = r.shown.clone() else {
            premise(NOT_READ, || {
                format!(
                    "level {level} of loaded handle {raw_handle:#x} asked for: it has no texture"
                )
            });
            return None;
        };
        let hosted = this_loaded.card_source(&displayed).unwrap_or(displayed);
        let Some(mut chosen_plan) = plan(&shape, &hosted, level) else {
            premise(NOT_READ, || {
                format!(
                    "level {level} of loaded handle {raw_handle:#x} asked for: it does not hold it"
                )
            });
            return None;
        };
        match &this_loaded.unsent {
            Some(u) => {
                if let Err(sub) = upload_footprints(&mut chosen_plan.parts, &u.copies) {
                    premise(NOT_READ, || {
                        format!(
                            "level {level} of loaded handle {raw_handle:#x} asked for: subresource {sub} was not detiled"
                        )
                    });
                    return None;
                }
                Some(Got::Upload(u.buffer.clone(), u.base, chosen_plan))
            }
            None if this_loaded.sent => Some(Got::Card(hosted, chosen_plan)),
            None => {
                premise(NOT_READ, || {
                    format!(
                        "level {level} of loaded handle {raw_handle:#x} asked for: it had no upload memory"
                    )
                });
                None
            }
        }
    })?;
    let (hosted, chosen_plan) = match actual {
        Got::Upload(buffer, base, chosen_plan) => {
            // SAFETY: the cloned resource keeps the mapping alive even if
            // the handle is sent or released. The footprints name an
            // immutable upload cut; the drain can read it concurrently.
            let raw_bytes = unsafe {
                tight(
                    base,
                    &chosen_plan.parts,
                    chosen_plan.rows,
                    chosen_plan.row_bytes,
                )
            };
            drop(buffer);
            add(IMAGES_UPLOAD, 1);
            return Some(chosen_plan.image(raw_bytes));
        }
        Got::Card(hosted, chosen_plan) => (hosted, chosen_plan),
    };
    let began = std::time::Instant::now();
    let read = host::host()
        .zip(hosted.made())
        .and_then(|(host, texture)| host.read_now(texture, &chosen_plan.parts, chosen_plan.total));
    add(WAIT_US, began.elapsed().as_micros() as u64);
    let Some(raw_bytes) = read else {
        premise(NOT_READ, || {
            format!(
                "level {level} of loaded handle {raw_handle:#x} could not be read back from the card"
            )
        });
        return None;
    };
    add(IMAGES_CARD, 1);
    // SAFETY: the read-back buffer's bytes hold each footprint.
    let raw_bytes = unsafe {
        tight(
            raw_bytes.as_ptr(),
            &chosen_plan.parts,
            chosen_plan.rows,
            chosen_plan.row_bytes,
        )
    };
    Some(chosen_plan.image(raw_bytes))
}

/// Share the original row prefix if it covers the request (or the entire
/// placement, for a short texture). A resource object permanently invalidates
/// this snapshot even after its last Release. Readers keep their own reference.
pub fn placed_row_prefix(raw_handle: u64, length: usize) -> Option<Arc<[u8]>> {
    with_mips(|m| {
        let record_result = record(m, raw_handle).ok()?;
        let raw_bytes = record_result.loaded.as_ref()?.row_prefix.as_ref()?;
        (raw_bytes.len() >= length.min(record_result.range.size as usize))
            .then(|| raw_bytes.clone())
    })
}

/// The first `len` bytes of loaded handle `handle`'s memory as the title
/// placed them (fewer where the texture is smaller), for title code that
/// reads a texture's memory itself, with no layout object (`apps/velo`
/// `mips.rs` `rows_from_memory`): the plain images ([`level_image`]) of the
/// levels that begin there, each put back by the layout the bytes came in
/// (`velo_formats::texture::Layout::tile`). What the layout leaves
/// between levels is zero. None, with the premise said: not a live loaded
/// handle, a level's image not to be had, a layout with no address for an
/// element.
pub fn memory_start(raw_handle: u64, length: usize) -> Option<Vec<u8>> {
    let _zone = velo_tracy::zone!("mips: a loaded texture's memory rebuilt");
    let layout = with_mips(|m| match record(m, raw_handle) {
        Ok(r) if r.loaded.is_some() => r.shown.as_ref().map(|(_, shape, _)| shape.layout().clone()),
        _ => None,
    });
    let Some(layout) = layout else {
        premise(NOT_READ, || {
            format!("the memory of loaded handle {raw_handle:#x} asked for: it has no texture")
        });
        return None;
    };
    let length = length.min(layout.size as usize);
    let three_d = layout.desc.dimension == velo_formats::texture::Dimension::Tex3d;
    let slices = if three_d { 1 } else { layout.slices };
    let mut tiled = vec![0u8; layout.size as usize];
    for level in 0..layout.desc.mips.min(layout.mips.len() as u32) {
        let mut picture = None;
        for slice in 0..slices {
            if place(&layout, level, slice).0 >= length as u64 {
                continue;
            }
            if picture.is_none() {
                picture = Some(level_image(raw_handle, level)?);
            }
            let this_image = picture.as_ref()?;
            let slice_bytes = this_image.row_bytes as usize * this_image.rows as usize;
            let table_rows = if three_d {
                this_image.bytes.get(..)
            } else {
                this_image.bytes.get(slice as usize * slice_bytes..)
            };
            let put = table_rows.map(|table_rows| {
                layout.tile(
                    &mut tiled,
                    level,
                    slice,
                    table_rows,
                    this_image.row_bytes as usize,
                    slice_bytes,
                )
            });
            if !matches!(put, Some(Ok(()))) {
                premise(NOT_READ, || {
                    format!(
                        "the memory of loaded handle {raw_handle:#x} asked for: level {level} of slice {slice} is not put back by its layout ({put:?})"
                    )
                });
                return None;
            }
        }
    }
    tiled.truncate(length);
    Some(tiled)
}

/// A level's subresources, one per slice, and their footprints packed in a
/// read-back buffer of `total` bytes; the rows of each depth slice of a
/// subresource and the bytes of a row with no padding; the level's size.
struct Plan {
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    total: u64,
    rows: u32,
    row_bytes: u32,
    width: u32,
    height: u32,
    depth: u32,
}

impl Plan {
    fn image(&self, raw_bytes: Vec<u8>) -> CpuImage {
        CpuImage {
            bytes: raw_bytes.into(),
            width: self.width,
            height: self.height,
            depth: self.depth,
            row_bytes: self.row_bytes,
            rows: self.rows,
        }
    }
}

/// The [`Plan`] of title level `level` of `hosted` (of `shape`).
fn plan(shape: &Shape, hosted: &Hosted, level: u32) -> Option<Plan> {
    let host = host::host()?;
    let descriptor_result = hosted.desc();
    let three_d = descriptor_result.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d {
        1
    } else {
        u32::from(descriptor_result.DepthOrArraySize).max(1)
    };
    let (base, _) = shape.levels();
    let mut pieces = Vec::with_capacity(slices as usize);
    let (mut total, mut table_rows, mut row_bytes) = (0u64, 0u32, 0u64);
    for slice in 0..slices {
        let sub = subresource(shape, hosted, level, slice)?;
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut raw_bytes = 0u64;
        total = total.next_multiple_of(PLACEMENT);
        // SAFETY: outputs for one subresource.
        unsafe {
            host.device.GetCopyableFootprints(
                descriptor_result,
                sub,
                1,
                total,
                Some(&mut f),
                Some(&mut table_rows),
                Some(&mut row_bytes),
                Some(&mut raw_bytes),
            );
        }
        if raw_bytes == u64::MAX || raw_bytes == 0 {
            return None;
        }
        total += raw_bytes;
        pieces.push((sub, f));
    }
    let host_level = level.checked_sub(base)?;
    let depth = if three_d {
        (u32::from(descriptor_result.DepthOrArraySize) >> host_level).max(1)
    } else {
        slices
    };
    Some(Plan {
        parts: pieces,
        total,
        rows: table_rows,
        row_bytes: u32::try_from(row_bytes).ok()?,
        width: u32::try_from((descriptor_result.Width >> host_level).max(1)).ok()?,
        height: (descriptor_result.Height >> host_level).max(1),
        depth,
    })
}

/// Substitute the detiler's offsets and pitches without changing slice order.
fn upload_footprints(
    pieces: &mut [(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    copies: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
) -> Result<(), u32> {
    for (sub, footprint) in pieces {
        *footprint = copies
            .iter()
            .find(|duplicate| duplicate.0 == *sub)
            .ok_or(*sub)?
            .1;
    }
    Ok(())
}

/// The pieces `parts` (footprints from `base`) as one plain image: per
/// piece, per depth slice, `rows` rows of `row_bytes`.
///
/// # Safety
/// `base` holds every footprint.
unsafe fn tight(
    base: *const u8,
    pieces: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    table_rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    let (table_rows, row_bytes) = (table_rows as usize, row_bytes as usize);
    let mut output = Vec::with_capacity(
        pieces
            .iter()
            .map(|(_, f)| f.Footprint.Depth as usize * table_rows * row_bytes)
            .sum(),
    );
    for (_, f) in pieces {
        let pitch = f.Footprint.RowPitch as usize;
        for table_row in 0..f.Footprint.Depth as usize * table_rows {
            // SAFETY: the caller's.
            let origin = unsafe {
                slice::from_raw_parts(base.add(f.Offset as usize + table_row * pitch), row_bytes)
            };
            output.extend_from_slice(origin);
        }
    }
    output
}

#[cfg(test)]
mod upload_image_tests {
    use super::*;

    #[test]
    fn unsent_image_uses_upload_footprints_in_level_order() {
        let footprint = |displacement, pitch| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: displacement,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                RowPitch: pitch,
                Depth: 1,
                ..Default::default()
            },
        };
        let mut level = [(2, footprint(0, 2)), (6, footprint(4, 2))];
        let copies = [(6, footprint(0, 3)), (2, footprint(8, 4))];
        upload_footprints(&mut level, &copies).unwrap();

        let mapped = [21, 22, 0, 23, 24, 0, 0, 0, 11, 12, 0, 0, 13, 14];
        // SAFETY: both remapped footprints are within `mapped`.
        let picture = unsafe { tight(mapped.as_ptr(), &level, 2, 2) };
        assert_eq!(picture, [11, 12, 13, 14, 21, 22, 23, 24]);
        assert_eq!(upload_footprints(&mut level, &copies[..1]), Err(2));
    }
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's chunks, title addresses and bytes): the 4 KiB pages of the
/// streaming arena that lie wholly inside the ranges of the loaded
/// textures handed out on this thread since its last place, ranges that
/// touch taken as one, sorted and apart. A range is taken only while its
/// handle lives and when it lies inside one of the chunks and the arena;
/// the thread's notes go here whatever they were.
pub(crate) fn placed_pages(chunks: &[(usize, usize)]) -> Vec<(usize, usize)> {
    const SMALL: usize = 4096;
    let notes = NOTES.with(|n| mem::take(&mut *n.borrow_mut()));
    if notes.is_empty() {
        return Vec::new();
    }
    let alive: Vec<bool> = with_mips(|m| {
        notes
            .iter()
            .map(|&(item, ..)| record(m, item).is_ok_and(|value| value.loaded.is_some()))
            .collect()
    });
    let mut spans = Vec::with_capacity(notes.len());
    for (&(_, location, length), alive) in notes.iter().zip(alive) {
        if !pager::in_arena(location, length.max(1)) {
            add(OUTSIDE_ARENA, 1);
            add(OUTSIDE_BYTES, length as u64);
            continue;
        }
        if !alive
            || !chunks
                .iter()
                .any(|&(item, this_item)| location >= item && location + length <= item + this_item)
        {
            add(NOTES_UNUSED, 1);
            continue;
        }
        spans.push((location, location + length));
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (left, right) in spans {
        match merged.last_mut() {
            Some(latest) if left <= latest.1 => latest.1 = latest.1.max(right),
            _ => merged.push((left, right)),
        }
    }
    let noted: usize = merged.iter().map(|&(left, right)| right - left).sum();
    let pages: Vec<(usize, usize)> = merged
        .into_iter()
        .filter_map(|(left, right)| {
            let (left, right) = (left.next_multiple_of(SMALL), right / SMALL * SMALL);
            (left < right).then_some((left, right))
        })
        .collect();
    let given: usize = pages.iter().map(|&(left, right)| right - left).sum();
    add(SHARED_BYTES, (noted - given) as u64);
    pages
}

/// Bytes of loaded textures' pages given up since the start ([`given_up`]),
/// in every build.
static GIVEN_UP: AtomicU64 = AtomicU64::new(0);

/// The pages [`placed_pages`] gave were given up to the system: `discarded`
/// bytes by `DiscardVirtualMemory`, `reset` by `MEM_RESET`, `refused` by
/// neither (said once).
pub(crate) fn given_up(discarded: u64, reset: u64, rejected: u64) {
    GIVEN_UP.fetch_add(discarded + reset, Relaxed);
    add(DISCARDED_BYTES, discarded);
    add(RESET_BYTES, reset);
    if rejected > 0 {
        premise(NOT_GIVEN, || {
            format!("{rejected:#x} bytes of loaded textures' pages the system would not take back")
        });
    }
}

/// [`GIVEN_UP`].
pub(crate) fn given_up_bytes() -> u64 {
    GIVEN_UP.load(Relaxed)
}

/// The premises ([`premise`]): a handle not known (not of a handle's
/// shape, or never handed out); used after its release; a view or object
/// of another description than the handle's; bytes landing past a
/// buffer, at a handle, or twice in a buffer (requests that overlap); a
/// buffer never completed; a level's place in the layout disagreeing with a read
/// or a loaded texture's bytes; a read or issue with no change open; a
/// handle of one kind used as the other; an object at a loaded handle in a
/// layout that writes; a loaded handle's object mapped; a texture view or
/// object in the streaming arena; a CPU reader's texture with an object; a
/// level not read back; pages the system would not take back; of the kept
/// textures (module comment): a mip texture with no name; a name found
/// with another description; a read of a change answered from the store; a
/// piece detiled again that differs from what filled the found texture; no
/// budget reported for the card.
const UNKNOWN: usize = 0;
const STALE: usize = 1;
const OTHER_DESC: usize = 2;
const OUTSIDE: usize = 3;
const UNLANDED: usize = 4;
const PLACE: usize = 5;
const NO_CHANGE: usize = 6;
const OTHER_KIND: usize = 7;
const LAYOUT: usize = 8;
const MAPPED: usize = 9;
const ARENA: usize = 10;
const READ_OBJECT: usize = 11;
const NOT_READ: usize = 12;
const NOT_GIVEN: usize = 13;
const KEPT_UNNAMED: usize = 14;
const KEPT_OTHER_DESC: usize = 15;
const KEPT_READ: usize = 16;
const KEPT_DIFFERENT: usize = 17;
const KEPT_NO_BUDGET: usize = 18;
const PREMISES: usize = 19;
const PREMISE_NAMES: [&str; PREMISES] = [
    "a handle not known",
    "a handle used after its release",
    "a view or an object of another description than the handle's",
    "bytes landing past a transient buffer, at a handle, or twice in a buffer",
    "a buffer never completed (a view of levels whose reads have not landed, a release with reads to land, a failed read)",
    "a level's place in the layout disagreeing with a read's or a loaded texture's bytes or size",
    "a read or an issue with no change open",
    "a handle of one kind used as the other (a mip handle's call with a loaded handle, or the reverse)",
    "a resource object at a loaded handle asked for in a layout that writes",
    "a loaded handle's resource object mapped",
    "a texture view or object in a resource's chunk of the streaming arena (must be none: loaded textures are at their handles)",
    "a CPU reader's loaded texture with a resource object (its state is the title's lists')",
    "a loaded texture's level not read back",
    "loaded textures' pages the system would not take back",
    "a mip texture with no name (no file record for its texinfo, or the texinfo before its file's table): never kept",
    "a name found in the store with another description than the change's (the name does not name one texture)",
    "a read made for a change answered from the store",
    "a piece of a found texture detiled again differs from what filled it (VELO_KEPT_CHECK; expected 0)",
    "no budget reported for the card's memory (nothing is kept)",
];
/// Since the start, in every build.
static WRONG: [AtomicU64; PREMISES] = [const { AtomicU64::new(0) }; PREMISES];

/// A premise of the design found wrong: counted, said once per kind (with
/// `what`), in every build.
fn premise(kind: usize, what: impl FnOnce() -> String) {
    if WRONG[kind].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            "mip handles: a premise is wrong: {}: {} (said once; counted in the line \"mip handles: premises\")",
            PREMISE_NAMES[kind],
            what()
        );
    }
}

// Per-frame counts (diagnostics builds).
const HANDED_WHOLE: usize = 0;
const HANDED_IN_PLACE: usize = 1;
const GROWN: usize = 2;
const SHRUNK: usize = 3;
const RELEASED: usize = 4;
const READS: usize = 5;
const READ_BYTES: usize = 6;
const DETILED_BYTES: usize = 7;
const CARD_COPIES: usize = 8;
#[cfg(feature = "diagnostics")]
const CARD_BYTES: usize = 9;
const VIEWS: usize = 10;
const VIEWS_DEVICE: usize = 11;
const EXCHANGED: usize = 12;
const SLOTS_REMADE: usize = 13;
const OBJECTS_ASKED: usize = 14;
const NO_UPLOAD: usize = 15;
const NOT_DETILED: usize = 16;
const LOADED_HANDED: usize = 17;
const LOADED_RELEASED: usize = 18;
const LOADED_BYTES: usize = 19;
const UNNAMED: usize = 20;
const OBJECTS_MADE: usize = 21;
const IMAGES_UPLOAD: usize = 22;
const IMAGES_CARD: usize = 23;
const WAIT_US: usize = 24;
const DISCARDED_BYTES: usize = 25;
const RESET_BYTES: usize = 26;
const SHARED_BYTES: usize = 27;
const OUTSIDE_ARENA: usize = 28;
const OUTSIDE_BYTES: usize = 29;
const NOTES_UNUSED: usize = 30;
const FROM_SHOWN: usize = 31;
const FROM_KEPT: usize = 32;
const NOT_FOUND: usize = 33;
const READS_SAVED: usize = 34;
const READ_BYTES_SAVED: usize = 35;
const KEPT_ENTERED: usize = 36;
const DROPPED: usize = 37;
const DROPPED_BYTES: usize = 38;
const SUPERSEDED: usize = 39;
const NOT_INDEXED: usize = 40;
const CHECK_COMPARED: usize = 41;
const CHECK_DIFFERENT: usize = 42;
const CHECK_UNCOMPARED: usize = 43;
const COUNTS: usize = 44;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(number: usize, this_number: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[number].fetch_add(this_number, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (number, this_number, &FRAME);
}

/// The drain made `n` slots showing a handle again (`Host::texture_send`).
pub(crate) fn remade(number: u64) {
    add(SLOTS_REMADE, number);
}

/// The periodic line, beside the allocator's (`crate::host`): in a
/// diagnostics build the handles' counts per frame; in every build the
/// premises found wrong since the start, when one of the counts moved since
/// the line last said them.
pub(crate) fn line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64 / frames);
        let mb = |number: usize| c[number] / 1e6;
        if c.iter().any(|&item| item > 0.0) {
            let (live, buffers) = with_mips(|m| {
                (
                    m.slots.iter().filter(|slot| slot.record.is_some()).count(),
                    m.buffers.len(),
                )
            });
            tracing::debug!(
                "mip handles per frame: handed out {:.2} whole, {:.2} in place; level sets grown {:.2}, shrunk {:.2}; \
                 released {:.2}; reads into transient buffers {:.2}, {:.2} MB; detiled {:.2} MB (reads with no upload \
                 memory {:.2}, slices not detiled {:.2}); card copies {:.1} subresources, {:.2} MB; views of handles \
                 {:.1}, through device 0x230 {:.2}; textures exchanged {:.2}, slots made again {:.1}; resource \
                 objects asked for at a handle {:.2}; now {live} handles, {buffers} buffers waiting for bytes",
                c[HANDED_WHOLE],
                c[HANDED_IN_PLACE],
                c[GROWN],
                c[SHRUNK],
                c[RELEASED],
                c[READS],
                mb(READ_BYTES),
                mb(DETILED_BYTES),
                c[NO_UPLOAD],
                c[NOT_DETILED],
                c[CARD_COPIES],
                mb(CARD_BYTES),
                c[VIEWS],
                c[VIEWS_DEVICE],
                c[EXCHANGED],
                c[SLOTS_REMADE],
                c[OBJECTS_ASKED],
            );
            let images = c[IMAGES_CARD].max(f64::MIN_POSITIVE);
            tracing::debug!(
                "loaded handles per frame: handed out {:.2}, released {:.2} ({:.2} named by nothing when made); detiled at the place {:.2} MB; resource objects made at a handle {:.2}; level images from upload memory {:.2}, read back from the card {:.2} (waited {:.3} ms each); pages given up {:.3} MB (discarded {:.3}, reset {:.3}); texture bytes on shared pages {:.3} MB; textures outside the arena {:.2} ({:.3} MB); noted textures not taken (released, or outside the place's chunks) {:.2}",
                c[LOADED_HANDED],
                c[LOADED_RELEASED],
                c[UNNAMED],
                mb(LOADED_BYTES),
                c[OBJECTS_MADE],
                c[IMAGES_UPLOAD],
                c[IMAGES_CARD],
                c[WAIT_US] / 1e3 / images,
                mb(DISCARDED_BYTES) + mb(RESET_BYTES),
                mb(DISCARDED_BYTES),
                mb(RESET_BYTES),
                mb(SHARED_BYTES),
                c[OUTSIDE_ARENA],
                mb(OUTSIDE_BYTES),
                c[NOTES_UNUSED],
            );
        }
        let (kept, kept_bytes, stored) = with_mips(|m| {
            (
                m.store.kept.len(),
                m.store.kept_bytes,
                m.store.by_name.len(),
            )
        });
        let found = [
            FROM_SHOWN,
            FROM_KEPT,
            NOT_FOUND,
            KEPT_ENTERED,
            DROPPED,
            CHECK_COMPARED,
            CHECK_UNCOMPARED,
        ];
        if kept > 0 || found.iter().any(|&this_found| c[this_found] > 0.0) {
            let card = cardmem::figures().map_or("not reported".to_owned(), |value| {
                let heaps = texheap::bytes().map_or(String::new(), |[heaps, claimed]| {
                    format!(
                        "; the host textures' heaps: {} MB, {} MB of them free ({} MB asked free by the budget now)",
                        heaps >> 20,
                        heaps.saturating_sub(claimed) >> 20,
                        (value.used + value.reserve()).saturating_sub(value.target()) >> 20
                    )
                });
                format!(
                    "{} MB in use against a target of {} MB (a budget of {} MB, the reserve {} MB){heaps}",
                    value.used >> 20,
                    value.target() >> 20,
                    value.budget >> 20,
                    value.reserve() >> 20
                )
            });
            tracing::debug!(
                "kept mip textures per frame: changes answered from a shown texture {:.2}, from a kept one {:.2}, not \
                 found {:.2}; reads not made {:.2}, {:.2} MB; textures kept {:.2}, dropped for the limit {:.2} ({:.2} \
                 MB), kept ones replaced by a new texture of their name {:.2}, new textures of a name shown elsewhere \
                 (not indexed) {:.2}; the check: pieces compared {:.1}, different {:.2} (expected 0), with nothing to \
                 compare {:.1}; now {kept} kept textures, {:.1} MB, {} shown; the card: {card}",
                c[FROM_SHOWN],
                c[FROM_KEPT],
                c[NOT_FOUND],
                c[READS_SAVED],
                mb(READ_BYTES_SAVED),
                c[KEPT_ENTERED],
                c[DROPPED],
                mb(DROPPED_BYTES),
                c[SUPERSEDED],
                c[NOT_INDEXED],
                c[CHECK_COMPARED],
                c[CHECK_DIFFERENT],
                c[CHECK_UNCOMPARED],
                kept_bytes as f64 / 1e6,
                stored - kept,
            );
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
    // Said when a count moved since the line last said them: the counts
    // only rise, so their sum tells.
    static SAID: AtomicU64 = AtomicU64::new(0);
    let wrong: [u64; PREMISES] = array::from_fn(|i| WRONG[i].load(Relaxed));
    let running_sum: u64 = wrong.iter().sum();
    if running_sum != SAID.swap(running_sum, Relaxed) {
        let all: Vec<String> = wrong
            .iter()
            .zip(PREMISE_NAMES)
            .filter(|(n, _)| **n > 0)
            .map(|(n, name)| format!("{name} {n}"))
            .collect();
        tracing::warn!(
            "mip handles: premises found wrong since the start (each said once): {}",
            all.join("; ")
        );
    }
}

#[cfg(test)]
mod read_pool_tests {
    use super::{POOL_BYTES, POOL_CLASSES, Pool, class_of};

    #[test]
    fn a_read_takes_the_power_of_two_class_that_holds_it() {
        assert_eq!(class_of(1), Some((0, 4096)));
        assert_eq!(class_of(4096), Some((0, 4096)));
        assert_eq!(class_of(4097), Some((1, 8192)));
        assert_eq!(class_of(3 << 20), Some((10, 4 << 20)));
        assert_eq!(class_of(POOL_BYTES), Some((POOL_CLASSES - 1, POOL_BYTES)));
        assert_eq!(class_of(POOL_BYTES + 1), None);
        assert_eq!(class_of(600 << 20), None);
    }

    #[test]
    fn blocks_given_back_are_taken_again_by_their_class_up_to_the_cap() {
        let mut pool = Pool::new();
        assert_eq!(pool.take(3, 32 << 10), None);
        assert!(pool.give(3, 32 << 10, 0x1000));
        assert!(pool.give(3, 32 << 10, 0x2000));
        assert_eq!(pool.bytes, 64 << 10);
        // Another class has none.
        assert_eq!(pool.take(4, 64 << 10), None);
        assert_eq!(pool.take(3, 32 << 10), Some(0x2000));
        assert_eq!(pool.take(3, 32 << 10), Some(0x1000));
        assert_eq!(pool.take(3, 32 << 10), None);
        assert_eq!(pool.bytes, 0);
        // Past the cap, the caller frees the block.
        let big = POOL_BYTES / 2;
        assert!(pool.give(15, big, 0x10_0000));
        assert!(pool.give(15, big, 0x20_0000));
        assert!(!pool.give(0, 4096, 0x3000));
        assert_eq!(pool.bytes, POOL_BYTES);
    }

    /// A buffer's bytes outlive the map's reference while a request holds
    /// them, and go back to the pool only with the last.
    #[test]
    fn a_pooled_block_goes_back_with_its_last_reference() {
        let memory = super::Memory::for_read(10_000);
        assert_eq!(memory.len, 10_000);
        let retained = memory.clone();
        drop(memory);
        // SAFETY: the held reference keeps the block; it is ours to write.
        unsafe { std::ptr::write_bytes(retained.at, 0x5A, retained.len) };
        drop(retained);
        // A second buffer of the class works whether it reuses the block or not.
        let following = super::Memory::for_read(9_000);
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(following.at, 0, following.len) };
        assert!(following.cap >= following.len);
    }
}

#[cfg(test)]
mod wddm_spill_tests {
    use crate::cardmem;
    use crate::frame;
    use crate::host;
    use crate::host::Host;
    use crate::keptagain::Guard;
    use crate::texheap;
    use std::sync::mpsc;
    use std::sync::mpsc::RecvTimeoutError;
    use std::thread;
    use std::time::Duration;
    use windows::Win32;

    use super::*;

    const SPILLING_16G: [u64; 3] = [16_048 << 20, 15 << 30, (15 << 30) + (256 << 20)];
    const SPILLING_8G: [u64; 3] = [8_017 << 20, 6_860 << 20, 7_116 << 20];
    const PROMPTLY: Duration = Duration::from_secs(2);

    fn spill_one_look_short(card: [u64; 3]) {
        let _ = host::host();
        cardmem::spill_one_look_short(card);
        assert_eq!(cardmem::spill_state(), (false, false));
    }

    fn keep(raw_bytes: u64) -> Name {
        let name = Name {
            path: 1,
            index: 0,
            first: 0,
        };
        with_mips(|m| {
            m.store.again = Guard::forced(false);
            m.store.tick += 1;
            let since = m.store.tick;
            let stored = Stored {
                hosted: Hosted::for_test(0),
                key: [0; 14],
                users: 0,
                since,
                bytes: raw_bytes,
                kept_moment: 0,
                back: false,
                hashes: None,
            };
            m.store.by_name.insert(name, stored);
            m.store.kept.insert(since, name);
            m.store.kept_bytes += raw_bytes;
        });
        name
    }

    fn promptly<R: Send + 'static>(
        contents: &str,
        callback: impl FnOnce() -> R + Send + 'static,
    ) -> R {
        let (done, finished) = mpsc::channel();
        thread::spawn(move || {
            let _ = done.send(callback());
        });
        match finished.recv_timeout(PROMPTLY) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                panic!("{contents}: still blocked after {PROMPTLY:?}")
            }
            Err(RecvTimeoutError::Disconnected) => panic!("{contents}: panicked"),
        }
    }

    #[test]
    fn a_submission_as_the_spill_guard_trips_returns_and_runs_the_spill_trim() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::a_submission_as_the_spill_guard_trips_returns_and_runs_the_spill_trim"
            ),
            None,
            || {
                spill_one_look_short(SPILLING_16G);
                keep(1 << 20);
                promptly("a submission under a sustained WDDM spill", submission);
                assert_eq!(cardmem::spill_state(), (true, false));
            },
        );
    }

    #[test]
    fn the_card_figures_under_the_handles_lock_never_take_it_again() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::the_card_figures_under_the_handles_lock_never_take_it_again"
            ),
            Some("8017"),
            || {
                spill_one_look_short(SPILLING_8G);
                keep(1 << 20);
                let looked = promptly("the card's figures under the handles' lock", || {
                    with_mips(|_| cardmem::figures().is_some())
                });
                assert!(looked);
                assert_eq!(cardmem::spill_state(), (true, true));
                promptly("the spill trim", cardmem::run_deferred_trims);
                assert_eq!(cardmem::spill_state(), (true, false));
            },
        );
    }

    const ROOMY_32G: [u64; 3] = [32 << 30, 31 << 30, 4 << 30];
    const SENTINEL_CEILING: u64 = 3 * (1 << 20) + 4096;

    const SMALL_4G: [u64; 3] = [4 << 30, 4 << 30, 1 << 30];
    const MIDDLING_4G: [u64; 3] = [4 << 30, 4 << 30, 3 << 30];
    const FILLER_SIDE: u32 = 1024;
    const FILLER_BYTES: u64 = FILLER_SIDE as u64 * FILLER_SIDE as u64 * 4;

    fn placed_texture(host: &Host) -> ID3D12Resource {
        texture_of(host, 256)
    }

    fn texture_of(host: &Host, side: u32) -> ID3D12Resource {
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(side),
            Height: side,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        texheap::texture(host, &descriptor, D3D12_RESOURCE_STATE_COMMON)
            .expect("a texture from the global allocator")
            .0
    }

    fn empty_ceiling() -> u64 {
        texheap::empty_since_line().expect("the global allocator")[1]
    }

    #[test]
    fn the_card_figures_under_the_handles_lock_leave_the_empty_heap_trim_to_the_drain() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::the_card_figures_under_the_handles_lock_leave_the_empty_heap_trim_to_the_drain"
            ),
            None,
            || {
                let host = host::host().expect("D3D12 host");
                cardmem::use_test_card(MIDDLING_4G);
                let _texture = placed_texture(host);
                assert_eq!(cardmem::spare_least(), 2 * texheap::block());
                cardmem::run_deferred_trims();
                texheap::keep_empty(SENTINEL_CEILING);
                assert_eq!(empty_ceiling(), SENTINEL_CEILING);
                assert!(!cardmem::empty_trim_asked());
                let answers = promptly(
                    "the card's figures, growth and placement under the handles' lock",
                    || {
                        with_mips(|_| {
                            let mut answers = Vec::new();
                            for _ in 0..3 {
                                frame::begin_next();
                                answers.push(cardmem::figures().is_some());
                                frame::begin_next();
                                answers.push(cardmem::may_grow(1 << 20));
                                frame::begin_next();
                                answers.push(cardmem::may_place(1 << 20));
                            }
                            answers
                        })
                    },
                );
                assert!(answers.iter().all(|&answer| answer), "{answers:?}");
                assert!(cardmem::empty_trim_asked());
                assert_eq!(
                    empty_ceiling(),
                    SENTINEL_CEILING,
                    "no empty-heap trim ran on the caller's thread"
                );
                let figures_result = cardmem::figures().expect("test figures");
                let empty = texheap::empty_bytes();
                promptly("the empty-heap drain", cardmem::run_deferred_trims);
                assert!(!cardmem::empty_trim_asked());
                let drained = empty_ceiling();
                assert_eq!(
                    drained,
                    cardmem::spare_bytes(Some(figures_result), empty),
                    "the drain keeps the look's ceiling"
                );
                assert!(
                    cardmem::spare_least() < drained && drained < crate::cardmem::SPARE_MOST,
                    "{drained}"
                );
                texheap::keep_empty(SENTINEL_CEILING);
                cardmem::ask_empty_trim_again_for_test();
                promptly(
                    "a second drain of the same look",
                    cardmem::run_deferred_trims,
                );
                assert_eq!(
                    empty_ceiling(),
                    SENTINEL_CEILING,
                    "one look's empty-heap trim applies once"
                );
            },
        );
    }

    #[test]
    fn the_sweep_drains_the_empty_heap_trim_with_no_submission() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::the_sweep_drains_the_empty_heap_trim_with_no_submission"
            ),
            None,
            || {
                let host = host::host().expect("D3D12 host");
                cardmem::use_test_card(ROOMY_32G);
                let _texture = placed_texture(host);
                cardmem::run_deferred_trims();
                texheap::keep_empty(SENTINEL_CEILING);
                frame::begin_next();
                assert!(with_mips(|_| cardmem::figures().is_some()));
                assert!(cardmem::empty_trim_asked());
                assert_eq!(empty_ceiling(), SENTINEL_CEILING);
                promptly("the 1 Hz sweep's mip trim", trim_if_needed);
                let drained = empty_ceiling();
                assert_ne!(
                    drained, SENTINEL_CEILING,
                    "the sweep ran the empty-heap trim"
                );
                assert!(
                    (cardmem::spare_least()..=crate::cardmem::SPARE_MOST).contains(&drained),
                    "{drained}"
                );
            },
        );
    }

    #[test]
    fn the_sweep_drains_the_spill_trim_with_no_submission() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::the_sweep_drains_the_spill_trim_with_no_submission"
            ),
            None,
            || {
                spill_one_look_short(SPILLING_16G);
                let name = keep(8 << 30);
                assert!(with_mips(|_| cardmem::figures().is_some()));
                assert_eq!(cardmem::spill_state(), (true, true));
                promptly("the 1 Hz sweep's mip trim", trim_if_needed);
                assert_eq!(cardmem::spill_state(), (true, false));
                assert!(with_mips(
                    |m| !m.store.by_name.contains_key(&name) && m.store.kept.is_empty()
                ));
            },
        );
    }

    struct Tight {
        empty: u64,
        free: u64,
        used: u64,
        budget: u64,
    }

    fn tight_until_the_looks_release(host: &Host) -> Tight {
        cardmem::run_deferred_trims();
        texheap::keep_empty(u64::MAX);
        let block = texheap::block();
        let least_empty = (4 * block).max(256 << 20) + block;
        let fillers = (least_empty + block) / FILLER_BYTES;
        drop(
            (0..fillers)
                .map(|_| texture_of(host, FILLER_SIDE))
                .collect::<Vec<_>>(),
        );
        let empty = texheap::empty_bytes();
        assert!(empty >= least_empty, "{empty} < {least_empty}");
        let free = empty;
        frame::begin_next();
        let f0 = cardmem::figures().expect("test figures");
        let consumed = f0.target() + free - f0.reserve();
        cardmem::use_test_card([SMALL_4G[0], SMALL_4G[1], consumed]);
        frame::begin_next();
        Tight {
            empty,
            free,
            used: consumed,
            budget: f0.budget,
        }
    }

    fn kept_trim_after_the_looks_release(name: &str, trim: fn()) {
        cardmem::isolated_gpu_test_env(
            name,
            None,
            &[("VELO_KEPT_MIPS_MB", None), ("VELO_KEPT_FLOOR_MB", None)],
            move || {
                let host = host::host().expect("D3D12 host");
                cardmem::use_test_card(SMALL_4G);
                let _texture = placed_texture(host);
                let Tight {
                    empty,
                    free,
                    used: consumed,
                    budget: allowance,
                } = tight_until_the_looks_release(host);
                let block = texheap::block();
                let name = keep(1 << 20);
                promptly("the kept trim", trim);
                let figures_result = cardmem::figures().expect("test figures");
                assert_eq!(
                    (figures_result.budget, figures_result.used),
                    (allowance, consumed)
                );
                assert_eq!(
                    figures_result.used + figures_result.reserve() - figures_result.target(),
                    free
                );
                assert!(cardmem::spare_bytes(Some(figures_result), empty) + block <= empty);
                assert!(
                    texheap::empty_bytes() < empty,
                    "the look's empty-heap trim ran before the kept trim"
                );
                assert!(
                    with_mips(|m| !m.store.by_name.contains_key(&name)),
                    "the kept trim measured the heaps before the look's release"
                );
            },
        );
    }

    #[test]
    fn the_sweeps_kept_trim_sees_the_heaps_after_the_looks_release() {
        kept_trim_after_the_looks_release(
            concat!(
                module_path!(),
                "::the_sweeps_kept_trim_sees_the_heaps_after_the_looks_release"
            ),
            trim_kept_if_tight,
        );
    }

    #[test]
    fn the_submissions_kept_trim_sees_the_heaps_after_the_looks_release() {
        kept_trim_after_the_looks_release(
            concat!(
                module_path!(),
                "::the_submissions_kept_trim_sees_the_heaps_after_the_looks_release"
            ),
            || drop(submission()),
        );
    }

    #[test]
    fn a_submission_with_nothing_kept_leaves_the_card_unlooked() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::a_submission_with_nothing_kept_leaves_the_card_unlooked"
            ),
            None,
            || {
                let host = host::host().expect("D3D12 host");
                cardmem::use_test_card(MIDDLING_4G);
                let _texture = placed_texture(host);
                cardmem::run_deferred_trims();
                texheap::keep_empty(SENTINEL_CEILING);
                assert!(with_mips(|m| m.store.kept.is_empty()));
                frame::begin_next();
                promptly("a submission with nothing kept", || drop(submission()));
                assert!(!cardmem::empty_trim_asked());
                assert_eq!(
                    empty_ceiling(),
                    SENTINEL_CEILING,
                    "no look and no empty-heap trim"
                );
            },
        );
    }

    #[test]
    fn a_release_whose_look_leaves_the_empty_heap_trim_pending_is_trimmed_again_after_the_drain() {
        cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::a_release_whose_look_leaves_the_empty_heap_trim_pending_is_trimmed_again_after_the_drain"
            ),
            None,
            &[("VELO_KEPT_MIPS_MB", None), ("VELO_KEPT_FLOOR_MB", None)],
            || {
                let host = host::host().expect("D3D12 host");
                cardmem::use_test_card(SMALL_4G);
                let name = Name {
                    path: 2,
                    index: 0,
                    first: 0,
                };
                let hosted = Hosted::for_test(0).moved(placed_texture(host), 1 << 20);
                with_mips(|m| {
                    m.store.again = Guard::forced(false);
                    let stored = Stored {
                        hosted: hosted.clone(),
                        key: [0; 14],
                        users: 1,
                        since: 0,
                        bytes: 0,
                        kept_moment: 0,
                        back: false,
                        hashes: None,
                    };
                    m.store.by_name.insert(name, stored);
                });
                let Tight { empty, .. } = tight_until_the_looks_release(host);
                with_mips(|m| m.store.release(name, &hosted));
                drop(hosted);
                assert!(
                    cardmem::empty_trim_asked(),
                    "the release made the frame's look"
                );
                assert!(with_mips(|m| m
                    .store
                    .kept
                    .values()
                    .any(|&retained| retained == name)));
                promptly("the submission after the release", || drop(submission()));
                assert!(
                    texheap::empty_bytes() < empty,
                    "the look's empty-heap trim ran"
                );
                assert!(
                    with_mips(|m| !m.store.by_name.contains_key(&name)),
                    "the frame's later kept trim kept the heaps measured before the look's release"
                );
            },
        );
    }

    #[test]
    fn the_kept_trim_owes_a_recheck_while_an_empty_heap_trim_is_pending_or_running() {
        cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::the_kept_trim_owes_a_recheck_while_an_empty_heap_trim_is_pending_or_running"
            ),
            None,
            &[("VELO_KEPT_MIPS_MB", None), ("VELO_KEPT_FLOOR_MB", None)],
            || {
                let host = host::host().expect("D3D12 host");
                cardmem::use_test_card(ROOMY_32G);
                let _texture = placed_texture(host);
                cardmem::run_deferred_trims();
                frame::begin_next();
                keep(1 << 20);
                let frame = frame::current();
                with_mips(|m| m.store.trim());
                assert!(cardmem::empty_trim_asked());
                assert_eq!(
                    with_mips(|m| (m.store.looked, m.store.recheck)),
                    (Some(frame), true),
                    "an empty-heap trim pending"
                );
                cardmem::run_deferred_trims();
                with_mips(|m| m.store.trim());
                assert!(
                    with_mips(|m| m.store.recheck),
                    "a release's trim leaves the recheck to a trim after a drain"
                );
                cardmem::hold_drain_for_test(|| with_mips(|m| m.store.trim_after_drain()));
                assert!(with_mips(|m| m.store.recheck), "a drain running");
                with_mips(|m| m.store.trim_after_drain());
                assert_eq!(
                    with_mips(|m| (m.store.looked, m.store.recheck)),
                    (Some(frame), false)
                );
            },
        );
    }

    #[test]
    fn a_submission_after_the_frames_kept_trim_leaves_the_card_unlooked() {
        cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::a_submission_after_the_frames_kept_trim_leaves_the_card_unlooked"
            ),
            None,
            &[("VELO_KEPT_MIPS_MB", None), ("VELO_KEPT_FLOOR_MB", None)],
            || {
                let host = host::host().expect("D3D12 host");
                cardmem::use_test_card(ROOMY_32G);
                let _texture = placed_texture(host);
                cardmem::run_deferred_trims();
                frame::begin_next();
                let name = keep(1 << 20);
                with_mips(|m| m.store.trim());
                cardmem::run_deferred_trims();
                with_mips(|m| m.store.trim_after_drain());
                assert_eq!(
                    with_mips(|m| (m.store.looked, m.store.recheck)),
                    (Some(frame::current()), false)
                );
                texheap::keep_empty(SENTINEL_CEILING);
                thread::sleep(Duration::from_millis(120));
                promptly("a submission after the frame's kept trim", || {
                    drop(submission())
                });
                assert!(!cardmem::empty_trim_asked());
                assert_eq!(
                    empty_ceiling(),
                    SENTINEL_CEILING,
                    "no second look and no empty-heap trim"
                );
                assert!(with_mips(|m| m.store.by_name.contains_key(&name)));
            },
        );
    }

    #[test]
    fn a_drain_already_running_leaves_the_requests_for_the_next() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::a_drain_already_running_leaves_the_requests_for_the_next"
            ),
            None,
            || {
                spill_one_look_short(SPILLING_16G);
                assert!(cardmem::figures().is_some());
                assert_eq!(cardmem::spill_state(), (true, true));
                assert!(cardmem::empty_trim_asked());
                cardmem::hold_drain_for_test(|| {
                    for contender in ["a contending drain", "a second contending drain"] {
                        promptly(contender, cardmem::run_deferred_trims);
                        assert_eq!(cardmem::spill_state(), (true, true), "{contender}");
                        assert!(cardmem::empty_trim_asked(), "{contender}");
                    }
                });
                promptly("the next drain", cardmem::run_deferred_trims);
                assert_eq!(cardmem::spill_state(), (true, false));
            },
        );
    }

    #[test]
    fn concurrent_submissions_and_budget_looks_finish_during_eight_gib_spill() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::concurrent_submissions_and_budget_looks_finish_during_eight_gib_spill"
            ),
            Some("8017"),
            || {
                spill_one_look_short(SPILLING_8G);
                let name = keep(8 << 30);
                promptly("concurrent mip submissions and card-memory looks", || {
                    const FRAMES: usize = 128;
                    let frame = std::sync::Barrier::new(5);
                    thread::scope(|scope| {
                        for worker_thread in 0..4 {
                            let frame = &frame;
                            scope.spawn(move || {
                                for _ in 0..FRAMES {
                                    frame.wait();
                                    match worker_thread {
                                        0 => assert!(with_mips(|_| cardmem::figures().is_some())),
                                        1 => assert!(cardmem::figures().is_some()),
                                        _ => drop(submission()),
                                    }
                                    frame.wait();
                                }
                            });
                        }
                        for _ in 0..FRAMES {
                            frame.wait();
                            frame.wait();
                            drop(submission());
                            assert!(!cardmem::spill_state().1);
                            frame::begin_next();
                        }
                    });
                });
                assert!(with_mips(|m| !m.store.by_name.contains_key(&name)));
                let next_trim = (0..64).any(|_| {
                    frame::begin_next();
                    assert!(cardmem::figures().is_some());
                    cardmem::spill_state().1
                });
                assert!(next_trim);
                drop(submission());
                assert_eq!(cardmem::spill_state(), (true, false));
            },
        );
    }

    #[test]
    fn a_sustained_spill_outside_the_handles_lock_drops_the_kept_textures() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::a_sustained_spill_outside_the_handles_lock_drops_the_kept_textures"
            ),
            None,
            || {
                spill_one_look_short(SPILLING_16G);
                let name = keep(8 << 30);
                assert!(cardmem::figures().is_some());
                assert_eq!(cardmem::spill_state(), (true, true));
                assert!(with_mips(|m| m.store.by_name.contains_key(&name)));
                promptly("the spill trim", cardmem::run_deferred_trims);
                assert_eq!(cardmem::spill_state(), (true, false));
                assert!(with_mips(
                    |m| !m.store.by_name.contains_key(&name) && m.store.kept.is_empty()
                ));
            },
        );
    }

    #[test]
    fn a_stalled_submission_trims_the_kept_textures_on_a_thread_of_its_own_once_at_a_time() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::a_stalled_submission_trims_the_kept_textures_on_a_thread_of_its_own_once_at_a_time"
            ),
            None,
            || {
                spill_one_look_short(SPILLING_16G);
                assert!(cardmem::figures().is_some());
                promptly("the spill trim", cardmem::run_deferred_trims);
                assert_eq!(cardmem::spill_state(), (true, false));
                let name = keep(8 << 30);
                let (first, second) =
                    with_mips(|_| (cardmem::trim_spill_now(), cardmem::trim_spill_now()));
                assert_eq!(first, crate::cardmem::SpillTrim::Started);
                assert_eq!(second, crate::cardmem::SpillTrim::StillRunning);
                promptly("the stalled submission's trim", || {
                    while cardmem::spill_trim_running() {
                        thread::sleep(Duration::from_millis(1));
                    }
                });
                assert!(with_mips(
                    |m| !m.store.by_name.contains_key(&name) && m.store.kept.is_empty()
                ));
                assert_eq!(cardmem::spill_state(), (true, false));
                assert_eq!(
                    cardmem::trim_spill_now(),
                    crate::cardmem::SpillTrim::Started
                );
                promptly("the next stalled submission's trim", || {
                    while cardmem::spill_trim_running() {
                        thread::sleep(Duration::from_millis(1));
                    }
                });
            },
        );
    }
}
