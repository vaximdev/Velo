//! Textures driven by the title's events: placed views, and texture
//! objects the title fills. Textures the host writes hold what the host
//! wrote (`crate::texture`), but for a lock of the title's that writes one
//! ([`lock_written`]).
//!
//! A texture the title places in memory and views with device method 0x230
//! changes only at an event of the title's: the view's creation
//! (`tex_init_loaded_q`, `tex_create`), its rewrite with another first
//! level, and the release of its memory (a placed chunk's release, the
//! pager's unmap). Here:
//!
//! - At a 0x230 call with a texture view ([`placed`]) the host texture
//!   holding exactly the levels the view shows is described (a registry
//!   entry by start address), or the entry's own is to be filled again for
//!   the same description and first level, and its upload is queued in
//!   event order. After the call the texture is made by the first that
//!   needs it ([`Hosted`]), and the levels' bytes are read from the address
//!   the view names and detiled into upload memory, by the layer's texture
//!   thread or by the drain that reaches the upload first ([`Late`]): the
//!   title keeps the memory a view names as it is until it releases it.
//! - A submission puts the queued copies on the host queue ahead of its
//!   lists (`Host::texture_send`, [`take`]), then makes the slots the events
//!   wrote. A slot that shows the same texture at other levels keeps
//!   showing it until every list that can read the slot is ordered after
//!   the new texture's copy ([`hold`], on every path that makes a slot).
//! - Every host view of such a record ([`lookup`]) is the entry's texture,
//!   found by address and description; no title memory is read for it.
//! - A release takes the entries starting in the range out, and the slots
//!   showing their textures are made null at the next drain. Releases: a
//!   placed chunk's, the pager's unmap, and a mip handle's release.
//!
//! A view of memory where a texture object lies (one the title created at
//! that address, or one the host writes) is not the registry's ([`takes`]):
//! its texture is the one `crate::resource::texture_at` makes for it, filled
//! at that object's events (below), or brought from the texture the host
//! writes there (`crate::texture::alias`).
//!
//! Streamed mip levels are held under handles (`crate::mips`), not in title
//! memory. A handle's shown texture is an entry of the registry keyed by
//! the handle (no address is a handle): [`lookup`], [`hold`] and [`linger`]
//! serve its views as any entry's; a texture given to a handle
//! before any drain sent its copies waits behind the entry until one does
//! ([`handle_shows`]). Its uploads and card copies
//! are `crate::mips`' own; no title memory is read for it. One host texture
//! may be the entry of several handles at once, or leave the registry and
//! come back under another handle (`crate::mips`, the kept textures): its
//! drain state (`ready`, `sent`) is the texture's and stays true, as nothing
//! writes it once a handle has shown it; `left` is the registry's, true
//! when the last entry holding it has left.
//!
//! Texture objects the title fills (resource objects: created at an
//! address, committed or in a heap, with no target, depth or unordered
//! flag) take their contents from the title's events too
//! (`crate::resource` `evented`), and so do the textures made for views
//! the title places at the memory of its own object there. A host copy of
//! such a texture is filled whole from its memory when it is made
//! ([`object_made`]: at its first use; when it has both a statement and a
//! slot of the view heap waiting for it, whichever comes second, [`feed`]
//! and `crate::descriptor` `WAITING`; the memory holds what the texture's
//! last event left, the initial data its creation tiled in for the first),
//! and again at each event:
//! the last Unmap of the Maps open on it after a lock that may have
//! written ([`object_unmapped`], the lock's mode left by the detour on
//! `tex_unlock`), and the video write-back. Video planes are texture
//! objects the decoder writes through pointers it keeps, with no lock: at
//! the player's write-back of a decoded set ([`video_written`], a detour on
//! `tex_bink_writeback_frame_planes`) each present plane is read whole at
//! its window-B address. Every such upload goes into the host copies of
//! the textures the title fills at the address (the title's own object and
//! the textures placed views of its memory show), ahead of the next
//! submission's lists (`Host::object_send`,
//! [`take_objects`]); from it a host copy is fed ([`serves`]). Until its
//! first event a host copy holds zeros.
//!
//! A texture whose contents are the host's (a target or unordered access
//! flag, or written by a host copy or resolve) is not filled from title
//! memory, with one exception: the title's lock that writes it. The last
//! Unmap of a lock whose mode may write (as `tex_unlock` states it) says the
//! texture's memory holds its contents then, whoever wrote it before; the
//! memory goes up whole into the texture's own host copy as for a texture
//! the title fills, and a host copy made after it is filled from it
//! ([`lock_written`]). The texture stays the host's otherwise.
//!
//! The registry's host textures are made in the copy state and leave each
//! drain in their resting state ([`Hosted::rest`]: shader read; for a
//! loaded handle's, shader read and copy source). No barrier of the title's
//! is passed to them and no list moves them, but for a loaded handle's
//! texture under a resource object of the title's (`crate::resource`
//! `at_handle`): a list moves that one for a use its resting state does
//! not hold, and back before it closes (`HostList::own_use`).
//!
//! The queue's lock protects the queue: upload memory is made with no lock
//! held and installed under the lock afterwards, what was decided before
//! decided again there ([`upload_then`]).

use crate::frame;
use crate::heaps;
use crate::host::FastMap;
use crate::host::FastSet;
use crate::host::PooledUpload;
use crate::hostmem::Pool;
use crate::mips::HANDLE;
use crate::object::This;
use crate::pager;
use crate::perf_flags;
use crate::resource;
use crate::resource::AtAddress;
use crate::resource::HostTexture;
use crate::resource::ObjectAt;
use crate::streamed;
use crate::streamed::Windows;
use crate::texheap;
use crate::texture::Part;
use crate::untile_sw4kb;
use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::mem;
use std::ops::Bound;
use std::panic;
use std::panic::AssertUnwindSafe;
use std::ptr;
use std::sync::MutexGuard;
use std::sync::Weak;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed},
};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::thread::Builder;
use std::time::Duration;
use std::time::Instant;
use velo_core::flight;

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;

const BUFFER: u32 = 1;
/// Default cap on upload bytes waiting for a submission (`VELO_TEX_UPLOAD_BOUND_MB`,
/// 64..=1024 MiB, default 256); past it an event's bytes are read and detiled at the drain.
const DEFAULT_BOUND_MB: u64 = 256;
static BOUND_HITS: AtomicU64 = AtomicU64::new(0);
static DEFERRED_UPLOADS: AtomicU64 = AtomicU64::new(0);

const SMALL_BOUND_MB: u64 = 128;
const SMALL_CARD: u64 = 10 << 30;
const SMALL_RAM: u64 = 16 << 30;

fn default_bound_mb(dedicated: Option<u64>, ram: Option<u64>) -> u64 {
    let small = dedicated.is_some_and(|this_dedicated| this_dedicated < SMALL_CARD)
        || ram.is_some_and(|this_ram| this_ram <= SMALL_RAM);
    if small {
        SMALL_BOUND_MB
    } else {
        DEFAULT_BOUND_MB
    }
}

fn parse_upload_bound_mb(contents: Option<&str>, default_mb: u64) -> u64 {
    contents
        .and_then(|this_text| this_text.trim().parse::<u64>().ok())
        .map_or(default_mb, |megabytes| megabytes.clamp(64, 1024))
}

fn total_ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut memorystatusex: MEMORYSTATUSEX = unsafe { mem::zeroed() };
    memorystatusex.dwLength = mem::size_of::<MEMORYSTATUSEX>() as u32;
    let succeeded = unsafe { GlobalMemoryStatusEx(&mut memorystatusex) } != 0;
    (succeeded && memorystatusex.ullTotalPhys > 0).then_some(memorystatusex.ullTotalPhys)
}

fn upload_bound() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let default_mb = default_bound_mb(heaps::host_vram(), total_ram());
        let mb = parse_upload_bound_mb(
            env::var("VELO_TEX_UPLOAD_BOUND_MB").ok().as_deref(),
            default_mb,
        );
        if mb != DEFAULT_BOUND_MB {
            tracing::info!(
                bound_mb = mb,
                default_mb,
                "texture events: queued upload bound set (VELO_TEX_UPLOAD_BOUND_MB)"
            );
        }
        mb << 20
    })
}
/// Upload memory is cut from buffers of this size; a request over
/// [`OWN_UPLOAD`] gets a buffer of its own.
pub(crate) const ARENA: u64 = 32 << 20;
const OWN_UPLOAD: u64 = 8 << 20;
/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;
/// The host's shader-read state for textures.
const SHADER_READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0,
);

/// The address a placed view's description names (words 10 and 11).
fn address(descriptor: &[u32; 16]) -> u64 {
    u64::from(descriptor[10]) | u64::from(descriptor[11]) << 32
}

/// Whether `view` is the registry's: a shader view of a texture placed in
/// memory where no texture object lies, or of a mip handle
/// (`crate::mips`).
pub(crate) fn takes(view: &View) -> bool {
    matches!(view, View::Placed(false, r, d) if r[0] != BUFFER
        && (crate::mips::is_handle(address(d)) || crate::resource::object_at(address(d)).is_none()))
}

/// How the levels of a texture of one description, from one first level,
/// go from title memory to the host.
pub(crate) struct Shape {
    /// The console layout of the full description, plane 0.
    layout: velo_formats::texture::Layout,
    /// The title level that is the host texture's level 0.
    base: u32,
    /// The first title level uploaded: the view's first level, or 0 where
    /// the layout does not put the levels from it at the start.
    held: u32,
    /// The host texture's levels.
    levels: u32,
    /// The bytes from the address that hold the uploaded levels: what the
    /// detiling is handed (the whole layout where the levels are one run
    /// per slice).
    size: usize,
    /// The pieces of those bytes read from title memory, (offset, length):
    /// one run from 0. The rest of the `size` bytes is not read.
    runs: Vec<(u64, u64)>,
    /// The bytes of the levels shown: the entry's range.
    len: u64,
    /// The host texture's description (the title's from `base` on).
    desc: [u32; 14],
    footprints: OnceLock<Option<Footprints>>,
}

/// The uploaded subresources as the host lays them out for a copy (offsets
/// from the upload memory's start), and their bytes.
struct Footprints {
    parts: Vec<Part>,
    subresources: Vec<u32>,
    total: u64,
}

impl Shape {
    /// The console layout of the full description.
    pub(crate) fn layout(&self) -> &velo_formats::texture::Layout {
        &self.layout
    }

    /// The title level that is the host texture's level 0, and the first
    /// title level it holds.
    pub(crate) fn levels(&self) -> (u32, u32) {
        (self.base, self.held)
    }

    /// The footprints, worked out from the description of its host
    /// textures (`host`, [`Hosted`]'s).
    fn footprints(&self, host: &D3D12_RESOURCE_DESC) -> Option<&Footprints> {
        self.footprints
            .get_or_init(|| footprints(host, self.held - self.base, self.base))
            .as_ref()
    }

    /// Whether the levels it shows, at `start`, meet `[from, to)`.
    fn meets(&self, begin: u64, origin: u64, destination: u64) -> bool {
        if self.runs.len() > 1 {
            self.runs.iter().any(|&(location, length)| {
                begin + location < destination && begin + location + length > origin
            })
        } else {
            begin < destination && begin + self.len.max(1) > origin
        }
    }
}

/// The footprints of the subresources from `first` on of a texture with
/// the host description `d`, for title levels from `base` on: of one slice
/// (or a 3D texture) every subresource from `first`; of several slices the
/// levels from `first` of each slice.
fn footprints(descriptor: &D3D12_RESOURCE_DESC, first: u32, base: u32) -> Option<Footprints> {
    let host = crate::host::host()?;
    let mips = u32::from(descriptor.MipLevels).max(1);
    let three_d = descriptor.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    // D3D12 3D textures always have 1 array slice (subresource index == mip);
    // console thick-3D slab counts live in `Layout::slices` and are guarded in `runs()`.
    let slices = if three_d {
        1
    } else {
        u32::from(descriptor.DepthOrArraySize).max(1)
    };
    let subresources = mips * slices;
    // The ranges of subresources copied, each (first, count).
    let spans: Vec<(u32, u32)> = if first == 0 || slices == 1 {
        let first = first.min(subresources - 1);
        vec![(first, subresources - first)]
    } else {
        let first = first.min(mips - 1);
        (0..slices)
            .map(|index| (index * mips + first, mips - first))
            .collect()
    };
    let mut pieces = Vec::with_capacity(subresources as usize);
    let mut subs = Vec::with_capacity(subresources as usize);
    let mut total = 0u64;
    for (begin, count) in spans {
        // (A next range starts on the placement alignment; the first at 0.)
        total = total.next_multiple_of(PLACEMENT);
        let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
        let mut table_rows = vec![0u32; count as usize];
        let mut raw_bytes = 0;
        // SAFETY: outputs for `count` subresources.
        unsafe {
            host.device.GetCopyableFootprints(
                descriptor,
                begin,
                count,
                0,
                Some(footprints.as_mut_ptr()),
                Some(table_rows.as_mut_ptr()),
                None,
                Some(&mut raw_bytes),
            );
        }
        for (index, (mut footprint, table_rows)) in
            footprints.into_iter().zip(table_rows).enumerate()
        {
            footprint.Offset += total;
            let sub = begin + index as u32;
            let (mip_level, slice) = if three_d {
                (sub, 0)
            } else {
                (sub % mips, sub / mips)
            };
            pieces.push(Part {
                mip: base + mip_level,
                slice,
                footprint,
                rows: table_rows,
            });
            subs.push(sub);
        }
        total += raw_bytes;
    }
    Some(Footprints {
        parts: pieces,
        subresources: subs,
        total,
    })
}

/// The pieces of a texture's memory laid out as `layout` that hold its
/// levels from `first` on, (offset, length), smallest level first in each
/// slice: one run from 0 for one slice (`Layout::bytes_from`), one run per
/// slice for several (slice s at s times the slice's size, its levels from
/// `first` a prefix of it: `tex_mip_commit_levels_q` 0x1443C4850 reads and
/// maps them so per slice). `None` where the layout's slices are not the
/// title's (3D, thick blocks, several samples) and `first` is not 0.
fn runs(layout: &velo_formats::texture::Layout, first: u32) -> Option<Vec<(u64, u64)>> {
    let descriptor = &layout.desc;
    if first == 0 || first >= descriptor.mips {
        return Some(vec![(0, layout.size)]);
    }
    // Must check thick/3D/MSAA before `layout.slices == 1`: after addrlib's slab-count
    // fix, a 1-slab-deep thick 3D texture has `layout.slices == 1` yet its sub-mip range
    // is NOT a single 2D prefix, so it must stay all-or-nothing (`None`).
    if layout.thick
        || descriptor.dimension == velo_formats::texture::Dimension::Tex3d
        || descriptor.samples != 1
    {
        return None;
    }
    if layout.slices == 1 {
        return Some(vec![(0, layout.bytes_from(first))]);
    }
    let finish = layout.mips[first as usize..]
        .iter()
        .map(|mip_level| match mip_level.tail {
            Some(_) => layout.alignment,
            None => {
                mip_level.offset
                    + u64::from(mip_level.pitch)
                        * u64::from(mip_level.rows)
                        * u64::from(descriptor.element_bytes)
            }
        })
        .max()
        .unwrap_or(layout.slice_size)
        .min(layout.slice_size);
    Some(
        (0..u64::from(layout.slices))
            .map(|index| (index * layout.slice_size, finish))
            .collect(),
    )
}

/// The textures the title placed in `[base, base + len)`, for the line of
/// the allocator whose arena that is (the textures of resources' chunks:
/// a mip texture is at a handle, not an address): how many, the bytes their
/// levels take there, and the bytes of the 4 KiB pages that lie wholly
/// inside them, textures that touch taken as one run.
pub(crate) fn placed_in(base: u64, length: u64) -> (u64, u64, u64) {
    fn pages((begin, finish): (u64, u64)) -> u64 {
        (finish & !0xFFF).saturating_sub((begin + 0xFFF) & !0xFFF)
    }
    with_registry(|r| {
        let (mut textures, mut raw_bytes, mut entire) = (0u64, 0u64, 0u64);
        let mut run: Option<(u64, u64)> = None;
        for (&location, e) in r.entries.range(base..base.saturating_add(length)) {
            let finish = location + e.shape.size as u64;
            textures += 1;
            raw_bytes += e.shape.size as u64;
            run = match run {
                Some((begin, reached)) if location <= reached => Some((begin, reached.max(finish))),
                Some(closed) => {
                    entire += pages(closed);
                    Some((location, finish))
                }
                None => Some((location, finish)),
            };
        }
        entire += run.map_or(0, pages);
        (textures, raw_bytes, entire)
    })
}

/// The shape of a mip handle's texture of description `key` that holds the
/// levels from `first` on (`crate::mips`).
pub(crate) fn handle_shape(lookup_key: &[u32; 14], first: u32) -> Option<Arc<Shape>> {
    shape(lookup_key, first, true)
}

/// Several textures' runs at one address as one list: sorted, joined where
/// they meet.
fn union(mut everything: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    everything.sort_unstable();
    let mut output: Vec<(u64, u64)> = Vec::with_capacity(everything.len());
    for (location, length) in everything {
        match output.last_mut() {
            Some((a, l)) if *a + *l >= location => *l = (*l).max(location + length - *a),
            _ => output.push((location, length)),
        }
    }
    output
}

/// The hash of the runs of `bytes`: of all of them as one when they are a
/// single run from 0.
fn hash_runs(raw_bytes: &[u8], runs: &[(u64, u64)]) -> blake3::Hash {
    if let [(0, length)] = runs {
        return blake3::hash(&raw_bytes[..*length as usize]);
    }
    let mut hasher = blake3::Hasher::new();
    for &(location, length) in runs {
        hasher.update(&raw_bytes[location as usize..(location + length) as usize]);
    }
    hasher.finalize()
}

/// Whether the host takes block-compressed textures whose top level is no
/// multiple of the block.
fn unaligned_blocks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let Some(host) = crate::host::host() else { return false };
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS8::default();
        // SAFETY: a plain query into a struct of its size.
        let requested = unsafe {
            host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS8, (&raw mut o).cast(), size_of_val(&o) as u32)
        };
        let on = requested.is_ok() && o.UnalignedBlockTexturesSupported.as_bool();
        tracing::debug!(
            unaligned_blocks = on,
            "texture events: block-compressed host textures that start at a level smaller than the block{}",
            if on { " are made with that level on top" } else { " keep the title's top level" }
        );
        on
    })
}

/// Shapes by description key, first level shown and whether the texture is
/// a mip handle's (`crate::mips`); `None`: the layout library does not know
/// the description.
static SHAPES: Mutex<BTreeMap<([u32; 14], u32, bool), Option<Arc<Shape>>>> =
    Mutex::new(BTreeMap::new());

fn shape(lookup_key: &[u32; 14], first: u32, raw_handle: bool) -> Option<Arc<Shape>> {
    if let Some(this_shape) = SHAPES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&(*lookup_key, first, raw_handle))
    {
        return this_shape.clone();
    }
    let created = make_shape(lookup_key, first, raw_handle).map(Arc::new);
    SHAPES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert((*lookup_key, first, raw_handle), created.clone());
    created
}

/// The shape of a texture of description `key` whose view shows the levels
/// from `first` on. A placed texture holds them where the layout puts them
/// at the start of its memory (else all levels); a mip handle's texture
/// (`handle`) holds them always, of every slice: its levels come from the
/// handle's reads and card copies, not from title memory.
fn make_shape(lookup_key: &[u32; 14], first: u32, raw_handle: bool) -> Option<Shape> {
    let layout = resource::placed_layout(lookup_key)?;
    let mips = layout.desc.mips;
    if layout.desc.swizzle.xor() || mips == 0 {
        return None;
    }
    let displayed = first > 0 && first < mips;
    let retained = if displayed && (layout.bytes_from(first) < layout.size || raw_handle) {
        first
    } else {
        0
    };
    let block = layout.desc.block.max(1);
    let top = |number: u32| (number >> retained).max(1);
    let unaligned =
        block > 1 && (top(layout.desc.width) % block != 0 || top(layout.desc.height) % block != 0);
    let base = if retained > 0 && unaligned && !unaligned_blocks() {
        0
    } else {
        retained
    };
    let size = layout.bytes_from(retained);
    let (size, runs) = (size as usize, vec![(0, size)]);
    let length = resource::placed_bytes_from(lookup_key, first).unwrap_or(size as u64);
    Some(Shape {
        base,
        held: retained,
        levels: mips - base,
        size,
        runs,
        len: length,
        desc: resource::placed_desc_from(lookup_key, base, mips),
        footprints: OnceLock::new(),
        layout,
    })
}

/// How an event found the registry: no entry at its address, the same
/// description with another first level, another description, the same
/// description and first level.
const NEW: usize = 0;
const LEVELS: usize = 1;
const OTHER: usize = 2;
const AGAIN: usize = 3;
/// The kind of a host texture made for a mip handle (`crate::mips`), in
/// [`Hosted`]'s counts (no event's kind is [`AGAIN`]).
const MIP_HANDLE: usize = 3;

/// A host texture of the registry.
///
/// The event that makes it only describes it. The texture itself is made
/// by the first that needs it ([`Hosted::texture`]): the texture thread,
/// handed the event's upload at once, before it reads the bytes; or, if
/// they come first, the drain that sends the upload or a bind or copy that
/// makes a slot showing it. Nothing of the title's call needs it: the call
/// writes a record, and the levels' footprints follow from the
/// description. Placing a texture in a heap in the title's call took 3.5
/// ms of a 20 ms stretch of the title's serial thread where many views
/// were written (a kernel trace).
pub(crate) struct Hosted {
    /// The host's description of it.
    desc: D3D12_RESOURCE_DESC,
    /// The title's description it is made from ([`Shape`]'s).
    title: [u32; 14],
    /// The texture and its bytes on the card, once made; `None` inside:
    /// the host had no memory for it.
    made: OnceLock<Option<(ID3D12Resource, u64)>>,
    /// The kind of event that made it (not [`AGAIN`]), or [`MIP_HANDLE`].
    kind: usize,
    /// It has had a drain: it is in the shader-read state.
    ready: AtomicBool,
    /// The submission whose lists its first drain's copy went ahead of (0:
    /// not drained yet): a list of a submission before it may run before
    /// the copy ([`hold`]).
    sent: AtomicU64,
    /// Copies into it queued and not drained yet.
    queued: AtomicU32,
    /// Index in QUEUE, accessed only under its mutex. Validate against
    /// the current vector before use since a drain takes the whole vector.
    last_upload: std::sync::atomic::AtomicUsize,
    /// Its entry left the registry (released, or replaced by a later event
    /// at its address): a slot held for it is decided again ([`due`]). A
    /// mip handle's texture may be the entry of several handles at once, and
    /// leave and enter again (`crate::mips`, the kept textures): it has left
    /// when the last entry that held it has ([`Hosted::enter`],
    /// [`Hosted::leave`], under the registry's lock).
    left: AtomicBool,
    /// The registry's entries that hold it.
    entries: AtomicU32,
    /// The state each drain leaves it in, where every slot showing it reads
    /// it: the shader-read state ([`SHADER_READ`]); with a copy source too
    /// for a loaded handle's texture ([`Hosted::for_loaded`]).
    rest: D3D12_RESOURCE_STATES,
    /// The first title level from which every level's bytes were there at
    /// its last read that went into a copy (`NEVER_READ`,
    /// `NONE_THERE`): its views start there (`VELO_FILLED_LEVELS`, [`find`]);
    /// for `crate::texlevels` too.
    present: AtomicU32,
    heap: AtomicU64,
    common_layout: bool,
    waits_until_sent: AtomicBool,
    untile_ticket: AtomicU64,
    direct_write_until: AtomicU64,
    bg_gate: AtomicU64,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Hosted {}
// SAFETY: as above.
unsafe impl Sync for Hosted {}

/// Host textures of the registry alive, and their bytes; made and retired
/// by event kind (and those of mip handles), since the start.
static ALIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The same by what a texture takes of its heap: up to each of
/// [`SIZES`], then more; the count and the bytes.
static ALIVE_BY: [[AtomicU64; 2]; SIZES.len() + 1] =
    [const { [AtomicU64::new(0), AtomicU64::new(0)] }; SIZES.len() + 1];
/// The bounds of [`ALIVE_BY`]'s classes, in bytes. A texture placed at the
/// default alignment takes 64 KiB at least (`crate::texheap`).
const SIZES: [u64; 7] = [
    16 << 10,
    32 << 10,
    64 << 10,
    128 << 10,
    256 << 10,
    1 << 20,
    4 << 20,
];

/// The class of [`ALIVE_BY`] a texture of `bytes` is in.
fn size_class(raw_bytes: u64) -> usize {
    SIZES
        .iter()
        .position(|&most| raw_bytes <= most)
        .unwrap_or(SIZES.len())
}
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static RETIRED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Host textures of the registry made, by who needed them first
/// ([`Maker`]), and those the host had no memory for; those made with
/// another description than the one their footprints were worked out from
/// (must be 0).
static MADE_BY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static NOT_MADE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn made_counts() -> [u64; 2] {
    [
        MADE.iter().map(|created| created.load(Relaxed)).sum(),
        NOT_MADE.load(Relaxed),
    ]
}
static MADE_UNLIKE: AtomicU64 = AtomicU64::new(0);

/// Who needed a registry texture first and so made it.
#[derive(Clone, Copy)]
pub(crate) enum Maker {
    /// The texture thread, before it reads the levels' bytes.
    Thread = 0,
    /// A drain: its upload, or the read the texture thread had not
    /// reached.
    Drain = 1,
    /// A bind or a copy that makes a slot showing it.
    Slot = 2,
}

pub(crate) struct DirectWriteGuard(Arc<Hosted>);

impl DirectWriteGuard {
    pub(crate) fn record_sent(&self, submission: u64) {
        self.0.direct_write_until.fetch_max(submission, AcqRel);
    }
}

impl Drop for DirectWriteGuard {
    fn drop(&mut self) {
        self.0.bg_gate.fetch_sub(Hosted::DIRECT_PENDING_ONE, AcqRel);
    }
}

impl Hosted {
    /// For the levels of `shape`: described, not made yet. `None`: the
    /// description is no texture's.
    fn make(shape: &Shape, category: usize) -> Option<Hosted> {
        crate::host::host()?;
        let descriptor = resource::placed_host_desc(&shape.desc)?;
        Some(Self::described(descriptor, shape.desc, category))
    }

    fn described(descriptor: D3D12_RESOURCE_DESC, title: [u32; 14], category: usize) -> Hosted {
        Hosted {
            desc: descriptor,
            title,
            made: OnceLock::new(),
            kind: category,
            ready: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            queued: Default::default(),
            last_upload: Default::default(),
            left: AtomicBool::new(false),
            entries: Default::default(),
            rest: SHADER_READ,
            present: AtomicU32::new(NEVER_READ),
            heap: AtomicU64::new(0),
            common_layout: false,
            waits_until_sent: AtomicBool::new(false),
            untile_ticket: AtomicU64::new(0),
            direct_write_until: AtomicU64::new(0),
            bg_gate: AtomicU64::new(0),
        }
    }

    pub(crate) fn moved(&self, texture: ID3D12Resource, raw_bytes: u64) -> Arc<Hosted> {
        let heap = texheap::heap_of(&texture).unwrap_or(0);
        ALIVE[0].fetch_add(1, Relaxed);
        ALIVE[1].fetch_add(raw_bytes, Relaxed);
        let sized = &ALIVE_BY[size_class(raw_bytes)];
        sized[0].fetch_add(1, Relaxed);
        sized[1].fetch_add(raw_bytes, Relaxed);
        MADE[self.kind].fetch_add(1, Relaxed);
        let created = OnceLock::new();
        let _ = created.set(Some((texture, raw_bytes)));
        Arc::new(Hosted {
            desc: self.desc,
            title: self.title,
            made: created,
            kind: self.kind,
            ready: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            queued: Default::default(),
            last_upload: Default::default(),
            left: AtomicBool::new(false),
            entries: Default::default(),
            rest: self.rest,
            present: AtomicU32::new(self.present.load(Relaxed)),
            heap: AtomicU64::new(heap),
            common_layout: self.common_layout,
            waits_until_sent: AtomicBool::new(self.waits_until_sent.load(Relaxed)),
            untile_ticket: AtomicU64::new(0),
            direct_write_until: AtomicU64::new(0),
            bg_gate: AtomicU64::new(0),
        })
    }

    pub(crate) fn heap(&self) -> u64 {
        self.heap.load(Relaxed)
    }

    /// True if any registry entry, queued upload, or active direct write still
    /// references this hosted mip texture (never safe to trim while true).
    pub(crate) fn is_busy(&self) -> bool {
        use std::sync::atomic::Ordering::Acquire;
        self.queued.load(Acquire) != 0
            || self.entries.load(Acquire) != 0
            || self.direct_write_until.load(Acquire) != 0
    }

    pub(crate) fn common_layout(&self) -> bool {
        self.common_layout
    }

    const DIRECT_LOCKED: u64 = 1 << 63;
    const DIRECT_PENDING_ONE: u64 = 1 << 32;
    const DIRECT_PENDING_MASK: u64 = 0x7FFF_FFFF_0000_0000;
    const BG_ACTIVE_MASK: u64 = 0x0000_0000_FFFF_FFFF;

    pub(crate) fn set_untile_ticket(&self, ticket: u64) {
        self.untile_ticket.fetch_max(ticket, AcqRel);
    }

    pub(crate) fn has_bg_untile(&self) -> bool {
        self.untile_ticket.load(Acquire) != 0
            || (self.bg_gate.load(Acquire) & Self::BG_ACTIVE_MASK) != 0
    }

    pub(crate) fn untile_ready(&self, completed: u64) -> bool {
        if completed == u64::MAX {
            return true;
        }
        if (self.bg_gate.load(Acquire) & Self::BG_ACTIVE_MASK) != 0 {
            return false;
        }
        let ticket = self.untile_ticket.load(Acquire);
        ticket == 0 || completed >= ticket
    }

    /// Atomically enters a background `COMPUTE` submission window on `self` iff no `DIRECT` write
    /// is currently queued in `MIPS.ops`, in flight on `DIRECT`, or permanently sealed at change end.
    /// Single-atomic RMW coherence on `bg_gate` plus post-CAS `direct_write_until` check guarantees
    /// `COMPUTE` and `DIRECT` never write `self` concurrently while allowing later reads of an open
    /// change (e.g. mip 0 after an earlier `< 256 KiB` tail-mip CPU `Op::Upload` retires) to use `COMPUTE`.
    pub(crate) fn try_begin_bg_submit(&self) -> bool {
        let until = self.direct_write_until.load(Acquire);
        if until != 0 && crate::host::finished() < until {
            return false;
        }
        let entered = self
            .bg_gate
            .fetch_update(AcqRel, Acquire, |v| {
                (v & (Self::DIRECT_LOCKED | Self::DIRECT_PENDING_MASK) == 0).then_some(v + 1)
            })
            .is_ok();
        if !entered {
            return false;
        }
        let until_after = self.direct_write_until.load(Acquire);
        if until_after != 0 && crate::host::finished() < until_after {
            self.end_bg_submit();
            return false;
        }
        true
    }

    pub(crate) fn end_bg_submit(&self) {
        self.bg_gate.fetch_sub(1, AcqRel);
    }

    /// Scoped `DIRECT` write guard attached to `Op::Upload` so an un-drained or in-flight CPU tail
    /// upload blocks concurrent `COMPUTE` writes without permanently disabling `COMPUTE` for later
    /// reads of the same open mip change once the `DIRECT` submission finishes.
    pub(crate) fn begin_direct_write(hosted: &Arc<Hosted>) -> DirectWriteGuard {
        hosted.bg_gate.fetch_add(Self::DIRECT_PENDING_ONE, AcqRel);
        DirectWriteGuard(hosted.clone())
    }

    /// Permanently seals `self` against future background `COMPUTE` writes at change completion
    /// (`Op::Copy` in `mips::advance` or `Mode::Direct` `Op::Untile`); any already-started background
    /// submission holds `OpQueue::take_ready` via `untile_ready` until its `COMPUTE` ticket retires.
    pub(crate) fn lock_for_direct(&self) {
        self.bg_gate.fetch_or(Self::DIRECT_LOCKED, AcqRel);
    }

    pub(crate) fn waits_until_sent(&self) -> bool {
        self.waits_until_sent.load(Acquire)
    }

