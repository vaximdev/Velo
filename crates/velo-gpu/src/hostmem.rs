//! The memory the layer takes on the host device, by pool: what each pool
//! holds now, in every build, for a log line ([`second`]) and the
//! performance panel (`crate::overlay::perf`).
//!
//! A pool is a purpose, as one tuning memory names it ([`Pool`]); the
//! maker of a resource names the pool, as a parameter of the function that
//! makes it (`Host::uav_buffer` and its kin, `crate::heaps::buffer`). Each
//! count says where the memory lies ([`Place`], from the heap's
//! properties): the card's own memory (heap types DEFAULT and GPU_UPLOAD,
//! a custom heap in pool L1) or the PC's (UPLOAD, READBACK, the custom
//! write-back heap of `Host::shared_buffer`).
//!
//! What is counted, and its bytes:
//! - A committed resource ([`committed`]): a buffer's width on 64 KiB (the
//!   step D3D12 places a buffer on), a texture's `GetResourceAllocationInfo`
//!   size.
//! - A heap used whole by one maker ([`heap`]): its size. A resource placed
//!   in it takes nothing more (`Host::uav_buffer_from`).
//! - A piece of a heap of `crate::heaps`' ([`piece`]): the piece's length,
//!   in the maker's pool; the heaps themselves ([`heap_of_pieces`]) are
//!   counted apart, and what pieces do not take of them is their free
//!   space.
//! - The textures the title places (`crate::texheap`): D3D12 Memory
//!   Allocator's own counts of its heaps and of the pieces taken, read when
//!   the account is read; the pieces are [`Pool::Streamed`], the rest of
//!   those heaps is free space.
//!
//! What is done with the account, the card's budget and what each pool
//! gives up for it, is `crate::cardmem`; its figures end the line.
//!
//! So the pools on the card and the free space of the layer's heaps there
//! are the card's memory the layer took. The system's count of the card's
//! memory in use (`Host::video_memory_groups`) less that is memory nothing
//! here names: the runtime's and the driver's own, DLSS's, the swap chain,
//! pipelines, descriptor and query heaps (not counted: small, and their
//! memory is the host's to lay out).
//!
//! A count ends when the host destroys the object: a private-data object of
//! the resource's or the heap's ([`Tag`]), which the host releases then, as
//! `crate::host`'s `Gone` and `crate::heaps`' pieces are; no release path
//! has to know of the account. A piece of `crate::heaps` is taken out by
//! that module's own private data, so a piece costs two atomic adds and
//! nothing else. The counts are atomics, read without a lock of the
//! layer's by the panel four times a second ([`now`]).

use crate::heaps;
use crate::host;
use crate::host::Host;
use crate::mips;
use crate::pager;
use crate::pieces;
use crate::poolheap;
use crate::resource;
use crate::rt;
use crate::texheap;
use crate::texheap::VramSnapshot;
use std::cmp::Reverse;
use std::env;
use std::ffi::{OsStr, c_void};
use std::fmt;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use velo_core::i18n;
use windows::Win32;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// What memory is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Pool {
    /// The textures the title places in its memory and streams: pieces of
    /// D3D12 Memory Allocator's heaps (`crate::texheap`), the kept mip
    /// textures among them (`crate::mips`).
    Streamed = 0,
    /// The title's texture objects (its render targets and the other
    /// textures it makes as objects, `crate::resource` `host_texture`),
    /// their depth twins and the buffers copies between twins and aliased
    /// textures go through.
    Textures,
    /// Host copies of title memory (`crate::shadow`): buffers on the card,
    /// windows mapped on the card or in the PC's memory, buffer objects'
    /// copies, the hashes of copies' pieces on the card.
    Copies,
    /// The title's graphics heap fed on the card (`crate::heapfeed`,
    /// `Host::uav_buffer_in_heap`).
    FedHeap,
    /// The buffers streamed geometry is cut from (`crate::pieces`).
    Geometry,
    /// Ray tracing (`crate::rt`): structures, scratch, the positions' pool,
    /// decoded inputs, instance arrays, counts.
    RayTracing,
    /// What binding takes: the lists' scratch chunks and constants on the
    /// card, indirect work's budget and arguments, the shift table
    /// (`crate::descriptor::host`), the walks' directory and tables
    /// (`crate::memory`), buffers a list's copy goes through.
    Bind,
    /// Frame generation's own textures (`crate::dlssfg`).
    FrameGen,
    /// The sharpening pass's copy of the upscaled picture (`crate::sharpen`).
    Sharpen,
    /// Upload and staging memory the CPU fills for the card to read.
    Upload,
    /// Memory the card writes for the CPU to read: read-back buffers,
    /// textures' read-back buffers (`crate::copyback`), what shaders wrote
    /// to copies fetched back, occlusion query results.
    ReadBack,
    /// Diagnostics and timing: time stamps, the pass recorder, captures.
    Diagnostics,
    /// The heaps the title's alias pool's host copies share
    /// (`crate::poolheap`); without sharing those copies are with the
    /// texture objects and the title memory copies.
    AliasPool,
}

/// Every pool, in [`Pool`]'s order.
pub(crate) const POOLS: [Pool; 13] = [
    Pool::Streamed,
    Pool::Textures,
    Pool::Copies,
    Pool::FedHeap,
    Pool::Geometry,
    Pool::RayTracing,
    Pool::Bind,
    Pool::FrameGen,
    Pool::Sharpen,
    Pool::Upload,
    Pool::ReadBack,
    Pool::Diagnostics,
    Pool::AliasPool,
];
const N: usize = POOLS.len();

