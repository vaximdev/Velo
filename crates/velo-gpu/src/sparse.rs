//! Buffers whose card memory follows their use: ray tracing's structure memory and positions'
//! pool (`crate::rt`) and the buffers of streamed geometry's pieces (`crate::pieces`), named by
//! addresses that must not change but used in a part of their size.
//!
//! A [`Sparse`] is a D3D12 reserved buffer (`CreateReservedResource`): its address range is its
//! whole size, and card memory is mapped into it chunk by chunk, a chunk a whole number of
//! 64 KiB tiles (`ID3D12CommandQueue::UpdateTileMappings`, whose ranges count "in tiles (not
//! bytes)"; a reserved resource may "have tiles from multiple heaps"). The memory of a chunk is
//! a piece of a heap of `crate::heaps` (kind `Card`, [`crate::heaps::Tiles`]), counted in the
//! memory account (`crate::hostmem`, the pool of the buffer's [`Class`]) while the chunk holds
//! it and back in the heaps when it does not. A buffer's layout is row-major, reserved or not, so its bytes
//! are where a whole buffer's are.
//!
//! Reserved resources need tiled resources tier 1 (`D3D12_FEATURE_D3D12_OPTIONS`); below it
//! they "cannot be used, not even for buffers". There, or where the creation fails,
//! [`Sparse::new`] makes nothing and the caller makes the buffer whole.
//!
//! "Mappings start off all NULL when a resource is initially created", and on tier 1 "GPU
//! reads or writes to NULL mappings are undefined": nothing may touch a chunk that is not
//! mapped. So what uses bytes of a buffer holds a [`Span`] of them ([`Sparse::span`]): each
//! chunk it touches counts one more user, and a chunk with no memory takes its piece then, at
//! the call, so that a want of heap memory is known where the work can still be refused. The
//! span's drop counts the users down. A chunk is unmapped (no memory), taken (its piece, the
//! mapping not yet on a queue) or mapped. A taken chunk whose users go to none gives its piece
//! back at once: nothing on a queue maps it. A mapped chunk with no user for [`NORMAL_IDLE_US`] is
//! unmapped: a structure freed and another built in its place a frame later costs no queue
//! operation.
//!
//! Acceleration structures (the ray-tracing specification, "Acceleration structure memory
//! restrictions"): "if a tile is ever mapped into an ASB and a non-ASB simultaneously ... this
//! is an error", so a piece is in one buffer at a time: it goes back to the heaps only after
//! its mapping to NULL has run ([`send`]), and a buffer that ends maps its chunks to NULL
//! before its pieces go. "Mapping a tile into or out of an acceleration structure invalidates
//! that tile's contents": a chunk is mapped before the first build into it, and unmapped only
//! with no user, so with no structure that lies in it.
//!
//! The queue operations ([`send`], from `Host::submit` beside the layer's other sends, ahead of
//! the submission's lists and under the submission lock): every taken chunk is mapped, on the
//! graphics queue, the send marked so that every compute submission from here on goes behind
//! it; every chunk to be unmapped is mapped to NULL there, behind every compute flight in the
//! air, and its piece goes back once the submission has finished (`crate::host::retire`). All
//! of a buffer's mappings go to the one queue, so they run in the order they were decided. A
//! span taken while a list is recorded has its chunks mapped at the start of the next
//! submission, whichever it is, ahead of that submission's lists; the list is submitted then or
//! later, behind the mapping in the graphics queue's order or by the compute queue's wait for
//! the sends.
//!
//! The pieces' buffers ([`Class::Geometry`]) are written from the copy queue (a piece's bytes
//! going up, `Host::pieces_send`), which nothing above orders against the graphics queue. So
//! every send that maps a chunk of theirs is followed by a signal of a fence of its own on the
//! graphics queue (`Host::geometry_tiles_sent`), and the copy queue waits for it before the
//! copies of that submission or any later one (`Host::copies_behind_tiles`): a copy into a
//! piece runs with the piece's chunks mapped. An unmapping needs no such wait: a chunk is
//! unmapped only when no piece holds it, and one a piece takes after that is mapped anew, behind
//! the unmapping on the same queue. A copy queued for a piece released since
//! may run with its chunk unmapped, and is dropped there: such a buffer is reserved only from
//! tier 2, where "writes to NULL mappings are discarded" and reads of them give zeros (a read
//! rounded up past a piece's end may reach a chunk with no memory).
//!
//! Lock order: [`SPARSE`] is taken under any of `crate::rt`'s locks (a span dropped with a
//! structure's record, a range of the positions' pool, what a top level holds or what a heap
//! slot shows, under the lock of what held it) and under `crate::pieces`' state (a piece's
//! span taken and dropped), never before one; under it only the heaps'
//! lock is taken (a chunk's piece taken or given back), and under that the list of what was
//! made (`crate::made`, a new heap). The submission lock is held around
//! [`send`] and never taken under [`SPARSE`]; nothing is retired under it.