    /// Propagates deferred-drain wait state onto a destination texture `self` receiving `Op::Copy`
    /// from `source` (covers non-`for_handle` test/non-common textures when `source` has an unretired
    /// background untile ticket or wait flag).
    pub(crate) fn inherit_bg_wait(&self, source: &Hosted) {
        if source.waits_until_sent() || source.has_bg_untile() {
            self.waits_until_sent
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(heap: u64) -> Arc<Hosted> {
        Arc::new(Hosted {
            desc: D3D12_RESOURCE_DESC::default(),
            title: [0; 14],
            made: OnceLock::new(),
            kind: MIP_HANDLE,
            ready: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            queued: Default::default(),
            last_upload: Default::default(),
            left: AtomicBool::new(false),
            entries: Default::default(),
            rest: SHADER_READ,
            present: AtomicU32::new(NEVER_READ),
            heap: AtomicU64::new(heap),
            common_layout: false,
            waits_until_sent: AtomicBool::new(false),
            untile_ticket: AtomicU64::new(0),
            direct_write_until: AtomicU64::new(0),
            bg_gate: AtomicU64::new(0),
        })
    }

    pub(crate) fn settled(&self) -> bool {
        self.copied_before_any_reader() && self.queued.load(Relaxed) == 0
    }

    /// For the levels of a mip handle's `shape` (`crate::mips`): described,
    /// not made yet. `None`: the description is no texture's.
    pub(crate) fn for_handle(shape: &Shape) -> Option<Arc<Hosted>> {
        let mut hosted = Hosted::make(shape, MIP_HANDLE)?;
        if untile_sw4kb::background_active() {
            hosted.common_layout = true;
            hosted.waits_until_sent = AtomicBool::new(true);
            hosted.rest = D3D12_RESOURCE_STATE_COMMON;
        }
        Some(Arc::new(hosted))
    }

    /// For a loaded handle's texture of `shape` (`crate::mips`): as
    /// [`Hosted::for_handle`], resting in the shader-read and copy-source
    /// states together, which a view and a copy out of it both read with
    /// no move (`crate::mips::level_image`).
    pub(crate) fn for_loaded(shape: &Shape) -> Option<Arc<Hosted>> {
        let mut hosted = Hosted::make(shape, MIP_HANDLE)?;
        hosted.rest = D3D12_RESOURCE_STATES(SHADER_READ.0 | D3D12_RESOURCE_STATE_COPY_SOURCE.0);
        Some(Arc::new(hosted))
    }

    /// The state each drain leaves it in ([`Hosted::rest`]).
    pub(crate) fn rest(&self) -> D3D12_RESOURCE_STATES {
        self.rest
    }

    /// The host's description of it.
    pub(crate) fn desc(&self) -> &D3D12_RESOURCE_DESC {
        &self.desc
    }

    /// A drain moved it to the shader-read state, ahead of a submission
    /// that is not yet the one readers may rely on ([`Hosted::set_sent`]
    /// is told that one): a mip handle's texture between its first upload
    /// and the completion of its level set.
    pub(crate) fn drained(&self) {
        self.ready.store(true, Relaxed);
    }

    /// A read of `shape`'s levels at `address` for a copy into it found
    /// `missing` bytes of them not there: the first level from which all
    /// were there is noted ([`complete_from`]). Returns the level noted
    /// before.
    fn read_for_copy(&self, address: u64, shape: &Shape, missing: u64) -> u32 {
        let present = if missing == 0 {
            shape.held
        } else {
            complete_from(address, shape)
        };
        self.present.swap(present, Relaxed)
    }

    /// The texture, made now if none needed it before (`by`: who asks; one
    /// that asks while another makes it waits for that one's). `None`:
    /// the host had no memory for it, and has none at any later ask.
    pub(crate) fn texture(&self, maker: Maker) -> Option<&ID3D12Resource> {
        self.made
            .get_or_init(|| {
                let _zone = velo_tracy::zone!("texture events: a host texture for the placement");
                crate::host::host()?;
                use crate::host::slow_submit::{Detail, measure};
                let Some((texture, raw_bytes)) = measure(Detail::TexCreate, || resource::placed_host_texture_with(&self.title, self.common_layout)) else {
                    NOT_MADE.fetch_add(1, Relaxed);
                    return None;
                };
                // SAFETY: a plain query on a live resource.
                let made = unsafe { texture.GetDesc() };
                // What the footprints go by ([`footprints`]).
                let d = &self.desc;
                let unlike = (made.Dimension, made.Width, made.Height, made.DepthOrArraySize, made.MipLevels)
                    != (d.Dimension, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels)
                    || (made.Format, made.SampleDesc.Count) != (d.Format, d.SampleDesc.Count);
                if unlike && MADE_UNLIKE.fetch_add(1, Relaxed) == 0 {
                    tracing::error!(
                        ?made,
                        described = ?d,
                        "texture events: a host texture was made with another description than the one its levels' \
                         footprints were worked out from (said once; counted)"
                    );
                }
                ALIVE[0].fetch_add(1, Relaxed);
                ALIVE[1].fetch_add(raw_bytes, Relaxed);
                let sized = &ALIVE_BY[size_class(raw_bytes)];
                sized[0].fetch_add(1, Relaxed);
                sized[1].fetch_add(raw_bytes, Relaxed);
                MADE[self.kind].fetch_add(1, Relaxed);
                MADE_BY[maker as usize].fetch_add(1, Relaxed);
                self.heap.store(texheap::heap_of(&texture).unwrap_or(0), Relaxed);
                Some((texture, raw_bytes))
            })
            .as_ref()
            .map(|(texture, _)| texture)
    }

    /// The texture if it was made.
    pub(crate) fn made(&self) -> Option<&ID3D12Resource> {
        self.made.get()?.as_ref().map(|(texture, _)| texture)
    }

    /// Its bytes on the card, if it was made.
    pub(crate) fn bytes(&self) -> Option<u64> {
        self.made.get()?.as_ref().map(|(_, raw_bytes)| *raw_bytes)
    }

    /// The host had no memory for it (it never will).
    pub(crate) fn unmade(&self) -> bool {
        matches!(self.made.get(), Some(None))
    }

    /// An entry of the registry holds it from now on.
    fn enter(&self) {
        self.entries.fetch_add(1, Relaxed);
        self.left.store(false, Relaxed);
    }

    /// An entry that held it left the registry: it has left with the last.
    fn leave(&self) {
        if self.entries.fetch_sub(1, Relaxed) <= 1 {
            self.entries.store(0, Relaxed);
            self.left.store(true, Relaxed);
        }
    }

    /// Whether it has had a drain (it is in the shader-read state).
    pub(crate) fn ready(&self) -> bool {
        self.ready.load(Relaxed)
    }

    /// Its drain is recorded: its copy went ahead of submission `number`'s
    /// lists (the first such number is kept).
    pub(crate) fn set_sent(&self, number: u64) {
        let _ = self.sent.compare_exchange(0, number, Relaxed, Relaxed);
        self.ready.store(true, Relaxed);
    }

    /// Whether every list that runs after a write of a slot now is ordered
    /// after its first copy: the copy is on the queue, and every submission
    /// sent before it has finished (the host's one queue runs them in
    /// order).
    fn copied_before_any_reader(&self) -> bool {
        let dispatched = self.sent.load(Relaxed);
        dispatched != 0 && crate::host::finished() + 1 >= dispatched
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        // (One that left before any needed it was never made.)
        let Some(Some((texture, raw_bytes))) = self.made.take() else {
            return;
        };
        ALIVE[0].fetch_sub(1, Relaxed);
        ALIVE[1].fetch_sub(raw_bytes, Relaxed);
        let by = &ALIVE_BY[size_class(raw_bytes)];
        by[0].fetch_sub(1, Relaxed);
        by[1].fetch_sub(raw_bytes, Relaxed);
        RETIRED[self.kind].fetch_add(1, Relaxed);
        // A running submission may still read it.
        crate::host::retire_release(raw_bytes as usize, texture);
    }
}

/// Events numbered in their order: an entry carries its last event's
/// number, so a doubt about an entry is settled by a later event at its
/// address (a new number there), whatever texture that event made.
static SERIAL: AtomicU64 = AtomicU64::new(1);

/// A texture the title placed, by its start address.
struct Entry {
    key: [u32; 14],
    /// The first level its last event showed.
    first: u32,
    /// Its last event's number ([`SERIAL`]) and kind ([`NEW`] and the others).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    serial: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    kind: usize,
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    /// For the check: the hash of the bytes read for its last upload, and
    /// the frame of its last event.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    hash: Option<blake3::Hash>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    /// With the check: the title's return chain of its last event.
    #[cfg(feature = "diagnostics")]
    chain: [u64; crate::writers::DEPTH],
}

#[derive(Default)]
struct Registry {
    entries: BTreeMap<u64, Entry>,
    /// Title slots whose host slot shows a texture of the registry: by
    /// handle the view it was made from, and by address the handles and
    /// textures.
    // Slot and handle lookups are exact. Only `entries` and `by_address` need
    // ordered ranges when the title releases an address interval.
    by_handle: FastMap<u64, Shown>,
    /// Title slots whose record a texture event wrote (device 0x230 through
    /// [`placed`]: the title's own view slot of the texture), with that
    /// record's key (`descriptor::record_key`). A record copied into a slot
    /// is not the slot's own ([`hold`]).
    written: FastMap<u64, u64>,
    by_address: BTreeMap<u64, Vec<(u64, Arc<Hosted>)>>,
    /// Title slots whose host slot still shows a texture whose memory the
    /// title released ([`release`]): the view it was made from and the
    /// texture, until the slot is made again or made null ([`linger`]). The
    /// console's slot names the released memory until the title writes it.
    lingering: FastMap<u64, (Shown, Arc<Hosted>)>,
    /// By mip handle, in the order exchanged: the entries that wait behind
    /// the handle's entry until a drain has sent their texture's copies
    /// ([`handle_shows`], [`handles_sent`]).
    waiting: FastMap<u64, Vec<Entry>>,
    /// Where the check goes on.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    cursor: u64,
    /// High-water byte span (`shape.size`) of entries inserted into [`entries`],
    /// bounding the backward range scan in [`Registry::meeting`].
    max_size: u64,
}

impl Registry {
    /// The title slot at `handle` is made from `view` of the texture
    /// `found` has, or (none) shows no texture of the registry.
    fn show(&mut self, raw_handle: u64, resource_view: &View, located: &Found) {
        let (Ok((hosted, resolved)), View::Placed(_, resource, descriptor)) =
            (&located.texture, resource_view)
        else {
            self.forget_slot(raw_handle);
            return;
        };
        let location = address(descriptor);
        let mut data_words = [0; 10];
        data_words.copy_from_slice(&descriptor[..10]);
        let displayed = Shown {
            address: location,
            key: resource::placed_desc_key(resource),
            view: data_words,
            resolved: *resolved,
        };
        // A mip change often rebinds the same slot at the same address.
        // Preserve the reverse index and its allocation in this common case.
        if let Some(previous) = self.by_handle.get_mut(&raw_handle)
            && previous.address == location
            && let Some(slots) = self.by_address.get_mut(&location)
            && let Some(pos) = slots.iter().position(|(slot, _)| *slot == raw_handle)
        {
            *previous = displayed;
            let texture = &mut slots[pos].1;
            if !Arc::ptr_eq(texture, hosted) {
                *texture = hosted.clone();
            }
            // Match `forget_slot` followed by `push`, including the order in
            // which the next drain will remake the other copied slots.
            if pos + 1 < slots.len() {
                slots[pos..].rotate_left(1);
            }
            return;
        }
        self.forget_slot(raw_handle);
        self.by_handle.insert(raw_handle, displayed);
        self.by_address
            .entry(location)
            .or_default()
            .push((raw_handle, hosted.clone()));
    }

    fn forget_slot(&mut self, raw_handle: u64) {
        self.lingering.remove(&raw_handle);
        let Some(Shown {
            address: location, ..
        }) = self.by_handle.remove(&raw_handle)
        else {
            return;
        };
        if let Some(slots) = self.by_address.get_mut(&location) {
            slots.retain(|(h, _)| *h != raw_handle);
            if slots.is_empty() {
                self.by_address.remove(&location);
            }
        }
    }

    /// No entry at `address` after an event that makes none; the event is
    /// the address's last view write. The staged views' entries of the
    /// views written there before it end (`crate::descriptor::stage::left`).
    fn unplace(&mut self, address: u64) {
        self.remove_entry(address);
        crate::descriptor::stage::left(address, address + 1);
    }

    /// The entry at `address` leaves the registry, and those waiting
    /// behind it (a mip handle's, [`handle_shows`]).
    fn remove_entry(&mut self, address: u64) {
        if let Some(e) = self.entries.remove(&address) {
            e.hosted.leave();
        }
        if !self.waiting.is_empty()
            && let Some(waiting) = self.waiting.remove(&address)
        {
            for item in waiting {
                item.hosted.leave();
            }
        }
    }

    /// The starts of the entries whose range meets `[start, end)`.
    fn meeting(&self, begin: u64, finish: u64) -> Vec<u64> {
        let look_from = begin.saturating_sub(self.max_size);
        let earlier = self
            .entries
            .range(look_from..begin)
            .filter(|(a, e)| e.shape.meets(**a, begin, finish))
            .map(|(a, _)| *a);
        earlier
            .chain(self.entries.range(begin..finish).map(|(a, _)| *a))
            .collect()
    }
}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

fn with_registry<R>(callback: impl FnOnce(&mut Registry) -> R) -> R {
    let mut registry = REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
    callback(registry.get_or_insert_with(Registry::default))
}

/// An upload waiting for a drain.
struct Pending {
    late: Arc<Late>,
    /// A legacy notification can precede the actual write (shader copy-back).
    /// Never hand one of those reads to the worker.
    drain_only: bool,
    /// Even a subsequent placement must preserve knowledge of an earlier
    /// drain-only notification until this queue is taken.
    behind_deferred: bool,
    /// The frame its event came in.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
}

/// A queued upload's bytes. The title leaves the memory a view names as it
/// is from the view's write to the memory's release (on the console the GPU
/// reads it there at every draw), so the bytes need not be read inside the
/// title's call: the texture thread reads and detiles them ([`read_late`]),
/// or the drain that reaches the upload first. A release of the memory
/// marks the upload ([`release`], before the memory goes): a read that ends
/// after the mark is thrown away, and none starts.
struct Late {
    hosted: Arc<Hosted>,
    shape: Arc<Shape>,
    address: u64,
    state: Mutex<Bytes>,
    /// Told when a read ends or the upload is dropped (a drain waits for a
    /// read the texture thread is in).
    settled: Condvar,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Late {}
// SAFETY: as above.
unsafe impl Sync for Late {}

enum Bytes {
    /// Not read yet.
    Waiting,
    /// One thread is reading them.
    Reading,
    /// In upload memory (the pooled upload buffer and the offset in it; none:
    /// they could not be detiled, no copy), with the bytes counted against [`BOUND`].
    Read(Option<(Arc<PooledUpload>, u64)>, u64),
    /// Their memory was released first: no copy, only the move to the
    /// shader-read state.
    Dropped,
}

impl Late {
    fn new(hosted: Arc<Hosted>, shape: Arc<Shape>, address: u64) -> Arc<Late> {
        Arc::new(Late {
            hosted,
            shape,
            address,
            state: Mutex::new(Bytes::Waiting),
            settled: Condvar::new(),
        })
    }

    fn state(&self) -> MutexGuard<'_, Bytes> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn begin_read(&self, by_drain: bool) -> bool {
        let mut state = self.state();
        while by_drain && matches!(*state, Bytes::Reading) {
            state = self
                .settled
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
        if !matches!(*state, Bytes::Waiting) {
            return false;
        }
        *state = Bytes::Reading;
        true
    }
}

fn drop_for_release(current_state: &Mutex<Bytes>, settled: &Condvar) -> Option<u64> {
    let mut lock_guard = current_state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let freed = match mem::replace(&mut *lock_guard, Bytes::Dropped) {
        Bytes::Dropped => return None,
        Bytes::Read(_, raw_bytes) => raw_bytes,
        Bytes::Waiting | Bytes::Reading => 0,
    };
    drop(lock_guard);
    settled.notify_all();
    Some(freed)
}

fn settle_reading(
    current_state: &Mutex<Bytes>,
    settled: &Condvar,
    raw_bytes: Bytes,
    reserved: u64,
    by_drain: bool,
    release_bytes: impl FnOnce(u64),
) -> bool {
    let mut guard = current_state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let retained = matches!(*guard, Bytes::Reading);
    if retained {
        *guard = raw_bytes;
    }
    drop(guard);
    settled.notify_all();
    if !retained && !by_drain {
        release_bytes(reserved);
    }
    retained
}

/// Reads and detiles `late`'s bytes unless that is done, being done by the
/// other reader (a drain then waits for it) or of no use any more.
/// `by_drain`: a drain reads what the texture thread has not reached; the
/// texture thread leaves an upload over the upload bound to the drain.
fn read_late(late: &Late, by_drain: bool) {
    if !late.begin_read(by_drain) {
        return;
    }
    let _zone = velo_tracy::zone!("texture events: detile");
    #[cfg(feature = "diagnostics")]
    let began = Instant::now();
    // No lock is held over the read: a release marks the upload and goes on.
    let settle = |destination: Bytes| {
        settle_reading(&late.state, &late.settled, destination, 0, true, |_| {})
    };
    // The host texture, if no slot needed it yet: here, on the texture
    // thread, for nearly every one. One the host has no memory for has no
    // copy, and its entry leaves: its views read null.
    if late
        .hosted
        .texture(if by_drain {
            Maker::Drain
        } else {
            Maker::Thread
        })
        .is_none()
    {
        if settle(Bytes::Read(None, 0)) {
            add(REFUSED, 1);
            let missing = with_registry(|r| {
                let its = r
                    .entries
                    .get(&late.address)
                    .is_some_and(|record| Arc::ptr_eq(&record.hosted, &late.hosted));
                if its {
                    r.unplace(late.address);
                }
                its
            });
            if missing {
                told(late.address);
            }
        }
        return;
    }
    let footprints = late.shape.footprints(&late.hosted.desc);
    let bound = upload_bound();
    let hit_bound = Cell::new(false);
    let memory = footprints.and_then(|this_footprints| {
        upload_then(
            this_footprints.total,
            // A release may have dropped it while the host texture was made
            // (no lock held): no memory is cut and nothing reserved then.
            |q| {
                let reading = matches!(*late.state(), Bytes::Reading);
                let succeeded = q.may_reserve(reading, by_drain, this_footprints.total, bound);
                if reading && !succeeded {
                    hit_bound.set(true);
                }
                succeeded
            },
            |q, cut| {
                if !by_drain {
                    q.bytes += this_footprints.total;
                }
                (cut, q.epoch)
            },
        )
    });
    if hit_bound.get() && memory.is_none() {
        BOUND_HITS.fetch_add(1, Relaxed);
    }
    let (Some(f), Some(((buffer, displacement, location), epoch))) = (footprints, memory) else {
        // No upload memory: the drain's turn, which goes without the copy.
        settle(if by_drain {
            Bytes::Read(None, 0)
        } else {
            Bytes::Waiting
        });
        return;
    };
    let mut reserved = Reservation {
        epoch,
        bytes: if by_drain { 0 } else { f.total },
        undo: unreserve_queued,
    };
    let mut digest = None;
    let reader = if by_drain {
        Reader::Drain
    } else {
        Reader::Thread
    };
    let (detiled, _missing) = with_runs(
        late.address,
        late.shape.size,
        &late.shape.runs,
        reader,
        |tiled| {
            if check_on() {
                digest = Some(hash_runs(tiled, &late.shape.runs));
            }
            crate::texture::detile_into(&late.shape.layout, tiled, location, &f.parts)
        },
    );
    let counted = if by_drain { 0 } else { f.total };
    reserved.bytes = 0;
    if !settle_reading(
        &late.state,
        &late.settled,
        Bytes::Read(detiled.then_some((buffer, displacement)), counted),
        f.total,
        by_drain,
        |n| with_queue(|q| q.unreserve(epoch, n)),
    ) {
        // Released while it was read: the bytes may be anything; queue accounting was undone above.
        add(READ_RELEASED, 1);
        return;
    }
    #[cfg(feature = "diagnostics")]
    add(
        if by_drain { DRAIN_READ_US } else { LATE_US },
        began.elapsed().as_micros() as u64,
    );
    if !detiled {
        add(NOT_DETILED, 1);
        return;
    }
    add(
        if by_drain {
            BYTES_AT_DRAIN
        } else {
            BYTES_AT_EVENT
        },
        f.total,
    );
    if by_drain {
        add(DEFERRED, 1);
        DEFERRED_UPLOADS.fetch_add(1, Relaxed);
    }
    let earlier = late
        .hosted
        .read_for_copy(late.address, &late.shape, _missing);
    if filled_on() {
        filled_read(late, earlier);
    }
    // (Bytes not there are counted in diagnostics builds only.)
    if digest.is_some() || _missing > 0 {
        with_registry(|r| {
            if let Some(record) = r.entries.get_mut(&late.address)
                && Arc::ptr_eq(&record.hosted, &late.hosted)
            {
                if digest.is_some() {
                    record.hash = digest;
                }
                #[cfg(feature = "diagnostics")]
                {
                    let serial = record.serial;
                    not_there(
                        r,
                        (late.address, serial),
                        &late.shape,
                        _missing,
                        by_drain,
                        frame::current(),
                    );
                }
            }
        });
    }
}

struct Reservation {
    epoch: u64,
    bytes: u64,
    undo: fn(u64, u64),
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.bytes > 0 {
            (self.undo)(self.epoch, self.bytes);
        }
    }
}

fn unreserve_queued(epoch: u64, raw_bytes: u64) {
    with_queue(|q| q.unreserve(epoch, raw_bytes));
}

fn send_late(late: &Arc<Late>) {
    let shards = texture_shards();
    if !shards.is_empty() {
        shards[shard_index(late.address, shards.len())].push(late.clone());
    }
}

#[derive(Default)]
struct Shard {
    waiting: Mutex<VecDeque<Arc<Late>>>,
    ready: Condvar,
}

impl Shard {
    fn push(&self, late: Arc<Late>) {
        self.waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push_back(late);
        self.ready.notify_one();
    }

    fn pop(&self) -> Arc<Late> {
        let mut waiting = self
            .waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        loop {
            if let Some(late) = waiting.pop_front() {
                return late;
            }
            waiting = self
                .ready
                .wait(waiting)
                .unwrap_or_else(|error| error.into_inner());
        }
    }

    fn run(&self) {
        crate::host::frame_thread();
        loop {
            let late = self.pop();
            read_on_reader(&late, || read_late(&late, false));
        }
    }
}

fn read_on_reader(late: &Late, read: impl FnOnce()) {
    if panic::catch_unwind(AssertUnwindSafe(read)).is_ok() {
        return;
    }
    let mut state = late.state();
    if matches!(*state, Bytes::Reading) {
        *state = Bytes::Waiting;
    }
    drop(state);
    late.settled.notify_all();
    tracing::warn!("texture events: a reader panicked, the drain reads those bytes");
}

fn texture_threads(logical: usize, setting: Option<&str>) -> usize {
    setting
        .and_then(|this_setting| this_setting.trim().parse().ok())
        .filter(|item| (1..=8).contains(item))
        .unwrap_or(if logical <= 12 {
            2
        } else {
            (logical / 4).clamp(2, 4)
        })
}

fn shard_index(address: u64, total: usize) -> usize {
    if total <= 1 {
        return 0;
    }
    let mut x = address >> 12;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (x ^ (x >> 31)) as usize % total
}

fn texture_shards() -> &'static [Arc<Shard>] {
    static POOL: OnceLock<Vec<Arc<Shard>>> = OnceLock::new();
    POOL.get_or_init(|| {
        let logical = thread::available_parallelism().map_or(1, |value| value.get());
        let total = texture_threads(logical, env::var("VELO_TEXEVENT_THREADS").ok().as_deref());
        let mut shards = Vec::with_capacity(total);
        for i in 0..total {
            let shard = Arc::new(Shard::default());
            let reader = shard.clone();
            match Builder::new()
                .name(format!("velo-textures-{i}"))
                .spawn(move || reader.run())
            {
                Ok(_) => shards.push(shard),
                Err(e) => tracing::warn!("texture events: reader {i} did not start: {e}"),
            }
        }
        if shards.is_empty() {
            tracing::warn!(
                "texture events: no texture reader, the drains read the textures' bytes"
            );
        }
        shards
    })
}

struct Arena {
    upload: Arc<PooledUpload>,
    used: u64,
}

#[derive(Default)]
struct Queue {
    uploads: Vec<Pending>,
    /// Title slots the events wrote, to make at the drain.
    mirrors: Vec<u64>,
    /// Title slots showing a texture whose levels with bytes changed, made
    /// again at the drain after its copy (`VELO_FILLED_LEVELS`).
    remakes: Vec<u64>,
    /// Title slots to make null at the drain if their host slot still shows
    /// that texture (its memory was released).
    unbind: Vec<(u64, Arc<Hosted>)>,
    /// Upload bytes waiting.
    bytes: u64,
    /// Raised each time a drain takes the queue and sets `bytes` to 0
    /// ([`Queue::taken`]): bytes a read reserved in an earlier epoch are no
    /// longer in `bytes`, so its undo leaves `bytes` alone ([`Queue::unreserve`]).
    epoch: u64,
    arena: Option<Arena>,
    making: bool,
    /// Uploads into title texture objects' host copies (the video planes),
    /// in event order, their bytes taken at the event ([`take_objects`]).
    objects: Vec<ObjectUpload>,
}
// SAFETY: D3D12 objects are free-threaded; the arena's mapping is written
// only by the thread that cut the piece.
unsafe impl Send for Queue {}

/// Upload memory a cut lacks ([`Queue::cut`]): a buffer of its own of
/// that many bytes, or a new arena.
enum Want {
    Own(u64),
    Arena,
}

/// Upload memory made for a [`Want`], with no lock held ([`make_upload`]).
enum Made {
    Own(Arc<PooledUpload>),
    Arena(Arena),
}

/// A cut of upload memory: the pooled upload handle, the offset in it, where
/// the CPU writes the bytes.
type Cut = (Arc<PooledUpload>, u64, *mut u8);

/// The upload memory `want` asks for. Called with no lock held: a creation
/// is a driver call. Routed through `UPLOAD_POOL` (Loom C60).
fn make_upload(expected: Want) -> Option<Made> {
    let host = crate::host::host()?;
    Some(match expected {
        Want::Own(length) => {
            let upload = crate::host::take_pooled_upload_arc(host, Pool::Upload, length, "")?;
            Made::Own(upload)
        }
        Want::Arena => {
            let upload = host.take_texture_upload_arena()?;
            Made::Arena(Arena { upload, used: 0 })
        }
    })
}

impl Queue {
    /// Whether a read of `total` bytes may cut upload memory now: only while
    /// its entry is still being read (`reading`: a release has not dropped it,
    /// so its memory is still the title's), and for the texture thread only
    /// within the upload bound.
    fn may_reserve(&self, reading: bool, by_drain: bool, total: u64, bound: u64) -> bool {
        reading && (by_drain || self.bytes == 0 || self.bytes + total <= bound)
    }

    /// Takes back `n` bytes reserved in `epoch`, unless a drain has taken the
    /// queue since (and with it every byte reserved before).
    fn unreserve(&mut self, epoch: u64, number: u64) {
        if self.epoch == epoch {
            self.bytes = self.bytes.saturating_sub(number);
        }
    }

    /// A drain took the queue: no byte reserved so far is waiting any more.
    fn taken(&mut self) {
        self.bytes = 0;
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// `len` bytes of upload memory on [`PLACEMENT`], cut from the arena, or
    /// what must be made first. `made`, memory made for an earlier `Want` of
    /// the same `len`: a buffer of its own is taken; an arena replaces the
    /// current one only if that still lacks room. What is not used any more
    /// (the made arena, or the one it replaced) is handed back, to be let go
    /// after the lock.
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
        let length = length.next_multiple_of(PLACEMENT);
        let spare = if self
            .arena
            .as_ref()
            .is_none_or(|this_arena| this_arena.used + length > ARENA)
        {
            match created {
                Some(Made::Arena(this_arena)) => self.arena.replace(this_arena).map(Made::Arena),
                _ => return Err(Want::Arena),
            }
        } else {
            created
        };
        let ok_or_result = self.arena.as_mut().ok_or(Want::Arena)?;
        let location = ok_or_result.used;
        ok_or_result.used += length;
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        Ok((
            (ok_or_result.upload.clone(), location, unsafe {
                ok_or_result.upload.data().add(location as usize)
            }),
            spare,
        ))
    }
}

/// `len` bytes of upload memory cut under `QUEUE`, and `then` run on the
/// queue with the cut in the same lock section. `may` decides under the
/// lock whether to cut at all (`None` if not).
///
/// `QUEUE` protects the queue only: memory to be made (a new arena, or a
/// buffer of its own over [`OWN_UPLOAD`]) is made with the lock let go
/// ([`make_upload`]), so that the drains are not held up by a creation;
/// then the lock is taken again, `may` decided again, and the cut made
/// with the new memory, which replaces the arena only if it still lacks
/// room (another cut may have made one meanwhile; the spare is let go after
/// the lock).
fn upload_then<R>(
    length: u64,
    may: impl Fn(&Queue) -> bool,
    then: impl FnOnce(&mut Queue, Cut) -> R,
) -> Option<R> {
    upload_then_in(&QUEUE, &ARENA_MADE, make_upload, length, may, then)
}

static ARENA_MADE: Condvar = Condvar::new();
const ARENA_WAIT_STEP: Duration = Duration::from_millis(100);

struct ArenaMaking<'a> {
    queue: &'a Mutex<Option<Queue>>,
    made: &'a Condvar,
}

impl Drop for ArenaMaking<'_> {
    fn drop(&mut self) {
        let mut this_queue = self.queue.lock().unwrap_or_else(|error| error.into_inner());
        this_queue.get_or_insert_with(Queue::default).making = false;
        drop(this_queue);
        self.made.notify_all();
    }
}

fn upload_then_in<R>(
    queue: &Mutex<Option<Queue>>,
    made_cv: &Condvar,
    make: impl FnOnce(Want) -> Option<Made>,
    length: u64,
    may: impl Fn(&Queue) -> bool,
    then: impl FnOnce(&mut Queue, Cut) -> R,
) -> Option<R> {
    let mut this_queue = queue.lock().unwrap_or_else(|error| error.into_inner());
    let want = loop {
        let or_insert_with = this_queue.get_or_insert_with(Queue::default);
        if !may(or_insert_with) {
            return None;
        }
        match or_insert_with.cut(length, None) {
            Ok((cut, _)) => return Some(then(or_insert_with, cut)),
            Err(Want::Arena) if or_insert_with.making => {
                this_queue = made_cv
                    .wait_timeout(this_queue, ARENA_WAIT_STEP)
                    .unwrap_or_else(|error| error.into_inner())
                    .0;
            }
            Err(want) => {
                or_insert_with.making |= matches!(want, Want::Arena);
                break want;
            }
        }
    };
    drop(this_queue);
    let _making = matches!(want, Want::Arena).then(|| ArenaMaking {
        queue,
        made: made_cv,
    });
    let created = make(want)?;
    let mut this_queue = queue.lock().unwrap_or_else(|error| error.into_inner());
    let or_insert_with = this_queue.get_or_insert_with(Queue::default);
    if !may(or_insert_with) {
        drop(this_queue);
        drop(created);
        return None;
    }
    let (cut, spare) = or_insert_with.cut(length, Some(created)).ok()?;
    let then_result = then(or_insert_with, cut);
    drop(this_queue);
    drop(spare);
    Some(then_result)
}

static QUEUE: Mutex<Option<Queue>> = Mutex::new(None);

fn with_queue<R>(callback: impl FnOnce(&mut Queue) -> R) -> R {
    let mut queue = QUEUE.lock().unwrap_or_else(|error| error.into_inner());
    callback(queue.get_or_insert_with(Queue::default))
}

/// One event at a time: its registry decision, host texture and upload.
static EVENT: Mutex<()> = Mutex::new(());

thread_local! {
    static READ: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Who reads title memory through [`with_runs`] (counted apart where pages
/// are not there): an entry's read by the texture thread, by a drain (one
/// it reached first, over the upload bound, or again after a write of
/// ours), a texture object's host copy at its event or making, the check's
/// hash.
#[derive(Clone, Copy)]
enum Reader {
    Thread,
    Drain,
    Object,
    #[cfg(feature = "diagnostics")]
    Check,
}

/// `f` with `size` bytes from `address` of which only the pieces `runs`
/// (offset, length) are read from title memory (pages not there read as
/// zeros; counted by `reader`); the bytes between them are whatever this
/// thread's buffer held, and nothing may look at them. Also returns, in
/// diagnostics builds, the bytes of the runs that were not there (by
/// 64 KiB block, `crate::texture::mapped_bytes`; 0 in other builds).
fn with_runs<R>(
    address: u64,
    size: usize,
    runs: &[(u64, u64)],
    reader: Reader,
    callback: impl FnOnce(&[u8]) -> R,
) -> (R, u64) {
    READ.with(|read| {
        let mut read = read.borrow_mut();
        if read.len() < size {
            read.resize(size, 0);
        }
        let raw_bytes = &mut read[..size];
        let mut missing = 0;
        for &(location, length) in runs {
            let (location, length) = (location as usize, length as usize);
            let Some(piece) = raw_bytes.get_mut(location..location + length) else {
                continue;
            };
            let origin = address + location as u64;
            if !crate::host::read_title(origin as *const u8, piece) {
                add(UNREADABLE + reader as usize, 1);
                if cfg!(feature = "diagnostics") || filled_on() {
                    missing += (length as u64)
                        .saturating_sub(crate::texture::mapped_bytes(origin as *const u8, length));
                }
                // The piecewise copy skips what is not there: zeros first,
                // not the bytes of an earlier read of this thread's.
                piece.fill(0);
                crate::host::copy_mapped(piece.as_mut_ptr(), origin as *const u8, length, false);
            }
        }
        (callback(raw_bytes), missing)
    })
}

/// Diagnostics: the levels an entry shows were not all there at its read
/// (`missing` bytes of them, read as zeros): counted, and followed until a
/// later event at the address or the entry's release ([`NOT_THERE`]), so
/// the report says how long such zeros were shown. Called with the
/// registry's lock held.
#[cfg(feature = "diagnostics")]
fn not_there(
    r: &Registry,
    entry: (u64, u64),
    shape: &Shape,
    missing: u64,
    at_drain: bool,
    frame: u64,
) {
    if missing == 0 {
        return;
    }
    add(MISSING_READS, 1);
    add(MISSING_BYTES, missing);
    let displayed: u64 = shape.runs.iter().map(|run| run.1).sum();
    let seen = format!(
        "{missing:#x} of the {displayed:#x} bytes of its shown levels not there at its {} read",
        if at_drain { "drain's" } else { "event's" },
    );
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 16 {
        tracing::warn!(
            entry = %described(r, entry.0, frame),
            seen = %seen,
            "texture events: the levels an entry shows were not all there at its read (zeros shown until a later \
             event at its address or its release; followed)"
        );
    }
    follow(NOT_THERE, entry, None, frame, seen);
}

/// The first title level of `shape` from which every level's
/// bytes at `address` are there now (by 64 KiB block,
/// `crate::texture::mapped_bytes`), the levels from `l` on being the pieces
/// [`runs`] gives for `l` (the smaller levels first in each slice). Where
/// the layout's slices are not the title's (3D, thick), all or nothing.
/// `NONE_THERE`: not even the smallest level.
fn complete_from(address: u64, shape: &Shape) -> u32 {
    let there = |pieces: &[(u64, u64)]| {
        pieces.iter().all(|&(location, length)| {
            crate::texture::mapped_bytes((address + location) as *const u8, length as usize)
                >= length
        })
    };
    (shape.held..shape.layout.desc.mips.max(shape.held + 1))
        .find(|&level| match runs(&shape.layout, level) {
            Some(pieces) => there(&pieces),
            None => level == shape.held && there(&shape.runs),
        })
        .unwrap_or(NONE_THERE)
}

/// `VELO_FILLED_LEVELS` (on; `=0` or `=off` disables it): a placed texture
/// whose read found pages of its finer levels not yet committed (zeros, black)
/// is shown from the first level whose bytes were all there ([`find`],
/// [`shown_from`]); its slots are remade when that level changes
/// ([`filled_read`]), and its memory is re-checked every [`WATCH_FRAMES`]
/// frames until all levels are there ([`filled_watch`]).
fn filled_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !matches!(
            std::env::var("VELO_FILLED_LEVELS")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0") | Some("off") | Some("OFF") | Some("false") | Some("FALSE")
        );
        tracing::info!(
            on,
            "textures: views start at the first level whose bytes are there (VELO_FILLED_LEVELS)"
        );
        on
    })
}

fn shown_from(retained: u32, present: u32, finish: u32) -> u32 {
    if filled_on() {
        shown_from_levels(retained, present, finish)
    } else {
        retained
    }
}

fn shown_from_levels(retained: u32, present: u32, finish: u32) -> u32 {
    if present > retained && present < finish {
        present
    } else {
        retained
    }
}

/// A texture's first level with all bytes there at its last read
/// ([`Hosted`]'s `present`): no read of it went into a copy yet.
pub(crate) const NEVER_READ: u32 = u32::MAX;
/// Its last read found not even the smallest level's bytes all there.
pub(crate) const NONE_THERE: u32 = u32::MAX - 1;

const WATCH_FRAMES: u64 = 8;
const WATCH_MOST_MIN: usize = 256;
const WATCH_MOST_MAX: usize = 1024;
/// Per-scan CPU budget on the drain path so a large incomplete backlog cannot stall a submit.
const WATCH_BUDGET_US: u64 = 500;

struct LackingWatch {
    /// Incomplete placed textures keyed by guest address -> frame first seen incomplete.
    entries: BTreeMap<u64, u64>,
    /// Last guest address visited by `filled_watch` (persistent rotating cursor).
    cursor: Option<u64>,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct ScanCommit {
    incomplete_total: u64,
    lat_sum: u64,
    lat_count: u64,
    lat_max: u64,
}

impl LackingWatch {
    const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            cursor: None,
        }
    }

    fn insert(&mut self, address: u64, frame: u64) -> usize {
        self.entries.entry(address).or_insert(frame);
        self.entries.len()
    }

    /// Removes a newly-complete entry and returns `(request_to_visible_frames, remaining_len)`.
    fn complete(&mut self, address: u64, frame: u64) -> Option<(u64, usize)> {
        let first = self.entries.remove(&address)?;
        if self.entries.is_empty() {
            self.cursor = None;
        }
        Some((frame.saturating_sub(first), self.entries.len()))
    }

    /// Returns up to `max_items` `(address, wrapped)` pairs starting strictly after `self.cursor`
    /// and wrapping cleanly to the beginning of the sorted map.
    fn take_batch(&self, maximum_items: usize) -> Vec<(u64, bool)> {
        if self.entries.is_empty() || maximum_items == 0 {
            return Vec::new();
        }
        let expected = maximum_items.min(self.entries.len());
        let mut output = Vec::with_capacity(expected);
        match self.cursor {
            Some(latest) => {
                for (&address, _) in self
                    .entries
                    .range((Bound::Excluded(latest), Bound::Unbounded))
                    .take(expected)
                {
                    output.push((address, false));
                }
                if output.len() < expected {
                    let rem = expected - output.len();
                    for (&address, _) in self
                        .entries
                        .range((Bound::Unbounded, Bound::Included(latest)))
                        .take(rem)
                    {
                        output.push((address, true));
                    }
                }
            }
            None => {
                for (&address, _) in self.entries.iter().take(expected) {
                    output.push((address, false));
                }
            }
        }
        output
    }

    /// Commits scan progress: advances cursor strictly to the last processed entry (preserving
    /// unscanned entries if budget cut the scan short), removes completed and gone entries, and
    /// computes `request_to_visible_frames` latency for completed entries.
    fn commit_scan(
        &mut self,
        last_processed: Option<u64>,
        done_promoted: &[u64],
        done_gone: &[u64],
        frame: u64,
    ) -> ScanCommit {
        for address in done_gone {
            self.entries.remove(address);
        }
        let (mut lat_sum, mut lat_count, mut lat_maximum) = (0u64, 0u64, 0u64);
        for address in done_promoted {
            if let Some(first) = self.entries.remove(address) {
                let age = frame.saturating_sub(first);
                lat_sum = lat_sum.saturating_add(age);
                lat_count += 1;
                lat_maximum = lat_maximum.max(age);
            }
        }
        if self.entries.is_empty() {
            self.cursor = None;
        } else if let Some(latest) = last_processed {
            self.cursor = Some(latest);
        }
        ScanCommit {
            incomplete_total: self.entries.len() as u64,
            lat_sum,
            lat_count,
            lat_max: lat_maximum,
        }
    }
}

/// Scales the per-scan batch cleanly above 512 incomplete entries while keeping bounded work.
#[inline]
fn adaptive_batch_size(incomplete_total: usize) -> usize {
    if incomplete_total == 0 {
        0
    } else if incomplete_total <= 512 {
        incomplete_total.min(WATCH_MOST_MIN)
    } else {
        (incomplete_total / 2).clamp(WATCH_MOST_MIN, WATCH_MOST_MAX)
    }
}

static LACKING: Mutex<LackingWatch> = Mutex::new(LackingWatch::new());
static FILLED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Rotating pop-in watch telemetry:
/// `[incomplete_total, revisited, promoted, cursor_wraps, req_to_vis_sum, req_to_vis_count, req_to_vis_max]`.
static WATCH_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn lacking() -> MutexGuard<'static, LackingWatch> {
    LACKING.lock().unwrap_or_else(|error| error.into_inner())
}

#[inline]
fn record_visible_latency(age_frames: u64) {
    WATCH_STATS[4].fetch_add(age_frames, Relaxed);
    WATCH_STATS[5].fetch_add(1, Relaxed);
    WATCH_STATS[6].fetch_max(age_frames, Relaxed);
}

/// Pop-in watch & upload backpressure telemetry for `driving_line`:
/// `[incomplete_total, revisited, promoted, cursor_wraps, req_to_vis_sum, req_to_vis_count, req_to_vis_max, bound_hits, deferred_uploads]`.
pub(crate) fn filled_watch_counts() -> [u64; 9] {
    [
        WATCH_STATS[0].load(Relaxed),
        WATCH_STATS[1].load(Relaxed),
        WATCH_STATS[2].load(Relaxed),
        WATCH_STATS[3].load(Relaxed),
        WATCH_STATS[4].load(Relaxed),
        WATCH_STATS[5].load(Relaxed),
        WATCH_STATS[6].load(Relaxed),
        BOUND_HITS.load(Relaxed),
        DEFERRED_UPLOADS.load(Relaxed),
    ]
}

fn filled_read(late: &Late, earlier: u32) {
    let (held, finish) = (late.shape.held, late.shape.base + late.shape.levels);
    let now = late.hosted.present.load(Relaxed);
    let frame = frame::current();
    if now != held {
        let total = lacking().insert(late.address, frame) as u64;
        WATCH_STATS[0].store(total, Relaxed);
        let n = FILLED[0].fetch_add(1, Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(
                reads = n,
                remade = FILLED[1].load(Relaxed),
                read_again = FILLED[2].load(Relaxed),
                incomplete_total = total,
                address = format_args!("{:#x}", late.address),
                held,
                first_with_bytes = now,
                "textures: a read found levels without bytes; its views start at the first level with bytes (VELO_FILLED_LEVELS; said at powers of two)"
            );
        }
    } else if WATCH_STATS[0].load(Relaxed) > 0
        && let Some((age, total)) = lacking().complete(late.address, frame)
    {
        WATCH_STATS[0].store(total as u64, Relaxed);
        record_visible_latency(age);
    }
    if shown_from_levels(held, earlier, finish) == shown_from_levels(held, now, finish) {
        return;
    }
    let slots = slots_showing(late.address);
    crate::descriptor::stage::placed_mip_changed(late.address);
    FILLED[1].fetch_add(slots.len() as u64, Relaxed);
    with_queue(|q| q.remakes.extend(slots));
}