impl Pool {
    /// Its name in the log line and on the panel (20 characters at most).
    pub(crate) fn name(self) -> &'static str {
        let (lookup_key, fallback) = match self {
            Pool::Streamed => ("pool.streamed", "streamed textures"),
            Pool::Textures => ("pool.textures", "texture objects"),
            Pool::Copies => ("pool.copies", "title memory copies"),
            Pool::FedHeap => ("pool.fed_heap", "fed graphics heap"),
            Pool::Geometry => ("pool.geometry", "geometry pieces"),
            Pool::RayTracing => ("pool.ray_tracing", "ray tracing"),
            Pool::Bind => ("pool.bind", "bind scratch, tables"),
            Pool::FrameGen => ("pool.frame_gen", "frame generation"),
            Pool::Sharpen => ("pool.sharpen", "sharpening"),
            Pool::Upload => ("pool.upload", "upload, staging"),
            Pool::ReadBack => ("pool.read_back", "read-backs"),
            Pool::Diagnostics => ("pool.diagnostics", "diagnostics"),
            Pool::AliasPool => ("pool.alias_pool", "alias pool, shared"),
        };
        i18n::lookup(lookup_key).unwrap_or(fallback)
    }
}

/// Where memory lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Place {
    /// The card's own memory.
    Card = 0,
    /// The PC's memory.
    Pc = 1,
}

/// Where a heap of `heap`'s properties lies.
pub(crate) fn place_of(heap: &D3D12_HEAP_PROPERTIES) -> Place {
    match heap.Type {
        D3D12_HEAP_TYPE_DEFAULT | D3D12_HEAP_TYPE_GPU_UPLOAD => Place::Card,
        D3D12_HEAP_TYPE_CUSTOM if heap.MemoryPoolPreference == D3D12_MEMORY_POOL_L1 => Place::Card,
        _ => Place::Pc,
    }
}

/// Bytes alive by pool and place: committed resources, heaps used whole,
/// pieces of `crate::heaps`' heaps (not `crate::texheap`'s, read at
/// [`now`]).
static BYTES: [[AtomicU64; 2]; N] = [const { [const { AtomicU64::new(0) }; 2] }; N];
/// Only backing objects, with each tagged committed resource or whole heap
/// in its own pool. Suballocated pieces update BYTES alone.
static BACKING: [[AtomicU64; 2]; N] = [const { [const { AtomicU64::new(0) }; 2] }; N];

/// `crate::heaps`' heaps by place, and the bytes of their pieces taken.
static HEAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static IN_HEAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Objects that took no private data, so are not counted (said once).
static UNTAGGED: AtomicU64 = AtomicU64::new(0);

fn add(pool: Pool, place: Place, raw_bytes: u64) {
    BYTES[pool as usize][place as usize].fetch_add(raw_bytes, Ordering::Relaxed);
}

fn sub(pool: usize, place: usize, raw_bytes: u64) {
    BYTES[pool][place].fetch_sub(raw_bytes, Ordering::Relaxed);
}

/// `resource`, made committed in a heap of `heap`'s properties, is counted
/// into `pool` until the host destroys it.
pub(crate) fn committed(pool: Pool, heap: &D3D12_HEAP_PROPERTIES, resource: &ID3D12Resource) {
    // SAFETY: a plain query of a live resource.
    let descriptor = unsafe { resource.GetDesc() };
    let raw_bytes = if descriptor.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        descriptor.Width.next_multiple_of(64 << 10)
    } else {
        let Some(host) = host::host() else {
            return;
        };
        // SAFETY: a plain query on a live device.
        unsafe {
            host.device
                .GetResourceAllocationInfo(0, &[descriptor])
                .SizeInBytes
        }
    };
    tag(resource, pool, place_of(heap), raw_bytes);
}

/// `heap`, made for `pool` and used whole by it, is counted into it until
/// the host destroys it.
pub(crate) fn heap(pool: Pool, heap: &ID3D12Heap) {
    // SAFETY: a plain query of a live heap.
    let descriptor = unsafe { heap.GetDesc() };
    tag(
        heap,
        pool,
        place_of(&descriptor.Properties),
        descriptor.SizeInBytes,
    );
}

/// [`heap`], saying whether the heap took the tag that counts it; a heap that
/// refused it is not counted.
pub(crate) fn try_heap(pool: Pool, heap: &ID3D12Heap) -> bool {
    let descriptor = unsafe { heap.GetDesc() };
    tag(
        heap,
        pool,
        place_of(&descriptor.Properties),
        descriptor.SizeInBytes,
    )
}

/// A heap of `crate::heaps`' of `bytes` was made at `place`;
/// [`heap_of_pieces_gone`] when it is released.
pub(crate) fn heap_of_pieces(place: Place, raw_bytes: u64) {
    HEAPS[place as usize].fetch_add(raw_bytes, Ordering::Relaxed);
}

/// A heap [`heap_of_pieces`] counted was released.
pub(crate) fn heap_of_pieces_gone(place: Place, raw_bytes: u64) {
    HEAPS[place as usize].fetch_sub(raw_bytes, Ordering::Relaxed);
}

/// A piece of `bytes` of a heap of `crate::heaps`' at `place` was taken for
/// `pool`; [`piece_back`] when it is given back.
pub(crate) fn piece(pool: Pool, place: Place, raw_bytes: u64) {
    add(pool, place, raw_bytes);
    IN_HEAPS[place as usize].fetch_add(raw_bytes, Ordering::Relaxed);
}

/// A piece [`piece`] counted was given back.
pub(crate) fn piece_back(pool: Pool, place: Place, raw_bytes: u64) {
    sub(pool as usize, place as usize, raw_bytes);
    IN_HEAPS[place as usize].fetch_sub(raw_bytes, Ordering::Relaxed);
}