use crate::cardmem;
use crate::cardmem::LookState;
use crate::heaps;
use crate::heaps::Kind;
use crate::heaps::Tiles;
use crate::host;
use crate::host::Host;
use crate::hostmem::Pool;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::env;
use std::iter;
use std::mem;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// D3D12's tile.
const TILE: u64 = D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES as u64;

/// How long a mapped chunk stands with no user before it is unmapped, in microseconds.
const NORMAL_IDLE_US: u64 = 2_000_000;
/// Shortened idle grace (`0.5 s`) when over VRAM budget or at pressure >= 3 (`7132b81`).
const PRESSURE_IDLE_US: u64 = 500_000;

fn idle_timeout_for(pressure: u32, over_budget: impl FnOnce() -> bool) -> u64 {
    if pressure >= 3 || over_budget() {
        PRESSURE_IDLE_US
    } else {
        NORMAL_IDLE_US
    }
}

fn idle_timeout_us() -> u64 {
    idle_timeout_for(cardmem::pressure_level(), || {
        cardmem::look_state() == LookState::PastBudget
            || cardmem::figures_readonly(false).is_some_and(|value| value.over_budget())
    })
}

fn idle_cutoff(current_time: u64, oldest: u64, timeout: impl FnOnce() -> u64) -> Option<u64> {
    if oldest == u64::MAX || current_time.saturating_sub(oldest) < PRESSURE_IDLE_US {
        return None;
    }
    let wait = timeout();
    (current_time.saturating_sub(oldest) >= wait).then(|| current_time.saturating_sub(wait))
}

/// What a buffer is for, for the counts.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// The positions' pool.
    Positions = 0,
    /// The title's structure memory.
    Structures = 1,
    /// The buffers of streamed geometry's pieces.
    Geometry = 2,
}

/// How many [`Class`]es there are.
const CLASSES: usize = 3;

impl Class {
    fn tile_kind(self) -> Kind {
        match self {
            Class::Positions => Kind::CardRtTiles,
            Class::Structures | Class::Geometry => Kind::CardTiles,
        }
    }

    /// The pool of the memory account its chunks' memory is counted in.
    fn pool(self) -> Pool {
        match self {
            Class::Positions | Class::Structures => Pool::RayTracing,
            Class::Geometry => Pool::Geometry,
        }
    }

    /// The least tiled resources tier a buffer of it is reserved at: where nothing touches a
    /// chunk that is not mapped, the first; where a read or a late write may (module comment,
    /// the pieces' buffers), the second.
    fn tier(self) -> i32 {
        match self {
            Class::Positions | Class::Structures => D3D12_TILED_RESOURCES_TIER_1.0,
            Class::Geometry => D3D12_TILED_RESOURCES_TIER_2.0,
        }
    }
}

/// A reserved buffer, mapped where it is used. Its memory is let go when the last holder drops
/// it: the owner and every [`Span`] of it.
pub(crate) struct Sparse {
    id: u64,
    resource: ID3D12Resource,
    width: u64,
    /// A chunk's bytes: whole tiles.
    chunk: u64,
    class: Class,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Sparse {}
// SAFETY: as above.
unsafe impl Sync for Sparse {}

/// Chunks `first` to `last` of a [`Sparse`] in use: mapped from the next submission on, and not
/// unmapped while the span is held.
pub(crate) struct Span {
    sparse: Arc<Sparse>,
    first: u32,
    last: u32,
}

/// A chunk with memory: its users, its piece, whether its mapping was sent, and since when it
/// has had no user (the time its last user went, in [`crate::host::now_us`]'s microseconds).
struct Chunk {
    users: u32,
    tiles: Tiles,
    mapped: bool,
    idle_at: Option<u64>,
}

/// A buffer alive, by its id: its chunks with memory, by index. `dead`: its owner and spans are
/// gone; its mapped chunks are mapped to NULL at the next [`send`], then it goes.
struct Entry {
    resource: ID3D12Resource,
    chunk: u64,
    width: u64,
    class: Class,
    chunks: BTreeMap<u32, Chunk>,
    dead: bool,
}

/// The buffers alive and the work for the next [`send`]: chunks taken (to be mapped), chunks
/// whose last user went (by that time, oldest first; one used again since is passed over), and
/// buffers ended with chunks mapped.
struct Registry {
    buffers: BTreeMap<u64, Entry>,
    next: u64,
    to_map: BTreeSet<(u64, u32)>,
    idle: VecDeque<(u64, u64, u32)>,
    dead: Vec<u64>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Registry {}

static SPARSE: Mutex<Registry> = Mutex::new(Registry {
    buffers: BTreeMap::new(),
    next: 0,
    to_map: BTreeSet::new(),
    idle: VecDeque::new(),
    dead: Vec::new(),
});

fn registry() -> MutexGuard<'static, Registry> {
    SPARSE.lock().unwrap_or_else(|error| error.into_inner())
}

/// Whether [`send`] has work: set under [`SPARSE`]'s lock, read without it.
/// Pending new chunk mappings or dead buffers that must run immediately.
static URGENT: AtomicBool = AtomicBool::new(false);
/// Timestamp (`now_us`) of the oldest idle mapped chunk, or `u64::MAX` when none.
static NEXT_IDLE_US: AtomicU64 = AtomicU64::new(u64::MAX);

/// The device's tiled resources tier, asked once (-1: not yet).
static TIER: AtomicI32 = AtomicI32::new(-1);

/// Per [`Class`]: reserved buffers alive, their bytes, bytes of chunks with memory, chunks
/// mapped; buffers made whole in place of reserved ones and spans refused for want of heap
/// memory, since the start; chunks mapped and unmapped since the last report.
static BUFFERS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static RESERVED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static HELD: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPPED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static WHOLE: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static REFUSED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static UNMAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];