fn filled_watch() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let frame = frame::current();
    let latest = LAST.load(Relaxed);
    if frame < latest + WATCH_FRAMES
        || LAST
            .compare_exchange(latest, frame, Relaxed, Relaxed)
            .is_err()
    {
        return;
    }
    let addresses = {
        let lacking_result = lacking();
        let total = lacking_result.entries.len();
        WATCH_STATS[0].store(total as u64, Relaxed);
        if total == 0 {
            return;
        }
        lacking_result.take_batch(adaptive_batch_size(total))
    };
    if addresses.is_empty() {
        return;
    }
    let began = Instant::now();
    let mut done_promoted = Vec::new();
    let mut done_gone = Vec::new();
    let mut last_processed = None;
    let mut revisited = 0u64;
    let mut promoted = 0u64;
    let mut did_wrap = false;
    for (index, (address, wrapped)) in addresses.into_iter().enumerate() {
        if index > 0
            && index.is_multiple_of(16)
            && began.elapsed().as_micros() as u64 >= WATCH_BUDGET_US
        {
            break;
        }
        last_processed = Some(address);
        did_wrap |= wrapped;
        revisited += 1;
        let Some((shape, hosted)) = with_registry(|r| {
            r.entries
                .get(&address)
                .map(|record| (record.shape.clone(), record.hosted.clone()))
        }) else {
            done_gone.push(address);
            continue;
        };
        let present = hosted.present.load(Relaxed);
        if present == shape.held {
            done_promoted.push(address);
            continue;
        }
        if present == NEVER_READ || hosted.queued.load(Relaxed) > 0 {
            continue;
        }
        if complete_from(address, &shape) >= present {
            continue;
        }
        let _one = EVENT.lock().unwrap_or_else(|error| error.into_inner());
        with_registry(|r| {
            if !r
                .entries
                .get(&address)
                .is_some_and(|record| Arc::ptr_eq(&record.hosted, &hosted))
            {
                return;
            }
            FILLED[2].fetch_add(1, Relaxed);
            promoted += 1;
            hosted.queued.fetch_add(1, Relaxed);
            let late = Late::new(hosted.clone(), shape.clone(), address);
            if with_queue(|q| q.push_upload(late.clone(), frame, false)) {
                send_late(&late);
            }
        });
        // After queueing an upload (heavier path), check budget right away.
        if began.elapsed().as_micros() as u64 >= WATCH_BUDGET_US {
            break;
        }
    }
    if revisited > 0 {
        WATCH_STATS[1].fetch_add(revisited, Relaxed);
    }
    if promoted > 0 {
        WATCH_STATS[2].fetch_add(promoted, Relaxed);
    }
    if did_wrap {
        WATCH_STATS[3].fetch_add(1, Relaxed);
    }
    let commit = lacking().commit_scan(last_processed, &done_promoted, &done_gone, frame);
    WATCH_STATS[0].store(commit.incomplete_total, Relaxed);
    if commit.lat_count > 0 {
        WATCH_STATS[4].fetch_add(commit.lat_sum, Relaxed);
        WATCH_STATS[5].fetch_add(commit.lat_count, Relaxed);
        WATCH_STATS[6].fetch_max(commit.lat_max, Relaxed);
    }
}

/// Diagnostics, `crate::draw` `readable`: a stage binds `view` (a placed
/// view of the registry's): its levels against those its host texture has
/// bytes of (`crate::texlevels`).
#[cfg(feature = "diagnostics")]
fn drawn(resource_view: &View, record: &Entry) {
    let View::Placed(_, _, descriptor) = resource_view else {
        return;
    };
    let mips = record.shape.layout.desc.mips;
    let first = resource::first_mip(descriptor.as_slice());
    let finish = if descriptor[5] == u32::MAX {
        mips
    } else {
        first.saturating_add(descriptor[5]).min(mips)
    };
    let retained = record.shape.held;
    let displayed = first.max(retained);
    let present = record.hosted.present.load(Relaxed);
    let category = if present == crate::texlevels::NEVER_READ {
        if record.hosted.ready() {
            crate::texlevels::NEVER
        } else {
            crate::texlevels::NOT_DRAINED
        }
    } else if present > displayed {
        crate::texlevels::MISSING
    } else if record.hosted.ready() {
        crate::texlevels::FULL
    } else {
        crate::texlevels::NOT_DRAINED
    };
    let texture = || {
        let (width, height, slices, levels, format) =
            crate::resource::ResourceDesc::brief_of(&record.key);
        crate::texlevels::Tex {
            address: address(descriptor),
            bytes: record.shape.len,
            width,
            height,
            slices,
            mips: levels,
            format,
            registry: true,
        }
    };
    crate::texlevels::bound(
        category,
        first < retained,
        texture,
        (first, finish),
        retained,
        present,
    );
}

/// Diagnostics, `crate::draw` `readable`: a stage binds a view of the
/// texture object `resource`: of a host copy the title's events feed,
/// whether pages were not there at its last fill (`crate::texlevels`). A
/// use of one no statement fed is counted by `crate::texture::used`.
#[cfg(feature = "diagnostics")]
pub(crate) fn drawn_object(resource: This) {
    if resource.is_null() || !resource::evented(resource) {
        return;
    }
    let Some((memory, descriptor)) = resource::texture_memory(resource) else {
        return;
    };
    let missing = with_objects(|o| {
        o.seen
            .get(&(resource as usize))
            .map_or(0, |value| value.missing)
    });
    let category = match resource::host_copy_fed(resource) {
        Some(true) if missing > 0 => crate::texlevels::OBJ_MISSING,
        Some(true) => crate::texlevels::OBJ_FED,
        _ => return,
    };
    let (width, height, slices, mips, format) = descriptor.brief();
    let texture = || crate::texlevels::Tex {
        address: memory as u64,
        bytes: resource::texture_layout(&descriptor)
            .and_then(|value| value.planes.first().map(|plane| plane.layout.size))
            .unwrap_or(0),
        width,
        height,
        slices,
        mips,
        format,
        registry: false,
    };
    crate::texlevels::bound(category, false, texture, (0, mips), 0, 0);
}

/// Device method 0x230 wrote `view` (a texture view the registry takes,
/// [`takes`]): the levels it shows go up, into the host texture made for
/// them or into the entry's own. Called before the record is written, so a
/// copy of the record finds the entry.
pub(crate) fn placed(resource_view: &View) {
    let View::Placed(false, resource, descriptor) = resource_view else {
        return;
    };
    // (Thousands a second while the title streams: the profile's long
    // frames are runs of these.)
    let _zone = velo_tracy::zone!("texture events: a view placed");
    let _one = EVENT.lock().unwrap_or_else(|error| error.into_inner());
    #[cfg(feature = "diagnostics")]
    let began = Instant::now();
    let address = address(descriptor);
    // A mip slot's texture object before its first levels: no memory
    // (`tex_mip_slot_texture_create_unplaced` 0x14501F1A0 views GPU
    // address 0, with 15 levels and 4095 slices, unclamped). The title
    // reads it only after the swap-in gave it a handle and wrote the view
    // again; until then its slot is null.
    if address == 0 {
        add(NO_MEMORY, 1);
        return;
    }
    // (A handle's views are `crate::mips::view`'s.)
    if crate::mips::is_handle(address) {
        return;
    }
    // A loaded texture of a resource's chunks is at a handle: a view in a
    // resource's chunk is counted (`crate::mips::arena_texture`, must be 0),
    // and served as before.
    if pager::in_arena(address as usize, 1) {
        crate::mips::arena_texture(address, true, resource);
    }
    let lookup_key = resource::placed_desc_key(resource);
    let first = resource::first_mip(descriptor.as_slice());
    let serial = SERIAL.fetch_add(1, Relaxed);
    let Some(shape) = shape(&lookup_key, first, false) else {
        add(NO_LAYOUT, 1);
        with_registry(|r| r.unplace(address));
        told(address);
        return;
    };
    let (category, refill, others) = with_registry(|r| {
        let located = match r.entries.get(&address) {
            Some(record) if record.key == lookup_key && record.first == first => {
                (AGAIN, Some(record.hosted.clone()))
            }
            Some(record) if record.key == lookup_key => (LEVELS, None),
            Some(_) => (OTHER, None),
            None => (NEW, None),
        };
        // Other entries this event's range meets, with their events.
        let others: Vec<(u64, u64)> = r
            .meeting(address, address + shape.len.max(1))
            .into_iter()
            .filter(|&item| item != address)
            .filter_map(|item| r.entries.get(&item).map(|record| (item, record.serial)))
            .collect();
        if !others.is_empty() {
            add(OVERLAPS, 1);
        }
        (located.0, located.1, others)
    });
    add(EVENTS + category, 1);
    let refilled = refill.is_some();
    let hosted = match refill {
        Some(this_refill) => this_refill,
        // (Described here; made by the first that needs it, [`Hosted`].)
        None => match Hosted::make(&shape, category) {
            Some(h) => Arc::new(h),
            None => {
                add(REFUSED, 1);
                with_registry(|r| r.unplace(address));
                told(address);
                return;
            }
        },
    };
    if shape.footprints(&hosted.desc).is_none() {
        add(REFUSED, 1);
        with_registry(|r| r.unplace(address));
        told(address);
        return;
    }
    // (Its bytes are read after this call: `Late`.)
    let digest = None;
    let frame = frame::current();
    #[cfg(feature = "diagnostics")]
    let chain = if check_on() {
        crate::writers::title_chain()
    } else {
        Default::default()
    };
    with_registry(|r| {
        if !refilled {
            hosted.enter();
            r.max_size = r.max_size.max(shape.size as u64);
            let replaced = r.entries.insert(
                address,
                Entry {
                    key: lookup_key,
                    first,
                    serial,
                    kind: category,
                    shape: shape.clone(),
                    hosted: hosted.clone(),
                    hash: digest,
                    frame,
                    #[cfg(feature = "diagnostics")]
                    chain,
                },
            );
            if let Some(previous) = replaced {
                previous.hosted.leave();
            }
            told(address);
        } else if let Some(record) = r.entries.get_mut(&address)
            && Arc::ptr_eq(&record.hosted, &hosted)
        {
            (record.hash, record.frame, record.serial, record.kind) =
                (digest, frame, serial, category);
            #[cfg(feature = "diagnostics")]
            {
                record.chain = chain;
            }
        }
        // Each overlap is followed until one of the two entries has a later
        // event or leaves; so are shown levels not there at the read.
        #[cfg(feature = "diagnostics")]
        {
            for &another in &others {
                follow(
                    OVERLAP,
                    another,
                    Some((address, serial)),
                    frame,
                    String::new(),
                );
            }
        }
        // Under the registry's lock: the queue's order is the registry's.
        hosted.queued.fetch_add(1, Relaxed);
        let late = Late::new(hosted, shape, address);
        if with_queue(|q| q.push_upload(late.clone(), frame, false)) {
            let _zone = velo_tracy::zone!("texture events: the placement handed to the reader");
            send_late(&late);
        }
    });
    #[cfg(not(feature = "diagnostics"))]
    let _ = others;
    #[cfg(feature = "diagnostics")]
    add(EVENT_US, began.elapsed().as_micros() as u64);
}

/// The record of an event, of key `key` (as `crate::descriptor::host`
/// `HostHeap::mirror` reads it), is about to be written at `handle`: the
/// title's own slot of the texture ([`hold`]). Noted with the record
/// written under the lock every making holds over its read of the record
/// and its judgement (`crate::descriptor` `event_record`), so a making
/// that reads the record finds it noted, and one that reads the record
/// before finds the note before.
pub(crate) fn slot_writing(raw_handle: u64, lookup_key: u64) {
    with_registry(|r| r.written.insert(raw_handle, lookup_key));
}

/// The record of an event was written at `handle` ([`slot_writing`]): its
/// slot is made at the next drain, after the event's copy.
pub(crate) fn slot_written(raw_handle: u64) {
    with_queue(|q| q.mirrors.push(raw_handle));
}

#[cfg(test)]
pub(crate) fn take_test_mirror(raw_handle: u64) -> bool {
    with_registry(|r| r.written.remove(&raw_handle));
    with_queue(|q| {
        let earlier = q.mirrors.len();
        q.mirrors.retain(|&mirror| mirror != raw_handle);
        q.mirrors.len() != earlier
    })
}

/// A placed texture view the registry leaves at its 0x230 call, because a
/// texture object lies at its address (counted).
pub(crate) fn left(resource_view: &View) {
    if let View::Placed(false, resource, descriptor) = resource_view
        && resource[0] != BUFFER
    {
        match resource::object_at(address(descriptor)) {
            Some(ObjectAt::HostWritten) => add(LEFT_HOST_WRITTEN, 1),
            Some(ObjectAt::Created) => add(LEFT_CREATED, 1),
            None => {}
        }
    }
}

/// The entry at `address` is another's, or none, from now on: a staged view
/// of it (`crate::descriptor::stage`) is made again at its next use.
fn told(address: u64) {
    if crate::mips::is_handle(address) {
        crate::descriptor::stage::mips_changed(&[address]);
    } else {
        crate::descriptor::stage::placed_texture_changed(address);
    }
}

/// Why [`lookup`] found no host texture for a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    /// No entry at the view's address.
    NoEntry,
    /// An entry of another description (or a view that is not of a
    /// texture's levels).
    Other,
    /// The view names address 0: a mip slot's texture before it has memory
    /// ([`placed`]).
    NoMemory,
    /// The view is of a mip handle with no texture yet: its creation view,
    /// written before its reads (`crate::mips`).
    Creation,
}

/// Diagnostics, since the last line: copies drained by the frames from
/// their event (0, 1, 2, 3-4, 5-8, more), of an entry's first copy and of
/// a later one; the most frames; stage binds' picks of a registry texture
/// with a copy queued and not drained (its first, a later one), and picks
/// in all.
#[cfg(feature = "diagnostics")]
static WAITS: [[AtomicU64; 6]; 2] = [const { [const { AtomicU64::new(0) }; 6] }; 2];
#[cfg(feature = "diagnostics")]
static WAIT_MOST: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static PICKS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Diagnostics: a copy drained `frames` after its event; `later`: the
/// entry had had a drain before (a refill).
#[cfg(feature = "diagnostics")]
fn waited(frames: u64, later: bool) {
    let bucket = match frames {
        0..=2 => frames as usize,
        3..=4 => 3,
        5..=8 => 4,
        _ => 5,
    };
    WAITS[usize::from(later)][bucket].fetch_add(1, Relaxed);
    WAIT_MOST.fetch_max(frames, Relaxed);
}

/// Diagnostics: a stage bind reads `view` (`crate::draw` `readable`): if
/// it is a registry texture with a copy queued and not drained, counted
/// (the copy goes ahead of the submission the bind's list is in, so the
/// draw reads it; what the count shows is how often a draw is recorded
/// between an event and its drain).
#[cfg(feature = "diagnostics")]
pub(crate) fn picked(resource_view: &View) {
    let View::Placed(false, resource, descriptor) = resource_view else {
        return;
    };
    if resource[0] == BUFFER {
        return;
    }
    let lookup_key = resource::placed_desc_key(resource);
    let Some((prepared, queued)) = with_registry(|r| {
        r.entries
            .get(&address(descriptor))
            .filter(|record| record.key == lookup_key)
            .map(|record| {
                drawn(resource_view, record);
                (record.hosted.ready(), record.hosted.queued.load(Relaxed))
            })
    }) else {
        return;
    };
    PICKS[2].fetch_add(1, Relaxed);
    if queued > 0 {
        PICKS[usize::from(prepared)].fetch_add(1, Relaxed);
    }
}

#[cfg(feature = "diagnostics")]
fn waits_report(frames: f64) {
    let w = WAITS.each_ref().map(|item| {
        item.each_ref()
            .map(|this_item| this_item.swap(0, Relaxed) as f64 / frames)
    });
    let most = WAIT_MOST.swap(0, Relaxed);
    let picks = PICKS
        .each_ref()
        .map(|item| item.swap(0, Relaxed) as f64 / frames);
    let row = |k: &[f64; 6]| {
        format!(
            "{:.1}/{:.1}/{:.1}/{:.1}/{:.1}/{:.1}",
            k[0], k[1], k[2], k[3], k[4], k[5]
        )
    };
    tracing::debug!(
        "  texture events' copies per frame by frames from the event to the drain (0/1/2/3-4/5-8/more): an entry's \
         first {}, a later one {}; the most {most} frames; stage binds' picks of a registry texture {:.1}, of them \
         with a copy queued and not drained: its first {:.1}, a later one {:.1}",
        row(&w[0]),
        row(&w[1]),
        picks[2],
        picks[0],
        picks[1],
    );
}

/// Diagnostics: whether the registry's entry for `view` (at its address,
/// of its description) has had its first copy drained; `None`: no such
/// entry. Counts nothing, unlike [`lookup`].
#[cfg(feature = "diagnostics")]
pub(crate) fn peek_ready(resource_view: &View) -> Option<bool> {
    let View::Placed(false, resource, descriptor) = resource_view else {
        return None;
    };
    let lookup_key = resource::placed_desc_key(resource);
    with_registry(|r| {
        r.entries
            .get(&address(descriptor))
            .filter(|record| record.key == lookup_key)
            .map(|record| record.hosted.ready())
    })
}

/// The host texture and view description for a record of the registry's
/// (`View::Placed`): the entry's at the view's address if it has the
/// view's description, with the view's levels moved to the host texture's
/// and clamped to the levels it holds. Else why not (counted): no entry, one
/// of another description, no memory (address 0, not counted here), a mip
/// handle with no texture yet.
pub(crate) fn lookup(resource_view: &View) -> Result<(Arc<Hosted>, [u32; 10]), Miss> {
    with_registry(|r| find(r, resource_view)).take()
}

/// What the registry has for a record ([`find`]): the texture and the view
/// words, or why none; counted when a slot or a view is made from it
/// ([`Found::take`]), not when it is only judged ([`hold`]).
pub(crate) struct Found {
    texture: Result<(Arc<Hosted>, [u32; 10]), Miss>,
    /// The count a miss adds to.
    miss: Option<usize>,
    /// The view's first level is not the entry's.
    clamped: bool,
}

impl Found {
    fn none(miss: Miss, total: Option<usize>) -> Found {
        Found {
            texture: Err(miss),
            miss: total,
            clamped: false,
        }
    }

    /// The texture and the view words, counted.
    pub(crate) fn take(self) -> Result<(Arc<Hosted>, [u32; 10]), Miss> {
        if self.clamped {
            add(CLAMPED, 1);
        }
        if let Some(total) = self.miss {
            add(total, 1);
        }
        self.texture
    }
}

/// [`lookup`], in the registry as it stands under its lock.
fn find(registry: &Registry, resource_view: &View) -> Found {
    let View::Placed(false, resource, descriptor) = resource_view else {
        return Found::none(Miss::Other, None);
    };
    let address = address(descriptor);
    find_entry(
        registry.entries.get(&address),
        address,
        resource::placed_desc_key(resource),
        descriptor,
    )
}

/// Resolve the view from the same entry that the hold decision examines.
/// A matching entry can still yield a refused view, so preserve both.
fn find_entry(
    record: Option<&Entry>,
    address: u64,
    lookup_key: [u32; 14],
    descriptor: &[u32; 16],
) -> Found {
    if address == 0 {
        return Found::none(Miss::NoMemory, None);
    }
    let e = match record {
        Some(this_record) if this_record.key == lookup_key => this_record,
        Some(_) => return Found::none(Miss::Other, Some(NO_TEXTURE_OTHER)),
        None if crate::mips::is_handle(address) => {
            return Found::none(Miss::Creation, Some(CREATION_NULL));
        }
        None => return Found::none(Miss::NoEntry, Some(NO_TEXTURE_NONE)),
    };
    let clamped = e.first != resource::first_mip(descriptor);
    let Ok(mut data_words) = <[u32; 10]>::try_from(&descriptor[..10]) else {
        return Found {
            texture: Err(Miss::Other),
            miss: None,
            clamped,
        };
    };
    let retained = shown_from(
        e.shape.held,
        e.hosted.present.load(Relaxed),
        e.shape.base + e.shape.levels,
    );
    // (A view with no levels, multisampled, is left as it was where it held all.)
    if retained > 0
        && !from_level(&mut data_words, e.shape.base, retained, e.shape.levels)
        && e.shape.held > 0
    {
        return Found {
            texture: Err(Miss::Other),
            miss: Some(NO_TEXTURE_OTHER),
            clamped,
        };
    }
    #[cfg(test)]
    TEST_RESOLVED_MIP.with(|level| {
        if let Some(level) = level.get() {
            level.set(Some(data_words[4]));
        }
    });
    Found {
        texture: Ok((e.hosted.clone(), data_words)),
        miss: None,
        clamped,
    }
}

/// Moves a texture view's levels (description words) to a host texture
/// whose level 0 is the title's level `base`, which has `levels` levels and
/// was filled from title level `held` on: the most detailed level and the
/// level count, clamped to the levels filled, and the minimum level clamp.
/// False for a view that is not of a texture.
fn from_level(w: &mut [u32; 10], base: u32, retained: u32, levels: u32) -> bool {
    // Where the minimum level clamp is, by view dimension (1D, 1D array,
    // 2D, 2D array, 3D, cube, cube array); the most detailed level and the
    // level count are words 4 and 5 in all of them.
    let clamp_at = match w[1] {
        2 | 8 | 9 => 6,
        3 | 10 => 8,
        4 => 7,
        5 => 9,
        _ => return false,
    };
    let levels = levels.max(1);
    let (first, total) = (w[4], w[5]);
    let host_first = first.max(retained).saturating_sub(base).min(levels - 1);
    w[5] = if total == u32::MAX {
        u32::MAX
    } else {
        first
            .saturating_add(total)
            .saturating_sub(base)
            .saturating_sub(host_first)
            .clamp(1, levels - host_first)
    };
    w[4] = host_first;
    let clamp = f32::from_bits(w[clamp_at]);
    w[clamp_at] = (clamp - base as f32).max(0.0).to_bits();
    true
}

/// The title slot at `handle`, noted by [`hold`] as showing the texture it
/// judged, was not made of it (the host had no memory for it, or the view
/// does not fit it): it reads null and shows no texture of the registry.
pub(crate) fn unshown(raw_handle: u64) {
    with_registry(|r| r.forget_slot(raw_handle));
}

/// The title slot at `handle` shows no texture of the registry any more.
pub(crate) fn not_shown(raw_handle: u64) {
    with_registry(|r| r.forget_slot(raw_handle));
    not_held(raw_handle);
}

/// The record at `handle` names a view that is not the registry's, or none:
/// a hold of the slot for a registry texture is over.
pub(crate) fn not_held(raw_handle: u64) {
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&raw_handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_OTHER_VIEW);
    }
}

/// The view a title slot's host slot was made from, when it shows a
/// texture of the registry: the view's address, its resource description
/// key and its view description words.
struct Shown {
    address: u64,
    key: [u32; 14],
    view: [u32; 10],
    /// Actual SRV words after applying the entry's base, present levels
    /// and minimum LOD clamp. These can change without a new record.
    resolved: [u32; 10],
}

/// What a slot showed when its host slot is to be made from a record of the
/// registry ([`hold`]): the texture it is to show (a refill, or a copy of a
/// record of the same entry); nothing of the registry (never made, made
/// null, a creation view's null, a view that is not the registry's); a
/// texture of the registry, but the record is not the slot's own (copied
/// into it) and does not name the mip handle the slot shows; another texture (another dimension, format, slices or
/// description); the same texture at the same address (at other levels: an
/// in-place swap or drop; at the same levels: dropped and loaded again, or
/// released and placed again, since the slot was made), at another address
/// (a fresh range).
const SHOWED_SAME: usize = 0;
const SHOWED_NOTHING: usize = 1;
const SHOWED_COPIED: usize = 2;
const SHOWED_OTHER: usize = 3;
const SHOWED_IN_PLACE: usize = 4;
const SHOWED_MOVED: usize = 5;
#[cfg(feature = "diagnostics")]
const SHOWED: usize = 6;

/// Why a hold ended without its flip: the slot shows nothing of the
/// registry now (made null since; made from its record at once); its record is copied or of
/// another texture now; its record names a view that is not the registry's,
/// or none; the texture it waited for left the registry; its record names
/// again the view the slot shows (written back); the drain's making of a due
/// slot found it still held (no shader-visible heap at the handle: none of
/// the others, so 0).
const GAVE_UP_NOTHING: usize = 0;
const GAVE_UP_OTHER: usize = 1;
const GAVE_UP_OTHER_VIEW: usize = 2;
const GAVE_UP_NO_TEXTURE: usize = 3;
const GAVE_UP_REVERTED: usize = 4;
const GAVE_UP_NOT_MADE: usize = 5;

/// A title slot whose host slot keeps showing the texture it showed
/// ([`hold`]).
struct Held {
    /// The record it is held from (the key `crate::descriptor::host`'s
    /// `made` has for it) and the texture that record shows.
    key: u64,
    hosted: Arc<Hosted>,
    /// Submissions started and the frame when the hold began.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    started: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    /// The drain is making it now ([`due`]).
    due: bool,
    /// It showed nothing when the hold began: its making once the copy
    /// runs first is its flip, as the others' is.
    nothing: bool,
}

impl Held {
    /// Counted as a flip.
    fn flipped(&self) {
        add(FLIPS, 1);
        #[cfg(feature = "diagnostics")]
        {
            let subs = crate::host::started().saturating_sub(self.started);
            let frames = frame::current().saturating_sub(self.frame);
            add(HELD_SUBMISSIONS, subs);
            add(HELD_FRAMES, frames);
            HELD_MOST[0].fetch_max(subs, Relaxed);
            HELD_MOST[1].fetch_max(frames, Relaxed);
        }
    }

    fn given_up(&self, reason: usize) {
        add(GIVEN_UP + reason, 1);
    }
}

static HELD: Mutex<BTreeMap<u64, Held>> = Mutex::new(BTreeMap::new());
/// How many [`HELD`] has: with none, a making does not take its lock.
static HOLDING: AtomicU64 = AtomicU64::new(0);
/// Diagnostics, since the last line: the most submissions and frames a
/// slot was held for.
#[cfg(feature = "diagnostics")]
static HELD_MOST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn held() -> MutexGuard<'static, BTreeMap<u64, Held>> {
    HELD.lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) enum HoldFor {
    Draw,
    Write,
    Drain {
        same_key: bool,
        force_level_refresh: bool,
    },
}

/// What [`hold`] decided for a making of a registry record.
pub(crate) enum Hold {
    /// The published descriptor is current. Leave both made keys intact.
    Unchanged,
    /// The slot keeps showing what it shows.
    Keep,
    /// The slot is made from the record now, of what the registry had for
    /// it when that was decided ([`Found`]); with a texture of the registry
    /// to show, counted once it is made ([`slot_made`]).
    Make(Option<Making>, Found),
}

/// A making [`hold`] let through: what the slot showed (`SHOWED_SAME` and
/// the others), and whether a list that may run before the new texture's
/// copy was unfinished then (`early`; `Some(true)`: the copy was not sent
/// and nothing was running on the card, so no list could read the slot
/// before it).
#[derive(Clone, Copy)]
pub(crate) struct Making {
    class: usize,
    early: Option<bool>,
    /// Diagnostics (`crate::texlevels::exposed`): the slot's handle; the
    /// first submission whose lists the new texture's copy goes ahead of;
    /// for "another texture", whether the slot's old view is the new one
    /// but for its address, and its old texture still in the registry; for
    /// "nothing", what the slot was made from before; the new view's
    /// address, first level and description, and the address the slot
    /// showed.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    diag: MakingSeen,
}

#[cfg(not(feature = "diagnostics"))]
type MakingSeen = ();
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct MakingSeen {
    handle: u64,
    before_sub: u64,
    moved: Option<bool>,
    before: u8,
    address: u64,
    first: u32,
    key: [u32; 14],
    old_address: Option<u64>,
}

/// Whether a write that shows `new` in a slot now comes before every list
/// that can read the slot is ordered after its copy: `None` if not; else
/// whether nothing runs on the card (the copy not sent yet, every
/// submission started has finished).
fn exposure(hosted: &Hosted) -> Option<bool> {
    (!hosted.copied_before_any_reader()).then(|| crate::host::finished() >= crate::host::started())
}

/// Counts a write that came while a list could run before the copy (a
/// making or a hold begun), apart when nothing ran.
fn exposed(class: usize, early: Option<bool>) {
    match early {
        Some(false) => add(EXPOSED + class, 1),
        Some(true) => add(IDLE + class, 1),
        None => {}
    }
}

/// A making [`hold`] let through made the slot from a texture of the
/// registry (`crate::descriptor::host` `HostHeap::mirror`): counted, once.
pub(crate) fn slot_made(making: Making) {
    add(SLOT_MADE + making.class, 1);
    exposed(making.class, making.early);
    #[cfg(feature = "diagnostics")]
    if making.early == Some(false) && making.class != SHOWED_SAME {
        let this_diagnostics = making.diag;
        let in_flight =
            crate::texlevels::in_flight(this_diagnostics.handle, this_diagnostics.before_sub);
        let name = || {
            let (width, height, slices, mips, format) =
                crate::resource::ResourceDesc::brief_of(&this_diagnostics.key);
            format!(
                "{:#x} first level {} of {width}x{height}x{slices} format {format} levels {mips}; the slot showed {}",
                this_diagnostics.address,
                this_diagnostics.first,
                this_diagnostics.old_address.map_or(
                    "nothing of the registry".to_owned(),
                    |this_old_address| format!("a texture at {this_old_address:#x}")
                ),
            )
        };
        crate::texlevels::exposed(
            making.class,
            false,
            this_diagnostics.moved,
            this_diagnostics.before,
            in_flight,
            name,
        );
    }
}

/// Diagnostics: the first submission whose lists `new`'s copy goes ahead
/// of: its drain's, or the next one if it has not been drained.
#[cfg(feature = "diagnostics")]
fn copy_before(hosted: &Hosted) -> u64 {
    match hosted.sent.load(Relaxed) {
        0 => crate::host::started() + 1,
        dispatched => dispatched,
    }
}

/// Whether a slot's view `old` (its resource description key and view
/// words) is `new` but for its address: the same description and view
/// (dimension, format, slices, first level). A fresh range's swap-in names
/// the texture so: a fresh -> fresh load's swap-in view the previous level
/// count over the new range, a fresh -> in-place load's at the new base, a
/// drop to fresh's the submit view's levels over the new range; the old
/// memory stays mapped until the release view two frames on.
/// At the same address it is the view the slot shows, written again
/// for a host texture made since: a drop and a load back to the levels
/// shown, both before the slot was made from the drop's record (the title
/// swaps one texture twice in a frame), or before the drop's
/// hold ended.
fn same_but_place(
    old_key: &[u32; 14],
    previous: &[u32; 10],
    new_key: &[u32; 14],
    new: &[u32; 16],
) -> bool {
    // The dimensions [`same_texture`] takes: 2D, 2D array, 3D, cube, cube
    // array.
    old_key == new_key
        && previous[0] == new[0]
        && previous[1] == new[1]
        && matches!(new[1], 4 | 5 | 8 | 9 | 10)
        && (!matches!(new[1], 5 | 10) || (previous[6], previous[7]) == (new[6], new[7]))
        && resource::first_mip(previous) == resource::first_mip(new)
}

/// Whether the host slot of the title slot at `handle`, about to be made
/// from the record `key` naming `view` (a record of the registry's,
/// [`takes`]), keeps showing what it shows instead (`crate::descriptor::
/// host` `HostHeap::mirror`, every path that makes a slot: the drain's,
/// a bind's (`for_draw`), a copy's).
///
/// The host writes a slot from the CPU, and the root signatures declare
/// their tables' descriptors volatile: a list reads the slot when it runs.
/// A list of a submission sent before the copy into the new texture can run
/// after the write and before the copy: it would read the new texture
/// unfilled and in the copy state. Such a write waits while the slot shows
/// the same texture at other levels, or at the same levels at another
/// address or in a host texture made since (the title's own slot rewritten
/// by a mip swap-in or drop, a fresh range's swap-in, a drop and a load
/// back, [`same_but_place`]), which every list can read:
/// the slot is held on it
/// until the new texture's copy is on the queue and every submission sent
/// before it has finished ([`Hosted`]'s `sent`); then the drain makes it
/// ([`due`]). A slot that showed nothing is held as it is in the same way:
/// the title's lists sent before the write do not bind it, but a program
/// that picks its textures by index reads whatever slot its data names, and
/// no list's binds show which. The new texture is a piece of a heap that
/// stays (`crate::texheap`) and holds what the texture before it held, so
/// read before its copy it shows that texture's texels: seen by the user as
/// textures flashing garbage where they load in, in a driven run with
/// nothing kept and the heaps not growing (`crate::cardmem`), 1.8 such
/// makings a frame, and not with them held. A slot that showed another
/// texture, or a record copied into it, is made at once, as the console's
/// write is: a slot of another texture is the title's to reuse once no list
/// reads it, and every list sent after the write is ordered after the copy.
///
/// A record at the mip handle the slot shows (`crate::mips`) is not such a
/// write, whoever wrote it: a handle names one texture, so the slot shows
/// that texture at another residency, and it is held as the title's own
/// slot is. The layer makes every slot showing a handle again when the
/// handle's texture is exchanged (`Host::mips_send`), the copied entries of
/// the title's tables among them (`crate::descriptor` `copy_simple`), from
/// records the title did not write then: lists sent before read those slots,
/// and made at once they read the new texture before the copy of the levels
/// it keeps.
///
/// What a slot shows includes a texture whose memory the title released
/// since ([`linger`]): the console's slot names that memory until this
/// write. A record with no texture yet (a creation view's) leaves such a
/// slot as it is. A slot the title freed since shows nothing
/// ([`slot_freed`]): the record written there next is another view's, and
/// is made as from nothing. (Until the title's pool has the slot back its
/// host slot keeps what it showed at the free: [`freed_held`], asked before
/// this.)
///
/// The slot is made of the texture judged here ([`Hold::Make`]'s
/// [`Found`]), read under the same lock: a mip handle's texture is
/// exchanged by a storage worker (`crate::mips` `complete`) or made the
/// entry by a drain ([`handle_sent`]), and a second reading after the
/// decision could find the next one with no hold. A mip handle's texture
/// that no drain has sent waits behind its entry and is not found here
/// ([`handle_shows`]).
///
/// A slot made is noted under that texture in the same step (by handle and
/// by address, [`Registry`]'s `by_handle`), or as showing nothing of the
/// registry when there is none. So a change of the registry comes either
/// before the judgement, which sees it, or after the note, and finds the
/// slot: an exchange of a mip handle's texture ([`handle_shows`],
/// [`handle_sent`]) makes it again ([`slots_showing`]), and a release lets
/// it linger on the texture ([`release`]), both under the lock over the
/// made keys (`crate::descriptor::host` `HostHeap::remake`,
/// `HostHeap::unmake_shown`), which the making holds until the slot is
/// written. A making that finds the texture cannot be shown takes the note
/// back ([`unshown`]).
#[inline(never)]
pub(crate) fn hold(
    raw_handle: u64,
    lookup_key: u64,
    resource_view: &View,
    reason: HoldFor,
) -> Hold {
    let View::Placed(false, resource, descriptor) = resource_view else {
        return Hold::Make(None, Found::none(Miss::Other, None));
    };
    let for_draw = matches!(reason, HoldFor::Draw);
    let mut may_skip = matches!(
        reason,
        HoldFor::Drain {
            same_key: true,
            force_level_refresh: false
        }
    );
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().get(&raw_handle)
    {
        if h.key == lookup_key && !h.due {
            if for_draw {
                add(HELD_BINDS, 1);
            }
            return Hold::Keep;
        }
        may_skip = false;
    }
    let address = address(descriptor);
    let new_key = resource::placed_desc_key(resource);
    let Some((texture, located)) = with_registry(|r| {
        // What the slot is made of if it is made: read under the lock the
        // decision is taken under.
        let record = r.entries.get(&address);
        let texture = find_entry(record, address, new_key, descriptor);
        // What the slot shows: a texture of the registry, or one whose
        // memory the title released since (`released`), which the slot
        // shows until it is made again or its lists have finished.
        let (showing, released) = match r.by_handle.get(&raw_handle) {
            Some(s) => (
                r.by_address
                    .get(&s.address)
                    .and_then(|value| value.iter().find(|(h, _)| *h == raw_handle))
                    .map(|(_, previous)| (s, previous)),
                false,
            ),
            None => (
                r.lingering
                    .get(&raw_handle)
                    .map(|(s, previous)| (s, previous)),
                true,
            ),
        };
        let waiting_only = record.is_none();
        let option = record.or_else(|| {
            r.waiting
                .get(&address)
                .and_then(|w| w.iter().find(|item| item.key == new_key))
        });
        let Some(updated) = option
            .filter(|this_candidate| this_candidate.key == new_key)
            .map(|this_candidate| this_candidate.hosted.clone())
        else {
            let released = released && showing.is_some();
            // (Kept on the released texture; else made null.)
            if !released {
                r.show(raw_handle, resource_view, &texture);
            }
            return Some((texture, Err(released)));
        };
        let owned = r.written.get(&raw_handle) == Some(&lookup_key);
        // The record names the mip handle the slot shows: the same texture
        // by its name, the slot's own record or not.
        let same_mip_handle =
            |shown: &Shown| shown.address == address && crate::mips::is_handle(address);
        let class = match showing {
            None => SHOWED_NOTHING,
            Some((_, previous)) if Arc::ptr_eq(previous, &updated) => SHOWED_SAME,
            Some((s, _)) if !owned && !same_mip_handle(s) => SHOWED_COPIED,
            Some((s, _)) if same_texture(&s.key, &s.view, &new_key, descriptor) => {
                if s.address == address {
                    SHOWED_IN_PLACE
                } else {
                    SHOWED_MOVED
                }
            }
            // (At the same address too: the texture's levels dropped and
            // loaded again, or its memory released and given out again for
            // the same view, since the slot was made. The record names the
            // view the slot shows, of a host texture made since and not
            // filled yet.)
            Some((s, _)) if same_but_place(&s.key, &s.view, &new_key, descriptor) => {
                if s.address == address {
                    SHOWED_IN_PLACE
                } else {
                    SHOWED_MOVED
                }
            }
            Some(_) => SHOWED_OTHER,
        };
        if may_skip
            && class == SHOWED_SAME
            && !released
            && !waiting_only
            && updated.ready()
            && let Some((displayed, _)) = showing
            && displayed.address == address
            && let Ok((_, data_words)) = &texture.texture
            && displayed.resolved == *data_words
        {
            return None;
        }
        if released && showing.is_some() {
            add(
                LINGER_MADE + usize::from(matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED)),
                1,
            );
        }
        // Judged on the entry's texture while a newer one of the handle
        // waits for the drain that sends it ([`handle_shows`]).
        #[cfg(feature = "diagnostics")]
        if !r.waiting.is_empty() && r.waiting.contains_key(&address) {
            add(HANDLE_MADE_WAITING, 1);
        }
        // The same texture at two residencies, a volume's ([`same_texture`]).
        if descriptor[1] == 8 && matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED) {
            add(VOLUME_SAME, 1);
        }
        #[cfg(feature = "diagnostics")]
        let diag = {
            let displayed = showing.map(|(s, _)| s);
            let moved = matches!(class, SHOWED_OTHER | SHOWED_MOVED)
                .then_some(displayed)
                .flatten()
                .and_then(|value| {
                    (value.address != address
                        && same_but_place(&value.key, &value.view, &new_key, descriptor))
                    .then(|| {
                        r.entries.get(&value.address).is_some_and(|entry| {
                            showing.is_some_and(|(_, o)| Arc::ptr_eq(o, &entry.hosted))
                        })
                    })
                });
            MakingSeen {
                handle: raw_handle,
                before_sub: copy_before(&updated),
                moved,
                before: if owned {
                    crate::texlevels::BEFORE_OWN
                } else {
                    crate::texlevels::BEFORE_COPIED
                },
                address,
                first: resource::first_mip(descriptor.as_slice()),
                key: new_key,
                old_address: displayed.map(|this_displayed| this_displayed.address),
            }
        };
        #[cfg(not(feature = "diagnostics"))]
        let diag = ();
        // Held on what it shows (below), or made of `texture` and noted so.
        let early = if class == SHOWED_SAME {
            None
        } else {
            exposure(&updated)
        };
        let keep =
            early.is_some() && matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED | SHOWED_NOTHING);
        let linger_while_waiting = waiting_only && !keep && released && showing.is_some();
        if !keep && !linger_while_waiting {
            r.show(raw_handle, resource_view, &texture);
        }
        Some((
            texture,
            Ok((
                updated,
                class,
                early,
                keep,
                waiting_only,
                linger_while_waiting,
                diag,
            )),
        ))
    }) else {
        return Hold::Unchanged;
    };
    let mut retained = if HOLDING.load(Relaxed) > 0 {
        Some(held())
    } else {
        None
    };
    let (updated, class, early, keep, waiting_only, linger_while_waiting, diag) = match located {
        Ok(located) => located,
        Err(released) => {
            // No texture to show: the making reads null (and counts why),
            // unless the slot shows a released texture: then it keeps it,
            // as the console's slot names memory with nothing loaded yet,
            // until its lists have finished ([`linger`]) or a record with
            // a texture comes.
            if let Some(h) = retained
                .as_mut()
                .and_then(|this_retained| this_retained.remove(&raw_handle))
            {
                HOLDING.fetch_sub(1, Relaxed);
                h.given_up(GAVE_UP_NO_TEXTURE);
            }
            if released {
                add(LINGER_KEPT, 1);
                return Hold::Keep;
            }
            return Hold::Make(None, texture);
        }
    };
    if keep {
        let retained = retained.get_or_insert_with(self::held);
        match retained.get_mut(&raw_handle) {
            Some(h) => {
                if !Arc::ptr_eq(&h.hosted, &updated) {
                    add(HELD_NEWER, 1);
                }
                (h.key, h.hosted, h.due) = (lookup_key, updated, false);
                h.nothing &= class == SHOWED_NOTHING;
            }
            None => {
                retained.insert(
                    raw_handle,
                    Held {
                        key: lookup_key,
                        hosted: updated,
                        started: crate::host::started(),
                        frame: frame::current(),
                        due: false,
                        nothing: class == SHOWED_NOTHING,
                    },
                );
                HOLDING.fetch_add(1, Relaxed);
                exposed(class, early);
                #[cfg(feature = "diagnostics")]
                if early == Some(false) {
                    let in_flight = crate::texlevels::in_flight(raw_handle, diag.before_sub);
                    crate::texlevels::exposed(class, true, diag.moved, 0, in_flight, String::new);
                }
            }
        }
        if for_draw {
            add(HELD_BINDS, 1);
        }
        return Hold::Keep;
    }
    if waiting_only {
        let retained = retained.get_or_insert_with(self::held);
        match retained.get_mut(&raw_handle) {
            Some(h) => {
                (h.key, h.hosted, h.due) = (lookup_key, updated, false);
                h.nothing &= !linger_while_waiting;
            }
            None => {
                retained.insert(
                    raw_handle,
                    Held {
                        key: lookup_key,
                        hosted: updated,
                        started: crate::host::started(),
                        frame: frame::current(),
                        due: false,
                        nothing: !linger_while_waiting,
                    },
                );
                HOLDING.fetch_add(1, Relaxed);
            }
        }
        if linger_while_waiting {
            add(LINGER_KEPT, 1);
            return Hold::Keep;
        }
        return Hold::Make(None, texture);
    }
    if let Some(h) = retained
        .as_mut()
        .and_then(|this_retained| this_retained.remove(&raw_handle))
    {
        HOLDING.fetch_sub(1, Relaxed);
        match class {
            SHOWED_IN_PLACE | SHOWED_MOVED => h.flipped(),
            SHOWED_NOTHING if h.nothing => h.flipped(),
            SHOWED_NOTHING => h.given_up(GAVE_UP_NOTHING),
            // (The same texture: a later record names what it waited for.)
            SHOWED_SAME => h.flipped(),
            _ => h.given_up(GAVE_UP_OTHER),
        }
    }
    Hold::Make(Some(Making { class, early, diag }), texture)
}