/// Counts `bytes` at `place` into `pool` until the host destroys `object`;
/// false when the object refused the tag and is not counted.
fn tag(object: &ID3D12Object, pool: Pool, place: Place, bytes: u64) -> bool {
    let marker = Box::into_raw(Box::new(Tag {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        place,
        bytes,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(marker.cast()) };
    // Counted first: the host may release the tag at once on a refusal.
    add(pool, place, bytes);
    BACKING[pool as usize][place as usize].fetch_add(bytes, Ordering::Relaxed);
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own and releases it when it destroys the object.
    if let Err(e) = unsafe { object.SetPrivateDataInterface(&KEY, &unknown) } {
        // `unknown` goes here and takes the bytes out again.
        if UNTAGGED.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::warn!(error = %e, pool = pool.name(), bytes, "memory account: a host object takes no private data and is not counted (said once; counted)");
        }
        return false;
    }
    true
}

/// A counted object's pool, place and bytes: private data of the object, a
/// minimal COM object (its first field the table of `IUnknown`'s three
/// methods) whose last release takes the bytes out.
#[repr(C)]
struct Tag {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: Pool,
    place: Place,
    bytes: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods {
    query: Tag::query,
    add_ref: Tag::add_ref,
    release: Tag::release,
};

/// The key of a [`Tag`] in an object's private data.
const KEY: GUID = GUID::from_u128(0x2b7e_41c9_d305_4a86_b1f2_6c0e_93a5_d71b);

impl Tag {
    unsafe extern "system" fn query(
        current: *mut c_void,
        interface_id: *const GUID,
        output: *mut *mut c_void,
    ) -> HRESULT {
        if output.is_null() {
            return Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Tag`.
        unsafe {
            if !interface_id.is_null() && *interface_id == IUnknown::IID {
                Tag::add_ref(current);
                *output = current;
                return Win32::Foundation::S_OK;
            }
            *output = ptr::null_mut();
        }
        Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(current: *mut c_void) -> u32 {
        // SAFETY: a live `Tag`.
        unsafe { &*current.cast::<Tag>() }
            .refs
            .fetch_add(1, Ordering::Relaxed)
            + 1
    }

    unsafe extern "system" fn release(current: *mut c_void) -> u32 {
        // SAFETY: a live `Tag`.
        let left = unsafe { &*current.cast::<Tag>() }
            .refs
            .fetch_sub(1, Ordering::AcqRel)
            - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `tag`.
            let marker = unsafe { Box::from_raw(current.cast::<Tag>()) };
            sub(marker.pool as usize, marker.place as usize, marker.bytes);
            BACKING[marker.pool as usize][marker.place as usize]
                .fetch_sub(marker.bytes, Ordering::Relaxed);
        }
        left
    }
}

/// The account as it stands.
pub(crate) struct Account {
    /// Bytes by pool and place.
    pub(crate) pools: [[u64; 2]; N],
    /// The free space of the layer's heaps by place, and of it what is in
    /// the streamed textures' heaps (on the card).
    pub(crate) free: [u64; 2],
    pub(crate) streamed_free: u64,
}

impl Account {
    /// What the layer took at `place`: its pools and its heaps' free space.
    pub(crate) fn total(&self, place: Place) -> u64 {
        self.pools
            .iter()
            .map(|pool| pool[place as usize])
            .sum::<u64>()
            + self.free[place as usize]
    }

    /// The pools at `place` with bytes, largest first.
    pub(crate) fn largest(&self, place: Place) -> Vec<(Pool, u64)> {
        let mut pools: Vec<(Pool, u64)> = POOLS
            .iter()
            .map(|&pool| (pool, self.pools[pool as usize][place as usize]))
            .filter(|&(_, item)| item > 0)
            .collect();
        pools.sort_by_key(|&(_, item)| Reverse(item));
        pools
    }
}

/// Reads the account: atomics, and D3D12 Memory Allocator's own counts
/// (`crate::texheap::bytes`, under the allocator's budget lock, which it
/// writes only when it asks the system for the budget; no lock of the
/// layer's).
pub(crate) fn now() -> Account {
    let mut pools = read_pools(&BYTES);
    let free_of = |number: usize| {
        HEAPS[number]
            .load(Ordering::Relaxed)
            .saturating_sub(IN_HEAPS[number].load(Ordering::Relaxed))
    };
    let mut free = [free_of(0), free_of(1)];
    let [heaps, claimed] = texheap::bytes().unwrap_or_default();
    let streamed_free = heaps.saturating_sub(claimed);
    pools[Pool::Streamed as usize][Place::Card as usize] += claimed;
    free[Place::Card as usize] += streamed_free;
    Account {
        pools,
        free,
        streamed_free,
    }
}

fn read_pools(pools: &[[AtomicU64; 2]; N]) -> [[u64; 2]; N] {
    pools.each_ref().map(|pool| {
        pool.each_ref()
            .map(|raw_bytes| raw_bytes.load(Ordering::Relaxed))
    })
}

fn telemetry_flag(value: Option<&OsStr>) -> bool {
    !matches!(
        velo_core::switch::word_in(
            "VELO_VRAM_TELEMETRY",
            value,
            &["0", "off", "false", "no", "1", "on", "true", "yes"]
        ),
        Some("0" | "off" | "false" | "no")
    )
}

pub(crate) fn telemetry_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| telemetry_flag(env::var_os("VELO_VRAM_TELEMETRY").as_deref()))
}

const MINUTE_MS: u64 = 60_000;

pub(crate) fn claim_minute(latest: &AtomicU64, current_time: u64) -> bool {
    let previous = latest.load(Ordering::Relaxed);
    current_time.saturating_sub(previous) >= MINUTE_MS
        && latest
            .compare_exchange(previous, current_time, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
}

/// A signed difference in bytes. Committed backing can be nonresident.
pub(crate) fn signed_bytes(later: u64, earlier: u64) -> i64 {
    (i128::from(later) - i128::from(earlier)).clamp(i128::from(i64::MIN), i128::from(i64::MAX))
        as i64
}

#[derive(Default)]
struct Physical {
    tagged: [[u64; 2]; N],
    /// General and small-buffer parent heaps, including sparse tile backing.
    parents: [u64; 2],
    /// Texture allocator blocks and single-texture allocations.
    texture_backing: u64,
}

impl Physical {
    fn segments(&self, uma: bool) -> [u64; 2] {
        let [card, pc] = [0, 1].map(|place| {
            self.parents[place] + self.tagged.iter().map(|pool| pool[place]).sum::<u64>()
        });
        let card = card + self.texture_backing;
        if uma { [card + pc, 0] } else { [card, pc] }
    }
}

#[derive(Default)]
struct MinuteSummary {
    elapsed_ms: u64,
    dxgi: [Option<[u64; 4]>; 2],
    uma: bool,
    physical: Physical,
    used: [[u64; 2]; N],
    aliases: crate::poolheap::VramSnapshot,
    texheap: VramSnapshot,
    mips: crate::mips::VramSnapshot,
    pieces: crate::pieces::VramSnapshot,
    heaps: crate::heaps::VramSnapshot,
    rt: crate::rt::VramSnapshot,
    placed_textures: (u64, u64),
    pager: crate::pager::VramSnapshot,
    untagged: u64,
}

impl MinuteSummary {
    fn read(elapsed_millis: u64, dxgi: [Option<[u64; 4]>; 2], uma: bool) -> Self {
        // Only owned counters cross these calls. In particular, MIPS is
        // released before sampling the texture allocator or any other lock.
        let mips = mips::vram_snapshot();
        let texheap = texheap::vram_snapshot();
        let aliases = poolheap::vram_snapshot();
        let pieces = pieces::vram_snapshot();
        let heaps = heaps::vram_snapshot();
        let rt = rt::vram_snapshot();
        let placed_textures = resource::placed_texture_vram_snapshot();
        let pager = pager::vram_snapshot();
        let physical = Physical {
            tagged: read_pools(&BACKING),
            parents: HEAPS
                .each_ref()
                .map(|raw_bytes| raw_bytes.load(Ordering::Relaxed)),
            texture_backing: texheap.backing_bytes,
        };
        let mut consumed = read_pools(&BYTES);
        consumed[Pool::Streamed as usize][Place::Card as usize] += texheap.taken;
        let untagged = UNTAGGED.load(Ordering::Relaxed);
        Self {
            elapsed_ms: elapsed_millis,
            dxgi,
            uma,
            physical,
            used: consumed,
            aliases,
            texheap,
            mips,
            pieces,
            heaps,
            rt,
            placed_textures,
            pager,
            untagged,
        }
    }
}

pub(crate) fn mib(raw_bytes: u64) -> f64 {
    raw_bytes as f64 / (1 << 20) as f64
}

pub(crate) fn signed_mib(raw_bytes: i64) -> f64 {
    raw_bytes as f64 / (1 << 20) as f64
}

/// Stable pool names in Pool order, independent of the UI language.
const TELEMETRY_POOLS: [&str; N] = [
    "streamed",
    "textures",
    "copies",
    "fed_heap",
    "geometry",
    "rt",
    "bind",
    "frame_gen",
    "sharpen",
    "upload",
    "read_back",
    "diagnostics",
    "alias_pool",
];

impl fmt::Display for MinuteSummary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "elapsed_ms={} uma={}", self.elapsed_ms, self.uma)?;
        let accounted = self.physical.segments(self.uma);
        for (index, segment) in ["local", "nonlocal"].into_iter().enumerate() {
            let residual = if index == 0 {
                "driver_sdk_residual"
            } else {
                "nonlocal_residual"
            };
            write!(
                formatter,
                " {segment}_accounted_mib={:.3}",
                mib(accounted[index])
            )?;
            if let Some([allowance, usage, _, _]) = self.dxgi[index] {
                write!(
                    formatter,
                    " {segment}_usage_mib={:.3} {segment}_budget_mib={:.3} {residual}_mib={:.3}",
                    mib(usage),
                    mib(allowance),
                    signed_mib(signed_bytes(usage, accounted[index])),
                )?;
            } else {
                write!(
                    formatter,
                    " {segment}_usage_mib=na {segment}_budget_mib=na {residual}_mib=na"
                )?;
            }
        }
        write!(
            formatter,
            " card_parent_mib={:.3} pc_parent_mib={:.3} untagged={}",
            mib(self.physical.parents[0]),
            mib(self.physical.parents[1]),
            self.untagged,
        )?;
        for (index, pool) in TELEMETRY_POOLS.iter().enumerate() {
            let [card_used, pc_used] = self.used[index].map(mib);
            let [card_tagged, pc_tagged] = self.physical.tagged[index].map(mib);
            write!(
                formatter,
                " {pool}_used_mib={card_used:.3}/{pc_used:.3} {pool}_tagged_mib={card_tagged:.3}/{pc_tagged:.3}"
            )?;
        }
        let alias = &self.aliases;
        write!(
            formatter,
            " alias_layout_own_mib={:.3} alias_active_heaps={} alias_active_mib={:.3} alias_replaced_heaps={} \
                alias_replaced_mib={:.3} alias_tiled={} alias_placed={} alias_own_fallbacks={}",
            mib(alias.own_bytes),
            alias.active_heaps,
            mib(alias.active_bytes),
            alias.replaced_heaps,
            mib(alias.replaced_bytes),
            alias.tiled,
            alias.placed,
            alias.own_fallbacks,
        )?;
        let (texheap, mips, pieces) = (&self.texheap, &self.mips, &self.pieces);
        write!(
            formatter,
            " texheap_blocks={} texheap_pool_mib={:.3} texheap_backing_mib={:.3} texheap_taken_mib={:.3} texheap_empty={} \
                texheap_oldest_empty_ms={} mips_kept_mib={:.3} mips_shown_mib={:.3} mips_going_mib={:.3} \
                whole_256m_total={} whole_256m_empty={} reserved_units={}",
            texheap.blocks,
            mib(texheap.pooled_bytes),
            mib(texheap.backing_bytes),
            mib(texheap.taken),
            texheap.empty,
            texheap.oldest_empty_ms,
            mib(mips.kept),
            mib(mips.shown),
            mib(mips.going),
            pieces.whole_256m_total,
            pieces.whole_256m_empty,
            pieces.reserved_units,
        )?;
        for (side, heaps) in [("card", &self.heaps.card), ("pc", &self.heaps.pc)] {
            write!(
                formatter,
                " {side}_heaps_live={} {side}_heaps_live_mib={:.3} {side}_heaps_empty={} \
                {side}_heaps_empty_mib={:.3} {side}_heaps_lost_pieces={}",
                heaps.live,
                mib(heaps.live_bytes),
                heaps.empty,
                mib(heaps.empty_bytes),
                heaps.lost_pieces,
            )?;
        }
        let rt = &self.rt;
        let ratio = if rt.slab_bytes == 0 {
            0.0
        } else {
            rt.leased_bytes as f64 / rt.slab_bytes as f64
        };
        write!(
            formatter,
            " rt_slab_bytes={} rt_leased_bytes={} rt_ratio={ratio:.4} rt_oversize_spares={} \
                rt_static_trace_refusals={} rt_unflagged_compacts={} placed_textures={} placed_texture_bytes={}",
            rt.slab_bytes,
            rt.leased_bytes,
            rt.oversize_spares,
            rt.static_trace_refusals,
            rt.unflagged_compacts,
            self.placed_textures.0,
            self.placed_textures.1,
        )?;
        if let Some((consumed, allowance)) = self.pager.stream {
            write!(
                formatter,
                " stream_used_mib={:.3} stream_budget_mib={:.3}",
                mib(consumed),
                mib(allowance)
            )?;
        } else {
            formatter.write_str(" stream_used_mib=na stream_budget_mib=na")?;
        }
        write!(
            formatter,
            " pager_refusals={} lower_caps=",
            self.pager.refusals
        )?;
        match self.pager.lower_caps {
            Some(total) => write!(formatter, "{total}"),
            None => formatter.write_str("na"),
        }
    }
}

/// Called after the minute gate has been claimed, before the submission lock.
#[inline(never)]
pub(crate) fn minute(host: &Host, current_time: u64) {
    // The physical segment map follows the actual device, independent of the runtime's policy override.
    // SAFETY: a plain property query on node 0 of the live device.
    let uma = unsafe {
        host.device
            .GetCustomHeapProperties(0, D3D12_HEAP_TYPE_DEFAULT)
    }
    .MemoryPoolPreference
        == D3D12_MEMORY_POOL_L0;
    let dxgi = host.video_memory_segments();
    let summary = MinuteSummary::read(current_time, dxgi, uma);
    tracing::info!(target: "vram_telemetry", "vram_minute_summary {summary}");
}

/// The title's write-combined heap's allocator object, 0 until named
/// ([`title_wc_heap`]).
static TITLE_WC_HEAP: AtomicU64 = AtomicU64::new(0);

/// Names the title's write-combined heap's allocator (the object's address;
/// `velo_game::hooks::Capacities::wc_heap_allocator`), for the line's
/// reading of how full that heap is: the title stops at a break when an
/// allocation finds no room in it.
pub fn title_wc_heap(allocator: usize) {
    TITLE_WC_HEAP.store(allocator as u64, Ordering::Relaxed);
}

/// The title's write-combined heap as its allocator counts it: bytes
/// handed out, the heap's size, and the largest allocation made so far.
/// Zeros before the title made the heap.
fn title_wc_heap_use() -> Option<[u64; 3]> {
    let allocator = TITLE_WC_HEAP.load(Ordering::Relaxed) as usize;
    if allocator == 0 {
        return None;
    }
    // SAFETY: a static object of the title's image, named by the build's
    // table; three aligned u64 fields the title writes under its own lock,
    // read here as figures for a log line.
    Some(
        [88, 48, 128]
            .map(|location| unsafe { ((allocator + location) as *const u64).read_volatile() }),
    )
}

/// Per-pool MiB on the 60-second memory line. Use fractional MiB so small
/// pools are visible alongside the larger ones.
pub(crate) fn summary_line() -> String {
    let account = now();
    let mib = |raw_bytes| raw_bytes as f64 / (1 << 20) as f64;
    let breakdown = |place: Place| {
        account
            .largest(place)
            .into_iter()
            .map(|(pool, raw_bytes)| format!("{}={:.2}", pool.name(), mib(raw_bytes)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "PC {:.2} MiB (free {:.2}; {}), card {:.2} MiB (free {:.2}; {})",
        mib(account.total(Place::Pc)),
        mib(account.free[Place::Pc as usize]),
        breakdown(Place::Pc),
        mib(account.total(Place::Card)),
        mib(account.free[Place::Card as usize]),
        breakdown(Place::Card),
    )
}

/// How often the line is written.
const EVERY: Duration = Duration::from_secs(30);

/// When the line was last written, in milliseconds from [`START`]; whether
/// the card's use was above its budget at the last look.
static START: OnceLock<Instant> = OnceLock::new();
static WRITTEN: AtomicU64 = AtomicU64::new(0);
static OVER: AtomicBool = AtomicBool::new(false);

/// Once a second (the frame line's): writes the account's line every
/// [`EVERY`], and at once when the card's use first passes its budget.
#[inline(never)]
pub(crate) fn second() {
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    let begin = *START.get_or_init(Instant::now);
    let current_time = begin.elapsed().as_millis() as u64;
    let groups = host::host().and_then(|value| value.video_memory_groups());
    let over = groups.is_some_and(|[owned, _]| owned[1] > owned[0]);
    let was_over = OVER.swap(over, Ordering::Relaxed);
    let passed = over && !was_over;
    if !passed && current_time < WRITTEN.load(Ordering::Relaxed) + EVERY.as_millis() as u64 {
        return;
    }
    WRITTEN.store(current_time, Ordering::Relaxed);
    line(groups, passed);
}

/// The account's line. The kept mip textures' bytes in it are read under
/// the mip handles' lock (`crate::mips::kept_bytes`): once a line, not by
/// the panel.
fn line(groups: Option<[[u64; 4]; 2]>, passed: bool) {
    let mb = |number: u64| number >> 20;
    let a = now();
    let kept = mips::kept_bytes();
    let list = |place: Place| {
        a.largest(place)
            .iter()
            .map(|&(item, this_item)| {
                if item == Pool::Streamed {
                    format!(
                        "{} {} (kept mip textures {})",
                        item.name(),
                        mb(this_item),
                        mb(kept)
                    )
                } else {
                    format!("{} {}", item.name(), mb(this_item))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let card = a.total(Place::Card);
    let system = groups.map_or_else(
        || "the system reports no figures".to_owned(),
        |[owned, shared]| {
            format!(
                "the system's count: the card's own memory in use {} of a budget of {}, the PC's shared with the card in \
                 use {} of {}; on the card and in no pool (the runtime's and the driver's, DLSS's, the swap chain, \
                 pipelines, descriptor heaps): {}",
                mb(owned[1]),
                mb(owned[0]),
                mb(shared[1]),
                mb(shared[0]),
                (owned[1] as i64 - card as i64) / (1 << 20)
            )
        },
    );
    tracing::debug!(
        "the layer's memory on the host device, MB{}: on the card {}: {}; free in the layer's heaps there {} (of it in the \
         streamed textures' heaps {}); in the PC's memory {}: {}; free in the layer's heaps there {}; {}{}{}{}",
        if passed {
            ", as the card's use passes its budget"
        } else {
            ""
        },
        mb(card),
        list(Place::Card),
        mb(a.free[0]),
        mb(a.streamed_free),
        mb(a.total(Place::Pc)),
        list(Place::Pc),
        mb(a.free[1]),
        system,
        match title_wc_heap_use() {
            Some([used, size, largest]) if size > 0 => format!(
                "; the title's write-combined heap: {} of {} handed out, its largest allocation {}{}",
                mb(used),
                mb(size),
                mb(largest),
                match crate::wcdemand::figures() {
                    Some((
                        [now, most, outside, refused],
                        [commits, commit_ms, decommits, decommit_ms],
                    )) => format!(
                        ", committed for it {} (at most {}), {outside} pages committed for an access outside an \
                         allocation, {refused} commits refused, {commits:.1} commits ({commit_ms:.3} ms) and \
                         {decommits:.1} decommits ({decommit_ms:.3} ms) a frame",
                        mb(now),
                        mb(most)
                    ),
                    None => ", committed whole".to_owned(),
                }
            ),
            _ => String::new(),
        },
        match UNTAGGED.load(Ordering::Relaxed) {
            0 => String::new(),
            n => format!("; {n} objects not counted (they took no private data)"),
        },
        crate::cardmem::line(&a, kept)
    );
}

#[cfg(test)]
mod telemetry_tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn telemetry_defaults_on_and_accepts_off_words() {
        for value in ["0", "off", "false", "no", " OFF "] {
            assert!(!telemetry_flag(Some(OsStr::new(value))), "{value}");
        }
        assert!(telemetry_flag(None));
        for value in ["1", "on", "true", "yes"] {
            assert!(telemetry_flag(Some(OsStr::new(value))), "{value}");
        }
    }

    #[test]
    fn signed_residual_counts_only_physical_backing() {
        let mut sample = MinuteSummary {
            dxgi: [
                Some([512 * MIB, 100 * MIB, 0, 0]),
                Some([512 * MIB, 100 * MIB, 0, 0]),
            ],
            ..MinuteSummary::default()
        };
        sample.physical.parents = [80 * MIB, 64 * MIB];
        sample.physical.texture_backing = 32 * MIB;
        sample.physical.tagged[Pool::Bind as usize] = [4 * MIB, 0];
        sample.physical.tagged[Pool::Copies as usize] = [0, 8 * MIB];
        // The 60 MiB of placed bind buffers already sit in the 80 MiB parent heaps.
        sample.used[Pool::Bind as usize] = [64 * MIB, 0];
        sample.used[Pool::Streamed as usize] = [16 * MIB, 0];
        sample.placed_textures = (4, 16 * MIB);
        assert_eq!(sample.physical.segments(false), [116 * MIB, 72 * MIB]);
        assert_eq!(sample.physical.segments(true), [188 * MIB, 0]);
        assert_eq!(signed_bytes(100 * MIB, 116 * MIB), -16 * MIB as i64);
        let text_line = sample.to_string();
        assert!(text_line.contains("driver_sdk_residual_mib=-16.000"));
        assert!(text_line.contains("nonlocal_residual_mib=28.000"));
        assert!(text_line.contains("bind_used_mib=64.000/0.000 bind_tagged_mib=4.000/0.000"));
    }

    #[test]
    fn minute_claims_are_throttled_and_only_one_caller_wins() {
        let latest = AtomicU64::new(0);
        assert!(!claim_minute(&latest, 59_999));
        let begin = std::sync::Barrier::new(5);
        std::thread::scope(|scope| {
            let begin = &begin;
            let latest = &latest;
            let threads = (0..4)
                .map(|_| {
                    scope.spawn(move || {
                        begin.wait();
                        claim_minute(latest, 60_000)
                    })
                })
                .collect::<Vec<_>>();
            begin.wait();
            assert_eq!(
                threads
                    .into_iter()
                    .map(|this_thread| usize::from(this_thread.join().unwrap()))
                    .sum::<usize>(),
                1
            );
        });
        assert!(!claim_minute(&latest, 59_999));
        assert!(!claim_minute(&latest, 119_999));
        assert!(claim_minute(&latest, 120_000));
        assert!(!claim_minute(&latest, 120_000));
        assert!(claim_minute(&latest, 256_000));
        assert!(!claim_minute(&latest, 300_000));
    }

    #[test]
    fn snapshot_skips_look_and_formatting_skips_mips() {
        // Other tests may drive the normal trim path, which can take MIPS and then LOOK.
        const CHILD: &str = "VELO_TEST_VRAM_SNAPSHOT_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let name = concat!(
                module_path!(),
                "::snapshot_skips_look_and_formatting_skips_mips"
            )
            .split_once("::")
            .unwrap()
            .1;
            let status =
                std::process::Command::new(std::env::current_exe().expect("test executable"))
                    .args(["--exact", name, "--test-threads=1"])
                    .env(CHILD, "1")
                    .status()
                    .expect("VRAM snapshot test child");
            assert!(
                status.success(),
                "VRAM snapshot test child failed: {status}"
            );
            return;
        }
        assert_eq!(crate::mips::kept_bytes(), 0);
        let snapshot = crate::cardmem::hold_look_for_test(|| {
            let (prepared, snapshot) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                prepared
                    .send(MinuteSummary::read(60_000, [None; 2], false))
                    .unwrap()
            });
            snapshot
                .recv_timeout(Duration::from_secs(5))
                .expect("minute snapshot took LOOK")
        });
        crate::mips::hold_telemetry_lock_for_test(|| {
            let (prepared, text_line) = std::sync::mpsc::channel();
            std::thread::spawn(move || prepared.send(snapshot.to_string()).unwrap());
            let text_line = text_line
                .recv_timeout(Duration::from_secs(5))
                .expect("minute formatting took MIPS");
            assert!(text_line.starts_with("elapsed_ms=60000"));
            assert!(!text_line.contains("  "));
            assert!(text_line.contains("local_usage_mib=na"));
            assert!(text_line.contains("texheap_oldest_empty_ms="));
            assert!(text_line.contains("rt_unflagged_compacts="));
        });
    }
}

/// Compact VRAM health numbers for `summary.txt` auto-anomaly checks.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VramHealth {
    pub(crate) local_usage_mib: Option<f64>,
    pub(crate) local_budget_mib: Option<f64>,
    pub(crate) nonlocal_usage_mib: Option<f64>,
}

fn live_minute_summary() -> MinuteSummary {
    let elapsed_millis = START
        .get()
        .map_or(0, |value| value.elapsed().as_millis() as u64);
    if let Some(host) = host::host() {
        // SAFETY: read-only D3D12 custom heap property query.
        let uma = unsafe {
            host.device
                .GetCustomHeapProperties(0, D3D12_HEAP_TYPE_DEFAULT)
        }
        .MemoryPoolPreference
            == D3D12_MEMORY_POOL_L0;
        let dxgi = host.video_memory_segments();
        MinuteSummary::read(elapsed_millis, dxgi, uma)
    } else {
        MinuteSummary::read(elapsed_millis, [None; 2], false)
    }
}

pub(crate) fn health_snapshot() -> VramHealth {
    let call_result = live_minute_summary();
    let accounted = call_result.physical.segments(call_result.uma);
    let _ = accounted;
    let (local_usage_mib, local_budget_mib) = match call_result.dxgi[0] {
        Some([allowance, usage, _, _]) => (Some(mib(usage)), Some(mib(allowance))),
        None => (None, None),
    };
    let nonlocal_usage_mib = call_result.dxgi[1].map(|[_, usage, _, _]| mib(usage));
    VramHealth {
        local_usage_mib,
        local_budget_mib,
        nonlocal_usage_mib,
    }
}

/// Full 13-pool `MinuteSummary` + driving telemetry + pass-break totals as JSON for `state/vram_snapshot.json`.
pub(crate) fn snapshot_json(driving_json: &str, pass_breaks_json: &str) -> String {
    use std::fmt::Write;
    let call_result = live_minute_summary();
    let accounted = call_result.physical.segments(call_result.uma);
    let mut output = String::with_capacity(4096);
    let _ = writeln!(output, "{{");
    let _ = writeln!(output, "  \"elapsed_ms\": {},", call_result.elapsed_ms);
    let _ = writeln!(output, "  \"uma\": {},", call_result.uma);
    for (index, name) in [(0usize, "local"), (1usize, "nonlocal")] {
        let resource_name = if index == 0 {
            "driver_sdk_residual_mib"
        } else {
            "nonlocal_residual_mib"
        };
        match call_result.dxgi[index] {
            Some([allowance, usage, avail, current_resource]) => {
                let _ = writeln!(
                    output,
                    "  \"{name}\": {{\"accounted_mib\": {:.3}, \"usage_mib\": {:.3}, \"budget_mib\": {:.3}, \"available_for_reservation_mib\": {:.3}, \"current_reservation_mib\": {:.3}, \"{resource_name}\": {:.3}}},",
                    mib(accounted[index]),
                    mib(usage),
                    mib(allowance),
                    mib(avail),
                    mib(current_resource),
                    signed_mib(signed_bytes(usage, accounted[index])),
                );
            }
            None => {
                let _ = writeln!(
                    output,
                    "  \"{name}\": {{\"accounted_mib\": {:.3}, \"usage_mib\": null, \"budget_mib\": null, \"{resource_name}\": null}},",
                    mib(accounted[index]),
                );
            }
        }
    }
    let _ = writeln!(
        output,
        "  \"parents\": {{\"card_mib\": {:.3}, \"pc_mib\": {:.3}, \"untagged\": {}}},",
        mib(call_result.physical.parents[0]),
        mib(call_result.physical.parents[1]),
        call_result.untagged,
    );
    let _ = writeln!(output, "  \"pools\": {{");
    for (index, pool) in TELEMETRY_POOLS.iter().enumerate() {
        let [cu, pu] = call_result.used[index].map(mib);
        let [ct, pt] = call_result.physical.tagged[index].map(mib);
        let comma = if index + 1 < TELEMETRY_POOLS.len() {
            ","
        } else {
            ""
        };
        let _ = writeln!(
            output,
            "    \"{pool}\": {{\"card_used_mib\": {cu:.3}, \"pc_used_mib\": {pu:.3}, \"card_tagged_mib\": {ct:.3}, \"pc_tagged_mib\": {pt:.3}}}{comma}"
        );
    }
    let _ = writeln!(output, "  }},");
    let this_aliases = &call_result.aliases;
    let _ = writeln!(
        output,
        "  \"aliases\": {{\"own_mib\": {:.3}, \"active_heaps\": {}, \"active_mib\": {:.3}, \"replaced_heaps\": {}, \"replaced_mib\": {:.3}, \"tiled\": {}, \"placed\": {}, \"own_fallbacks\": {}}},",
        mib(this_aliases.own_bytes),
        this_aliases.active_heaps,
        mib(this_aliases.active_bytes),
        this_aliases.replaced_heaps,
        mib(this_aliases.replaced_bytes),
        this_aliases.tiled,
        this_aliases.placed,
        this_aliases.own_fallbacks,
    );
    let this_texheap = &call_result.texheap;
    let _ = writeln!(
        output,
        "  \"texheap\": {{\"blocks\": {}, \"pool_mib\": {:.3}, \"backing_mib\": {:.3}, \"taken_mib\": {:.3}, \"empty\": {}, \"oldest_empty_ms\": {}}},",
        this_texheap.blocks,
        mib(this_texheap.pooled_bytes),
        mib(this_texheap.backing_bytes),
        mib(this_texheap.taken),
        this_texheap.empty,
        this_texheap.oldest_empty_ms,
    );
    let this_mips = &call_result.mips;
    let _ = writeln!(
        output,
        "  \"mips\": {{\"kept_mib\": {:.3}, \"shown_mib\": {:.3}, \"going_mib\": {:.3}}},",
        mib(this_mips.kept),
        mib(this_mips.shown),
        mib(this_mips.going),
    );
    let this_pieces = &call_result.pieces;
    let _ = writeln!(
        output,
        "  \"pieces\": {{\"whole_256m_total\": {}, \"whole_256m_empty\": {}, \"reserved_units\": {}}},",
        this_pieces.whole_256m_total, this_pieces.whole_256m_empty, this_pieces.reserved_units,
    );
    let _ = writeln!(
        output,
        "  \"heaps\": {{\"card\": {{\"live\": {}, \"live_mib\": {:.3}, \"empty\": {}, \"empty_mib\": {:.3}, \"lost_pieces\": {}}}, \"pc\": {{\"live\": {}, \"live_mib\": {:.3}, \"empty\": {}, \"empty_mib\": {:.3}, \"lost_pieces\": {}}}}},",
        call_result.heaps.card.live,
        mib(call_result.heaps.card.live_bytes),
        call_result.heaps.card.empty,
        mib(call_result.heaps.card.empty_bytes),
        call_result.heaps.card.lost_pieces,
        call_result.heaps.pc.live,
        mib(call_result.heaps.pc.live_bytes),
        call_result.heaps.pc.empty,
        mib(call_result.heaps.pc.empty_bytes),
        call_result.heaps.pc.lost_pieces,
    );
    let r = &call_result.rt;
    let ratio = if r.slab_bytes == 0 {
        0.0
    } else {
        r.leased_bytes as f64 / r.slab_bytes as f64
    };
    let _ = writeln!(
        output,
        "  \"rt\": {{\"slab_bytes\": {}, \"leased_bytes\": {}, \"ratio\": {ratio:.4}, \"oversize_spares\": {}, \"static_trace_refusals\": {}, \"unflagged_compacts\": {}}},",
        r.slab_bytes,
        r.leased_bytes,
        r.oversize_spares,
        r.static_trace_refusals,
        r.unflagged_compacts,
    );
    let _ = writeln!(
        output,
        "  \"placed_textures\": {{\"count\": {}, \"bytes\": {}, \"mib\": {:.3}}},",
        call_result.placed_textures.0,
        call_result.placed_textures.1,
        mib(call_result.placed_textures.1),
    );
    match call_result.pager.stream {
        Some((consumed, allowance)) => {
            let _ = writeln!(
                output,
                "  \"pager\": {{\"stream_used_mib\": {:.3}, \"stream_budget_mib\": {:.3}}},",
                mib(consumed),
                mib(allowance)
            );
        }
        None => {
            let _ = writeln!(
                output,
                "  \"pager\": {{\"stream_used_mib\": null, \"stream_budget_mib\": null}},"
            );
        }
    }
    let _ = writeln!(
        output,
        "  \"driving_telemetry\": {},",
        if driving_json.trim().is_empty() {
            "{}"
        } else {
            driving_json.trim()
        }
    );
    let _ = writeln!(
        output,
        "  \"pass_breaks\": {}",
        if pass_breaks_json.trim().is_empty() {
            "{}"
        } else {
            pass_breaks_json.trim()
        }
    );
    let _ = writeln!(output, "}}");
    output
}