/// The device's tiled resources tier (0 where it is not known).
fn tier(device: &ID3D12Device) -> i32 {
    let known = TIER.load(Ordering::Relaxed);
    if known >= 0 {
        return known;
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a struct of its size.
    let requested = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    let mut tier = if requested.is_ok() {
        options.TiledResourcesTier.0
    } else {
        0
    };
    // `VELO_RT_WHOLE`: the buffers are made whole whatever the device has, for a frame
    // capture: a replay builds the structures again in buffers it maps itself, and one of a
    // capture with reserved buffers stopped the card in a structure build (NVIDIA Nsight
    // Graphics 2026.4 under Proton; whether the mappings are why is not shown).
    // `VELO_WINE_NO_SPARSE` (on by default under Wine; `=0` turns it off): no reserved
    // buffers. A session on an RTX 5070 Ti (driver 620.73, Proton + vkd3d) ended with the
    // whole PC down, the kernel saying `intermapRegisterDmaMapping: Failed to insert new
    // mapping node` and `gpu_vaspace.c:1846/4155` asserts: the GPU virtual address space
    // map/unmap paths that vkd3d's sparse binding (UpdateTileMappings -> vkQueueBindSparse)
    // drives at every chunk map/unmap. Whole buffers take no such path.
    let no_sparse = match env::var("VELO_WINE_NO_SPARSE") {
        Ok(v) => v != "0",
        Err(_) => host::on_wine(),
    };
    if tier >= D3D12_TILED_RESOURCES_TIER_1.0 && no_sparse {
        tracing::warn!(
            tier,
            "VELO_WINE_NO_SPARSE: no reserved buffers (NVIDIA GPU VA mapping crash under Wine); ray tracing's \
             structure memory, positions' pool and streamed geometry's buffers are made whole (VELO_WINE_NO_SPARSE=0 to undo)"
        );
        tier = 0;
        TIER.store(tier, Ordering::Relaxed);
        return tier;
    }
    if tier >= D3D12_TILED_RESOURCES_TIER_1.0 && env::var_os("VELO_RT_WHOLE").is_some() {
        tracing::info!(
            tier,
            "VELO_RT_WHOLE: ray tracing's structure memory and positions' pool are made whole although the host \
             device has tiled resources"
        );
        tier = 0;
        TIER.store(tier, Ordering::Relaxed);
        return tier;
    }
    TIER.store(tier, Ordering::Relaxed);
    if tier < D3D12_TILED_RESOURCES_TIER_1.0 {
        tracing::warn!(
            tier,
            "no tiled resources on the host device: ray tracing's structure memory and positions' pool and the buffers of \
             streamed geometry are made whole"
        );
    } else {
        tracing::info!(
            tier,
            "tiled resources on the host device: ray tracing's structure memory and positions' pool are reserved buffers, \
             mapped where they are used; the buffers of streamed geometry too from tier 2"
        );
    }
    tier
}

/// A buffer of `class` was made whole where a reserved one was asked for (counted).
pub(crate) fn whole(class: Class) {
    WHOLE[class as usize].fetch_add(1, Ordering::Relaxed);
}

/// Round a non-empty byte width up to whole chunks without overflowing.
fn round_up_to_chunk(size: u64, chunk: u64) -> Option<u64> {
    if chunk == 0 {
        return None;
    }
    let size = size.max(1);
    let remainder = size % chunk;
    if remainder == 0 {
        Some(size)
    } else {
        size.checked_add(chunk - remainder)
    }
}

/// The inclusive chunk range touched by a byte span, clamped to the buffer.
fn span_chunks(width: u64, chunk: u64, location: u64, length: u64) -> Option<(u32, u32)> {
    if chunk == 0 || location >= width {
        return None;
    }
    // A zero-length use still holds the byte at `at`. Saturation makes an
    // oversized range cover the remaining buffer instead of wrapping back
    // to an earlier chunk.
    let finish = location.saturating_add(length.max(1)).min(width);
    Some(((location / chunk) as u32, ((finish - 1) / chunk) as u32))
}

/// Whole buffers need space both in local memory and in host backing.
fn geometry_whole_fits(dedicated_vram: u64, physical_ram: u64) -> bool {
    heaps::large_card(dedicated_vram) && physical_ram >= 20 << 30
}

fn geometry_physical_ram() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    static PHYSICAL_RAM: OnceLock<u64> = OnceLock::new();
    *PHYSICAL_RAM.get_or_init(|| {
        // SAFETY: plain data filled by GlobalMemoryStatusEx.
        let mut memory: MEMORYSTATUSEX = unsafe { mem::zeroed() };
        memory.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut memory) } != 0 {
            memory.ullTotalPhys
        } else {
            0
        }
    })
}