/// Whether a slot's view `old` (its resource description key and view
/// words) and the view `new` written there are one texture at two
/// residencies: the same view dimension (2D, 2D array, 3D, cube, cube
/// array), format and slices; the same resource description, or one with
/// its levels shifted (a cube's rewrite passes the description shifted right
/// by the first level); other levels shown. Of
/// the title's own slot, such a pair is a mip swap-in or drop: a slot the
/// title frees and gives to another texture of the same description shows
/// nothing from the free on ([`slot_freed`]), and is not compared.
///
/// The dimensions are those the title's level rewrite writes
/// (`desc_rewrite_texture_srv_mip_range`, and the layer's `rewrite_view`
/// in its place: 2D, 2D array, 3D, cube), with the cube array. A volume's
/// depth is in the slices' half-word of the description, which a shifted
/// description halves: a volume is the same texture only with its
/// description unshifted. No rewrite writes a 1D view, and the level a 1D
/// view shows is not read (`crate::resource::first_mip`): 1D views are not
/// compared.
fn same_texture(
    old_key: &[u32; 14],
    previous: &[u32; 10],
    new_key: &[u32; 14],
    updated: &[u32; 16],
) -> bool {
    let dimension = updated[1];
    if previous[0] != updated[0]
        || previous[1] != dimension
        || !matches!(dimension, 4 | 5 | 8 | 9 | 10)
    {
        return false;
    }
    // Arrays: the first slice (face) and the count.
    if matches!(dimension, 5 | 10) && (previous[6], previous[7]) != (updated[6], updated[7]) {
        return false;
    }
    // The description's words but size and levels: dimension, alignment,
    // format, samples, layout, flags; slices (the low half of word 7).
    if [0, 2, 3, 8, 9, 10, 11, 12]
        .iter()
        .any(|&item| old_key[item] != new_key[item])
        || old_key[7] & 0xFFFF != new_key[7] & 0xFFFF
    {
        return false;
    }
    if old_key == new_key {
        return resource::first_mip(previous) != resource::first_mip(updated);
    }
    let (old_levels, new_levels) = (old_key[7] >> 16, new_key[7] >> 16);
    let (big, small, shift) = if old_levels > new_levels {
        (old_key, new_key, old_levels - new_levels)
    } else {
        (new_key, old_key, new_levels.saturating_sub(old_levels))
    };
    // Width (word 4; word 5 its high half) and height (word 6).
    (1..16).contains(&shift)
        && big[5] == 0
        && small[5] == 0
        && (big[4] >> shift).max(1) == small[4]
        && (big[6] >> shift).max(1) == small[6]
}

/// The held slots whose texture's copy now runs before every list that can
/// read them, or whose texture left the registry, marked due: the drain
/// makes each again (`Host::texture_send`, at every submission), and
/// [`hold`] decides it from its record.
pub(crate) fn due() -> Vec<u64> {
    let mut due = Vec::new();
    if HOLDING.load(Relaxed) > 0 {
        let mut retained = held();
        due.extend(
            retained
                .iter_mut()
                .filter(|(_, h)| h.hosted.left.load(Relaxed) || h.hosted.copied_before_any_reader())
                .map(|(&raw_handle, h)| {
                    h.due = true;
                    raw_handle
                }),
        );
    }
    due
}

/// Slots that show a texture whose memory the title released: the
/// submission whose lists were the last sent when the drain heard of it,
/// the frame then, the slot and the texture.
static LINGER: Mutex<Vec<(u64, u64, u64, Arc<Hosted>)>> = Mutex::new(Vec::new());
static LINGERING: AtomicU64 = AtomicU64::new(0);

/// Frames a slot keeps a released texture: the title's own wait between a
/// range's last view and its free (`g_frame_render_counter + 2`).
const LINGER_FRAMES: u64 = 2;

/// The slot at `handle` shows `hosted`, whose memory the title released
/// (the drain ahead of submission `number`, `Host::texture_drain`). The
/// console's slot goes on naming that memory until the title writes the
/// slot again, and a list that picks the slot by index reads the old
/// texture till then. So the host slot keeps the texture (the layer's own
/// copy): until it is made from a record ([`hold`] takes the released
/// texture for what the slot shows, and a record of the same texture is
/// held on it until its copy runs before every reader), or else until
/// submission `number` and every one before it have finished and
/// [`LINGER_FRAMES`] frames have gone by ([`lingered`]).
pub(crate) fn linger(raw_handle: u64, hosted: Arc<Hosted>, number: u64) {
    add(LINGER_BEGUN, 1);
    LINGER
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push((number, frame::current(), raw_handle, hosted));
    LINGERING.fetch_add(1, Relaxed);
}

/// The slots of [`linger`] whose time is over (`finished`: the last
/// submission finished), with the texture each showed: the drain makes
/// each null if it still shows it and its linger is still over then
/// ([`linger_over`]). One held on its released texture stays
/// until its hold ends (the flip makes it), and so does one the title freed
/// until `crate::slotfree` gives it back ([`slot_returning`] makes it); one
/// made from a record since is not among them.
pub(crate) fn lingered(finished: u64) -> Vec<(u64, Arc<Hosted>)> {
    if LINGERING.load(Relaxed) == 0 {
        return Vec::new();
    }
    let frame = frame::current();
    let holding = (HOLDING.load(Relaxed) > 0).then(held);
    let mut over = Vec::new();
    {
        let mut linger = LINGER.lock().unwrap_or_else(|error| error.into_inner());
        // A freed slot held on it stays until its hold ends ([`freed_held`]).
        let freed_holding = (FREED_COUNT.load(Relaxed) > 0).then(freed);
        let freed_held = |raw_handle: &u64| {
            freed_holding
                .as_ref()
                .is_some_and(|this_freed_holding| this_freed_holding.contains_key(raw_handle))
        };
        let mut i = 0;
        while i < linger.len() {
            let (number, since, raw_handle, _) = &linger[i];
            if *number <= finished
                && since + LINGER_FRAMES <= frame
                && !holding
                    .as_ref()
                    .is_some_and(|this_holding| this_holding.contains_key(raw_handle))
                && !freed_held(raw_handle)
            {
                let (_, _, raw_handle, hosted) = linger.swap_remove(i);
                over.push((raw_handle, hosted));
            } else {
                i += 1;
            }
        }
    }
    drop(holding);
    if over.is_empty() {
        return over;
    }
    LINGERING.fetch_sub(over.len() as u64, Relaxed);
    with_registry(|r| {
        over.retain(|(raw_handle, hosted)| {
            if r.lingering
                .get(raw_handle)
                .is_some_and(|(_, h)| Arc::ptr_eq(h, hosted))
            {
                r.lingering.remove(raw_handle);
            }
            // One made again since shows what the registry records for it:
            // another texture, or this one again (a slot freed and given to
            // another view of a texture still loaded, [`slot_freed`]).
            !r.by_handle.contains_key(raw_handle)
        });
    });
    over
}

/// Whether the linger of the slot at `handle`, over by [`lingered`], is
/// still over: the slot is not held ([`hold`]), not held as freed
/// ([`freed_held`]), and shows no texture of the registry. [`lingered`]
/// decides with no making kept out, and the drain makes the slot null
/// later; asked again by that null under the lock every making holds over
/// its judgement (`crate::descriptor::host` `HostHeap::unmake_shown`), so a
/// hold begun or a making of a registry texture between the two keeps the
/// slot. Lock order: the registry's, then [`HELD`]'s, then [`FREED`]'s.
pub(crate) fn linger_over(raw_handle: u64) -> bool {
    with_registry(|r| {
        !r.by_handle.contains_key(&raw_handle)
            && !(HOLDING.load(Relaxed) > 0 && held().contains_key(&raw_handle))
            && !(FREED_COUNT.load(Relaxed) > 0 && freed().contains_key(&raw_handle))
    })
}

/// A making of the slot at `handle` off a bind found its record as the slot
/// was made (`crate::descriptor::host` `HostHeap::mirror`): the title wrote
/// back the view the slot shows, and a hold of the slot for another record
/// is over.
pub(crate) fn record_as_made(raw_handle: u64) {
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&raw_handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_REVERTED);
    }
}

/// After the drain made the due slot at `handle` again: one still due was
/// not made (no shader-visible heap has the handle: every other making
/// ends the hold), and the hold is given up.
pub(crate) fn tried(raw_handle: u64) {
    let mut retained = held();
    if retained.get(&raw_handle).is_some_and(|value| value.due)
        && let Some(h) = retained.remove(&raw_handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_NOT_MADE);
    }
}

/// Diagnostics: the drain's makings of due slots took `us`.
pub(crate) fn flips_took(_us: u64) {
    add(FLIP_US, _us);
}

/// The title gave the placed chunk `[start, start + len)` (window-B
/// address) back to the pager (`crate::streamed::released`).
pub(crate) fn released(begin: usize, length: usize) {
    let _ = release(begin as u64, length as u64, RELEASES);
}

/// GPU memory `[at, at + len)` of the streaming allocator's arena went
/// back (`crate::pager`: a release of GPU chunks, or the mip code's unmap).
/// Called with the allocator's lock held: this takes the lock of the
/// staged views' entries, then two locks of its own, and calls nothing
/// else.
pub fn unmapped(location: usize, length: usize) {
    let _ = release(location as u64, length as u64, UNMAPS);
}

/// The title is giving the view slot at `handle` back to its pool of
/// single views (`crate::descriptor` `view_slot_freeing`, before the free):
/// it is no texture's slot from here on. The pool gives out the slot freed
/// last, with no frame count, so
/// the record written there next is as a rule another texture's, and while
/// the title streams often one of the same description: compared with what
/// the slot showed ([`same_texture`], [`same_but_place`]) it would pass for
/// that texture at another residency. So the slot shows nothing of the
/// registry from here on, its record is no longer its own, and a hold of it
/// ([`hold`]) is over.
///
/// The title waits for no GPU work at the free itself: a streamed
/// resource's slots go once the streamer's keep-alive has run out, the
/// frames that drew it finished; a material's parameter change and the mip
/// record3 release free one with frames in flight, whose lists pick the
/// slot by an index in their data, some of them recorded after the free.
/// The console's slot names the old memory
/// for them until it is written again. So a slot that showed a texture of
/// the registry, or a released one, keeps showing it ([`freed_held`]) while
/// `crate::slotfree` keeps the slot from the title's pool, which it does
/// until those lists have run; it ends the hold just before it gives the
/// slot back ([`slot_returning`]). Where `desc_view_pool_free` is not
/// detoured this is never called.
pub(crate) fn slot_freed(raw_handle: u64) {
    let began = crate::host::started();
    let frame = frame::current();
    let showed = with_registry(|r| {
        r.written.remove(&raw_handle);
        let lingering = r
            .lingering
            .get(&raw_handle)
            .map(|(_, hosted)| hosted.clone());
        let shows = r.by_handle.get(&raw_handle).and_then(|value| {
            let slots = r.by_address.get(&value.address)?;
            slots
                .iter()
                .find(|(h, _)| *h == raw_handle)
                .map(|(_, hosted)| hosted.clone())
        });
        r.forget_slot(raw_handle);
        // (One released before is with the drain or lingers already.)
        if let Some(hosted) = &shows {
            with_queue(|q| q.unbind.push((raw_handle, hosted.clone())));
        }
        let showed = shows.or(lingering);
        // Under the registry's lock: a making judges the slot under it too.
        let mut freed = freed();
        if freed.contains_key(&raw_handle) {
            // Freed again while held back from the pool: the title freed
            // it twice (must be 0).
            add(FREED_RENEWED, 1);
        } else if let Some(hosted) = &showed {
            freed.insert(
                raw_handle,
                Freed {
                    began,
                    frame,
                    showed: hosted.clone(),
                },
            );
            FREED_COUNT.fetch_add(1, Relaxed);
            add(FREED_BEGUN, 1);
        }
        showed.is_some()
    });
    if showed {
        add(FREED_SHOWING, 1);
    }
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&raw_handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_OTHER_VIEW);
        add(FREED_HELD, 1);
    }
}

/// `crate::slotfree` is about to give the slot at `handle` back to the
/// title's pool: the lists that may pick it by an index from before the
/// free have run. A hold of it ([`slot_freed`]) ends, and its host slot is
/// made from its record, which names no view (null), before the texture it
/// showed is let go. After the push the pool may give the slot to a view on
/// any thread, whose making finds no hold and is made as from nothing.
pub(crate) fn slot_returning(raw_handle: u64) {
    if FREED_COUNT.load(Relaxed) == 0 {
        return;
    }
    let Some(f) = freed().remove(&raw_handle) else {
        return;
    };
    FREED_COUNT.fetch_sub(1, Relaxed);
    add(FREED_ENDED, 1);
    #[cfg(feature = "diagnostics")]
    {
        let subs = crate::host::started().saturating_sub(f.began);
        let frames = frame::current().saturating_sub(f.frame);
        add(FREED_SUBMISSIONS, subs);
        add(FREED_FRAMES, frames);
        FREED_MOST[0].fetch_max(subs, Relaxed);
        FREED_MOST[1].fetch_max(frames, Relaxed);
    }
    crate::descriptor::mirror_now(raw_handle);
    drop(f);
}

/// A title slot the title freed ([`slot_freed`]) while it showed a texture
/// of the registry or a released one: its host slot keeps showing that
/// texture ([`freed_held`]) until `crate::slotfree` gives the slot back to
/// the title's pool ([`slot_returning`]).
struct Freed {
    /// Submissions started and the frame at the free.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    began: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    /// The texture the slot shows, kept alive while it does.
    #[allow(dead_code)]
    showed: Arc<Hosted>,
}

/// By title slot. Lock order: the registry's lock, and [`HELD`]'s and
/// [`LINGER`]'s, before this one; none of the layer's is taken under it.
static FREED: Mutex<BTreeMap<u64, Freed>> = Mutex::new(BTreeMap::new());
/// How many [`FREED`] has: with none, a making does not take its lock.
static FREED_COUNT: AtomicU64 = AtomicU64::new(0);
/// Diagnostics, since the last line: the most submissions and frames a
/// freed slot was held for.
#[cfg(feature = "diagnostics")]
static FREED_MOST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn freed() -> MutexGuard<'static, BTreeMap<u64, Freed>> {
    FREED.lock().unwrap_or_else(|error| error.into_inner())
}

/// Whether the host slot of the title slot at `handle` keeps showing what
/// it showed when the title freed the slot ([`slot_freed`]), instead of
/// being made from the record there now, naming `view` (none: no view, as
/// after the free). Asked by every making that would change the slot,
/// before anything else is judged.
///
/// While the hold stands `crate::slotfree` keeps the slot from the title's
/// pool, so the record names no view and the slot is kept: lists that pick
/// it by an index from before the free may still run, and the console's
/// slot names the old memory for them. A view there would be the title's
/// write into a slot it freed (counted, must be 0): the hold ends and the
/// slot is made from it, as the console's slot shows it from the write on.
pub(crate) fn freed_held(raw_handle: u64, resource_view: Option<&View>, for_draw: bool) -> bool {
    if FREED_COUNT.load(Relaxed) == 0 {
        return false;
    }
    let mut everything = freed();
    if !everything.contains_key(&raw_handle) {
        return false;
    }
    if resource_view.is_some() {
        everything.remove(&raw_handle);
        FREED_COUNT.fetch_sub(1, Relaxed);
        add(FREED_WRITTEN, 1);
        return false;
    }
    if for_draw {
        add(FREED_BINDS, 1);
    }
    true
}

/// Ends a freed-slot hold ([`freed_held`]) when the title writes a view
/// into the slot through the placed-buffer fast path, which skips
/// `HostHeap::make_from`.
#[inline]
pub(crate) fn freed_written(raw_handle: u64) {
    if FREED_COUNT.load(Relaxed) == 0 {
        return;
    }
    let mut everything = freed();
    if everything.remove(&raw_handle).is_some() {
        FREED_COUNT.fetch_sub(1, Relaxed);
        add(FREED_WRITTEN, 1);
    }
}

/// The mip handle `handle` was released (`crate::mips::release`): its
/// entry leaves, and the slots showing its texture show a released texture
/// from here on ([`linger`]).
pub(crate) fn handle_released(raw_handle: u64) {
    let _ = release(raw_handle, 1, HANDLE_RELEASES);
}

/// The mip handle `handle` (`crate::mips`) shows `hosted`, of `shape`, of
/// description `key` from title level `first` on, from now on (its
/// exchange, queued behind the texture's copies under the ops queue's
/// lock). `hosted` may be the entry of other handles already, or one that
/// left the registry and is kept (`crate::mips`, the kept textures): it is
/// in the registry again.
///
/// What a making finds at the handle ([`find`], [`hold`]) is the entry's
/// texture. A storage worker exchanges at any time, a drain's among them:
/// after the drain took the queued ops (`Host::mips_send`) the new
/// texture's copies go ahead of the next submission's lists, not this one's,
/// and a slot this drain made of it (a record the events wrote, a slot made
/// again, a due flip) would be read by this submission's lists unfilled and
/// in the copy state, with no hold if it showed nothing or another texture.
/// So a texture no drain has sent ([`Hosted::set_sent`]) does not replace
/// the entry: it waits behind it ([`Registry`]'s `waiting`), and makings go
/// on showing the entry's texture, whose copies are ahead of every list
/// sent from here on, until the drain that sends the new texture's copies
/// makes it the entry ([`handle_sent`]) and then the slots that show the
/// handle again ([`slots_showing`]) under [`hold`], which keeps each on the
/// old texture until the new one's copy runs before every list that can
/// read it. A making on a bind or a copy shows the older texture too: the
/// slot it writes is read by every list that names it, those of a
/// submission in its drain among them.
///
/// A texture already sent (a kept one drained before) replaces the entry
/// at once, and those waiting before it are passed over; so does a
/// non-background texture at a handle with no entry yet (its first: no
/// older texture to show; the records written before it are its creation
/// view, null). In background `COMMON` mode an unsent texture waits even
/// with no prior entry so no view exposes it before its drain settles.
/// Either way a staged view of the handle is made again at its next use.
pub(crate) fn handle_shows(
    raw_handle: u64,
    lookup_key: [u32; 14],
    first: u32,
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
) {
    let serial = SERIAL.fetch_add(1, Relaxed);
    let frame = frame::current();
    let replaced = with_registry(|r| {
        let waits = hosted.sent.load(Relaxed) == 0
            && (hosted.common_layout
                || hosted.waits_until_sent()
                || hosted.has_bg_untile()
                || r.entries.contains_key(&raw_handle)
                || r.waiting.contains_key(&raw_handle));
        hosted.enter();
        let record = Entry {
            key: lookup_key,
            first,
            serial,
            kind: LEVELS,
            shape,
            hosted,
            hash: None,
            frame,
            #[cfg(feature = "diagnostics")]
            chain: Default::default(),
        };
        if waits {
            r.waiting.entry(raw_handle).or_default().push(record);
            add(HANDLE_WAITED, 1);
            return false;
        }
        r.max_size = r.max_size.max(record.shape.size as u64);
        if let Some(previous) = r.entries.insert(raw_handle, record) {
            previous.hosted.leave();
        }
        if let Some(passed) = r.waiting.remove(&raw_handle) {
            add(HANDLE_PASSED, passed.len() as u64);
            for item in passed {
                item.hosted.leave();
            }
        }
        true
    });
    if replaced {
        told(raw_handle);
    }
}

#[cfg(test)]
pub(crate) fn handle_entry(raw_handle: u64) -> Option<Arc<Hosted>> {
    with_registry(|r| {
        r.entries
            .get(&raw_handle)
            .map(|record| record.hosted.clone())
    })
}

/// Publish a drain's completed exchanges in queue order. Each handle
/// advances only through the matching texture. Notify watchers outside
/// the registry lock.
pub(crate) fn handles_sent(dispatched: &[(u64, Arc<Hosted>)]) {
    if dispatched.is_empty() {
        return;
    }
    let mut modified = with_registry(|r| {
        // First publications and already-sent textures have no waiting
        // entry. Nothing can join the queue while this lock is held.
        let mut modified = Vec::with_capacity(dispatched.len().min(r.waiting.len()));
        for (raw_handle, hosted) in dispatched {
            if r.waiting.is_empty() {
                break;
            }
            if handle_sent_in(r, *raw_handle, hosted) {
                modified.push(*raw_handle);
            }
        }
        modified
    });
    // All exchanges above run in queue order under one registry lock.
    // Only the final entry can be observed, even if a handle advanced
    // several times. Keep first-notification order outside that lock.
    distinct_handles(&mut modified, None);
    crate::descriptor::stage::mips_changed(&modified);
}

fn handle_sent_in(registry: &mut Registry, raw_handle: u64, hosted: &Arc<Hosted>) -> bool {
    let Some(waiting) = registry.waiting.get_mut(&raw_handle) else {
        return false;
    };
    let Some(location) = waiting
        .iter()
        .position(|this_waiting| Arc::ptr_eq(&this_waiting.hosted, hosted))
    else {
        return false;
    };
    // Take the matching entry directly from the drain. Avoid allocating
    // a temporary Vec for every exchange (usually just the one entry).
    let record = {
        let mut ahead = waiting.drain(..=location);
        let Some(record) = ahead.next_back() else {
            return false;
        };
        add(HANDLE_PASSED, ahead.len() as u64);
        for item in ahead {
            item.hosted.leave();
        }
        record
    };
    if waiting.is_empty() {
        registry.waiting.remove(&raw_handle);
    }
    // (The handle's entry leaves only at its release, which takes
    // those waiting with it.)
    registry.max_size = registry.max_size.max(record.shape.size as u64);
    match registry.entries.get_mut(&raw_handle) {
        Some(displayed) => mem::replace(displayed, record).hosted.leave(),
        None => {
            registry.entries.insert(raw_handle, record);
        }
    }
    add(HANDLE_SENT, 1);
    true
}

/// The title slots whose host slot shows a texture of the entry at
/// `address` (a mip handle's, `crate::mips`).
pub(crate) fn slots_showing(address: u64) -> Vec<u64> {
    with_registry(|r| {
        r.by_address
            .get(&address)
            .map(|item| item.iter().map(|(h, _)| *h).collect())
            .unwrap_or_default()
    })
}

/// Collects every distinct title slot showing a texture at any of `addresses`,
/// preserving first-seen order without repeating duplicate addresses or slots.
fn collect_slots_showing<T>(
    addresses: &[u64],
    by_address: &BTreeMap<u64, Vec<(u64, T)>>,
) -> Vec<u64> {
    let mut seen_addresses = FastSet::default();
    let mut seen_slots = FastSet::default();
    let mut output = Vec::new();
    for &address in addresses {
        if !seen_addresses.insert(address) {
            continue;
        }
        if let Some(entries) = by_address.get(&address) {
            for &(slot, _) in entries {
                if seen_slots.insert(slot) {
                    output.push(slot);
                }
            }
        }
    }
    output
}

/// All distinct title slots whose host slot shows a texture at any of
/// `addresses`, gathered under one registry lock (Wave 15G-57).
pub(crate) fn slots_showing_batch(addresses: &[u64]) -> Vec<u64> {
    if addresses.is_empty() {
        return Vec::new();
    }
    with_registry(|r| collect_slots_showing(addresses, &r.by_address))
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    #[test]
    fn sent_advances_only_through_a_matching_texture_and_releases_each_predecessor() {
        let mut registry = Registry::default();
        let raw_handle = crate::mips::HANDLE | (1 << 24) | 17;
        // One linear RGBA8 level, no host resource or device required.
        let lookup_key = [3, 0, 0, 0, 64, 0, 64, 0x10001, 28, 1, 0, 1, 0, 0];
        let shape = Arc::new(make_shape(&lookup_key, 0, true).unwrap());
        let make = || {
            Arc::new(Hosted::described(
                Default::default(),
                lookup_key,
                MIP_HANDLE,
            ))
        };
        let record = |hosted: &Arc<Hosted>, serial| {
            hosted.enter();
            Entry {
                key: lookup_key,
                first: 0,
                serial,
                kind: LEVELS,
                shape: shape.clone(),
                hosted: hosted.clone(),
                hash: None,
                frame: 0,
                #[cfg(feature = "diagnostics")]
                chain: Default::default(),
            }
        };
        let (previous, passed, displayed, later) = (make(), make(), make(), make());
        registry.entries.insert(raw_handle, record(&previous, 1));
        registry.waiting.insert(
            raw_handle,
            vec![record(&passed, 2), record(&displayed, 3), record(&later, 4)],
        );
        assert!(!handle_sent_in(&mut registry, raw_handle, &make()));
        assert_eq!(registry.entries[&raw_handle].serial, 1);
        assert_eq!(registry.waiting[&raw_handle].len(), 3);
        assert!(handle_sent_in(&mut registry, raw_handle, &displayed));
        assert_eq!(registry.entries[&raw_handle].serial, 3);
        assert_eq!(registry.waiting[&raw_handle].len(), 1);
        assert!(previous.left.load(Relaxed) && passed.left.load(Relaxed));
        assert!(!displayed.left.load(Relaxed) && !later.left.load(Relaxed));
        assert!(!handle_sent_in(&mut registry, raw_handle, &passed));
        assert!(handle_sent_in(&mut registry, raw_handle, &later));
        assert_eq!(registry.entries[&raw_handle].serial, 4);
        assert!(registry.waiting.is_empty());
        assert!(displayed.left.load(Relaxed));
        assert!(!later.left.load(Relaxed));
        registry.remove_entry(raw_handle);
        assert!(later.left.load(Relaxed));
    }

    #[test]
    fn waiting_initial_handle_holds_old_slot_and_cleans_up_on_release_before_fence() {
        let h_old = crate::mips::HANDLE | (1 << 24) | 0x7101;
        let h_background = crate::mips::HANDLE | (1 << 24) | 0x7102;
        let h_relative = crate::mips::HANDLE | (1 << 24) | 0x7103;
        let lookup_key = [3, 0, 0, 0, 64, 0, 64, 0x10001, 28, 1, 0, 1, 0, 0];
        let shape = Arc::new(make_shape(&lookup_key, 0, true).unwrap());

        // 1. Old handle is live and already sent.
        let old_texture = Arc::new(Hosted::described(
            Default::default(),
            lookup_key,
            MIP_HANDLE,
        ));
        old_texture.set_sent(1);
        handle_shows(h_old, lookup_key, 0, shape.clone(), old_texture.clone());
        assert!(with_registry(
            |r| r.entries.contains_key(&h_old) && !r.waiting.contains_key(&h_old)
        ));

        // 2. New initial handle with an in-flight background untile ticket stays in `waiting` (NOT `entries`).
        let background_texture = Arc::new(Hosted::described(
            Default::default(),
            lookup_key,
            MIP_HANDLE,
        ));
        background_texture.set_untile_ticket(42);
        handle_shows(
            h_background,
            lookup_key,
            0,
            shape.clone(),
            background_texture.clone(),
        );
        assert!(with_registry(
            |r| !r.entries.contains_key(&h_background) && r.waiting.contains_key(&h_background)
        ));

        // Bind a title descriptor slot first to `h_old`, then swap the title slot to `h_bg` while `bg_tex` is still waiting.
        let mut backing = [0u64; 4];
        let slot = backing.as_mut_ptr() as u64;
        let make_view = |address: u64| {
            let mut data_words = [0u32; 16];
            data_words[..12].copy_from_slice(&[
                28,
                4,
                0x1688,
                0,
                0,
                1,
                0,
                0,
                0,
                0,
                address as u32,
                (address >> 32) as u32,
            ]);
            View::Placed(
                false,
                std::sync::Arc::new(lookup_key),
                std::sync::Arc::new(data_words),
            )
        };
        let view_old = make_view(h_old);
        let record_key_old = 0x101u64;
        slot_writing(slot, record_key_old);
        match hold(slot, record_key_old, &view_old, HoldFor::Write) {
            Hold::Make(Some(_), located) => assert!(located.texture.is_ok()),
            _ => panic!("expected Hold::Make for ready h_old"),
        }

        // Swapping the own slot to unretired `h_bg` (`Whole -> Whole`, `SHOWED_MOVED`) must return `Hold::Keep`
        // (preserving `old_tex` with zero null flash and zero premature uninitialized VRAM bind!).
        let view_bg = make_view(h_background);
        let record_key_bg = 0x102u64;
        slot_writing(slot, record_key_bg);
        assert!(matches!(
            hold(slot, record_key_bg, &view_bg, HoldFor::Write),
            Hold::Keep
        ));

        // Once the background untile fence retires and `handles_sent` publishes `h_bg`, `h_bg` promotes into `entries`.
        background_texture.set_sent(1);
        handles_sent(&[(h_background, background_texture.clone())]);
        assert!(with_registry(
            |r| r.entries.contains_key(&h_background) && !r.waiting.contains_key(&h_background)
        ));
        assert!(due().contains(&slot));
        match hold(slot, record_key_bg, &view_bg, HoldFor::Write) {
            Hold::Make(Some(_), located) => {
                let (made_texture, _) = located.texture.expect("h_bg is now live in entries");
                assert!(Arc::ptr_eq(&made_texture, &background_texture));
            }
            _ => panic!("expected Hold::Make for retired h_bg"),
        }

        // 3. Release-before-fence: `h_rel` enters `waiting`, then `handle_released(h_rel)` runs BEFORE `handles_sent`.
        // `waiting` must be cleaned up immediately and a late `handles_sent` must NOT resurrect `h_rel`!
        let relative_texture = Arc::new(Hosted::described(
            Default::default(),
            lookup_key,
            MIP_HANDLE,
        ));
        relative_texture.set_untile_ticket(99);
        handle_shows(h_relative, lookup_key, 0, shape, relative_texture.clone());
        assert!(with_registry(
            |r| !r.entries.contains_key(&h_relative) && r.waiting.contains_key(&h_relative)
        ));
        handle_released(h_relative);
        assert!(
            relative_texture.left.load(Relaxed),
            "released waiting texture must be marked left"
        );
        assert!(with_registry(
            |r| !r.entries.contains_key(&h_relative) && !r.waiting.contains_key(&h_relative)
        ));
        handles_sent(&[(h_relative, relative_texture)]);
        assert!(with_registry(
            |r| !r.entries.contains_key(&h_relative) && !r.waiting.contains_key(&h_relative)
        ));

        // Clean up test handles.
        handle_released(h_old);
        handle_released(h_background);
        with_registry(|r| r.forget_slot(slot));
    }

    #[test]
    fn split_bg_untile_and_direct_write_never_marks_sent_before_shows_or_direct_completion() {
        let h_cur = crate::mips::HANDLE | (1 << 24) | 0x7201;
        let h_next = crate::mips::HANDLE | (1 << 24) | 0x7202;
        let lookup_key = [3, 0, 0, 0, 64, 0, 64, 0x10001, 28, 1, 0, 1, 0, 0];
        let shape = Arc::new(make_shape(&lookup_key, 0, true).unwrap());

        let current_texture = Arc::new(Hosted::described(
            Default::default(),
            lookup_key,
            MIP_HANDLE,
        ));
        current_texture.set_sent(1);
        handle_shows(h_cur, lookup_key, 0, shape.clone(), current_texture);

        // Simulate P1-1: Read 1 drains `Op::BgUntile(next_tex)` BEFORE `exchange -> handle_shows`
        // and BEFORE Read 2's `DIRECT` `Op::Upload` / `Op::Copy` in submission 50 (`finished() == 0`).
        // `mips_send` only calls `drained()` (never `set_sent`) when `Shows` is absent!
        let next_texture = Arc::new(Hosted::described(
            Default::default(),
            lookup_key,
            MIP_HANDLE,
        ));
        next_texture.set_untile_ticket(7);
        next_texture.drained();
        assert_eq!(
            next_texture.sent.load(Relaxed),
            0,
            "BgUntile drain without Shows must NOT burn sent"
        );

        // Verify single-atomic `bg_gate` ownership: while `try_begin_bg_submit` is active, `untile_ready`
        // is false; once `lock_for_direct` is set, future `try_begin_bg_submit` calls are rejected.
        assert!(next_texture.try_begin_bg_submit());
        assert!(
            !next_texture.untile_ready(100),
            "in-progress bg submit holds dependent DIRECT ops"
        );
        next_texture.end_bg_submit();
        assert!(next_texture.untile_ready(7));
        next_texture.lock_for_direct();
        assert!(
            !next_texture.try_begin_bg_submit(),
            "DIRECT lock prevents further COMPUTE submits"
        );

        handle_shows(h_next, lookup_key, 0, shape, next_texture.clone());
        assert!(
            with_registry(|r| !r.entries.contains_key(&h_next) && r.waiting.contains_key(&h_next)),
            "handle_shows must still enter waiting because sent == 0"
        );

        // When `Op::Shows` drains ahead of `in_flight_sub > finished() + 1`, `set_sent(in_flight_sub)`
        // ensures `hold` keeps the old texture until `in_flight_sub - 1` finishes on `DIRECT`!
        let in_flight_sub = crate::host::finished().saturating_add(50);
        next_texture.set_sent(in_flight_sub);
        handles_sent(&[(h_next, next_texture.clone())]);

        let mut backing = [0u64; 4];
        let slot = backing.as_mut_ptr() as u64;
        let make_view = |address: u64| {
            let mut data_words = [0u32; 16];
            data_words[..12].copy_from_slice(&[
                28,
                4,
                0x1688,
                0,
                0,
                1,
                0,
                0,
                0,
                0,
                address as u32,
                (address >> 32) as u32,
            ]);
            View::Placed(
                false,
                std::sync::Arc::new(lookup_key),
                std::sync::Arc::new(data_words),
            )
        };
        slot_writing(slot, 0x201);
        assert!(matches!(
            hold(slot, 0x201, &make_view(h_cur), HoldFor::Write),
            Hold::Make(Some(_), _)
        ));
        slot_writing(slot, 0x202);
        assert!(
            matches!(
                hold(slot, 0x202, &make_view(h_next), HoldFor::Write),
                Hold::Keep
            ),
            "slot must hold old texture while submission 50 has not finished"
        );

        // Clean up test handles and slot hold.
        handle_released(h_cur);
        handle_released(h_next);
        let _ = due();
        tried(slot);
        with_registry(|r| r.forget_slot(slot));
    }

    #[test]
    fn direct_write_guard_blocks_bg_submit_while_pending_or_in_flight_and_unlocks_once_finished() {
        let lookup_key = [3, 0, 0, 0, 64, 0, 64, 0x10001, 28, 1, 0, 1, 0, 0];
        let texture = Arc::new(Hosted::described(
            Default::default(),
            lookup_key,
            MIP_HANDLE,
        ));

        // 1. Queued un-drained Op::Upload guard blocks background submit; dropping without sending unlocks.
        let g1 = Hosted::begin_direct_write(&texture);
        assert!(
            !texture.try_begin_bg_submit(),
            "queued DIRECT upload must block concurrent COMPUTE submit"
        );
        drop(g1);
        assert!(
            texture.try_begin_bg_submit(),
            "cancelled/unsubmitted guard drop must unlock COMPUTE submit"
        );
        texture.end_bg_submit();

        // 2. Sent on an already-finished submission (`<= finished()`) unlocks immediately on drop.
        let done_sub = crate::host::finished();
        let g2 = Hosted::begin_direct_write(&texture);
        g2.record_sent(done_sub);
        drop(g2);
        assert!(
            texture.try_begin_bg_submit(),
            "retired DIRECT upload must allow subsequent COMPUTE submit"
        );
        texture.end_bg_submit();

        // 3. Sent on an in-flight submission (`> finished()`) keeps COMPUTE blocked after guard drop.
        let future_sub = done_sub.saturating_add(50);
        let g3 = Hosted::begin_direct_write(&texture);
        g3.record_sent(future_sub);
        drop(g3);
        assert!(
            !texture.try_begin_bg_submit(),
            "in-flight DIRECT upload must block COMPUTE until finished()"
        );
    }

    #[test]
    fn kept_texture_behind_deferred_copy_waits_for_fresh_handle_and_blocks_copied_slot_until_sent()
    {
        let h_other = crate::mips::HANDLE | (1 << 24) | 0x7301;
        let h_fresh = crate::mips::HANDLE | (1 << 24) | 0x7302;
        let key_other = [3, 0, 0, 0, 32, 0, 32, 0x10001, 28, 1, 0, 1, 0, 0];
        let key_kept = [3, 0, 0, 0, 64, 0, 64, 0x10001, 28, 1, 0, 1, 0, 0];
        let shape_other = Arc::new(make_shape(&key_other, 0, true).unwrap());
        let shape_kept = Arc::new(make_shape(&key_kept, 0, true).unwrap());

        let other_texture = Arc::new(Hosted::described(Default::default(), key_other, MIP_HANDLE));
        other_texture.set_sent(1);
        handle_shows(h_other, key_other, 0, shape_other, other_texture);

        // Source texture `x_tex` has an unretired background untile ticket; kept texture `k_tex`
        // has NO background ticket of its own (`untile_ticket == 0`), only a deferred `Op::Copy(x_tex -> k_tex)`.
        let x_texture = Arc::new(Hosted::described(Default::default(), key_kept, MIP_HANDLE));
        x_texture.set_untile_ticket(17);
        let k_texture = Arc::new(Hosted::described(Default::default(), key_kept, MIP_HANDLE));
        k_texture.inherit_bg_wait(&x_texture);

        // Fresh handle `h_fresh` picks `k_tex` from `Store` -> must enter `waiting`, NOT `entries`!
        handle_shows(h_fresh, key_kept, 0, shape_kept, k_texture.clone());
        assert!(
            with_registry(|r| !r.entries.contains_key(&h_fresh) && r.waiting.contains_key(&h_fresh)),
            "kept texture behind deferred Copy must enter waiting for fresh handle"
        );

        let mut backing = [0u64; 4];
        let slot = backing.as_mut_ptr() as u64;
        let make_view = |address: u64, resource_key: [u32; 14]| {
            let mut data_words = [0u32; 16];
            data_words[..12].copy_from_slice(&[
                28,
                4,
                0x1688,
                0,
                0,
                1,
                0,
                0,
                0,
                0,
                address as u32,
                (address >> 32) as u32,
            ]);
            View::Placed(
                false,
                std::sync::Arc::new(resource_key),
                std::sync::Arc::new(data_words),
            )
        };
        // First bind `slot` to `h_other`, then copy `h_fresh`'s descriptor into `slot` WITHOUT `slot_writing`
        // (`SHOWED_COPIED` / `SHOWED_OTHER` class!). `hold` must NOT return `k_tex` while `k_tex` is waiting!
        slot_writing(slot, 0x301);
        assert!(matches!(
            hold(slot, 0x301, &make_view(h_other, key_other), HoldFor::Write),
            Hold::Make(Some(_), _)
        ));
        let view_fresh = make_view(h_fresh, key_kept);
        match hold(slot, 0x302, &view_fresh, HoldFor::Write) {
            Hold::Make(None, located) => assert!(
                located.texture.is_err(),
                "SHOWED_COPIED slot must not expose unfilled kept texture before Op::Copy drains"
            ),
            other => panic!(
                "expected Hold::Make(None, Err(Creation)) while waiting, got {}",
                matches!(other, Hold::Keep)
            ),
        }

        // Once `Op::Copy(x_tex -> k_tex)` and `Op::Shows(h_fresh, k_tex)` drain and `k_tex` settles,
        // `due()` flips the `SHOWED_COPIED` slot to `k_tex`.
        k_texture.set_sent(1);
        handles_sent(&[(h_fresh, k_texture.clone())]);
        assert!(due().contains(&slot));
        match hold(slot, 0x302, &view_fresh, HoldFor::Write) {
            Hold::Make(Some(_), located) => {
                let (created, _) = located.texture.expect("k_tex is now live");
                assert!(Arc::ptr_eq(&created, &k_texture));
            }
            _ => panic!("expected Hold::Make(Some, Ok(k_tex)) after handles_sent"),
        }

        handle_released(h_other);
        handle_released(h_fresh);
        with_registry(|r| r.forget_slot(slot));
    }

    #[test]
    fn showed_same_with_matching_key_returns_unchanged_without_rotating_or_remaking() {
        let address = crate::mips::HANDLE | (1 << 24) | 0x4b4;
        let slots = [0u64; 8];
        let slot = slots.as_ptr() as u64;
        let another = slot + 32;
        let lookup_key = [3, 0, 0, 0, 64, 0, 64, 0x70001, 28, 1, 0, 1, 0, 0];
        let mut descriptor = [0; 16];
        descriptor[..6].copy_from_slice(&[28, 4, 5768, 0, 0, 7]);
        descriptor[10] = address as u32;
        descriptor[11] = (address >> 32) as u32;
        let view = View::placed(false, lookup_key, descriptor);
        let insert = |registry: &mut Registry| {
            let shape = Arc::new(make_shape(&lookup_key, 0, true).unwrap());
            let hosted = Arc::new(Hosted::described(
                Default::default(),
                shape.desc,
                MIP_HANDLE,
            ));
            hosted.enter();
            hosted.set_sent(1);
            assert!(
                registry
                    .entries
                    .insert(
                        address,
                        Entry {
                            key: lookup_key,
                            first: 0,
                            serial: 1,
                            kind: LEVELS,
                            shape,
                            hosted,
                            hash: None,
                            frame: 0,
                            #[cfg(feature = "diagnostics")]
                            chain: Default::default(),
                        }
                    )
                    .is_none()
            );
        };
        let record = 1 << 32 | 42;
        let drain = |same_key, force_level_refresh| {
            hold(
                slot,
                record,
                &view,
                HoldFor::Drain {
                    same_key,
                    force_level_refresh,
                },
            )
        };
        with_registry(|r| {
            insert(r);
            let located = find(r, &view);
            r.show(slot, &view, &located);
            r.show(another, &view, &located);
        });
        let order = || with_registry(|r| collect_slots_showing(&[address], &r.by_address));
        assert!(matches!(drain(true, false), Hold::Unchanged));
        assert_eq!(order(), [slot, another]);
        assert!(matches!(drain(true, true), Hold::Make(..)));
        assert_eq!(order(), [another, slot]);
        assert!(matches!(drain(false, false), Hold::Make(..)));
        assert!(matches!(
            hold(slot, record, &view, HoldFor::Write),
            Hold::Make(..)
        ));

        with_registry(|r| r.by_handle.get_mut(&slot).unwrap().resolved[4] = 2);
        assert!(matches!(drain(true, false), Hold::Make(..)));
        let hosted = with_registry(|r| r.entries[&address].hosted.clone());
        hosted.ready.store(false, Relaxed);
        assert!(matches!(drain(true, false), Hold::Make(..)));
        hosted.set_sent(1);
        held().insert(
            slot,
            Held {
                key: record,
                hosted,
                started: 0,
                frame: 0,
                due: false,
                nothing: false,
            },
        );
        HOLDING.fetch_add(1, Relaxed);
        assert!(matches!(drain(true, false), Hold::Keep));
        held().get_mut(&slot).unwrap().due = true;
        assert!(matches!(drain(true, false), Hold::Make(..)));
        assert!(!held().contains_key(&slot));

        with_registry(|r| {
            let displayed = r.by_handle.remove(&slot).unwrap();
            let location = r
                .by_address
                .get(&address)
                .unwrap()
                .iter()
                .position(|(h, _)| *h == slot)
                .unwrap();
            let (_, previous) = r.by_address.get_mut(&address).unwrap().remove(location);
            r.lingering.insert(slot, (displayed, previous));
        });
        assert!(matches!(drain(true, false), Hold::Make(..)));
        with_registry(|r| {
            r.remove_entry(address);
            insert(r);
        });
        assert!(matches!(drain(true, false), Hold::Make(..)));
        with_registry(|r| {
            r.forget_slot(slot);
            r.forget_slot(another);
            r.remove_entry(address);
        });
    }

    #[test]
    fn rebind_updates_the_resource_and_view_without_losing_other_slots() {
        let mut registry = Registry::default();
        let make = || Arc::new(Hosted::described(Default::default(), [0; 14], MIP_HANDLE));
        let (first, second) = (make(), make());
        let show = |this_registry: &mut Registry, slot, address, level, hosted: &Arc<Hosted>| {
            let mut descriptor = [0; 16];
            descriptor[10] = address;
            descriptor[4] = level;
            let resource_view = View::placed(false, [0; 14], descriptor);
            let located = Found {
                texture: Ok((hosted.clone(), [0; 10])),
                miss: None,
                clamped: false,
            };
            this_registry.show(slot, &resource_view, &located);
        };
        show(&mut registry, 1, 4096, 0, &first);
        show(&mut registry, 1, 4096, 1, &second);
        assert_eq!(registry.by_handle[&1].view[4], 1);
        assert_eq!(registry.by_address[&4096].len(), 1);
        assert!(Arc::ptr_eq(&registry.by_address[&4096][0].1, &second));
        assert_eq!(Arc::strong_count(&first), 1);
        show(&mut registry, 2, 4096, 0, &first);
        show(&mut registry, 1, 4096, 2, &first);
        assert_eq!(registry.by_handle[&1].view[4], 2);
        assert_eq!(collect_slots_showing(&[4096], &registry.by_address), [2, 1]);
        assert!(Arc::ptr_eq(&registry.by_address[&4096][1].1, &first));
        assert_eq!(Arc::strong_count(&second), 1);
        show(&mut registry, 1, 8192, 0, &first);
        assert_eq!(registry.by_address[&4096][0].0, 2);
        assert_eq!(registry.by_address[&8192][0].0, 1);
        registry.forget_slot(1);
        assert!(!registry.by_address.contains_key(&8192));
        assert_eq!(registry.by_handle.len(), 1);
    }
}