#[test]
fn whole_geometry_needs_both_vram_and_host_ram() {
    assert!(!geometry_whole_fits(24 << 30, 16 << 30));
    assert!(!geometry_whole_fits(24 << 30, (20 << 30) - 1));
    assert!(!geometry_whole_fits((19_968 << 20) - 1, 64 << 30));
    assert!(geometry_whole_fits(19_968 << 20, 20 << 30));
    assert!(geometry_whole_fits(32 << 30, 64 << 30));
}

impl Sparse {
    /// A reserved buffer of `size` bytes (on `chunk`, whole tiles) starting in `state`, with
    /// unordered access, nothing mapped. `None` below the tiled resources tier its class needs
    /// ([`Class::tier`]), for streamed geometry when both memory tiers fit, or
    /// where it cannot be made (said once): the caller makes the buffer whole.
    pub(crate) fn new(
        size: u64,
        chunk: u64,
        current_state: D3D12_RESOURCE_STATES,
        class: Class,
    ) -> Option<Arc<Sparse>> {
        let host = host::host()?;
        if class == Class::Geometry {
            let vram = host.adapter_memory();
            let ram = geometry_physical_ram();
            if geometry_whole_fits(vram, ram) {
                static SAID: Once = Once::new();
                SAID.call_once(|| {
                    tracing::info!(
                        vram_mb = vram >> 20,
                        ram_mb = ram >> 20,
                        "streamed geometry: buffers committed whole in VRAM (dedicated VRAM >= 19.5 GiB and physical RAM >= 20 GiB)"
                    );
                });
                return None;
            }
        }
        if tier(&host.device) < class.tier() || chunk == 0 || !chunk.is_multiple_of(TILE) {
            return None;
        }
        let width = round_up_to_chunk(size, chunk)?;
        if width / chunk > u64::from(u32::MAX) {
            return None;
        }
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut created: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        let r = unsafe {
            host.device
                .CreateReservedResource(&descriptor, current_state, None, &mut created)
        };
        let Some(resource) = r.as_ref().ok().and(created) else {
            static SAID: Once = Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = ?r.err(), size, "a reserved buffer could not be made: made whole instead (said once)");
            });
            return None;
        };
        let identifier = {
            let mut registry_result = registry();
            let identifier = registry_result.next;
            registry_result.next += 1;
            registry_result.buffers.insert(
                identifier,
                Entry {
                    resource: resource.clone(),
                    chunk,
                    width,
                    class,
                    chunks: BTreeMap::new(),
                    dead: false,
                },
            );
            identifier
        };
        BUFFERS[class as usize].fetch_add(1, Ordering::Relaxed);
        RESERVED[class as usize].fetch_add(width, Ordering::Relaxed);
        Some(Arc::new(Sparse {
            id: identifier,
            resource,
            width,
            chunk,
            class,
        }))
    }

    /// The buffer (its width the size asked for, on its chunk).
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource
    }

    /// A span of the `len` bytes at `at` (from its start): every chunk they touch counts a user
    /// more, and one with no memory takes a piece of a heap now. `None` (counted, said once)
    /// where a piece cannot be had: nothing is taken. `None` too for bytes past its end (not
    /// reached: its users' ranges lie in it).
    pub(crate) fn span(self: &Arc<Self>, location: u64, length: u64) -> Option<Span> {
        let (first, latest) = span_chunks(self.width, self.chunk, location, length)?;
        let host = host::host()?;
        let mut registry_result = registry();
        let Registry {
            buffers, to_map, ..
        } = &mut *registry_result;
        let record = buffers.get_mut(&self.id)?;
        for index in first..=latest {
            if let Some(this_chunk) = record.chunks.get_mut(&index) {
                this_chunk.users += 1;
                this_chunk.idle_at = None;
                continue;
            }
            let category = self.class.tile_kind();
            match heaps::tiles(&host.device, category, self.class.pool(), self.chunk) {
                Some(tiles) => {
                    record.chunks.insert(
                        index,
                        Chunk {
                            users: 1,
                            tiles,
                            mapped: false,
                            idle_at: None,
                        },
                    );
                    to_map.insert((self.id, index));
                    HELD[self.class as usize].fetch_add(self.chunk, Ordering::Relaxed);
                }
                None => {
                    if index > first {
                        release(&mut registry_result, self.id, first, index - 1);
                    }
                    REFUSED[self.class as usize].fetch_add(1, Ordering::Relaxed);
                    static SAID: Once = Once::new();
                    SAID.call_once(|| {
                        tracing::warn!(
                            bytes = self.chunk,
                            "no heap memory for a chunk of a reserved buffer: what would use it is refused (said once, \
                             counted)"
                        );
                    });
                    return None;
                }
            }
        }
        if !registry_result.to_map.is_empty() {
            URGENT.store(true, Ordering::Release);
        }
        Some(Span {
            sparse: self.clone(),
            first,
            last: latest,
        })
    }
}

impl Drop for Sparse {
    /// Its chunks that are not mapped give their pieces back now; those mapped are mapped to
    /// NULL at the next [`send`], and the buffer goes then. (No span of it is left: each holds
    /// it.)
    fn drop(&mut self) {
        let ended = {
            let mut registry_result = registry();
            let Some(record) = registry_result.buffers.get_mut(&self.id) else {
                return;
            };
            let earlier = record.chunks.len() as u64;
            record.chunks.retain(|_, k| k.mapped);
            let freed = earlier - record.chunks.len() as u64;
            HELD[self.class as usize].fetch_sub(freed * self.chunk, Ordering::Relaxed);
            if record.chunks.is_empty() {
                RESERVED[self.class as usize].fetch_sub(self.width, Ordering::Relaxed);
                BUFFERS[self.class as usize].fetch_sub(1, Ordering::Relaxed);
                registry_result
                    .buffers
                    .remove(&self.id)
                    .map(|item| item.resource)
            } else {
                record.dead = true;
                registry_result.dead.push(self.id);
                URGENT.store(true, Ordering::Release);
                None
            }
        };
        // (a submission running now may have used it)
        if let Some(resource) = ended {
            host::retire(resource);
        }
    }
}

impl Span {
    /// Its chunks: the buffer's id, the first and the last.
    pub(crate) fn chunks(&self) -> (u64, u32, u32) {
        (self.sparse.id, self.first, self.last)
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        release(&mut registry(), self.sparse.id, self.first, self.last);
    }
}

/// Chunks `first` to `last` of buffer `id` count a user less (under [`SPARSE`]'s lock). One
/// left with none gives its piece back if it is not mapped (nothing on a queue maps it), else
/// stands idle from now.
fn release(registry: &mut Registry, identifier: u64, first: u32, latest: u32) {
    let Registry {
        buffers,
        to_map,
        idle,
        ..
    } = registry;
    let Some(record) = buffers.get_mut(&identifier) else {
        return;
    };
    let current_time = host::now_us();
    for index in first..=latest {
        let Some(this_chunk) = record.chunks.get_mut(&index) else {
            continue;
        };
        this_chunk.users = this_chunk.users.saturating_sub(1);
        if this_chunk.users > 0 {
            continue;
        }
        if this_chunk.mapped {
            this_chunk.idle_at = Some(current_time);
            idle.push_back((current_time, identifier, index));
            if let Some(&(oldest, _, _)) = idle.front() {
                NEXT_IDLE_US.store(oldest, Ordering::Release);
            }
        } else {
            record.chunks.remove(&index);
            to_map.remove(&(identifier, index));
            HELD[record.class as usize].fetch_sub(record.chunk, Ordering::Relaxed);
        }
    }
}

/// A mapping to send: tiles of `resource` from `tile`, `tiles` of them, to a heap's tiles from
/// the second of `heap`, or to NULL.
struct Op {
    resource: ID3D12Resource,
    tile: u32,
    tiles: u32,
    heap: Option<(ID3D12Heap, u32)>,
}