#[cfg(test)]
mod slots_showing_batch_tests {
    use std::collections::BTreeMap;

    use super::{collect_slots_showing, distinct_drain_requests, distinct_handles};

    #[test]
    fn a_forced_refresh_takes_a_slot_from_the_mirrors_of_its_drain() {
        let mut mirrors = vec![5, 2, 5, 3];
        let mut remakes = vec![2, 7, 3, 7];
        distinct_drain_requests(&mut mirrors, &mut remakes);
        assert_eq!(mirrors, [5]);
        assert_eq!(remakes, [2, 7, 3]);

        let mut mirrors = vec![9, 4, 9, 1];
        let mut remakes = Vec::new();
        distinct_drain_requests(&mut mirrors, &mut remakes);
        assert_eq!(mirrors, [9, 4, 1]);
        assert!(remakes.is_empty());
    }

    #[test]
    fn drain_requests_are_distinct_in_first_seen_order_only_within_one_drain() {
        let mut mirrors = vec![5, 2, 5, 3];
        let mut remakes = vec![2, 7, 3, 7];
        distinct_handles(&mut mirrors, Some(&mut remakes));
        assert_eq!(mirrors, [5, 2, 3]);
        assert_eq!(remakes, [7]);

        let mut ordered = vec![0, 0, 4, 6, 6, 8];
        distinct_handles(&mut ordered, None);
        assert_eq!(ordered, [0, 4, 6, 8]);

        let mut following = vec![7, 5, 7];
        distinct_handles(&mut following, None);
        assert_eq!(following, [7, 5]);

        let mut burst = (0..6904).map(|index| index % 2048).collect::<Vec<u64>>();
        let mut more = vec![2047, 3072, 0, 4096, 3072];
        distinct_handles(&mut burst, Some(&mut more));
        assert!(burst.into_iter().eq(0..2048));
        assert_eq!(more, [3072, 4096]);
    }

    #[test]
    fn collects_distinct_slots_across_addresses_and_skips_duplicates() {
        let mut by_address: BTreeMap<u64, Vec<(u64, ())>> = BTreeMap::new();
        by_address.insert(0x1000, vec![(11, ()), (12, ())]);
        by_address.insert(0x2000, vec![(12, ()), (13, ())]);
        by_address.insert(0x3000, vec![(14, ())]);

        let slots = collect_slots_showing(&[0x1000, 0x9999, 0x2000, 0x1000], &by_address);
        assert_eq!(slots, vec![11, 12, 13]);
        assert!(collect_slots_showing(&[], &by_address).is_empty());
    }
}

/// `len` bytes of the upload memory the registry's copies are cut from: the
/// pooled upload buffer, the offset in it, where the CPU writes them (`crate::mips`).
pub(crate) fn upload_memory(length: u64) -> Option<(Arc<PooledUpload>, u64, *mut u8)> {
    upload_then(length, |_| true, |_, cut| cut)
}

/// The memory `[start, start + len)` holds no texture any more: the entries
/// starting there leave the registry, their queued uploads are dropped,
/// and the slots showing textures of the range show released textures from
/// here on ([`linger`], from the next drain). The entries removed.
fn release(begin: u64, length: u64, reason: usize) -> u64 {
    if length == 0 {
        return 0;
    }
    add(reason, 1);
    let finish = begin.saturating_add(length);
    // The staged views' entries of every view written of the range end,
    // whether or not the registry has an entry there.
    crate::descriptor::stage::left(begin, finish);
    with_registry(|r| {
        let mut missing: Vec<u64> = r.entries.range(begin..finish).map(|(a, _)| *a).collect();
        if !r.waiting.is_empty() && finish > HANDLE {
            if length == 1 {
                if missing.is_empty() && r.waiting.contains_key(&begin) {
                    missing.push(begin);
                }
            } else {
                let mut extra = Vec::new();
                for &lookup_key in r.waiting.keys() {
                    if (begin..finish).contains(&lookup_key)
                        && missing.binary_search(&lookup_key).is_err()
                    {
                        extra.push(lookup_key);
                    }
                }
                missing.extend(extra);
            }
        }
        for item in &missing {
            r.remove_entry(*item);
            told(*item);
        }
        add(REMOVED, missing.len() as u64);
        if r.entries
            .range(begin.saturating_sub(r.max_size)..begin)
            .any(|(a, e)| e.shape.meets(*a, begin, finish))
        {
            add(OVERLAP_LEFT, 1);
        }
        let addresses: Vec<u64> = r.by_address.range(begin..finish).map(|(a, _)| *a).collect();
        let mut unbind = Vec::new();
        for this_address in addresses {
            for (raw_handle, hosted) in r.by_address.remove(&this_address).unwrap_or_default() {
                if let Some(displayed) = r.by_handle.remove(&raw_handle) {
                    r.lingering.insert(raw_handle, (displayed, hosted.clone()));
                }
                unbind.push((raw_handle, hosted));
            }
        }
        with_queue(|q| {
            // Before the memory goes: a read of it that has not ended is
            // thrown away (`read_late`), and none starts.
            let mut freed = 0;
            for upload in q
                .uploads
                .iter()
                .filter(|upload| (begin..finish).contains(&upload.late.address))
            {
                let Some(raw_bytes) = drop_for_release(&upload.late.state, &upload.late.settled)
                else {
                    continue;
                };
                freed += raw_bytes;
                add(DROPPED, 1);
            }
            q.bytes = q.bytes.saturating_sub(freed);
            q.unbind.extend(unbind);
        });
        missing.len() as u64
    })
}

impl Queue {
    fn latest(&self, hosted: &Arc<Hosted>) -> Option<&Pending> {
        self.uploads
            .get(hosted.last_upload.load(Relaxed))
            .filter(|upload| Arc::ptr_eq(&upload.late.hosted, hosted))
    }

    fn push_upload(&mut self, late: Arc<Late>, frame: u64, drain_only: bool) -> bool {
        let behind_deferred = self
            .latest(&late.hosted)
            .is_some_and(|value| value.drain_only || value.behind_deferred);
        late.hosted.last_upload.store(self.uploads.len(), Relaxed);
        self.uploads.push(Pending {
            late,
            drain_only,
            behind_deferred,
            frame,
        });
        !(drain_only || behind_deferred)
    }

    /// Only the newest upload for this texture can cover a later write:
    /// an older Waiting entry can precede a copy that already read stale
    /// bytes. The state lock orders the completed write before begin_read.
    /// If the reader claimed it first, append a successor in copy order.
    fn own_write(
        &mut self,
        address: u64,
        hosted: &Arc<Hosted>,
        shape: &Arc<Shape>,
        background: bool,
    ) -> Option<Arc<Late>> {
        let mut dispatch = background;
        if background && let Some(last) = self.latest(hosted) {
            // A shader copy-back can still be writing. A worker snapshot
            // copied after the drain's newer snapshot would roll it back.
            dispatch = !(last.drain_only || last.behind_deferred);
            if (dispatch || last.drain_only)
                && last.late.address == address
                && matches!(*last.late.state(), Bytes::Waiting)
            {
                return None;
            }
        }
        hosted.queued.fetch_add(1, Relaxed);
        let late = Late::new(hosted.clone(), shape.clone(), address);
        let send = dispatch.then(|| late.clone());
        self.push_upload(late, frame::current(), !dispatch);
        send
    }
}

/// A write of the layer's own into title memory `[at, at + len)`
/// (`crate::watch::writing`): an entry whose range it meets is counted and
/// uploaded again at the next drain. `at` may be the pager's CPU window.
pub(crate) fn ours(location: usize, length: usize, background: bool) {
    ours_with(location, length, background, send_late);
}

fn ours_with(location: usize, length: usize, background: bool, mut send: impl FnMut(&Arc<Late>)) {
    if length == 0 {
        return;
    }
    let mut dispatch = Vec::new();
    for origin in [Some(location), streamed::alias(location)]
        .into_iter()
        .flatten()
    {
        let (begin, finish) = (origin as u64, (origin as u64).saturating_add(length as u64));
        with_registry(|r| {
            let hit = r.meeting(begin, finish);
            if hit.is_empty() {
                return;
            }
            with_queue(|q| {
                for item in hit {
                    let Some(record) = r.entries.get(&item) else {
                        continue;
                    };
                    add(OWN_WRITES, 1);
                    // Followed until the entry has a later event or leaves.
                    #[cfg(feature = "diagnostics")]
                    follow(
                        OWN_WRITE,
                        (item, record.serial),
                        None,
                        frame::current(),
                        format!("write {begin:#x}+{:#x}", finish - begin),
                    );
                    if let Some(late) = q.own_write(item, &record.hosted, &record.shape, background)
                    {
                        dispatch.push(late);
                    }
                }
            });
        });
    }
    // Placement can hold EVENT above REGISTRY -> QUEUE -> Late.state.
    // No event, registry, queue or state lock across channel startup/send.
    // If release or the drain won the race, begin_read rejects this Arc.
    for late in dispatch {
        send(&late);
    }
}

#[cfg(test)]
mod reader_shard_tests {
    use super::*;

    fn late(address: u64) -> Arc<Late> {
        let lookup_key = [3, 0, 0, 0, 64, 0, 64, 0x10001, 28, 1, 0, 1, 0, 0];
        Late::new(
            Hosted::for_test(0),
            Arc::new(make_shape(&lookup_key, 0, false).unwrap()),
            address,
        )
    }

    #[test]
    fn texture_reader_sizing_and_routing() {
        assert_eq!(texture_threads(12, None), 2);
        assert_eq!(texture_threads(16, None), 4);
        assert_eq!(texture_threads(32, None), 4);
        assert_eq!(texture_threads(12, Some(" 1 ")), 1);
        assert_eq!(texture_threads(12, Some("8")), 8);
        for invalid in ["0", "9", "bogus"] {
            assert_eq!(texture_threads(12, Some(invalid)), 2);
        }
        assert_eq!(shard_index(u64::MAX, 0), 0);
        assert_eq!(shard_index(u64::MAX, 8), 1);
        for total in 1..=8 {
            for page in [0, 0x1000, 0x1000_0000, 1 << 48, u64::MAX & !0xfff] {
                let index = shard_index(page, total);
                assert!(index < total);
                assert_eq!(shard_index(page + 0xfff, total), index);
            }
        }
    }

    #[test]
    fn texture_shards_spread_aligned_addresses_across_available_readers() {
        for expected in [
            &[10, 6][..],
            &[6, 5, 5],
            &[6, 2, 4, 4],
            &[0, 1, 2, 2, 6, 1, 2, 2],
        ] {
            let mut hits = vec![0; expected.len()];
            for index in 0..16 {
                hits[shard_index(0x1000_0000 + index * 0x1_0000, expected.len())] += 1;
            }
            assert_eq!(hits, expected);
        }
    }

    #[test]
    fn texture_shards_keep_each_address_in_send_order() {
        let shards = [Shard::default(), Shard::default()];
        let (left, right, c) = (0x1000_0000, 0x1001_0000, 0x1006_0000);
        let events = [left, right, c, left, right, left].map(late);
        for event in &events {
            shards[shard_index(event.address, shards.len())].push(event.clone());
        }
        for (index, expected) in [(1, &[0, 2, 3, 5][..]), (0, &[1, 4][..])] {
            assert_eq!(shards[index].waiting.lock().unwrap().len(), expected.len());
            for &item in expected {
                assert!(Arc::ptr_eq(&shards[index].pop(), &events[item]));
            }
        }
    }

    #[test]
    fn a_reader_panic_hands_the_read_back_to_the_drain() {
        let quiet = late(0x1000);
        read_on_reader(&quiet, || assert!(quiet.begin_read(false)));
        assert!(matches!(*quiet.state(), Bytes::Reading));

        let failed = late(0x2000);
        read_on_reader(&failed, || {
            assert!(failed.begin_read(false));
            panic!("simulated reader failure");
        });
        assert!(matches!(*failed.state(), Bytes::Waiting));
        assert!(failed.begin_read(true));

        let released = late(0x3000);
        read_on_reader(&released, || {
            assert!(released.begin_read(false));
            drop_for_release(&released.state, &released.settled);
            panic!("simulated reader failure");
        });
        assert!(matches!(*released.state(), Bytes::Dropped));
        assert!(!released.begin_read(true));
    }

    #[test]
    fn a_waiting_drain_wakes_when_a_reader_panics() {
        let event = late(0x1000);
        let (started, reading) = std::sync::mpsc::sync_channel(0);
        let (resume, go) = std::sync::mpsc::sync_channel::<()>(0);
        let reader = {
            let event = event.clone();
            std::thread::spawn(move || {
                read_on_reader(&event, || {
                    assert!(event.begin_read(false));
                    started.send(()).unwrap();
                    go.recv().unwrap();
                    panic!("simulated reader failure");
                })
            })
        };
        reading.recv().unwrap();
        let drain = {
            let event = event.clone();
            std::thread::spawn(move || event.begin_read(true))
        };
        resume.send(()).unwrap();
        assert!(drain.join().unwrap());
        reader.join().unwrap();
        assert!(matches!(*event.state(), Bytes::Reading));
    }
}

#[cfg(test)]
mod own_write_tests {
    use super::*;

    fn shape() -> Arc<Shape> {
        let lookup_key = [3, 0, 0, 0, 64, 0, 64, 0x10001, 28, 1, 0, 1, 0, 0];
        Arc::new(make_shape(&lookup_key, 0, false).unwrap())
    }

    #[test]
    fn release_before_dispatch_and_storage_switch_off() {
        // Isolate the global registry, queue and once-read environment.
        const CHILD: &str = "VELO_TEST_STORAGE_WRITE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "texevents::own_write_tests::release_before_dispatch_and_storage_switch_off",
                ])
                .env(CHILD, "1")
                .env("VELO_TEXEVENTS_OURS_ASYNC", "0")
                .output()
                .unwrap();
            assert!(
                child.status.success()
                    && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
                "{child:?}"
            );
            return;
        }
        let shape = shape();
        let memory = vec![0u8; shape.size];
        let location = memory.as_ptr() as usize;
        let for_test_result = Hosted::for_test(0);
        handle_shows(
            location as u64,
            for_test_result.title,
            0,
            shape.clone(),
            for_test_result.clone(),
        );
        let mut sends = 0;
        ours_with(location + 1, 1, true, |late| {
            sends += 1;
            assert!(Arc::ptr_eq(&late.hosted, &for_test_result));
            // Re-enter both locks before handing the Arc to the worker.
            ours(location, 1, true);
            assert_eq!(for_test_result.queued.load(Relaxed), 1);
            assert_eq!(release(location as u64, 1, RELEASES), 1);
            send_late(late);
            assert!(!late.begin_read(false));
        });
        assert_eq!(sends, 1);
        assert_eq!(take().unwrap().uploads.len(), 1);
        assert_eq!(for_test_result.queued.load(Relaxed), 0);

        let replacement = Hosted::for_test(0);
        handle_shows(
            location as u64,
            replacement.title,
            0,
            shape,
            replacement.clone(),
        );
        for index in 1..=3 {
            crate::storage_wrote(location, 1);
            assert_eq!(replacement.queued.load(Relaxed), index);
            with_queue(|q| {
                assert_eq!(q.uploads.len(), index as usize);
                assert!(
                    q.uploads
                        .iter()
                        .all(|p| p.drain_only && matches!(*p.late.state(), Bytes::Waiting))
                );
            });
        }
        release(location as u64, 1, RELEASES);
        assert_eq!(take().unwrap().uploads.len(), 3);
        assert_eq!(replacement.queued.load(Relaxed), 0);
    }

    #[test]
    fn waiting_writes_share_one_dispatch_but_replacements_and_drain_only_writes_do_not() {
        let (mut q, h, shape) = (Queue::default(), Hosted::for_test(0), shape());
        let first = q.own_write(1, &h, &shape, true).unwrap();
        assert!(q.own_write(1, &h, &shape, true).is_none());
        assert_eq!(h.queued.load(Relaxed), 1);
        assert!(q.own_write(1, &Hosted::for_test(0), &shape, true).is_some());
        drop_for_release(&first.state, &first.settled);
        assert!(!first.begin_read(false));
        assert!(q.own_write(1, &h, &shape, true).is_some());
        for _ in 0..2 {
            assert!(q.own_write(1, &h, &shape, false).is_none());
        }
        assert_eq!(h.queued.load(Relaxed), 4);
        assert_eq!(q.uploads.len(), 5);
    }

    #[test]
    fn storage_cannot_overtake_a_deferred_write_even_across_placement() {
        let (mut q, h, shape) = (Queue::default(), Hosted::for_test(0), shape());
        assert!(q.own_write(1, &h, &shape, false).is_none());
        assert!(q.own_write(1, &h, &shape, true).is_none());
        assert_eq!(q.uploads.len(), 1);
        assert!(q.uploads[0].late.begin_read(true));
        assert!(q.own_write(1, &h, &shape, true).is_none());
        assert!(q.uploads[1].drain_only);
        q.push_upload(Late::new(h.clone(), shape.clone(), 1), 0, false);
        assert!(q.own_write(1, &h, &shape, true).is_none());
        assert!(q.uploads[3].drain_only);
        // Reusing the old index after a drain must not inherit the barrier.
        q.uploads.clear();
        for _ in 0..4 {
            q.own_write(1, &Hosted::for_test(0), &shape, false);
        }
        assert!(q.own_write(1, &h, &shape, true).is_some());
    }

    #[test]
    fn a_read_queued_behind_a_drain_only_read_stays_with_the_drain() {
        let (mut q, h, shape) = (Queue::default(), Hosted::for_test(0), shape());
        assert!(q.push_upload(Late::new(h.clone(), shape.clone(), 1), 0, false));
        assert!(q.own_write(1, &h, &shape, false).is_none());
        assert!(q.uploads[1].drain_only);
        assert!(!q.push_upload(Late::new(h.clone(), shape.clone(), 1), 0, false));
        assert!(!q.push_upload(Late::new(h.clone(), shape.clone(), 1), 0, false));
        assert!(q.push_upload(Late::new(Hosted::for_test(0), shape.clone(), 1), 0, false));
    }

    #[test]
    fn a_read_that_unwinds_gives_its_reserved_bytes_back_once() {
        thread_local! {
            static UNDONE: std::cell::Cell<(u64, u64, u32)> = const { std::cell::Cell::new((0, 0, 0)) };
        }
        fn note(epoch: u64, raw_bytes: u64) {
            UNDONE.with(|u| u.set((epoch, raw_bytes, u.get().2 + 1)));
        }
        let unwound = std::panic::catch_unwind(|| {
            let _reserved = Reservation {
                epoch: 3,
                bytes: 64,
                undo: note,
            };
            panic!("a reader panics mid read");
        });
        assert!(unwound.is_err());
        assert_eq!(UNDONE.with(std::cell::Cell::get), (3, 64, 1));
        let mut settled = Reservation {
            epoch: 4,
            bytes: 64,
            undo: note,
        };
        settled.bytes = 0;
        drop(settled);
        assert_eq!(UNDONE.with(std::cell::Cell::get), (3, 64, 1));
    }

    #[test]
    fn write_during_read_gets_a_later_copy_even_if_the_old_reader_finishes_last() {
        let (mut q, h, shape) = (Queue::default(), Hosted::for_test(0), shape());
        let first = q.own_write(1, &h, &shape, true).unwrap();
        let (started, reading) = std::sync::mpsc::channel();
        let (finish, wait) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            assert!(first.begin_read(false));
            started.send(()).unwrap();
            wait.recv().unwrap();
            assert!(settle_reading(
                &first.state,
                &first.settled,
                Bytes::Read(None, 1),
                1,
                false,
                |_| {}
            ));
        });
        reading.recv().unwrap();
        let following = q.own_write(1, &h, &shape, true).unwrap();
        assert!(q.own_write(1, &h, &shape, true).is_none());
        assert!(following.begin_read(true));
        assert!(settle_reading(
            &following.state,
            &following.settled,
            Bytes::Read(None, 2),
            0,
            true,
            |_| {}
        ));
        finish.send(()).unwrap();
        reader.join().unwrap();
        assert_eq!(q.uploads.len(), 2);
        assert!(matches!(*q.uploads[0].late.state(), Bytes::Read(_, 1)));
        assert!(matches!(*q.uploads[1].late.state(), Bytes::Read(_, 2)));
        assert!(q.own_write(1, &h, &shape, true).is_some());
    }

    #[test]
    fn freed_written_clears_freed_hold() {
        const CHILD: &str = "VELO_TEST_FREED_WRITTEN_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "texevents::own_write_tests::freed_written_clears_freed_hold",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                child.status.success()
                    && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
                "{child:?}"
            );
            return;
        }
        let raw_handle = 0xDEAD_BEEF_1234_5678u64;
        let earlier = FREED_COUNT.load(Relaxed);
        freed().insert(
            raw_handle,
            Freed {
                began: 1,
                frame: 1,
                showed: Hosted::for_test(0),
            },
        );
        FREED_COUNT.fetch_add(1, Relaxed);
        assert!(freed_held(raw_handle, None, false));
        freed_written(raw_handle);
        assert!(!freed_held(raw_handle, None, false));
        assert_eq!(FREED_COUNT.load(Relaxed), earlier);
        freed_written(raw_handle);
        assert_eq!(FREED_COUNT.load(Relaxed), earlier);
    }
}

/// Why the video write-back did nothing (`tex_bink_writeback_frame_planes`,
/// read by the front end's detour after the function ran).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoSkip {
    /// The player has no plane textures of its own (byte player+408 is not
    /// 0): it decodes nothing and no texture is drawn.
    NoTextures,
    /// The player is not playing (byte player+452 is not 9): no frame is
    /// decoded.
    NotPlaying,
    /// The set index (player+108) is past the sets a player has.
    SetIndex,
}

/// The write-back did nothing, and why (counted).
pub fn video_skipped(reason: VideoSkip) {
    add(
        match reason {
            VideoSkip::NoTextures => VIDEO_SKIP_NO_TEXTURES,
            VideoSkip::NotPlaying => VIDEO_SKIP_NOT_PLAYING,
            VideoSkip::SetIndex => VIDEO_SKIP_SET,
        },
        1,
    );
}