/// The buffers' queue operations, ahead of the lists of the submission being prepared
/// (`Host::submit`, under the submission lock): every taken chunk mapped; every chunk idle for
/// [`NORMAL_IDLE_US`], and every mapped chunk of a buffer that ended, mapped to NULL, its piece going
/// back once this submission has finished (and an ended buffer with it).
pub(crate) fn send(host: &Host) {
    let urgent = URGENT.load(Ordering::Acquire);
    let oldest = NEXT_IDLE_US.load(Ordering::Acquire);
    if !urgent && oldest == u64::MAX {
        return;
    }
    let current_time = host::now_us();
    let cutoff = idle_cutoff(current_time, oldest, idle_timeout_us);
    if !urgent && cutoff.is_none() {
        return;
    }
    let (mut maps, mut unmaps) = (Vec::new(), Vec::new());
    // Whether a chunk of the pieces' buffers is among these updates.
    let (mut geometry_mapped, mut geometry_unmapped) = (false, false);
    let mut back: Vec<Tiles> = Vec::new();
    let mut ended: Vec<ID3D12Resource> = Vec::new();
    {
        let mut registry_result = registry();
        let Registry {
            buffers,
            to_map,
            idle,
            dead,
            ..
        } = &mut *registry_result;
        for (identifier, c) in mem::take(to_map) {
            let Some(buffer) = buffers.get_mut(&identifier) else {
                continue;
            };
            let Some(this_chunk) = buffer.chunks.get_mut(&c) else {
                continue;
            };
            if this_chunk.mapped {
                continue;
            }
            this_chunk.mapped = true;
            geometry_mapped |= buffer.class == Class::Geometry;
            let tiles = (buffer.chunk / TILE) as u32;
            maps.push(Op {
                resource: buffer.resource.clone(),
                tile: c * tiles,
                tiles,
                heap: Some((
                    this_chunk.tiles.heap().clone(),
                    (this_chunk.tiles.at() / TILE) as u32,
                )),
            });
            MAPPED[buffer.class as usize].fetch_add(1, Ordering::Relaxed);
            MAPS[buffer.class as usize].fetch_add(1, Ordering::Relaxed);
        }
        while let Some(&(location, identifier, c)) = idle.front() {
            if cutoff.is_none_or(|latest| location > latest) {
                break;
            }
            idle.pop_front();
            let Some(buffer) = buffers.get_mut(&identifier).filter(|buffer| !buffer.dead) else {
                continue;
            };
            if !buffer.chunks.get(&c).is_some_and(|this_chunk| {
                this_chunk.mapped && this_chunk.users == 0 && this_chunk.idle_at == Some(location)
            }) {
                continue;
            }
            let Some(k) = buffer.chunks.remove(&c) else {
                continue;
            };
            geometry_unmapped |= buffer.class == Class::Geometry;
            let tiles = (buffer.chunk / TILE) as u32;
            unmaps.push(Op {
                resource: buffer.resource.clone(),
                tile: c * tiles,
                tiles,
                heap: None,
            });
            back.push(k.tiles);
            let class = buffer.class as usize;
            MAPPED[class].fetch_sub(1, Ordering::Relaxed);
            UNMAPS[class].fetch_add(1, Ordering::Relaxed);
            HELD[class].fetch_sub(buffer.chunk, Ordering::Relaxed);
        }
        for identifier in mem::take(dead) {
            let Some(e) = buffers.remove(&identifier) else {
                continue;
            };
            geometry_unmapped |= e.class == Class::Geometry && !e.chunks.is_empty();
            let (tiles, class) = ((e.chunk / TILE) as u32, e.class as usize);
            for (c, k) in e.chunks {
                unmaps.push(Op {
                    resource: e.resource.clone(),
                    tile: c * tiles,
                    tiles,
                    heap: None,
                });
                back.push(k.tiles);
                MAPPED[class].fetch_sub(1, Ordering::Relaxed);
                UNMAPS[class].fetch_add(1, Ordering::Relaxed);
                HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
            }
            RESERVED[class].fetch_sub(e.width, Ordering::Relaxed);
            BUFFERS[class].fetch_sub(1, Ordering::Relaxed);
            ended.push(e.resource);
        }
        URGENT.store(!to_map.is_empty() || !dead.is_empty(), Ordering::Release);
        NEXT_IDLE_US.store(
            idle.front().map_or(u64::MAX, |&(location, _, _)| location),
            Ordering::Release,
        );
    }
    if geometry_mapped || geometry_unmapped {
        host.geometry_tiles_behind_copies();
    }
    if !unmaps.is_empty() {
        host.tiles_send(true, |queue| update(queue, &mut unmaps));
    }
    if !maps.is_empty() {
        host.tiles_send(false, |queue| update(queue, &mut maps));
    }
    if geometry_mapped || geometry_unmapped {
        host.geometry_tiles_sent();
    }
    // The buffers before their pieces: no buffer left maps a piece given back.
    if !back.is_empty() || !ended.is_empty() {
        host::retire((ended, back));
    }
}

/// A coalesced tile run within one `(resource, heap)` `UpdateTileMappings` batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TileRun {
    tile: u32,
    tiles: u32,
    heap_tile: Option<u32>,
}

/// Coalesces adjacent virtual and physical ranges in one sorted
/// (resource, heap) group. NULL mappings need only be adjacent virtually.
fn coalesce_runs(sorted: impl IntoIterator<Item = TileRun>) -> impl Iterator<Item = TileRun> {
    let mut sorted = sorted.into_iter().peekable();
    iter::from_fn(move || {
        let mut run = sorted.next()?;
        while let Some(following) = sorted.peek() {
            if run.tile.checked_add(run.tiles) != Some(following.tile) {
                break;
            }
            let contiguous = match (run.heap_tile, following.heap_tile) {
                (None, None) => true,
                (Some(left), Some(right)) => left.checked_add(run.tiles) == Some(right),
                _ => false,
            };
            let Some(tiles) = run
                .tiles
                .checked_add(following.tiles)
                .filter(|_| contiguous)
            else {
                break;
            };
            run.tiles = tiles;
            sorted.next();
        }
        Some(run)
    })
}

/// Four entries live on the stack. A larger batch uses reusable overflow
/// storage so it can still be sent with one UpdateTileMappings call.
#[derive(Default)]
struct TileArray<T: Copy + Default> {
    inline: [T; 4],
    len: usize,
    overflow: Vec<T>,
}

impl<T: Copy + Default> TileArray<T> {
    fn clear(&mut self) {
        self.len = 0;
        self.overflow.clear();
    }

    fn push(&mut self, value: T) {
        match self.len.cmp(&self.inline.len()) {
            std::cmp::Ordering::Less => self.inline[self.len] = value,
            std::cmp::Ordering::Equal => {
                self.overflow.extend_from_slice(&self.inline);
                self.overflow.push(value);
            }
            std::cmp::Ordering::Greater => self.overflow.push(value),
        }
        self.len += 1;
    }

    fn as_slice(&self) -> &[T] {
        if self.len <= self.inline.len() {
            &self.inline[..self.len]
        } else {
            &self.overflow
        }
    }
}

// Keep short batches inline. Larger arrays live only until this update
// finishes and can serve the next resource/heap pair in the same call.
#[derive(Default)]
struct TileBatch {
    coords: TileArray<D3D12_TILED_RESOURCE_COORDINATE>,
    sizes: TileArray<D3D12_TILE_REGION_SIZE>,
    flags: TileArray<D3D12_TILE_RANGE_FLAGS>,
    offsets: TileArray<u32>,
    counts: TileArray<u32>,
}

impl TileBatch {
    fn fill(&mut self, runs: impl IntoIterator<Item = TileRun>) {
        self.coords.clear();
        self.sizes.clear();
        self.flags.clear();
        self.offsets.clear();
        self.counts.clear();
        for run in runs {
            self.coords.push(D3D12_TILED_RESOURCE_COORDINATE {
                X: run.tile,
                Y: 0,
                Z: 0,
                Subresource: 0,
            });
            self.sizes.push(D3D12_TILE_REGION_SIZE {
                NumTiles: run.tiles,
                UseBox: false.into(),
                ..Default::default()
            });
            self.flags.push(if run.heap_tile.is_some() {
                D3D12_TILE_RANGE_FLAG_NONE
            } else {
                D3D12_TILE_RANGE_FLAG_NULL
            });
            self.offsets.push(run.heap_tile.unwrap_or(0));
            self.counts.push(run.tiles);
        }
    }
}

#[test]
fn tile_batch_reuses_storage_without_carrying_mapped_ranges_into_unmaps() {
    let mut batch = TileBatch::default();
    let mapped = TileRun {
        tile: 3,
        tiles: 2,
        heap_tile: Some(5),
    };
    batch.fill([mapped]);
    assert!(
        batch.coords.overflow.is_empty()
            && batch.sizes.overflow.is_empty()
            && batch.flags.overflow.is_empty()
    );
    assert!(batch.offsets.overflow.is_empty() && batch.counts.overflow.is_empty());
    batch.fill([mapped; 8]);
    assert_eq!(batch.flags.as_slice(), &[D3D12_TILE_RANGE_FLAG_NONE; 8]);
    assert_eq!(batch.offsets.as_slice(), &[5; 8]);
    let storage = batch.coords.overflow.as_ptr();
    batch.fill([TileRun {
        tile: 17,
        tiles: 6,
        heap_tile: None,
    }]);
    assert_eq!(batch.coords.overflow.as_ptr(), storage);
    assert_eq!(batch.coords.as_slice().len(), 1);
    assert_eq!(batch.coords.as_slice()[0].X, 17);
    assert_eq!(batch.sizes.as_slice().len(), 1);
    assert_eq!(batch.sizes.as_slice()[0].NumTiles, 6);
    assert_eq!(batch.flags.as_slice(), &[D3D12_TILE_RANGE_FLAG_NULL]);
    assert_eq!(batch.offsets.as_slice(), &[0]);
    assert_eq!(batch.counts.as_slice(), &[6]);
}