/// An upload into a title texture object's host copy, which the lists'
/// state tracking moves ([`take_objects`]).
pub(crate) struct ObjectUpload {
    pub(crate) host: Arc<HostTexture>,
    /// The pooled upload memory, and per subresource the footprint of its bytes
    /// in it.
    pub(crate) buffer: Arc<PooledUpload>,
    pub(crate) copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for ObjectUpload {}

/// What last filled the host copies of the textures at an address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
enum Fill {
    /// A host copy was made, filled from what the memory holds (what the
    /// texture's last event left there).
    #[default]
    Made,
    /// The last Unmap closing locks of which one may have written.
    Unmap,
    /// The video write-back of plane `plane` (Y, cR, cB, A, H) of set `set`.
    Video { plane: u32, set: u32 },
}

/// The texture memory at an address, by its window-B address: what its last
/// event read.
#[derive(Default)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
struct Filled {
    fill: Fill,
    /// Whether an event of the title's (an Unmap after a write, a video
    /// write-back) has filled the memory: only then does a host copy made
    /// later take its contents from it and count as fed.
    told: bool,
    /// The first title level the last event showed (0: all), and the pieces
    /// of the memory that hold its levels ([`runs`]; none: all `size`).
    from: u32,
    runs: Vec<(u64, u64)>,
    /// Events at the address so far.
    events: u64,
    /// The bytes the last event's textures take (the runs lie in them),
    /// the hash of the runs read (with the check), its frame, and the frame
    /// of the last check at a use.
    size: usize,
    hash: Option<blake3::Hash>,
    frame: u64,
    checked: u64,
}

/// How a title texture is detiled into its host copy: for the host copy it
/// was worked out for.
struct Fed {
    host: Weak<HostTexture>,
    layout: velo_formats::texture::Layout,
    /// By the first level uploaded (0: all).
    footprints: Vec<(u32, Arc<Footprints>)>,
}

/// A title texture's lock pairing: the frames of the Maps open (oldest
/// first; an Unmap closes the newest), and whether a lock among them may
/// have written.
#[derive(Default)]
struct Open {
    maps: Vec<u64>,
    written: bool,
    /// A lock among them stated a mode that may write (an Unmap with no
    /// mode is taken as a write for a texture the title fills only).
    stated: bool,
}

impl Open {
    /// Whether a Map open now is recent: not one kept by its title.
    fn recent(&self, frame: u64) -> bool {
        self.maps
            .last()
            .is_some_and(|&mapping| mapping + KEPT_OPEN >= frame)
    }
}

/// Frames after which a Map still open is taken for one its title keeps
/// (a pointer kept for reading; not read in the title): an Unmap after a
/// write whose remaining open Maps are all older is then the event
/// although they stay open (counted).
const KEPT_OPEN: u64 = 2;

#[derive(Default)]
struct Objects {
    filled: BTreeMap<u64, Filled>,
    /// By resource.
    fed: FastMap<usize, Fed>,
    /// By resource: Maps not yet closed by an Unmap.
    open: FastMap<usize, Open>,
    /// Each video player's set at its last write-back.
    last_set: FastMap<usize, u32>,
    /// With diagnostics: what is known of each title texture, by resource.
    #[cfg(feature = "diagnostics")]
    seen: FastMap<usize, Seen>,
}

static OBJECTS: Mutex<Option<Objects>> = Mutex::new(None);

fn with_objects<R>(callback: impl FnOnce(&mut Objects) -> R) -> R {
    let mut objects = OBJECTS.lock().unwrap_or_else(|error| error.into_inner());
    callback(objects.get_or_insert_with(Objects::default))
}

/// Whether a host copy has ever been fed by an event: until then
/// [`serves`] answers without a lock.
static ANY_FED: AtomicBool = AtomicBool::new(false);

/// The lock mode `title_tex_lock` +60 calls read (`tex_lock` never passes it
/// to Map).
const READ_LOCK: u8 = 1;

thread_local! {
    /// The mode of the lock `tex_unlock` is closing on this thread (0:
    /// none): the detour in `apps/velo` `hooks.rs` leaves it for the
    /// Unmap the function makes.
    static UNLOCKING: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// The calling thread enters `tex_unlock` 0x144E8ABE0 with a lock of
/// `mode` (`title_tex_lock` +60: 1 read, 2 write, 3 read-write, 4 discard,
/// 5 no-overwrite), or (`None`) has left it. The Unmap it makes takes the
/// mode ([`object_unmapped`]).
pub fn unlocking(chosen_mode: Option<u8>) {
    UNLOCKING.set(chosen_mode.unwrap_or(0));
}

/// What is known of a title texture (diagnostics: `crate::resource::describe_at`,
/// the check's names).
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Seen {
    creation: Option<crate::resource::Creation>,
    /// The title's return chain at its creation.
    chain: [u64; crate::writers::DEPTH],
    maps: u64,
    /// Unmaps of a read lock, of a lock that may write, with no mode.
    unmaps: [u64; 3],
    /// Uploads at its events (its making included), and the frame of the
    /// last.
    fills: u64,
    filled: u64,
    /// The bytes of its last fill's read that were not there.
    missing: u64,
}

/// Diagnostics: a title texture as [`Seen`] has it.
#[cfg(feature = "diagnostics")]
pub(crate) fn seen(resource: This) -> String {
    let frame = frame::current();
    with_objects(|o| match o.seen.get(&(resource as usize)) {
        None => "nothing seen of it".into(),
        Some(s) => format!(
            "created {} (the title's return chain {}), maps {} ({} open), unmaps of a read lock {}, of a lock that \
             may write {}, with no lock mode {}, uploads at its events {} (the last {} frames ago)",
            s.creation
                .map_or("before the texture events", |this_creation| this_creation
                    .name()),
            crate::writers::chain_text(&s.chain),
            s.maps,
            o.open
                .get(&(resource as usize))
                .map_or(0, |value| value.maps.len()),
            s.unmaps[0],
            s.unmaps[1],
            s.unmaps[2],
            s.fills,
            if s.fills > 0 {
                frame.saturating_sub(s.filled)
            } else {
                0
            },
        ),
    })
}

/// A title texture was created (`kind`); counted if the title fills it.
pub(crate) fn object_created(resource: This, category: crate::resource::Creation) {
    if resource::title_fills(resource) {
        add(OBJECT_CREATED + category.index(), 1);
    }
    // A new object of the title's at this memory: what an earlier object's
    // events said of the bytes there says nothing of this one's (seen in a run:
    // streamed textures created where another object had been filled by an
    // event were taken as filled at their making).
    if category != crate::resource::Creation::PlacedView {
        if let Some((memory, _)) = resource::texture_memory(resource) {
            with_objects(|o| {
                o.filled.remove(&(memory as u64));
            });
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let chain = crate::writers::title_chain();
        with_objects(|o| {
            o.seen.insert(
                resource as usize,
                Seen {
                    creation: Some(category),
                    chain,
                    ..Seen::default()
                },
            );
        });
    }
}

/// The title released texture `resource`: what was kept for it goes.
pub(crate) fn object_released(resource: This) {
    with_objects(|o| {
        let lookup_key = resource as usize;
        o.fed.remove(&lookup_key);
        o.open.remove(&lookup_key);
        #[cfg(feature = "diagnostics")]
        o.seen.remove(&lookup_key);
    });
}

/// A Map of texture `resource` gave the title its memory.
pub(crate) fn object_mapped(resource: This) {
    let frame = frame::current();
    with_objects(|o| {
        o.open
            .entry(resource as usize)
            .or_default()
            .maps
            .push(frame);
        #[cfg(feature = "diagnostics")]
        if let Some(s) = o.seen.get_mut(&(resource as usize)) {
            s.maps += 1;
        }
    });
}

/// The title unmapped texture `resource`. The last Unmap of the Maps open
/// on it, if one of their locks may have written (any mode but read; an
/// Unmap with no mode, one not made by `tex_unlock`, counts as a write for a
/// texture the title fills), is the event: the texture's memory goes up
/// whole into every host copy of a texture the title fills there (its own,
/// and for the title's object at an address those of the textures views
/// placed at its memory show), ahead of the next submission's lists. Neither
/// Map nor Unmap names what was written (the Scaleform path maps every level
/// as subresource 0), so the whole texture goes, never less than was
/// written. One the host writes or wrote goes into its own host copy if a
/// lock among them stated a mode that may write ([`lock_written`]); with no
/// mode stated it is not uploaded (counted).
pub(crate) fn object_unmapped(resource: This) {
    let chosen_mode = UNLOCKING.get();
    let flagged = !resource::title_fills(resource);
    let wrote = crate::texture::host_wrote(resource as usize);
    let host_side = flagged || wrote;
    add(UNMAPS_SEEN, 1);
    match chosen_mode {
        0 => add(UNMAP_NO_MODE + usize::from(host_side), 1),
        READ_LOCK => add(UNMAP_READ, 1),
        _ => {}
    }
    let stored = chosen_mode != READ_LOCK;
    let stated = chosen_mode != 0 && chosen_mode != READ_LOCK;
    let frame = frame::current();
    let latest = with_objects(|o| {
        #[cfg(feature = "diagnostics")]
        if let Some(s) = o.seen.get_mut(&(resource as usize)) {
            s.unmaps[match chosen_mode {
                READ_LOCK => 0,
                0 => 2,
                _ => 1,
            }] += 1;
        }
        let lookup_key = resource as usize;
        match o.open.get_mut(&lookup_key) {
            // An Unmap with no Map seen: the last.
            None => Some((stored, stated)),
            Some(e) => {
                e.maps.pop();
                e.written |= stored;
                e.stated |= stated;
                let w = (e.written, e.stated);
                if e.maps.is_empty() {
                    o.open.remove(&lookup_key);
                    Some(w)
                } else if w.0 && !e.recent(frame) {
                    // The Maps left open are older than this one's: kept
                    // by their title (counted), not part of this write.
                    add(UNMAP_KEPT_OPEN, 1);
                    e.written = false;
                    e.stated = false;
                    Some(w)
                } else {
                    None
                }
            }
        }
    });
    let Some((stored, stated)) = latest else {
        add(UNMAP_NOT_LAST, 1);
        return;
    };
    if !stored {
        return;
    }
    if host_side {
        add(UNMAP_HOST, 1);
        if stated {
            lock_written(resource, chosen_mode, flagged, wrote);
        }
        return;
    }
    if !resource::evented(resource) {
        add(UNMAP_NOT_EVENTED, 1);
        return;
    }
    let Some((memory, descriptor)) = resource::texture_memory(resource) else {
        return;
    };
    add(UNMAPS_WRITTEN, 1);
    let address = memory as u64;
    let located = if resource::addressed(resource) {
        resource::textures_at(address)
    } else {
        vec![AtAddress {
            resource,
            placed: false,
            desc: descriptor,
            host: resource::host_copy_made(resource),
        }]
    };
    if feed(address, located, Fill::Unmap, &UNMAP_COUNTS, 0) == 0 {
        add(UNMAP_NO_HOST, 1);
    }
}

/// The last Unmap of texture `resource` after a lock whose mode may write
/// (`mode`, the closing one's), of a texture whose contents are the host's
/// by its flags (`flagged`: target or unordered access) or because a host
/// copy or resolve wrote it (`wrote`). The lock is the title's statement
/// that the texture's memory holds its contents now, whoever wrote it
/// before: the memory goes up whole into the texture's own host copy, ahead
/// of the next submission's lists (`Host::object_send` moves the copy from
/// the state the queue leaves it in to the copy state and back), and from
/// now on a host copy made after such an event is filled from the memory
/// at its making (`crate::resource::follow_locks`). The texture stays the
/// host's otherwise: the host wrote it stays said (a copy into it recorded
/// before this Unmap and submitted after it lands after this upload, as on
/// the console).
///
/// What the layer cannot know: which bytes the lock wrote. Where a GPU
/// writer (a draw, dispatch or host copy) wrote bytes the CPU did not write
/// again, title memory does not hold them and the upload replaces them with
/// what the memory held. Counted with diagnostics as a list that recorded
/// the texture in a write state since its last such upload (a barrier into
/// a write state with no writer behind it counts too), the first named.
/// Depth and multisampled textures are left out
/// ([`crate::resource::lock_excluded`]).
fn lock_written(resource: This, mode: u8, flagged: bool, wrote: bool) {
    let Some((memory, descriptor)) = resource::texture_memory(resource) else {
        return;
    };
    if let Some(why) = resource::lock_excluded(resource) {
        add(LOCK_EXCLUDED, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::debug!(
                resource = ?resource,
                shape = %crate::resource::shape(resource),
                mode,
                "texture events: a lock wrote a {why} texture the host writes; not uploaded (left out by design)"
            );
        }
        return;
    }
    let first = resource::follow_locks(resource);
    let address = memory as u64;
    // Recorded before the host copy is looked for: one made from here on is
    // filled from this memory at its making (`object_made`).
    with_objects(|o| {
        let or_default_result = o.filled.entry(address).or_default();
        or_default_result.fill = Fill::Unmap;
        or_default_result.told = true;
    });
    let host = resource::host_copy_made(resource);
    if wrote {
        add(LOCK_OF_HOST_WROTE, 1);
    }
    #[cfg(feature = "diagnostics")]
    let list_wrote = host
        .as_ref()
        .is_some_and(|this_host| this_host.take_list_write());
    #[cfg(not(feature = "diagnostics"))]
    let list_wrote = false;
    if first {
        static NAMED: AtomicU64 = AtomicU64::new(0);
        if NAMED.fetch_add(1, Relaxed) < 64 {
            #[cfg(feature = "diagnostics")]
            let seen = seen(resource);
            #[cfg(not(feature = "diagnostics"))]
            let seen = "(its creation chain: diagnostics builds)";
            tracing::debug!(
                resource = ?resource,
                at = format_args!("{address:#x}"),
                shape = %crate::resource::shape(resource),
                condition = match (flagged, wrote) {
                    (true, true) => "its flags (target or unordered access) and a host copy or resolve into it",
                    (true, false) => "its flags (target or unordered access)",
                    _ => "a host copy or resolve into it (host_wrote)",
                },
                mode,
                host_copy = %host.as_ref().map_or_else(
                    || "none yet (its making fills it)".to_string(),
                    |h| format!("made, in host layouts {:?}", h.layouts())
                ),
                seen = %seen,
                "texture events: the first lock that writes a texture the host writes or wrote: its lock writes go into \
                 its host copy from now on"
            );
        }
    }
    if list_wrote {
        add(LOCK_GPU_WROTE, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::warn!(
                resource = ?resource,
                shape = %crate::resource::shape(resource),
                host_wrote = wrote,
                mode,
                "texture events: a lock wrote a texture a list recorded in a write state since its last upload at a \
                 lock (or since its host copy was made): what a GPU writer left where the lock did not write is \
                 replaced by title memory's bytes"
            );
        }
    }
    let Some(host) = host else {
        add(LOCK_NO_HOST, 1);
        return;
    };
    let at_address = AtAddress {
        resource,
        placed: false,
        desc: descriptor,
        host: Some(host),
    };
    feed(address, vec![at_address], Fill::Unmap, &LOCK_COUNTS, 0);
}

/// The host copy `host` of texture `resource`, whose contents come from the
/// title's events, was just made (`crate::resource` `hosted`, under its
/// lock): it is filled whole from the texture's memory, which holds what
/// its last event left there, ahead of the next submission's lists, and is
/// fed from then on. One the host wrote is left to the host.
pub(crate) fn object_made(resource: This, host: &Arc<HostTexture>) {
    if crate::texture::host_wrote(resource as usize) {
        add(MADE_HOST_WROTE, 1);
        return;
    }
    let Some((memory, descriptor)) = resource::texture_memory(resource) else {
        return;
    };
    // Until an event of the title's has filled this memory, its making says
    // nothing of when the bytes are complete (seen in a run: streamed textures
    // made for placed views were filled at making and changed some 70 frames
    // later with no event): the copy holds zeros until the first event.
    let Some(origin) = with_objects(|o| {
        o.filled
            .get(&(memory as u64))
            .filter(|item| item.told)
            .map(|item| item.from)
    }) else {
        return;
    };
    let category = resource::creation(resource);
    add(OBJECT_MADE + category.index(), 1);
    let at_address = AtAddress {
        resource,
        placed: category == crate::resource::Creation::PlacedView,
        desc: descriptor,
        host: Some(host.clone()),
    };
    feed(
        memory as u64,
        vec![at_address],
        Fill::Made,
        &MADE_COUNTS,
        origin,
    );
}

/// Where one class of event counts its uploads: textures uploaded, their
/// bytes, and textures not uploaded, each two (by kind: a texture placed
/// views show, the title's own object).
/// `host_wrote`: whether a texture the host wrote is uploaded too (a
/// lock's write, [`lock_written`]) rather than left to the host.
struct Counts {
    textures: usize,
    bytes: usize,
    left: usize,
    host_wrote: bool,
}

const VIDEO_COUNTS: Counts = Counts {
    textures: VIDEO_TEXTURES,
    bytes: VIDEO_BYTES,
    left: VIDEO_LEFT,
    host_wrote: false,
};
const UNMAP_COUNTS: Counts = Counts {
    textures: UNMAP_TEXTURES,
    bytes: UNMAP_BYTES,
    left: UNMAP_LEFT,
    host_wrote: false,
};
const MADE_COUNTS: Counts = Counts {
    textures: MADE_TEXTURES,
    bytes: MADE_BYTES,
    left: MADE_LEFT,
    host_wrote: false,
};
const LOCK_COUNTS: Counts = Counts {
    textures: LOCK_TEXTURES,
    bytes: LOCK_BYTES,
    left: LOCK_LEFT,
    host_wrote: true,
};

/// The texture memory at `address` (window B) goes up whole, read once,
/// into the host copy of every texture of `found` (textures the title fills
/// whose memory starts there, each detiled in its own layout), ahead of the
/// next submission's lists ([`take_objects`]):
/// at the event, never deferred. Each host copy uploaded is fed from then
/// on ([`serves`]). Not uploaded (counted by kind): a texture with
/// no host copy (its making fills it), one the host wrote (unless `counts`
/// takes those: a lock's write), one with no
/// console layout, a texture made for placed views that does not take its
/// contents from this memory's events. No event is skipped as a repeat.
/// With `from` above 0 only the levels from `from` of each slice go, and
/// only their runs of the memory are read ([`runs`]; a texture whose slices
/// are not the title's goes whole). The textures uploaded.
///
/// A texture of `found` with no host copy and slots waiting for one
/// (`crate::descriptor` `WAITING`) gets its copy here, once the statement is
/// recorded and with no lock of the objects' held: its making fills it from
/// the statement ([`object_made`]) and notes it made, so the next submission
/// makes those slots and then sends the fill, both ahead of its lists.
fn feed(address: u64, located: Vec<AtAddress>, fill: Fill, counts: &Counts, origin: u32) -> usize {
    let mut unmade = Vec::new();
    let uploaded = feed_made(address, located, fill, counts, origin, &mut unmade);
    for resource in unmade {
        if resource::host_copy_stated(resource) {
            #[cfg(feature = "diagnostics")]
            crate::descriptor::MAKINGS[crate::descriptor::COPY_AT_STATEMENT].fetch_add(1, Relaxed);
        }
    }
    uploaded
}

/// [`feed`] of the textures that have a host copy; `unmade` takes those that
/// have none.
fn feed_made(
    address: u64,
    located: Vec<AtAddress>,
    fill: Fill,
    counts: &Counts,
    origin: u32,
    unmade: &mut Vec<This>,
) -> usize {
    let mut tasks = Vec::with_capacity(located.len());
    for item in located {
        let category = usize::from(!item.placed);
        let Some(host) = item.host else {
            add(counts.left + category, 1);
            unmade.push(item.resource);
            continue;
        };
        if !counts.host_wrote && crate::texture::host_wrote(item.resource as usize)
            || item.placed && !resource::evented(item.resource)
        {
            add(counts.left + category, 1);
            continue;
        }
        let lookup_key = item.resource as usize;
        let known = with_objects(|o| {
            o.fed
                .get(&lookup_key)
                .filter(|this_item| ptr::eq(this_item.host.as_ptr(), Arc::as_ptr(&host)))
                .map(|this_item| this_item.layout.clone())
        });
        let layout = known.or_else(|| {
            let layout = resource::texture_layout(&item.desc)?
                .planes
                .first()?
                .layout
                .clone();
            if layout.desc.swizzle.xor() {
                return None;
            }
            with_objects(|o| {
                o.fed.insert(
                    lookup_key,
                    Fed {
                        host: Arc::downgrade(&host),
                        layout: layout.clone(),
                        footprints: Vec::new(),
                    },
                )
            });
            Some(layout)
        });
        let Some(layout) = layout else {
            add(counts.left + category, 1);
            continue;
        };
        if origin >= layout.desc.mips {
            add(counts.left + category, 1);
            continue;
        }
        // The levels from `from` of each slice, where its slices are the
        // title's; else all of it.
        let (first, runs) = match runs(&layout, origin) {
            Some(r) => (origin, r),
            None => (0, vec![(0, layout.size)]),
        };
        let cached = with_objects(|o| {
            o.fed.get(&lookup_key).and_then(|value| {
                value
                    .footprints
                    .iter()
                    .find(|(location, _)| *location == first)
                    .map(|(_, f)| f.clone())
            })
        });
        let footprints = cached.or_else(|| {
            // SAFETY: a live resource.
            let f = Arc::new(footprints(&unsafe { host.texture.GetDesc() }, first, 0)?);
            with_objects(|o| {
                if let Some(fed) = o.fed.get_mut(&lookup_key) {
                    fed.footprints.push((first, f.clone()));
                }
            });
            Some(f)
        });
        let Some(footprints) = footprints else {
            add(counts.left + category, 1);
            continue;
        };
        tasks.push((item.resource, category, host, layout, footprints, runs));
    }
    if tasks.is_empty() {
        stated(address, fill, origin);
        return 0;
    }
    let size = tasks
        .iter()
        .map(|(_, _, _, layout, _, _)| layout.size as usize)
        .max()
        .unwrap_or(0);
    let runs = union(
        tasks
            .iter()
            .flat_map(|(.., runs)| runs.iter().copied())
            .collect(),
    );
    let is_video = matches!(fill, Fill::Video { .. });
    let mut digest = None;
    let mut fed = Vec::with_capacity(tasks.len());
    let mut pending_objects = Vec::with_capacity(tasks.len());
    let ((), _missing) = with_runs(address, size, &runs, Reader::Object, |tiled| {
        if check_on() {
            digest = Some(hash_runs(tiled, &runs));
        }
        for (resource, category, host, layout, f, _) in tasks {
            // A host copy fed already that misses an event keeps the last
            // one's contents: counted apart.
            let staging = if is_video && bink_pool_on() {
                take_video_staging(f.total).or_else(|| upload_then(f.total, |_| true, |_, cut| cut))
            } else {
                upload_then(f.total, |_| true, |_, cut| cut)
            };
            let Some((buffer, displacement, payload)) = staging else {
                add(
                    if host.fed() {
                        EVENT_LOST
                    } else {
                        counts.left + category
                    },
                    1,
                );
                continue;
            };
            if !crate::texture::detile_into(
                &layout,
                &tiled[..layout.size as usize],
                payload,
                &f.parts,
            ) {
                add(NOT_DETILED, 1);
                if host.fed() {
                    add(EVENT_LOST, 1);
                }
                continue;
            }
            let copies = f
                .parts
                .iter()
                .zip(&f.subresources)
                .map(|(piece, &sub)| {
                    let mut footprint = piece.footprint;
                    footprint.Offset += displacement;
                    (sub, footprint)
                })
                .collect();
            add(counts.textures + category, 1);
            add(counts.bytes + category, f.total);
            pending_objects.push(ObjectUpload {
                host: host.clone(),
                buffer,
                copies,
            });
            fed.push((resource, host));
        }
    });
    if !pending_objects.is_empty() {
        // Queued in a single lock acquisition before any host copy is marked fed:
        // a list that finds it fed is submitted after this upload's drain.
        with_queue(|q| q.objects.extend(pending_objects));
    }
    let uploaded = fed.len();
    if uploaded == 0 {
        stated(address, fill, origin);
        return 0;
    }
    for (_resource, host) in fed {
        if !host.feed() {
            ANY_FED.store(true, Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        {
            let frame = frame::current();
            with_objects(|o| {
                if let Some(s) = o.seen.get_mut(&(_resource as usize)) {
                    s.fills += 1;
                    s.filled = frame;
                    s.missing = _missing;
                }
            });
        }
    }
    let frame = frame::current();
    with_objects(|o| {
        let or_default_result = o.filled.entry(address).or_default();
        or_default_result.fill = fill;
        or_default_result.told |= !matches!(fill, Fill::Made);
        or_default_result.from = origin;
        or_default_result.runs = runs;
        or_default_result.events += 1;
        or_default_result.size = size;
        or_default_result.hash = digest;
        or_default_result.frame = frame;
        or_default_result.checked = 0;
    });
    uploaded
}

/// Whether an event of the title's has said the memory of texture object
/// `resource` written ([`Filled`] `told`): a host copy made from here on is
/// filled from it ([`object_made`]).
pub(crate) fn object_told(resource: This) -> bool {
    resource::texture_memory(resource).is_some_and(|(memory, _)| {
        with_objects(|o| {
            o.filled
                .get(&(memory as u64))
                .is_some_and(|value| value.told)
        })
    })
}

/// An event of the title's (`fill`, from level `from`) said the memory at
/// `address` written and no texture there was uploaded (none has a host
/// copy yet, or none could take it). The statement stands whoever heard it:
/// a host copy made from here on is filled from this memory at its making
/// ([`object_made`]), as after an event that uploaded. A texture the title
/// makes, locks, fills and unlocks before its first use is such a one.
/// Nothing is read, so the check has no hash of this event.
fn stated(address: u64, fill: Fill, origin: u32) {
    if matches!(fill, Fill::Made) {
        return;
    }
    let frame = frame::current();
    with_objects(|o| {
        let or_default_result = o.filled.entry(address).or_default();
        or_default_result.fill = fill;
        or_default_result.told = true;
        or_default_result.from = origin;
        or_default_result.runs.clear();
        or_default_result.events += 1;
        or_default_result.size = 0;
        or_default_result.hash = None;
        or_default_result.frame = frame;
        or_default_result.checked = 0;
    });
}

/// The video player wrote back the set `set` of `player`
/// (`tex_bink_writeback_frame_planes` 0x14532F140, at the end of
/// `tex_bink_decode_frame` after the decode was waited for): `planes` are
/// its present planes, (index in the set, pointer in window A). Each plane
/// is read whole at its window-B address, where the title created its
/// texture, and detiled into upload memory for every title texture there
/// that has a host copy (the title's own object, and the textures placed
/// views of its memory show); the copies go ahead of the next submission's
/// lists ([`take_objects`]). No event is skipped as a repeat.
const VIDEO_POOL_MIN_BUCKET: u64 = 64 << 10;
const VIDEO_POOL_MAX_BUCKET: u64 = 4 << 20;
const VIDEO_POOL_MAX_ENTRIES: usize = 32;
const VIDEO_POOL_MAX_BYTES: u64 = 24 << 20;

fn parse_bink_pool(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(str::trim),
        Some("0" | "off" | "OFF" | "false" | "FALSE" | "no" | "NO")
    )
}

fn bink_pool_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let bink_pool = parse_bink_pool(env::var("VELO_BINK_POOL").ok().as_deref());
        if !bink_pool {
            tracing::info!(
                "texture events: dedicated Bink video staging pool disabled (VELO_BINK_POOL=0)"
            );
        }
        bink_pool
    })
}

#[inline]
fn video_pool_bucket(size: u64) -> Option<u64> {
    if size == 0 || size > VIDEO_POOL_MAX_BUCKET {
        return None;
    }
    Some(size.max(VIDEO_POOL_MIN_BUCKET).next_power_of_two())
}

struct StagingEntry<T> {
    cap: u64,
    buf: Arc<T>,
}

/// Lock-isolated staging buffer pool for Bink video planes (`512x512` looping
/// billboards and `1080p` movies) so video write-backs never contend with the
/// main streaming `QUEUE` arena lock during allocation or detile.
///
/// Safety: reuse requires `Arc::get_mut(&mut entry.buf).is_some()`, which
/// performs an `Acquire` synchronization with the `Release` drop on the GPU
/// retirement thread, guaranteeing the prior GPU copy has completely retired.
struct StagingPool<T> {
    entries: Vec<StagingEntry<T>>,
    total_bytes: u64,
    max_entries: usize,
    max_bytes: u64,
}

impl<T> StagingPool<T> {
    const fn new(maximum_entries: usize, maximum_bytes: u64) -> Self {
        Self {
            entries: Vec::new(),
            total_bytes: 0,
            max_entries: maximum_entries,
            max_bytes: maximum_bytes,
        }
    }

    fn try_acquire(&mut self, bucket: u64) -> Option<Arc<T>> {
        for record in &mut self.entries {
            if record.cap == bucket && Arc::get_mut(&mut record.buf).is_some() {
                return Some(record.buf.clone());
            }
        }
        None
    }

    fn insert(&mut self, limit: u64, buffer: Arc<T>) {
        // Evict idle entries first if adding `cap` would exceed either bound.
        let mut i = 0;
        while i < self.entries.len()
            && (self.entries.len() >= self.max_entries
                || self.total_bytes.saturating_add(limit) > self.max_bytes)
        {
            if Arc::get_mut(&mut self.entries[i].buf).is_some() {
                let removed = self.entries.swap_remove(i);
                self.total_bytes = self.total_bytes.saturating_sub(removed.cap);
            } else {
                i += 1;
            }
        }
        if self.entries.len() < self.max_entries
            && self.total_bytes.saturating_add(limit) <= self.max_bytes
        {
            self.total_bytes += limit;
            self.entries.push(StagingEntry {
                cap: limit,
                buf: buffer,
            });
        }
    }
}

static VIDEO_STAGING: Mutex<StagingPool<PooledUpload>> = Mutex::new(StagingPool::new(
    VIDEO_POOL_MAX_ENTRIES,
    VIDEO_POOL_MAX_BYTES,
));

fn take_video_staging(size: u64) -> Option<Cut> {
    let bucket = video_pool_bucket(size)?;
    if let Some(buffer) = VIDEO_STAGING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .try_acquire(bucket)
    {
        let payload = buffer.data();
        if !payload.is_null() {
            flight::record_bink_pool(true);
            return Some((buffer, 0, payload));
        }
    }
    let host = crate::host::host()?;
    let buffer =
        crate::host::take_pooled_upload_arc(host, Pool::Upload, bucket, "bink video staging")?;
    let payload = buffer.data();
    if payload.is_null() {
        return None;
    }
    flight::record_bink_pool(false);
    VIDEO_STAGING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(bucket, buffer.clone());
    Some((buffer, 0, payload))
}

pub fn video_written(windows: Windows, player: usize, set: u32, planes: &[(u32, usize)]) {
    let _zone = velo_tracy::zone!("texture events: video planes written back");
    let began = Instant::now();
    add(VIDEO_WRITEBACKS, 1);
    if with_objects(|o| o.last_set.insert(player, set)) == Some(set) {
        add(VIDEO_SAME_SET, 1);
    }
    for &(plane, location) in planes {
        let address = windows.bound(location) as u64;
        video_plane(address, location, plane, set);
    }
    let elapsed_us = began.elapsed().as_micros() as u64;
    flight::record_bink_upload(elapsed_us);
    #[cfg(feature = "diagnostics")]
    add(VIDEO_US, elapsed_us);
}

/// One plane of [`video_written`], at window-B `address` (window-A `at`).
fn video_plane(address: u64, at: usize, plane: u32, set: u32) {
    let located = resource::textures_at(address);
    if located.is_empty() {
        add(VIDEO_NO_TEXTURE, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::warn!(
                window_b = format_args!("{address:#x}"),
                window_a = format_args!("{at:#x}"),
                plane,
                set,
                object_at_window_a = !crate::resource::textures_at(at as u64).is_empty(),
                "texture events: a video plane written back with no texture the title fills at its address"
            );
        }
        return;
    }
    if feed(
        address,
        located,
        Fill::Video { plane, set },
        &VIDEO_COUNTS,
        0,
    ) > 0
    {
        add(VIDEO_PLANES, 1);
    }
}

/// Whether `resource`'s host copy gets its contents at the title's events
/// (it is fed: [`feed`]), asked at a use (`crate::texture::used`).
/// Counted, and with the check its memory is compared, once a frame, with
/// its hash at the address's last event.
#[cfg(feature = "diagnostics")]
pub(crate) fn serves(resource: This) -> bool {
    if !ANY_FED.load(Relaxed)
        || !resource::host_copy_made(resource).is_some_and(|value| value.fed())
    {
        return false;
    }
    add(SERVED, 1);
    if check_on() {
        fed_check(resource);
    }
    true
}

/// Fed textures found changed after their event at a use, since the start:
/// video planes, other texture objects.
#[cfg(feature = "diagnostics")]
static CHANGED_ALL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The check at a use of a fed texture: its memory now against its hash at
/// the address's last event, at most once a frame per address. A
/// difference is a write after the event with no event after it, as seen
/// by a list recorded now: counted once per change, the first 16 of each
/// kind named. A texture with a Map open is not looked at (counted): its
/// event, the Unmap, is still to come. Of textures other than video planes
/// at most `OBJECT_BYTES` are hashed a frame (the rest counted).
#[cfg(feature = "diagnostics")]
fn fed_check(resource: This) {
    const OBJECT_BYTES: u64 = 64 << 20;
    static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
    static SPENT: AtomicU64 = AtomicU64::new(0);
    let Some((memory, _)) = resource::texture_memory(resource) else {
        return;
    };
    let address = memory as u64;
    let frame = frame::current();
    if FRAME.swap(frame, Relaxed) != frame {
        SPENT.store(0, Relaxed);
    }
    let Some((size, runs, digest, events, fill)) = with_objects(|o| {
        if o.open
            .get(&(resource as usize))
            .is_some_and(|value| value.recent(frame))
        {
            add(CHECK_MAPPED, 1);
            return None;
        }
        let p = o.filled.get_mut(&address)?;
        if p.checked == frame {
            return None;
        }
        let video = matches!(p.fill, Fill::Video { .. });
        if !video && SPENT.load(Relaxed) + p.size as u64 > OBJECT_BYTES {
            add(CHECK_OVER, 1);
            return None;
        }
        p.checked = frame;
        let runs = if p.runs.is_empty() {
            vec![(0, p.size as u64)]
        } else {
            p.runs.clone()
        };
        Some((p.size, runs, p.hash?, p.events, p.fill))
    }) else {
        return;
    };
    let video = matches!(fill, Fill::Video { .. });
    if !video {
        SPENT.fetch_add(size as u64, Relaxed);
    }
    let began = Instant::now();
    let (current_time, _) = with_runs(address, size, &runs, Reader::Check, |b| hash_runs(b, &runs));
    add(CHECK_BYTES, runs.iter().map(|run| run.1).sum());
    add(if video { VIDEO_CHECKED } else { OBJECT_CHECKED }, 1);
    if current_time != digest {
        // Counted once per change: the hash now stands for the event's.
        let since = with_objects(|o| {
            let get_mut_result = o.filled.get_mut(&address)?;
            (get_mut_result.events == events).then(|| {
                get_mut_result.hash = Some(current_time);
                frame.saturating_sub(get_mut_result.frame)
            })
        });
        if let Some(since) = since {
            add(if video { VIDEO_CHANGED } else { OBJECT_CHANGED }, 1);
            CHANGED_ALL[usize::from(!video)].fetch_add(1, Relaxed);
            static SAID: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
            if SAID[usize::from(!video)].fetch_add(1, Relaxed) < 16 {
                match fill {
                    Fill::Video { plane, set } => tracing::warn!(
                        address = format_args!("{address:#x}"),
                        size,
                        plane,
                        set,
                        frames_since_event = since,
                        "texture events: a video plane changed after its event (its bytes at a use differ from those \
                         its last write-back uploaded, and no write-back came since)"
                    ),
                    _ => tracing::warn!(
                        address = format_args!("{address:#x}"),
                        size,
                        event = ?fill,
                        frames_since_event = since,
                        texture = %crate::resource::describe_at(address, Some(resource)),
                        "texture events: a texture object changed after its event (its bytes at a use differ from \
                         those its last event uploaded, and no event came since: a writer with no event)"
                    ),
                }
            }
        }
    }
    add(CHECK_US, began.elapsed().as_micros() as u64);
}

/// The uploads into title texture objects' host copies that wait (`Host::
/// object_send`, ahead of the submission's lists: their copy takes each
/// texture from the layouts the lists submitted so far left it in and
/// back).
pub(crate) fn take_objects() -> Vec<ObjectUpload> {
    with_queue(|q| mem::take(&mut q.objects))
}

/// An upload a drain records.
pub(crate) struct Upload {
    pub(crate) hosted: Arc<Hosted>,
    /// The pooled upload memory and the offset of its bytes, with the shape
    /// that lays them out; none: no copy.
    from: Option<(Arc<PooledUpload>, u64, Arc<Shape>)>,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Upload {}

impl Upload {
    /// The pooled upload memory it copies from, to hold until its submission
    /// finished.
    pub(crate) fn buffer(&self) -> Option<Arc<PooledUpload>> {
        self.from.as_ref().map(|(buffer, _, _)| buffer.clone())
    }

    /// The upload buffer, and per subresource of the host texture the
    /// footprint of its bytes in it.
    pub(crate) fn copies(
        &self,
    ) -> Option<(
        &ID3D12Resource,
        Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    )> {
        let (buffer, displacement, shape) = self.from.as_ref()?;
        let this_footprint = shape.footprints.get()?.as_ref()?;
        let copies = this_footprint
            .parts
            .iter()
            .zip(&this_footprint.subresources)
            .map(|(piece, &sub)| {
                let mut footprint = piece.footprint;
                footprint.Offset += displacement;
                (sub, footprint)
            })
            .collect();
        Some((buffer.resource(), copies))
    }
}

/// First occurrence in drain order. The small case needs no hash table.
/// No slot or address is remembered across a drain or a publication.
fn distinct_drain_requests(mirrors: &mut Vec<u64>, remakes: &mut Vec<u64>) {
    if remakes.is_empty() {
        distinct_handles(mirrors, None);
    } else {
        distinct_handles(remakes, Some(mirrors));
    }
}

fn distinct_handles(first: &mut Vec<u64>, second: Option<&mut Vec<u64>>) {
    let total = first.len() + second.as_ref().map_or(0, |this_second| this_second.len());
    if total <= 1 {
        return;
    }
    if second
        .as_ref()
        .is_none_or(|this_second| this_second.is_empty())
        && first.is_sorted()
    {
        first.dedup();
        return;
    }
    if total <= 8 {
        let mut visited = [0; 8];
        let mut n = 0;
        let mut unique = |number: &u64| {
            if visited[..n].contains(number) {
                return false;
            }
            visited[n] = *number;
            n += 1;
            true
        };
        first.retain(&mut unique);
        if let Some(second) = second {
            second.retain(unique);
        }
        return;
    }
    let mut visited = FastSet::with_capacity_and_hasher(total, Default::default());
    first.retain(|&this_first| visited.insert(this_first));
    if let Some(second) = second {
        second.retain(|&this_second| visited.insert(this_second));
    }
}

/// What a submission puts ahead of its lists ([`take`]).
pub(crate) struct Drained {
    /// Slots showing that texture, whose memory the title released: made
    /// null, if they still show it, once the lists sent by then have
    /// finished ([`linger`]).
    pub(crate) unbind: Vec<(u64, Arc<Hosted>)>,
    pub(crate) uploads: Vec<Upload>,
    pub(crate) mirrors: Vec<u64>,
    /// Slots made again whatever their record (`VELO_FILLED_LEVELS`).
    pub(crate) remakes: Vec<u64>,
}

/// What waits for the submission about to start (`Host::texture_send`):
/// the uploads in event order, those that waited without bytes read and
/// detiled now. None if nothing waits.
pub(crate) fn take() -> Option<Drained> {
    let _zone = velo_tracy::zone!("texture events: take for a submission");
    #[cfg(feature = "diagnostics")]
    {
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        let frame = frame::current();
        if FRAME.swap(frame, Relaxed) != frame {
            settle(frame);
            check(frame);
            mips::frame();
        }
    }
    struct DrainTimer(Option<Instant>);
    impl Drop for DrainTimer {
        fn drop(&mut self) {
            if let Some(began) = self.0 {
                let elapsed_us = began.elapsed().as_micros() as u64;
                flight::add_tex_drain_us(elapsed_us);
                #[cfg(feature = "diagnostics")]
                add(DRAIN_US, elapsed_us);
            }
        }
    }
    let _drain_timer =
        DrainTimer((cfg!(feature = "diagnostics") || flight::enabled()).then(Instant::now));
    // Every upload that waits has its bytes before it leaves the queue,
    // where a release of its memory still finds it: the drain reads those
    // the texture thread has not reached, and waits for the one it is in.
    if filled_on() {
        filled_watch();
    }
    let (waiting, mut mirrors, unbind, mut remakes) = loop {
        let unread: Vec<Arc<Late>> = with_queue(|q| {
            let unread = |p: &&Pending| matches!(*p.late.state(), Bytes::Waiting | Bytes::Reading);
            q.uploads
                .iter()
                .filter(unread)
                .map(|upload| upload.late.clone())
                .collect()
        });
        for late in &unread {
            read_late(late, true);
        }
        let claimed = with_queue(|q| {
            if q.uploads
                .iter()
                .any(|p| matches!(*p.late.state(), Bytes::Waiting | Bytes::Reading))
            {
                return None;
            }
            if q.uploads.is_empty()
                && q.mirrors.is_empty()
                && q.unbind.is_empty()
                && q.remakes.is_empty()
            {
                return Some(None);
            }
            q.taken();
            Some(Some((
                mem::take(&mut q.uploads),
                mem::take(&mut q.mirrors),
                mem::take(&mut q.unbind),
                mem::take(&mut q.remakes),
            )))
        });
        match claimed {
            Some(claimed) => break claimed?,
            None => continue,
        }
    };
    add(DRAINS, 1);
    // These are requests to remake the *current* record, not snapshots.
    // Both lists are processed as `By::Drain` after all uploads, with no
    // publication in between. Keep each slot's first request. Uploads,
    // unbinds, mip exchanges and later due flips are independent events.
    if perf_flags::batch_remake() {
        distinct_drain_requests(&mut mirrors, &mut remakes);
    } else {
        distinct_handles(&mut mirrors, Some(&mut remakes));
    }
    let mut uploads = Vec::with_capacity(waiting.len());
    #[cfg(feature = "diagnostics")]
    let current_time = frame::current();
    for item in waiting {
        let late = item.late;
        late.hosted.queued.fetch_sub(1, Relaxed);
        #[cfg(feature = "diagnostics")]
        waited(current_time.saturating_sub(item.frame), late.hosted.ready());
        let origin = match mem::replace(&mut *late.state(), Bytes::Dropped) {
            Bytes::Read(Some((buffer, displacement)), _) => {
                Some((buffer, displacement, late.shape.clone()))
            }
            _ => None,
        };
        if let Some((_, _, shape)) = &origin
            && let Some(Some(footprint)) = shape.footprints.get()
        {
            add(COPIES, footprint.parts.len() as u64);
        }
        uploads.push(Upload {
            hosted: late.hosted.clone(),
            from: origin,
        });
    }
    Some(Drained {
        unbind,
        uploads,
        mirrors,
        remakes,
    })
}

/// The host state of the registry's textures after a drain.
pub(crate) fn shader_read() -> D3D12_RESOURCE_STATES {
    SHADER_READ
}

/// Diagnostics builds check: the bytes of every entry are hashed at its
/// upload and again, round robin, at the first drain of each frame.
const fn check_on() -> bool {
    cfg!(feature = "diagnostics")
}

/// The check's part of a frame: up to `CHECK_BYTES_A_FRAME` of entries'
/// bytes hashed again, each compared with its hash at its upload. A change
/// is followed ([`follow`]): a later event at the entry's address settles
/// it (a creation view written before its bytes, which the swap-in's view
/// supersedes); one with none is a class with no event.
#[cfg(feature = "diagnostics")]
fn check(frame: u64) {
    let _zone = velo_tracy::zone!("texture events: check");
    const CHECK_BYTES_A_FRAME: usize = 64 << 20;
    if !check_on() {
        return;
    }
    let batch: Vec<(u64, Arc<Shape>, blake3::Hash, u64)> = with_registry(|r| {
        let mut batch = Vec::new();
        let mut running_sum = 0;
        let cursor = r.cursor;
        let mut latest = None;
        for (&first, e) in r.entries.range(cursor..).chain(r.entries.range(..cursor)) {
            if running_sum >= CHECK_BYTES_A_FRAME {
                break;
            }
            latest = Some(first);
            if let Some(digest) = e.hash {
                running_sum += e.shape.size;
                batch.push((first, e.shape.clone(), digest, e.serial));
            }
        }
        r.cursor = latest.map_or(0, |this_last| this_last + 1);
        batch
    });
    let began = Instant::now();
    for (address, shape, digest, serial) in batch {
        let (current_time, _) =
            with_runs(address, shape.size, &shape.runs, Reader::Check, |second| {
                hash_runs(second, &shape.runs)
            });
        add(CHECK_BYTES, shape.runs.iter().map(|run| run.1).sum());
        if current_time == digest {
            continue;
        }
        with_registry(|r| {
            if let Some(record) = r.entries.get_mut(&address)
                && record.serial == serial
            {
                record.hash = Some(current_time);
                let visited = format!(
                    "changed {} frames after its event",
                    frame.saturating_sub(record.frame)
                );
                follow(CHANGED, (address, serial), None, frame, visited);
            }
        });
    }
    add(CHECK_US, began.elapsed().as_micros() as u64);
}

/// What an entry is doubted for: its bytes changed after its event (the
/// check), an event named memory it holds, a write of ours landed in it,
/// the levels it shows were not all there at its read.
#[cfg(feature = "diagnostics")]
const CHANGED: usize = 0;
#[cfg(feature = "diagnostics")]
const OVERLAP: usize = 1;
#[cfg(feature = "diagnostics")]
const OWN_WRITE: usize = 2;
#[cfg(feature = "diagnostics")]
const NOT_THERE: usize = 3;
#[cfg(feature = "diagnostics")]
const DOUBTS: usize = 4;

/// Frames a doubt is followed before it is said to stand: no later event
/// came at the entry's address (or, for an overlap, at either entry's).
#[cfg(feature = "diagnostics")]
const WAIT: u64 = 120;

/// A doubt about an entry (address, the number of its event), and for an
/// overlap the other entry; the frame it was found in and what was seen.
#[cfg(feature = "diagnostics")]
struct Doubt {
    kind: usize,
    entry: (u64, u64),
    other: Option<(u64, u64)>,
    found: u64,
    seen: String,
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Doubts {
    open: Vec<Doubt>,
    /// The open ones and those found standing: a doubt is followed once.
    known: std::collections::HashSet<(usize, (u64, u64), Option<(u64, u64)>)>,
}

#[cfg(feature = "diagnostics")]
static DOUBTED: Mutex<Option<Doubts>> = Mutex::new(None);

/// Since the start, per kind of doubt: found, settled by a later event at
/// the address, settled by the entry leaving (a release), standing after
/// [`WAIT`] frames, not followed (over the bound); the most frames a
/// settled one took.
#[cfg(feature = "diagnostics")]
static FOLLOWED: [[AtomicU64; 7]; DOUBTS] = [const { [const { AtomicU64::new(0) }; 7] }; DOUBTS];
#[cfg(feature = "diagnostics")]
const FOUND: usize = 0;
#[cfg(feature = "diagnostics")]
const SUPERSEDED: usize = 1;
#[cfg(feature = "diagnostics")]
const LEFT: usize = 2;
#[cfg(feature = "diagnostics")]
const STANDING: usize = 3;
#[cfg(feature = "diagnostics")]
const UNFOLLOWED: usize = 4;
#[cfg(feature = "diagnostics")]
const LONGEST: usize = 5;
/// The frames the settled ones took, summed.
#[cfg(feature = "diagnostics")]
const TOOK: usize = 6;

/// Doubts followed at once, at most.
#[cfg(feature = "diagnostics")]
const OPEN_BOUND: usize = 1 << 16;

/// Follows a doubt about `entry` (and `other`) found in `frame`. Called
/// with the registry's lock held.
#[cfg(feature = "diagnostics")]
fn follow(
    category: usize,
    record: (u64, u64),
    another: Option<(u64, u64)>,
    located: u64,
    visited: String,
) {
    let mut doubted = DOUBTED.lock().unwrap_or_else(|error| error.into_inner());
    let or_insert_with = doubted.get_or_insert_with(Doubts::default);
    if !or_insert_with.known.insert((category, record, another)) {
        return;
    }
    FOLLOWED[category][FOUND].fetch_add(1, Relaxed);
    if or_insert_with.open.len() >= OPEN_BOUND {
        or_insert_with.known.remove(&(category, record, another));
        FOLLOWED[category][UNFOLLOWED].fetch_add(1, Relaxed);
        return;
    }
    or_insert_with.open.push(Doubt {
        kind: category,
        entry: record,
        other: another,
        found: located,
        seen: visited,
    });
}

/// How an entry stands against a doubt about its event `serial`: still
/// that event's (`None`), or settled: by a later event at its address
/// (true), by leaving the registry (false).
#[cfg(feature = "diagnostics")]
fn settled(registry: &Registry, (address, serial): (u64, u64)) -> Option<bool> {
    match registry.entries.get(&address) {
        Some(record) if record.serial == serial => None,
        Some(_) => Some(true),
        None => Some(false),
    }
}

/// An entry as a log line says it.
#[cfg(feature = "diagnostics")]
fn described(registry: &Registry, address: u64, frame: u64) -> String {
    const KINDS: [&str; 4] = [
        "new address",
        "same address other levels",
        "same address another texture",
        "same texture again",
    ];
    match registry.entries.get(&address) {
        Some(this_entry) => format!(
            "{address:#x}+{:#x} (read {:#x}) first level {} of {}, by a {} event {} frames ago (the title's return \
             chain {}), description {:x?}",
            this_entry.shape.len,
            this_entry.shape.size,
            this_entry.first,
            this_entry.shape.layout.desc.mips,
            KINDS[this_entry.kind],
            frame.saturating_sub(this_entry.frame),
            crate::writers::chain_text(&this_entry.chain),
            this_entry.key,
        ),
        None => format!("{address:#x} (no entry)"),
    }
}

/// Settles the doubts a later event or a release answered, and says the
/// first that stood for [`WAIT`] frames.
#[cfg(feature = "diagnostics")]
fn settle(frame: u64) {
    let _zone = velo_tracy::zone!("texture events: settle");
    const SAID_BOUND: u64 = 32;
    static SAID: [AtomicU64; DOUBTS] = [const { AtomicU64::new(0) }; DOUBTS];
    let open = {
        let mut doubted = DOUBTED.lock().unwrap_or_else(|error| error.into_inner());
        match doubted.as_mut() {
            Some(this_doubted) if !this_doubted.open.is_empty() => {
                mem::take(&mut this_doubted.open)
            }
            _ => return,
        }
    };
    with_registry(|r| {
        let mut retained = Vec::with_capacity(open.len());
        let mut finished = Vec::new();
        for doubt in open {
            let answer = match doubt.other {
                // An overlap stands while both entries are there and their
                // ranges meet, whatever events came at their addresses (the
                // same view written again leaves it as it was).
                Some(another) if doubt.kind == OVERLAP => {
                    let span = |number: u64| {
                        r.entries
                            .get(&number)
                            .map(|this_entry| (number, number + this_entry.shape.len.max(1)))
                    };
                    match (span(doubt.entry.0), span(another.0)) {
                        (Some(left), Some(right)) => {
                            (left.1 <= right.0 || right.1 <= left.0).then_some(true)
                        }
                        _ => Some(false),
                    }
                }
                _ => settled(r, doubt.entry),
            };
            let took = frame.saturating_sub(doubt.found);
            let total = &FOLLOWED[doubt.kind];
            match answer {
                Some(superseded) => {
                    total[if superseded { SUPERSEDED } else { LEFT }].fetch_add(1, Relaxed);
                    total[LONGEST].fetch_max(took, Relaxed);
                    total[TOOK].fetch_add(took, Relaxed);
                    finished.push((doubt.kind, doubt.entry, doubt.other));
                }
                None if took >= WAIT => {
                    total[STANDING].fetch_add(1, Relaxed);
                    if SAID[doubt.kind].fetch_add(1, Relaxed) < SAID_BOUND {
                        let what = [
                            "an entry's bytes changed after its event and no later event came at its address (a class \
                             with no event)",
                            "an event named memory an entry of another start holds and neither has had a later event \
                             or left (a release with no event, or shown ranges that overlap)",
                            "a write of ours landed in an entry's range and it has had no later event (a level shown \
                             before its bytes, or a release with no event)",
                            "the levels an entry shows were not all there at its read and it has had no later event \
                             or release (zeros shown where the bytes were missing)",
                        ][doubt.kind];
                        tracing::warn!(
                            entry = %described(r, doubt.entry.0, frame),
                            other = %doubt.other.map_or(String::new(), |(a, _)| described(r, a, frame)),
                            seen = %doubt.seen,
                            frames_since_found = took,
                            "texture events: {what}, {WAIT} frames on"
                        );
                    }
                }
                None => retained.push(doubt),
            }
        }
        let mut doubted = DOUBTED.lock().unwrap_or_else(|error| error.into_inner());
        let or_insert_with = doubted.get_or_insert_with(Doubts::default);
        for lookup_key in finished {
            or_insert_with.known.remove(&lookup_key);
        }
        // (Found during the settling: after the ones kept.)
        retained.append(&mut or_insert_with.open);
        or_insert_with.open = retained;
    });
}

// Per-frame counts (diagnostics builds).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
mod at {
    /// Four, by [`super::NEW`] and the others.
    pub(super) const EVENTS: usize = 0;
    pub(super) const LEFT_HOST_WRITTEN: usize = 4;
    pub(super) const LEFT_CREATED: usize = 5;
    pub(super) const NO_LAYOUT: usize = 6;
    pub(super) const REFUSED: usize = 7;
    pub(super) const BYTES_AT_EVENT: usize = 8;
    pub(super) const BYTES_AT_DRAIN: usize = 9;
    pub(super) const DEFERRED: usize = 10;
    /// Reads of an entry (at its event or the drain) with bytes of its
    /// shown levels not there, and those bytes.
    pub(super) const MISSING_READS: usize = 11;
    pub(super) const NOT_DETILED: usize = 12;
    pub(super) const DRAINS: usize = 13;
    pub(super) const COPIES: usize = 14;
    pub(super) const NO_TEXTURE_OTHER: usize = 15;
    pub(super) const NO_TEXTURE_NONE: usize = 16;
    pub(super) const CLAMPED: usize = 17;
    pub(super) const OVERLAPS: usize = 18;
    pub(super) const OWN_WRITES: usize = 19;
    pub(super) const RELEASES: usize = 20;
    pub(super) const UNMAPS: usize = 21;
    pub(super) const REMOVED: usize = 22;
    pub(super) const OVERLAP_LEFT: usize = 23;
    pub(super) const DROPPED: usize = 24;
    pub(super) const NULLED: usize = 25;
    pub(super) const CHECK_BYTES: usize = 26;
    pub(super) const EVENT_US: usize = 27;
    pub(super) const DRAIN_US: usize = 28;
    pub(super) const CHECK_US: usize = 29;
    pub(super) const NO_MEMORY: usize = 30;
    /// Records of a mip handle with no texture yet (made null); releases of
    /// mip handles.
    pub(super) const CREATION_NULL: usize = 34;
    pub(super) const HANDLE_RELEASES: usize = 35;
    pub(super) const VIDEO_WRITEBACKS: usize = 39;
    pub(super) const VIDEO_SAME_SET: usize = 40;
    pub(super) const VIDEO_PLANES: usize = 41;
    /// Two each: textures placed views show, the title's own objects.
    pub(super) const VIDEO_TEXTURES: usize = 42;
    pub(super) const VIDEO_BYTES: usize = 44;
    pub(super) const VIDEO_LEFT: usize = 46;
    pub(super) const VIDEO_NO_TEXTURE: usize = 48;
    pub(super) const VIDEO_SKIP_NO_TEXTURES: usize = 49;
    pub(super) const VIDEO_SKIP_NOT_PLAYING: usize = 50;
    pub(super) const VIDEO_SKIP_SET: usize = 51;
    /// Uses of any fed host copy.
    pub(super) const SERVED: usize = 52;
    pub(super) const VIDEO_US: usize = 53;
    pub(super) const VIDEO_CHECKED: usize = 54;
    pub(super) const VIDEO_CHANGED: usize = 55;
    /// Four each, by `crate::resource::Creation`: texture objects the title
    /// fills created, host copies made with an upload.
    pub(super) const OBJECT_CREATED: usize = 56;
    pub(super) const OBJECT_MADE: usize = 60;
    /// Two each, as the video ones.
    pub(super) const MADE_TEXTURES: usize = 64;
    pub(super) const MADE_BYTES: usize = 66;
    pub(super) const MADE_LEFT: usize = 68;
    pub(super) const MADE_HOST_WROTE: usize = 70;
    pub(super) const UNMAPS_SEEN: usize = 71;
    pub(super) const UNMAP_READ: usize = 72;
    /// Two: of title-filled textures, of textures the host writes or wrote.
    pub(super) const UNMAP_NO_MODE: usize = 73;
    pub(super) const UNMAP_NOT_LAST: usize = 75;
    pub(super) const UNMAP_HOST: usize = 76;
    pub(super) const UNMAP_NOT_EVENTED: usize = 77;
    pub(super) const UNMAPS_WRITTEN: usize = 78;
    pub(super) const UNMAP_NO_HOST: usize = 79;
    /// Two each, as the video ones.
    pub(super) const UNMAP_TEXTURES: usize = 80;
    pub(super) const UNMAP_BYTES: usize = 82;
    pub(super) const UNMAP_LEFT: usize = 84;
    pub(super) const OBJECT_CHECKED: usize = 86;
    pub(super) const OBJECT_CHANGED: usize = 87;
    pub(super) const CHECK_MAPPED: usize = 88;
    pub(super) const CHECK_OVER: usize = 89;
    pub(super) const UNMAP_KEPT_OPEN: usize = 90;
    /// Events a fed host copy missed (no upload memory, not detiled).
    pub(super) const EVENT_LOST: usize = 91;
    /// Mip handles' textures (`super::handle_shows`): exchanged while no
    /// drain had sent them, so waiting behind the handle's entry; made the
    /// entry by the drain that sent them (`super::handle_sent`); passed
    /// over, never the entry (a later one made it first); makings judged on
    /// the entry's texture while one waited.
    pub(super) const HANDLE_WAITED: usize = 92;
    pub(super) const HANDLE_SENT: usize = 93;
    pub(super) const HANDLE_PASSED: usize = 94;
    pub(super) const HANDLE_MADE_WAITING: usize = 95;
    /// Makings of a volume's view judged the same texture at another
    /// residency (`super::same_texture`, `super::same_but_place`).
    pub(super) const VOLUME_SAME: usize = 96;
    /// Two each, as the video ones (of them only the title's objects): a
    /// lock's write of a texture the host writes or wrote, uploaded into its
    /// own host copy ([`super::lock_written`]).
    pub(super) const LOCK_TEXTURES: usize = 107;
    pub(super) const LOCK_BYTES: usize = 109;
    pub(super) const LOCK_LEFT: usize = 111;
    /// Of those Unmaps: with no host copy yet (its making fills it); of a
    /// depth or multisampled texture (left out); of a texture the host
    /// wrote by a copy or resolve; of a texture a GPU writer also wrote.
    pub(super) const LOCK_NO_HOST: usize = 113;
    pub(super) const LOCK_EXCLUDED: usize = 114;
    pub(super) const LOCK_OF_HOST_WROTE: usize = 115;
    pub(super) const LOCK_GPU_WROTE: usize = 116;
    /// Six each, by what the slot showed (`super::SHOWED_SAME` and the
    /// others): host slots made from a record of the registry (once each);
    /// writes (makings, and holds begun) that came while a list that may run
    /// before the new texture's copy was unfinished; of the same, those that
    /// came with the copy not sent and nothing running on the card.
    pub(super) const SLOT_MADE: usize = 117;
    pub(super) const EXPOSED: usize = 123;
    pub(super) const IDLE: usize = 129;
    /// Holds: renewed for a later texture; flips; their submissions and
    /// frames held, summed; six ways given up (`super::GAVE_UP_NOTHING`
    /// and the others); binds that found their slot held (the old texture
    /// shown, the record naming the new); microseconds of the drain's
    /// makings of due slots.
    pub(super) const HELD_NEWER: usize = 135;
    pub(super) const FLIPS: usize = 136;
    pub(super) const HELD_SUBMISSIONS: usize = 137;
    pub(super) const HELD_FRAMES: usize = 138;
    pub(super) const GIVEN_UP: usize = 139;
    pub(super) const HELD_BINDS: usize = 145;
    pub(super) const FLIP_US: usize = 146;
    /// Slots showing a texture whose memory the title released
    /// (`super::linger`): kept on it at the drain; made from a record with
    /// a texture while they showed it, at once and (the next) held on it;
    /// left on it by a record with no texture yet.
    pub(super) const LINGER_BEGUN: usize = 155;
    pub(super) const LINGER_MADE: usize = 156;
    pub(super) const LINGER_KEPT: usize = 158;
    /// Four, by `super::Reader`: pieces of title memory [`super::with_runs`]
    /// found not all there.
    pub(super) const UNREADABLE: usize = 147;
    pub(super) const MISSING_BYTES: usize = 151;
    /// Reads of an upload's bytes thrown away: their memory was released
    /// while they were read.
    pub(super) const READ_RELEASED: usize = 152;
    /// Microseconds the texture thread, and the drains, read and detiled.
    pub(super) const LATE_US: usize = 153;
    pub(super) const DRAIN_READ_US: usize = 154;
    /// Slots the title freed (`super::slot_freed`) while they showed a
    /// texture of the registry or a released one; of slots freed, those
    /// held then.
    pub(super) const FREED_SHOWING: usize = 159;
    pub(super) const FREED_HELD: usize = 160;
    /// Freed slots held on what they showed (`super::freed_held`): holds
    /// begun; freed again while held (must be 0); ended with the slot made
    /// from its record (null) as `crate::slotfree` gave it back, and their
    /// submissions and frames from the free, summed; ended by a view
    /// written there while the pool did not have the slot (must be 0);
    /// binds that found their slot so held.
    pub(super) const FREED_BEGUN: usize = 161;
    pub(super) const FREED_RENEWED: usize = 162;
    pub(super) const FREED_ENDED: usize = 163;
    pub(super) const FREED_SUBMISSIONS: usize = 164;
    pub(super) const FREED_FRAMES: usize = 165;
    pub(super) const FREED_WRITTEN: usize = 166;
    pub(super) const FREED_BINDS: usize = 168;
    /// Of the slots made null at the end of a linger, those whose record
    /// names a mip handle the registry has a texture for (`super::nulled_naming`).
    pub(super) const NULLED_NAMING: usize = 169;
    pub(super) const COUNTS: usize = 170;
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

/// A slot showing a released texture was made null (`Host::texture_send`).
pub(crate) fn nulled() {
    add(NULLED, 1);
}

/// Diagnostics: a slot showing a released texture is made null at the end
/// of its linger, its record naming `view` (`crate::descriptor::host`
/// `HostHeap::unmake_shown`); counted if that is a view of a mip handle the
/// registry has a texture of its description for. Must be none: a making
/// notes the slot under the handle's texture as it judges it ([`hold`]), so
/// the slot lingers only after the handle's release, and a released
/// handle's index comes back under another generation (`crate::mips`).
#[cfg(feature = "diagnostics")]
pub(crate) fn nulled_naming(resource_view: Option<&View>) {
    if let Some(resource_view) = resource_view
        && let View::Placed(false, _, descriptor) = resource_view
        && crate::mips::is_handle(address(descriptor))
        && peek_ready(resource_view).is_some()
    {
        add(NULLED_NAMING, 1);
    }
}

/// The frame lines.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    mips::report(frames);
    waits_report(frames);
    crate::texlevels::report(frames);
    let c: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let per = |number: usize| c[number] as f64 / frames;
    let mb = |number: usize| c[number] as f64 / 1e6 / frames;
    let (entries, slots) = with_registry(|r| (r.entries.len(), r.by_handle.len()));
    let (waiting, mb_waiting) = with_queue(|q| (q.uploads.len(), q.bytes as f64 / 1e6));
    tracing::debug!(
        "  texture events per frame, placed views: new address {:.1}, same address other \
         levels {:.1}, same address another texture {:.1}, same texture again {:.1}; read and detiled {:.2} MB by the \
         texture thread in {:.2} ms, {:.2} MB by a drain in {:.2} ms ({:.1} uploads a drain reached first or over \
         the upload bound), {:.2} reads thrown away (their memory released meanwhile); {:.2} ms in events; left to \
         the texture object at their address: {:.1} of a texture the host writes, {:.1} of a resource object's memory; no \
         console layout {:.2}, host texture refused {:.2}, not detiled {:.2}; reads of pieces not all there: an entry's \
         by the texture thread {:.2}, by a drain {:.2}, a texture object's host copy's {:.2}, the check's {:.2}; entries read \
         with bytes of their shown levels not there {:.2}, {:.3} MB of them (zeros shown until a later event: \
         followed, the line \"texture events followed\"); views of no \
         memory (address 0: a mip slot's texture before its first levels), no entry, their slots null {:.2}",
        per(EVENTS + NEW),
        per(EVENTS + LEVELS),
        per(EVENTS + OTHER),
        per(EVENTS + AGAIN),
        mb(BYTES_AT_EVENT),
        c[LATE_US] as f64 / 1e3 / frames,
        mb(BYTES_AT_DRAIN),
        c[DRAIN_READ_US] as f64 / 1e3 / frames,
        per(DEFERRED),
        per(READ_RELEASED),
        c[EVENT_US] as f64 / 1e3 / frames,
        per(LEFT_HOST_WRITTEN),
        per(LEFT_CREATED),
        per(NO_LAYOUT),
        per(REFUSED),
        per(NOT_DETILED),
        per(UNREADABLE),
        per(UNREADABLE + 1),
        per(UNREADABLE + 2),
        per(UNREADABLE + 3),
        per(MISSING_READS),
        mb(MISSING_BYTES),
        per(NO_MEMORY),
    );
    tracing::debug!(
        "  texture events per frame: drains {:.2} ({:.1} subresource copies, {:.2} ms); records made with no host \
         texture: another description {:.1}, no entry {:.1} (expected 0 in a settled frame), a mip handle with no \
         texture yet (its creation view) {:.1} (null by design, not counted with them); views of another first level, clamped to the levels held \
         {:.1}; events naming memory an entry of another start holds {:.2}, writes of ours into an entry's range \
         {:.2} (each followed: the line \"texture events followed\")",
        per(DRAINS),
        per(COPIES),
        c[DRAIN_US] as f64 / 1e3 / frames,
        per(NO_TEXTURE_OTHER),
        per(NO_TEXTURE_NONE),
        per(CREATION_NULL),
        per(CLAMPED),
        per(OVERLAPS),
        per(OWN_WRITES),
    );
    let by = |location: usize, number: usize| {
        (0..number)
            .map(|this_index| format!("{:.1}", per(location + this_index)))
            .collect::<Vec<_>>()
            .join("/")
    };
    let flips = c[FLIPS].max(1) as f64;
    let most = HELD_MOST.each_ref().map(|item| item.swap(0, Relaxed));
    tracing::debug!(
        "  texture events per frame, host slots made from a record of the registry (by what the slot showed: the \
         same texture/nothing/a texture, the record copied into the slot/another texture/the same texture in place, \
         at other levels or the same (dropped and loaded again)/at another address, at other levels or the same (a \
         fresh range's swap-in)): {}; of them and of the holds begun, written while a list that may run \
         before the new texture's copy was unfinished (the copy not sent, or sent behind a submission not finished: \
         a list could read the texture unfilled; the exposure without holds; the last two are held): {}; written \
         with the copy not sent and nothing running on the card (no list could read it early; the last two held all \
         the same): {}; holds begun again for a later texture {:.2}; \
         flips {:.1}, held for {:.1} submissions (the most {}) and {:.2} frames (the most {}) on average; binds that \
         found their slot held (the old texture shown, the record naming the new) {:.1}; given up: the slot made \
         null (its old texture released; made from its record then) {:.2}, its record copied or of another texture \
         now {:.2}, of a view not the registry's {:.2}, the texture left the registry {:.2}, its record written back \
         to the view shown {:.2}, nothing made at the drain {:.2} (expected 0); held now {}; {:.3} ms of the drain's \
         makings of due slots",
        by(SLOT_MADE, SHOWED),
        by(EXPOSED, SHOWED),
        by(IDLE, SHOWED),
        per(HELD_NEWER),
        per(FLIPS),
        c[HELD_SUBMISSIONS] as f64 / flips,
        most[0],
        c[HELD_FRAMES] as f64 / flips,
        most[1],
        per(HELD_BINDS),
        per(GIVEN_UP + GAVE_UP_NOTHING),
        per(GIVEN_UP + GAVE_UP_OTHER),
        per(GIVEN_UP + GAVE_UP_OTHER_VIEW),
        per(GIVEN_UP + GAVE_UP_NO_TEXTURE),
        per(GIVEN_UP + GAVE_UP_REVERTED),
        per(GIVEN_UP + GAVE_UP_NOT_MADE),
        HOLDING.load(Relaxed),
        c[FLIP_US] as f64 / 1e3 / frames,
    );
    let handles_waiting = with_registry(|r| r.waiting.values().map(Vec::len).sum::<usize>());
    tracing::debug!(
        "  texture events per frame, mip handles' textures exchanged before any drain sent them (waiting behind the \
         handle's entry, which makings show until the drain that sends them) {:.2}: made the entry by that drain \
         {:.2}, passed over for a later one {:.2}; makings judged on the entry while one waited {:.2}; waiting now \
         {handles_waiting}; makings of a volume's view judged the same texture at another residency {:.2}",
        per(HANDLE_WAITED),
        per(HANDLE_SENT),
        per(HANDLE_PASSED),
        per(HANDLE_MADE_WAITING),
        per(VOLUME_SAME),
    );
    tracing::debug!(
        "  texture events per frame, slots showing a texture whose memory the title released (the console's slot \
         names it until the title writes the slot): kept on it at the drain {:.2}; made from a record with a texture \
         while they showed it: at once (another texture) {:.2}, held on it until the new copy runs first (the same \
         texture) {:.2}; left on it by a record with no texture yet {:.2}; made null once the lists sent by then \
         had finished and two frames gone by {:.2}, of them with a record naming a mip handle the registry has a \
         texture for {:.2} (expected 0); showing one now {}",
        per(LINGER_BEGUN),
        per(LINGER_MADE),
        per(LINGER_MADE + 1),
        per(LINGER_KEPT),
        per(NULLED),
        per(NULLED_NAMING),
        LINGERING.load(Relaxed),
    );
    let ended = c[FREED_ENDED].max(1) as f64;
    let freed_most = FREED_MOST.each_ref().map(|item| item.swap(0, Relaxed));
    let freed_held_now = freed().len();
    tracing::debug!(
        "  texture events per frame, view slots the title freed while they showed a texture of the registry or a \
         released one (shown nothing of it from there on: the next record there is another view's) {:.2}; slots \
         freed while held on their old texture for a record (among the holds given up for a view not the \
         registry's) {:.2}; freed slots kept on what they showed until the title's pool has them back: begun \
         {:.2}, freed again while held {:.2} (expected 0), ended made null as the slot went back to the pool {:.2}, \
         held for {:.1} submissions (the most {}) and {:.2} frames (the most {}) on average; ended by a view \
         written there while held {:.2} (expected 0); binds that found their slot so held (the old texture shown) \
         {:.2}; held now {freed_held_now}",
        per(FREED_SHOWING),
        per(FREED_HELD),
        per(FREED_BEGUN),
        per(FREED_RENEWED),
        per(FREED_ENDED),
        c[FREED_SUBMISSIONS] as f64 / ended,
        freed_most[0],
        c[FREED_FRAMES] as f64 / ended,
        freed_most[1],
        per(FREED_WRITTEN),
        per(FREED_BINDS),
    );
    let three = |atomic_u64s: &[AtomicU64; 3]| {
        format!(
            "{}/{}/{}",
            atomic_u64s[0].load(Relaxed),
            atomic_u64s[1].load(Relaxed),
            atomic_u64s[2].load(Relaxed)
        )
    };
    let kinds = |atomic_u64s: &[AtomicU64; 4]| {
        atomic_u64s
            .iter()
            .map(|atomic_u64| atomic_u64.load(Relaxed).to_string())
            .collect::<Vec<_>>()
            .join("/")
    };
    let by_size = ALIVE_BY
        .iter()
        .map(|alive_by| {
            format!(
                "{} ({:.0} MB)",
                alive_by[0].load(Relaxed),
                alive_by[1].load(Relaxed) as f64 / 1e6
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    tracing::debug!(
        "  texture events per frame, releases: chunk releases {:.1}, pager unmaps {:.1}, mip handles released {:.1}; \
         entries removed by all {:.2}, entries meeting a released range from before it left {:.2}, queued uploads \
         dropped {:.2}, slots made null {:.2}; now {entries} entries (mip handles' among them), {slots} slots \
         showing entries, {} host textures alive ({:.1} MB; by what each takes of its heap, up to 16/32/64/128/256 \
         KiB/1/4 MiB/more: {by_size}), {waiting} uploads waiting ({mb_waiting:.1} MB); since \
         the start host textures made by new address/other levels/another texture/a mip handle {}, retired {}; made \
         by who needed them \
         first, the texture thread/a drain/a bind or copy making a slot {}, the host had no memory for {}, made with \
         another description than their footprints' {} (expected 0)",
        per(RELEASES),
        per(UNMAPS),
        per(HANDLE_RELEASES),
        per(REMOVED),
        per(OVERLAP_LEFT),
        per(DROPPED),
        per(NULLED),
        ALIVE[0].load(Relaxed),
        ALIVE[1].load(Relaxed) as f64 / 1e6,
        kinds(&MADE),
        kinds(&RETIRED),
        three(&MADE_BY),
        NOT_MADE.load(Relaxed),
        MADE_UNLIKE.load(Relaxed),
    );
    tracing::debug!(
        "  texture events per frame, video planes (tex_bink_writeback_frame_planes): write-backs {:.2}, of them of the \
         same set as the player's last {:.2}; planes uploaded {:.2}, into the textures placed views show {:.2} \
         ({:.2} MB) and into the title's own objects {:.2} ({:.2} MB), {:.2} ms in the write-backs; planes with no \
         texture at their address {:.2} (expected 0); textures at a plane not uploaded (no host copy yet, \
         no console layout, or written by the host): placed views' {:.2}, the title's objects' {:.2}; write-backs \
         that did nothing: no plane textures of its own (player+408) {:.2}, not playing (player+452) {:.2}, set \
         index past the sets {:.2}",
        per(VIDEO_WRITEBACKS),
        per(VIDEO_SAME_SET),
        per(VIDEO_PLANES),
        per(VIDEO_TEXTURES),
        mb(VIDEO_BYTES),
        per(VIDEO_TEXTURES + 1),
        mb(VIDEO_BYTES + 1),
        c[VIDEO_US] as f64 / 1e3 / frames,
        per(VIDEO_NO_TEXTURE),
        per(VIDEO_LEFT),
        per(VIDEO_LEFT + 1),
        per(VIDEO_SKIP_NO_TEXTURES),
        per(VIDEO_SKIP_NOT_PLAYING),
        per(VIDEO_SKIP_SET),
    );
    let four = |number: usize| {
        format!(
            "{:.2}/{:.2}/{:.2}/{:.2}",
            per(number),
            per(number + 1),
            per(number + 2),
            per(number + 3)
        )
    };
    tracing::debug!(
        "  texture events per frame, texture objects the title fills (created at an address/committed/in a \
         heap/for placed views at an object's memory): created {}; host copies made, filled from memory {} \
         ({:.2} into the title's objects, {:.2} MB; {:.2} for placed views, {:.2} MB; not filled: \
         the title's {:.2}, placed views' {:.2}; written by the host {:.2}); unmaps of textures {:.2}: of read \
         locks {:.2}, with no lock mode (not through tex_unlock) of title-filled textures {:.2} (taken as writes) \
         and of textures the host writes or wrote {:.2} (expected 0), not the last open map {:.2}; the last after \
         a lock that may write {:.2} (of them with older maps kept open {:.2}): of a texture the host writes or \
         wrote {:.2} (uploaded into its own host copy at the lock {:.2}, {:.2} MB; no host copy yet, its making \
         fills it {:.2}; not uploaded: no console layout or upload memory {:.2}, depth or multisampled {:.2}, no \
         lock mode stated: the count above; of them of a texture the host wrote by a copy {:.2}, of a texture a \
         list recorded in a write state since its last such upload {:.2}: a GPU writer's bytes the lock did not \
         write again are replaced), of one not \
         following events {:.2}, uploaded {:.2} into the title's objects ({:.2} MB) and {:.2} into the \
         textures placed views show ({:.2} MB), with no host copy (its making fills it) {:.2}; textures at its \
         memory not uploaded (no host copy yet: its making fills it; no console layout, written by the host, or \
         a texture for placed views that does not follow the object's events): the title's {:.2}, placed views' \
         {:.2}; uses of a texture served by its \
         events, video planes included {:.1}; events a fed texture missed \
         (no upload memory, not detiled) {:.2} (expected 0)",
        four(OBJECT_CREATED),
        four(OBJECT_MADE),
        per(MADE_TEXTURES + 1),
        mb(MADE_BYTES + 1),
        per(MADE_TEXTURES),
        mb(MADE_BYTES),
        per(MADE_LEFT + 1),
        per(MADE_LEFT),
        per(MADE_HOST_WROTE),
        per(UNMAPS_SEEN),
        per(UNMAP_READ),
        per(UNMAP_NO_MODE),
        per(UNMAP_NO_MODE + 1),
        per(UNMAP_NOT_LAST),
        per(UNMAPS_WRITTEN) + per(UNMAP_HOST) + per(UNMAP_NOT_EVENTED),
        per(UNMAP_KEPT_OPEN),
        per(UNMAP_HOST),
        per(LOCK_TEXTURES + 1),
        mb(LOCK_BYTES + 1),
        per(LOCK_NO_HOST),
        per(LOCK_LEFT + 1),
        per(LOCK_EXCLUDED),
        per(LOCK_OF_HOST_WROTE),
        per(LOCK_GPU_WROTE),
        per(UNMAP_NOT_EVENTED),
        per(UNMAP_TEXTURES + 1),
        mb(UNMAP_BYTES + 1),
        per(UNMAP_TEXTURES),
        mb(UNMAP_BYTES),
        per(UNMAP_NO_HOST),
        per(UNMAP_LEFT + 1),
        per(UNMAP_LEFT),
        per(SERVED),
        per(EVENT_LOST),
    );
    if check_on() {
        tracing::debug!(
            "  texture events checked per frame: {:.1} MB hashed again in {:.2} ms on the \
             submitting thread and at uses of fed textures (the check's own cost); video planes checked at a use \
             {:.2}, changed after their event {:.2} (expected 0; {} since the start, the first 16 named); other \
             texture objects checked at a use {:.2}, changed after their event {:.2} (expected 0: a writer with no \
             event; {} since the start, the first 16 named), not looked at with a map open {:.2}, over the bytes a \
             frame {:.2}",
            mb(CHECK_BYTES),
            c[CHECK_US] as f64 / 1e3 / frames,
            per(VIDEO_CHECKED),
            per(VIDEO_CHANGED),
            CHANGED_ALL[0].load(Relaxed),
            per(OBJECT_CHECKED),
            per(OBJECT_CHANGED),
            CHANGED_ALL[1].load(Relaxed),
            per(CHECK_MAPPED),
            per(CHECK_OVER),
        );
    }
    let f = |number: usize| {
        let callback = |this_number: usize| FOLLOWED[number][this_number].load(Relaxed);
        let settled = callback(SUPERSEDED) + callback(LEFT);
        format!(
            "found {}, settled by a later event at the address {} or by a release {} (the longest after {} frames, \
             {:.1} on average), standing {} (expected 0), not followed {}",
            callback(FOUND),
            callback(SUPERSEDED),
            callback(LEFT),
            callback(LONGEST),
            if settled > 0 {
                callback(TOOK) as f64 / settled as f64
            } else {
                0.0
            },
            callback(STANDING),
            callback(UNFOLLOWED)
        )
    };
    let open = DOUBTED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .map_or(0, |this_doubted| this_doubted.open.len());
    tracing::debug!(
        "  texture events followed since the start (an entry doubted is settled by a later event at its address or \
         by its release, or stands after {WAIT} frames; the first 32 standing of each kind are logged): bytes changed \
         after the event (the check) {}; events naming memory another entry holds (settled when the two ranges no \
         longer meet, or one entry left) {}; writes of ours into an entry \
         {}; shown levels not there at the entry's read (zeros shown until it is settled) {}; {open} followed now",
        f(CHANGED),
        f(OVERLAP),
        f(OWN_WRITE),
        f(NOT_THERE),
    );
}

/// Diagnostics: mip streaming followed per mip slot, and the title's
/// stream-memory state, from the detours in `apps/velo` `hooks.rs`
/// (`mip_counts`). A mip slot is named by the title's index (the u16 at
/// texinfo+6, an index into `g_tex_mip_slots`). Read in the title's code.
/// A level here is a
/// level count, as the title keeps them (more is finer; 0 none).
#[cfg(feature = "diagnostics")]
pub mod mips {
    use crate::frame;
    use std::array;
    use std::collections::{HashMap, VecDeque};
    use std::mem;
    use std::ptr;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// A load then a drop of a slot, or the reverse, this many frames apart
    /// or fewer, is a reversal.
    const REVERSAL: u64 = 120;
    /// Events of a slot kept for its history.
    const HISTORY: usize = 12;

    /// The title's addresses (absolute) the counts read.
    #[derive(Clone, Copy, Debug)]
    pub struct Globals {
        /// `g_tex_mip_slots`: a pointer to the 16-byte slots.
        pub slots: usize,
        /// `g_tex_mip_class_table`: 56-byte classes.
        pub classes: usize,
        /// The three job limits (u32, 4 apart).
        pub limits: usize,
        /// `g_mem_stream_starved` (u8), `g_mem_stream_pressure` (u8),
        /// `g_mem_stream_pressure_reserve` (u64 bytes),
        /// `g_mem_stream_pool_used` (u64 bytes), `g_mem_stream_pool_budget`
        /// (u64 bytes), `g_frame_step_ms_q` (u32).
        pub starved: usize,
        pub pressure: usize,
        pub reserve: usize,
        pub used: usize,
        pub budget: usize,
        pub step: usize,
        /// The streaming tick's viewport (f32 field of view, f32 aspect,
        /// u32 width); four f32 (the projected scale at 3840x2160, the
        /// current viewport's, exp2(-mip bias) and its square); the
        /// samplers' global mip bias (f32).
        pub view: usize,
        pub scales: usize,
        pub mip_bias: usize,
        /// The streaming motion state (`tex_stream_motion_state_update_q`):
        /// +0x10 the speed (f32), +0x1D the byte that lets a rising band
        /// be lowered at speed, +0x30 the speed it is lowered from (f32).
        pub motion: usize,
    }

    static AT: std::sync::OnceLock<Globals> = std::sync::OnceLock::new();

    /// The detours are placed; `at` the title's addresses.
    pub fn hooked(globals: Globals) {
        let _ = AT.set(globals);
    }

    /// # Safety
    /// `at` is a title address of a live `T`.
    unsafe fn read<T: Copy>(location: usize) -> T {
        // SAFETY: as the caller says.
        unsafe { ptr::read_volatile(location as *const T) }
    }

    /// A slot's (texture, requested +12, last queued +13, resident +14).
    fn slot(globals: &Globals, index: u16) -> Option<(usize, u8, u8, u8)> {
        // SAFETY: the title's slot array pointer and, when set, its slots
        // (the index is the title's own).
        unsafe {
            let base = read::<usize>(globals.slots);
            if base == 0 {
                return None;
            }
            let s = base + 16 * usize::from(index);
            Some((
                read::<usize>(s),
                read::<u8>(s + 12),
                read::<u8>(s + 13),
                read::<u8>(s + 14),
            ))
        }
    }

    #[derive(Default)]
    struct Slot {
        /// (frame, event): `+n` / `-n` a swap-in to n levels (a load, a
        /// drop), `=n` one with no change, `?n` asked for n.
        history: VecDeque<(u64, char, u8)>,
        /// The last swap-in's level, its direction (1 load, -1 drop) and
        /// frame.
        level: Option<u8>,
        direction: i8,
        changed: u64,
        /// Since the last line: swap-ins, reversals; since the start:
        /// reversals.
        swaps: u32,
        reversals: u32,
        reversals_all: u64,
        /// The texture's width, height, format (the title's code) and
        /// levels, from its `title_tex_desc` at the last swap-in.
        shape: (u16, u16, u8, u8),
    }

    impl Slot {
        fn note(&mut self, frame: u64, subject: char, level: u8) {
            if self.history.len() == HISTORY {
                self.history.pop_front();
            }
            self.history.push_back((frame, subject, level));
        }
    }

    static SLOTS: Mutex<Option<HashMap<u16, Slot>>> = Mutex::new(None);

    fn with_slot<R>(index: u16, callback: impl FnOnce(&mut Slot) -> R) -> R {
        let mut slots = SLOTS.lock().unwrap_or_else(|error| error.into_inner());
        callback(
            slots
                .get_or_insert_with(HashMap::new)
                .entry(index)
                .or_default(),
        )
    }

    /// Counts since the last line.
    #[derive(Clone, Copy)]
    #[repr(usize)]
    enum N {
        /// `tex_mip_job_add_entry_q`: asked; added, refused for the job's
        /// pages, refused for its ring; asks for more levels than the
        /// slot's last queued, for fewer.
        Asked,
        Added,
        AskPages,
        AskRing,
        AskMore,
        AskFewer,
        /// `tex_mip_request_eligible_q`: calls; refusals unforced by the
        /// fresh-load limit, the entry limit, the page limit, one job per
        /// texture; refusals with force (one job per texture).
        Eligible,
        RefusedFresh,
        RefusedEntries,
        RefusedPages,
        RefusedOneJob,
        RefusedForced,
        /// Swap-ins: loads, drops, no change.
        Loads,
        Drops,
        Same,
        /// Reversals of a slot.
        Reversals,
        /// `tex_stream_budget_lower_caps`: calls with a shortfall, the
        /// shortfall's bytes, the bytes the lowered caps save.
        LowerCalls,
        LowerShortfall,
        LowerSaved,
        /// `tex_stream_handle_release` of a live handle inside
        /// `tex_stream_records_expire_q` (a record timed out); elsewhere;
        /// `tex_stream_record_init_q` calls (records made).
        Expired,
        ReleasedElsewhere,
        RecordsMade,
        /// `tex_stream_owner_set_band` changes: to a finer band, to a
        /// coarser one (band 4, none, the coarsest).
        BandFiner,
        BandCoarser,
        /// Frames sampled; of them with the starved byte set, with
        /// pressure.
        Frames,
        StarvedFrames,
        PressureFrames,
        Count,
    }

    static C: [AtomicU64; N::Count as usize] = [const { AtomicU64::new(0) }; N::Count as usize];
    /// The frame step's least and most over the frames sampled.
    static STEP: [AtomicU64; 2] = [AtomicU64::new(u64::MAX), AtomicU64::new(0)];
    /// Frames sampled in which the title's speed was at or over the one
    /// it lowers rising bands from, with the byte that lets it set; and
    /// the greatest speed sampled, in thousandths.
    static AT_SPEED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    fn add(n: N, number: u64) {
        C[n as usize].fetch_add(number, Relaxed);
    }

    /// `tex_mip_job_add_entry_q(job, texinfo, target, prio)` returned
    /// `outcome`; `queued` is the slot's +13 byte before the call.
    pub fn asked(texinfo: usize, target: u8, queued: u8, outcome: u32) {
        add(N::Asked, 1);
        add(
            match outcome {
                0 => N::Added,
                1 => N::AskPages,
                _ => N::AskRing,
            },
            1,
        );
        if target > queued {
            add(N::AskMore, 1);
        } else if target < queued {
            add(N::AskFewer, 1);
        }
        // SAFETY: the title's texinfo, alive through its own call.
        let index = unsafe { read::<u16>(texinfo + 6) };
        let frame = frame::current();
        with_slot(index, |s| s.note(frame, '?', target));
    }

    /// The slot's +13 byte (last queued), before `tex_mip_job_add_entry_q`.
    pub fn queued(texinfo: usize) -> u8 {
        let Some(location) = AT.get() else { return 0 };
        // SAFETY: the title's texinfo, alive through its own call.
        let index = unsafe { read::<u16>(texinfo + 6) };
        slot(location, index).map_or(0, |value| value.2)
    }

    /// `tex_mip_request_eligible_q(class, slot, job, target, force)`
    /// returned `passed`.
    pub fn eligible(class: u32, index: u16, task: usize, target: u8, force: bool, passed: bool) {
        add(N::Eligible, 1);
        if passed {
            return;
        }
        if force {
            add(N::RefusedForced, 1);
            return;
        }
        let Some(location) = AT.get() else { return };
        // SAFETY: the title's job, classes and limits, as the function
        // read them (`MipCounts::eligible`).
        let (fresh_n, entries, pages, limits, n) = unsafe {
            let task = |number: usize| read::<u32>(task + number);
            let limits = [
                read::<u32>(location.limits),
                read::<u32>(location.limits + 4),
                read::<u32>(location.limits + 8),
            ];
            let n = (read::<u32>(location.classes + 56 * (class as usize & 0xFFF) + 4) >> 24) & 7;
            (task(0x90), task(0x70), task(0x74), limits, n)
        };
        let requested = slot(location, index).map_or(0, |value| value.1);
        let reason = if (requested == 0 || n >= u32::from(target)) && fresh_n >= limits[0] {
            N::RefusedFresh
        } else if entries >= limits[1] {
            N::RefusedEntries
        } else if pages > limits[2] {
            N::RefusedPages
        } else {
            N::RefusedOneJob
        };
        add(reason, 1);
    }

    /// `tex_mip_swap_in_levels(texinfo, entry)` returned: the slot's
    /// texture took `wanted` levels.
    pub fn swapped(texinfo: usize, desired: u8) {
        let Some(location) = AT.get() else { return };
        // SAFETY: the title's texinfo, alive through its own call.
        let index = unsafe { read::<u16>(texinfo + 6) };
        let Some((texture, _, _, _)) = slot(location, index) else {
            return;
        };
        // SAFETY: the slot's texture object (checked non-null), whose
        // `title_tex_desc` is at +0x38.
        let shape = (texture != 0).then(|| unsafe {
            let d = texture + 0x38;
            (
                read::<u16>(d),
                read::<u16>(d + 2),
                read::<u8>(d + 7),
                read::<u8>(d + 10),
            )
        });
        let frame = frame::current();
        let reversed = with_slot(index, |s| {
            if let Some(shape) = shape {
                s.shape = shape;
            }
            s.swaps += 1;
            let direction: i8 = match s.level {
                Some(was) if desired > was => 1,
                Some(was) if desired < was => -1,
                _ => 0,
            };
            s.note(frame, ['-', '=', '+'][(direction + 1) as usize], desired);
            s.level = Some(desired);
            if direction == 0 {
                add(N::Same, 1);
                return false;
            }
            add(if direction > 0 { N::Loads } else { N::Drops }, 1);
            let reversed = s.direction == -direction && frame.saturating_sub(s.changed) <= REVERSAL;
            if reversed {
                s.reversals += 1;
                s.reversals_all += 1;
            }
            (s.direction, s.changed) = (direction, frame);
            reversed
        });
        if reversed {
            add(N::Reversals, 1);
        }
    }

    /// `tex_stream_budget_lower_caps(&saved, shortfall, lo, hi)`: `saved`
    /// moved by `delta` bytes.
    pub fn lowered(shortfall: i64, delta: i64) {
        if shortfall == 0 {
            return;
        }
        add(N::LowerCalls, 1);
        add(N::LowerShortfall, shortfall.unsigned_abs());
        add(N::LowerSaved, delta.unsigned_abs());
    }

    thread_local! {
        static EXPIRING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// The calling thread enters (true) or leaves `tex_stream_records_expire_q`.
    pub fn expiring(entering: bool) {
        EXPIRING.set(if entering {
            EXPIRING.get() + 1
        } else {
            EXPIRING.get().saturating_sub(1)
        });
    }

    /// `tex_stream_handle_release(handle)` of a live handle.
    pub fn released() {
        add(
            if EXPIRING.get() > 0 {
                N::Expired
            } else {
                N::ReleasedElsewhere
            },
            1,
        );
    }

    /// `tex_stream_record_init_q` was called.
    pub fn record_made() {
        add(N::RecordsMade, 1);
    }

    /// `tex_stream_owner_set_band(owner, band)` from band `old` (bands
    /// 0..3, 3 the finest; 4 none).
    pub fn band_set(previous: u8, updated: u8) {
        let rank = |number: u8| if number >= 4 { -1 } else { i32::from(number) };
        match rank(updated).cmp(&rank(previous)) {
            std::cmp::Ordering::Greater => add(N::BandFiner, 1),
            std::cmp::Ordering::Less => add(N::BandCoarser, 1),
            std::cmp::Ordering::Equal => {}
        }
    }

    /// Once a frame (the frame's first drain of the texture events): the
    /// starved and pressure bytes and the frame step, sampled.
    pub(crate) fn frame() {
        let Some(location) = AT.get() else { return };
        // SAFETY: the title's globals.
        let (starved, pressure, step) = unsafe {
            (
                read::<u8>(location.starved),
                read::<u8>(location.pressure),
                read::<u32>(location.step),
            )
        };
        add(N::Frames, 1);
        add(N::StarvedFrames, u64::from(starved != 0));
        add(N::PressureFrames, u64::from(pressure != 0));
        STEP[0].fetch_min(u64::from(step), Relaxed);
        STEP[1].fetch_max(u64::from(step), Relaxed);
        // SAFETY: the title's globals.
        let (speed, lets, origin) = unsafe {
            (
                read::<f32>(location.motion + 0x10),
                read::<u8>(location.motion + 0x1D),
                read::<f32>(location.motion + 0x30),
            )
        };
        AT_SPEED[0].fetch_add(u64::from(lets == 1 && speed >= origin), Relaxed);
        AT_SPEED[1].fetch_max((speed.max(0.0) * 1000.0) as u64, Relaxed);
    }

    /// The lines, at each report.
    pub(crate) fn report(frames: f64) {
        let Some(at) = AT.get() else { return };
        let c: [u64; N::Count as usize] = array::from_fn(|i| C[i].swap(0, Relaxed));
        let per = |n: N| c[n as usize] as f64 / frames;
        let step = [STEP[0].swap(u64::MAX, Relaxed), STEP[1].swap(0, Relaxed)];
        // SAFETY: the title's globals.
        let (starved, pressure, reserve, used, budget, step_now) = unsafe {
            (
                read::<u8>(at.starved),
                read::<u8>(at.pressure),
                read::<u64>(at.reserve),
                read::<u64>(at.used),
                read::<u64>(at.budget),
                read::<u32>(at.step),
            )
        };
        let mb = |number: u64| number as f64 / (1 << 20) as f64;
        let (changed, reversing, reversals, mut top) = {
            let mut this_slots = SLOTS.lock().unwrap_or_else(|error| error.into_inner());
            let slots = this_slots.get_or_insert_with(HashMap::new);
            let modified = slots
                .values()
                .filter(|this_slot| this_slot.swaps > 0)
                .count();
            let reversing = slots
                .values()
                .filter(|this_slot| this_slot.reversals > 0)
                .count();
            let reversals: u64 = slots
                .values()
                .map(|this_slot| u64::from(this_slot.reversals))
                .sum();
            let mut top: Vec<(u16, u32, u64, (u16, u16, u8, u8), String)> = slots
                .iter()
                .filter(|(_, s)| s.reversals > 0)
                .map(|(&i, s)| {
                    let history: Vec<String> = s
                        .history
                        .iter()
                        .map(|&(item, this_item, inner_item)| {
                            format!("{this_item}{inner_item}@{item}")
                        })
                        .collect();
                    (i, s.reversals, s.reversals_all, s.shape, history.join(" "))
                })
                .collect();
            for this_slot in slots.values_mut() {
                this_slot.swaps = 0;
                this_slot.reversals = 0;
            }
            (modified, reversing, reversals, mem::take(&mut top))
        };
        top.sort_unstable_by(|first, second| {
            second
                .1
                .cmp(&first.1)
                .then(second.2.cmp(&first.2))
                .then(first.0.cmp(&second.0))
        });
        tracing::debug!(
            "  mip slots: changed {changed} (swap-ins per frame: loads {:.1}, drops {:.1}, no change {:.1}); reversed \
             within {REVERSAL} frames {reversing} slots, {reversals} times; asks per frame {:.1} (added {:.1}, refused \
             for the job's pages {:.2}, its ring {:.2}; for more levels than last queued {:.1}, fewer {:.1}); \
             eligibility per frame {:.1}, refused unforced by the fresh-load limit {:.2}, the entry limit {:.2}, the \
             page limit {:.2}, one job per texture {:.2}, forced {:.2}",
            per(N::Loads),
            per(N::Drops),
            per(N::Same),
            per(N::Asked),
            per(N::Added),
            per(N::AskPages),
            per(N::AskRing),
            per(N::AskMore),
            per(N::AskFewer),
            per(N::Eligible),
            per(N::RefusedFresh),
            per(N::RefusedEntries),
            per(N::RefusedPages),
            per(N::RefusedOneJob),
            per(N::RefusedForced),
        );
        // SAFETY: the title's globals.
        let (view, scales, bias) = unsafe {
            (
                read::<[f32; 2]>(at.view),
                read::<[f32; 4]>(at.scales),
                read::<f32>(at.mip_bias),
            )
        };
        // SAFETY: the same.
        let width = unsafe { read::<u32>(at.view + 8) };
        tracing::debug!(
            "  mip stream scales, as the title holds them now: viewport {width} wide, aspect {:.3}, field of view \
             {:.2}; projected scale {:.4} against {:.4} at 3840x2160 (the scan's distance scale {:.3}); the \
             samplers' global mip bias {bias:.3}, so the bands' scale {:.3}; the title's speed at or over the \
             one it lowers rising bands from ({:.2}) in {} of {} frames, the greatest {:.2}",
            view[1],
            view[0],
            scales[1],
            scales[0],
            if scales[0] != 0.0 {
                scales[1] / scales[0]
            } else {
                0.0
            },
            scales[3],
            // SAFETY: the title's global.
            unsafe { read::<f32>(at.motion + 0x30) },
            AT_SPEED[0].swap(0, Relaxed),
            c[N::Frames as usize],
            AT_SPEED[1].swap(0, Relaxed) as f64 / 1000.0,
        );
        tracing::debug!(
            "  mip stream memory: starved now {starved}, in {} of {} frames; pressure now {pressure}, in {} frames; \
             reserve {:.1} MB; pool used {:.1} MB of a budget of {:.1} MB; frame step {step_now} ms (least {}, most \
             {}); budget lowering per frame {:.2} calls, shortfall {:.2} MB, saved {:.2} MB; records timed out per \
             frame {:.1}, other handle releases {:.1}, records made {:.1}; owner band changes per frame finer {:.1}, \
             coarser {:.1}",
            c[N::StarvedFrames as usize],
            c[N::Frames as usize],
            c[N::PressureFrames as usize],
            mb(reserve),
            mb(used),
            mb(budget),
            if step[0] == u64::MAX { 0 } else { step[0] },
            step[1],
            per(N::LowerCalls),
            mb(c[N::LowerShortfall as usize]) / frames,
            mb(c[N::LowerSaved as usize]) / frames,
            per(N::Expired),
            per(N::ReleasedElsewhere),
            per(N::RecordsMade),
            per(N::BandFiner),
            per(N::BandCoarser),
        );
        for (index, reversals, all, (w, h, format, levels), history) in top.iter().take(16) {
            tracing::debug!(
                "  mip slot {index} reversed {reversals} times ({all} since the start): {w}x{h} format {format} {levels} \
                 levels; last events (+n load to n levels, -n drop, =n no change, ?n asked, @frame) {history}"
            );
        }
    }
}

#[cfg(test)]
mod release_accounting_tests {
    use std::sync::{Condvar, Mutex};

    use super::{Bytes, drop_for_release, settle_reading};

    #[test]
    fn read_late_release_during_read_restores_queue_bytes_without_affecting_unrelated_uploads() {
        let unrelated = 4096u64;
        let f_total = 16384u64;

        let mut q_bytes = unrelated + f_total;
        let state = Mutex::new(Bytes::Reading);
        let settled = Condvar::new();

        assert_eq!(drop_for_release(&state, &settled), Some(0));
        assert!(matches!(*state.lock().unwrap(), Bytes::Dropped));
        assert_eq!(q_bytes, unrelated + f_total);

        let retained = settle_reading(
            &state,
            &settled,
            Bytes::Read(None, f_total),
            f_total,
            false,
            |n| {
                q_bytes = q_bytes.saturating_sub(n);
            },
        );
        assert!(!retained);
        assert_eq!(q_bytes, unrelated);

        let drain_state = Mutex::new(Bytes::Reading);
        let drain_settled = Condvar::new();
        assert_eq!(drop_for_release(&drain_state, &drain_settled), Some(0));
        let mut drain_q_bytes = unrelated;
        let kept_drain = settle_reading(
            &drain_state,
            &drain_settled,
            Bytes::Read(None, 0),
            f_total,
            true,
            |n| {
                drain_q_bytes = drain_q_bytes.saturating_sub(n);
            },
        );
        assert!(!kept_drain);
        assert_eq!(drain_q_bytes, unrelated);

        let mut normal_q_bytes = unrelated + f_total;
        let normal_state = Mutex::new(Bytes::Reading);
        let normal_settled = Condvar::new();
        let kept_normal = settle_reading(
            &normal_state,
            &normal_settled,
            Bytes::Read(None, f_total),
            f_total,
            false,
            |n| {
                normal_q_bytes = normal_q_bytes.saturating_sub(n);
            },
        );
        assert!(kept_normal);
        assert_eq!(normal_q_bytes, unrelated + f_total);
        let freed =
            drop_for_release(&normal_state, &normal_settled).expect("Read transitions to Dropped");
        normal_q_bytes = normal_q_bytes.saturating_sub(freed);
        assert_eq!(normal_q_bytes, unrelated);
    }

    #[test]
    fn drop_for_release_handles_waiting_and_is_idempotent_when_already_dropped() {
        let state = Mutex::new(Bytes::Waiting);
        let settled = Condvar::new();
        assert_eq!(drop_for_release(&state, &settled), Some(0));
        assert!(matches!(*state.lock().unwrap(), Bytes::Dropped));
        assert_eq!(drop_for_release(&state, &settled), None);
    }
}

#[cfg(test)]
mod popin_and_thick3d_tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use velo_formats::texture::{Desc, Dimension, Layout, Swizzle};

    use super::{
        LackingWatch, StagingPool, adaptive_batch_size, parse_bink_pool, parse_upload_bound_mb,
        runs, video_pool_bucket,
    };

    #[test]
    fn rotating_cursor_visits_all_1024_persistent_incomplete_textures_within_4_cycles() {
        let mut watch = LackingWatch::new();
        // 1,024 persistent incomplete placed textures spanning low + high guest addresses.
        let low: Vec<u64> = (0..512)
            .map(|index| 0x1_0000_0000 + index * 0x1_0000)
            .collect();
        let high: Vec<u64> = (0..512)
            .map(|index| 0x8_0000_0000 + index * 0x1_0000)
            .collect();
        let everything: Vec<u64> = low.iter().chain(&high).copied().collect();
        for &addr in &everything {
            watch.insert(addr, 10);
        }
        assert_eq!(watch.entries.len(), 1024);

        // Fixed 256-entry batches must visit all 1,024 entries in exactly 4 cycles (zero starvation).
        let mut visited = HashSet::new();
        let mut wraps = 0u32;
        for cycle in 0..4 {
            let batch = watch.take_batch(256);
            assert_eq!(
                batch.len(),
                256,
                "cycle {cycle} should scan full 256-entry batch"
            );
            let latest = batch.last().map(|&(item, _)| item);
            for (addr, wrapped) in batch {
                visited.insert(addr);
                if wrapped {
                    wraps += 1;
                }
            }
            watch.commit_scan(latest, &[], &[], 10 + (cycle as u64 + 1) * 8);
        }
        assert_eq!(
            visited.len(),
            1024,
            "all 1,024 low+high addresses must be visited within 4 scan cycles"
        );
        for &addr in &high {
            assert!(
                visited.contains(&addr),
                "high address {addr:#x} must not be starved"
            );
        }
        assert_eq!(
            wraps, 0,
            "4 exact quarters finish right at the high tail before wrapping"
        );

        // 5th cycle wraps cleanly back to the lowest address.
        let batch5 = watch.take_batch(256);
        assert_eq!(batch5.len(), 256);
        assert_eq!(batch5[0], (low[0], true));
    }

    #[test]
    fn adaptive_batch_scales_above_512_and_resumes_at_budget_cutoff_tracking_latency() {
        assert_eq!(adaptive_batch_size(0), 0);
        assert_eq!(adaptive_batch_size(200), 200);
        assert_eq!(adaptive_batch_size(512), 256);
        assert_eq!(adaptive_batch_size(1024), 512);
        assert_eq!(adaptive_batch_size(4096), 1024);

        let mut watch = LackingWatch::new();
        for index in 0..1024u64 {
            watch.insert(0x2000_0000 + index * 0x1000, 100);
        }
        // Adaptive batch visits all 1,024 in <= 2 cycles.
        let mut visited = HashSet::new();
        for cycle in 0..2 {
            let batch = watch.take_batch(adaptive_batch_size(watch.entries.len()));
            assert_eq!(batch.len(), 512);
            let latest = batch.last().map(|&(item, _)| item);
            for (address, _) in batch {
                visited.insert(address);
            }
            watch.commit_scan(latest, &[], &[], 108 + cycle * 8);
        }
        assert_eq!(visited.len(), 1024);

        // Simulate budget cutoff after processing only 10 items of a batch: next scan resumes at item 11.
        let mut cut_watch = LackingWatch::new();
        let addresses: Vec<u64> = (0..30).map(|index| 0x5000 + index * 0x100).collect();
        for &address in &addresses {
            cut_watch.insert(address, 50);
        }
        let b1 = cut_watch.take_batch(20);
        let processed_10 = &b1[..10];
        let commit1 = cut_watch.commit_scan(
            processed_10.last().map(|&(item, _)| item),
            &[addresses[2]], // promoted after 25 frames
            &[addresses[5]], // gone from registry (must not count as latency)
            75,
        );
        assert_eq!(commit1.incomplete_total, 28);
        assert_eq!(commit1.lat_count, 1);
        assert_eq!(commit1.lat_sum, 25);
        assert_eq!(commit1.lat_max, 25);

        let b2 = cut_watch.take_batch(5);
        assert_eq!(
            b2[0],
            (addresses[10], false),
            "next scan must resume right after budget cutoff"
        );
    }

    #[test]
    fn runs_guards_single_slab_thick_3d_texture_and_keeps_2d_single_slice_fast_path() {
        // 64x64x16 RGBA8 Standard64K -> thick 3D with block[2] == 16, so slices == 16 / 16 == 1!
        let thick_descriptor = Desc {
            dimension: Dimension::Tex3d,
            width: 64,
            height: 64,
            depth: 16,
            mips: 4,
            samples: 1,
            element_bytes: 4,
            block: 1,
            swizzle: Swizzle::SW_64KB_S,
        };
        let thick = Layout::new(&thick_descriptor).expect("valid thick 3D layout");
        assert!(thick.thick, "test layout must be thick 3D");
        assert_eq!(
            thick.slices, 1,
            "1-slab-deep thick 3D must have slices == 1 after slab-count fix"
        );
        assert_eq!(runs(&thick, 0), Some(vec![(0, thick.size)]));
        assert_eq!(
            runs(&thick, 1),
            None,
            "1-slab-deep thick 3D texture must NOT take the 2D slices==1 prefix shortcut"
        );

        // 2D single-slice texture still takes the fast prefix path for first > 0.
        let tex2d_descriptor = Desc {
            dimension: Dimension::Tex2d,
            width: 64,
            height: 64,
            depth: 1,
            mips: 4,
            samples: 1,
            element_bytes: 4,
            block: 1,
            swizzle: Swizzle::SW_64KB_S,
        };
        let tex2d = Layout::new(&tex2d_descriptor).expect("valid 2D layout");
        assert!(!tex2d.thick);
        assert_eq!(tex2d.slices, 1);
        assert_eq!(runs(&tex2d, 1), Some(vec![(0, tex2d.bytes_from(1))]));
    }

    #[test]
    fn video_staging_pool_recycles_only_retired_buffers_and_caps_bytes() {
        assert_eq!(video_pool_bucket(0), None);
        assert_eq!(video_pool_bucket(1024), Some(64 << 10));
        assert_eq!(video_pool_bucket(256 << 10), Some(256 << 10));
        assert_eq!(video_pool_bucket(3 << 20), Some(4 << 20));
        assert_eq!(video_pool_bucket((4 << 20) + 1), None);
        assert!(parse_bink_pool(None));
        assert!(!parse_bink_pool(Some("0")));
        assert!(!parse_bink_pool(Some("off")));
        assert_eq!(parse_upload_bound_mb(None, 256), 256);
        assert_eq!(parse_upload_bound_mb(Some("512"), 256), 512);
        assert_eq!(parse_upload_bound_mb(Some("16"), 256), 64);
        assert_eq!(parse_upload_bound_mb(Some("9999"), 256), 1024);

        let mut pool: StagingPool<u32> = StagingPool::new(2, 512 << 10);
        let b1 = Arc::new(1u32);
        pool.insert(256 << 10, b1.clone());
        // `b1` is still held (in flight on GPU): pool must NOT hand it out.
        assert!(pool.try_acquire(256 << 10).is_none());

        // Simulate GPU retirement dropping `b1`: now pool recycles the exact same Arc.
        drop(b1);
        let reused = pool
            .try_acquire(256 << 10)
            .expect("retired buffer must be recycled");
        assert_eq!(*reused, 1);
        // While `reused` is held in flight again, pool must refuse to double-allocate it.
        assert!(pool.try_acquire(256 << 10).is_none());

        // Insert a second buffer; drop `reused` so pool can evict an idle slot on 3rd insert.
        let b2 = Arc::new(2u32);
        pool.insert(256 << 10, b2.clone());
        drop(reused);
        let b3 = Arc::new(3u32);
        pool.insert(256 << 10, b3.clone());
        assert_eq!(pool.entries.len(), 2);
        assert_eq!(pool.total_bytes, 512 << 10);
        // `b2` and `b3` are both in-flight, so the evicted slot must have been the idle `b1`.
        drop(b2);
        drop(b3);
        let got1 = pool.try_acquire(256 << 10).unwrap();
        let got2 = pool.try_acquire(256 << 10).unwrap();
        let mut ids = [*got1, *got2];
        ids.sort();
        assert_eq!(ids, [2, 3]);
    }
}

#[cfg(test)]
mod queue_epoch_tests {
    use std::sync::{Condvar, Mutex};

    use super::{Bytes, Queue, drop_for_release, settle_reading};
    const BOUND: u64 = 64 << 20;

    #[test]
    fn a_release_across_a_drain_does_not_take_a_newer_reservation() {
        let (f_total, newer) = (16384u64, 4096u64);
        let mut queue = Queue::default();
        queue.bytes += f_total;
        let reserved_in = queue.epoch;
        let current_state = Mutex::new(Bytes::Reading);
        let settled = Condvar::new();
        assert_eq!(drop_for_release(&current_state, &settled), Some(0));
        queue.taken();
        assert_eq!(queue.bytes, 0);
        queue.bytes += newer;
        let retained = settle_reading(
            &current_state,
            &settled,
            Bytes::Read(None, f_total),
            f_total,
            false,
            |n| queue.unreserve(reserved_in, n),
        );
        assert!(!retained);
        assert_eq!(queue.bytes, newer);

        queue.bytes += f_total;
        let current_time = queue.epoch;
        queue.unreserve(current_time, f_total);
        assert_eq!(queue.bytes, newer);
    }

    #[test]
    fn a_dropped_read_reserves_nothing() {
        let queue = Queue {
            bytes: 0,
            ..Queue::default()
        };
        for by_drain in [false, true] {
            assert!(!queue.may_reserve(false, by_drain, 16384, BOUND));
            assert!(queue.may_reserve(true, by_drain, 16384, BOUND));
        }
        let full = Queue {
            bytes: BOUND,
            ..Queue::default()
        };
        assert!(!full.may_reserve(true, false, 1, BOUND));
        assert!(full.may_reserve(true, true, 1, BOUND));
    }
}

#[cfg(test)]
mod upload_arena_owner_tests {
    use super::{Queue, Want, default_bound_mb, parse_upload_bound_mb, upload_then_in};
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
    use std::sync::{Condvar, Mutex, mpsc};

    #[test]
    fn upload_bound_drops_to_128_mib_on_cards_under_10_gib_or_16_gib_of_ram() {
        const GIB: u64 = 1 << 30;
        assert_eq!(default_bound_mb(Some(32 * GIB), Some(64 * GIB)), 256);
        assert_eq!(default_bound_mb(Some(10 * GIB), Some(16 * GIB + 1)), 256);
        assert_eq!(default_bound_mb(Some(10 * GIB - 1), Some(64 * GIB)), 128);
        assert_eq!(default_bound_mb(Some(8 * GIB), None), 128);
        assert_eq!(default_bound_mb(Some(24 * GIB), Some(16 * GIB)), 128);
        assert_eq!(
            default_bound_mb(Some(24 * GIB), Some(15 * GIB + 900 * (1 << 20))),
            128
        );
        assert_eq!(default_bound_mb(None, None), 256);
        assert_eq!(parse_upload_bound_mb(None, 128), 128);
        assert_eq!(parse_upload_bound_mb(Some("256"), 128), 256);
        assert_eq!(parse_upload_bound_mb(Some("junk"), 128), 128);
    }

    #[test]
    fn upload_arena_wait_rechecks_epoch_after_release_or_drain() {
        for drained in [false, true] {
            let queue: Mutex<Option<Queue>> = Mutex::new(None);
            let created = Condvar::new();
            let released = AtomicBool::new(false);
            let looks = AtomicUsize::new(0);
            let visited = AtomicU64::new(u64::MAX);
            let (makers, most_makers, requested) = (
                AtomicUsize::new(0),
                AtomicUsize::new(0),
                AtomicUsize::new(0),
            );
            let (go, wait_go) = mpsc::channel::<()>();
            let (owning, owner_in) = mpsc::channel::<()>();
            let (queue, created, released, looks, visited) =
                (&queue, &created, &released, &looks, &visited);
            let (makers, most_makers, requested) = (&makers, &most_makers, &requested);
            let enter = move || {
                requested.fetch_add(1, SeqCst);
                most_makers.fetch_max(makers.fetch_add(1, SeqCst) + 1, SeqCst);
            };
            let (holder, waiter) = std::thread::scope(|s| {
                let holder = s.spawn(move || {
                    upload_then_in(
                        queue,
                        created,
                        move |want| {
                            assert!(matches!(want, Want::Arena));
                            enter();
                            owning.send(()).expect("the test waits for the owner");
                            wait_go.recv().expect("the test lets the owner go");
                            makers.fetch_sub(1, SeqCst);
                            None
                        },
                        4096,
                        |_| true,
                        |_, _| (),
                    )
                });
                owner_in.recv().expect("the owner makes the arena");
                let waiter = s.spawn(move || {
                    upload_then_in(
                        queue,
                        created,
                        move |want| {
                            assert!(matches!(want, Want::Arena));
                            enter();
                            makers.fetch_sub(1, SeqCst);
                            None
                        },
                        4096,
                        |q| {
                            looks.fetch_add(1, SeqCst);
                            visited.store(q.epoch, SeqCst);
                            !released.load(SeqCst)
                        },
                        |_, _| (),
                    )
                });
                while looks.load(SeqCst) == 0 {
                    std::thread::yield_now();
                }
                {
                    let mut this_queue = queue.lock().unwrap_or_else(|error| error.into_inner());
                    let or_insert_with = this_queue.get_or_insert_with(Queue::default);
                    assert!(
                        or_insert_with.making,
                        "the owner holds the making while the waiter looks"
                    );
                    if drained {
                        or_insert_with.taken();
                    } else {
                        released.store(true, SeqCst);
                    }
                }
                go.send(()).expect("the owner is still making");
                (
                    holder.join().expect("owner"),
                    waiter.join().expect("waiter"),
                )
            });
            assert!(holder.is_none() && waiter.is_none());
            assert_eq!(most_makers.load(SeqCst), 1, "one arena is made at a time");
            assert!(
                looks.load(SeqCst) >= 2,
                "the waiter looked again after the wait"
            );
            assert!(
                !queue
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .as_ref()
                    .expect("a queue")
                    .making
            );
            if drained {
                assert_eq!(
                    visited.load(SeqCst),
                    1,
                    "the look after the wait saw the drain's epoch"
                );
                assert_eq!(
                    requested.load(SeqCst),
                    2,
                    "the waiter makes the next arena once the owner gave up"
                );
            } else {
                assert_eq!(requested.load(SeqCst), 1, "a released read makes no arena");
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static TEST_RESOLVED_MIP: std::cell::OnceCell<std::cell::Cell<Option<u32>>> =
        const { std::cell::OnceCell::new() };
}

#[cfg(test)]
#[test]
#[inline(never)]
fn same_placed_record_promotes_live_and_staged_srvs_twice() {
    use crate::descriptor::{self, stage};

    const CHILD: &str = "VELO_TEST_PLACED_MIP_PROMOTION_CHILD";
    if env::var_os(CHILD).is_none() {
        let executable = env::current_exe().unwrap();
        for chosen_mode in ["0", "1"] {
            let output = std::process::Command::new(&executable)
                .args([
                    "--exact",
                    "texevents::same_placed_record_promotes_live_and_staged_srvs_twice",
                ])
                .env(CHILD, chosen_mode)
                .env("VELO_W4_PLACED_SRV_CACHE", chosen_mode)
                .env("VELO_FILLED_LEVELS", "1")
                .env("VELO_ASYNC_RESIDENT", "0")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "cache={chosen_mode}: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    }
    assert_eq!(
        crate::w4::placed_srv_cache(),
        env::var(CHILD).unwrap() == "1"
    );
    let heap = descriptor::host::HostHeap::new(false, 32).expect("host view heap");
    let mut backing = [0u64; 4];
    let raw_handle = backing.as_mut_ptr() as u64;
    let address = 0x3_4000_0000;
    let lookup_key = [3, 0, 0, 0, 64, 0, 64, 0x40001, 28, 1, 0, 1, 0, 0];
    let shape = Arc::new(make_shape(&lookup_key, 0, false).unwrap());
    let hosted = Arc::new(Hosted::described(
        resource::placed_host_desc(&shape.desc).unwrap(),
        shape.desc,
        NEW,
    ));
    hosted.set_sent(1);
    hosted.present.store(3, Relaxed);
    let late = Late::new(hosted.clone(), shape.clone(), address);
    with_registry(|r| {
        hosted.enter();
        r.entries.insert(
            address,
            Entry {
                key: lookup_key,
                first: 0,
                serial: 1,
                kind: NEW,
                shape,
                hosted,
                hash: None,
                frame: 0,
                #[cfg(feature = "diagnostics")]
                chain: Default::default(),
            },
        );
    });
    let mut data_words = [0; 16];
    data_words[..12].copy_from_slice(&[
        28,
        4,
        0x1688,
        0,
        0,
        4,
        0,
        0,
        0,
        0,
        address as u32,
        (address >> 32) as u32,
    ]);
    descriptor::write_mip_view(raw_handle, View::placed(false, lookup_key, data_words));
    let record = descriptor::staged_record(raw_handle).unwrap();
    let raw_value = descriptor::record_words(raw_handle);
    let mut live = stage::Live::default();
    live.begin();
    TEST_RESOLVED_MIP.with(|level| {
        let level = level.get_or_init(Default::default);
        let mut previous = None;
        for first in [3, 2, 1] {
            if first < 3 {
                let earlier = late.hosted.present.swap(first, Relaxed);
                filled_read(&late, earlier);
                assert_eq!(with_queue(|q| mem::take(&mut q.remakes)), [raw_handle]);
            }
            level.set(None);
            heap.remake(0, raw_handle, descriptor::host::By::Drain);
            assert!(heap.keeps(0));
            assert_eq!(level.get(), Some(first));
            level.set(None);
            let stage::Got::Staged(taken) = stage::take(&record, &live) else {
                panic!("expected a staged SRV");
            };
            assert_eq!(level.get(), Some(first));
            assert_ne!(previous, Some(taken.index()));
            assert!(matches!(stage::take(&record, &live), stage::Got::Staged(cached) if cached.index() == taken.index()));
            assert_eq!(descriptor::record_words(raw_handle), raw_value);
            previous = Some(taken.index());
        }
    });
}