/// `ops` on `queue`: one `UpdateTileMappings` a buffer and heap (to NULL: a buffer),
/// with contiguous tile runs coalesced into fewer regions/ranges.
fn update(queue: &ID3D12CommandQueue, operations: &mut [Op]) {
    let group_key = |o: &Op| {
        (
            o.resource.as_raw() as usize,
            o.heap
                .as_ref()
                .map_or(0, |this_heap| this_heap.0.as_raw() as usize),
        )
    };
    operations.sort_by_key(|operation| (group_key(operation), operation.tile));
    let mut batch = TileBatch::default();
    for group in operations.chunk_by(|first, second| group_key(first) == group_key(second)) {
        let runs = coalesce_runs(group.iter().map(|this_group| TileRun {
            tile: this_group.tile,
            tiles: this_group.tiles,
            heap_tile: this_group.heap.as_ref().map(|this_heap| this_heap.1),
        }));
        batch.fill(runs);
        let TileBatch {
            coords: coordinates,
            sizes,
            flags: flag_bits,
            offsets,
            counts,
        } = &batch;
        let n = coordinates.len as u32;
        // SAFETY: our queue, a live reserved buffer and heap; arrays of `n` each; the regions lie
        // in the buffer and the heap ranges in the heap (pieces of it).
        unsafe {
            queue.UpdateTileMappings(
                &group[0].resource,
                n,
                Some(coordinates.as_slice().as_ptr()),
                Some(sizes.as_slice().as_ptr()),
                group[0].heap.as_ref().map(|this_heap| &this_heap.0),
                n,
                Some(flag_bits.as_slice().as_ptr()),
                Some(offsets.as_slice().as_ptr()),
                Some(counts.as_slice().as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
}

/// A class's counts for the ray-tracing report.
#[cfg(feature = "diagnostics")]
pub(crate) struct Counts {
    /// The device's tiled resources tier (0: none, or not asked yet).
    pub(crate) tier: i32,
    /// Reserved buffers alive, their bytes, bytes with memory (chunks taken or mapped), chunks
    /// mapped.
    pub(crate) buffers: u64,
    pub(crate) reserved: u64,
    pub(crate) held: u64,
    pub(crate) mapped: u64,
    /// Since the start: buffers made whole in place of reserved ones, spans refused for want
    /// of heap memory.
    pub(crate) whole: u64,
    pub(crate) refused: u64,
    /// Since the last report: chunks mapped, unmapped.
    pub(crate) maps: u64,
    pub(crate) unmaps: u64,
}

/// [`Counts`] of `class` (the report takes those since the last).
#[cfg(feature = "diagnostics")]
pub(crate) fn counts(class: Class) -> Counts {
    let i = class as usize;
    let get = |atomic_u64s: &[AtomicU64; CLASSES]| atomic_u64s[i].load(Ordering::Relaxed);
    Counts {
        tier: TIER.load(Ordering::Relaxed).max(0),
        buffers: get(&BUFFERS),
        reserved: get(&RESERVED),
        held: get(&HELD),
        mapped: get(&MAPPED),
        whole: get(&WHOLE),
        refused: get(&REFUSED),
        maps: MAPS[i].swap(0, Ordering::Relaxed),
        unmaps: UNMAPS[i].swap(0, Ordering::Relaxed),
    }
}

#[cfg(test)]
mod span_tests {
    use super::{round_up_to_chunk, span_chunks};

    #[test]
    fn rounds_nonempty_width_without_overflow() {
        assert_eq!(round_up_to_chunk(0, 4), Some(4));
        assert_eq!(round_up_to_chunk(4, 4), Some(4));
        assert_eq!(round_up_to_chunk(5, 4), Some(8));
        assert_eq!(round_up_to_chunk(u64::MAX, 4), None);
        assert_eq!(round_up_to_chunk(1, 0), None);
    }

    #[test]
    fn span_uses_one_byte_for_zero_length_and_clamps_to_width() {
        assert_eq!(span_chunks(16, 4, 3, 0), Some((0, 0)));
        assert_eq!(span_chunks(16, 4, 3, 2), Some((0, 1)));
        assert_eq!(span_chunks(16, 4, 12, 100), Some((3, 3)));
        assert_eq!(span_chunks(16, 4, 16, 1), None);
    }

    #[test]
    fn overflowing_span_end_saturates_at_buffer_end() {
        assert_eq!(span_chunks(16, 4, 15, u64::MAX), Some((3, 3)));
        assert_eq!(span_chunks(16, 4, 8, u64::MAX), Some((2, 3)));
    }
}

#[test]
fn tile_runs_preserve_every_virtual_and_physical_mapping() {
    let runs = [
        TileRun {
            tile: 1,
            tiles: 2,
            heap_tile: Some(9),
        },
        TileRun {
            tile: 3,
            tiles: 1,
            heap_tile: Some(11),
        },
        TileRun {
            tile: 4,
            tiles: 2,
            heap_tile: Some(22),
        },
        TileRun {
            tile: 6,
            tiles: 2,
            heap_tile: None,
        },
        TileRun {
            tile: 8,
            tiles: 1,
            heap_tile: None,
        },
        TileRun {
            tile: 10,
            tiles: 1,
            heap_tile: None,
        },
    ];
    let expand = |runs: &[TileRun]| {
        runs.iter()
            .flat_map(|run| {
                (0..run.tiles).map(|index| {
                    (
                        run.tile + index,
                        run.heap_tile.map(|location| location + index),
                    )
                })
            })
            .collect::<Vec<_>>()
    };
    let merged: Vec<_> = coalesce_runs(runs).collect();
    assert_eq!(merged.len(), 4);
    assert_eq!(expand(&runs), expand(&merged));
    assert_eq!(Class::Positions.tile_kind(), Kind::CardRtTiles);
    assert_eq!(Class::Geometry.tile_kind(), Kind::CardTiles);
}

#[test]
fn sparse_idle_timeout_shortens_to_half_second_under_pressure_or_over_budget() {
    assert_eq!(idle_timeout_for(0, || false), NORMAL_IDLE_US);
    assert_eq!(idle_timeout_for(2, || false), NORMAL_IDLE_US);
    assert_eq!(idle_timeout_for(0, || true), PRESSURE_IDLE_US);
    assert_eq!(idle_timeout_for(3, || unreachable!()), PRESSURE_IDLE_US);
    assert_eq!(idle_timeout_for(4, || unreachable!()), PRESSURE_IDLE_US);
}

#[test]
fn pending_idle_wake_tracks_pressure_boundaries_without_requeueing() {
    let location = 100;
    assert_eq!(
        idle_cutoff(location + 499_999, location, || unreachable!()),
        None
    );
    assert_eq!(
        idle_cutoff(location + NORMAL_IDLE_US, u64::MAX, || unreachable!()),
        None
    );
    let cutoff = |age, over| idle_cutoff(location + age, location, || idle_timeout_for(2, || over));
    assert_eq!(cutoff(500_000, false), None);
    assert_eq!(cutoff(500_000, true), Some(location));
    assert_eq!(cutoff(1_999_999, false), None);
    assert_eq!(cutoff(2_000_000, false), Some(location));
    assert_eq!(cutoff(2_000_000, true), Some(location + 1_500_000));
}
