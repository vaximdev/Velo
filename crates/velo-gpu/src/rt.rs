//! Host ray-tracing structures, the only ones the title's structures are made as.
//!
//! The title builds its structures through `XboxBvhBuilder.dll` ([`crate::bvh`] hooks the
//! calls). The DLL's prebuild, build, rehydrate and copy are not called: the prebuild is
//! answered with the host device's, and each other call is recorded on the host list of the
//! title's list as host D3D12 work in its place:
//!
//! - **prebuild** ([`prebuild`]): the host's sizes of the same inputs, translated as the build
//!   translates them ([`header`], [`describe`]: levels, counts, formats, flags, which buffers
//!   are present; no buffer is read, as D3D12's prebuild reads none). Every size the title has
//!   for a structure and its scratch comes from this call, so its arena, budget and caps count
//!   the host's bytes. Inputs the layer does not build by their description (procedural, a
//!   format or layout it does not take) are answered 0, the title's own word for no
//!   structure: it allocates and builds nothing for them;
//! - **build**: a bottom level from the call's geometry descriptions (vertex and index
//!   buffers from their host copies, each geometry's 3x4 transform as the title's bytes at the
//!   call ([`Job::transforms`]); the console's packed index format 53, as 16-bit indices, and
//!   its quantised vertex format 16 decoded by passes of ours first), a top level from its
//!   instance descriptions with every prebuilt bottom level's title address replaced by its
//!   host structure's (a pass of ours; an instance naming no host structure gets mask 0 and no
//!   structure, and is counted). An update needs the structure it updates; without one it is
//!   a full build, counted. Its scratch is the range of the title's scratch buffer the call
//!   names ([`title_scratch`]);
//! - **rehydrate**: a full build from the call's geometry descriptions (the build does not
//!   read the dehydrated bytes; diagnostics builds count their leaves' opaque bits), with
//!   scratch of the layer's own (the title gives a rehydrate none);
//! - **copy**: a clone of the source's host structure, or a compaction of it (below).
//!
//! **The title's structure memory is the layer's buffers.** Every block of it the title asks
//! for (`xmem_alloc_wc_256_or_break`: its arena's block, each top level's, the cube's and the
//! quad's) is a host buffer in the structures' state (reserved, below), and the title is
//! given its card address ([`block`]); the title's own allocator hands out ranges of the
//! arena's block as offsets from that address. So a structure the title allocates is named
//! by its card address: a build's or a copy's destination is used as it is, inside the block
//! it lies in, and an update is in place. A build or copy is refused, and counted, when the host's size is
//! larger than the range the title gave it (the arena's size entry for a range it handed out,
//! the block's size for a block) or when the address is in no such range ([`range_at`]). The
//! title's free (`xmem_free_bvh`, [`freed`]) of an arena range ends the layer's record of the
//! structure there and lets the arena have it back; of a block, releases the buffer once the
//! submissions in flight have run, and every record in it ends. The title's order (the fills
//! it waits before a free, its barriers) keeps a range from being written while a list that
//! reads what was there may run, as on the console.
//!
//! **Prebuilt structures** (a rehydrate's: the console builder's output inside a drawable's
//! streamed resource) are the one kind named by a title address, an address of streamed
//! memory. Each lies in a range on 256 bytes of a buffer of the layer's that several share
//! ([`Slab`], [`Lease`]); a rehydrate at a mapped address builds into the same range when it
//! is large enough, else into a new one. One ends when the streamed memory its address lies
//! in is taken back ([`released`]), as on the console, where it is bytes of that memory; its
//! range is free again once no top level built while it was alive can name it ([`Lease`]).
//! No buffer of the layer's that holds structures has a card range that meets streamed
//! memory's address range ([`structure_buffer`]), so a name is one kind or the other.
//!
//! The layer's record of a structure ([`Structure`], [`MAP`], by its name) says what it built
//! there: its level and flags (an update and a compaction need them), where the card writes
//! its compacted size, its copy of positions, and the buffer it lies in (held by the lists that
//! use it). Lifetime: a buffer is released only when the title frees it (a block) or its last
//! range goes (a slab), and no top level built from it and no list that used it (until that
//! list is reset) holds it. A top level holds the buffers its bottom levels lie in ([`Holds`]):
//! the arena's block and the slabs.
//!
//! Translated programs that query a structure view (`velo_shader::emit::sites`) are bound
//! the host top level of the view's address ([`structure`]), or an empty top level of ours
//! when none was built there (on AMD and Intel they are dropped until it is, [`drops_unbuilt`]).
//!
//! The title's compacted-size asks are answered from the host structure's own post-build
//! information (emitted into a layer buffer at the build, copied into the title's destination
//! on the same list, which the layer puts back into title memory after the submission), and a
//! compaction copy compacts the host structure to the size in that layer buffer. Without host
//! ray tracing ([`ready`]: no hooks, or a device below tier 1.1) the calls make nothing, the
//! prebuild is the console library's own and the title's memory functions run as they were
//! ([`crate::bvh`]).
//!
//! Each host bottom level also has a copy of its triangles' positions in one pool buffer
//! ([`Range`]), written by a pass of ours ([`TRIANGLES`]) from the inputs its build reads, and
//! each host top level an array of one dword an instance: the pool offset of the copy of the
//! bottom level the instance names, or [`NONE`]. A replacement shader that declares them
//! (`shader_replace`, `positions` in its `.views`) reads both through root UAVs
//! ([`SLOT_POOL`], [`SLOT_INSTANCES`]).
//!
//! **Memory where it is used.** The blocks of the title's structure memory and the positions'
//! pool are named by addresses that must not change, and are used in a small part of their
//! size: each is a reserved buffer whose memory is mapped chunk by chunk where it is used
//! (`crate::sparse`), made whole where that cannot be. What names bytes of one holds the span
//! of those bytes for as long as it does, so a chunk is not unmapped under it: a structure's
//! record ([`Structure`]), the top levels built over it ([`Holds`]), every list that builds into
//! it, copies from or into it, or binds a top level (the list's holds, until its reset), and a
//! view-heap slot that shows a top level ([`Shown`]); a range of the pool, which its holders
//! hold ([`Range`]). A list recorded before a fill's builds and run behind them traces
//! structures it holds no span of ([`structure`] binds the record of the build before): such a
//! list is of the frame of that fill, and the title gives a structure's memory back two fills
//! after its last request at the earliest,
//! so by then it has been submitted, and an unmapping goes behind everything
//! submitted. A chunk mapped again holds anything: every taker writes its bytes before anything
//! reads them (a build, a structure copy, the passes that write a copy of positions or an
//! instance array).

use crate::bufobj;
use crate::bvh;
use crate::cardmem;
use crate::cardzones;
use crate::descriptor;
use crate::descriptor::host::By;
use crate::heaps;
use crate::heaps::Kind;
use crate::host::FastSet;
use crate::host::Host;
use crate::hostmem;
use crate::list;
use crate::made;
use crate::nvapi;
use crate::nvapi::NVAPI_BUILD_FLAG_ALLOW_DATA_ACCESS_EX;
use crate::object::This;
use crate::pager;
use crate::perf_flags;
use crate::pieces;
use crate::pieces::Reader;
use crate::queue::Written;
use crate::regions;
use crate::residency;
use crate::residency::Priority;
use crate::safecopy;
use crate::shader_replace;
use crate::shadow;
use crate::shadow::Shadow;
use crate::shows;
use crate::sparse;
use crate::t4;
use crate::t4::Build;
use crate::t4::Packet;
use crate::t4::Snapshot;
use std::array;
use std::borrow::Cow;
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::env;
use std::mem;
use std::mem::ManuallyDrop;
use std::ops;
use std::ptr;
use std::slice;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::RwLock;
use std::sync::RwLockReadGuard;
use std::sync::RwLockWriteGuard;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use velo_shader::emit::sites;
use velo_shader::emit::sites::PROGRAMS;
use velo_shader::emit::sites::RT_COUNTS;
use velo_shader::emit::sites::RTAS_VIEWS;
use velo_shader::emit::sites::SAMPLES;
use velo_shader::emit::sites::SLOT_RTAS;

use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR, s};

use crate::askwhy::{Ask, Who};
use crate::host::{HostList, QueueFence, host, transition};
use crate::sparse::{Class, Span, Sparse};

pub(crate) mod async_blas;
mod opt;
mod ptlas;
mod scratch;

pub(crate) fn log_shutdown_stats() {
    ptlas::log_shutdown();
    async_blas::log_shutdown();
}

/// The pool's size, `VELO_RT_POSITIONS_MB` (MiB, 1 to 4095: a pool offset is a dword),
/// default [`POOL_MB`]. The triangles alive are not known before a run counts them; the report
/// says the pool's most used.
fn pool_bytes() -> u64 {
    let megabytes = env::var("VELO_RT_POSITIONS_MB")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|&megabytes| (1..4096).contains(&megabytes))
        .unwrap_or(POOL_MB);
    megabytes << 20
}

/// [`pool_bytes`] by default. Not measured: the triangles alive (a copy is 36 bytes a
/// triangle). Host structures were 144.1 MB in one run and 229.4 MB in another.
const POOL_MB: u64 = 512;

/// The pool's chunk where it is a reserved buffer ([`Sparse`]): its ranges are taken first fit
/// ([`Runs`]), so what is in use lies low, and a chunk of several tiles is mapped in one go.
const POOL_CHUNK: u64 = 1 << 20;

/// A chunk of a block of the title's structure memory where it is a reserved buffer: one tile
/// (where the title's allocators put a structure in a block was not read).
const BLOCK_CHUNK: u64 = 64 << 10;

/// The root UAV `u<SLOT_POOL> space1` of a replacement that declares positions: the pool
/// ([`Range`]), read only.
pub(crate) const SLOT_POOL: u8 = 254;
/// The root UAV `u<SLOT_INSTANCES + k> space1`: the instance array of the top level bound at
/// `t<SLOT_RTAS + k>` (in the pool, read only), beside the structure view `k`.
pub(crate) const SLOT_INSTANCES: u8 = SLOT_RTAS;

/// The structure view whose instance array root UAV `slot` is.
pub(crate) fn instances_view(slot: u8) -> Option<usize> {
    let checked_sub_result = slot.checked_sub(SLOT_INSTANCES)?;
    (checked_sub_result < RTAS_VIEWS).then_some(usize::from(checked_sub_result))
}

/// Whether root UAV `slot` is one of the positions' ([`SLOT_POOL`], [`SLOT_INSTANCES`]).
pub(crate) fn is_positions_slot(slot: u8) -> bool {
    slot == SLOT_POOL || instances_view(slot).is_some()
}

/// An instance array's dword for an instance whose bottom level has no copy.
const NONE: u32 = u32::MAX;

/// What the host side needs, made once: the device's ray-tracing interface, our passes,
/// the empty top level and the counters' buffer.
struct Ready {
    device: ID3D12Device5,
    decode: Pass,
    positions: Pass,
    /// The empty top level (built and run before anything could bind it),
    /// and its cached GPU virtual address.
    empty: ID3D12Resource,
    empty_gpu: u64,
    /// Persistent TLAS (`VELO_PTLAS=1`) layer-owned inert stand-in BLAS (`None` when off).
    ptlas_inert_blas: Option<(ID3D12Resource, u64)>,
    /// The sites' counters (`velo_shader::emit::sites::RT_COUNTS` dwords), then the
    /// instance misses: written by shaders, read here, plus its cached GPU address.
    counts: ID3D12Resource,
    counts_gpu: u64,
    #[cfg(feature = "diagnostics")]
    counts_data: usize,
    copies: Copies,
}

/// The positions' pool and passes.
struct Copies {
    /// The pool, held for the process's life (the passes and binds use `gpu`): a reserved
    /// buffer mapped where its ranges lie ([`Range`]), or one made whole.
    _pool: ID3D12Resource,
    gpu: u64,
    /// Our pass that writes a bottom level's copy ([`TRIANGLES`]).
    triangles: Pass,
    /// Coalesced fast-path [`TRIANGLES_F32_I16_NOTF`] sharing `triangles.root`.
    triangles_fast: Option<Pass>,
    /// Our pass that copies a range of the pool to another ([`COPY`]).
    copy: Pass,
    /// [`INSTANCES`], which also writes the instance array.
    instances: Pass,
    /// [`ptlas::INSTANCES_PTLAS`], compiled only when `VELO_PTLAS=1`.
    instances_ptlas: Option<Pass>,
}

impl Ready {
    /// Returns the PTLAS instance-translation pass and its non-null inert stand-in BLAS GPU VA
    /// when `VELO_PTLAS=1` is enabled and both initialized cleanly.
    #[inline]
    fn ptlas_instances_pass(&self) -> Option<(&Pass, &ID3D12Resource, u64)> {
        if !ptlas::enabled() {
            return None;
        }
        let pass = self.copies.instances_ptlas.as_ref()?;
        let (resource, gpu) = self.ptlas_inert_blas.as_ref()?;
        ptlas::can_activate(true, Some(*gpu)).then_some((pass, resource, *gpu))
    }
}

// SAFETY: D3D12 objects are free-threaded; `counts_data` is a persistent mapping only read.
unsafe impl Send for Ready {}
// SAFETY: as above.
unsafe impl Sync for Ready {}

static READY: OnceLock<Option<Ready>> = OnceLock::new();

/// [`Ready`], made at the first ask (from a builder hook, the prebuild's or the structure
/// memory's detour: no lock of the layer is held there, and making it runs a list of ours);
/// `None` without the builder's hooks or below ray-tracing tier 1.1.
fn ready() -> Option<&'static Ready> {
    if !bvh::hooked() {
        return None;
    }
    READY
        .get_or_init(|| {
            let this_ready = make_ready();
            if this_ready.is_none() {
                tracing::warn!(
                    "host ray tracing: off, the title's build, rehydrate and copy calls make no structures, and the \
                     dispatches of the programs translated with host queries are dropped"
                );
            }
            this_ready
        })
        .as_ref()
}

/// [`Ready`] if it is made, without making it.
fn made() -> Option<&'static Ready> {
    READY.get().and_then(Option::as_ref)
}

fn make_ready() -> Option<Ready> {
    nvapi::qualify_rt_positions();
    let _zone = velo_tracy::zone!("ray tracing: set-up");
    let host = host()?;
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: a plain query into a struct of its size.
    let requested = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS5,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    let tier = if requested.is_ok() {
        options.RaytracingTier.0
    } else {
        0
    };
    TIER.store(tier as u64, Ordering::Relaxed);
    tracing::info!(
        tier = format_args!("{}.{}", tier / 10, tier % 10),
        "host ray tracing: the device's ray-tracing tier"
    );
    if tier < D3D12_RAYTRACING_TIER_1_1.0 {
        tracing::warn!(
            "host ray tracing: needs tier 1.1 (inline ray queries, the tier-1.1 vertex formats)"
        );
        return None;
    }
    let device = host.device.cast::<ID3D12Device5>().ok()?;
    let decode = pass(&host.device, "packed indices", DECODE, &DECODE_ROOT)?;
    let positions = pass(&host.device, "quantised positions", POSITIONS, &DECODE_ROOT)?;
    let size = pool_bytes();
    let Some(copies) = make_copies(&host.device, size) else {
        tracing::warn!(
            mb = size >> 20,
            "host ray tracing: the positions' pool or passes could not be made (its size: VELO_RT_POSITIONS_MB)"
        );
        return None;
    };
    tracing::info!(
        mb = size >> 20,
        "host ray tracing: on, the triangles' positions are copied into a pool"
    );
    #[cfg(feature = "diagnostics")]
    let (counts, counts_data) = match counts_heap_for(true) {
        CountsHeap::CpuShared => {
            let (counts, payload) =
                host.shared_buffer(crate::hostmem::Pool::RayTracing, COUNTS_BYTES)?;
            // SAFETY: the mapping of a buffer of that many bytes.
            unsafe { ptr::write_bytes(payload, 0, COUNTS_BYTES as usize) };
            (counts, payload as usize)
        }
        CountsHeap::DeviceLocal => unreachable!(),
    };
    #[cfg(not(feature = "diagnostics"))]
    let counts = match counts_heap_for(false) {
        CountsHeap::DeviceLocal => {
            host.uav_buffer(crate::hostmem::Pool::RayTracing, COUNTS_BYTES)?
        }
        CountsHeap::CpuShared => unreachable!(),
    };
    crate::host::name(&counts, || "host ray tracing counts".into());
    let empty = make_empty(host, &device)?;
    let ptlas_inert_blas = if ptlas::enabled() {
        let assembled = ptlas::build_inert_blas(host, &device);
        if assembled.is_none() {
            tracing::warn!(
                "host ray tracing: failed to build PTLAS inert stand-in BLAS; VELO_PTLAS will fail closed"
            );
        }
        assembled
    } else {
        None
    };
    // SAFETY: live buffers owned by `Ready` for the process lifetime.
    let empty_gpu = unsafe { empty.GetGPUVirtualAddress() };
    let counts_gpu = unsafe { counts.GetGPUVirtualAddress() };
    Some(Ready {
        device,
        decode,
        positions,
        empty,
        empty_gpu,
        ptlas_inert_blas,
        counts,
        counts_gpu,
        #[cfg(feature = "diagnostics")]
        counts_data,
        copies,
    })
}

/// The pool (in unordered access for good: it is written on some lists and read on others,
/// on both queues, and no list knows at its recording what state another left it in; a buffer
/// is promoted to it from the common state at its first use in a list) and its passes. The
/// pool is a reserved buffer ([`Sparse`], chunks of [`POOL_CHUNK`]): a run uses what its
/// triangles need of it, and its offsets stay where they are. Where one cannot be made it is
/// made whole.
fn make_copies(device: &ID3D12Device, size: u64) -> Option<Copies> {
    let triangles = pass(device, "triangle positions", TRIANGLES, &TRIANGLES_ROOT)?;
    let triangles_fast = pass_with_root(
        device,
        "triangle positions (fast)",
        TRIANGLES_F32_I16_NOTF,
        &triangles.root,
    );
    let duplicate = pass(device, "copies of positions", COPY, &COPY_ROOT)?;
    let instances = pass(
        device,
        "instances with their copies",
        INSTANCES,
        &INSTANCES_ROOT,
    )?;
    let instances_ptlas = if ptlas::enabled() {
        let compiled = pass(
            device,
            "PTLAS instances with inert stand-in",
            ptlas::INSTANCES_PTLAS,
            &INSTANCES_PTLAS_ROOT,
        );
        if compiled.is_none() {
            tracing::warn!(
                "host ray tracing: failed to compile INSTANCES_PTLAS pass; VELO_PTLAS will fail closed"
            );
        }
        compiled
    } else {
        None
    };
    const WHAT: &str = "ray tracing positions' pool";
    let sparse = Sparse::new(
        size,
        POOL_CHUNK,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        Class::Positions,
    );
    let pool = match &sparse {
        Some(this_sparse) => {
            crate::host::note_buffer(WHAT, this_sparse.resource(), size);
            this_sparse.resource().clone()
        }
        None => {
            sparse::whole(Class::Positions);
            buffer(size, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, WHAT)?
        }
    };
    crate::host::name(&pool, || "host ray tracing: the positions' pool".into());
    // SAFETY: a live buffer.
    let gpu = unsafe { pool.GetGPUVirtualAddress() };
    *ranges() = Some(Pool::new(size, sparse));
    Some(Copies {
        _pool: pool,
        gpu,
        triangles,
        triangles_fast,
        copy: duplicate,
        instances,
        instances_ptlas,
    })
}

/// The first dwords of the counts buffer: the sites' counters, the instance misses, then the
/// samples of the committed hits (`velo_shader::emit::sites::SAMPLES_AT`).
const COUNT_DWORDS: u32 = velo_shader::emit::sites::SAMPLES_AT + SAMPLES;

/// The counts buffer has [`POSITION_COUNTS`] dwords from here: what a
/// replacement that reads positions counts (`shaders/replace/README.md`, "Ray tracing"): per
/// block b (0 to 3) at 3b lanes at the block's position test, lanes with positions, normals of
/// length 0; at 12 lanes at the facing test, lanes passing it. The replacement writes them at
/// byte 4 x this (34000), which its sources state (`RT_COUNTS_AT`); the dwords between
/// [`COUNT_DWORDS`] and it are unused.
pub(crate) const POSITION_COUNTS_AT: u32 = 34000 / 4;
const POSITION_COUNTS: u32 = 16;
const _: () = assert!(COUNT_DWORDS <= POSITION_COUNTS_AT);

/// Dwords of the counts buffer.
const COUNTS_DWORDS: u32 = POSITION_COUNTS_AT + POSITION_COUNTS;

/// Byte size of the counts buffer (`u252`).
const COUNTS_BYTES: u64 = (COUNTS_DWORDS as u64) * 4;

/// Heap selection for `Ready::counts` (`u252`).
///
/// Only `diagnostics` builds read `counts_data` on the CPU. Release builds bind
/// `counts` exclusively as a GPU root UAV, so allocating it in device-local
/// `DEFAULT` VRAM avoids PCIe L0 atomic serialization on RT `InterlockedAdd`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CountsHeap {
    DeviceLocal,
    CpuShared,
}

const fn counts_heap_for(diagnostics: bool) -> CountsHeap {
    if diagnostics {
        CountsHeap::CpuShared
    } else {
        CountsHeap::DeviceLocal
    }
}

// ---- the pool ----

/// A range of the pool: a bottom level's copy of its triangles' positions, or a top level's
/// instance array. Its bytes go back to the pool when the last holder lets it go: the host
/// structure it belongs to, the top levels built while it was alive, and each list that wrote
/// or bound it (until that list is reset), as for a structure's buffer. Those are every list
/// that names its bytes (a pass that writes it, a copy from or into it, a bind of the top level
/// whose array it is or whose instances' copies it holds), so the range holds the span of its
/// bytes in a reserved pool ([`Span`]): they are mapped while it lives. A pass writes a copy or
/// an array before anything reads it, so a chunk mapped anew holds nothing that is read.
///
/// A copy: dword 0 the geometries G, dwords 1 to G the first triangle of each geometry, dword
/// G + 1 the triangles; from byte 4 (G + 2) 36 bytes a triangle, its three vertices' float3 in
/// the order of its indices, after the geometry's Transform3x4 (the bottom level's space). An
/// array: one dword an instance, in the top level's instance order: the pool offset of the
/// copy of the bottom level the instance names, or [`NONE`].
pub(crate) struct Range {
    at: u64,
    len: u64,
    /// A copy's triangles; 0 for an array.
    triangles: u64,
    array: bool,
    /// Its bytes' memory in a reserved pool ([`allocate`]); `None` in a whole one.
    span: Option<Span>,
    /// Number of live [`Structure`] owners currently referencing this range.
    /// Separates actual multi-structure sharing (COW after [`copied`]) from
    /// read-only keep-alive `Arc<Range>` clones in [`Live`], TLASes, and lists.
    owners: AtomicUsize,
}

/// Exclusive/shared ownership handle of a [`Range`] stored in [`Structure::range`].
pub(super) struct RangeOwner(Arc<Range>);

impl Clone for RangeOwner {
    fn clone(&self) -> Self {
        self.share()
    }
}

impl RangeOwner {
    fn new(span: Arc<Range>) -> Self {
        span.owners.fetch_add(1, Ordering::AcqRel);
        Self(span)
    }

    fn share(&self) -> Self {
        Self::new(self.0.clone())
    }

    pub(super) fn arc(&self) -> Arc<Range> {
        self.0.clone()
    }

    fn as_ptr(&self) -> *const Range {
        Arc::as_ptr(&self.0)
    }

    fn is_exclusive(&self) -> bool {
        self.0.owners.load(Ordering::Acquire) == 1
    }
}

impl ops::Deref for RangeOwner {
    type Target = Range;

    fn deref(&self) -> &Range {
        &self.0
    }
}

impl Drop for RangeOwner {
    fn drop(&mut self) {
        self.0.owners.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Drop for Range {
    fn drop(&mut self) {
        if let Some(p) = ranges().as_mut() {
            p.give(self);
        }
    }
}

/// Free runs of a range of bytes, taken first fit: offset to length, none touching another. The
/// positions' pool ([`Pool`]) and each buffer of the prebuilt structures ([`Slab`]) are one.
struct Runs {
    free: BTreeMap<u64, u64>,
    /// All runs strictly before `resume` are at most `prefix_max` bytes.
    resume: u64,
    prefix_max: u64,
}

impl Runs {
    /// `len` bytes, all free.
    fn new(length: u64) -> Runs {
        Runs {
            free: BTreeMap::from([(0, length)]),
            resume: 0,
            prefix_max: 0,
        }
    }

    /// The first free run of `len` bytes.
    fn take(&mut self, length: u64) -> Option<u64> {
        if self.free.len() <= 1 {
            self.resume = 0;
            self.prefix_max = 0;
            let record = self.free.first_entry()?;
            let (&location, &free) = (record.key(), record.get());
            if free < length {
                return None;
            }
            if length != 0 || free == 0 {
                record.remove();
                if free > length {
                    self.free.insert(location + length, free - length);
                }
            }
            return Some(location);
        }

        if length <= self.prefix_max {
            self.resume = 0;
            self.prefix_max = 0;
        }
        let (&location, &free) = self.free.range(self.resume..).find(|&(&location, &free)| {
            if free >= length {
                return true;
            }
            self.resume = location.saturating_add(1);
            self.prefix_max = self.prefix_max.max(free);
            false
        })?;
        self.resume = location;
        self.free.remove(&location);
        if free > length {
            self.free.insert(location + length, free - length);
        }
        Some(location)
    }

    /// `len` bytes at `at` free again, joined with the free runs beside them.
    fn give(&mut self, location: u64, length: u64) {
        let (mut origin, mut n) = (location, length);
        if let Some((&earlier, &l)) = self.free.range(..location).next_back()
            && earlier + l == location
        {
            self.free.remove(&earlier);
            origin = earlier;
            n += l;
        }
        if let Some(l) = self.free.remove(&(location + length)) {
            n += l;
        }
        // A coalesce can grow a skipped run from its old start, which can be
        // earlier than the returned allocation. Keep the bound on the prefix
        // that we can still skip.
        if origin < self.resume && n > self.prefix_max {
            self.resume = origin;
        }
        self.free.insert(origin, n);
    }
}

/// The pool's ranges: free ones by offset, and what is in use (for the report).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
struct Pool {
    size: u64,
    /// The pool's buffer where it is reserved.
    sparse: Option<Arc<Sparse>>,
    free: Runs,
    used: u64,
    most: u64,
    copies: u64,
    copy_bytes: u64,
    triangles: u64,
    arrays: u64,
    array_bytes: u64,
}

impl Pool {
    fn new(size: u64, sparse: Option<Arc<Sparse>>) -> Pool {
        Pool {
            size,
            sparse,
            free: Runs::new(size),
            used: 0,
            most: 0,
            copies: 0,
            copy_bytes: 0,
            triangles: 0,
            arrays: 0,
            array_bytes: 0,
        }
    }

    /// The first free range of `len` bytes (a multiple of 16).
    fn take(&mut self, length: u64, triangles: u64, array: bool) -> Option<Range> {
        let location = self.free.take(length)?;
        self.used += length;
        self.most = self.most.max(self.used);
        if array {
            self.arrays += 1;
            self.array_bytes += length;
        } else {
            self.copies += 1;
            self.copy_bytes += length;
            self.triangles += triangles;
        }
        Some(Range {
            at: location,
            len: length,
            triangles,
            array,
            span: None,
            owners: AtomicUsize::new(0),
        })
    }

    /// `r`'s bytes free again, joined with the free ranges beside them.
    fn give(&mut self, span: &Range) {
        self.free.give(span.at, span.len);
        self.used -= span.len;
        if span.array {
            self.arrays -= 1;
            self.array_bytes -= span.len;
        } else {
            self.copies -= 1;
            self.copy_bytes -= span.len;
            self.triangles -= span.triangles;
        }
    }
}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);

/// The pool's ranges (taken inside [`map`]'s lock where both are held, never the reverse; the
/// reserved pool's lock, `crate::sparse`, is taken after this one, never before).
fn ranges() -> MutexGuard<'static, Option<Pool>> {
    POOL.lock().unwrap_or_else(|error| error.into_inner())
}

/// A range of `len` bytes (on 16), or `None` when the pool has no room. In a reserved pool the
/// range takes the span of its bytes now (memory for its chunks that have none): where no heap
/// memory can be had it is refused as with no room.
fn allocate(length: u64, triangles: u64, array: bool) -> Option<Arc<Range>> {
    let length = length.max(16).next_multiple_of(16);
    let (claimed, sparse) = {
        let mut ranges_result = ranges();
        let this_ranges_result = ranges_result.as_mut()?;
        (
            this_ranges_result.take(length, triangles, array),
            this_ranges_result.sparse.clone(),
        )
    };
    // (a range refused here drops, outside the pool's lock, and gives its bytes back)
    let and_then_result = claimed.and_then(|mut this_claimed| {
        if let Some(this_sparse) = &sparse {
            this_claimed.span = Some(this_sparse.span(this_claimed.at, this_claimed.len)?);
        }
        Some(Arc::new(this_claimed))
    });
    if and_then_result.is_none() {
        POS[if array { X_ARRAYS_REFUSED } else { X_REFUSED }].fetch_add(1, Ordering::Relaxed);
    }
    and_then_result
}

/// The triangles of a geometry as the host builds it (D3D12's primitive indices run below it).
fn triangles_of(descriptor: &D3D12_RAYTRACING_GEOMETRY_DESC) -> u32 {
    // SAFETY: triangle descriptions (`geometry` makes only those).
    let t = unsafe { descriptor.Anonymous.Triangles };
    if t.VertexCount == 0 || t.VertexBuffer.StartAddress == 0 {
        0
    } else if t.IndexFormat == DXGI_FORMAT_UNKNOWN {
        t.VertexCount / 3
    } else {
        t.IndexCount / 3
    }
}

/// The bytes of a copy of `geometries`, with their triangles.
fn copy_len(geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> (u64, u64) {
    let triangles: u64 = geometries
        .iter()
        .map(|geometry| u64::from(triangles_of(geometry)))
        .sum();
    (
        4 * (geometries.len() as u64 + 2) + 36 * triangles,
        triangles,
    )
}

/// Positions' counts ([`POS`]): copies written (and of them in their own range again), their
/// triangles, copies refused (no room), copies of a copy, instance arrays written, arrays
/// refused (no room: the top level gets no host structure), and (diagnostics builds, counted
/// on the CPU from the instance descriptions the call read) instances whose bottom level has a
/// copy and instances whose bottom level has a host structure without one.
const X_WRITTEN: usize = 0;
const X_IN_PLACE: usize = 1;
const X_TRIANGLES: usize = 2;
const X_REFUSED: usize = 3;
const X_COPIED: usize = 4;
const X_ARRAYS: usize = 5;
const X_ARRAYS_REFUSED: usize = 6;
#[cfg(feature = "diagnostics")]
const X_WITH: usize = 7;
#[cfg(feature = "diagnostics")]
const X_WITHOUT: usize = 8;
/// Instance arrays made anew at another place for a top level that had one ([`instance_array`]).
const X_ARRAYS_MOVED: usize = 9;
static POS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// The empty top level, built on a list of ours and run now.
fn make_empty(host: &'static Host, device: &ID3D12Device5) -> Option<ID3D12Resource> {
    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        ..Default::default()
    };
    let mut details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: plain inputs, no descriptions.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut details) };
    let structure = buffer(
        details.ResultDataMaxSizeInBytes,
        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        "ray tracing structure",
    )?;
    let scratch = buffer(
        details.ScratchDataSizeInBytes.max(256),
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        "ray tracing scratch",
    )?;
    crate::host::name(&structure, || {
        "host ray tracing: the empty top level".into()
    });
    let list = host.new_list().ok()?;
    let l4 = list.list.cast::<ID3D12GraphicsCommandList4>().ok()?;
    list.mark_work();
    // SAFETY: an open list of ours and live buffers.
    unsafe {
        let descriptor = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: structure.GetGPUVirtualAddress(),
            Inputs: inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        l4.BuildRaytracingAccelerationStructure(&descriptor, None);
    }
    list.keep(&scratch);
    list.close();
    host.execute(&[&list]);
    Some(structure)
}

/// A device-local buffer that shaders may write, starting in `state`; `what` it is for, as
/// `crate::host::note_buffer` logs it. Counted as ray tracing's (`crate::hostmem`): every
/// caller is.
#[track_caller]
fn buffer(
    size: u64,
    current_state: D3D12_RESOURCE_STATES,
    contents: &'static str,
) -> Option<ID3D12Resource> {
    buffer_in(size, current_state, contents, Kind::Card)
}

fn buffer_in(
    size: u64,
    current_state: D3D12_RESOURCE_STATES,
    contents: &'static str,
    category: Kind,
) -> Option<ID3D12Resource> {
    let host = host()?;
    // A piece of a heap of ours (`crate::heaps`): a build writes its
    // structure and uses its scratch as it likes, and the decoded inputs and
    // instance arrays are written before the build reads them.
    if let Some(created) = heaps::buffer(
        &host.device,
        category,
        crate::hostmem::Pool::RayTracing,
        size.max(256).next_multiple_of(256),
        current_state,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    ) {
        crate::host::note_buffer(contents, &created, size);
        return Some(created);
    }
    made::at(contents, size);
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(256).next_multiple_of(256),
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
        host.device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &descriptor,
            current_state,
            None,
            &mut created,
        )
    };
    match r {
        Ok(()) => created.inspect(|this_created| {
            hostmem::committed(crate::hostmem::Pool::RayTracing, &heap, this_created);
            // Match `heaps::Kind::Card*` priority so large committed RT buffers
            // (BLAS/TLAS/scratch/positions fallback) do not spill to shared RAM
            // ahead of cold streamed textures under VRAM pressure (#87).
            residency::set_resource(&host.device, this_created, Priority::Critical);
            crate::host::note_buffer(contents, this_created, size);
        }),
        Err(e) => {
            C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
            tracing::warn!(error = %e, size, "host ray tracing: no buffer");
            None
        }
    }
}

/// Reusable transient UAV buffer pooled across RT recording calls (`VELO_RT_TRANSIENT_POOL`).
/// Returned to its spare pool on drop (after the GPU list holding it resets).
struct PooledUav {
    resource: Option<ID3D12Resource>,
    gpu: u64,
    cap: u64,
    srv_decay: bool,
    poolable: bool,
}
// SAFETY: D3D12 resources are free-threaded; returned to pool only after GPU completion.
unsafe impl Send for PooledUav {}
// SAFETY: as above.
unsafe impl Sync for PooledUav {}

impl PooledUav {
    #[inline]
    fn resource(&self) -> &ID3D12Resource {
        self.resource.as_ref().expect("PooledUav live until drop")
    }
}

struct SpareUav {
    resource: ID3D12Resource,
    gpu: u64,
    cap: u64,
}
// SAFETY: D3D12 resources are free-threaded; spare buffers are idle.
unsafe impl Send for SpareUav {}

const TRANSIENT_SPARES_MAX: usize = 32;
const TRANSIENT_SPARES_MAX_BYTES: u64 = 64 << 20;
static TRANSIENT_SRV_SPARES: Mutex<(Vec<SpareUav>, u64)> = Mutex::new((Vec::new(), 0));
static TRANSIENT_UAV_SPARES: Mutex<(Vec<SpareUav>, u64)> = Mutex::new((Vec::new(), 0));

impl Drop for PooledUav {
    fn drop(&mut self) {
        let Some(resource) = self.resource.take() else {
            return;
        };
        if !self.poolable {
            drop(resource);
            return;
        }
        let pool = if self.srv_decay {
            &TRANSIENT_SRV_SPARES
        } else {
            &TRANSIENT_UAV_SPARES
        };
        let excess = {
            let mut this_pool = pool.lock().unwrap_or_else(|error| error.into_inner());
            if this_pool.0.len() < TRANSIENT_SPARES_MAX
                && this_pool.1.saturating_add(self.cap) <= TRANSIENT_SPARES_MAX_BYTES
            {
                this_pool.1 += self.cap;
                this_pool.0.push(SpareUav {
                    resource,
                    gpu: self.gpu,
                    cap: self.cap,
                });
                None
            } else {
                Some(resource)
            }
        };
        drop(excess);
    }
}

/// Acquires a transient GPU buffer for RT instances, decoded inputs (`srv_decay = true`,
/// transitions `UAV -> NON_PIXEL_SHADER_RESOURCE` and decays to `COMMON` after execute),
/// or build scratch (`srv_decay = false`, remains `UNORDERED_ACCESS`).
fn take_transient_uav(size: u64, srv_decay: bool, contents: &'static str) -> Option<PooledUav> {
    let need = size.max(256).next_multiple_of(256);
    if !perf_flags::rt_transient_pool() {
        let res = buffer(need, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, contents)?;
        // SAFETY: live buffer.
        let gpu = unsafe { res.GetGPUVirtualAddress() };
        return Some(PooledUav {
            resource: Some(res),
            gpu,
            cap: need,
            srv_decay,
            poolable: false,
        });
    }
    let maximum_cap = need.saturating_mul(4).max(256 << 10);
    let pool = if srv_decay {
        &TRANSIENT_SRV_SPARES
    } else {
        &TRANSIENT_UAV_SPARES
    };
    let reused = {
        let mut this_pool = pool.lock().unwrap_or_else(|error| error.into_inner());
        let index = this_pool
            .0
            .iter()
            .enumerate()
            .filter(|(_, s)| s.cap >= need && s.cap <= maximum_cap)
            .min_by_key(|(_, s)| s.cap)
            .map(|(i, _)| i);
        index.map(|this_index| {
            let swap_remove_result = this_pool.0.swap_remove(this_index);
            this_pool.1 = this_pool.1.saturating_sub(swap_remove_result.cap);
            swap_remove_result
        })
    };
    if let Some(this_reused) = reused {
        return Some(PooledUav {
            resource: Some(this_reused.resource),
            gpu: this_reused.gpu,
            cap: this_reused.cap,
            srv_decay,
            poolable: true,
        });
    }
    let poolable = need <= (32 << 20);
    let limit = if poolable {
        need.next_power_of_two().max(64 << 10)
    } else {
        need
    };
    let initial = if srv_decay {
        D3D12_RESOURCE_STATE_COMMON
    } else {
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS
    };
    let res = buffer(limit, initial, contents)?;
    // SAFETY: live buffer.
    let gpu = unsafe { res.GetGPUVirtualAddress() };
    Some(PooledUav {
        resource: Some(res),
        gpu,
        cap: limit,
        srv_decay,
        poolable,
    })
}

// ---- counts ----

static TIER: AtomicU64 = AtomicU64::new(0);

const C_BUILDS: usize = 0;
const C_UPDATES: usize = 1;
const C_REHYDRATES: usize = 2;
const C_COPIES: usize = 3;
const C_UPDATE_WITHOUT: usize = 4;
const C_TOPS: usize = 5;
const C_FREED: usize = 6;
const C_FREED_OTHER: usize = 7;
const C_COPY_WITHOUT: usize = 8;
const C_NO_MEMORY: usize = 9;
const C_NO_LIST: usize = 10;
const C_IN_PLACE: usize = 11;
const C_DECODED: usize = 12;
/// Geometries of vertex format 16 decoded, and their vertices.
const C_POSITIONS: usize = 13;
const C_POSITION_VERTICES: usize = 14;
/// The title's build, rehydrate and copy calls.
const C_CALL_BUILDS: usize = 15;
const C_CALL_REHYDRATES: usize = 16;
const C_CALL_COPIES: usize = 17;
/// Copies in the compacting mode made as host compactions, and their bytes before
/// and after; such copies made as clones because the source was built without
/// ALLOW_COMPACTION, or because its compacted size was not read back yet; copies of a mode
/// other than clone and compact (made as clones).
const C_COMPACTED: usize = 18;
const C_COMPACTED_FROM: usize = 19;
const C_COMPACTED_TO: usize = 20;
const C_COMPACT_UNFLAGGED: usize = 21;
const C_COMPACT_UNREAD: usize = 22;
const C_COPY_OTHER_MODE: usize = 23;
/// The title's post-build asks for a compacted size, the ones given (copied into
/// its destination), the ones of a structure built without ALLOW_COMPACTION, the ones whose
/// destination has no copy the title reads back (none, the GPU's own memory, a buffer
/// object's upload); asks of another info type.
const C_POST_ASKED: usize = 24;
const C_POST_GIVEN: usize = 25;
const C_POST_UNFLAGGED: usize = 26;
const C_POST_NO_COPY: usize = 27;
const C_POST_OTHER_TYPE: usize = 28;
/// Compacted-size asks of a structure built with ALLOW_COMPACTION whose call's
/// post-build buffer could not be made.
const C_POST_NO_BUFFER: usize = 29;
/// Geometry transforms put in lists' upload memory at the title's call ([`place_transforms`]).
const C_TRANSFORMS: usize = 30;
/// The title's prebuilds answered with the host's sizes, of a bottom level and of a top level;
/// answered by the console library (no host ray tracing); given a stream description.
const C_PREBUILD_BOTTOM: usize = 31;
const C_PREBUILD_TOP: usize = 32;
const C_PREBUILD_CONSOLE: usize = 33;
const C_PREBUILD_STREAM: usize = 34;
/// Structures ended with the streamed memory their title address lies in ([`released`]), and
/// of them those that lay in no [`Slab`] (made by no rehydrate: none is expected there);
/// rehydrates at an address where a structure stands ([`rehydrated`]); instances of a top-level
/// build naming a structure ended with its memory (diagnostics builds, [`count_instances`]);
/// [`Slab`]s made and released.
const C_ENDED_WITH_MEMORY: usize = 35;
const C_ENDED_UNLEASED: usize = 36;
const C_REHYDRATE_OVER: usize = 37;
#[cfg(feature = "diagnostics")]
const C_NAMED_ENDED: usize = 38;
const C_SLABS_MADE: usize = 39;
const C_SLABS_RELEASED: usize = 40;
/// The title's structure memory ([`block`], [`freed`]): blocks made as host buffers,
/// released at the title's free, made by the title's own function (no buffer could be made);
/// builds and copies refused because the host's size is larger than the range the title gave
/// them, and because their address is in no range the title handed out of a block of ours;
/// frees of an address that is neither a range the arena handed out nor a block; buffers kept
/// aside for meeting streamed memory's range.
const C_BLOCKS_MADE: usize = 41;
const C_BLOCKS_RELEASED: usize = 42;
const C_BLOCKS_TITLE: usize = 43;
const C_LARGER: usize = 44;
const C_UNPLACED: usize = 45;
const C_FREED_NEITHER: usize = 46;
const C_ASIDE: usize = 47;
/// Builds refused for their scratch ([`title_scratch`]): the description names none, the
/// address is in no memory the card owns, the range is smaller than the host's need, the host
/// address is not on 256 bytes.
const C_SCRATCH_NONE: usize = 48;
const C_SCRATCH_NOT_OWNED: usize = 49;
const C_SCRATCH_SHORT: usize = 50;
const C_SCRATCH_UNALIGNED: usize = 51;
/// Updates of a structure whose update before left another compacted size than its full
/// build's ([`Structure::resized`]).
const C_UPDATE_RESIZED: usize = 52;
/// Builds with `ALLOW_COMPACTION`.
const C_POST_COMPACTABLE: usize = 53;
/// Updates given no compacted size: their structure is not compacted again and the title asks
/// none ([`takes_size`]).
const C_UPDATE_UNSIZED: usize = 54;
/// Refusals of a build by [`Refusal`], from here; then prebuilds answered 0, by [`Refusal`],
/// from [`C_PREBUILD_ZERO`].
const C_REFUSED: usize = 55;
/// Structure buffers made before streamed memory's range was reserved that meet it
/// ([`window_opened`]; a total, not a count since the last report).
static MET_AT_OPEN: AtomicU64 = AtomicU64::new(0);
const C_PREBUILD_ZERO: usize = C_REFUSED + Refusal::ALL.len();
static C: [AtomicU64; C_PREBUILD_ZERO + Refusal::ALL.len()] =
    [const { AtomicU64::new(0) }; C_PREBUILD_ZERO + Refusal::ALL.len()];

const DRIVING: [usize; 7] = [
    C_BUILDS,
    C_UPDATES,
    C_REHYDRATES,
    C_COMPACTED,
    C_SLABS_MADE,
    C_DECODED,
    C_COMPACT_UNFLAGGED,
];
static REPORTED: [AtomicU64; DRIVING.len()] = [const { AtomicU64::new(0) }; DRIVING.len()];
static REPORTING: Mutex<()> = Mutex::new(());

/// Lock-free cumulative RT compaction count for per-present flight-recorder deltas
/// (avoids acquiring `REPORTING` mutex on the present hot path).
#[inline]
pub(crate) fn compacted_count() -> u64 {
    C[DRIVING[3]].load(Ordering::Relaxed) + REPORTED[3].load(Ordering::Relaxed)
}

pub(crate) fn driving_counts() -> [u64; 9] {
    let [answered, missed, evicted] = opt::memo_counts();
    let reporting = REPORTING.lock().unwrap_or_else(|error| error.into_inner());
    let [builds, updates, rehydrates, compacted, slabs, decoded] = array::from_fn(|k| {
        C[DRIVING[k]].load(Ordering::Relaxed) + REPORTED[k].load(Ordering::Relaxed)
    });
    drop(reporting);
    [
        builds, updates, rehydrates, compacted, slabs, decoded, answered, missed, evicted,
    ]
}

/// Per program of the site table (`velo_shader::emit::sites::program`): its structure
/// views bound to a host top level, to the empty one, its dispatches dropped before the host
/// side was ready, and its dispatches bound with its walks.
const P_BOUND_HOST: usize = 0;
const P_BOUND_EMPTY: usize = 1;
const P_DROPPED: usize = 2;
const P_WALKS_BOUND: usize = 3;
static P: [[AtomicU64; 4]; PROGRAMS] = [const { [const { AtomicU64::new(0) }; 4] }; PROGRAMS];

/// The same counts (the first three) for each program outside the table whose structure
/// views its replacement declares (`shader_replace`, `<hash>.<stage>.views`), by hash, since
/// the last report.
#[cfg(feature = "diagnostics")]
static DECLARED: Mutex<Vec<(String, [u64; 3])>> = Mutex::new(Vec::new());

/// Counts `what` for the program with this hash (as logs name it): in [`P`] if it is in the
/// table, else (diagnostics builds) in [`DECLARED`]: a structure slot outside the table is
/// one a replacement declares.
fn count(digest: &str, subject: usize) {
    if let Some(k) = u64::from_str_radix(digest, 16)
        .ok()
        .and_then(sites::program)
    {
        P[k][subject].fetch_add(1, Ordering::Relaxed);
        return;
    }
    #[cfg(feature = "diagnostics")]
    if subject < 3 {
        let mut declared = DECLARED.lock().unwrap_or_else(|error| error.into_inner());
        match declared
            .iter_mut()
            .find(|this_declared| this_declared.0 == digest)
        {
            Some(this_declared) => this_declared.1[subject] += 1,
            None => {
                let mut n = [0; 3];
                n[subject] = 1;
                declared.push((digest.to_owned(), n));
            }
        }
    }
}
/// Bytes of the layer's own scratch (a rehydrate call's builds) of one call, the most.
static SCRATCH_MOST: AtomicU64 = AtomicU64::new(0);

/// Why a structure gets no host structure. Those [`header`] and [`describe`] find (a format, a
/// stride, procedural, the layout, a description that cannot be read) are of the description
/// alone, and the prebuild answers 0 for them; the others only a build's buffers show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    VertexFormat,
    IndexFormat,
    /// A stride that is not a multiple of the vertex format's component (the description), or
    /// a buffer's host address that is not on its element's size (the build).
    Alignment,
    /// A vertex, index or instance buffer with no host copy.
    NoCopy,
    Procedural,
    /// Descriptions through an array of pointers.
    Layout,
    /// A description that cannot be read.
    Unreadable,
    /// Vertex format 16 whose header (the 32 bytes before the vertex buffer) is not readable
    /// title memory.
    Header,
}

impl Refusal {
    const ALL: [Refusal; 8] = [
        Refusal::VertexFormat,
        Refusal::IndexFormat,
        Refusal::Alignment,
        Refusal::NoCopy,
        Refusal::Procedural,
        Refusal::Layout,
        Refusal::Unreadable,
        Refusal::Header,
    ];

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Refusal::VertexFormat => "vertex format",
            Refusal::IndexFormat => "index format",
            Refusal::Alignment => "alignment",
            Refusal::NoCopy => "no host copy",
            Refusal::Procedural => "procedural",
            Refusal::Layout => "array of pointers",
            Refusal::Unreadable => "unreadable",
            Refusal::Header => "format 16 header",
        }
    }

    fn index(self) -> usize {
        Refusal::ALL
            .iter()
            .position(|everything| *everything == self)
            .unwrap_or(0)
    }

    /// A build refused.
    fn count(self) {
        C[C_REFUSED + self.index()].fetch_add(1, Ordering::Relaxed);
    }

    /// A prebuild answered 0.
    fn zero(self) {
        C[C_PREBUILD_ZERO + self.index()].fetch_add(1, Ordering::Relaxed);
    }
}

// ---- the map ----

/// Cache key for one format-53 packed index buffer decoded for an `ALLOW_UPDATE` BLAS.
#[derive(Clone, Copy, PartialEq, Eq)]
struct DecodedIbKey {
    geom: usize,
    ib: u64,
    indices: u32,
    swap: bool,
    header: [u32; 2],
}

/// Decoded format-53 index buffers cached across `ALLOW_UPDATE` -> `PERFORM_UPDATE` builds.
struct CachedDecodedIbs {
    resource: ID3D12Resource,
    gpu: u64,
    entries: Vec<(DecodedIbKey, u64)>,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for CachedDecodedIbs {}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Sync for CachedDecodedIbs {}

fn decoded_ibs_match(entries: &[(DecodedIbKey, u64)], keys: &[DecodedIbKey]) -> bool {
    entries.len() == keys.len()
        && entries
            .iter()
            .zip(keys)
            .all(|((e, _), lookup_key)| e == lookup_key)
}

static NEXT_STRUCT_GEN: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_struct_gen() -> u64 {
    NEXT_STRUCT_GEN.fetch_add(1, Ordering::Relaxed)
}

/// The layer's record of a host structure, by its name in [`MAP`].
struct Structure {
    /// The buffer it lies in: the [`Block`] of the title's structure memory its name lies in, or
    /// its [`Slab`]'s ([`lease`](Structure::lease)).
    resource: ID3D12Resource,
    /// Its card address: its name for one the title allocates, its range's for a prebuilt one.
    gpu: u64,
    /// The host's size of it.
    size: u64,
    /// Its range of a [`Slab`]: a prebuilt structure's (made by a rehydrate). `None`: one the
    /// title allocates.
    lease: Option<Arc<Lease>>,
    /// One the title allocates in a reserved [`Block`]: the span of its bytes ([`placed`]), held
    /// by the record, the top levels built over it ([`Holds`]) and every list and heap slot that
    /// names it. `None` in a slab or a block made whole.
    span: Option<Arc<Span>>,
    top: bool,
    /// Built with `ALLOW_UPDATE`.
    updatable: bool,
    /// Host build flags (without `PERFORM_UPDATE`) used when this structure was built,
    /// checked before permitting an in-place `PERFORM_UPDATE`.
    build_flags: u32,
    /// Stable signature of the geometry/instance layout used when this structure was built,
    /// checked before permitting an in-place `PERFORM_UPDATE`.
    geom_sig: u64,
    /// A top level: the bottom levels alive when it was built (what its instances may name).
    holds: Option<Arc<Holds>>,
    /// Previous top-level `holds` kept alive while an in-place rebuild is recorded
    /// but has not finished on the GPU yet, cleared by [`SwapShown::drop`] or [`Remake::drop`].
    prev_holds: Option<Arc<Holds>>,
    /// Previous top-level `span` kept alive while an in-place rebuild is pending.
    prev_span: Option<Arc<Span>>,
    /// Monotonic generation of the build that last updated this record, matched
    /// by [`SwapShown::drop`] and [`Remake::drop`] before clearing `prev_holds`/`prev_span`.
    build_gen: u64,
    /// A bottom level's copy of its positions, a top level's instance
    /// array (none for a bottom level whose copy was refused, or with no triangles).
    range: Option<RangeOwner>,
    /// A top level: the copies of the bottom levels alive when it was built.
    ranges: Option<Arc<LiveRanges>>,
    /// Built with `ALLOW_COMPACTION` (a clone keeps the flag; a compacted structure is not
    /// compacted again).
    compactable: bool,
    /// True only when this entry was queued into `compact_candidates` for owned compaction,
    /// so `post.producer` will be populated on queue submission.
    own_compact_tracked: bool,
    /// Where the card writes the compacted size of the full build it stands on (a [`PostBuild`]
    /// and its qword), kept through its updates: the size the title is given (only a full build
    /// asks) and sizes a compaction copy's destination from.
    compacted: Option<(Arc<PostBuild>, u32)>,
    /// An updated structure: where the card writes its newest update's compacted size.
    updated: Option<(Arc<PostBuild>, u32)>,
    /// Decoded format-53 index buffers cached across `ALLOW_UPDATE` -> `PERFORM_UPDATE` builds.
    decoded_ibs: Option<Arc<CachedDecodedIbs>>,
    /// Unique monotonic generation assigned to every created/copied structure so two distinct
    /// RT copies (`record_id == 0`) can never alias during concurrent update/refusal checks.
    struct_gen: u64,
    /// Monotonic recording batch ID that installed this provisional entry (0 for copy-compact).
    record_id: u64,
    /// Shared submission flag for the recording that installed this entry (`true` once submitted,
    /// or `true` immediately for committed copy-compact entries). Independent recordings cannot
    /// select an entry as an in-place update/refit source while `false`.
    submitted: Arc<AtomicBool>,
}

/// Monotonic counter for [`Structure::build_gen`].
static BUILD_GEN: AtomicU64 = AtomicU64::new(1);

static NEXT_RECORD_ID: AtomicU64 = AtomicU64::new(1);

fn alloc_record_id() -> u64 {
    NEXT_RECORD_ID.fetch_add(1, Ordering::Relaxed).max(1)
}

fn committed_flag() -> Arc<AtomicBool> {
    static COMMITTED: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    COMMITTED
        .get_or_init(|| Arc::new(AtomicBool::new(true)))
        .clone()
}

fn is_update_source_ready(
    source_record_id: u64,
    source_submitted: bool,
    current_record_id: u64,
) -> bool {
    source_submitted || (current_record_id != 0 && source_record_id == current_record_id)
}

/// Attached to a recording's deferred host work; if the command list is reset, released, or
/// dropped without ever being submitted, cancels provisional `MAP`, `REFITS`, `SLOTS`, and
/// `HEAP_SLOTS.pending` entries still owned by this recording, restoring any previously committed
/// predecessor mapping and preserving newer owners.
struct UnsubmittedCancel {
    submitted: Arc<AtomicBool>,
    record_id: u64,
    dests: Vec<u64>,
    refit_dests: Vec<u64>,
    pending_tokens: Vec<(u64, u64)>,
    post_slots: Vec<(u64, usize)>,
    restore_committed: Mutex<HashMap<u64, (Structure, Option<Refit>, Option<ptlas::Slot>)>>,
}

impl UnsubmittedCancel {
    fn mark_submitted(&self) {
        self.submitted.store(true, Ordering::Release);
        let prevs = mem::take(
            &mut *self
                .restore_committed
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        if !prevs.is_empty() {
            crate::host::retire(prevs);
        }
    }
}

impl Drop for UnsubmittedCancel {
    fn drop(&mut self) {
        if self.submitted.load(Ordering::Acquire) {
            return;
        }
        let restore = mem::take(
            &mut *self
                .restore_committed
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        cancel_unsubmitted_recording(
            self.record_id,
            &self.dests,
            &self.refit_dests,
            &self.pending_tokens,
            &self.post_slots,
            restore,
        );
    }
}

fn cancel_unsubmitted_recording(
    record_id: u64,
    dests: &[u64],
    refit_dests: &[u64],
    pending_tokens: &[(u64, u64)],
    post_slots: &[(u64, usize)],
    mut restore_committed: HashMap<u64, (Structure, Option<Refit>, Option<ptlas::Slot>)>,
) {
    if !dests.is_empty() {
        let mut dropped = Vec::new();
        {
            let mut map_result = map();
            if let Some(this_map_result) = map_result.as_mut() {
                for &destination in dests {
                    if this_map_result
                        .get(&destination)
                        .is_some_and(|value| value.record_id == record_id)
                    {
                        if let Some((previous_s, previous_r, previous_p)) =
                            restore_committed.remove(&destination)
                        {
                            if let Some(discarded) = put(this_map_result, destination, previous_s) {
                                dropped.push(discarded);
                            }
                            if previous_r.is_some() {
                                refit_note(destination, previous_r);
                            }
                            if previous_p.is_some() {
                                ptlas::note(destination, previous_p);
                            }
                        } else if let Some(previous) = gone(this_map_result, destination) {
                            dropped.push(previous);
                        }
                    }
                }
            }
        }
        drop(dropped);
    }
    drop(restore_committed);
    if !refit_dests.is_empty() {
        let mut refits = REFITS.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(this_refits) = refits.as_mut() {
            for &destination in refit_dests {
                if this_refits
                    .get(&destination)
                    .is_some_and(|value| value.record_id == record_id)
                {
                    this_refits.remove(&destination);
                }
            }
        }
        ptlas::cancel_recording(record_id, refit_dests);
    }
    if !pending_tokens.is_empty() {
        let mut heap_slots_result = heap_slots();
        if let Some(this_heap_slots_result) = heap_slots_result.as_mut() {
            for &(destination, token) in pending_tokens {
                this_heap_slots_result.take_pending(destination, token);
            }
        }
    }
    if !post_slots.is_empty() {
        let mut slots = SLOTS.lock().unwrap_or_else(|error| error.into_inner());
        for &(destination, origin) in post_slots {
            if slots
                .get(&destination)
                .is_some_and(|(_, current)| *current == origin)
            {
                slots.remove(&destination);
            }
        }
    }
}

impl Structure {
    /// The qword of `slot` as the card wrote it; 0 until then (volatile: written behind the
    /// CPU's back).
    fn qword(slot: &(Arc<PostBuild>, u32)) -> u64 {
        // SAFETY: the mapping of a buffer of at least `slot + 1` qwords, alive while `post` is;
        // the card writes it whole.
        unsafe { ptr::read_volatile(slot.0.data.cast::<u64>().add(slot.1 as usize)) }
    }

    /// The size a compaction copy recorded now compacts it to, if the card has written it: not
    /// 0 and no more than the structure. The copy reads the structure as its newest update left
    /// it: that update's compacted size once the card has run the update, else its full
    /// build's. The title compacts two fills after the build and updates the structure every
    /// fill in between, so the copy is recorded before the card has run the last update; the
    /// build's size is written whenever the title has read it (its readback is that qword, put
    /// into title memory after the list that wrote it has run, [`size_copied`]). D3D12 keeps an
    /// update's bytes ("the memory requirement for the output acceleration structure is the
    /// same as in the input") and does not say an update keeps the compacted size; the title
    /// takes it to, sizing the copy's destination from the build's. An update's size, written,
    /// that is larger than that range refuses the copy, counted ([`placed`]); one the card
    /// writes after the copy's recording is not seen here, and the card's copy takes that size:
    /// whether updates change it at all is counted ([`Structure::resized`]).
    fn compacted_size(&self) -> Option<u64> {
        let map_result = [&self.updated, &self.compacted]
            .into_iter()
            .flatten()
            .map(Self::qword)
            .find(|&item| item != 0)?;
        (map_result <= self.size).then_some(map_result)
    }

    /// Its newest update's compacted size, written, is not its full build's.
    fn resized(&self) -> bool {
        let written = |slot: &Option<(Arc<PostBuild>, u32)>| {
            slot.as_ref().map(Self::qword).filter(|&item| item != 0)
        };
        matches!((written(&self.updated), written(&self.compacted)), (Some(update), Some(build)) if update != build)
    }
}

/// A layer buffer the host builds of one call write their compacted sizes into
/// (D3D12 post-build information), a qword a structure built with `ALLOW_COMPACTION`: mapped,
/// zero until the card has written it. Held by the structures whose sizes it has (read at a
/// compaction copy) and by the list that writes it.
struct PostBuild {
    resource: ID3D12Resource,
    data: *mut u8,
    /// Set after the signal behind the owned BLAS build commands succeeds.
    producer: OnceLock<QueueFence>,
    /// Submission that made these compacted-size qwords visible.
    compact_seen_at: AtomicU64,
}

// SAFETY: D3D12 objects are free-threaded; `data` is a persistent mapping only read.
unsafe impl Send for PostBuild {}
// SAFETY: as above.
unsafe impl Sync for PostBuild {}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Structure {}

/// The host structures by name, in address order: a card address in a [`Block`] for one the
/// title allocates, a title address of streamed memory for a prebuilt one (the two never meet:
/// [`structure_buffer`]). A range of streamed memory taken back finds the prebuilt structures
/// named in it ([`released`]); a block released, the structures in it ([`freed`]).
static MAP: RwLock<Option<BTreeMap<u64, Structure>>> = RwLock::new(None);

/// The last answer of each post-build slot of the title's staging buffer (its
/// address): the layer buffer holding the compacted size and where in its mapping. The title
/// numbers the slots from 0 in every build call, so at most its per-call limit of them exist.
static SLOTS: Mutex<BTreeMap<u64, (Arc<PostBuild>, usize)>> = Mutex::new(BTreeMap::new());

/// The title copies `len` bytes from `from` to `to` on `l` (its `CopyBufferRegion`). True if
/// `from` is a post-build slot the host answered ([`give_sizes`]): the title's copy of a
/// compacted size into the entry's readback buffer, which its CPU reads through `Map`
/// (`tex_readback_first_qword_q`). The host's size is stored at `to` when this list has run, in
/// place of the copy (the slot's bytes in title memory are not the answer when the copy is
/// recorded).
pub(crate) fn size_copied(
    host_list: &HostList,
    destination: usize,
    origin: usize,
    length: u64,
) -> bool {
    if length != 8 {
        return false;
    }
    let Some((post, location)) = SLOTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&(origin as u64))
        .cloned()
    else {
        return false;
    };
    host_list.defer_write(destination as *mut u8, Written::Mapped(location), 8);
    host_list.hold(Box::new(post));
    C[C_POST_GIVEN].fetch_add(1, Ordering::Relaxed);
    true
}

fn map() -> RwLockWriteGuard<'static, Option<BTreeMap<u64, Structure>>> {
    MAP.write().unwrap_or_else(|error| error.into_inner())
}

#[inline]
fn map_read() -> RwLockReadGuard<'static, Option<BTreeMap<u64, Structure>>> {
    MAP.read().unwrap_or_else(|error| error.into_inner())
}

/// Changes of what a top level's instance pass reads of the bottom levels in [`MAP`] (their
/// name, card address, buffer and copy), counted under the map's lock: [`live`] makes its
/// table again only after one.
static BOTTOMS: AtomicU64 = AtomicU64::new(1);
/// Removals from the table that may leave cache references behind.
static ENDED_BOTTOMS: AtomicU64 = AtomicU64::new(0);

/// What the instance pass reads of a bottom level, with the chunks of its span (what a top
/// level built over it holds of its memory); `None` for a top level.
#[allow(clippy::type_complexity)]
fn bottom(structure: &Structure) -> Option<(u64, usize, usize, Option<(u64, u32, u32)>)> {
    use windows::core::Interface;
    (!structure.top).then(|| {
        (
            structure.gpu,
            structure.resource.as_raw() as usize,
            structure
                .range
                .as_ref()
                .map_or(0, |this_range| this_range.as_ptr() as usize),
            structure.span.as_ref().map(|this_span| this_span.chunks()),
        )
    })
}

/// Maps `s` at `at`.
fn put(
    b_tree_map: &mut BTreeMap<u64, Structure>,
    location: u64,
    structure: Structure,
) -> Option<Structure> {
    let updated = bottom(&structure);
    #[cfg(feature = "diagnostics")]
    with(&ENDED, |e| e.remove(&location));
    let previous = b_tree_map.insert(location, structure);
    if updated != previous.as_ref().and_then(bottom) {
        mark_bottom_dirty(location);
        BOTTOMS.fetch_add(1, Ordering::Release);
    }
    refit_note(location, None);
    ptlas::note(location, None);
    previous
}

/// Takes the structure mapped at `at` out.
fn gone(b_tree_map: &mut BTreeMap<u64, Structure>, location: u64) -> Option<Structure> {
    refit_note(location, None);
    ptlas::note(location, None);
    let previous = b_tree_map.remove(&location);
    if previous
        .as_ref()
        .is_some_and(|this_previous| !this_previous.top)
    {
        mark_bottom_dirty(location);
        BOTTOMS.fetch_add(1, Ordering::Release);
        ENDED_BOTTOMS.fetch_add(1, Ordering::Release);
    }
    previous
}

/// 4 MiB address buckets for incremental `Live` BLAS table assembly (`VELO_RT_LIVE_CHUNKED`).
const LIVE_CHUNK_SHIFT: u32 = 22;

struct DirtyBuckets {
    full_rebuild: bool,
    buckets: Option<FastSet<u64>>,
}

static DIRTY_BUCKETS: Mutex<DirtyBuckets> = Mutex::new(DirtyBuckets {
    full_rebuild: true,
    buckets: None,
});

#[inline]
fn mark_bottom_dirty(location: u64) {
    if !perf_flags::rt_live_chunked() {
        return;
    }
    let mut dirty_buckets = DIRTY_BUCKETS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !dirty_buckets.full_rebuild {
        dirty_buckets
            .buckets
            .get_or_insert_with(Default::default)
            .insert(location >> LIVE_CHUNK_SHIFT);
    }
}

struct ChunkHolds {
    #[allow(dead_code)]
    buffers: Vec<ID3D12Resource>,
    #[allow(dead_code)]
    leases: Vec<Arc<Lease>>,
    #[allow(dead_code)]
    spans: Vec<Arc<Span>>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for ChunkHolds {}
// SAFETY: as above.
unsafe impl Sync for ChunkHolds {}

struct LiveChunk {
    table: Vec<u64>,
    offsets: Vec<u32>,
    holds: Arc<ChunkHolds>,
    ranges: Option<Arc<Vec<Arc<Range>>>>,
}

static LIVE_CHUNKS: Mutex<BTreeMap<u64, Arc<LiveChunk>>> = Mutex::new(BTreeMap::new());

pub(super) enum LiveRanges {
    Flat(#[allow(dead_code)] Vec<Arc<Range>>),
    Chunked(#[allow(dead_code)] Vec<Arc<Vec<Arc<Range>>>>),
}

fn build_live_chunk<'a>(
    items: impl Iterator<Item = (&'a u64, &'a Structure)>,
) -> Option<Arc<LiveChunk>> {
    let mut table: Vec<u64> = Vec::new();
    let mut offsets: Vec<u32> = Vec::new();
    let mut seen_pointers: Vec<usize> = Vec::new();
    let mut buffers: Vec<ID3D12Resource> = Vec::new();
    let mut leases: Vec<Arc<Lease>> = Vec::new();
    let mut spans: Vec<Arc<Span>> = Vec::new();
    let mut ranges: Vec<Arc<Range>> = Vec::new();
    for (&name, r) in items {
        if r.top {
            continue;
        }
        table.push(name);
        table.push(r.gpu);
        offsets.push(r.range.as_ref().map_or(NONE, |x| x.at as u32));
        if let Some(x) = &r.range {
            ranges.push(x.arc());
        }
        if let Some(x) = &r.lease {
            leases.push(x.clone());
        }
        if let Some(x) = &r.span {
            spans.push(x.clone());
        }
        let raw_value = r.resource.as_raw() as usize;
        if !seen_pointers.contains(&raw_value) {
            seen_pointers.push(raw_value);
            buffers.push(r.resource.clone());
        }
    }
    if offsets.is_empty() {
        return None;
    }
    let ranges = (!ranges.is_empty()).then(|| Arc::new(ranges));
    Some(Arc::new(LiveChunk {
        table,
        offsets,
        holds: Arc::new(ChunkHolds {
            buffers,
            leases,
            spans,
        }),
        ranges,
    }))
}

fn upload_live_chunks(
    chunks: &BTreeMap<u64, Arc<LiveChunk>>,
    total_entries: usize,
) -> Option<(Arc<LiveBuffer>, u64)> {
    if !perf_flags::rt_live_cache() {
        return None;
    }
    let (offsets_at, need) = live_upload_layout(total_entries * 2, total_entries);
    let maximum_cap = need.saturating_mul(4).max(256 << 10);
    let reused = {
        let mut spares = LIVE_SPARES
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let index = spares
            .iter()
            .enumerate()
            .filter(|(_, spare)| spare.cap >= need && spare.cap <= maximum_cap)
            .min_by_key(|(_, spare)| spare.cap)
            .map(|(i, _)| i);
        index.map(|this_index| spares.swap_remove(this_index))
    };
    let SpareLiveBuffer {
        resource,
        gpu,
        data: payload,
        cap: limit,
    } = match reused {
        Some(this_reused) => this_reused,
        None => {
            let host = host()?;
            let limit = need.next_power_of_two().max(64 << 10);
            let (resource, payload) = host
                .card_mapped_buffer(crate::hostmem::Pool::RayTracing, limit)
                .or_else(|| host.upload_buffer(crate::hostmem::Pool::RayTracing, limit))?;
            crate::host::name(&resource, || {
                "host ray tracing: live bottom-level table".into()
            });
            // SAFETY: live D3D12 buffer owned here.
            let gpu = unsafe { resource.GetGPUVirtualAddress() };
            SpareLiveBuffer {
                resource,
                gpu,
                data: payload,
                cap: limit,
            }
        }
    };
    // SAFETY: `data` maps `cap >= need` bytes of uniquely owned upload/GPU_UPLOAD memory.
    unsafe {
        if total_entries == 0 {
            ptr::write_bytes(payload, 0, 16);
            ptr::write_bytes(payload.add(offsets_at as usize), 0, 16);
        } else {
            let mut t_target = payload.cast::<u64>();
            let mut o_target = payload.add(offsets_at as usize).cast::<u32>();
            for chunk in chunks.values() {
                if !chunk.table.is_empty() {
                    ptr::copy_nonoverlapping(chunk.table.as_ptr(), t_target, chunk.table.len());
                    t_target = t_target.add(chunk.table.len());
                }
                if !chunk.offsets.is_empty() {
                    ptr::copy_nonoverlapping(chunk.offsets.as_ptr(), o_target, chunk.offsets.len());
                    o_target = o_target.add(chunk.offsets.len());
                }
            }
        }
    }
    Some((
        Arc::new(LiveBuffer {
            resource: Some(resource),
            gpu,
            data: payload,
            cap: limit,
        }),
        offsets_at,
    ))
}

fn live_chunked() -> Arc<Live> {
    let mut retained = LIVE.write().unwrap_or_else(|error| error.into_inner());
    let (location, entries, table, offsets, upload, chunk_holds, chunk_ranges) = {
        let map_read_result = map_read();
        let location = BOTTOMS.load(Ordering::Acquire);
        if let Some((made_at, alive)) = retained.as_ref()
            && *made_at == location
        {
            return alive.clone();
        }
        let (full, is_dirty) = {
            let mut dirty_buckets = DIRTY_BUCKETS
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let full = dirty_buckets.full_rebuild;
            dirty_buckets.full_rebuild = false;
            let is_dirty = dirty_buckets.buckets.take();
            (full, is_dirty)
        };
        let mut chunks = LIVE_CHUNKS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if full {
            chunks.clear();
            if let Some(this_map_read_result) = map_read_result.as_ref() {
                let mut current_bucket: Option<u64> = None;
                let mut batch: Vec<(&u64, &Structure)> = Vec::new();
                for (name, s) in this_map_read_result.iter() {
                    if s.top {
                        continue;
                    }
                    let b = *name >> LIVE_CHUNK_SHIFT;
                    if current_bucket != Some(b) {
                        if let Some(previous_b) = current_bucket
                            && let Some(live_chunk) = build_live_chunk(batch.drain(..))
                        {
                            chunks.insert(previous_b, live_chunk);
                        }
                        current_bucket = Some(b);
                    }
                    batch.push((name, s));
                }
                if let Some(previous_b) = current_bucket
                    && let Some(live_chunk) = build_live_chunk(batch.drain(..))
                {
                    chunks.insert(previous_b, live_chunk);
                }
            }
        } else if let Some(is_dirty) = is_dirty {
            if let Some(this_map_read_result) = map_read_result.as_ref() {
                for item in is_dirty {
                    let low = item << LIVE_CHUNK_SHIFT;
                    let rebuilt = match item
                        .checked_add(1)
                        .and_then(|nb| nb.checked_mul(1u64 << LIVE_CHUNK_SHIFT))
                    {
                        Some(high) => build_live_chunk(this_map_read_result.range(low..high)),
                        None => build_live_chunk(this_map_read_result.range(low..)),
                    };
                    match rebuilt {
                        Some(this_rebuilt) => {
                            chunks.insert(item, this_rebuilt);
                        }
                        None => {
                            chunks.remove(&item);
                        }
                    }
                }
            } else {
                chunks.clear();
            }
        }
        let total_entries: usize = chunks.values().map(|chunk| chunk.offsets.len()).sum();
        let upload = upload_live_chunks(&chunks, total_entries);
        let need_cpu_vecs = upload.is_none() || cfg!(feature = "diagnostics");
        let (table, offsets) = if need_cpu_vecs {
            let mut with_capacity_result = Vec::with_capacity(total_entries * 2);
            let mut result = Vec::with_capacity(total_entries);
            for chunk in chunks.values() {
                with_capacity_result.extend_from_slice(&chunk.table);
                result.extend_from_slice(&chunk.offsets);
            }
            (with_capacity_result, result)
        } else {
            (Vec::new(), Vec::new())
        };
        let mut chunk_holds = Vec::with_capacity(chunks.len());
        let mut chunk_ranges = Vec::with_capacity(chunks.len());
        for chunk in chunks.values() {
            chunk_holds.push(chunk.holds.clone());
            if let Some(this_ranges) = &chunk.ranges {
                chunk_ranges.push(this_ranges.clone());
            }
        }
        (
            location,
            total_entries as u32,
            table,
            offsets,
            upload,
            chunk_holds,
            chunk_ranges,
        )
    };
    let alive = Arc::new(Live {
        table,
        offsets,
        entries,
        upload,
        holds: Arc::new(Holds {
            buffers: Vec::new(),
            leases: Vec::new(),
            spans: Vec::new(),
            chunk_holds,
        }),
        ranges: Arc::new(LiveRanges::Chunked(chunk_ranges)),
    });
    TABLES.fetch_add(1, Ordering::Relaxed);
    let previous = retained.replace((location, alive.clone()));
    drop(retained);
    drop(previous);
    alive
}

/// Appends bottom-level entries and their optional holds. The table and offsets have one
/// item per bottom level; the hold lists and ranges contain only present values.
#[cfg_attr(not(test), allow(dead_code))]
fn live_parts<'a, I, B, L, S, R>(
    items: I,
    total: usize,
    buffer_key: impl Fn(&B) -> usize,
) -> (Vec<u64>, Vec<u32>, Vec<B>, Vec<L>, Vec<S>, Vec<R>)
where
    I: IntoIterator<
        Item = (
            bool,
            u64,
            u64,
            u32,
            &'a B,
            Option<&'a L>,
            Option<&'a S>,
            Option<&'a R>,
        ),
    >,
    B: Clone + 'a,
    L: Clone + 'a,
    S: Clone + 'a,
    R: Clone + 'a,
{
    let mut table = Vec::with_capacity(total * 2);
    let mut offsets = Vec::with_capacity(total);
    let mut buffers = Vec::new();
    let mut held_buffers = FastSet::with_capacity_and_hasher(total, Default::default());
    let mut leases = Vec::with_capacity(total);
    let mut spans = Vec::with_capacity(total);
    let mut ranges = Vec::with_capacity(total);
    for (top, address, gpu, displacement, buffer, lease, span, range) in items {
        if top {
            continue;
        }
        table.extend_from_slice(&[address, gpu]);
        offsets.push(displacement);
        // Hold a buffer shared by several BLASes (a slab, or the arena's block) once,
        // without AddRef/Release for each BLAS in it.
        if held_buffers.insert(buffer_key(buffer)) {
            buffers.push(buffer.clone());
        }
        if let Some(lease) = lease {
            leases.push(lease.clone());
        }
        if let Some(span) = span {
            spans.push(span.clone());
        }
        if let Some(range) = range {
            ranges.push(range.clone());
        }
    }
    (table, offsets, buffers, leases, spans, ranges)
}

/// Reusable mapped GPU buffer (`GPU_UPLOAD` VRAM when supported, else upload heap) holding a
/// packed `(table, offsets)` snapshot for [`Live`] (Wave 15G-57). Returned to [`LIVE_SPARES`]
/// when the last holder drops it.
pub(super) struct LiveBuffer {
    resource: Option<ID3D12Resource>,
    gpu: u64,
    data: *mut u8,
    cap: u64,
}
// SAFETY: D3D12 objects are free-threaded; `data` is written only while uniquely owned before sharing.
unsafe impl Send for LiveBuffer {}
// SAFETY: as above.
unsafe impl Sync for LiveBuffer {}

struct SpareLiveBuffer {
    resource: ID3D12Resource,
    gpu: u64,
    data: *mut u8,
    cap: u64,
}
// SAFETY: D3D12 objects are free-threaded; spare buffers are idle (no GPU list holds them).
unsafe impl Send for SpareLiveBuffer {}

const LIVE_SPARES_MAX: usize = 8;
static LIVE_SPARES: Mutex<Vec<SpareLiveBuffer>> = Mutex::new(Vec::new());

impl Drop for LiveBuffer {
    fn drop(&mut self) {
        let Some(resource) = self.resource.take() else {
            return;
        };
        let excess = {
            let mut spares = LIVE_SPARES
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if spares.len() < LIVE_SPARES_MAX {
                spares.push(SpareLiveBuffer {
                    resource,
                    gpu: self.gpu,
                    data: self.data,
                    cap: self.cap,
                });
                None
            } else {
                Some(resource)
            }
        };
        drop(excess);
    }
}

/// Packed layout of `table` (`u64` pairs) followed by `offsets` (`u32`) in one GPU buffer:
/// returns `(offsets_byte_offset, total_bytes)`, both 256-byte aligned and at least 16 bytes per section.
fn live_upload_layout(table_length: usize, offsets_length: usize) -> (u64, u64) {
    let table_bytes = (table_length as u64 * 8).max(16).next_multiple_of(256);
    let offsets_bytes = (offsets_length as u64 * 4).max(16);
    let total = (table_bytes + offsets_bytes).next_multiple_of(256);
    (table_bytes, total)
}

/// Uploads `table` and `offsets` once into a cached [`LiveBuffer`] (`GPU_UPLOAD` VRAM when
/// supported, else upload heap) so consecutive TLAS builds while [`BOTTOMS`] is unchanged reuse
/// the exact same GPU virtual addresses without per-list scratch copies.
pub(super) fn upload_live(table: &[u64], offsets: &[u32]) -> Option<(Arc<LiveBuffer>, u64)> {
    if !perf_flags::rt_live_cache() {
        return None;
    }
    let (offsets_at, need) = live_upload_layout(table.len(), offsets.len());
    let maximum_cap = need.saturating_mul(4).max(256 << 10);
    let reused = {
        let mut spares = LIVE_SPARES
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let index = spares
            .iter()
            .enumerate()
            .filter(|(_, spare)| spare.cap >= need && spare.cap <= maximum_cap)
            .min_by_key(|(_, spare)| spare.cap)
            .map(|(i, _)| i);
        index.map(|this_index| spares.swap_remove(this_index))
    };
    let SpareLiveBuffer {
        resource,
        gpu,
        data: payload,
        cap: limit,
    } = match reused {
        Some(this_reused) => this_reused,
        None => {
            let host = host()?;
            let limit = need.next_power_of_two().max(64 << 10);
            let (resource, payload) = host
                .card_mapped_buffer(crate::hostmem::Pool::RayTracing, limit)
                .or_else(|| host.upload_buffer(crate::hostmem::Pool::RayTracing, limit))?;
            crate::host::name(&resource, || {
                "host ray tracing: live bottom-level table".into()
            });
            // SAFETY: live D3D12 buffer owned here.
            let gpu = unsafe { resource.GetGPUVirtualAddress() };
            SpareLiveBuffer {
                resource,
                gpu,
                data: payload,
                cap: limit,
            }
        }
    };
    // SAFETY: `data` maps `cap >= need` bytes of uniquely owned upload/GPU_UPLOAD memory.
    unsafe {
        if table.is_empty() {
            ptr::write_bytes(payload, 0, 16);
        } else {
            ptr::copy_nonoverlapping(table.as_ptr().cast::<u8>(), payload, table.len() * 8);
        }
        let offsets_target = payload.add(offsets_at as usize);
        if offsets.is_empty() {
            ptr::write_bytes(offsets_target, 0, 16);
        } else {
            ptr::copy_nonoverlapping(
                offsets.as_ptr().cast::<u8>(),
                offsets_target,
                offsets.len() * 4,
            );
        }
    }
    Some((
        Arc::new(LiveBuffer {
            resource: Some(resource),
            gpu,
            data: payload,
            cap: limit,
        }),
        offsets_at,
    ))
}

/// The bottom levels alive, as a top level's instance pass reads them: the table of (name,
/// card address) in the order of the names (the two equal for a structure the title
/// allocates; the pass puts a prebuilt one's card address in place of its title address),
/// beside each entry the pool offset of its copy, what a top level built from the table
/// holds ([`Holds`]), and the copies' ranges.
struct Live {
    table: Vec<u64>,
    offsets: Vec<u32>,
    entries: u32,
    upload: Option<(Arc<LiveBuffer>, u64)>,
    holds: Arc<Holds>,
    ranges: Arc<LiveRanges>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Live {}
// SAFETY: as above.
unsafe impl Sync for Live {}

/// [`Live`]s made, for the report.
static TABLES: AtomicU64 = AtomicU64::new(0);

/// The last [`Live`] made and the count of [`BOTTOMS`] it was made at.
static LIVE: RwLock<Option<(u64, Arc<Live>)>> = RwLock::new(None);

/// Remove cache ownership after a bottom level ends even if there is no
/// next TLAS build. Lists and live TLASes retain their own snapshots.
pub(crate) fn prune_obsolete_live() {
    static PRUNED: AtomicU64 = AtomicU64::new(0);
    if ENDED_BOTTOMS.load(Ordering::Acquire) == PRUNED.load(Ordering::Relaxed) {
        return;
    }
    let (previous, chunks) = {
        let mut alive = LIVE.write().unwrap_or_else(|error| error.into_inner());
        let _map = map_read();
        let ended = ENDED_BOTTOMS.load(Ordering::Acquire);
        let current = BOTTOMS.load(Ordering::Acquire);
        let previous = if alive
            .as_ref()
            .is_some_and(|(version, _)| *version != current)
        {
            alive.take()
        } else {
            None
        };
        let is_dirty = DIRTY_BUCKETS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut chunks = LIVE_CHUNKS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let obsolete = remove_obsolete_live_chunks(&mut chunks, &is_dirty);
        // Keep the dirty set for the next assembly, which repopulates any
        // removed bucket that still has live entries.
        PRUNED.store(ended, Ordering::Relaxed);
        (previous, obsolete)
    };
    if previous.is_some() || !chunks.is_empty() {
        crate::host::retire_release(0, (previous, chunks));
    }
}

fn remove_obsolete_live_chunks(
    chunks: &mut BTreeMap<u64, Arc<LiveChunk>>,
    is_dirty: &DirtyBuckets,
) -> Vec<Arc<LiveChunk>> {
    if is_dirty.full_rebuild {
        mem::take(chunks).into_values().collect()
    } else {
        is_dirty
            .buckets
            .iter()
            .flatten()
            .filter_map(|bucket| chunks.remove(bucket))
            .collect()
    }
}

/// The bottom levels alive now ([`Live`]): the one made last while no bottom level changed
/// since, else made here (the map is locked for the reading of its entries only).
fn live() -> Arc<Live> {
    let current = BOTTOMS.load(Ordering::Acquire);
    if let Some((made_at, alive)) = LIVE
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        && *made_at == current
    {
        return alive.clone();
    }
    if perf_flags::rt_live_chunked() {
        return live_chunked();
    }
    if let Some(alive) = opt::live_lean() {
        return alive;
    }
    let mut retained = LIVE.write().unwrap_or_else(|error| error.into_inner());
    let (location, table, offsets, mut buffers, leases, spans, ranges) = {
        let map_read_result = map_read();
        let location = BOTTOMS.load(Ordering::Acquire);
        if let Some((made_at, alive)) = retained.as_ref()
            && *made_at == location
        {
            return alive.clone();
        }
        // Single pass directly into output vectors, deduplicating slab
        // ID3D12Resources by raw COM pointer BEFORE cloning (avoids thousands
        // of redundant COM AddRef/Release bounces per BLAS update).
        let limit = map_read_result.as_ref().map_or(0, BTreeMap::len);
        let mut table: Vec<u64> = Vec::with_capacity(limit * 2);
        let mut offsets: Vec<u32> = Vec::with_capacity(limit);
        let mut seen_buffers: FastSet<usize> = FastSet::default();
        let mut buffers: Vec<ID3D12Resource> = Vec::with_capacity(32);
        let mut leases: Vec<Arc<Lease>> = Vec::with_capacity(limit);
        let mut spans: Vec<Arc<Span>> = Vec::with_capacity(limit);
        let mut ranges: Vec<Arc<Range>> = Vec::with_capacity(limit);
        if let Some(this_map_read_result) = map_read_result.as_ref() {
            for (&address, s) in this_map_read_result.iter().filter(|(_, s)| !s.top) {
                table.push(address);
                table.push(s.gpu);
                offsets.push(
                    s.range
                        .as_ref()
                        .map_or(NONE, |this_range| this_range.at as u32),
                );
                if seen_buffers.insert(s.resource.as_raw() as usize) {
                    buffers.push(s.resource.clone());
                }
                if let Some(lease) = &s.lease {
                    leases.push(lease.clone());
                }
                if let Some(span) = &s.span {
                    spans.push(span.clone());
                }
                if let Some(range) = &s.range {
                    ranges.push(range.arc());
                }
            }
        }
        (location, table, offsets, buffers, leases, spans, ranges)
    };
    buffers.sort_unstable_by_key(|buffer| buffer.as_raw() as usize);
    let entries = (table.len() / 2) as u32;
    let upload = upload_live(&table, &offsets);
    let alive = Arc::new(Live {
        table,
        offsets,
        entries,
        upload,
        ranges: Arc::new(LiveRanges::Flat(ranges)),
        holds: Arc::new(Holds {
            buffers,
            leases,
            spans,
            chunk_holds: Vec::new(),
        }),
    });
    TABLES.fetch_add(1, Ordering::Relaxed);
    let previous = retained.replace((location, alive.clone()));
    drop(retained);
    drop(previous);
    alive
}

/// What a top level holds of the bottom levels alive when it was built ([`Live`]): the buffers
/// they lie in, each once (the arena's [`Block`], the [`Slab`]s), the prebuilt ones'
/// ranges ([`Lease`]) and the spans of the others' bytes in a reserved block ([`Span`]), so
/// that no buffer a top level's instances may name is released, no slab range is another
/// structure's, and no chunk of a bottom level's memory is unmapped, while the top level stands
/// or a list that built or used it is not reset (a top-level build may read its bottom levels).
/// (A range of the arena is the title's to hand out again, by its own order.)
struct Holds {
    #[allow(dead_code)]
    buffers: Vec<ID3D12Resource>,
    #[allow(dead_code)]
    leases: Vec<Arc<Lease>>,
    #[allow(dead_code)]
    spans: Vec<Arc<Span>>,
    #[allow(dead_code)]
    chunk_holds: Vec<Arc<ChunkHolds>>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Holds {}
// SAFETY: as above.
unsafe impl Sync for Holds {}

/// What a top level holds, held by a list as one thing.
struct Held(#[allow(dead_code)] Arc<Holds>);
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Held {}

/// `list` keeps what a top level holds until it is reset: the set once, whatever its
/// length.
fn keep_holds(host_list: &HostList, holds: &Arc<Holds>) {
    if host_list.first(Arc::as_ptr(holds) as usize) {
        host_list.hold(Box::new(Held(holds.clone())));
    }
}

/// `list` keeps the span of a structure's bytes (if it has one) until it is reset: once.
fn keep_span(host_list: &HostList, span: &Option<Arc<Span>>) {
    if let Some(span) = span
        && host_list.first(Arc::as_ptr(span) as usize)
    {
        host_list.hold(Box::new(span.clone()));
    }
}

/// The record at `at` ends, as the title gives the memory there back (counted: a structure
/// was there, or none was).
fn end_at(location: u64) {
    let missing = map().as_mut().and_then(|value| gone(value, location));
    C[if missing.is_some() {
        C_FREED
    } else {
        C_FREED_OTHER
    }]
    .fetch_add(1, Ordering::Relaxed);
    ended(location, missing);
}

/// The structure at `at`, taken out of the map, ends: the heap slots that show it stop, and the
/// diagnostics' records of it. Dropped here, with no lock of this module held: its buffer, and
/// its range of a [`Slab`], live on while a top level or a list holds them.
fn ended(location: u64, missing: Option<Structure>) {
    // The heap slots that show it keep it until the title writes them again.
    // Cancel any outstanding deferred `Remake` publications for `at` without retaining dead keys.
    let previous = heap_slots().as_mut().and_then(|value| {
        value.cancel_pending(location);
        value.built.remove(&location)
    });
    #[cfg(feature = "diagnostics")]
    {
        with(&MADE, |m| m.remove(&location));
        with(&TOPS, |m| m.remove(&location));
    }
    if previous.is_some() || missing.is_some() {
        crate::host::retire((previous, missing));
    }
}

/// The streaming allocator takes back `[at, at + len)` of its arena (`crate::pager`, a block or
/// a small page's slots, beside `crate::pieces::released`): the structures named in it end, as
/// [`freed`] ends one. On the console a prebuilt structure is bytes of its resource's memory
/// and goes with it; the title frees none. A structure the title
/// allocates is named by a card address, which never lies in streamed memory's range
/// ([`structure_buffer`]), so only prebuilt ones are found here (any other is counted).
///
/// Called under the title's pager lock and the allocator's, from a title thread: this module's
/// locks are taken one at a time here ([`MAP`], then [`HEAP_SLOTS`], the diagnostics' maps, and
/// [`SLABS_STAGING`] and the positions' pool as the structures drop), and no lock of this module is held
/// where the pager's are taken.
pub(crate) fn released(location: usize, length: usize) {
    if made().is_none() || length == 0 {
        return;
    }
    let (origin, destination) = (location as u64, location as u64 + length as u64);
    let ended_here: Vec<(u64, Structure)> = {
        let mut map_result = map();
        let Some(this_map_result) = map_result.as_mut() else {
            return;
        };
        let names: Vec<u64> = this_map_result
            .range(origin..destination)
            .map(|(&a, _)| a)
            .collect();
        names
            .into_iter()
            .filter_map(|this_name| gone(this_map_result, this_name).map(|item| (this_name, item)))
            .collect()
    };
    for (name, s) in ended_here {
        C[C_ENDED_WITH_MEMORY].fetch_add(1, Ordering::Relaxed);
        if s.lease.is_none() {
            C[C_ENDED_UNLEASED].fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        with(&ENDED, |e| e.insert(name, ()));
        ended(name, Some(s));
    }
}

#[cold]
#[inline(never)]
fn warn_dropped_before_ready() {
    static DONE: AtomicBool = AtomicBool::new(false);
    static ONCE: Once = Once::new();
    if !DONE.load(Ordering::Relaxed) {
        ONCE.call_once(|| {
            tracing::warn!(
                "host ray tracing: a program translated with ray queries is dispatched before the host side is ready \
                 (no builder call yet, the builder not hooked, or the tier refused): its dispatches are dropped until it is"
            );
        });
        DONE.store(true, Ordering::Relaxed);
    }
}

/// The host GPU address of the top level a structure view names, for a translated query
/// (`draw.rs`): the host structure mapped at `title`, else our empty one; kept alive with
/// what it holds until `list` is reset. `None` before [`Ready`] is made, and on AMD/Intel
/// while the named top level is not built ([`drops_unbuilt`]): the dispatch is dropped.
/// Counted for the program `hash` (as logs name it), whose structure view `view`
/// (its slot: `sites::view_slot` for a program of the table, the `k` a replacement's
/// declaration gives otherwise) this is.
///
/// Beside it, from the same look-up, the address of that top level's instance array
/// ([`SLOT_INSTANCES`]): for the empty top level, or one with no instances, the pool's start
/// (a top level with no instances has no hit, so it is not read).
pub(crate) fn structure(
    host_list: &HostList,
    title: Option<u64>,
    digest: &str,
    resource_view: u32,
) -> Option<(u64, u64)> {
    #[cfg(feature = "diagnostics")]
    if let (Some(t), Some(k)) = (
        title,
        u64::from_str_radix(digest, 16)
            .ok()
            .and_then(sites::program),
    ) {
        with(&BOUND_TOPS, |m| m.insert((k, resource_view), t));
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = resource_view;
    let prepared = made();
    let Some(prepared) = prepared else {
        count(digest, P_DROPPED);
        warn_dropped_before_ready();
        return None;
    };
    let pool = prepared.copies.gpu;
    if let Some(title) = title
        && let Some(s) = map_read()
            .as_ref()
            .and_then(|value| value.get(&title))
            .filter(|item| item.top)
    {
        host_list.note_rt_read();
        host_list.keep(&s.resource);
        keep_span(host_list, &s.span);
        keep_span(host_list, &s.prev_span);
        if let Some(holds) = &s.holds {
            keep_holds(host_list, holds);
        }
        if let Some(previous) = &s.prev_holds {
            keep_holds(host_list, previous);
        }
        if let Some(this_ranges) = &s.ranges {
            host_list.hold(Box::new(this_ranges.clone()));
        }
        let array = match &s.range {
            Some(this_range) => {
                host_list.hold(Box::new(this_range.arc()));
                pool + this_range.at
            }
            None => pool,
        };
        count(digest, P_BOUND_HOST);
        return Some((s.gpu, array));
    }
    if resolve_structure_action(false, title, drops_unbuilt()) == StructureAction::DropUnbuilt {
        count(digest, P_DROPPED);
        return None;
    }
    host_list.note_rt_read();
    host_list.keep(&prepared.empty);
    count(digest, P_BOUND_EMPTY);
    Some((prepared.empty_gpu, pool))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StructureAction {
    BindHost,
    DropUnbuilt,
    BindEmpty,
}

/// Whether a view names a top level (asked once none was found built there), not none.
fn names_unbuilt(title: Option<u64>) -> bool {
    title.is_some_and(|location| location != 0)
}

fn resolve_structure_action(
    has_built_tlas: bool,
    title: Option<u64>,
    drop_unbuilt: bool,
) -> StructureAction {
    if has_built_tlas {
        StructureAction::BindHost
    } else if names_unbuilt(title) && drop_unbuilt {
        StructureAction::DropUnbuilt
    } else {
        StructureAction::BindEmpty
    }
}

fn drops_unbuilt_default_for_vendor(vendor: Option<u32>) -> bool {
    matches!(vendor, Some(AMD_VENDOR_ID | INTEL_VENDOR_ID))
}

fn drops_unbuilt_for(contents: Option<&str>, vendor: Option<u32>) -> bool {
    switch_or(contents, drops_unbuilt_default_for_vendor(vendor))
}

/// Whether a program bound to a top level that is not built yet is dropped instead of
/// running over the empty one: auto-enabled on AMD (`0x1002`) and Intel (`0x8086`),
/// where pre-TLAS world-entry dispatches hang or remove the device; off by default
/// on NVIDIA (`0x10de`). `VELO_RT_DROP_UNBUILT=0/1` overrides.
fn drops_unbuilt() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&enabled) = ON.get() {
        return enabled;
    }
    let raw_value = env::var("VELO_RT_DROP_UNBUILT").ok();
    if let Some(explicit) = parse_switch_word(raw_value.as_deref()) {
        return *ON.get_or_init(|| {
            tracing::info!(
                on = explicit,
                override_env = true,
                "host ray tracing: programs wait for their top level (VELO_RT_DROP_UNBUILT)"
            );
            explicit
        });
    }
    let Some(host) = crate::host::host_if_initialized() else {
        return false;
    };
    let vendor = host.adapter_vendor();
    *ON.get_or_init(|| {
        let on = drops_unbuilt_for(raw_value.as_deref(), vendor);
        tracing::info!(
            on,
            vendor = format_args!("{:#06x}", vendor.unwrap_or(0)),
            "host ray tracing: programs wait for their top level (VELO_RT_DROP_UNBUILT)"
        );
        on
    })
}

// ---- the prebuilt structures' buffers ----

/// The size of a [`Slab`]. Structures are ranges of it on 256 bytes, so a structure costs its
/// own bytes and not the 64 KiB a buffer of its own is placed on; one slab is one piece of a heap of
/// `crate::heaps` (made and released without the kernel's allocation). Not measured: the sizes
/// of the prebuilt structures alive (the report gives their bytes against the slabs').
const SLAB: u64 = 4 << 20;
const LOW_END_SLAB: u64 = 2 << 20;

fn slab_size() -> u64 {
    if heaps::low_end(heaps::dedicated()) {
        LOW_END_SLAB
    } else {
        SLAB
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlabPool {
    Staging,
    Compact,
}
/// A buffer of the layer's in the structures' state that prebuilt structures lie in, several to
/// it, each in a range on 256 bytes (D3D12's alignment of a structure's address) ([`Lease`]).
const OVERSIZED_SPARE_CAP: usize = 4;
const LOW_END_OVERSIZED_SPARE_CAP: usize = 0;

fn oversized_spare_cap_for(dedicated: u64) -> usize {
    if heaps::low_end(dedicated) {
        LOW_END_OVERSIZED_SPARE_CAP
    } else {
        OVERSIZED_SPARE_CAP
    }
}

fn oversized_spare_cap() -> usize {
    oversized_spare_cap_for(heaps::dedicated())
}

const OVERSIZED_SPARE_BYTES: u64 = 32 << 20;

fn oversized_spare_fits(
    retained: impl ExactSizeIterator<Item = u64>,
    count_cap: usize,
    length: u64,
) -> bool {
    retained.len() < count_cap && length <= OVERSIZED_SPARE_BYTES.saturating_sub(retained.sum())
}

/// Rounds a dedicated oversized staging slab (`len > regular_slab / 2`) up with modest growth
/// headroom so small per-frame BLAS size changes reuse the slab in place instead of churning slabs.
fn oversized_slab_capacity(length: u64, regular_slab: u64) -> u64 {
    let aligned = length.max(1).next_multiple_of(256);
    let step = (regular_slab / 8).clamp(256 << 10, 512 << 10);
    let padded = aligned.saturating_add(aligned / 8);
    padded.checked_next_multiple_of(step).unwrap_or(aligned)
}

/// Backing slab allocation size and dedicated-slab flag for a 256-byte aligned request `len`.
/// Growth headroom applies only to `SlabPool::Staging`; `SlabPool::Compact` holds static
/// compacted BLAS copies that never grow and therefore allocates exact `len`.
fn slab_alloc_size(pool: SlabPool, length: u64, regular_slab: u64) -> (u64, bool) {
    let oversized = length > regular_slab / 2;
    let entire = if !oversized {
        regular_slab
    } else if pool == SlabPool::Staging {
        oversized_slab_capacity(length, regular_slab)
    } else {
        length
    };
    (entire, oversized)
}

/// Best-fit index into an oversized spare list for `len` (within 2x capacity to avoid waste).
fn pick_oversized_spare<T>(spares: &[T], length: u64, cap_of: impl Fn(&T) -> u64) -> Option<usize> {
    let maximum_cap = length.saturating_mul(2);
    spares
        .iter()
        .enumerate()
        .filter_map(|(index, spare)| {
            let limit = cap_of(spare);
            (limit >= length && limit <= maximum_cap).then_some((index, limit))
        })
        .min_by_key(|&(_, limit)| limit)
        .map(|(i, _)| i)
}

struct Slab {
    resource: ID3D12Resource,
    gpu: u64,
    len: u64,
    free: Runs,
    /// Bytes leased.
    used: u64,
    /// Dedicated single-structure slab allocated for `len > slab_size() / 2`.
    dedicated: bool,
}

/// The slabs by the order they were made in, which is the order a range is looked for in: the
/// oldest fill first, and the newest are the first to empty and go.
struct Slabs {
    by_id: BTreeMap<u64, Slab>,
    next: u64,
    /// Leases alive and their bytes, for the report.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    leases: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    leased: u64,
    spares: Vec<Slab>,
    oversized_spares: Vec<Slab>,
    window: Option<(u64, u64)>,
}

impl Slabs {
    fn lease_in_place(&mut self, pool: SlabPool, length: u64) -> Option<Lease> {
        let regular = slab_size();
        if length > regular / 2 {
            // Compacted BLAS copies allocate exact dedicated slabs and never consume
            // oversized staging spares or regular full-size spares.
            if pool != SlabPool::Staging {
                return None;
            }
            if let Some(index) = pick_oversized_spare(&self.oversized_spares, length, |b| b.len) {
                let spare = self.oversized_spares.swap_remove(index);
                let space_left = spare.len;
                return self.lease_new(pool, spare, length, space_left);
            }
            if length <= regular
                && let Some(spare) = self.spares.pop()
            {
                let space_left = spare.len;
                return self.lease_new(pool, spare, length, space_left);
            }
            return None;
        }
        if let Some((identifier, location)) = self
            .by_id
            .iter_mut()
            .find_map(|(&identifier, b)| b.free.take(length).map(|location| (identifier, location)))
        {
            return self.lease(pool, identifier, location, length, length);
        }
        let spare = self.spares.pop()?;
        self.lease_new(pool, spare, length, length)
    }

    fn lease_new(
        &mut self,
        pool: SlabPool,
        mut slab: Slab,
        length: u64,
        space_left: u64,
    ) -> Option<Lease> {
        slab.free = Runs::new(slab.len);
        slab.used = 0;
        let location = slab.free.take(space_left)?;
        let identifier = self.next;
        self.next += 1;
        self.by_id.insert(identifier, slab);
        self.lease(pool, identifier, location, length, space_left)
    }

    fn lease(
        &mut self,
        pool: SlabPool,
        identifier: u64,
        location: u64,
        length: u64,
        space_left: u64,
    ) -> Option<Lease> {
        let get_mut_result = self.by_id.get_mut(&identifier)?;
        get_mut_result.used += space_left;
        let (resource, gpu) = (
            get_mut_result.resource.clone(),
            get_mut_result.gpu + location,
        );
        self.leases += 1;
        self.leased += length;
        Some(Lease {
            pool,
            slab: identifier,
            at: location,
            len: length,
            room: space_left,
            resource,
            gpu,
            compacting: std::sync::atomic::AtomicU32::new(0),
        })
    }

    fn keep_spare(&mut self, pool: SlabPool, slab: Slab) -> Option<Slab> {
        let in_window = self
            .window
            .is_some_and(|(base, length)| meets(slab.gpu, slab.len, base, length));
        if !slab.dedicated
            && slab_size() == SLAB
            && slab.len == SLAB
            && !in_window
            && self.spares.len() < spare_slabs()
        {
            self.spares.push(slab);
            None
        } else if pool == SlabPool::Staging
            && slab.dedicated
            && !in_window
            && oversized_spare_fits(
                self.oversized_spares
                    .iter()
                    .map(|oversized_spare| oversized_spare.len),
                oversized_spare_cap(),
                slab.len,
            )
        {
            self.oversized_spares.push(slab);
            None
        } else {
            Some(slab)
        }
    }

    fn drain_spares(&mut self) -> Vec<Slab> {
        let mut output = mem::take(&mut self.spares);
        output.extend(mem::take(&mut self.oversized_spares));
        output
    }
}

/// Drains idle RT transient UAV and live-table spare buffers under VRAM pressure (#87).
fn drain_idle_rt_spares() -> (Vec<ID3D12Resource>, u64) {
    let mut released = Vec::new();
    let mut raw_bytes = 0u64;
    for pool in [&TRANSIENT_SRV_SPARES, &TRANSIENT_UAV_SPARES] {
        let drained = {
            let mut this_pool = pool.lock().unwrap_or_else(|error| error.into_inner());
            raw_bytes = raw_bytes.saturating_add(this_pool.1);
            this_pool.1 = 0;
            mem::take(&mut this_pool.0)
        };
        released.extend(
            drained
                .into_iter()
                .map(|this_drained| this_drained.resource),
        );
    }
    let alive = {
        let mut spares = LIVE_SPARES
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        mem::take(&mut *spares)
    };
    for item in alive {
        raw_bytes = raw_bytes.saturating_add(item.cap);
        released.push(item.resource);
    }
    (released, raw_bytes)
}

/// Periodic 1 Hz sweep hook (`host::sweep`): releases empty spare RT slabs and
/// idle transient/live RT buffers whenever VRAM approaches or exceeds the card budget target (#87).
pub(crate) fn trim_spare_slabs() {
    let tight = cardmem::figures().is_some_and(|value| value.idle_trim_due());
    if !tight {
        return;
    }
    for pool in [SlabPool::Staging, SlabPool::Compact] {
        let released = slabs(pool).drain_spares();
        if !released.is_empty() {
            C[C_SLABS_RELEASED].fetch_add(released.len() as u64, Ordering::Relaxed);
            crate::host::retire_release_many(
                released
                    .into_iter()
                    .map(|this_released| (this_released.len as usize, this_released.resource)),
            );
        }
    }
    let (spares, bytes) = drain_idle_rt_spares();
    if !spares.is_empty() {
        tracing::debug!(
            buffers = spares.len(),
            mb = bytes >> 20,
            "host ray tracing: trimmed idle transient/live spare buffers under VRAM pressure (#87)"
        );
        crate::host::retire_release_many(spares.into_iter().map(|resource| (0, resource)));
    }
}

fn meets(gpu: u64, width: u64, base: u64, length: u64) -> bool {
    gpu < base + length && base < gpu + width
}

fn spare_slabs() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| parse_spare_slabs(env::var("VELO_RT_SPARE_SLABS").ok().as_deref()))
}

const SPARE_SLABS_DEFAULT: usize = 4;

fn parse_spare_slabs(contents: Option<&str>) -> usize {
    contents
        .and_then(|this_text| this_text.trim().parse::<usize>().ok())
        .map_or(SPARE_SLABS_DEFAULT, |value| value.min(32))
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Slabs {}

const EMPTY_SLABS: Slabs = Slabs {
    by_id: BTreeMap::new(),
    next: 0,
    leases: 0,
    leased: 0,
    spares: Vec::new(),
    oversized_spares: Vec::new(),
    window: None,
};
static SLABS_STAGING: Mutex<Slabs> = Mutex::new(EMPTY_SLABS);
static SLABS_COMPACT: Mutex<Slabs> = Mutex::new(EMPTY_SLABS);

fn slabs(pool: SlabPool) -> MutexGuard<'static, Slabs> {
    let pool = match pool {
        SlabPool::Staging => &SLABS_STAGING,
        SlabPool::Compact => &SLABS_COMPACT,
    };
    pool.lock().unwrap_or_else(|error| error.into_inner())
}

/// A structure's range of a [`Slab`]: its bytes are free again when its last holder drops it.
/// The holders are the structure and every top level built while the structure was alive
/// ([`Holds`]), with the lists that built or bound such a top level until their reset. So a
/// range is another structure's only once no top level that could name the first stands or is
/// in a list not yet run: when the title takes a resource's memory back relative to the last
/// top level that named its structure was not read in the title, so the layer does not rest on
/// it (the positions' copies are held the same way, [`Range`]).
///
/// A slab whose last range is given back leaves [`SLABS_STAGING`] and its buffer is let go once the
/// submissions in flight have run (`crate::host::retire`).
struct Lease {
    pool: SlabPool,
    slab: u64,
    at: u64,
    /// Requested 256-byte aligned structure size (never inflated by slab headroom).
    len: u64,
    /// Reserved capacity inside `slab` (`== slab.len` on dedicated/whole-slab leases,
    /// `== len` on suballocated leases), used for in-place staging reuse checks and slab accounting.
    room: u64,
    resource: ID3D12Resource,
    /// The range's card address.
    gpu: u64,
    /// Active recorded/in-flight auto-compaction copies reading this lease; while > 0,
    /// Phase C must not reuse this lease in place for a rehydrate/update.
    compacting: std::sync::atomic::AtomicU32,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Lease {}
// SAFETY: D3D12 objects are free-threaded and `Lease` fields are immutable after creation.
unsafe impl Sync for Lease {}

impl Lease {
    /// A range for a structure of `size` bytes: in the first slab with room, else in a new one;
    /// over half the slab size, a slab of its own.
    fn take(size: u64) -> Option<Lease> {
        Self::take_in(SlabPool::Staging, size)
    }

    fn take_in(pool: SlabPool, size: u64) -> Option<Lease> {
        let length = size.max(1).next_multiple_of(256);
        if let Some(lease) = slabs(pool).lease_in_place(pool, length) {
            return Some(lease);
        }
        let regular = slab_size();
        let (entire, oversized) = slab_alloc_size(pool, length, regular);
        let Some((resource, _)) = structure_buffer_in(
            entire,
            "ray tracing prebuilt structures",
            false,
            Kind::CardSlabs,
        ) else {
            return slabs(pool).lease_in_place(pool, length);
        };
        crate::host::name(&resource, || "host ray tracing: prebuilt structures".into());
        // SAFETY: a live buffer.
        let gpu = unsafe { resource.GetGPUVirtualAddress() };
        C[C_SLABS_MADE].fetch_add(1, Ordering::Relaxed);
        let created = Slab {
            resource,
            gpu,
            len: entire,
            free: Runs::new(entire),
            used: 0,
            dedicated: oversized,
        };
        let space_left = if oversized { entire } else { length };
        let (lease, unused) = {
            let mut slabs_result = slabs(pool);
            match slabs_result.lease_in_place(pool, length) {
                Some(lease) => {
                    let unused = slabs_result.keep_spare(pool, created);
                    (Some(lease), unused)
                }
                None => (
                    slabs_result.lease_new(pool, created, length, space_left),
                    None,
                ),
            }
        };
        if let Some(this_unused) = unused {
            C[C_SLABS_RELEASED].fetch_add(1, Ordering::Relaxed);
            crate::host::retire_release(this_unused.len as usize, this_unused.resource);
        }
        lease
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let emptied = {
            let mut slabs_result = slabs(self.pool);
            slabs_result.leases -= 1;
            slabs_result.leased -= self.len;
            let empty = match slabs_result.by_id.get_mut(&self.slab) {
                Some(b) => {
                    b.free.give(self.at, self.room);
                    b.used -= self.room;
                    b.used == 0
                }
                None => false,
            };
            if empty {
                slabs_result
                    .by_id
                    .remove(&self.slab)
                    .and_then(|value| slabs_result.keep_spare(self.pool, value))
            } else {
                None
            }
        };
        if let Some(this_emptied) = emptied {
            C[C_SLABS_RELEASED].fetch_add(1, Ordering::Relaxed);
            crate::host::retire_release(this_emptied.len as usize, this_emptied.resource);
        }
    }
}

#[derive(Default)]
pub(crate) struct VramSnapshot {
    pub(crate) slab_bytes: u64,
    pub(crate) leased_bytes: u64,
    pub(crate) oversize_spares: usize,
    pub(crate) static_trace_refusals: u64,
    pub(crate) unflagged_compacts: u64,
}

pub(crate) fn vram_snapshot() -> VramSnapshot {
    let unflagged_compacts = {
        let _reporting = REPORTING.lock().unwrap_or_else(|error| error.into_inner());
        let index = DRIVING
            .iter()
            .position(|&counter| counter == C_COMPACT_UNFLAGGED)
            .unwrap();
        C[C_COMPACT_UNFLAGGED].load(Ordering::Relaxed) + REPORTED[index].load(Ordering::Relaxed)
    };
    let mut snapshot = VramSnapshot {
        static_trace_refusals: STATIC_TRACE_REFUSALS.load(Ordering::Relaxed),
        unflagged_compacts,
        ..VramSnapshot::default()
    };
    for pool in [SlabPool::Staging, SlabPool::Compact] {
        let slabs = slabs(pool);
        snapshot.slab_bytes += slabs
            .by_id
            .values()
            .chain(&slabs.spares)
            .chain(&slabs.oversized_spares)
            .map(|slab| slab.len)
            .sum::<u64>();
        snapshot.leased_bytes += slabs.leased;
        snapshot.oversize_spares += slabs.oversized_spares.len();
    }
    snapshot
}

/// The slabs now: (leases, their bytes, slabs, their bytes, slabs of one structure each).
#[cfg(feature = "diagnostics")]
fn slab_counts() -> (u64, u64, usize, u64, usize) {
    let mut counts = (0, 0, 0, 0, 0);
    for pool in [SlabPool::Staging, SlabPool::Compact] {
        let slabs_result = slabs(pool);
        let everything = || {
            slabs_result
                .by_id
                .values()
                .chain(&slabs_result.spares)
                .chain(&slabs_result.oversized_spares)
        };
        counts.0 += slabs_result.leases;
        counts.1 += slabs_result.leased;
        counts.2 += everything().count();
        counts.3 += everything().map(|item| item.len).sum::<u64>();
        counts.4 += slabs_result
            .by_id
            .values()
            .filter(|item| item.len != slab_size())
            .count();
    }
    counts
}

// ---- the title's structure memory ----
//
// Lock order: the title's arena lock (taken inside its size and owns entries, `crate::bvh`)
// is never taken while a lock of this module is held; [`BLOCKS`] is taken alone, or before
// [`MAP`]'s ([`range_at`] lets it go first; [`freed`] takes them one after the other). A
// structure dropped under [`MAP`]'s lock gives its range back ([`SLABS_STAGING`], the
// positions' pool): those are taken after [`MAP`]'s there and never before it. The reserved
// buffers' lock (`crate::sparse`) comes after every lock of this module: a span is taken or
// dropped under any of them or none (a record, a range, what a top level holds or a heap slot
// shows dropped under its lock; [`placed`] takes one with [`BLOCKS`] let go), and that module
// takes none of this one's.

/// A block of structure memory the title asked for (`xmem_alloc_wc_256_or_break`): a host
/// buffer in the structures' state, named by its card address ([`BLOCKS`]). It is a reserved
/// buffer ([`Sparse`], chunks of [`BLOCK_CHUNK`]) mapped where structures lie ([`placed`]):
/// the title sizes the arena's block for all it may hold and a top level's for its capacity,
/// not its instance count, and a structure in it is named by its address there. Where a
/// reserved buffer cannot be made the block is made whole.
struct Block {
    resource: ID3D12Resource,
    /// The reserved buffer it is; `None` for a block made whole.
    sparse: Option<Arc<Sparse>>,
    /// The size the title asked for.
    len: u64,
    /// The buffer's bytes (the size on D3D12's or a heap piece's step, or on a reserved
    /// buffer's chunk).
    width: u64,
    /// The title's arena lies over it (seen when a build or copy was given a range of it).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    arena: bool,
}

/// The blocks alive by card address, and the addresses of blocks the title's own function made
/// where no buffer could be made (title memory: no structure is built there, and their free is
/// the title's).
struct Blocks {
    by_gpu: BTreeMap<u64, Block>,
    title: BTreeSet<u64>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Blocks {}

static BLOCKS: Mutex<Blocks> = Mutex::new(Blocks {
    by_gpu: BTreeMap::new(),
    title: BTreeSet::new(),
});

fn blocks() -> MutexGuard<'static, Blocks> {
    BLOCKS.lock().unwrap_or_else(|error| error.into_inner())
}

/// Buffers made one after another that met streamed memory's range, at most, before the
/// making is given up (a block or slab then has no buffer).
const ASIDE_MOST: usize = 16;

/// A device-local buffer of `size` bytes in the structures' state (`what` it is for, as
/// [`buffer`] logs it) whose card range does not meet the address range of streamed memory
/// (`crate::pager::meets_window`): one that does is kept aside until another is made, then
/// released (never named by anything, it goes at once), so that the next is not the same
/// range again. A structure in such a buffer is named by its card address, a prebuilt one by
/// its address in streamed memory: so no name is both, and the title's window test on a top
/// level's view address (`xmem_bvh_tlas_srv_init_q`, which rebases an address inside window
/// A) is never true. With `reserved`, a reserved buffer ([`Sparse`], chunks of
/// [`BLOCK_CHUNK`]; its card range is its whole size, and one set aside costs no memory) where
/// one can be made, else a whole one. `None` when no buffer could be made, or every one tried
/// met the range.
fn structure_buffer(
    size: u64,
    contents: &'static str,
    reserved: bool,
) -> Option<(ID3D12Resource, Option<Arc<Sparse>>)> {
    structure_buffer_in(size, contents, reserved, Kind::Card)
}

fn structure_buffer_in(
    size: u64,
    contents: &'static str,
    reserved: bool,
    category: Kind,
) -> Option<(ID3D12Resource, Option<Arc<Sparse>>)> {
    const STATE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE;
    let mut aside = Vec::new();
    loop {
        let sparse = if reserved {
            Sparse::new(size, BLOCK_CHUNK, STATE, Class::Structures)
        } else {
            None
        };
        let created = match sparse {
            Some(this_sparse) => {
                crate::host::note_buffer(contents, this_sparse.resource(), size);
                (this_sparse.resource().clone(), Some(this_sparse))
            }
            None => {
                if reserved {
                    sparse::whole(Class::Structures);
                }
                (buffer_in(size, STATE, contents, category)?, None)
            }
        };
        // SAFETY: a live buffer.
        let (gpu, width) = unsafe { (created.0.GetGPUVirtualAddress(), created.0.GetDesc().Width) };
        if !pager::meets_window(gpu, width) {
            return Some(created);
        }
        C[C_ASIDE].fetch_add(1, Ordering::Relaxed);
        if aside.len() >= ASIDE_MOST {
            tracing::warn!(
                tries = ASIDE_MOST + 1,
                size,
                "host ray tracing: every structure buffer made met streamed memory's address range; none is made"
            );
            return None;
        }
        aside.push(created);
    }
}

/// In place of `xmem_alloc_wc_256_or_break(size)`: a host buffer of `size` bytes in the
/// structures' state ([`structure_buffer`]), and its card address, the name the title uses for
/// the block from now on. The title's own function (`title`) makes it without host ray tracing
/// ([`ready`]), and where no buffer could be made: rather than a null the title breaks on,
/// title memory, in which every build is then refused as in no block of ours (counted, said
/// once), and whose free is the title's.
pub(crate) fn block(size: u64, title: impl FnOnce(u64) -> u64) -> u64 {
    if ready().is_none() {
        return title(size);
    }
    let Some((resource, sparse)) = structure_buffer(size, "ray tracing structure memory", true)
    else {
        C[C_BLOCKS_TITLE].fetch_add(1, Ordering::Relaxed);
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                size,
                "host ray tracing: no buffer for a block of the title's structure memory; the title's function makes it \
                 in title memory, and no structure is built in it"
            );
        });
        let location = title(size);
        if location != 0 {
            blocks().title.insert(location);
        }
        return location;
    };
    crate::host::name(&resource, || {
        format!("host ray tracing: structure memory, {size} bytes")
    });
    // SAFETY: a live buffer.
    let (gpu, width) = unsafe { (resource.GetGPUVirtualAddress(), resource.GetDesc().Width) };
    blocks().by_gpu.insert(
        gpu,
        Block {
            resource,
            sparse,
            len: size,
            width,
            arena: false,
        },
    );
    C[C_BLOCKS_MADE].fetch_add(1, Ordering::Relaxed);
    tracing::trace!(
        at = format_args!("{gpu:#x}"),
        size,
        "host ray tracing: a block of the title's structure memory made"
    );
    gpu
}

/// In place of `xmem_free_bvh(at)`: what the title gives back. True: the title's own function
/// runs after (it gives the address to the arena or the write-combined heap).
///
/// - A range the title's arena handed out (its owns entry, then its size entry not 0): the
///   record there ends, and the arena has the range back by the title's own free.
/// - A block of ours: the records in it end and its buffer is released once the submissions in
///   flight have run (`crate::host::retire`; a list or top level holding it keeps it until
///   then). The arena's block has the address of the first range the arena can hand out: the
///   arena's size entry tells them apart, 0 for its base when nothing is handed out there,
///   which is so whenever the title frees the block (at a re-creation after everything was
///   evicted, while the old arena is current; at the device's end, with the arena gone).
/// - A block the title's function made (no buffer): the title's.
/// - Anything else (no caller was found to pass one: a prebuilt entry's +0x20 is freed only
///   when the write-combined heap owns it, `xmem_bvh_deferred_free_list_flush_q`): counted,
///   its record (if any) ends, and the title's function does what it does with it.
///
/// Without host ray tracing nothing here was made, and the title's function runs.
pub(crate) fn freed(at: u64) -> bool {
    if at == 0 || made().is_none() {
        return true;
    }
    // The title's arena first: its entries take a lock of the title's.
    if bvh::handed_out(at) != 0 {
        end_at(at);
        arrays_end(at, 1);
        return true;
    }
    let (block, title) = {
        let mut blocks_result = blocks();
        match blocks_result.by_gpu.remove(&at) {
            Some(block) => (Some(block), false),
            None => (None, blocks_result.title.remove(&at)),
        }
    };
    if let Some(block) = block {
        let ended_here: Vec<(u64, Structure)> = {
            let mut map_result = map();
            map_result.as_mut().map_or_else(Vec::new, |value| {
                let names: Vec<u64> = value
                    .range(at..at + block.len)
                    .map(|(&first, _)| first)
                    .collect();
                names
                    .into_iter()
                    .filter_map(|this_name| gone(value, this_name).map(|item| (this_name, item)))
                    .collect()
            })
        };
        for (name, s) in ended_here {
            ended(name, Some(s));
        }
        arrays_end(at, block.len);
        C[C_BLOCKS_RELEASED].fetch_add(1, Ordering::Relaxed);
        // (a reserved block's memory goes once no span of it is left either)
        crate::host::retire((block.resource, block.sparse));
        return false;
    }
    if !title {
        C[C_FREED_NEITHER].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                "host ray tracing: the title frees structure memory at an address that is neither a range its arena \
                 handed out nor a block; the title's function frees it (the first 8 are said)"
            );
        }
        end_at(at);
        arrays_end(at, 1);
    }
    true
}

/// The block a structure the title allocated at `dest` lies in, and the size of the range the
/// title gave it: the arena's size entry for an address in the arena's block (0 for one it did
/// not hand out), the block's size for a block's own address, else 0; with the block's
/// reserved buffer and `dest`'s offset in it. `None`: in no block of ours. Calls the arena's
/// entries, which take a lock of the title's: with no lock of the layer held.
#[allow(clippy::type_complexity)]
/// Checked title range available at `dest` inside block `[base, base + block_len)`.
/// Returns `None` if `dest` lies outside the block or end arithmetic overflows.
fn checked_block_range(
    base: u64,
    block_length: u64,
    destination: u64,
    in_arena: bool,
    handed: u64,
) -> Option<u64> {
    let block_end = base.checked_add(block_length)?;
    if destination < base || destination >= block_end {
        return None;
    }
    let tail = block_end - destination;
    if in_arena {
        Some(handed.min(tail))
    } else if destination == base {
        Some(tail)
    } else {
        Some(0)
    }
}

fn range_at(destination: u64) -> Option<(ID3D12Resource, u64, Option<(Arc<Sparse>, u64)>)> {
    let in_arena = bvh::in_arena(destination);
    let handed = if in_arena {
        bvh::handed_out(destination)
    } else {
        0
    };
    let mut blocks_result = blocks();
    let (&base, block) = blocks_result.by_gpu.range_mut(..=destination).next_back()?;
    let span = checked_block_range(base, block.len, destination, in_arena, handed)?;
    if in_arena {
        block.arena = true;
    }
    Some((
        block.resource.clone(),
        span,
        block
            .sparse
            .clone()
            .map(|this_sparse| (this_sparse, destination - base)),
    ))
}

/// Current title-owned byte range at `dest` verified against the expected backing block
/// resource identity. Missing, stale, or reallocated blocks yield `0` room.
/// Must be called with no `MAP` lock held (takes arena and `BLOCKS` locks).
fn verified_title_range(destination: u64, expected_block: &ID3D12Resource) -> u64 {
    use windows::core::Interface;
    range_at(destination)
        .filter(|(block, _, _)| block.as_raw() == expected_block.as_raw())
        .map_or(0, |(_, span, _)| span)
}

enum Placement {
    Block(ID3D12Resource, Option<Arc<Span>>),
    Slab,
}

fn needs_blas_slab(top: bool, span: u64, need: u64) -> bool {
    !top && span != 0 && need > span
}

fn update_needs_slab(top: bool, existing_in_slab: bool, span: u64, need: u64) -> bool {
    (!top && span != 0 && existing_in_slab) || needs_blas_slab(top, span, need)
}

#[cfg(test)]
#[test]
fn oversized_blas_uses_slab_only_for_a_valid_short_allocation() {
    assert!(needs_blas_slab(false, 39_168, 62_848));
    assert!(!needs_blas_slab(false, 62_848, 62_848));
    assert!(!needs_blas_slab(false, 0, 62_848));
    assert!(!needs_blas_slab(true, 39_168, 62_848));
}

/// Select backing for a valid title allocation. Reserved blocks need their tiles mapped
/// before recording. A BLAS can use a slab because TLAS instance translation resolves its
/// title address. A TLAS still needs to fit at its title address.
fn placed(
    destination: u64,
    need: u64,
    top: bool,
    contents: &'static str,
    evict_now: bool,
) -> Option<Placement> {
    placed_with_hint(destination, need, top, false, contents, evict_now)
}

fn placed_with_hint(
    dest: u64,
    need: u64,
    top: bool,
    existing_in_slab: bool,
    what: &'static str,
    evict_now: bool,
) -> Option<Placement> {
    let refuse = |reason: Option<usize>| {
        if let Some(reason) = reason {
            C[reason].fetch_add(1, Ordering::Relaxed);
        }
        if evict_now {
            map().as_mut().and_then(|value| gone(value, dest));
        }
        None
    };
    if !existing_in_slab && let Some((block, span)) = opt::kept_place(dest, need) {
        return Some(Placement::Block(block, span));
    }
    match range_at(dest) {
        None | Some((_, 0, _)) => refuse(Some(C_UNPLACED)),
        // TLAS instance translation already maps every BLAS name to its host GPU address.
        // Keep the title's valid allocation as the name and store oversized (or already
        // slab-backed) BLAS bytes in a slab.
        Some((_, range, _)) if update_needs_slab(top, existing_in_slab, range, need) => {
            Some(Placement::Slab)
        }
        Some((_, range, _)) if need > range => {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    at = format_args!("{dest:#x}"),
                    host = need,
                    range,
                    what,
                    "host ray tracing: a structure's host size is larger than the range the title gave it; refused \
                     (the first 8 are said)"
                );
            }
            refuse(Some(C_LARGER))
        }
        Some((block, _, None)) => Some(Placement::Block(block, None)),
        Some((block, _, Some((sparse, location)))) => match sparse.span(location, need) {
            Some(span) => Some(Placement::Block(block, Some(Arc::new(span)))),
            None => refuse(None),
        },
    }
}

/// Streamed memory's range `[base, base + len)` was reserved (`crate::pager::open`): a
/// structure buffer made before it, whose card range meets it, is counted and said (none is
/// expected: the title makes its structure memory after its pager's).
pub(crate) fn window_opened(base: u64, length: u64) {
    let blocks = blocks()
        .by_gpu
        .iter()
        .filter(|(g, b)| meets(**g, b.width, base, length))
        .count();
    let mut total = 0;
    for pool in [SlabPool::Staging, SlabPool::Compact] {
        let (slabs, missing) = {
            let mut slabs_result = slabs(pool);
            slabs_result.window = Some((base, length));
            let (mut missing, retained): (Vec<Slab>, Vec<Slab>) =
                mem::take(&mut slabs_result.spares)
                    .into_iter()
                    .partition(|item| meets(item.gpu, item.len, base, length));
            slabs_result.spares = retained;
            let (oversized_gone, oversized_kept): (Vec<Slab>, Vec<Slab>) =
                mem::take(&mut slabs_result.oversized_spares)
                    .into_iter()
                    .partition(|item| meets(item.gpu, item.len, base, length));
            slabs_result.oversized_spares = oversized_kept;
            missing.extend(oversized_gone);
            (
                slabs_result
                    .by_id
                    .values()
                    .filter(|item| meets(item.gpu, item.len, base, length))
                    .count()
                    + missing.len(),
                missing,
            )
        };
        if !missing.is_empty() {
            C[C_SLABS_RELEASED].fetch_add(missing.len() as u64, Ordering::Relaxed);
            crate::host::retire_release_many(
                missing
                    .into_iter()
                    .map(|this_gone| (this_gone.len as usize, this_gone.resource)),
            );
        }
        total += slabs;
    }
    let n = (blocks + total) as u64;
    if n > 0 {
        MET_AT_OPEN.fetch_add(n, Ordering::Relaxed);
        tracing::warn!(
            n,
            "host ray tracing: structure buffers made before streamed memory's range was reserved meet it"
        );
    }
}

/// The blocks alive: (the arena's: blocks, bytes; the others': blocks, bytes).
#[cfg(feature = "diagnostics")]
fn block_counts() -> (u64, u64, u64, u64) {
    let blocks_result = blocks();
    let (arena, another): (Vec<&Block>, Vec<&Block>) =
        blocks_result.by_gpu.values().partition(|item| item.arena);
    let raw_bytes = |this_blocks: &[&Block]| {
        this_blocks
            .iter()
            .map(|this_block| this_block.width)
            .sum::<u64>()
    };
    (
        arena.len() as u64,
        raw_bytes(&arena),
        another.len() as u64,
        raw_bytes(&another),
    )
}

// ---- heap slots ----
//
// Title view-heap slots that hold a structure view show, at the same host index, the host top
// level at that view's address: for programs that pick their structure from the heap by an
// index they read from memory. A top level's name is its card address and never changes, so
// a slot shows our empty top level until the first build there has run ([`Remake`], once per
// top level), and that address from then on; a build afterwards is in place and changes only
// what the slot keeps ([`shown_built`]). (Before the first build the address holds no
// structure D3D12 may trace; the title's window test leaves the view's address as it is.)

/// A top level, as a heap slot shows it and keeps it: its buffer, the span of its bytes in a
/// reserved block, and the bottom levels it holds.
#[derive(Clone)]
struct Shown {
    resource: ID3D12Resource,
    gpu: u64,
    span: Option<Arc<Span>>,
    holds: Option<Arc<Holds>>,
}

/// The slots, by the title slot's handle: the title address of the top level its view names,
/// and what it shows (`None`: a null view, made before [`Ready`]).
#[derive(Default)]
struct Slots {
    next_token: u64,
    /// By handle: `(title_dest, reg_token, shown)`. Unique `reg_token` per registration
    /// prevents ABA deletion if a handle is rebound A -> B -> A while `HEAP_SLOTS` is unlocked.
    by_handle: HashMap<u64, (u64, u64, Option<Shown>, u64)>,
    /// By title address, the newest top level whose build has finished: what a slot shows.
    built: HashMap<u64, Shown>,
    /// Outstanding `Remake` publication tokens per destination; removed on completion or
    /// cancellation so ended/non-TLAS addresses never accumulate.
    pending: HashMap<u64, HashSet<u64>>,
}

impl Slots {
    fn alloc_token(&mut self) -> u64 {
        self.next_token = self.next_token.wrapping_add(1).max(1);
        self.next_token
    }

    fn schedule_pending(&mut self, destination: u64) -> u64 {
        let tok = self.alloc_token();
        self.pending.entry(destination).or_default().insert(tok);
        tok
    }

    fn take_pending(&mut self, destination: u64, tok: u64) -> bool {
        let Some(set) = self.pending.get_mut(&destination) else {
            return false;
        };
        let present = set.remove(&tok);
        if set.is_empty() {
            self.pending.remove(&destination);
        }
        present
    }

    fn cancel_pending(&mut self, destination: u64) {
        self.pending.remove(&destination);
    }

    fn register_handle(
        &mut self,
        heap: u64,
        raw_handle: u64,
        title: u64,
        displayed: Option<Shown>,
    ) -> Option<Shown> {
        let tok = self.alloc_token();
        self.by_handle
            .insert(raw_handle, (title, tok, displayed, heap))
            .and_then(|(_, _, previous, _)| previous)
    }

    fn remove_stale_handle(
        &mut self,
        raw_handle: u64,
        expected_title: u64,
        expected_tok: u64,
    ) -> Option<Shown> {
        if self
            .by_handle
            .get(&raw_handle)
            .is_some_and(|&(title, tok, _, _)| title == expected_title && tok == expected_tok)
        {
            self.by_handle
                .remove(&raw_handle)
                .and_then(|(_, _, previous, _)| previous)
        } else {
            None
        }
    }

    fn displace_handle(&mut self, heap: u64, raw_handle: u64) -> Option<Shown> {
        if self
            .by_handle
            .get(&raw_handle)
            .is_some_and(|record| record.3 == heap)
        {
            self.by_handle
                .remove(&raw_handle)
                .and_then(|(_, _, displayed, _)| displayed)
        } else {
            None
        }
    }

    fn detach_heap(&mut self, heap: u64) -> Vec<Shown> {
        self.by_handle
            .extract_if(|_, record| record.3 == heap)
            .filter_map(|(_, (_, _, displayed, _))| displayed)
            .collect()
    }
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Slots {}

static HEAP_SLOTS: Mutex<Option<Slots>> = Mutex::new(None);

fn heap_slots() -> MutexGuard<'static, Option<Slots>> {
    HEAP_SLOTS.lock().unwrap_or_else(|error| error.into_inner())
}

/// The descriptor stripe has replaced this structure view. Its caller
/// retires the old holds outside the stripe, behind possible readers.
pub(crate) fn displaced_shown(heap: u64, raw_handle: u64) -> Option<impl Send> {
    heap_slots().as_mut()?.displace_handle(heap, raw_handle)
}

/// A destroyed descriptor heap can no longer have a title reader. Only
/// detach its registrations so reuse of the title address is harmless.
pub(crate) fn drop_heap_shown(heap: u64) {
    let previous = heap_slots().as_mut().map(|slots| slots.detach_heap(heap));
    drop(previous);
}

/// A slot whose title record disappeared might never be rewritten. Check
/// such slots even if no more TLAS builds or heap traversals are recorded.
#[inline(never)]
pub(crate) fn sweep_stale_shown() {
    let candidates: Vec<_> = heap_slots()
        .as_ref()
        .map(|slots| {
            slots
                .by_handle
                .iter()
                .map(|(&raw_handle, &(title, token, _, heap))| (heap, raw_handle, title, token))
                .collect()
        })
        .unwrap_or_default();
    crate::descriptor::host::sweep_stale_structure_slots(&candidates);
}

pub(crate) fn take_stale_shown(
    heap: u64,
    raw_handle: u64,
    title: u64,
    token: u64,
) -> Option<Option<impl Send>> {
    let mut slots = heap_slots();
    let slots = slots.as_mut()?;
    slots
        .by_handle
        .get(&raw_handle)
        .filter(|record| (record.0, record.1, record.3) == (title, token, heap))?;
    Some(slots.remove_stale_handle(raw_handle, title, token))
}

/// Counts: remakes retired (at a build's submission), remakes run (when it finished), slots made
/// while the host side was not ready, dispatches of programs that read heap structures, those
/// dispatched while no slot showed a structure.
const H_RETIRED: usize = 0;
const H_RUN: usize = 1;
const H_UNREADY: usize = 2;
const H_DISPATCHES: usize = 3;
const H_NONE_SHOWN: usize = 4;
static H: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Makes the host slot at `at` for the title slot `handle`, which holds a structure view of the
/// top level at `title`: a structure view of the newest top level built there, else of our empty
/// one. What the slot keeps; `None` before [`Ready`] is made (the slot is made null, and made
/// again at the first bind of a program that reads it).
pub(crate) fn show(
    heap: u64,
    raw_handle: u64,
    title: u64,
    location: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> Option<ID3D12Resource> {
    let mut slots = heap_slots();
    let or_insert_with = slots.get_or_insert_with(Slots::default);
    let displayed = or_insert_with.built.get(&title).cloned().or_else(|| {
        made().map(|item| Shown {
            resource: item.empty.clone(),
            gpu: item.empty_gpu,
            span: None,
            holds: None,
        })
    });
    let Some(displayed) = displayed else {
        H[H_UNREADY].fetch_add(1, Ordering::Relaxed);
        let previous = or_insert_with.register_handle(heap, raw_handle, title, None);
        drop(slots);
        if let Some(previous) = previous {
            crate::host::retire(previous);
        }
        return None;
    };
    let descriptor = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                Location: displayed.gpu,
            },
        },
    };
    let host = host()?;
    // SAFETY: a slot of our heap; a structure view names no resource.
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&descriptor), location)
    };
    shows::wrote(location, None, "as a structure's view");
    let resource = displayed.resource.clone();
    // What it showed before goes once the submissions running now have finished.
    let previous = or_insert_with.register_handle(heap, raw_handle, title, Some(displayed));
    drop(slots);
    if let Some(previous) = previous {
        crate::host::retire(previous);
    }
    Some(resource)
}

/// The top level at `dest` was built on `l` into `gpu` (its name), its bytes' span `span`: if
/// the slots of `dest` do not show it yet (its first build), they show it once `l`'s
/// submission has finished ([`Remake`]), the empty top level until then; else they keep what
/// it held before until `l`'s submission has finished ([`SwapShown`]), then swap to the new
/// bottom-level holds and retire the old ones. Deferring the in-place swap avoids dropping or
/// retiring the previous TLAS's BLAS buffers/heaps while lists recorded before `l` executes
/// still trace the old TLAS.
#[inline(never)]
fn shown_built(
    host_list: &HostList,
    destination: u64,
    resource: &ID3D12Resource,
    gpu: u64,
    span: &Option<Arc<Span>>,
    holds: &Option<Arc<Holds>>,
    build_gen: u64,
) -> Option<u64> {
    let token = {
        let mut heap_slots_result = heap_slots();
        let or_insert_with = heap_slots_result.get_or_insert_with(Slots::default);
        if or_insert_with
            .built
            .get(&destination)
            .is_some_and(|value| value.gpu == gpu)
        {
            None
        } else {
            Some(or_insert_with.schedule_pending(destination))
        }
    };
    let Some(token) = token else {
        let span = span.clone();
        let holds = holds.clone();
        host_list.defer_host(move || {
            crate::host::retire(SwapShown {
                dest: destination,
                gpu,
                span: span.clone(),
                holds: holds.clone(),
                build_gen,
            });
        });
        return None;
    };
    let displayed = Shown {
        resource: resource.clone(),
        gpu,
        span: span.clone(),
        holds: holds.clone(),
    };
    host_list.defer_host(move || {
        H[H_RETIRED].fetch_add(1, Ordering::Relaxed);
        crate::host::retire(Remake {
            dest: destination,
            token,
            shown: Some(displayed.clone()),
            build_gen,
        });
    });
    Some(token)
}

/// Clears `prev_holds` and `prev_span` on `MAP[dest]` when `entry.build_gen == build_gen`,
/// retiring any taken references outside the `MAP` lock.
fn clear_prev_for_gen(destination: u64, build_gen: u64) {
    let previous = map().as_mut().and_then(|value| {
        let record = value.get_mut(&destination)?;
        (record.build_gen == build_gen).then(|| (record.prev_holds.take(), record.prev_span.take()))
    });
    if let Some((Some(old), span)) = previous {
        crate::host::retire((old, span));
    } else if let Some((None, Some(span))) = previous {
        crate::host::retire(span);
    }
}

/// Dropped when the submission that rebuilt an in-place top level has finished:
/// swaps `HEAP_SLOTS` to the new BLAS holds/span, retires the previous ones behind
/// any still-in-flight submissions, and releases `prev_holds`/`prev_span` on `MAP[dest]`.
struct SwapShown {
    dest: u64,
    gpu: u64,
    span: Option<Arc<Span>>,
    holds: Option<Arc<Holds>>,
    build_gen: u64,
}

impl Drop for SwapShown {
    fn drop(&mut self) {
        let mut retired_holds = Vec::new();
        let mut retired_spans = Vec::new();
        if let Some(s) = heap_slots().as_mut()
            && s.built
                .get(&self.dest)
                .is_some_and(|value| value.gpu == self.gpu)
        {
            let displayed = s.built.get_mut(&self.dest).into_iter().chain(
                s.by_handle
                    .values_mut()
                    .filter(|(t, _, _, _)| *t == self.dest)
                    .filter_map(|(_, _, current_time, _)| current_time.as_mut()),
            );
            for current_time in displayed.filter(|this_displayed| this_displayed.gpu == self.gpu) {
                if let Some(previous) = mem::replace(&mut current_time.holds, self.holds.clone()) {
                    retired_holds.push(previous);
                }
                if let Some(previous) = mem::replace(&mut current_time.span, self.span.clone()) {
                    retired_spans.push(previous);
                }
            }
        }
        clear_prev_for_gen(self.dest, self.build_gen);
        for retired_hold in retired_holds {
            crate::host::retire(retired_hold);
        }
        for retired_span in retired_spans {
            crate::host::retire(retired_span);
        }
    }
}

/// Dropped when the submission that builds a top level has finished: the slots of `dest` show it,
/// unless its pending publication token was cancelled by a subsequent refusal or end.
struct Remake {
    dest: u64,
    token: u64,
    shown: Option<Shown>,
    build_gen: u64,
}

impl Drop for Remake {
    fn drop(&mut self) {
        let Some(displayed) = self.shown.take() else {
            return;
        };
        H[H_RUN].fetch_add(1, Ordering::Relaxed);
        let (cancelled_shown, old_built, handles): (Option<Shown>, Option<Shown>, Vec<u64>) = {
            let mut heap_slots_result = heap_slots();
            let or_insert_with = heap_slots_result.get_or_insert_with(Slots::default);
            if !or_insert_with.take_pending(self.dest, self.token) {
                (Some(displayed), None, Vec::new())
            } else {
                let gpu = displayed.gpu;
                let previous = or_insert_with.built.insert(self.dest, displayed);
                let handles = or_insert_with
                    .by_handle
                    .iter()
                    .filter(|(_, (title, _, current_time, _))| {
                        *title == self.dest
                            && current_time
                                .as_ref()
                                .is_none_or(|this_current_time| this_current_time.gpu != gpu)
                    })
                    .map(|(&h, _)| h)
                    .collect();
                (None, previous, handles)
            }
        };
        if let Some(displayed) = cancelled_shown {
            crate::host::retire(displayed);
            return;
        }
        if let Some(previous) = old_built {
            crate::host::retire(previous);
        }
        clear_prev_for_gen(self.dest, self.build_gen);
        for raw_handle in handles {
            if descriptor::structure_view_at(raw_handle) == Some(self.dest) {
                descriptor::remake(raw_handle, By::Write);
            }
        }
    }
}

/// Invalidates stale heap descriptors and `built` state for a refused TLAS at `dest`, cancelling
/// all pending `Remake` publication tokens for `dest`. Active heap slots are remade to the empty
/// TLAS. Must be called with no `MAP` lock held.
fn invalidate_refused_tlas(destination: u64) {
    let (displayed, handles): (Option<Shown>, Vec<u64>) = {
        let mut heap_slots_result = heap_slots();
        let Some(this_heap_slots_result) = heap_slots_result.as_mut() else {
            return;
        };
        this_heap_slots_result.cancel_pending(destination);
        let previous = this_heap_slots_result.built.remove(&destination);
        let handles = this_heap_slots_result
            .by_handle
            .iter()
            .filter(|(_, (title, _, _, _))| *title == destination)
            .map(|(&h, _)| h)
            .collect();
        (previous, handles)
    };
    if let Some(previous) = displayed {
        crate::host::retire(previous);
    }
    for raw_handle in handles {
        if descriptor::structure_view_at(raw_handle) == Some(destination) {
            descriptor::remake(raw_handle, By::Write);
        }
    }
}

/// Removes staging post-build compaction slots belonging to a refused build so
/// `size_copied` never publishes a stale compacted size from an earlier build.
fn invalidate_post_slots(posts: &[u64]) {
    if posts.is_empty() {
        return;
    }
    let mut slots = SLOTS.lock().unwrap_or_else(|error| error.into_inner());
    for &destination in posts {
        slots.remove(&destination);
    }
}

/// At a bind of a program that picks structures from the view heap (`shader_replace`, a
/// `.views` file's `heap` line) on `list`: the slots made before the host side was ready are
/// made, and the list keeps what every slot shows and the structure at its title address now
/// (an in-place rebuild changes what a top level holds). False before [`Ready`] is made: the
/// dispatch is dropped (counted for `hash`).
pub(crate) fn heap_structures(host_list: &HostList, hash: &str) -> bool {
    if made().is_none() {
        count(hash, P_DROPPED);
        return false;
    }
    host_list.note_rt_read();
    H[H_DISPATCHES].fetch_add(1, Ordering::Relaxed);
    let unmade: Vec<(u64, u64)> = heap_slots()
        .as_ref()
        .map(|item| {
            item.by_handle
                .iter()
                .filter_map(|(&raw_handle, (title, _, displayed, _))| {
                    displayed.is_none().then_some((raw_handle, *title))
                })
                .collect()
        })
        .unwrap_or_default();
    for (raw_handle, title) in unmade {
        if descriptor::structure_view_at(raw_handle) == Some(title) {
            descriptor::remake(raw_handle, By::Write);
        }
    }
    let mut titles: Vec<u64> = Vec::new();
    let mut displayed = 0usize;
    if let Some(s) = heap_slots().as_ref() {
        for (title, _, current_time, _) in s.by_handle.values() {
            if let Some(current_time) = current_time {
                displayed += 1;
                host_list.keep(&current_time.resource);
                keep_span(host_list, &current_time.span);
                if let Some(holds) = &current_time.holds {
                    keep_holds(host_list, holds);
                }
            }
            if !titles.contains(title) {
                titles.push(*title);
            }
        }
    }
    if let Some(m) = map_read().as_ref() {
        for title in &titles {
            if let Some(s) = m.get(title).filter(|item| item.top) {
                host_list.keep(&s.resource);
                keep_span(host_list, &s.span);
                if let Some(holds) = &s.holds {
                    keep_holds(host_list, holds);
                }
            }
        }
    }
    if displayed == 0 {
        H[H_NONE_SHOWN].fetch_add(1, Ordering::Relaxed);
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                hash,
                "host ray tracing: a program that picks structures from the view heap is dispatched while no heap slot \
                 shows a structure: a slot its records name holds no structure view of the layer's"
            );
        });
    }
    true
}

/// The slots showing a host top level and the empty one, and the [`H`] counts.
#[cfg(feature = "diagnostics")]
fn heap_counts() -> [u64; 7] {
    let (mut host, mut empty) = (0u64, 0u64);
    let empty_gpu = made().map(|item| item.empty_gpu);
    if let Some(s) = heap_slots().as_ref() {
        for (_, _, current_time, _) in s.by_handle.values() {
            match current_time {
                Some(this_current_time) if Some(this_current_time.gpu) == empty_gpu => empty += 1,
                Some(_) => host += 1,
                None => {}
            }
        }
    }
    let callback = |number: usize| H[number].load(Ordering::Relaxed);
    [
        host,
        empty,
        callback(H_RETIRED),
        callback(H_RUN),
        callback(H_UNREADY),
        callback(H_DISPATCHES),
        callback(H_NONE_SHOWN),
    ]
}

/// The pool's address ([`SLOT_POOL`]); `None` before [`Ready`] is made.
pub(crate) fn pool() -> Option<u64> {
    opt::pool_asked();
    Some(made()?.copies.gpu)
}

/// The host address of the sites' counters (`velo_shader::emit::sites::SLOT_RT_COUNTS`).
pub(crate) fn counters() -> Option<u64> {
    made().map(|item| item.counts_gpu)
}

/// A listed program bound with its walks (its translation without queries).
pub(crate) fn walks_bound(hash: &str) {
    count(hash, P_WALKS_BOUND);
    if opt::said_here(opt::SAID_BOUND, hash) {
        return;
    }
    static SAID: RwLock<Vec<String>> = RwLock::new(Vec::new());
    if SAID
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .any(|this_said| this_said == hash)
    {
        return;
    }
    let mut said = SAID.write().unwrap_or_else(|error| error.into_inner());
    if !said.iter().any(|this_said| this_said == hash) {
        said.push(hash.to_owned());
        tracing::warn!(
            hash,
            "host ray tracing: a program with query sites runs with its walks (its translation says why)"
        );
    }
}

/// A program that reads title memory by address and traces no host structure is bound for a
/// dispatch: one of the title's programs with a node test that is neither in the site table
/// nor replaced, whose walks read title memory where nothing
/// builds a structure. The first of each program is said once; diagnostics builds count the
/// dispatches by program for the report.
pub(crate) fn walks_unbuilt(hash: &str) {
    if !cfg!(feature = "diagnostics") && opt::said_here(opt::SAID_UNBUILT, hash) {
        return;
    }
    {
        static SAID: RwLock<Vec<String>> = RwLock::new(Vec::new());
        if !SAID
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .any(|this_said| this_said == hash)
        {
            let mut said = SAID.write().unwrap_or_else(|error| error.into_inner());
            if !said.iter().any(|this_said| this_said == hash) {
                said.push(hash.to_owned());
                tracing::warn!(
                    hash,
                    "host ray tracing: a program runs with its walks of the console's structures, which nothing builds"
                );
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let mut unbuilt = UNBUILT.lock().unwrap_or_else(|error| error.into_inner());
        match unbuilt
            .iter_mut()
            .find(|this_unbuilt| this_unbuilt.0 == hash)
        {
            Some(this_unbuilt) => this_unbuilt.1 += 1,
            None => unbuilt.push((hash.to_owned(), 1)),
        }
    }
}

/// [`walks_unbuilt`]'s dispatches since the last report: program, count.
#[cfg(feature = "diagnostics")]
static UNBUILT: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

// ---- the hooks ----

/// Reads a `T` of title memory (fast in-place read with VEH fault backstop,
/// falling back to `host::read_into` only on fault — avoids thousands of
/// `ReadProcessMemory` kernel syscalls per frame reading CPU-side RT structs).
#[inline]
fn read<T: Copy + Default>(location: u64) -> Option<T> {
    if let Some(v) = opt::windowed(location) {
        return Some(v);
    }
    if location < 0x1_0000 {
        return None;
    }
    let mut v = T::default();
    // SAFETY: `v` is plain data of that many bytes.
    let raw_bytes = unsafe { slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    if safecopy::copy_known(
        location as *const u8,
        raw_bytes.as_mut_ptr(),
        raw_bytes.len(),
    ) {
        return Some(v);
    }
    crate::host::read_into(location as *const u8, raw_bytes).then_some(v)
}

/// One structure of a call, as the host builds it.
struct Job {
    dest: u64,
    top: bool,
    flags: u32,
    count: u32,
    /// Bottom level: the geometry descriptions (host addresses).
    geometries: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    /// Bottom level: packed index buffers to decode (geometry, source, triangles, corner swap).
    decodes: Vec<(usize, (u64, u64), u32, bool)>,
    /// Cache keys aligned 1:1 with `decodes` for `ALLOW_UPDATE` / `PERFORM_UPDATE` BLASes.
    decode_keys: Vec<DecodedIbKey>,
    /// Cached decoded index-buffer resource retained through the BLAS build/update.
    cached_ibs: Option<Arc<CachedDecodedIbs>>,
    /// Bottom level: quantised positions (vertex format 16) to decode (geometry, source of the
    /// header and vertices, vertices, stride).
    positions: Vec<(usize, (u64, u64), u32, u32)>,
    /// Bottom level: each geometry's 3x4 transform (geometry, title address, its 48 bytes as
    /// read at the call), put in the list's upload memory where the build reads it
    /// ([`place_transforms`]). The title writes a transform only where it makes the record
    /// that holds it (`rt_MakeBvhRecord_Prebuild`, `rt_make_blob_bvh_record`,
    /// `rt_bvh_record_copy`), before it hands the record to the call, in memory of the
    /// coherent heap no object holds; nothing on the GPU but the builder reads it.
    transforms: Vec<(usize, u64, [u32; 12])>,
    /// Top level: the title's instance array (host address, its bias from 16 bytes, optional UAV-capable copy resource).
    instances: Option<(u64, u32, Option<ID3D12Resource>)>,
    /// Top level: its instance array's range ([`instance_array`]).
    array: Option<Arc<Range>>,
    /// The host's sizes of the structure, built in full ([`size_job`]).
    info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    /// A build's: the [`Block`] its destination lies in ([`placed`]). `None` for a rehydrate's
    /// (a prebuilt structure, in a [`Slab`]).
    block: Option<ID3D12Resource>,
    /// A build's in a reserved block: the span of its destination's bytes, and the bytes it was
    /// taken for ([`placed`]).
    span: Option<(Arc<Span>, u64)>,
    /// A build's: its range of the title's scratch buffer, the host address and the bytes
    /// ([`title_scratch`]). `None` for a rehydrate's: the title gives a rehydrate no scratch,
    /// and the layer's own is used.
    scratch: Option<(u64, u64)>,
    scratch_buffer: Option<ID3D12Resource>,
    /// Where the title asks for the structure's compacted size (its post-build
    /// descriptions' destinations).
    posts: Vec<u64>,
    /// True when `built()` refused this job early (`placed()` or `title_scratch()` failed)
    /// while preserving its exact ordered position, level, destination, and post-build targets
    /// for `record_jobs()` ordered refusal handling (P0-RT2).
    early_refused: bool,
    own_compaction: bool,
    ptlas_fallback: bool,
    unplaced: bool,
    /// Top level: the title's instance descriptions as read at the call, for the report.
    #[cfg(feature = "diagnostics")]
    described: Vec<[u32; 16]>,
    /// Bottom level: where each geometry's triangles are in title memory, for the report.
    #[cfg(feature = "diagnostics")]
    sources: Vec<Source>,
}

/// In place of the DLL's `BuildRaytracingAccelerationStructureBatched2X(list, count, descs)`:
/// the title's asks for compacted sizes (the descriptions' post-build information) are
/// answered from the host structures.
///
/// Each structure is built at its destination, in the block of the title's structure memory
/// it lies in, when its host size fits the range the title gave it ([`placed`], decided here,
/// where no lock of the layer is held: the arena's entries take a lock of the title's), with
/// the scratch the title gave it ([`title_scratch`]).
pub(crate) fn built(list: usize, total: u32, descriptors: *const u8) {
    let Some(prepared) = ready() else { return };
    C[C_CALL_BUILDS].fetch_add(1, Ordering::Relaxed);
    let total = u64::from(total.min(4096));
    // The call's descriptions in one read ([`Records`]).
    let records = Records::read(descriptors as u64, total);
    // Every description's scratch address (+0x28): each build's range ends where the next of
    // the call begins.
    let scratches: Vec<u64> = (0..total)
        .map(|index| records.u64(index, 0x28).unwrap_or(0))
        .collect();
    let ordered_scratches = ordered_scratch_addresses(&scratches);
    let mut tasks = Vec::new();
    for index in 0..total {
        let d = descriptors as u64 + index * 80;
        let Some(destination) = records.u64(index, 0).filter(|&item| item != 0) else {
            continue;
        };
        let posts = post_asks(records.u32(index, 0x30), records.u64(index, 0x38));
        if let Some(mut task) = job(destination, d + 8) {
            task.posts = posts;
            size_job(prepared, &mut task);
            if task.early_refused {
                tasks.push(task);
                continue;
            }
            // Persistent TLAS (`VELO_PTLAS=1`): fail closed to a normal non-ALLOW_UPDATE full
            // build BEFORE `placed_with_hint` if the destination room cannot fit ALLOW_UPDATE.
            if prepared.ptlas_instances_pass().is_some()
                && task.top
                && task.flags & 0x20 == 0
                && range_at(destination).is_some_and(|(_, space_left, _)| {
                    space_left > 0 && space_left < task.info.ResultDataMaxSizeInBytes
                })
            {
                size_job_with(prepared, &mut task, false);
                task.ptlas_fallback = true;
                ptlas::record_size_fallback();
                if task.early_refused {
                    tasks.push(task);
                    continue;
                }
            }
            // An update writes where its source stands and needs the source's bytes (D3D12: "the
            // memory requirement for the output acceleration structure is the same as in the
            // input"), not a full build's: the title updates a compacted structure in the range
            // it allocated at the compacted size. An update with no structure to update is made
            // a full build ([`record_jobs`]) and needs a full build's.
            let standing = (task.flags & 0x20 != 0)
                .then(|| {
                    map_read()
                        .as_ref()
                        .and_then(|value| value.get(&destination))
                        .filter(|item| item.top == task.top && item.updatable)
                        .map(|item| (item.size, item.lease.is_some()))
                })
                .flatten();
            let (need, existing_in_slab, subject) = match standing {
                Some((size, in_slab)) => (size, in_slab, "an update"),
                None if task.flags & 0x20 != 0 => (
                    task.info.ResultDataMaxSizeInBytes,
                    false,
                    "an update with no structure, a full build",
                ),
                None => (task.info.ResultDataMaxSizeInBytes, false, "a build"),
            };
            let Some(placement) = placed_with_hint(
                destination,
                need,
                task.top,
                existing_in_slab,
                subject,
                false,
            ) else {
                mark_job_early_refused(&mut task);
                task.unplaced = true;
                tasks.push(task);
                continue;
            };
            let Some((scratch_gpu, scratch_bytes, scratch_buffer)) = title_scratch(
                destination,
                scratches[index as usize],
                &ordered_scratches,
                false,
            ) else {
                mark_job_early_refused(&mut task);
                tasks.push(task);
                continue;
            };
            if prepared.ptlas_instances_pass().is_some()
                && task.top
                && task.flags & 0x20 == 0
                && !task.ptlas_fallback
                && (scratch_bytes < task.info.UpdateScratchDataSizeInBytes
                    || scratch_bytes < task.info.ScratchDataSizeInBytes)
            {
                size_job_with(prepared, &mut task, false);
                task.ptlas_fallback = true;
                ptlas::record_size_fallback();
                if task.early_refused {
                    tasks.push(task);
                    continue;
                }
            }
            if let Placement::Block(block, span) = placement {
                task.block = Some(block);
                task.span = span.map(|this_span| (this_span, need));
            }
            task.scratch = Some((scratch_gpu, scratch_bytes));
            task.scratch_buffer = Some(scratch_buffer);
            tasks.push(task);
        }
    }
    record(list, tasks, false);
}

/// The scratch the title gave the build of the structure at `dest`: its address `at` in the
/// title's scratch buffer (`rt_BuildBvhBatch_dup` hands each build of a batch the next range
/// of it, on 256 bytes, of the size its prebuild returned, the host's), as the host address
/// of the buffer's copy, and the bytes to the next build's range in the same call (`all`, the
/// sorted scratch addresses) or to the buffer's end. The title's buffer is memory the card
/// owns (`gbuf_new_rw_transient`: the alias pool or the write-combined heap), whose copy is a
/// buffer in the card's memory with unordered access that nothing copies in or out
/// (`crate::shadow`, `owned_copy`), kept by the list it is used on; between batches that
/// reuse the buffer the title puts an unordered access barrier, as on the console. Refused,
/// counted (the record at `dest` ends), when the description names no scratch, the address
/// is in no memory the card owns, or its host address is not on 256 bytes.
fn mark_job_early_refused(task: &mut Job) {
    task.early_refused = true;
    task.decodes.clear();
    task.decode_keys.clear();
    task.positions.clear();
    task.transforms.clear();
    task.instances = None;
    task.block = None;
    task.span = None;
    task.scratch = None;
}

pub(crate) fn takes_post_size(duplicate: &Shadow, destination: u64) -> bool {
    duplicate.left(destination) >= 8
        && (!duplicate.owned() || duplicate.gut())
        && !duplicate.uploaded()
}

fn title_scratch(
    destination: u64,
    at: u64,
    everything: &[u64],
    evict_now: bool,
) -> Option<(u64, u64, ID3D12Resource)> {
    let refuse = |reason: usize| {
        C[reason].fetch_add(1, Ordering::Relaxed);
        if evict_now {
            map().as_mut().and_then(|value| gone(value, destination));
        }
        None
    };
    if at == 0 {
        return refuse(C_SCRATCH_NONE);
    }
    let Some(duplicate) = shadow::find(at, 1).filter(|item| item.owned()) else {
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                "host ray tracing: a build's scratch is not in memory the card owns; refused"
            );
        });
        return refuse(C_SCRATCH_NOT_OWNED);
    };
    let left = duplicate.left(at);
    let span = scratch_range(everything, at, left);
    let gpu = duplicate.gpu(at);
    // D3D12 wants a build's scratch on 256 bytes; the title's are (its cursor steps by 256 from
    // its buffer's start), so the host's are when the copy begins where the title's buffer does.
    if !gpu.is_multiple_of(256) {
        return refuse(C_SCRATCH_UNALIGNED);
    }
    let buffer = duplicate.buffer.clone();
    COPIES.with(|c| c.borrow_mut().push((duplicate, at, span)));
    Some((gpu, span, buffer))
}

fn ordered_scratch_addresses(addresses: &[u64]) -> Cow<'_, [u64]> {
    if addresses.is_sorted() {
        return Cow::Borrowed(addresses);
    }
    let mut sorted = addresses.to_vec();
    sorted.sort_unstable();
    Cow::Owned(sorted)
}

fn scratch_range(sorted: &[u64], location: u64, left: u64) -> u64 {
    let later = sorted.partition_point(|&address| address <= location);
    sorted
        .get(later)
        .map_or(left, |&following| (following - location).min(left))
}

/// A call's 80-byte build descriptions at `at`, read in one go: their fields are taken from
/// those bytes, or, where the whole could not be read, each read alone as it is wanted.
struct Records {
    at: u64,
    words: Option<Vec<u64>>,
}

impl Records {
    fn read(location: u64, total: u64) -> Self {
        let mut data_words = vec![0u64; (total * 10) as usize];
        // SAFETY: plain data of that many bytes.
        let raw_bytes = unsafe {
            slice::from_raw_parts_mut(data_words.as_mut_ptr().cast::<u8>(), data_words.len() * 8)
        };
        let read = location >= 0x1_0000
            && !raw_bytes.is_empty()
            && ((perf_flags::rt_fast_read()
                && safecopy::copy_known(
                    location as *const u8,
                    raw_bytes.as_mut_ptr(),
                    raw_bytes.len(),
                ))
                || crate::host::read_into(location as *const u8, raw_bytes));
        Records {
            at: location,
            words: read.then_some(data_words),
        }
    }

    /// The `u64` at `off` (on 8 bytes) of description `i`.
    fn u64(&self, number: u64, off: u64) -> Option<u64> {
        match &self.words {
            Some(w) => w.get((number * 10 + off / 8) as usize).copied(),
            None => read::<u64>(self.at + number * 80 + off),
        }
    }

    /// The `u32` at `off` (on 4 bytes) of description `i`.
    fn u32(&self, number: u64, off: u64) -> Option<u32> {
        match &self.words {
            Some(_) => self
                .u64(number, off & !7)
                .map(|item| (item >> (8 * (off & 4))) as u32),
            None => read::<u32>(self.at + number * 80 + off),
        }
    }
}

/// The compacted-size asks of an 80-byte build description, by its post-build descriptions'
/// count (+0x30) and pointer (+0x38) (each D3D12's 16 bytes, the destination then the info
/// type); none where either could not be read. Asks of another type are counted and not
/// answered (the first of each type said once).
fn post_asks(n: Option<u32>, location: Option<u64>) -> Vec<u64> {
    let (Some(n), Some(location)) = (n, location) else {
        return Vec::new();
    };
    let mut asks = Vec::new();
    for index in 0..u64::from(n.min(16)) {
        // The destination and the info type, in one read.
        let Some([low, high, kind]) = read::<[u32; 3]>(location + index * 16) else {
            continue;
        };
        let dest = u64::from(low) | u64::from(high) << 32;
        if dest == 0 {
            continue;
        }
        if kind == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE.0 as u32 {
            C[C_POST_ASKED].fetch_add(1, Ordering::Relaxed);
            asks.push(dest);
            continue;
        }
        C[C_POST_OTHER_TYPE].fetch_add(1, Ordering::Relaxed);
        static SAID: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|error| error.into_inner());
        if !said.contains(&kind) {
            said.push(kind);
            tracing::warn!(
                kind,
                dest = format_args!("{dest:#x}"),
                "host ray tracing: the title asks for post-build information of a type other \
                 than the compacted size; not answered"
            );
        }
    }
    asks
}

const AMD_VENDOR_ID: u32 = 0x1002;
const INTEL_VENDOR_ID: u32 = 0x8086;

/// Whether to compact rehydrated static bottom levels after their build.
pub(crate) fn own_compaction() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&enabled) = ON.get() {
        return enabled;
    }
    let raw_value = env::var("VELO_RT_OWN_COMPACTION").ok();
    let dedicated = heaps::dedicated();
    let vendor_id = crate::host::host_if_initialized()
        .and_then(|value| value.is_amd().then_some(AMD_VENDOR_ID));
    if dedicated == 0 {
        return own_compaction_without_dedicated_memory(&ON, raw_value.as_deref());
    }
    *ON.get_or_init(|| {
        let on = switch_or(raw_value.as_deref(), vendor_id != Some(AMD_VENDOR_ID));
        tracing::info!(
            on,
            amd = vendor_id == Some(AMD_VENDOR_ID),
            "host ray tracing: static BLAS compaction (VELO_RT_OWN_COMPACTION)"
        );
        on
    })
}

#[cold]
#[inline(never)]
fn own_compaction_without_dedicated_memory(
    once_lock: &OnceLock<bool>,
    contents: Option<&str>,
) -> bool {
    let Some(host) = crate::host::host_if_initialized() else {
        return switch_or(contents, false);
    };
    *once_lock.get_or_init(|| switch_or(contents, !host.is_amd()))
}

fn parse_switch_word(contents: Option<&str>) -> Option<bool> {
    match contents
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("1" | "on" | "true" | "yes") => Some(true),
        Some("0" | "off" | "false" | "no") => Some(false),
        _ => None,
    }
}

/// A switch's value read from the environment, `default` when unset or not a switch word.
fn switch_or(contents: Option<&str>, default: bool) -> bool {
    parse_switch_word(contents).unwrap_or(default)
}

#[cfg(test)]
#[test]
fn static_compaction_respects_explicit_overrides() {
    for unset in [None, Some(" "), Some("typo")] {
        assert!(switch_or(unset, true));
        assert!(!switch_or(unset, false));
    }
    for off in ["0", "off", " false ", "NO"] {
        assert!(!switch_or(Some(off), true));
    }
    for enabled in ["1", "on", " true ", "YES"] {
        assert!(switch_or(Some(enabled), false));
    }
}

#[cfg(test)]
#[test]
fn pre_tlas_guard_vendor_defaults_and_state_transitions() {
    assert!(names_unbuilt(Some(0x3_b214_0000)));
    assert!(!names_unbuilt(Some(0)));
    assert!(!names_unbuilt(None));

    // Vendor defaults: ON for AMD (0x1002) and Intel (0x8086); OFF for NVIDIA (0x10de), WARP, unknown.
    for unset in [None, Some(""), Some("auto"), Some(" AUTO "), Some("typo")] {
        assert!(
            drops_unbuilt_for(unset, Some(AMD_VENDOR_ID)),
            "AMD {unset:?}"
        );
        assert!(
            drops_unbuilt_for(unset, Some(INTEL_VENDOR_ID)),
            "Intel {unset:?}"
        );
        assert!(!drops_unbuilt_for(unset, Some(0x10de)), "NVIDIA {unset:?}");
        assert!(!drops_unbuilt_for(unset, Some(0x1414)), "WARP {unset:?}");
        assert!(!drops_unbuilt_for(unset, None), "None {unset:?}");
    }
    // Explicit env overrides win for every vendor.
    for vendor in [
        Some(AMD_VENDOR_ID),
        Some(INTEL_VENDOR_ID),
        Some(0x10de),
        None,
    ] {
        for enabled in ["1", "on", " true ", "YES"] {
            assert!(
                drops_unbuilt_for(Some(enabled), vendor),
                "{vendor:?} {enabled}"
            );
        }
        for off in ["0", "off", " false ", "NO"] {
            assert!(!drops_unbuilt_for(Some(off), vendor), "{vendor:?} {off}");
        }
    }

    // State transition: before TLAS is built, AMD/Intel drop named views; null views keep empty TLAS;
    // once TLAS is built, all vendors bind the host TLAS.
    let tlas = Some(0x3_b214_0000);
    assert_eq!(
        resolve_structure_action(false, tlas, true),
        StructureAction::DropUnbuilt
    );
    assert_eq!(
        resolve_structure_action(false, tlas, false),
        StructureAction::BindEmpty
    );
    assert_eq!(
        resolve_structure_action(false, Some(0), true),
        StructureAction::BindEmpty
    );
    assert_eq!(
        resolve_structure_action(false, None, true),
        StructureAction::BindEmpty
    );
    assert_eq!(
        resolve_structure_action(true, tlas, true),
        StructureAction::BindHost
    );
    assert_eq!(
        resolve_structure_action(true, tlas, false),
        StructureAction::BindHost
    );
}

#[cfg(test)]
#[test]
fn spare_slabs_default_to_four_and_are_capped() {
    assert_eq!(parse_spare_slabs(None), 4);
    assert_eq!(parse_spare_slabs(Some("x")), 4);
    assert_eq!(parse_spare_slabs(Some("0")), 0);
    assert_eq!(parse_spare_slabs(Some(" 6 ")), 6);
    assert_eq!(parse_spare_slabs(Some("999")), 32);
}

/// A submitted owned build: (title address, original lease, recording generation).
type PendingCompact<L> = (u64, Weak<L>, u64);
static PENDING_COMPACT: Mutex<VecDeque<PendingCompact<Lease>>> = Mutex::new(VecDeque::new());

const COMPACT_STATIC_EVERY: u64 = 4;
const COMPACT_STATIC_MAX_BYTES: u64 = 16 << 20;
const COMPACT_STATIC_MAX_COUNT: usize = 64;

/// Candidate entry ready to be compacted: `(title_addr, old_lease, expected_record_id, compact_len)`.
type ReadyCompact<L> = (u64, Arc<L>, u64, u64);
/// Recorded compaction copy awaiting submission + GPU flight landing:
/// `(title_addr, old_lease, expected_record_id, new_lease)`.
type CompactCopy<L> = (u64, Arc<L>, u64, Arc<L>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompactEligibility {
    /// Compaction is ready with `(expected_record_id, 256B-aligned destination size)`.
    Ready(u64, u64),
    /// Entry is still valid and eligible, but post-build size or submission isn't ready yet.
    Waiting,
    /// Entry is no longer eligible (removed, rebuilt, already compacted, or saves < 256 B).
    Discard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompactCommitOutcome {
    /// `MAP[at]` still held `old_lease` and was swapped to `new_lease`.
    Swapped,
    /// `MAP[at]` currently holds a newer unsubmitted provisional recording; drop `new_lease`
    /// and re-queue `old_lease` in case the provisional recording cancels and restores it.
    RequeueProvisional,
    /// `MAP[at]` was removed or replaced by a newer committed structure; skip stale compaction.
    SkippedStale,
}

fn requeue_pending_front<L>(
    queue: &Mutex<VecDeque<PendingCompact<L>>>,
    mut entries: VecDeque<PendingCompact<L>>,
) {
    if entries.is_empty() {
        return;
    }
    let mut waiting = queue.lock().unwrap_or_else(|error| error.into_inner());
    entries.append(&mut waiting);
    *waiting = entries;
}

fn requeue_pending_back<L>(
    queue: &Mutex<VecDeque<PendingCompact<L>>>,
    entries: impl IntoIterator<Item = PendingCompact<L>>,
) {
    let mut waiting = queue.lock().unwrap_or_else(|error| error.into_inner());
    waiting.extend(entries);
}

fn partition_pending_compactions<L>(
    waiting: &mut VecDeque<PendingCompact<L>>,
    source_size: impl Fn(&L) -> u64,
    mut classify: impl FnMut(u64, &Arc<L>, u64) -> CompactEligibility,
) -> (Vec<ReadyCompact<L>>, VecDeque<PendingCompact<L>>) {
    let mut output = Vec::new();
    let mut raw_bytes = 0;
    let mut retained = VecDeque::with_capacity(waiting.len());
    let mut visited: HashSet<_> = HashSet::with_capacity(waiting.len());
    while let Some((location, weak, generation)) = waiting.pop_front() {
        let Some(old_lease) = weak.upgrade() else {
            continue;
        };
        if !visited.insert((location, Arc::as_ptr(&old_lease) as usize, generation)) {
            continue;
        }
        match classify(location, &old_lease, generation) {
            CompactEligibility::Ready(expected_record_id, compact_length) => {
                let size = source_size(&old_lease);
                if size > COMPACT_STATIC_MAX_BYTES {
                    continue;
                }
                if output.len() < COMPACT_STATIC_MAX_COUNT
                    && size <= COMPACT_STATIC_MAX_BYTES - raw_bytes
                {
                    raw_bytes += size;
                    output.push((location, old_lease, expected_record_id, compact_length));
                } else {
                    retained.push_back((location, weak, generation));
                }
            }
            CompactEligibility::Waiting => retained.push_back((location, weak, generation)),
            CompactEligibility::Discard => {}
        }
    }
    (output, retained)
}

fn take_ready_compactions<L>(
    queue: &Mutex<VecDeque<PendingCompact<L>>>,
    mut inspect: impl FnMut(
        &mut VecDeque<PendingCompact<L>>,
    ) -> Option<(Vec<ReadyCompact<L>>, VecDeque<PendingCompact<L>>)>,
) -> Vec<ReadyCompact<L>> {
    let mut waiting = mem::take(&mut *queue.lock().unwrap_or_else(|error| error.into_inner()));
    if waiting.is_empty() {
        return Vec::new();
    }
    match inspect(&mut waiting) {
        Some((prepared, retained)) => {
            requeue_pending_front(queue, retained);
            prepared
        }
        None => {
            // Preserve the taken queue on early exit (e.g. `MAP` is `None`).
            requeue_pending_front(queue, waiting);
            Vec::new()
        }
    }
}

fn allocate_compact_copies<L>(
    prepared: Vec<ReadyCompact<L>>,
    queue: &Mutex<VecDeque<PendingCompact<L>>>,
    mut allocation: impl FnMut(u64) -> Option<L>,
) -> Vec<CompactCopy<L>> {
    let mut copies = Vec::with_capacity(prepared.len());
    let mut requeue = VecDeque::new();
    let mut items = prepared.into_iter();
    while let Some((location, old_lease, expected_record_id, compact_length)) = items.next() {
        let Some(new_lease) = allocation(compact_length) else {
            // Re-queue both the failed entry and all remaining ready entries (C-4).
            requeue.push_back((location, Arc::downgrade(&old_lease), expected_record_id));
            for (rem_at, rem_old, rem_generation, _) in items {
                requeue.push_back((rem_at, Arc::downgrade(&rem_old), rem_generation));
            }
            break;
        };
        copies.push((location, old_lease, expected_record_id, Arc::new(new_lease)));
    }
    if !requeue.is_empty() {
        requeue_pending_back(queue, requeue);
    }
    copies
}

/// Owns the reservation, so abandoning a plan or failing to record it
/// releases the unused targets and queues the sources for another pass.
struct CompactPending<L: Send + Sync + 'static> {
    entries: Vec<CompactCopy<L>>,
    requeue_on_cancel: fn(Vec<PendingCompact<L>>),
    on_unmark_compacting: fn(&L),
}

impl<L: Send + Sync + 'static> CompactPending<L> {
    fn new(
        entries: Vec<CompactCopy<L>>,
        requeue_on_cancel: fn(Vec<PendingCompact<L>>),
        on_unmark_compacting: fn(&L),
    ) -> Self {
        Self {
            entries,
            requeue_on_cancel,
            on_unmark_compacting,
        }
    }

    fn take_for_submit(mut self) -> Vec<CompactCopy<L>> {
        mem::take(&mut self.entries)
    }
}

impl<L: Send + Sync + 'static> Drop for CompactPending<L> {
    fn drop(&mut self) {
        let mut requeue = Vec::with_capacity(self.entries.len());
        for (location, old_lease, expected_record_id, new_lease) in self.entries.drain(..) {
            (self.on_unmark_compacting)(&old_lease);
            requeue.push((location, Arc::downgrade(&old_lease), expected_record_id));
            drop(new_lease);
            drop(old_lease);
        }
        if !requeue.is_empty() {
            (self.requeue_on_cancel)(requeue);
        }
    }
}

fn requeue_own_compactions(entries: Vec<PendingCompact<Lease>>) {
    if !entries.is_empty() {
        requeue_pending_back(&PENDING_COMPACT, entries);
    }
}

fn unmark_lease_compacting(lease: &Lease) {
    lease.compacting.fetch_sub(1, Ordering::AcqRel);
}

fn apply_compact_entries<L>(
    entries: Vec<CompactCopy<L>>,
    mut try_swap: impl FnMut(u64, &Arc<L>, u64, Arc<L>) -> (CompactCommitOutcome, Option<Arc<L>>),
    mut on_any_swapped: impl FnMut(usize),
    mut requeue_provisional: impl FnMut(Vec<PendingCompact<L>>),
    mut release_leases: impl FnMut(Vec<Arc<L>>),
) -> usize {
    let mut replaced: Vec<Arc<L>> = Vec::with_capacity(entries.len() * 2);
    let mut provisional: Vec<PendingCompact<L>> = Vec::new();
    let mut swapped = 0usize;
    for (location, old_lease, expected_record_id, new_lease) in entries {
        let (outcome, unused_or_previous) =
            try_swap(location, &old_lease, expected_record_id, new_lease);
        if let Some(lease) = unused_or_previous {
            replaced.push(lease);
        }
        match outcome {
            CompactCommitOutcome::Swapped => swapped += 1,
            CompactCommitOutcome::RequeueProvisional => {
                provisional.push((location, Arc::downgrade(&old_lease), expected_record_id));
            }
            CompactCommitOutcome::SkippedStale => {}
        }
        replaced.push(old_lease);
    }
    if swapped > 0 {
        on_any_swapped(swapped);
    }
    if !provisional.is_empty() {
        requeue_provisional(provisional);
    }
    release_leases(replaced);
    swapped
}

struct SubmittedCompaction {
    sources: Vec<Arc<Lease>>,
    _kept: Vec<Arc<Lease>>,
}

impl Drop for SubmittedCompaction {
    fn drop(&mut self) {
        for source in &self.sources {
            unmark_lease_compacting(source);
        }
    }
}

fn commit_static_compactions(entries: Vec<CompactCopy<Lease>>) {
    let sources = entries
        .iter()
        .map(|(_, source, _, _)| source.clone())
        .collect();
    let mut deferred_requeue: Vec<PendingCompact<Lease>> = Vec::new();
    // A published destination can be removed while its copy is still in flight.
    let mut retained: Vec<_> = entries
        .iter()
        .map(|(_, _, _, destination)| destination.clone())
        .collect();
    {
        let mut map_result = map();
        let _ = apply_compact_entries(
            entries,
            |location, old_lease, expected_record_id, new_lease| {
                let Some(this_map_result) = map_result.as_mut() else {
                    return (CompactCommitOutcome::SkippedStale, Some(new_lease));
                };
                let Some(s) = this_map_result.get_mut(&location) else {
                    return (CompactCommitOutcome::SkippedStale, Some(new_lease));
                };
                if owns_compact_source(s, old_lease, expected_record_id)
                    && s.submitted.load(Ordering::Acquire)
                {
                    C[C_COMPACTED].fetch_add(1, Ordering::Relaxed);
                    C[C_COMPACTED_FROM].fetch_add(s.size, Ordering::Relaxed);
                    C[C_COMPACTED_TO].fetch_add(new_lease.len, Ordering::Relaxed);
                    s.resource = new_lease.resource.clone();
                    s.gpu = new_lease.gpu;
                    s.size = new_lease.len;
                    let previous = s.lease.replace(new_lease);
                    s.compactable = false;
                    s.compacted = None;
                    s.updated = None;
                    s.struct_gen = next_struct_gen();
                    mark_bottom_dirty(location);
                    (CompactCommitOutcome::Swapped, previous)
                } else if !s.top && !s.submitted.load(Ordering::Acquire) {
                    (CompactCommitOutcome::RequeueProvisional, Some(new_lease))
                } else {
                    (CompactCommitOutcome::SkippedStale, Some(new_lease))
                }
            },
            |_| {
                BOTTOMS.fetch_add(1, Ordering::Release);
            },
            |provisional| {
                deferred_requeue = provisional;
            },
            |leases| retained.extend(leases),
        );
    }
    if !deferred_requeue.is_empty() {
        requeue_pending_back(&PENDING_COMPACT, deferred_requeue);
    }
    // On both successful and stale swaps the GPU still holds the ranges
    // it read and wrote. Keep the source reservation until the fence lands.
    crate::host::retire(SubmittedCompaction {
        sources,
        _kept: retained,
    });
}

fn static_compactable(top: bool, updatable: bool, compactable: bool) -> bool {
    !top && !updatable && compactable
}

fn owns_compact_source(structure: &Structure, lease: &Arc<Lease>, generation: u64) -> bool {
    static_compactable(structure.top, structure.updatable, structure.compactable)
        && structure.record_id == generation
        && structure
            .lease
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, lease))
}

fn can_reuse_owned_compact_source(structure: &Structure, recording: u64) -> bool {
    // A different recording must not overwrite a tracked owned-compaction source
    // until its producer has finished. Ordinary slab builds not queued for owned
    // compaction are never read by the static pass and remain immediately reusable.
    structure.record_id == recording
        || !structure.own_compact_tracked
        || structure.top
        || structure.updatable
        || !structure.compactable
        || !own_compaction()
        || structure.compacted.as_ref().is_none_or(|(post, _)| {
            post.producer
                .get()
                .copied()
                .is_some_and(QueueFence::is_complete)
        })
}

fn classify_owned_compaction(
    generation: u64,
    current_generation: u64,
    producer: Option<QueueFence>,
    completed: impl FnOnce(QueueFence) -> bool,
    source_size: u64,
    read_size: impl FnOnce() -> u64,
) -> CompactEligibility {
    if generation != current_generation {
        return CompactEligibility::Discard;
    }
    if !producer.is_some_and(completed) {
        return CompactEligibility::Waiting;
    }
    let raw_value = read_size();
    let Some(size) = raw_value.checked_next_multiple_of(256) else {
        return CompactEligibility::Discard;
    };
    let saving = source_size.saturating_sub(size);
    if size != 0 && saving >= 1024 && saving >= source_size.div_ceil(10) {
        CompactEligibility::Ready(generation, size)
    } else {
        CompactEligibility::Discard
    }
}

/// Planned on the submission thread. Recording only reads the held source
/// generation. Publication is the caller's next step after the DIRECT lists
/// have been accepted and have a fence behind them.
pub(crate) struct StaticCompactions {
    pending: CompactPending<Lease>,
}

#[inline(never)]
pub(crate) fn plan_static_compactions() -> Option<StaticCompactions> {
    if !own_compaction() || !crate::host::started().is_multiple_of(COMPACT_STATIC_EVERY) {
        return None;
    }
    plan_ready_static_compactions(crate::host::finished())
}

fn plan_ready_static_compactions(finished: u64) -> Option<StaticCompactions> {
    let prepared = take_ready_compactions(&PENDING_COMPACT, |waiting| {
        let mapping = map_read();
        let this_map = mapping.as_ref()?;
        Some(partition_pending_compactions(
            waiting,
            |lease| lease.len,
            |location, old_lease, generation| {
                let Some(s) = this_map.get(&location) else {
                    return CompactEligibility::Discard;
                };
                if !s.submitted.load(Ordering::Acquire) && s.record_id != generation {
                    // The predecessor can become current again if the replacement cancels.
                    return CompactEligibility::Waiting;
                }
                if !owns_compact_source(s, old_lease, generation) {
                    return CompactEligibility::Discard;
                }
                if !s.submitted.load(Ordering::Acquire)
                    || old_lease.compacting.load(Ordering::Acquire) != 0
                {
                    return CompactEligibility::Waiting;
                }
                let Some(slot) = &s.compacted else {
                    return CompactEligibility::Discard;
                };
                // The qword belongs to this generation. Wait for both the
                // producer's queue fence and the submission's ordered retirement.
                let visited = slot.0.compact_seen_at.load(Ordering::Acquire);
                if visited == 0 || finished < visited {
                    return CompactEligibility::Waiting;
                }
                classify_owned_compaction(
                    generation,
                    s.record_id,
                    slot.0.producer.get().copied(),
                    QueueFence::is_complete,
                    s.size.min(old_lease.len),
                    || Structure::qword(slot),
                )
            },
        ))
    });
    let mut copies = allocate_compact_copies(prepared, &PENDING_COMPACT, |size| {
        Lease::take_in(SlabPool::Compact, size)
    });
    let rejected = {
        // A full rebuild checks this reservation under the same lock before choosing
        // an in-place lease. Allocation above can race with that rebuild.
        let map_result = map();
        let (reserved, rejected): (Vec<_>, Vec<_>) =
            copies
                .into_iter()
                .partition(|(location, previous, generation, _)| {
                    map_result
                        .as_ref()
                        .and_then(|value| value.get(location))
                        .is_some_and(|value| {
                            owns_compact_source(value, previous, *generation)
                                && value.submitted.load(Ordering::Acquire)
                                && previous
                                    .compacting
                                    .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                                    .is_ok()
                        })
                });
        copies = reserved;
        rejected
    };
    requeue_own_compactions(
        rejected
            .into_iter()
            .map(|(location, previous, generation, _)| {
                (location, Arc::downgrade(&previous), generation)
            })
            .collect(),
    );
    (!copies.is_empty()).then(|| StaticCompactions {
        pending: CompactPending::new(copies, requeue_own_compactions, unmark_lease_compacting),
    })
}

impl StaticCompactions {
    pub(crate) fn record(&self, list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
        let l4 = list.cast::<ID3D12GraphicsCommandList4>()?;
        let copies = &self.pending.entries;
        let mut visited = FastSet::default();
        let pre: Vec<_> = copies
            .iter()
            .flat_map(|(_, previous, _, updated)| [&previous.resource, &updated.resource])
            .filter(|res| visited.insert(res.as_raw() as usize))
            .map(uav_barrier_for)
            .collect();
        // SAFETY: the caller supplies an open DIRECT list. The plan reserves
        // every source and destination range until the copy lands or is abandoned.
        unsafe {
            l4.ResourceBarrier(&pre);
            for (_, previous, _, updated) in copies {
                l4.CopyRaytracingAccelerationStructure(
                    updated.gpu,
                    previous.gpu,
                    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT,
                );
            }
        }
        visited.clear();
        let post: Vec<_> = copies
            .iter()
            .map(|(_, _, _, updated)| &updated.resource)
            .filter(|res| visited.insert(res.as_raw() as usize))
            .map(uav_barrier_for)
            .collect();
        // SAFETY: the destination resources are held by the plan.
        unsafe { l4.ResourceBarrier(&post) };
        Ok(())
    }

    pub(crate) fn commit_and_retire(self) {
        commit_static_compactions(self.pending.take_for_submit());
    }
}

/// In place of the DLL's `RehydrateRaytracingAccelerationStructureBatched2X(list, count, descs,
/// cpu)`: full builds from the descriptions' inputs. Diagnostics builds also count the opaque
/// bits of the dehydrated leaves against the geometries' flags ([`leaf_flags`]).
pub(crate) fn rehydrated(list: usize, total: u32, descriptors: *const u8, cpu: *const u64) {
    let Some(prepared) = ready() else { return };
    C[C_CALL_REHYDRATES].fetch_add(1, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = cpu;
    let mut tasks = Vec::new();
    // (the description's index, its address, its destination)
    let dests: Vec<(u64, u64, u64)> = (0..u64::from(total.min(4096)))
        .filter_map(|index| {
            let d = descriptors as u64 + index * 48;
            read::<u64>(d)
                .filter(|&item| item != 0)
                .map(|destination| (index, d, destination))
        })
        .collect();
    // A rehydrate where a structure stands: the title rehydrates a blob again while its
    // resource is loaded (or names one where its memory was not seen taken back).
    let over = map_read().as_ref().map_or(0, |value| {
        dests
            .iter()
            .filter(|this_dest| value.contains_key(&this_dest.2))
            .count()
    });
    C[C_REHYDRATE_OVER].fetch_add(over as u64, Ordering::Relaxed);
    let auto_compact = own_compaction();
    for (i, d, destination) in dests {
        #[cfg(not(feature = "diagnostics"))]
        let _ = i;
        if let Some(mut task) = job(destination, d + 8) {
            task.flags &= !0x20;
            if auto_compact && !task.top && task.flags & 0x1 == 0 {
                task.own_compaction = task.flags & ALLOW_COMPACTION == 0;
                task.flags |= ALLOW_COMPACTION;
            }
            size_job(prepared, &mut task);
            #[cfg(feature = "diagnostics")]
            leaf_flags(&task, d, cpu as u64, i);
            tasks.push(task);
        }
    }
    record(list, tasks, true);
}

/// Whether a copied static structure can share its source's immutable decoded
/// position range in place instead of copying it through `copies.copy`.
#[inline]
fn can_share_copy_range(from_updatable: bool, dest_has_range: bool) -> bool {
    !from_updatable && !dest_has_range
}

/// Whether an existing destination range in `record_jobs` can be overwritten
/// in place without clobbering another structure sharing that `Arc<Range>`.
#[inline]
fn can_reuse_range_in_place(exclusive: bool, range_length: u64, needed_length: u64) -> bool {
    exclusive && range_length >= needed_length
}

/// In place of the DLL's `CopyRaytracingAccelerationStructure(list, dest, source, mode)`: a
/// copy in the compacting mode (D3D12's, 1) of a source built with `ALLOW_COMPACTION` whose
/// compacted size the card has written compacts the host structure to that size; any other
/// copy is a clone, counted by why. The copy is made at its destination, in its block, when
/// its size fits the range the title gave it ([`placed`]).
pub(crate) fn copied(list: usize, destination: u64, source: u64, mode: u32) {
    let Some(prepared) = ready() else { return };
    const COMPACT: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT.0 as u32;
    C[C_CALL_COPIES].fetch_add(1, Ordering::Relaxed);
    if mode != COMPACT && mode != D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE.0 as u32 {
        C[C_COPY_OTHER_MODE].fetch_add(1, Ordering::Relaxed);
        static SAID: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|error| error.into_inner());
        if !said.contains(&mode) {
            said.push(mode);
            tracing::warn!(
                mode,
                "host ray tracing: a structure copy of a mode other than clone and compact; made as a clone"
            );
        }
    }
    // The compacted size when this copy compacts, read once (the card writes it), and the
    // bytes the copy needs: the map is not held over the title's arena entries ([`placed`]).
    let sized = map_read()
        .as_ref()
        .and_then(|value| value.get(&source))
        .map(|origin| {
            let compact = (mode == COMPACT)
                .then(|| {
                    if !origin.compactable {
                        C[C_COMPACT_UNFLAGGED].fetch_add(1, Ordering::Relaxed);
                        return None;
                    }
                    let compacted_size_result = origin.compacted_size();
                    if compacted_size_result.is_none() {
                        C[C_COMPACT_UNREAD].fetch_add(1, Ordering::Relaxed);
                    }
                    compacted_size_result
                })
                .flatten();
            (
                compact,
                compact.unwrap_or(origin.size),
                origin.top,
                origin.gpu,
            )
        });
    let Some((compact, size, source_top, source_gpu)) = sized else {
        C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
        map().as_mut().and_then(|value| gone(value, destination));
        return;
    };
    // At the destination, in its block, when it fits the range the title gave it.
    let Some(placement) = placed(
        destination,
        size,
        source_top,
        if compact.is_some() {
            "a compaction copy"
        } else {
            "a copy"
        },
        true,
    ) else {
        return;
    };
    let (resource, gpu, span, lease) = match placement {
        Placement::Block(block, span) => (block, destination, span, None),
        Placement::Slab => {
            let Some(lease) = Lease::take(size).map(Arc::new) else {
                map().as_mut().and_then(|value| gone(value, destination));
                return;
            };
            (lease.resource.clone(), lease.gpu, None, Some(lease))
        }
    };
    let finished = list::with_recording(list as This, |l, current_state| {
        let mut map_result = map();
        let or_insert_with = map_result.get_or_insert_with(BTreeMap::new);
        let Some(origin) = or_insert_with.get(&source) else {
            C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
            gone(or_insert_with, destination);
            return;
        };
        let (from_gpu, top, holds) = (origin.gpu, origin.top, origin.holds.clone());
        let (build_flags, geom_signature) = (origin.build_flags, origin.geom_sig);
        // A compacted structure takes updates as its source did (D3D12 keeps in it what an
        // update needs while ALLOW_UPDATE is set, and an update's output needs its input's
        // bytes: the title updates it in place, in the range of the compacted size) and is not
        // compacted again; a clone keeps the source's flags and compacted size.
        let (updatable, compactable, compacted, updated) = match compact {
            Some(_) => (origin.updatable, false, None, None),
            None => (
                origin.updatable,
                origin.compactable,
                origin.compacted.clone(),
                origin.updated.clone(),
            ),
        };
        if let Some(this_compact) = compact {
            C[C_COMPACTED].fetch_add(1, Ordering::Relaxed);
            C[C_COMPACTED_FROM].fetch_add(origin.size, Ordering::Relaxed);
            C[C_COMPACTED_TO].fetch_add(this_compact, Ordering::Relaxed);
        }
        let (from_resource, from_span) = (origin.resource.clone(), origin.span.clone());
        let (from_range, spans) = (
            origin.range.as_ref().map(RangeOwner::arc),
            origin.ranges.clone(),
        );
        let from_updatable = origin.updatable;
        let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else {
            gone(or_insert_with, destination);
            return;
        };
        // Sizing and recording take separate map locks. Never use a replacement
        // source with a destination sized for the previous structure.
        if origin.gpu != source_gpu
            || origin.top != source_top
            || compact.unwrap_or(origin.size) != size
            || (compact.is_some() && (!origin.compactable || origin.compacted_size() != compact))
        {
            gone(or_insert_with, destination);
            return;
        }
        for retained in origin.lease.iter().chain(lease.iter()) {
            l.hold(Box::new(retained.clone()));
        }
        // Non-updatable source ranges are immutable after build, so sharing via COW
        // avoids allocating and running the COPY shader; `record_jobs` below guards with
        // `RangeOwner::is_exclusive()` before reusing a range in place.
        let share_range = can_share_copy_range(
            from_updatable,
            or_insert_with
                .get(&destination)
                .is_some_and(|value| value.range.is_some()),
        );
        let shared_blas_range = if share_range {
            origin.range.as_ref().map(RangeOwner::share)
        } else {
            None
        };
        let (range, copy_pass_range): (Option<RangeOwner>, Option<Arc<Range>>) =
            if let Some(shared) = shared_blas_range {
                (Some(shared), None)
            } else {
                // The copy's positions: the destination's own exclusive range again where it holds
                // them, else a new one.
                let fits = |structure: &Structure| {
                    structure
                        .range
                        .as_ref()
                        .zip(from_range.as_ref())
                        .is_some_and(|(d, f)| d.len >= f.len && d.is_exclusive())
                };
                let copied_range = from_range.as_ref().and_then(|this_from_range| {
                    let owned = or_insert_with
                        .get(&destination)
                        .filter(|item| item.top == top && fits(item))
                        .and_then(|value| value.range.as_ref().map(RangeOwner::arc));
                    owned.or_else(|| {
                        allocate(
                            this_from_range.len,
                            this_from_range.triangles,
                            this_from_range.array,
                        )
                    })
                });
                (copied_range.clone().map(RangeOwner::new), copied_range)
            };
        if top && from_range.is_some() && range.is_none() {
            // No room for the instance array: no host structure.
            gone(or_insert_with, destination);
            return;
        }
        let how = if compact.is_some() {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE
        };
        let from_size = origin.size;
        let copies_pool = !share_range && from_range.is_some() && copy_pass_range.is_some();
        // Loom C67A: replace legacy `uav_barrier_for` with scoped Enhanced Barriers +
        // deferred RT post-barrier so compaction/clone copies never stall graphics waves
        // and consecutive disjoint compaction copies overlap on RT cores.
        let mut compact_ranges = Vec::with_capacity(if copies_pool { 4 } else { 2 });
        compact_ranges.push((from_gpu, from_gpu.saturating_add(from_size.max(1))));
        compact_ranges.push((gpu, gpu.saturating_add(size.max(1))));
        if copies_pool && let (Some(f), Some(r)) = (&from_range, &copy_pass_range) {
            let pool_gpu = prepared.copies.gpu;
            compact_ranges.push((
                pool_gpu.saturating_add(f.at),
                pool_gpu.saturating_add(f.at + f.len.max(1)),
            ));
            compact_ranges.push((
                pool_gpu.saturating_add(r.at),
                pool_gpu.saturating_add(r.at + r.len.max(1)),
            ));
        }
        let compact_parallel = perf_flags::rt_parallel_blas();
        let compact_overlap = if compact_parallel {
            crate::barriers::prepare_blas_batch(l, &compact_ranges, top).is_overlap()
        } else {
            crate::barriers::flush(l);
            false
        };
        // SAFETY: an open list; both structures (and the process-lifetime positions pool)
        // live while the list holds them.
        l.mark_work();
        l.note_rt_write();
        debug_assert!(
            compact_ranges
                .iter()
                .any(|&(item, this_item)| item == from_gpu
                    && this_item >= from_gpu.saturating_add(from_size.max(1))),
            "compaction source range must be covered by overlap check"
        );
        unsafe {
            if compact_parallel {
                if !compact_overlap {
                    rt_global_barrier(
                        l,
                        D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
                            | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
                            | rt_pre_shading_sync(l)
                            | D3D12_BARRIER_SYNC_COPY,
                        D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
                            | D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                        D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
                            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                            | D3D12_BARRIER_ACCESS_COPY_DEST,
                        D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
                            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
                            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                    );
                }
            } else {
                let (pre_targets, pre_length) = pre_copy_uav_targets(
                    &from_resource,
                    &resource,
                    copies_pool.then_some(&prepared.copies._pool),
                );
                let pre_barriers = pre_targets.map(uav_barrier_for);
                l4.ResourceBarrier(&pre_barriers[..pre_length]);
            }
            l4.CopyRaytracingAccelerationStructure(gpu, from_gpu, how);
        }
        if !share_range && let (Some(f), Some(r)) = (&from_range, &copy_pass_range) {
            let copies = &prepared.copies;
            copies.copy.bind(l);
            let quads = (f.len / 16) as u32;
            let groups = quads.div_ceil(64).clamp(1, MOST_GROUPS);
            // SAFETY: an open list; the pool lives as long as the process, both ranges while
            // the list holds them.
            unsafe {
                let constants = [f.at as u32, r.at as u32, quads, groups * 64];
                l.list
                    .SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootUnorderedAccessView(1, copies.gpu);
                l.list.Dispatch(groups, 1, 1);
            }
            l.hold(Box::new([f.clone(), r.clone()]));
            current_state.host_compute_lost();
            POS[X_COPIED].fetch_add(1, Ordering::Relaxed);
        } else if let Some(this_range) = &range {
            l.hold(Box::new(this_range.arc()));
        }
        // SAFETY: an open list; targeted Enhanced/deferred RT barrier on the written AS.
        unsafe {
            if compact_parallel {
                crate::barriers::defer_rt_post_barrier(l, &compact_ranges, top);
            } else if copies_pool {
                l4.ResourceBarrier(&[
                    uav_barrier_for(&resource),
                    uav_barrier_for(&prepared.copies._pool),
                ]);
            } else {
                l4.ResourceBarrier(&[uav_barrier_for(&resource)]);
            }
        }
        l.keep(&from_resource);
        l.keep(&resource);
        keep_span(l, &from_span);
        keep_span(l, &span);
        put(
            or_insert_with,
            destination,
            Structure {
                resource,
                gpu,
                size,
                lease,
                span,
                top,
                updatable,
                build_flags,
                geom_sig: geom_signature,
                holds,
                prev_holds: None,
                prev_span: None,
                build_gen: 0,
                range,
                ranges: spans,
                compactable,
                own_compact_tracked: false,
                compacted,
                updated,
                decoded_ibs: None,
                struct_gen: next_struct_gen(),
                record_id: 0,
                submitted: committed_flag(),
            },
        );
        C[C_COPIES].fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        if top {
            with(&TOPS, |m| {
                if let Some(d) = m.get(&source).cloned() {
                    m.insert(destination, d);
                }
            });
        } else {
            with(&MADE, |m| {
                let geometries = m
                    .get(&source)
                    .map(|item| item.geometries.clone())
                    .unwrap_or_default();
                m.insert(
                    destination,
                    Made {
                        how: format!("copied from {source:#x}"),
                        geometries,
                    },
                );
            });
        }
    });
    if finished.is_none() {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
    }
}

/// The host form of the D3D12 inputs at `inputs` (type, flags, count, layout, pointer) for a
/// structure at `dest`; `None` (the structure loses any host structure it had) when refused.
fn job(destination: u64, inputs: u64) -> Option<Job> {
    let refuse = |refusal: Refusal| -> Option<Job> {
        refusal.count();
        map().as_mut().and_then(|value| gone(value, destination));
        None
    };
    let Header {
        top,
        flags: flag_bits,
        count: total,
        descs: descriptors,
    } = match header(inputs) {
        Ok(h) => h,
        Err(error) => return refuse(error),
    };
    let mut task = Job {
        dest: destination,
        top,
        flags: flag_bits,
        count: total,
        geometries: Vec::new(),
        decodes: Vec::new(),
        decode_keys: Vec::new(),
        cached_ibs: None,
        positions: Vec::new(),
        transforms: Vec::new(),
        instances: None,
        array: None,
        info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default(),
        block: None,
        span: None,
        scratch: None,
        scratch_buffer: None,
        posts: Vec::new(),
        early_refused: false,
        own_compaction: false,
        ptlas_fallback: false,
        unplaced: false,
        #[cfg(feature = "diagnostics")]
        described: Vec::new(),
        #[cfg(feature = "diagnostics")]
        sources: Vec::new(),
    };
    if total == 0 {
        return Some(task);
    }
    if top {
        // 64-byte instance descriptions in title memory.
        let length = u64::from(total) * 64;
        let Some(duplicate) =
            shadow::find(descriptors, length).filter(|item| item.left(descriptors) >= length)
        else {
            return refuse(Refusal::NoCopy);
        };
        let gpu = duplicate.gpu(descriptors);
        if gpu % 4 != 0 {
            return refuse(Refusal::Alignment);
        }
        task.instances = Some((
            gpu,
            (gpu & 15) as u32,
            duplicate.only_held().then(|| duplicate.buffer.clone()),
        ));
        #[cfg(feature = "diagnostics")]
        {
            let mut d = vec![[0u32; 16]; total.min(1 << 16) as usize];
            // SAFETY: plain data of that many bytes.
            let raw_bytes =
                unsafe { slice::from_raw_parts_mut(d.as_mut_ptr().cast::<u8>(), d.len() * 64) };
            // Title memory holds the descriptions as the CPU wrote them, which is
            // what the build reads, also when the ring member is a buffer the GPU
            // owns (its shader writes come after the build): not a stale read.
            if crate::host::read_title(descriptors as *const u8, raw_bytes) {
                task.described = d;
            }
        }
        COPIES.with(|c| c.borrow_mut().push((duplicate, descriptors, length)));
        return Some(task);
    }
    let mut copies = Vec::new();
    for index in 0..u64::from(total.min(MOST_GEOMETRIES)) {
        match geometry(descriptors + index * 56, &mut copies) {
            Ok((g, decode, positions, transform, visited)) => {
                if let Some((source, triangles, swap, ib, indices, header)) = decode {
                    let geom = task.geometries.len();
                    task.decodes.push((geom, source, triangles, swap));
                    task.decode_keys.push(DecodedIbKey {
                        geom,
                        ib,
                        indices,
                        swap,
                        header,
                    });
                }
                if let Some((source, stride)) = positions {
                    // SAFETY: triangle descriptions (`geometry` makes only those).
                    let vertices = unsafe { g.Anonymous.Triangles.VertexCount };
                    task.positions
                        .push((task.geometries.len(), source, vertices, stride));
                }
                if let Some((location, raw_bytes)) = transform {
                    task.transforms
                        .push((task.geometries.len(), location, raw_bytes));
                }
                task.geometries.push(g);
                #[cfg(feature = "diagnostics")]
                task.sources.push(visited);
                #[cfg(not(feature = "diagnostics"))]
                let () = visited;
            }
            Err(error) => return refuse(error),
        }
    }
    COPIES.with(|c| c.borrow_mut().extend(copies));
    Some(task)
}

fn elide_native_position_copies_with(
    op98_active: bool,
    elide_requested: bool,
    replace_clean: impl FnOnce() -> bool,
) -> bool {
    op98_active && elide_requested && replace_clean()
}

fn elide_native_position_copies() -> bool {
    elide_native_position_copies_with(
        sites::nvapi_op98(),
        perf_flags::rt_nvapi_elide_copies(),
        || !shader_replace::replacements_read_positions(),
    )
}

fn nvapi_triangles(geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> bool {
    sites::nvapi_op98()
        && geometries
            .iter()
            .any(|geometry| geometry.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES)
}

fn host_prebuild(
    prepared: &Ready,
    mut inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
) -> Option<D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO> {
    let mut details = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    let native = nvapi_triangles(geometries);
    let flag_bits = inputs.Flags.0 as u32;
    if native {
        inputs.Flags.0 |= NVAPI_BUILD_FLAG_ALLOW_DATA_ACCESS_EX as i32;
    }
    if !opt::prebuild_known(&inputs, geometries, &mut details) {
        if native {
            if !nvapi::prebuild_blas_ex(&prepared.device, flag_bits, geometries, &mut details)
                || details.ResultDataMaxSizeInBytes == 0
            {
                tracing::warn!("NVAPI triangle BLAS prebuild refused");
                return None;
            }
        } else {
            // SAFETY: the geometry descriptions referenced by inputs live through the call.
            unsafe {
                prepared
                    .device
                    .GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut details)
            };
        }
        opt::prebuild_asked(&details);
    }
    Some(details)
}

/// The host's sizes of `job` built in full (an update's scratch beside them), into
/// [`Job::info`]: the prebuild of the inputs the build will take, with the addresses the
/// build sets later (transforms, decoded indices and positions, the instances) present.
fn size_job(prepared: &Ready, task: &mut Job) {
    size_job_with(prepared, task, true);
}

fn size_job_with(prepared: &Ready, task: &mut Job, allow_ptlas: bool) {
    let stand_in = prepared.empty_gpu;
    let mut geometries = task.geometries.clone();
    for item in task.transforms.iter().map(|transform| transform.0) {
        geometries[item].Anonymous.Triangles.Transform3x4 = stand_in;
    }
    for item in task.decodes.iter().map(|decode| decode.0) {
        geometries[item].Anonymous.Triangles.IndexBuffer = stand_in;
    }
    for item in task.positions.iter().map(|position| position.0) {
        geometries[item]
            .Anonymous
            .Triangles
            .VertexBuffer
            .StartAddress = stand_in;
    }
    let instances = if task.top && task.count > 0 {
        stand_in
    } else {
        0
    };
    let inputs = host_inputs_with(
        task.top,
        task.flags & !0x20,
        task.count,
        &geometries,
        instances,
        allow_ptlas,
    );
    if let Some(details) = host_prebuild(prepared, inputs, &geometries) {
        task.info = details;
    } else {
        mark_job_early_refused(task);
    }
}

thread_local! {
    /// Host copies the jobs being made read, with the title range: brought up to date on the
    /// list the jobs are recorded on.
    static COPIES: std::cell::RefCell<Vec<(Arc<crate::shadow::Shadow>, u64, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The component bytes of a vertex format the host builds from (tier 1.1), `None` for
/// others.
fn component(format: u32) -> Option<u64> {
    match format {
        6 | 16 | 24 => Some(4),
        10 | 34 | 13 | 37 | 11 | 35 => Some(2),
        28 | 31 | 49 | 51 => Some(1),
        _ => None,
    }
}

/// The bytes of one vertex of a format [`component`] takes.
fn vertex_bytes(format: u32) -> u64 {
    match format {
        6 => 12,
        16 | 10 | 13 | 11 => 8,
        34 | 37 | 35 | 24 | 28 | 31 => 4,
        _ => 2,
    }
}

/// What [`geometry`] says of the title's side of a geometry: its [`Source`] in diagnostics
/// builds, nothing in others.
#[cfg(feature = "diagnostics")]
type Seen = Source;
#[cfg(not(feature = "diagnostics"))]
type Seen = ();

/// Geometries of one bottom level the host builds and sizes at most (the rest of a longer
/// list are not built).
const MOST_GEOMETRIES: u32 = 1 << 16;

/// The 24-byte D3D12 inputs at `at` (type, flags, count, layout, pointer) as the host takes
/// them: the level, the D3D12 build flags (the title's bits above them dropped), the count, the
/// title address of the instance or geometry descriptions. A layout other than an array is
/// refused (with descriptions to read).
struct Header {
    top: bool,
    flags: u32,
    count: u32,
    descs: u64,
}

fn header(location: u64) -> Result<Header, Refusal> {
    let _window = opt::window(location, 24);
    let (Some(category), Some(flag_bits), Some(total), Some(layout), Some(descriptors)) = (
        read::<u32>(location),
        read::<u32>(location + 4),
        read::<u32>(location + 8),
        read::<u32>(location + 12),
        read::<u64>(location + 16),
    ) else {
        return Err(Refusal::Unreadable);
    };
    if total > 0 && layout != 0 {
        return Err(Refusal::Layout);
    }
    Ok(Header {
        top: category == 0,
        flags: flag_bits & 0x3F,
        count: total,
        descs: descriptors,
    })
}

/// A geometry description as the host builds it, from its 56 bytes alone ([`describe`]), and
/// the title's side of it that the build reads buffers by.
struct Described {
    desc: D3D12_RAYTRACING_GEOMETRY_DESC,
    /// The title's index and vertex formats, the description's transform field (an address, or
    /// at a prebuild a marker: 0 none, else one), index and vertex counts, index and vertex
    /// buffers (title addresses), stride (the low 15 bits), corner swap (stride bit 15).
    index_format: u32,
    vertex_format: u32,
    transform: u64,
    indices: u32,
    vertices: u32,
    ib: u64,
    vb: u64,
    stride: u64,
    swap: bool,
}

/// The geometry description (56 bytes: type, flags, transform, index format, vertex format,
/// index count, vertex count, index buffer, vertex buffer, stride) at `g` in host form, reading
/// no buffer: what the build takes ([`geometry`] sets its addresses) and the prebuild sizes
/// ([`prebuild`]), so that the title is told the sizes of what the host builds. The host's
/// formats: format 16 (quantised positions) decoded to R32G32B32_FLOAT with a stride of 12,
/// the packed index format 53 decoded to R16_UINT, three indices a triangle (what the title
/// tells its prebuilds: 57 and that count). D3D12's prebuild may look at whether an address is
/// null and at nothing behind it: each address the build will have (a transform where the
/// field is not 0, an index buffer where there is an index format, a vertex buffer where there
/// are vertices) is `stand_in` here, the others 0.
fn describe(number: u64, stand_in: u64) -> Result<Described, Refusal> {
    let _window = opt::window(number, 56);
    let callback = |location: u64| read::<u32>(location).ok_or(Refusal::Unreadable);
    let r64 = |location: u64| read::<u64>(location).ok_or(Refusal::Unreadable);
    if callback(number)? != 0 {
        return Err(Refusal::Procedural);
    }
    let flag_bits = callback(number + 4)?;
    let transform = r64(number + 8)?;
    let (index_format, vertex_format) = (callback(number + 16)?, callback(number + 20)?);
    let (indices, vertices) = (callback(number + 24)?, callback(number + 28)?);
    let (ib, vb) = (r64(number + 32)?, r64(number + 40)?);
    let stride_word = r64(number + 48)?;
    // The console's stride is the low 15 bits; bit 15 swaps corners 0 and 2 of a packed
    // index buffer's triangles.
    let stride = stride_word & 0x7FFF;
    let swap = stride_word & 0x8000 != 0;
    let comp = component(vertex_format).ok_or(Refusal::VertexFormat)?;
    if vertices > 0 && stride % comp != 0 {
        return Err(Refusal::Alignment);
    }
    // What the build reads: the decoded positions of format 16, else the title's vertices.
    let (vertex_host, stride_host) = if vertex_format == 16 {
        (DXGI_FORMAT_R32G32B32_FLOAT, 12)
    } else {
        (DXGI_FORMAT(vertex_format as i32), stride)
    };
    let (index_host, count_host) = match index_format {
        0 => (DXGI_FORMAT_UNKNOWN, indices),
        57 | 42 => (DXGI_FORMAT(index_format as i32), indices),
        53 => (DXGI_FORMAT_R16_UINT, indices / 3 * 3),
        _ => return Err(Refusal::IndexFormat),
    };
    let present = |yes: bool| if yes { stand_in } else { 0 };
    let descriptor = D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(flag_bits as i32 & 3),
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: present(transform != 0),
                IndexFormat: index_host,
                VertexFormat: vertex_host,
                IndexCount: count_host,
                VertexCount: vertices,
                IndexBuffer: present(index_format != 0),
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    StartAddress: present(vertices > 0),
                    StrideInBytes: stride_host,
                },
            },
        },
    };
    Ok(Described {
        desc: descriptor,
        index_format,
        vertex_format,
        transform,
        indices,
        vertices,
        ib,
        vb,
        stride,
        swap,
    })
}

/// Parse an opt-out boolean environment variable (`0`, `off`, `false`, `no` disable;
/// unset or any other value stays on).
fn parse_opt_out(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Force `PREFER_FAST_BUILD` (clearing `PREFER_FAST_TRACE`) on top-level
/// acceleration structures (`VELO_RT_FAST_BUILD_TLAS`, default ON; `0` disables):
/// applied in [`traversal_flags`] so `prebuild` and `build` agree on TLAS and scratch sizes.
fn fast_build_tlas() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let opt_out = parse_opt_out(env::var("VELO_RT_FAST_BUILD_TLAS").ok().as_deref());
        if opt_out {
            tracing::info!(
                "ray tracing: TLAS PREFER_FAST_BUILD enabled (VELO_RT_FAST_BUILD_TLAS=0 to disable)"
            );
        }
        opt_out
    })
}

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_DATA_ACCESS` (0x100),
/// required on BLAS prebuilds and builds whenever SM 6.10 shaders query
/// `CandidateTriangleObjectPositions` / `CommittedTriangleObjectPositions` (#100).
const ALLOW_DATA_ACCESS: u32 = 0x100;

fn traversal_flags_with(
    top: bool,
    flag_bits: u32,
    fast_tlas: bool,
    prefer_static: bool,
    allow_data_access: bool,
) -> u32 {
    const UPDATE: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32
        | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;
    const FAST_BUILD: u32 =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD.0 as u32;
    const FAST_TRACE: u32 =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;
    if top {
        return if fast_tlas {
            (flag_bits & !FAST_TRACE) | FAST_BUILD
        } else {
            flag_bits
        };
    }
    let flag_bits = if allow_data_access {
        flag_bits | ALLOW_DATA_ACCESS
    } else {
        flag_bits
    };
    if flag_bits & UPDATE != 0
        || !prefer_static
        || flag_bits & (FAST_BUILD | FAST_TRACE) == FAST_TRACE
    {
        return flag_bits;
    }
    (flag_bits & !FAST_BUILD) | FAST_TRACE
}

fn prefer_static_trace() -> bool {
    static PREFER_STATIC: OnceLock<bool> = OnceLock::new();
    *PREFER_STATIC.get_or_init(|| {
        env::var("VELO_RT_PREFER_STATIC_TRACE")
            .ok()
            .map(|item| item.trim() != "0")
            .unwrap_or(true)
    })
}

static STATIC_TRACE_REFUSALS: AtomicU64 = AtomicU64::new(0);

/// Count destination or scratch capacity refusals while a static BLAS uses
/// fast-trace flags. These are observations of the selected flags.
fn note_static_trace_refusal(top: bool, selected: u32) {
    const UPDATE: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32
        | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;
    const FAST_TRACE: u32 =
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;
    if !top && selected & UPDATE == 0 && selected & FAST_TRACE != 0 {
        STATIC_TRACE_REFUSALS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Use the same policy for the size query and the build. Top-level structures
/// default to `PREFER_FAST_BUILD` (`VELO_RT_FAST_BUILD_TLAS=0` disables),
/// static non-updatable bottom levels default to `PREFER_FAST_TRACE`
/// (`VELO_RT_PREFER_STATIC_TRACE=0` disables), and bottom levels set
/// `ALLOW_DATA_ACCESS` whenever SM 6.10 triangle-position reads are active.
fn traversal_flags(top: bool, flags: u32) -> u32 {
    let prefer_static = prefer_static_trace();
    let allow_data_access = !top && shader_replace::triangle_positions();
    let selected = traversal_flags_with(
        top,
        flags,
        fast_build_tlas(),
        prefer_static,
        allow_data_access,
    );
    if !top && allow_data_access {
        static FIRST_DATA_ACCESS: Once = Once::new();
        FIRST_DATA_ACCESS.call_once(|| {
            tracing::info!(
                original = flags,
                selected,
                "ray tracing: BLAS ALLOW_DATA_ACCESS enabled for SM 6.10 triangle corner reads (#100)"
            )
        });
    }
    if !top && (selected & !ALLOW_DATA_ACCESS) != (flags & !ALLOW_DATA_ACCESS) {
        static FIRST_CHANGED: Once = Once::new();
        FIRST_CHANGED.call_once(|| {
            tracing::info!(
                original = flags,
                selected,
                "ray tracing: static BLAS PREFER_FAST_TRACE enabled"
            )
        });
    }
    selected
}

/// D3D12 inputs of a structure: `count` instances at `instances` for a top level, `geometries`
/// for a bottom level. The prebuild and the build make theirs here.
fn host_inputs(
    top: bool,
    flag_bits: u32,
    total: u32,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    instances: u64,
) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    host_inputs_with(top, flag_bits, total, geometries, instances, true)
}

fn host_inputs_with(
    top: bool,
    flag_bits: u32,
    total: u32,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    instances: u64,
    allow_ptlas: bool,
) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    // Top levels built for persistent refit (`VELO_PTLAS=1`) or legacy refits (`VELO_RT_TL_REFIT`)
    // take updates: their sizes (the title's prebuild answers, a build's own) and their builds alike.
    let flag_bits = if top && allow_ptlas && (ptlas::enabled() || tl_refit_every().is_some()) {
        flag_bits | 0x1
    } else {
        flag_bits
    };
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: if top {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL
        },
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(
            traversal_flags(top, flag_bits) as i32
        ),
        NumDescs: if top { total } else { geometries.len() as u32 },
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: if top {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: instances,
            }
        } else {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: geometries.as_ptr(),
            }
        },
    }
}

/// In place of the DLL's `GetRaytracingAccelerationStructurePrebuildInfo(inputs, stream,
/// info)`: the sizes (result, scratch, update scratch) the title is told for a structure of the
/// 24-byte D3D12 inputs at `inputs` (descriptions as the build's, [`header`] and [`describe`]),
/// the host device's prebuild of them; 0 for inputs the layer does not build by their
/// description (counted by why), which the title takes as no structure. `None` without host
/// ray tracing ([`ready`]): the console library answers ([`crate::bvh`]). The stream
/// description (the console's, of a dehydrated structure) is null at every call the title
/// makes; one that is not is said once, counted and not read.
pub(crate) fn prebuild(inputs: u64, stream: u64) -> Option<[u64; 3]> {
    let Some(prepared) = ready() else {
        C[C_PREBUILD_CONSOLE].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    if stream != 0 {
        C[C_PREBUILD_STREAM].fetch_add(1, Ordering::Relaxed);
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                stream = format_args!("{stream:#x}"),
                "host ray tracing: a prebuild with a stream description; answered with the host's sizes of its \
                 inputs, the description not read"
            );
        });
    }
    let stand_in = prepared.empty_gpu;
    let sized = header(inputs).and_then(|value| {
        let mut geometries = Vec::new();
        if !value.top {
            for index in 0..u64::from(value.count.min(MOST_GEOMETRIES)) {
                geometries.push(describe(value.descs + index * 56, stand_in)?.desc);
            }
        }
        let instances = if value.top && value.count > 0 {
            stand_in
        } else {
            0
        };
        let inputs = host_inputs(value.top, value.flags, value.count, &geometries, instances);
        let details = host_prebuild(prepared, inputs, &geometries).unwrap_or_default();
        Ok((value.top, value.top.then_some(value.count), details))
    });
    match sized {
        Ok((top, top_count, details)) => {
            C[if top {
                C_PREBUILD_TOP
            } else {
                C_PREBUILD_BOTTOM
            }]
            .fetch_add(1, Ordering::Relaxed);
            if let Some(total) = top_count.filter(|_| details.ResultDataMaxSizeInBytes > 0) {
                let mut requested = top_asks();
                let most = requested
                    .entry(details.ResultDataMaxSizeInBytes)
                    .or_insert(0);
                *most = (*most).max(total);
            }
            // A scratch of 0 is the title's word for no structure as much as a result of 0;
            // D3D12 may need none for a structure it builds: the title is told 256 bytes (the
            // scratch's alignment) for it.
            let result = details.ResultDataMaxSizeInBytes;
            let scratch = if result > 0 {
                let need = if top && ptlas::enabled() {
                    details
                        .ScratchDataSizeInBytes
                        .max(details.UpdateScratchDataSizeInBytes)
                } else {
                    details.ScratchDataSizeInBytes
                };
                need.max(256)
            } else {
                details.ScratchDataSizeInBytes
            };
            Some([result, scratch, details.UpdateScratchDataSizeInBytes])
        }
        Err(error) => {
            error.zero();
            Some([0; 3])
        }
    }
}

/// A geometry description (56 bytes) at `g` in host form ([`describe`], with the build's
/// addresses), the packed index buffer to decode for it: (host address and bias, triangles,
/// corner swap), the quantised positions to decode for it: (host address and bias of the
/// header, stride), its transform (title address, the 48 bytes there now; the description's
/// `Transform3x4` is set by [`place_transforms`]), and its title side.
#[allow(clippy::type_complexity)]
fn geometry(
    number: u64,
    copies: &mut Vec<(Arc<Shadow>, u64, u64)>,
) -> Result<
    (
        D3D12_RAYTRACING_GEOMETRY_DESC,
        Option<((u64, u64), u32, bool, u64, u32, [u32; 2])>,
        Option<((u64, u64), u32)>,
        Option<(u64, [u32; 12])>,
        Seen,
    ),
    Refusal,
> {
    let Described {
        desc: mut descriptor,
        index_format,
        vertex_format,
        transform,
        indices,
        vertices,
        ib,
        vb,
        stride,
        swap,
    } = describe(number, 0)?;
    let comp = component(vertex_format).ok_or(Refusal::VertexFormat)?;
    let mut copy_of = |location: u64, length: u64| -> Result<u64, Refusal> {
        let ok_or_result = shadow::find(location, length).ok_or(Refusal::NoCopy)?;
        if ok_or_result.left(location) < length {
            return Err(Refusal::NoCopy);
        }
        let gpu = ok_or_result.gpu(location);
        copies.push((ok_or_result, location, length));
        Ok(gpu)
    };
    // The title's bytes now: it wrote them before the call and does not again while the
    // record is in use ([`Job::transforms`]).
    let transform_bytes = if transform != 0 {
        Some((
            transform,
            read::<[u32; 12]>(transform).ok_or(Refusal::Unreadable)?,
        ))
    } else {
        None
    };
    // Vertex format 16, the console's quantised position ([`POSITIONS`]): its header, before
    // the vertex buffer, is read with the vertices from the same host copy.
    let quantised = vertex_format == 16;
    let mut positions = None;
    let vertex_gpu = if vertices > 0 {
        let length = u64::from(vertices - 1) * stride + vertex_bytes(vertex_format);
        let gpu = if quantised {
            let header = vb.checked_sub(HEADER).ok_or(Refusal::Header)?;
            // Readable title memory: a page that is not reads as zeros in a
            // copy. A piece's address is not memory: its system copy is
            // read (`crate::pieces`), and a header outside the vertex
            // buffer's piece is counted.
            pieces::header(header, vb);
            read::<[u32; 8]>(pieces::readable(header, HEADER, Reader::Header))
                .ok_or(Refusal::Header)?;
            copy_of(header, HEADER + length)? + HEADER
        } else {
            copy_of(vb, length)?
        };
        if gpu % comp != 0 {
            return Err(Refusal::Alignment);
        }
        if quantised {
            let header = gpu - HEADER;
            // (the decoded buffer's address is set when it is made)
            positions = Some(((header & !15, header & 15), stride as u32));
            0
        } else {
            gpu
        }
    } else {
        0
    };
    let (index_gpu, decode) = match index_format {
        0 => (0, None),
        57 | 42 => {
            let size = if index_format == 57 { 2 } else { 4 };
            let gpu = copy_of(ib, u64::from(indices) * size)?;
            if gpu % size != 0 {
                return Err(Refusal::Alignment);
            }
            (gpu, None)
        }
        // 53 ([`describe`] takes no other)
        _ => {
            let length = bvh::packed_indices(ib);
            if length == 0 {
                return Err(Refusal::Unreadable);
            }
            let header = bvh::packed_indices_header(ib).ok_or(Refusal::Unreadable)?;
            let gpu = copy_of(ib, length)?;
            if gpu % 4 != 0 {
                return Err(Refusal::Alignment);
            }
            // (the decoded buffer's address is set when it is made)
            (
                0,
                Some((
                    (gpu & !15, gpu & 15),
                    indices / 3,
                    swap,
                    ib,
                    indices,
                    header,
                )),
            )
        }
    };
    // SAFETY: triangle descriptions (`describe` makes only those).
    unsafe {
        let t = &mut descriptor.Anonymous.Triangles;
        t.Transform3x4 = 0;
        t.IndexBuffer = index_gpu;
        t.VertexBuffer.StartAddress = vertex_gpu;
    }
    #[cfg(feature = "diagnostics")]
    let visited = Source {
        vertices_at: vb,
        indices_at: ib,
        transform_at: transform,
        stride,
        vertex_format,
        index_format,
        swap,
        vertices,
        indices,
    };
    #[cfg(not(feature = "diagnostics"))]
    let visited = ();
    Ok((descriptor, decode, positions, transform_bytes, visited))
}

/// Puts the jobs' transforms ([`Job::transforms`]) in `l`'s upload memory, 48 bytes each (on
/// 16 bytes, as D3D12 asks), and points their geometries' `Transform3x4` there. Without
/// upload memory the jobs that have transforms are taken out (counted: no buffer) and their
/// structures lose any host structure. In diagnostics builds the title's bytes are read again when the list is submitted, where the mirror read
/// them before, and compared ([`transforms_checked`]).
fn place_transforms(host_list: &HostList, tasks: &mut Vec<Job>) {
    let sum_result: usize = tasks.iter().map(|this_job| this_job.transforms.len()).sum();
    if sum_result == 0 {
        return;
    }
    let Some((gpu, payload)) = host_list.scratch(48 * sum_result as u64) else {
        C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
        let mut map_result = map();
        tasks.retain(|this_job| {
            if this_job.transforms.is_empty() {
                return true;
            }
            map_result
                .as_mut()
                .and_then(|value| gone(value, this_job.dest));
            false
        });
        return;
    };
    let mut location = 0u64;
    for task in tasks.iter_mut() {
        for &(item, _, raw_bytes) in &task.transforms {
            // SAFETY: `data` maps `48 * n` bytes of upload memory the list holds until it is
            // reset; `at` stays below that.
            unsafe {
                ptr::copy_nonoverlapping(
                    raw_bytes.as_ptr().cast::<u8>(),
                    payload.add(location as usize),
                    48,
                )
            };
            task.geometries[item].Anonymous.Triangles.Transform3x4 = gpu + location;
            location += 48;
        }
    }
    C[C_TRANSFORMS].fetch_add(sum_result as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        let retained: Vec<(u64, [u32; 12])> = tasks
            .iter()
            .flat_map(|this_job| {
                this_job
                    .transforms
                    .iter()
                    .map(|&(_, location, raw_bytes)| (location, raw_bytes))
            })
            .collect();
        host_list.defer_host(move || transforms_checked(&retained));
    }
}

/// The transforms' check (diagnostics builds), at the
/// submission of the list a call's builds were recorded on: the title's 48 bytes at each
/// transform's address against those read at the call ([`TRANSFORM_CHECK`]).
#[cfg(feature = "diagnostics")]
fn transforms_checked(retained: &[(u64, [u32; 12])]) {
    for &(at, raw_bytes) in retained {
        let mut current_time = [0u32; 12];
        // SAFETY: plain data of 48 bytes.
        let destination =
            unsafe { slice::from_raw_parts_mut(current_time.as_mut_ptr().cast::<u8>(), 48) };
        let i = if !crate::host::read_title(at as *const u8, destination) {
            T_UNREADABLE
        } else if current_time != raw_bytes {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    "host ray tracing: a geometry transform changed in title memory between the title's build call and \
                     the submission of its list, the build used the bytes at the call (the first 8 are said)"
                );
            }
            T_CHANGED
        } else {
            T_SAME
        };
        TRANSFORM_CHECK[i].fetch_add(1, Ordering::Relaxed);
    }
}

/// The transforms' check since the last report: the same at the submission, changed, not
/// readable.
#[cfg(feature = "diagnostics")]
static TRANSFORM_CHECK: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
#[cfg(feature = "diagnostics")]
const T_SAME: usize = 0;
#[cfg(feature = "diagnostics")]
const T_CHANGED: usize = 1;
#[cfg(feature = "diagnostics")]
const T_UNREADABLE: usize = 2;

/// Records `jobs` on the host list of the title's list `list`: the decodes and instance
/// passes, then the builds and the compacted sizes.
fn record(list: usize, tasks: Vec<Job>, rehydrate: bool) {
    let copies = COPIES.with(|c| mem::take(&mut *c.borrow_mut()));
    if tasks.is_empty() {
        return;
    }
    let Some(prepared) = made() else { return };
    let current = list as This;
    let mut async_blas_track = false;
    let tail = if t4::enabled() {
        let p78_on = t4::p78_enabled();
        let async_on = async_blas::enabled();
        if !async_on {
            if !rehydrate && list::t4_eligible(current) {
                use crate::t4::Reject;
                if tasks.iter().any(|task| task.flags & ALLOW_COMPACTION != 0) {
                    reject_compaction(tasks.iter());
                    None
                } else if tasks.iter().any(|task| {
                    task.early_refused
                        || !task.posts.is_empty()
                        || nvapi_triangles(&task.geometries)
                }) {
                    t4::rejected(Reject::BuildEffects);
                    None
                } else {
                    list::t4_tail()
                }
            } else {
                None
            }
        } else {
            let summaries: Vec<async_blas::JobSummary> = tasks
                .iter()
                .map(|task| async_blas::JobSummary {
                    top: task.top,
                    flags: task.flags,
                    has_posts: !task.posts.is_empty(),
                    early_refused: task.early_refused,
                    nvapi_triangles: nvapi_triangles(&task.geometries),
                })
                .collect();
            match async_blas::evaluate_batch(p78_on, true, rehydrate, &summaries) {
                async_blas::GateVerdict::Allow { require_p78 } => {
                    if list::t4_eligible_for(current, require_p78) {
                        let t4_tail_result = list::t4_tail();
                        if !require_p78 {
                            if t4_tail_result.is_some() {
                                async_blas::note_eligible();
                                async_blas_track = true;
                            } else {
                                async_blas::note_fallback(
                                    async_blas::FallbackReason::PacketRecordFailed,
                                );
                            }
                        }
                        t4_tail_result
                    } else {
                        if !require_p78 {
                            async_blas::note_fallback(async_blas::FallbackReason::ListIneligible);
                        }
                        None
                    }
                }
                async_blas::GateVerdict::Fallback(reason) => {
                    async_blas::note_fallback(reason);
                    match reason {
                        async_blas::FallbackReason::Compaction => reject_compaction(tasks.iter()),
                        async_blas::FallbackReason::Posts
                        | async_blas::FallbackReason::EarlyRefused
                        | async_blas::FallbackReason::NvapiRefused => {
                            t4::rejected(crate::t4::Reject::BuildEffects);
                        }
                        _ => {}
                    }
                    None
                }
            }
        }
    } else {
        None
    };
    let finished = list::with_recording(current, |l, current_state| {
        for (duplicate, location, length) in &copies {
            duplicate.refresh(l, *location, *length, Ask::sized(Who::RtRange, *length));
        }
        let passes = record_jobs(
            prepared,
            l,
            tasks,
            rehydrate,
            tail.is_some(),
            async_blas_track,
        );
        if passes {
            // Our passes set the compute root signature and pipeline.
            current_state.host_compute_lost();
        }
        l.has_t4_packet()
    });
    if finished == Some(true) {
        list::finish_t4_build(current, tail.expect("packet has a DIRECT continuation"));
    } else if let Some(tail) = tail {
        tail.close();
    }
    if finished.is_none() {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
    }
}

/// Takes the next entry for a job index from an index-sorted table list.
#[inline]
fn next_indexed<'a, T>(items: &'a [(usize, T)], cursor: &mut usize, index: usize) -> Option<&'a T> {
    while items
        .get(*cursor)
        .is_some_and(|(location, _)| *location < index)
    {
        *cursor += 1;
    }
    let (location, item) = items.get(*cursor)?;
    if *location != index {
        return None;
    }
    *cursor += 1;
    Some(item)
}

/// The instances in a build call can use one immutable upload until the
/// BLAS map changes. Keep the snapshot alive so its identity cannot be
/// reused for a different table.
fn instance_table<T>(
    cached: &mut Option<(Arc<T>, [u64; 2])>,
    snapshot: &Arc<T>,
    upload: impl FnOnce(&T) -> Option<[u64; 2]>,
) -> Option<[u64; 2]> {
    if let Some((previous, addresses)) = cached
        && Arc::ptr_eq(previous, snapshot)
    {
        return Some(*addresses);
    }
    let addresses = upload(snapshot)?;
    *cached = Some((snapshot.clone(), addresses));
    Some(addresses)
}

fn upload_instance_table(host_list: &HostList, alive: &Live) -> Option<[u64; 2]> {
    if let Some((upload, offsets_at)) = &alive.upload {
        if host_list.first(Arc::as_ptr(upload) as usize) {
            host_list.hold(Box::new(upload.clone()));
        }
        return Some([upload.gpu, upload.gpu + *offsets_at]);
    }
    let offsets_at = (alive.table.len() * size_of::<u64>()).max(16);
    let size = offsets_at + (alive.offsets.len() * size_of::<u32>()).max(16);
    let (gpu, payload) = host_list.scratch(size as u64)?;
    // SAFETY: the list holds `size` upload bytes and the two slices fit
    // in disjoint regions of that allocation.
    unsafe {
        ptr::copy_nonoverlapping(alive.table.as_ptr(), payload.cast(), alive.table.len());
        ptr::copy_nonoverlapping(
            alive.offsets.as_ptr(),
            payload.add(offsets_at).cast(),
            alive.offsets.len(),
        );
    }
    Some([gpu, gpu + offsets_at as u64])
}

/// Whether the compacted-size buffer transition joins `after` in [`record_jobs`]
/// instead of queueing a separate barrier batch in [`give_sizes`]
/// (`VELO_RT_LEAN_BARRIERS`, on unless `0` / `off`).
fn lean_barriers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = parse_lean_barriers(env::var("VELO_RT_LEAN_BARRIERS").ok().as_deref());
        if !enabled {
            tracing::info!("host ray tracing: separate compacted-size transition barrier (VELO_RT_LEAN_BARRIERS=0)");
        }
        enabled
    })
}

fn parse_lean_barriers(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), Some("0" | "off" | "false" | "no"))
}

/// [`record`] on the host list `l`; whether a pass of ours ran.
#[inline(never)]
fn record_jobs(
    prepared: &Ready,
    host_list: &HostList,
    mut tasks: Vec<Job>,
    rehydrate: bool,
    try_t4: bool,
    async_blas_track: bool,
) -> bool {
    let _zone = velo_tracy::zone!("ray tracing: host structure builds recorded");
    let Ok(l4) = host_list.list.cast::<ID3D12GraphicsCommandList4>() else {
        return false;
    };
    place_transforms(host_list, &mut tasks);
    if tasks.is_empty() {
        return false;
    }
    reuse_job_indices(host_list, &mut tasks);
    // Pre-validate block-backed full BLAS builds (including failed updates promoted to full)
    // before Phase B snapshots `live()` for TLAS instance translation.
    // To preserve strict submission order, only destinations that have NO earlier or later
    // non-refused job in this batch are evicted from `MAP` before Phase B; any refused job
    // sharing a destination with another job in this batch still executes its `MAP` eviction
    // at its exact Phase C position `k`.
    let mut pre_refused: Vec<bool> = tasks.iter().map(|task| task.early_refused).collect();
    let mut pre_evicted = vec![false; tasks.len()];
    prevalidate_rt_builds(&mut tasks, &mut pre_refused, &mut pre_evicted);
    let mut passes = false;
    let mut retained = scratch::take();
    let stored: Vec<ID3D12Resource> = mem::take(&mut retained.written);
    let mut written_pooled: Vec<PooledUav> = Vec::new();
    let mut tables: Vec<scratch::Table> = mem::take(&mut retained.tables);
    let mut barriers: Vec<D3D12_RESOURCE_BARRIER> = mem::take(&mut retained.barriers);
    let mut descriptors: Vec<scratch::Desc> = mem::take(&mut retained.descs);
    let mut build_memory: Vec<scratch::BuildMem> = mem::take(&mut retained.scratch_at);
    let mut writes: Vec<(usize, Arc<Range>)> = mem::take(&mut retained.writes);
    let mut tops: Vec<scratch::Top> = mem::take(&mut retained.tops);
    let mut rt_ranges: Vec<(u64, u64)> = mem::take(&mut retained.rt_ranges);
    let mut instances_prepared = InstanceBatch::default();
    let mut cached_ib_resources: Vec<ID3D12Resource> = Vec::new();
    let pre_decode_ordered = decode_job_inputs(
        prepared,
        host_list,
        &mut tasks,
        &mut pre_refused,
        &mut pre_evicted,
        &mut written_pooled,
        &mut cached_ib_resources,
        &mut passes,
    );
    // Top levels: the instances with host addresses, and each instance's copy in the top
    // level's instance array. (Entries stay in job-index order for `next_indexed` below.)
    let mut table_upload = None;
    let mut t4_snapshots = if try_t4 {
        vec![None; tasks.len()]
    } else {
        Vec::new()
    };
    let mut tlas_lives: Vec<Option<Arc<Live>>> = vec![None; tasks.len()];
    translate_job_instances(
        prepared,
        host_list,
        &mut tasks,
        &pre_refused,
        try_t4,
        &mut table_upload,
        &mut instances_prepared,
        &mut passes,
        &mut t4_snapshots,
        &mut tlas_lives,
        &mut tables,
        &mut written_pooled,
    );
    finish_instance_inputs(
        prepared,
        host_list,
        &instances_prepared,
        &mut written_pooled,
        &cached_ib_resources,
        &mut barriers,
    );
    // The builds.
    let mut scratch_length = 0u64;
    let narrow_rt = narrow_rt_barriers_on();
    let mut build_resources: Vec<Option<(ID3D12Resource, Option<ID3D12Resource>)>> = if narrow_rt {
        vec![None; tasks.len()]
    } else {
        Vec::new()
    };
    let (job_size_slots, post) = reserve_job_size_slots(&tasks, &pre_refused);
    let record_id = alloc_record_id();
    let batch_submitted = Arc::new(AtomicBool::new(false));
    let track_owned_compaction = rehydrate && post.is_some() && own_compaction();
    let mut compact_candidates = Vec::new();
    let mut saved_committed: HashMap<u64, (Structure, Option<Refit>, Option<ptlas::Slot>)> =
        HashMap::new();
    let mut last_tlas_refusal: HashMap<u64, usize> = HashMap::new();
    let mut last_map_owner: HashMap<u64, Option<usize>> = HashMap::new();
    let mut recorded_refits: Vec<u64> = Vec::new();
    let mut update_producer: Vec<Option<usize>> = vec![None; tasks.len()];
    let mut regen_live_at: Vec<Option<Arc<Live>>> = vec![None; tasks.len()];
    let mut last_post_refusal: BTreeMap<u64, usize> = BTreeMap::new();
    let mut dropped_structures: Vec<Structure> = Vec::new();
    let mut phase_c_refused_blases: Vec<u64> = Vec::new();
    let mut top_job_indices: Vec<usize> = Vec::new();
    let mut descriptor_statistics: Vec<(usize, bool)> = Vec::new();
    plan_job_builds(
        host_list,
        &mut tasks,
        BuildPlanning {
            ready: prepared,
            tables: &tables,
            pre_refused: &pre_refused,
            pre_evicted: &pre_evicted,
            job_size_slots: &job_size_slots,
            tlas_lives: &tlas_lives,
            post: post.as_ref(),
            batch_submitted: &batch_submitted,
            record_id,
            rehydrate,
            track_owned_compaction,
            narrow_rt,
            scratch_len: &mut scratch_length,
            build_memory: &mut build_memory,
            build_resources: &mut build_resources,
            writes: &mut writes,
            tops: &mut tops,
            descs: &mut descriptors,
            compact_candidates: &mut compact_candidates,
            saved_committed: &mut saved_committed,
            last_tlas_refusal: &mut last_tlas_refusal,
            last_map_owner: &mut last_map_owner,
            recorded_refits: &mut recorded_refits,
            update_producer: &mut update_producer,
            regen_live_at: &mut regen_live_at,
            last_post_refusal: &mut last_post_refusal,
            dropped_structures: &mut dropped_structures,
            phase_c_refused_blases: &mut phase_c_refused_blases,
            top_job_indices: &mut top_job_indices,
            desc_stats: &mut descriptor_statistics,
        },
    );
    regenerate_job_instances(
        prepared,
        host_list,
        &tasks,
        &regen_live_at,
        try_t4,
        &mut t4_snapshots,
        &mut passes,
        &mut descriptors,
        &mut barriers,
        &update_producer,
        &mut build_memory,
        &mut descriptor_statistics,
        &mut tops,
        &mut top_job_indices,
        &mut last_map_owner,
        &mut dropped_structures,
        &mut last_tlas_refusal,
        &mut last_post_refusal,
    );
    drop(dropped_structures);
    invalidate_job_refusals(&last_post_refusal, &last_tlas_refusal);
    if descriptors.is_empty() {
        // A prepared instance array can still be visible to later title work.
        if !instances_prepared.arrays.is_empty() {
            // SAFETY: an open list.
            unsafe { host_list.list.ResourceBarrier(&[uav_barrier()]) };
        }
        retained.give(
            stored,
            tables,
            barriers,
            descriptors,
            build_memory,
            writes,
            tops,
            rt_ranges,
        );
        return passes;
    }
    let t4_packet = try_record_t4_jobs(
        try_t4,
        async_blas_track,
        post.as_ref(),
        &tasks,
        &descriptors,
        &build_memory,
        &t4_snapshots,
    );
    // The layer's scratch, for a rehydrate call's builds.
    SCRATCH_MOST.fetch_max(scratch_length, Ordering::Relaxed);
    let scratch = if scratch_length == 0 || t4_packet.is_some() {
        None
    } else {
        let Some(scratch) = take_transient_uav(scratch_length, false, "ray tracing scratch") else {
            let mut oom_posts = Vec::new();
            evict_unbuilt_jobs(&tasks, &descriptors, &mut oom_posts);
            if !instances_prepared.arrays.is_empty() {
                // SAFETY: an open list with instance array writes to finish.
                unsafe { host_list.list.ResourceBarrier(&[uav_barrier()]) };
            }
            retained.give(
                stored,
                tables,
                barriers,
                descriptors,
                build_memory,
                writes,
                tops,
                rt_ranges,
            );
            return passes;
        };
        Some(scratch)
    };
    let base = scratch.as_ref().map_or(0, |this_scratch| this_scratch.gpu);
    let (parallel_mode, parallel_rt, pure_tlas) = prepare_job_build_barriers(
        prepared,
        host_list,
        &l4,
        &tasks,
        post.as_ref(),
        &descriptors,
        &tops,
        &build_memory,
        &mut rt_ranges,
        &writes,
        &mut barriers,
        base,
        t4_packet.is_none(),
        pre_decode_ordered,
    );
    host_list.used_pipeline("[layer: host ray-tracing builds]");
    // The copies of the positions, from what the builds read.
    if !writes.is_empty() {
        write_copies(&prepared.copies, host_list, &tasks, &writes);
        passes = true;
    }
    cardzones::own(host_list, "layer: ray-tracing structure builds");
    let lean = lean_barriers();
    if let Some(packet) = t4_packet {
        host_list.set_t4_packet(packet);
    } else {
        let recorded = record_direct_job_builds(
            prepared,
            host_list,
            &l4,
            &tasks,
            post.as_ref(),
            &mut descriptors,
            &build_memory,
            scratch.as_ref(),
            &build_resources,
            base,
            narrow_rt,
            lean,
            parallel_rt,
            parallel_mode,
            pure_tlas,
            &rt_ranges,
            &mut barriers,
            &writes,
        );
        if !recorded {
            // No dependent build after the refusal was recorded. An earlier in-place
            // build may already have overwritten its predecessor, so invalidate this
            // recording rather than restoring potentially stale structures.
            let dests: Vec<_> = descriptors.iter().map(|(_, k, _)| tasks[*k].dest).collect();
            cancel_unsubmitted_recording(
                record_id,
                &dests,
                &recorded_refits,
                &[],
                &[],
                HashMap::new(),
            );
            crate::host::retire(saved_committed);
            for (_, k, _) in &descriptors {
                invalidate_post_slots(&tasks[*k].posts);
                if tasks[*k].top {
                    invalidate_refused_tlas(tasks[*k].dest);
                }
            }
            if let Some(scratch) = scratch {
                host_list.hold(Box::new(scratch));
            }
            if let Some(post) = post {
                host_list.hold(Box::new(post));
            }
            retained.give(
                stored,
                tables,
                barriers,
                descriptors,
                build_memory,
                writes,
                tops,
                rt_ranges,
            );
            return passes;
        }
    }
    for &(counter, update_unsized) in &descriptor_statistics {
        C[counter].fetch_add(1, Ordering::Relaxed);
        if update_unsized {
            C[C_UPDATE_UNSIZED].fetch_add(1, Ordering::Relaxed);
        }
    }
    let mut pending_tokens: Vec<(u64, u64)> = Vec::new();
    for ((destination, resource, gpu, span, holds, build_gen), &top_k) in
        tops.iter().zip(&top_job_indices)
    {
        if last_tlas_refusal
            .get(destination)
            .is_none_or(|&rk| top_k > rk)
            && let Some(token) = shown_built(
                host_list,
                *destination,
                resource,
                *gpu,
                span,
                holds,
                *build_gen,
            )
        {
            pending_tokens.push((*destination, token));
        }
    }
    if let Some(post) = post.as_ref().filter(|_| !compact_candidates.is_empty()) {
        enqueue_job_compactions(host_list, post, compact_candidates, &last_map_owner);
    }
    let recorded_slots = give_sizes(
        host_list,
        post.as_ref(),
        &tasks,
        &descriptors,
        &last_post_refusal,
        lean,
        parallel_mode,
    );
    let recorded_dests: Vec<u64> = last_map_owner
        .iter()
        .filter_map(|(&destination, holder)| holder.map(|_| destination))
        .collect();
    recorded_refits.sort_unstable();
    recorded_refits.dedup();
    saved_committed
        .retain(|destination, _| last_map_owner.get(destination).copied().flatten().is_some());
    if !recorded_dests.is_empty()
        || !recorded_refits.is_empty()
        || !pending_tokens.is_empty()
        || !recorded_slots.is_empty()
    {
        let cancel = UnsubmittedCancel {
            submitted: batch_submitted,
            record_id,
            dests: recorded_dests,
            refit_dests: recorded_refits,
            pending_tokens,
            post_slots: recorded_slots,
            restore_committed: Mutex::new(saved_committed),
        };
        host_list.defer_host(move || {
            cancel.mark_submitted();
        });
    }
    if let Some(scratch) = scratch {
        host_list.hold(Box::new(scratch));
    }
    retained.give(
        stored,
        tables,
        barriers,
        descriptors,
        build_memory,
        writes,
        tops,
        rt_ranges,
    );
    drop(tasks);
    passes
}

#[inline(never)]
fn finish_instance_inputs(
    prepared: &Ready,
    host_list: &HostList,
    instances_prepared: &InstanceBatch,
    written_pooled: &mut Vec<PooledUav>,
    cached_ib_resources: &[ID3D12Resource],
    barriers: &mut Vec<D3D12_RESOURCE_BARRIER>,
) {
    if !written_pooled.is_empty() || !cached_ib_resources.is_empty() {
        barriers.clear();
        barriers.reserve(written_pooled.len() + cached_ib_resources.len() + 2);
        if !instances_prepared.arrays.is_empty() {
            barriers.push(uav_barrier_for(&prepared.counts));
            barriers.push(uav_barrier_for(&prepared.copies._pool));
        }
        barriers.extend(
            written_pooled
                .iter()
                .map(PooledUav::resource)
                .chain(cached_ib_resources.iter())
                .map(|item| {
                    transition(
                        item,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    )
                }),
        );
        // SAFETY: an open list, live buffers in unordered access.
        unsafe { host_list.list.ResourceBarrier(barriers) };
        for item in written_pooled.drain(..) {
            host_list.hold(Box::new(item));
        }
    }
}

#[inline(never)]
fn reserve_job_size_slots(
    tasks: &[Job],
    pre_refused: &[bool],
) -> (Vec<Option<u32>>, Option<Arc<PostBuild>>) {
    C[C_POST_COMPACTABLE].fetch_add(
        tasks
            .iter()
            .filter(|task| task.flags & ALLOW_COMPACTION != 0)
            .count() as u64,
        Ordering::Relaxed,
    );
    // A qword of the call's post-build buffer reserved per job identity ([`plan_size_slots`])
    // so a job whose state changes before recording can never steal another job's slot.
    let (job_size_slots, sized) = {
        let map_read_result = map_read();
        let needs_slot: Vec<bool> = (0..tasks.len())
            .map(|index| {
                !pre_refused[index]
                    && takes_size(
                        tasks[index].flags,
                        standing(map_read_result.as_ref(), tasks, index)
                            .map(|item| item.compactable),
                        !tasks[index].posts.is_empty(),
                    )
            })
            .collect();
        plan_size_slots(&needs_slot)
    };
    let post = (sized > 0).then(|| post_build(u64::from(sized))).flatten();
    (job_size_slots, post)
}

#[inline(never)]
fn invalidate_job_refusals(
    last_post_refusal: &BTreeMap<u64, usize>,
    last_tlas_refusal: &HashMap<u64, usize>,
) {
    if !last_post_refusal.is_empty() {
        let refused_dests: Vec<u64> = last_post_refusal.keys().copied().collect();
        invalidate_post_slots(&refused_dests);
    }
    // Cancel pending publications and clear `built` for every destination that experienced a
    // TLAS refusal in this batch; any surviving `tops` entry with `top_k > last_refusal_k` will
    // schedule its fresh publication right after builds are recorded below.
    if !last_tlas_refusal.is_empty() {
        let mut dests: Vec<u64> = last_tlas_refusal.keys().copied().collect();
        dests.sort_unstable();
        for destination in dests {
            invalidate_refused_tlas(destination);
        }
    }
}

#[inline(never)]
fn try_record_t4_jobs(
    try_t4: bool,
    async_blas_track: bool,
    post: Option<&Arc<PostBuild>>,
    tasks: &[Job],
    descriptors: &[scratch::Desc],
    build_memory: &[scratch::BuildMem],
    t4_snapshots: &[Option<Snapshot>],
) -> Option<Packet> {
    if try_t4 {
        use crate::t4::Reject;
        let packet = if post.is_some() {
            count_compaction_sources(
                &COMPACTION_REJECTS,
                tasks.iter().map(|task| (task.flags, task.own_compaction)),
            );
            if async_blas_track {
                async_blas::note_fallback(async_blas::FallbackReason::PostBuildPresent);
            }
            Err(Reject::Compaction)
        } else if tasks.iter().any(|task| !task.posts.is_empty()) {
            if async_blas_track {
                async_blas::note_fallback(async_blas::FallbackReason::Posts);
            }
            Err(Reject::BuildEffects)
        } else if !async_blas_track && tasks.iter().any(|task| nvapi_triangles(&task.geometries)) {
            Err(Reject::BuildEffects)
        } else {
            let mut nvapi_count = 0u64;
            let builds = descriptors
                .iter()
                .zip(build_memory)
                .map(|((descriptor, k, _), &(_, scratch_bytes, result_bytes))| {
                    let nvapi = nvapi_triangles(&tasks[*k].geometries);
                    if nvapi {
                        nvapi_count += 1;
                    }
                    Build {
                        desc: descriptor,
                        scratch_bytes,
                        result_bytes,
                        snapshot: t4_snapshots[*k].as_ref(),
                        nvapi_triangles: nvapi,
                    }
                })
                .collect::<Vec<_>>();
            let recorded = host()
                .ok_or(Reject::Allocation)
                .and_then(|host| Packet::record_kind(host, &builds, async_blas_track));
            if async_blas_track {
                match &recorded {
                    Ok(_) => {
                        async_blas::note_packet_recorded(descriptors.len() as u64, nvapi_count)
                    }
                    Err(Reject::BuildEffects) => {
                        async_blas::note_fallback(async_blas::FallbackReason::NvapiRefused)
                    }
                    Err(_) => {
                        async_blas::note_fallback(async_blas::FallbackReason::PacketRecordFailed)
                    }
                }
            }
            recorded
        };
        packet.inspect_err(|&reason| t4::rejected(reason)).ok()
    } else {
        None
    }
}

#[inline(never)]
#[cold]
fn evict_unbuilt_jobs(tasks: &[Job], descriptors: &[scratch::Desc], oom_posts: &mut Vec<u64>) {
    // The structures stay mapped but unbuilt this time: they are taken out.
    let mut oom_dropped = Vec::new();
    let mut oom_tops = Vec::new();
    {
        let mut map_result = map();
        for (_, k, _) in descriptors {
            if let Some(previous) = map_result
                .as_mut()
                .and_then(|value| gone(value, tasks[*k].dest))
            {
                oom_dropped.push(previous);
            }
            if tasks[*k].top {
                oom_tops.push(tasks[*k].dest);
            }
            oom_posts.extend_from_slice(&tasks[*k].posts);
        }
    }
    drop(oom_dropped);
    invalidate_post_slots(oom_posts);
    oom_tops.sort_unstable();
    oom_tops.dedup();
    for destination in oom_tops {
        invalidate_refused_tlas(destination);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn prepare_job_build_barriers(
    prepared: &Ready,
    host_list: &HostList,
    list4: &ID3D12GraphicsCommandList4,
    tasks: &[Job],
    post: Option<&Arc<PostBuild>>,
    descriptors: &[scratch::Desc],
    tops: &[scratch::Top],
    build_memory: &[scratch::BuildMem],
    rt_ranges: &mut Vec<(u64, u64)>,
    writes: &[(usize, Arc<Range>)],
    barriers: &mut Vec<D3D12_RESOURCE_BARRIER>,
    base: u64,
    direct: bool,
    pre_decode_ordered: bool,
) -> (bool, bool, bool) {
    // Loom C66/C67A: unlock parallel RT overlap for disjoint pure-BLAS and pure-TLAS
    // batches whenever no GPU `CopyBufferRegion` from `post.resource` runs.
    let parallel_mode = perf_flags::rt_parallel_blas();
    let has_gpu_post_copy = post.is_some()
        && descriptors.iter().any(|(_, k, slot)| {
            slot.is_some()
                && tasks[*k].posts.iter().any(|&destination| {
                    !pieces::holds(destination, 8) && !regions::owned(destination as usize, 8)
                })
        });
    let pure_blas = tops.is_empty();
    let pure_tlas = !tops.is_empty() && tops.len() == descriptors.len();
    let parallel_rt = parallel_mode && (pure_blas || pure_tlas) && !has_gpu_post_copy;
    rt_ranges.clear();
    if parallel_rt && direct {
        rt_ranges.reserve(descriptors.len() * 2 + writes.len());
        for ((descriptor, _, _), &(location, scratch_size, result_size)) in
            descriptors.iter().zip(build_memory)
        {
            let s_start = match location {
                Ok(title) => title,
                Err(displacement) => base + displacement,
            };
            rt_ranges.push((s_start, s_start.saturating_add(scratch_size.max(1))));
            let d_start = descriptor.DestAccelerationStructureData;
            rt_ranges.push((d_start, d_start.saturating_add(result_size.max(1))));
        }
        let pool_gpu = prepared.copies.gpu;
        for (_, r) in writes {
            rt_ranges.push((
                pool_gpu.saturating_add(r.at),
                pool_gpu.saturating_add(r.at + r.len.max(1)),
            ));
        }
    }
    let overlap_rt = if parallel_rt && direct {
        crate::barriers::prepare_blas_batch(host_list, rt_ranges, pure_tlas).is_overlap()
    } else {
        crate::barriers::flush(host_list);
        false
    };
    host_list.mark_work();
    host_list.note_rt_write();
    if parallel_mode {
        if !overlap_rt && !pre_decode_ordered {
            // SAFETY: an open list; scoped Enhanced Barrier (`ALL_SHADING` on DIRECT lists so prior
            // graphics/compute producers drain before BLAS build; `COMPUTE_SHADING` on COMPUTE lists).
            // `post.resource` is freshly created in COMMON and implicitly promotes to UAV.
            unsafe {
                rt_global_barrier(
                    host_list,
                    rt_pre_shading_sync(host_list)
                        | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
                        | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
                        | D3D12_BARRIER_SYNC_COPY,
                    D3D12_BARRIER_SYNC_COMPUTE_SHADING
                        | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
                    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                        | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
                        | D3D12_BARRIER_ACCESS_COPY_DEST,
                    D3D12_BARRIER_ACCESS_SHADER_RESOURCE
                        | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                        | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
                        | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
                );
            }
        }
    } else {
        // Legacy path (`VELO_RT_PARALLEL_BLAS=0`).
        barriers.clear();
        if !pre_decode_ordered {
            barriers.push(uav_barrier());
        }
        if let Some(this_post) = post {
            barriers.push(transition(
                &this_post.resource,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ));
        }
        if !barriers.is_empty() {
            // SAFETY: an open list; the post-build buffer is new, in the common state.
            unsafe { list4.ResourceBarrier(barriers) };
        }
    }
    (parallel_mode, parallel_rt, pure_tlas)
}

#[inline(never)]
fn enqueue_job_compactions(
    host_list: &HostList,
    post: &Arc<PostBuild>,
    compact_candidates: Vec<(usize, PendingCompact<Lease>)>,
    last_map_owner: &HashMap<u64, Option<usize>>,
) {
    let candidates: Vec<_> = compact_candidates
        .into_iter()
        .filter_map(|(k, option)| {
            (last_map_owner.get(&option.0) == Some(&Some(k))).then_some(option)
        })
        .collect();
    if !candidates.is_empty() {
        let post = post.clone();
        host_list.after_signal(move |fence| {
            let _ = post.producer.set(fence);
            post.compact_seen_at
                .store(crate::host::started(), Ordering::Release);
            requeue_own_compactions(candidates);
        });
    }
}

#[inline(never)]
fn reuse_job_indices(host_list: &HostList, tasks: &mut [Job]) {
    // Reuse decoded format-53 index buffers for matching dynamic BLAS updates (`PERFORM_UPDATE`).
    // Use `standing()` by index under read guard so a destination rebuilt earlier in the same
    // batch never stale-reuses pre-batch decoded indices.
    for index in 0..tasks.len() {
        if tasks[index].early_refused
            || tasks[index].top
            || tasks[index].decodes.is_empty()
            || tasks[index].flags & 0x20 == 0
        {
            continue;
        }
        let cached = {
            let map_guard = map_read();
            reusable_decoded_ibs(map_guard.as_ref(), tasks, index)
        };
        let task = &mut tasks[index];
        if let Some(cached) = cached
            && decoded_ibs_match(&cached.entries, &task.decode_keys)
        {
            for &(lookup_key, off) in &cached.entries {
                task.geometries[lookup_key.geom]
                    .Anonymous
                    .Triangles
                    .IndexBuffer = cached.gpu + off;
            }
            host_list.keep(&cached.resource);
            task.decodes.clear();
            task.decode_keys.clear();
            task.cached_ibs = Some(cached);
        }
    }
}

#[inline(never)]
fn prevalidate_rt_builds(tasks: &mut [Job], pre_refused: &mut [bool], pre_evicted: &mut [bool]) {
    for index in 0..tasks.len() {
        if pre_refused[index] || tasks[index].top {
            continue;
        }
        let Some(block) = tasks[index].block.clone() else {
            continue;
        };
        let destination = tasks[index].dest;
        let flag_bits = tasks[index].flags;
        let updating = if flag_bits & 0x20 != 0 {
            let earlier_builds = (0..index).any(|this_index| {
                !pre_refused[this_index] && tasks[this_index].dest == destination
            });
            earlier_builds || {
                let map_read_result = map_read();
                standing(map_read_result.as_ref(), tasks, index).is_some()
            }
        } else {
            false
        };
        if updating {
            if tasks[index]
                .scratch
                .is_some_and(|(_, range)| tasks[index].info.UpdateScratchDataSizeInBytes > range)
            {
                pre_refused[index] = true;
                C[C_SCRATCH_SHORT].fetch_add(1, Ordering::Relaxed);
                tasks[index].decodes.clear();
                tasks[index].decode_keys.clear();
                tasks[index].positions.clear();
            }
            continue;
        }
        let title_range = Some(verified_title_range(destination, &block));
        let write_bytes = tasks[index].info.ResultDataMaxSizeInBytes;
        let spanned = tasks[index].span.as_ref().map(|this_span| this_span.1);
        let bounds_error = check_build_bounds(destination, write_bytes, spanned, title_range).err();
        if bounds_error.is_some()
            && promote_oversized_blas_to_slab(
                tasks[index].top,
                destination,
                write_bytes,
                spanned,
                title_range,
            )
        {
            // Valid title BLAS range is smaller than the host full-build size (e.g. an update
            // promoted to full rebuild): promote placement to a host slab instead of refusing
            // and evicting in a loop.
            tasks[index].block = None;
            tasks[index].span = None;
            if tasks[index]
                .scratch
                .is_some_and(|(_, range)| tasks[index].info.ScratchDataSizeInBytes > range)
            {
                tasks[index].scratch = None;
            }
            continue;
        }
        let scratch_short = tasks[index]
            .scratch
            .is_some_and(|(_, range)| tasks[index].info.ScratchDataSizeInBytes > range);
        if bounds_error.is_some() || scratch_short {
            note_static_trace_refusal(
                false,
                traversal_flags_with(false, flag_bits, false, prefer_static_trace(), false),
            );
            pre_refused[index] = true;
            if let Some(space_left) = bounds_error {
                tasks[index].unplaced = true;
                C[C_LARGER].fetch_add(1, Ordering::Relaxed);
                log_refused_larger(
                    destination,
                    write_bytes,
                    space_left,
                    flag_bits & 0x20 != 0,
                    spanned.is_none(),
                );
            } else {
                C[C_SCRATCH_SHORT].fetch_add(1, Ordering::Relaxed);
            }
            tasks[index].decodes.clear();
            tasks[index].decode_keys.clear();
            tasks[index].positions.clear();
        }
    }
    for index in 0..tasks.len() {
        if !pre_refused[index] {
            continue;
        }
        if should_pre_evict_refused(
            tasks.iter().map(|task| (task.dest, task.top)),
            pre_refused,
            index,
        ) {
            let destination = tasks[index].dest;
            pre_evicted[index] = true;
            let previous = map()
                .as_mut()
                .and_then(|value| refused_structure(value, &tasks[index]).taken());
            if let Some(previous) = previous {
                ended(destination, Some(previous));
            }
            invalidate_post_slots(&tasks[index].posts);
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn decode_job_inputs(
    prepared: &Ready,
    host_list: &HostList,
    tasks: &mut [Job],
    pre_refused: &mut [bool],
    pre_evicted: &mut [bool],
    written_pooled: &mut Vec<PooledUav>,
    cached_ib_resources: &mut Vec<ID3D12Resource>,
    passes: &mut bool,
) -> bool {
    let mut pre_decode_ordered = false;
    let mut decode_bound = false;
    // Decode format-53 index buffers for `ALLOW_UPDATE` BLASes into dedicated cached buffers
    // so subsequent `PERFORM_UPDATE` builds skip re-decoding unchanged packed index buffers.
    for task in tasks.iter_mut() {
        if task.top || task.decodes.is_empty() || task.flags & 0x1 == 0 {
            continue;
        }
        let ib_bytes: u64 = task
            .decodes
            .iter()
            .map(|this_decode| decoded_indices(this_decode.2))
            .sum();
        if ib_bytes == 0 || ib_bytes > 16 * 1024 * 1024 {
            continue;
        }
        let Some(buf) = buffer(
            ib_bytes,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            "ray tracing cached decoded ibs",
        ) else {
            continue;
        };
        if !pre_decode_ordered {
            crate::barriers::flush_for_dispatch(host_list);
            host_list.mark_work();
            // SAFETY: an open list; decoders may read prior title shader writes.
            unsafe { host_list.list.ResourceBarrier(&[uav_barrier()]) };
            pre_decode_ordered = true;
        }
        if !decode_bound {
            prepared.decode.bind(host_list);
            decode_bound = true;
        }
        // SAFETY: a live buffer.
        let base = unsafe { buf.GetGPUVirtualAddress() };
        let mut location = 0u64;
        let mut entries = Vec::with_capacity(task.decodes.len());
        let decodes = mem::take(&mut task.decodes);
        let keys = mem::take(&mut task.decode_keys);
        for (&(g, (source, bias), triangles, swap), &lookup_key) in decodes.iter().zip(keys.iter())
        {
            // SAFETY: an open list, live buffers (the copy is held by the list).
            unsafe {
                let constants = [
                    triangles,
                    u32::from(swap),
                    bias as u32,
                    decode_limit(task, g),
                ];
                host_list
                    .list
                    .SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                host_list.list.SetComputeRootShaderResourceView(1, source);
                host_list
                    .list
                    .SetComputeRootUnorderedAccessView(2, base + location);
                host_list
                    .list
                    .Dispatch(triangles.div_ceil(2).div_ceil(64).max(1), 1, 1);
                task.geometries[g].Anonymous.Triangles.IndexBuffer = base + location;
            }
            entries.push((lookup_key, location));
            location += decoded_indices(triangles);
            C[C_DECODED].fetch_add(1, Ordering::Relaxed);
        }
        host_list.keep(&buf);
        cached_ib_resources.push(buf.clone());
        task.cached_ibs = Some(Arc::new(CachedDecodedIbs {
            resource: buf,
            gpu: base,
            entries,
        }));
        *passes = true;
    }
    // Remaining decoded indices (non-updatable BLASes or fallback) and quantised positions
    // (12 bytes a vertex): one transient buffer for the call.
    let decoded: u64 = tasks
        .iter()
        .flat_map(|this_job| {
            let indices = this_job
                .decodes
                .iter()
                .map(|this_decode| decoded_indices(this_decode.2));
            indices.chain(
                this_job
                    .positions
                    .iter()
                    .map(|position| (u64::from(position.2) * 12).next_multiple_of(256)),
            )
        })
        .sum();
    if decoded > 0
        && let Some(transient_uav) = take_transient_uav(decoded, true, "ray tracing decoded inputs")
    {
        if !pre_decode_ordered {
            crate::barriers::flush_for_dispatch(host_list);
            host_list.mark_work();
            // The decoders can read title shader writes, just like the builds.
            // SAFETY: an open list.
            unsafe { host_list.list.ResourceBarrier(&[uav_barrier()]) };
            pre_decode_ordered = true;
        }
        let base = transient_uav.gpu;
        let mut location = 0u64;
        if !decode_bound && tasks.iter().any(|this_job| !this_job.decodes.is_empty()) {
            prepared.decode.bind(host_list);
        }
        for task in tasks.iter_mut() {
            for &(item, (source, bias), triangles, swap) in &task.decodes {
                // SAFETY: an open list, live buffers (the copy is held by the list).
                unsafe {
                    let constants = [
                        triangles,
                        u32::from(swap),
                        bias as u32,
                        decode_limit(task, item),
                    ];
                    host_list
                        .list
                        .SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                    host_list.list.SetComputeRootShaderResourceView(1, source);
                    host_list
                        .list
                        .SetComputeRootUnorderedAccessView(2, base + location);
                    host_list
                        .list
                        .Dispatch(triangles.div_ceil(2).div_ceil(64).max(1), 1, 1);
                    task.geometries[item].Anonymous.Triangles.IndexBuffer = base + location;
                }
                location += decoded_indices(triangles);
                C[C_DECODED].fetch_add(1, Ordering::Relaxed);
            }
        }
        if tasks.iter().any(|this_job| !this_job.positions.is_empty()) {
            prepared.positions.bind(host_list);
        }
        for task in tasks.iter_mut() {
            for &(item, (source, bias), vertices, stride) in &task.positions {
                // SAFETY: an open list, live buffers (the copy is held by the list).
                unsafe {
                    let constants = [vertices, stride, bias as u32, u32::from(rt_sanitize())];
                    host_list
                        .list
                        .SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                    host_list.list.SetComputeRootShaderResourceView(1, source);
                    host_list
                        .list
                        .SetComputeRootUnorderedAccessView(2, base + location);
                    host_list.list.Dispatch(vertices.div_ceil(64).max(1), 1, 1);
                    task.geometries[item]
                        .Anonymous
                        .Triangles
                        .VertexBuffer
                        .StartAddress = base + location;
                }
                location += (u64::from(vertices) * 12).next_multiple_of(256);
                C[C_POSITIONS].fetch_add(1, Ordering::Relaxed);
                C[C_POSITION_VERTICES].fetch_add(u64::from(vertices), Ordering::Relaxed);
            }
        }
        *passes = true;
        written_pooled.push(transient_uav);
    } else if decoded > 0 {
        // No buffer: mark affected jobs refused in-place so indices stay aligned with `pre_refused`.
        for (index, this_job) in tasks.iter_mut().enumerate() {
            if this_job.decodes.is_empty() && this_job.positions.is_empty() {
                continue;
            }
            pre_refused[index] = true;
            this_job.decodes.clear();
            this_job.decode_keys.clear();
            this_job.positions.clear();
        }
        for index in 0..tasks.len() {
            if !pre_refused[index] || pre_evicted[index] {
                continue;
            }
            if should_pre_evict_refused(
                tasks.iter().map(|this_job| (this_job.dest, this_job.top)),
                pre_refused,
                index,
            ) {
                let destination = tasks[index].dest;
                pre_evicted[index] = true;
                let previous = map()
                    .as_mut()
                    .and_then(|value| refused_structure(value, &tasks[index]).taken());
                if let Some(previous) = previous {
                    ended(destination, Some(previous));
                }
                invalidate_post_slots(&tasks[index].posts);
            }
        }
    }
    pre_decode_ordered
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn translate_job_instances(
    prepared: &Ready,
    host_list: &HostList,
    tasks: &mut [Job],
    pre_refused: &[bool],
    try_t4: bool,
    table_upload: &mut Option<(Arc<Live>, [u64; 2])>,
    instances_prepared: &mut InstanceBatch,
    passes: &mut bool,
    t4_snapshots: &mut [Option<Snapshot>],
    tlas_lives: &mut [Option<Arc<Live>>],
    tables: &mut Vec<scratch::Table>,
    written_pooled: &mut Vec<PooledUav>,
) {
    let mut bound_table = None;
    for (index, task) in tasks.iter_mut().enumerate() {
        if pre_refused[index] {
            continue;
        }
        // (an empty top level has its array too: a list recorded while it was empty binds it, and
        // may run after a build with instances)
        if task.top {
            task.array = instance_array(task);
        }
        let Some((source, bias, source_uav)) = task.instances.as_ref() else {
            continue;
        };
        let (source, bias) = (*source, *bias);
        let Some(array) = task.array.clone() else {
            // No room for its instance array: the top level gets no host structure.
            continue;
        };
        let Some(transient_uav) =
            take_transient_uav(u64::from(task.count) * 64, true, "ray tracing instances")
        else {
            continue;
        };
        let alive = live();
        let Some(addresses) = instance_table(table_upload, &alive, |alive| {
            upload_instance_table(host_list, alive)
        }) else {
            continue;
        };
        let ptlas_pass = prepared.ptlas_instances_pass();
        let (first, synchronize) = instances_prepared.push(array.at, *passes);
        if first {
            crate::barriers::flush_for_dispatch(host_list);
            if let Some((pass, inert_resource, _)) = ptlas_pass {
                pass.bind(host_list);
                host_list.keep(inert_resource);
            } else {
                prepared.copies.instances.bind(host_list);
            }
            host_list.keep(&prepared.counts);
        }
        host_list.hold(Box::new(array.clone()));
        #[cfg(feature = "diagnostics")]
        count_instances(&task.described, &alive.table, &alive.offsets);
        let array_gpu = prepared.copies.gpu + array.at;
        let out_gpu = transient_uav.gpu;
        if try_t4 {
            t4_snapshots[index] = Some(Snapshot {
                buffer: transient_uav.resource().clone(),
                len: u64::from(task.count) * 64,
            });
        }
        host_list.mark_work();
        // SAFETY: an open list, live buffers.
        unsafe {
            if let Some((_, _, inert_gpu)) = ptlas_pass {
                let constants = [
                    task.count,
                    alive.entries,
                    bias,
                    0,
                    inert_gpu as u32,
                    (inert_gpu >> 32) as u32,
                ];
                host_list.list.SetComputeRoot32BitConstants(
                    0,
                    ptlas::INSTANCES_PTLAS_CONSTANTS,
                    constants.as_ptr().cast(),
                    0,
                );
            } else {
                let constants = [task.count, alive.entries, bias, 0];
                host_list
                    .list
                    .SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
            }
            host_list
                .list
                .SetComputeRootShaderResourceView(1, source - u64::from(bias));
            if bound_table != Some(addresses) {
                host_list
                    .list
                    .SetComputeRootShaderResourceView(2, addresses[0]);
                host_list
                    .list
                    .SetComputeRootShaderResourceView(3, addresses[1]);
                bound_table = Some(addresses);
            }
            host_list.list.SetComputeRootUnorderedAccessView(4, out_gpu);
            if first {
                host_list.list.SetComputeRootUnorderedAccessView(
                    5,
                    prepared.counts_gpu + u64::from(RT_COUNTS) * 4,
                );
            }
            host_list
                .list
                .SetComputeRootUnorderedAccessView(6, array_gpu);
            match synchronize {
                InstanceWait::None => {}
                InstanceWait::PriorWork => {
                    if let Some(source_resource) = source_uav {
                        host_list.list.ResourceBarrier(&[
                            uav_barrier_for(&prepared.copies._pool),
                            uav_barrier_for(&prepared.counts),
                            uav_barrier_for(source_resource),
                        ]);
                    } else {
                        host_list.list.ResourceBarrier(&[
                            uav_barrier_for(&prepared.copies._pool),
                            uav_barrier_for(&prepared.counts),
                        ]);
                    }
                }
                InstanceWait::SameArray => host_list
                    .list
                    .ResourceBarrier(&[uav_barrier_for(&prepared.copies._pool)]),
            }
            host_list.list.Dispatch(task.count.div_ceil(64), 1, 1);
        }
        POS[X_ARRAYS].fetch_add(1, Ordering::Relaxed);
        *passes = true;
        tlas_lives[index] = Some(alive.clone());
        tables.push((index, (out_gpu, alive.holds.clone(), alive.ranges.clone())));
        written_pooled.push(transient_uav);
    }
}

struct BuildPlanning<'a> {
    ready: &'a Ready,
    tables: &'a [scratch::Table],
    pre_refused: &'a [bool],
    pre_evicted: &'a [bool],
    job_size_slots: &'a [Option<u32>],
    tlas_lives: &'a [Option<Arc<Live>>],
    post: Option<&'a Arc<PostBuild>>,
    batch_submitted: &'a Arc<AtomicBool>,
    record_id: u64,
    rehydrate: bool,
    track_owned_compaction: bool,
    narrow_rt: bool,
    scratch_len: &'a mut u64,
    build_memory: &'a mut Vec<scratch::BuildMem>,
    build_resources: &'a mut [Option<(ID3D12Resource, Option<ID3D12Resource>)>],
    writes: &'a mut Vec<(usize, Arc<Range>)>,
    tops: &'a mut Vec<scratch::Top>,
    descs: &'a mut Vec<scratch::Desc>,
    compact_candidates: &'a mut Vec<(usize, PendingCompact<Lease>)>,
    saved_committed: &'a mut HashMap<u64, (Structure, Option<Refit>, Option<ptlas::Slot>)>,
    last_tlas_refusal: &'a mut HashMap<u64, usize>,
    last_map_owner: &'a mut HashMap<u64, Option<usize>>,
    recorded_refits: &'a mut Vec<u64>,
    update_producer: &'a mut [Option<usize>],
    regen_live_at: &'a mut [Option<Arc<Live>>],
    last_post_refusal: &'a mut BTreeMap<u64, usize>,
    dropped_structures: &'a mut Vec<Structure>,
    phase_c_refused_blases: &'a mut Vec<u64>,
    top_job_indices: &'a mut Vec<usize>,
    desc_stats: &'a mut Vec<(usize, bool)>,
}

#[inline(never)]
fn plan_job_builds(host_list: &HostList, tasks: &mut [Job], chosen_plan: BuildPlanning<'_>) {
    let BuildPlanning {
        ready: prepared,
        tables,
        pre_refused,
        pre_evicted,
        job_size_slots,
        tlas_lives,
        post,
        batch_submitted,
        record_id,
        rehydrate,
        track_owned_compaction,
        narrow_rt,
        scratch_len: scratch_length,
        build_memory,
        build_resources,
        writes,
        tops,
        descs: descriptors,
        compact_candidates,
        saved_committed,
        last_tlas_refusal,
        last_map_owner,
        recorded_refits,
        update_producer,
        regen_live_at,
        last_post_refusal,
        dropped_structures,
        phase_c_refused_blases,
        top_job_indices,
        desc_stats: descriptor_statistics,
    } = chosen_plan;
    let mut table_cursor = 0;
    for (index, task) in tasks.iter_mut().enumerate() {
        let instances = next_indexed(tables, &mut table_cursor, index);
        if pre_refused[index] {
            record_post_refusals(last_post_refusal, &task.posts, index);
            if task.top {
                last_tlas_refusal.insert(task.dest, index);
            }
            if !pre_evicted[index]
                && let Refused::Gone(previous) = map()
                    .as_mut()
                    .map_or(Refused::Gone(None), |value| refused_structure(value, task))
            {
                if let Some(previous) = previous {
                    dropped_structures.push(previous);
                }
                last_map_owner.insert(task.dest, None);
                if !task.top {
                    phase_c_refused_blases.push(task.dest);
                }
            }
            continue;
        }
        if task.top && task.count > 0 && task.array.is_none() {
            // No room for its instance array (counted).
            if let Some(previous) = map().as_mut().and_then(|value| gone(value, task.dest)) {
                dropped_structures.push(previous);
            }
            last_map_owner.insert(task.dest, None);
            last_tlas_refusal.insert(task.dest, index);
            record_post_refusals(last_post_refusal, &task.posts, index);
            continue;
        }
        if task.top && task.count > 0 && instances.is_none() {
            Refusal::NoCopy.count();
            if let Some(previous) = map().as_mut().and_then(|value| gone(value, task.dest)) {
                dropped_structures.push(previous);
            }
            last_map_owner.insert(task.dest, None);
            last_tlas_refusal.insert(task.dest, index);
            record_post_refusals(last_post_refusal, &task.posts, index);
            continue;
        }
        // The structure mapped there now (its level, whether it takes updates, its size,
        // buffer and address, its range of a slab, and the flags + geometry signature it was
        // built with): the map is not locked over the host's calls below.
        let mapped = map_read()
            .as_ref()
            .and_then(|value| value.get(&task.dest))
            .map(|item| {
                (
                    item.top,
                    item.updatable,
                    item.size,
                    item.resource.clone(),
                    item.gpu,
                    item.lease.clone(),
                    item.build_flags,
                    item.geom_sig,
                    item.compactable,
                    is_update_source_ready(
                        item.record_id,
                        item.submitted.load(Ordering::Acquire),
                        record_id,
                    ),
                    item.struct_gen,
                )
            });
        let mut flag_bits = task.flags;
        let geom_sig = geom_signature(task.top, task.count, &task.geometries);
        let update = flag_bits & 0x20 != 0;
        if update
            && !mapped.as_ref().is_some_and(|this_mapped| {
                this_mapped.9
                    && update_compatible(
                        (this_mapped.0, this_mapped.1, this_mapped.6, this_mapped.7),
                        task.top,
                        flag_bits,
                        geom_sig,
                    )
            })
        {
            C[C_UPDATE_WITHOUT].fetch_add(1, Ordering::Relaxed);
            flag_bits &= !0x20;
        }
        let instance_descriptors = instances.map_or(0, |this_instances| this_instances.0);
        let use_ptlas = task.top && !update && prepared.ptlas_instances_pass().is_some();
        let mut ptlas_decision: Option<ptlas::Decision> = None;
        let mut allow_ptlas_inputs = !task.ptlas_fallback;
        let mut details = task.info;
        let mut ptlas_title_range: Option<u64> = None;
        if use_ptlas && !task.ptlas_fallback {
            let ptlas_previous = ptlas::get(task.dest);
            let resident = mapped.as_ref().map(|this_mapped| ptlas::Resident {
                top: this_mapped.0,
                updatable: this_mapped.1,
                gpu: this_mapped.4,
                ready: this_mapped.9,
            });
            ptlas_title_range = task
                .block
                .as_ref()
                .map(|block| verified_title_range(task.dest, block));
            let allowance = ptlas::SizeBudget {
                dest_size: build_room(
                    task.span.as_ref().map(|this_span| this_span.1),
                    ptlas_title_range,
                ),
                scratch_size: task.scratch.map(|(_, r)| r),
                result_bytes: details.ResultDataMaxSizeInBytes,
                build_scratch_bytes: details.ScratchDataSizeInBytes,
                update_scratch_bytes: details.UpdateScratchDataSizeInBytes,
            };
            let decision = ptlas::decide(
                ptlas_previous,
                resident,
                task.count,
                flag_bits,
                allowance,
                ptlas::rebuild_every(),
            );
            match decision {
                ptlas::Decision::PerformUpdate { .. } => {
                    flag_bits |= ptlas::ALLOW_UPDATE | ptlas::PERFORM_UPDATE;
                }
                ptlas::Decision::FullAllowUpdate(_) => {
                    flag_bits = (flag_bits & !ptlas::PERFORM_UPDATE) | ptlas::ALLOW_UPDATE;
                }
                ptlas::Decision::FallbackNormalFull => {
                    flag_bits &= !(ptlas::ALLOW_UPDATE | ptlas::PERFORM_UPDATE);
                    allow_ptlas_inputs = false;
                    let raw_inputs = host_inputs_with(
                        true,
                        flag_bits,
                        task.count,
                        &task.geometries,
                        if task.count > 0 {
                            prepared.empty_gpu
                        } else {
                            0
                        },
                        false,
                    );
                    if let Some(raw_details) = host_prebuild(prepared, raw_inputs, &task.geometries)
                    {
                        details = raw_details;
                    }
                }
            }
            ptlas_decision = Some(decision);
        }
        // A top level built for legacy refits (`VELO_RT_TL_REFIT`, bypassed when `VELO_PTLAS=1`):
        // an update in place where the structure there is its last full build's and the description
        // holds ([`refit_plan`]), else a full build.
        let refit = !use_ptlas && task.top && !update && tl_refit_every().is_some();
        let refit_previous = if refit { refit_get(task.dest) } else { None };
        if refit {
            flag_bits |= 0x1;
            let every = tl_refit_every().unwrap_or(1);
            if refit_plan(
                refit_previous,
                mapped
                    .as_ref()
                    .filter(|this_mapped| this_mapped.9)
                    .map(|this_mapped| (this_mapped.0, this_mapped.1, this_mapped.4)),
                task.count,
                flag_bits,
                every,
            ) {
                flag_bits |= 0x20;
            }
        }
        let inputs = host_inputs_with(
            task.top,
            flag_bits,
            task.count,
            &task.geometries,
            instance_descriptors,
            allow_ptlas_inputs,
        );
        let updating = flag_bits & 0x20 != 0;
        // An update leaves its structure as compactable as it was: a compacted one is not
        // compacted again ([`copied`]).
        let standing = mapped
            .as_ref()
            .filter(|_| updating)
            .map(|this_mapped| this_mapped.8);
        let compactable = flag_bits & ALLOW_COMPACTION != 0 && standing.unwrap_or(true);
        let assigned_slot = job_size_slots[index]
            .filter(|_| takes_size(flag_bits, standing, !task.posts.is_empty()));
        let sizes = assigned_slot.is_some();
        let update_unsized = updating && !sizes && flag_bits & ALLOW_COMPACTION != 0;
        let title_range = full_build_bounds_required(task.block.is_some(), updating).then(|| {
            ptlas_title_range.unwrap_or_else(|| {
                task.block
                    .as_ref()
                    .map_or(0, |block| verified_title_range(task.dest, block))
            })
        });
        let fallback_to_slab = task.block.is_some()
            && !updating
            && promote_oversized_blas_to_slab(
                task.top,
                task.dest,
                details.ResultDataMaxSizeInBytes,
                task.span.as_ref().map(|this_span| this_span.1),
                title_range,
            );
        // (buffer, address, the structure's range of a slab) it is built into. One the
        // title allocated: at its destination, in its block ([`placed`]), the console's
        // structure the same bytes; an update is in place there. A rehydrate's (a prebuilt
        // structure, [`Lease`]): into the mapped one's range where that is one and large
        // enough (the console's rehydrate is in place too, at the same address), else into
        // a new range, and the mapped one's goes back when the new one replaces it.
        let mut map_guard = map();
        let positioned =
            if let Some(block) = (!fallback_to_slab).then_some(task.block.as_ref()).flatten() {
                Some((block.clone(), task.dest, None))
            } else if let Some(current) = map_guard
                .as_ref()
                .and_then(|this_map_guard| this_map_guard.get(&task.dest))
                .filter(|item| {
                    item.top == task.top
                        && mapped.as_ref().is_some_and(|previous| {
                            previous.10 == item.struct_gen && previous.4 == item.gpu
                        })
                        && (!updating
                            || (item.updatable
                                && update_compatible(
                                    (item.top, item.updatable, item.build_flags, item.geom_sig),
                                    task.top,
                                    flag_bits,
                                    geom_sig,
                                )
                                && is_update_source_ready(
                                    item.record_id,
                                    item.submitted.load(Ordering::Acquire),
                                    record_id,
                                )))
                        && item.lease.as_ref().is_some_and(|lease| {
                            (updating || lease.room >= details.ResultDataMaxSizeInBytes)
                                && lease.compacting.load(Ordering::Acquire) == 0
                        })
                        && can_reuse_owned_compact_source(item, record_id)
                })
            {
                C[C_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                Some((current.resource.clone(), current.gpu, current.lease.clone()))
            } else if updating {
                // An in-place update requires Dest == Src; never allocate a fresh lease
                // that would fail the source check and evict a newer concurrent replacement.
                None
            } else {
                drop(map_guard);
                let positioned = Lease::take(details.ResultDataMaxSizeInBytes)
                    .map(|lease| (lease.resource.clone(), lease.gpu, Some(Arc::new(lease))));
                map_guard = map();
                positioned
            };
        let or_insert_with = map_guard.get_or_insert_with(BTreeMap::new);
        let mut note_refusal = |b_tree_map: &mut BTreeMap<u64, Structure>,
                                preserve_concurrent: bool,
                                may_keep: bool| {
            let replaced_concurrently = preserve_concurrent
                && b_tree_map.get(&task.dest).is_some_and(|cur| {
                    mapped
                        .as_ref()
                        .is_none_or(|previous| cur.struct_gen != previous.10)
                });
            let retained = !replaced_concurrently
                && match refused_entry(
                    b_tree_map,
                    task.dest,
                    (task.top, flag_bits, geom_sig, may_keep),
                    structure_standing,
                    gone,
                ) {
                    Refused::Kept => true,
                    Refused::Gone(previous) => {
                        dropped_structures.extend(previous);
                        last_map_owner.insert(task.dest, None);
                        false
                    }
                };
            if !task.top {
                if !retained {
                    phase_c_refused_blases.push(task.dest);
                }
            } else {
                last_tlas_refusal.insert(task.dest, index);
            }
            record_post_refusals(last_post_refusal, &task.posts, index);
        };
        let Some((resource, gpu, lease)) = positioned else {
            note_refusal(or_insert_with, true, true);
            continue;
        };
        if updating
            && !or_insert_with.get(&task.dest).is_some_and(|value| {
                value.gpu == gpu
                    && value.top == task.top
                    && value.updatable
                    && mapped.as_ref().is_some_and(|previous| {
                        previous.10 == value.struct_gen && previous.4 == value.gpu
                    })
                    && update_compatible(
                        (
                            value.top,
                            value.updatable,
                            value.build_flags,
                            value.geom_sig,
                        ),
                        task.top,
                        flag_bits,
                        geom_sig,
                    )
                    && is_update_source_ready(
                        value.record_id,
                        value.submitted.load(Ordering::Acquire),
                        record_id,
                    )
            })
        {
            note_refusal(or_insert_with, true, true);
            continue;
        }
        // Bound every block-backed full build (including failed updates promoted to full)
        // against both any reserved span and the current verified title allocation range,
        // with checked destination-end arithmetic.
        let full = details.ResultDataMaxSizeInBytes;
        let write_bytes = if updating {
            or_insert_with
                .get(&task.dest)
                .map_or(full, |value| value.size)
        } else {
            full
        };
        if !fallback_to_slab
            && let Err(space_left) = check_build_bounds(
                task.dest,
                write_bytes,
                task.span.as_ref().map(|this_span| this_span.1),
                title_range,
            )
        {
            C[C_LARGER].fetch_add(1, Ordering::Relaxed);
            note_static_trace_refusal(task.top, inputs.Flags.0 as u32);
            log_refused_larger(
                task.dest,
                write_bytes,
                space_left,
                task.flags & 0x20 != 0,
                task.span.is_none(),
            );
            note_refusal(or_insert_with, true, false);
            continue;
        }
        let need = if updating {
            details.UpdateScratchDataSizeInBytes
        } else {
            details.ScratchDataSizeInBytes
        };
        let scratch = match task.scratch {
            Some((_, range)) if need > range && fallback_to_slab => {
                let location = *scratch_length;
                *scratch_length += need.max(1).next_multiple_of(256);
                Err(location)
            }
            // (an update the layer makes a full build needs the full build's scratch, more
            // than the title gave it)
            Some((_, range)) if need > range => {
                C[C_SCRATCH_SHORT].fetch_add(1, Ordering::Relaxed);
                note_static_trace_refusal(task.top, inputs.Flags.0 as u32);
                note_refusal(or_insert_with, true, true);
                continue;
            }
            Some((location, _)) => Ok(location),
            None => {
                let location = *scratch_length;
                *scratch_length += need.max(1).next_multiple_of(256);
                Err(location)
            }
        };
        // Record the structure's size independently of its reusable backing capacity.
        let size = if updating {
            or_insert_with
                .get(&task.dest)
                .map_or(details.ResultDataMaxSizeInBytes, |value| value.size)
        } else {
            details.ResultDataMaxSizeInBytes
        };
        build_memory.push((scratch, need, size));
        if narrow_rt {
            build_resources[index] = Some((
                resource.clone(),
                task.scratch_buffer.clone().filter(|_| scratch.is_ok()),
            ));
        }
        host_list.keep(&resource);
        let span = (!fallback_to_slab)
            .then(|| task.span.as_ref().map(|this_span| this_span.0.clone()))
            .flatten();
        keep_span(host_list, &span);
        // (a prebuilt structure's range: not handed out again before this list has run,
        // should its memory be taken back first)
        if let Some(lease) = &lease {
            host_list.hold(Box::new(lease.clone()));
        }
        let holds = instances.map(|instance| instance.1.clone());
        if let Some(this_holds) = &holds {
            keep_holds(host_list, this_holds);
        }
        let spans = instances.map(|instance| instance.2.clone());
        if let Some(this_ranges) = &spans {
            host_list.hold(Box::new(this_ranges.clone()));
        }
        // A bottom level's copy: in its own range again where its structure is built in
        // place (an update always is) and the range is large enough, else in a new one. A
        // top level built before keeps the range it was built with, so a structure built
        // in place whose copy moved is read through its old copy until the next top-level
        // build: positions of before, bounded by that copy's own counts.
        let range = if task.top {
            task.array.clone().map(RangeOwner::new)
        } else {
            let (length, triangles) = copy_len(&task.geometries);
            // The legacy no-positions shortcut may discard the first BLAS
            // before a pool consumer asks. A requested NVAPI run retains its
            // copies through qualification and every reachable fallback.
            let triangles = if nvapi::native_rt_requested() {
                triangles
            } else {
                opt::copied_triangles(triangles)
            };
            let owned = or_insert_with
                .get(&task.dest)
                .filter(|item| item.gpu == gpu)
                .and_then(|value| value.range.as_ref())
                .filter(|item| can_reuse_range_in_place(item.is_exclusive(), item.len, length))
                .map(RangeOwner::arc);
            // The pool serves both SM 6.6 translations and external overrides.
            let range = if triangles == 0
                || !shader_replace::positions_read()
                || elide_native_position_copies()
            {
                None
            } else if let Some(owned) = owned {
                POS[X_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                Some(owned)
            } else {
                allocate(length, triangles, false)
            };
            if let Some(this_range) = &range {
                writes.push((index, this_range.clone()));
            }
            range.map(RangeOwner::new)
        };
        // Its compacted size's qword (bound to this job's reserved slot index).
        let slot = post.zip(assigned_slot).map(|(p, idx)| (p.clone(), idx));
        let location = slot.as_ref().map(|this_slot| this_slot.1);
        let build_gen = BUILD_GEN.fetch_add(1, Ordering::Relaxed);
        let (previous_holds, previous_span) = if task.top {
            or_insert_with
                .get(&task.dest)
                .filter(|item| item.top && item.gpu == gpu)
                .map_or((None, None), |value| {
                    (value.holds.clone(), value.span.clone())
                })
        } else {
            (None, None)
        };
        if task.top {
            tops.push((
                task.dest,
                resource.clone(),
                gpu,
                span.clone(),
                holds.clone(),
                build_gen,
            ));
            top_job_indices.push(index);
        }
        let own_compact_tracked = if track_owned_compaction
            && !task.top
            && !updating
            && flag_bits & 0x1 == 0
            && compactable
            && slot.is_some()
            && let Some(lease_ref) = &lease
        {
            compact_candidates.push((index, (task.dest, Arc::downgrade(lease_ref), record_id)));
            true
        } else {
            false
        };
        // (an update keeps the full build's qword of the structure it updates, and its own
        // is its newest update's, [`Structure::compacted_size`])
        if updating
            && or_insert_with
                .get(&task.dest)
                .is_some_and(Structure::resized)
        {
            C[C_UPDATE_RESIZED].fetch_add(1, Ordering::Relaxed);
        }
        let (compacted, updated) = if updating {
            (
                or_insert_with
                    .get(&task.dest)
                    .and_then(|value| value.compacted.clone()),
                slot,
            )
        } else {
            (slot, None)
        };
        let compactable = if updating {
            compactable
                || or_insert_with
                    .get(&task.dest)
                    .is_some_and(|value| value.compactable)
        } else {
            compactable
        };
        let prev_refit_before_put = refit_get(task.dest);
        let prev_ptlas_before_put = if use_ptlas {
            ptlas::get(task.dest)
        } else {
            None
        };
        if let Some(previous_struct) = put(
            or_insert_with,
            task.dest,
            Structure {
                resource,
                gpu,
                size,
                lease,
                span,
                top: task.top,
                updatable: flag_bits & 0x1 != 0,
                build_flags: flag_bits & !0x20,
                geom_sig,
                holds,
                prev_holds: previous_holds,
                prev_span: previous_span,
                build_gen,
                range,
                ranges: spans,
                compactable,
                own_compact_tracked,
                compacted,
                updated,
                decoded_ibs: task.cached_ibs.take(),
                struct_gen: next_struct_gen(),
                record_id,
                submitted: batch_submitted.clone(),
            },
        ) {
            if previous_struct.submitted.load(Ordering::Acquire)
                && !saved_committed.contains_key(&task.dest)
            {
                saved_committed.insert(
                    task.dest,
                    (
                        previous_struct,
                        prev_refit_before_put,
                        prev_ptlas_before_put,
                    ),
                );
            } else {
                dropped_structures.push(previous_struct);
            }
        }
        if updating {
            update_producer[index] = last_map_owner.get(&task.dest).copied().flatten();
        }
        last_map_owner.insert(task.dest, Some(index));
        if let Some(decision) = ptlas_decision {
            ptlas::record_decision(decision);
            let next_slot = match decision {
                ptlas::Decision::PerformUpdate { next_updates } => Some(ptlas::Slot {
                    num_descs: task.count,
                    base_flags: flag_bits & !ptlas::PERFORM_UPDATE,
                    gpu,
                    updates_since_rebuild: next_updates,
                    record_id,
                }),
                ptlas::Decision::FullAllowUpdate(_) => Some(ptlas::Slot {
                    num_descs: task.count,
                    base_flags: flag_bits & !ptlas::PERFORM_UPDATE,
                    gpu,
                    updates_since_rebuild: 0,
                    record_id,
                }),
                ptlas::Decision::FallbackNormalFull => None,
            };
            if next_slot.is_some() {
                recorded_refits.push(task.dest);
            }
            ptlas::note(task.dest, next_slot);
        }
        if refit {
            let next_refit = if updating {
                refit_previous.map(|this_refit_previous| Refit {
                    updates: this_refit_previous.updates + 1,
                    record_id,
                    ..this_refit_previous
                })
            } else {
                Some(Refit {
                    count: task.count,
                    flags: flag_bits & !0x20,
                    gpu,
                    updates: 0,
                    record_id,
                })
            };
            if next_refit.is_some() {
                recorded_refits.push(task.dest);
            }
            refit_note(task.dest, next_refit);
        }
        descriptors.push((
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: gpu,
                Inputs: inputs,
                SourceAccelerationStructureData: if updating { gpu } else { 0 },
                ScratchAccelerationStructureData: 0,
            },
            index,
            location,
        ));
        let counter = match (rehydrate, task.top, updating) {
            (true, ..) => C_REHYDRATES,
            (_, true, _) => C_TOPS,
            (_, _, true) => C_UPDATES,
            _ => C_BUILDS,
        };
        descriptor_statistics.push((counter, update_unsized));
        #[cfg(feature = "diagnostics")]
        if task.top {
            let described = Arc::new(mem::take(&mut task.described));
            with(&TOPS, |m| {
                let builds = m.entry(task.dest).or_default();
                builds.push_front(described);
                builds.truncate(KEPT_BUILDS);
            });
        } else {
            let how = match (rehydrate, updating, task.flags & 0x20 != 0) {
                (true, ..) => "rehydrated",
                (_, true, _) => "updated",
                (_, false, true) => "built (an update without a structure)",
                _ => "built",
            };
            let geometries = task
                .geometries
                .iter()
                .enumerate()
                .map(|(this_index, geometry)| {
                    // SAFETY: triangle descriptions (`geometry` makes only those).
                    let t = unsafe { geometry.Anonymous.Triangles };
                    Geometry {
                        vertex_format: t.VertexFormat.0 as u32,
                        stride: t.VertexBuffer.StrideInBytes,
                        vertices: t.VertexCount,
                        index_format: t.IndexFormat.0 as u32,
                        indices: t.IndexCount,
                        transform: t.Transform3x4 != 0,
                        packed: task.decodes.iter().any(|decode| decode.0 == this_index),
                        quantised: task
                            .positions
                            .iter()
                            .any(|position| position.0 == this_index),
                        opaque: geometry.Flags.0 & 1 != 0,
                        source: task.sources[this_index],
                    }
                })
                .collect();
            with(&MADE, |m| {
                m.insert(
                    task.dest,
                    Made {
                        how: how.to_owned(),
                        geometries,
                    },
                )
            });
        }
        drop(map_guard);
        if task.top
            && task.count > 0
            && !phase_c_refused_blases.is_empty()
            && tlas_lives[index].as_ref().is_some_and(|tlas_live| {
                live_may_contain_any(tlas_live.entries, &tlas_live.table, &phase_c_refused_blases)
            })
        {
            // Capture the exact BLAS map at job `k`'s submission position so regeneration
            // never sees a future BLAS build recorded by a later job in this batch.
            regen_live_at[index] = Some(live());
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn regenerate_job_instances(
    prepared: &Ready,
    host_list: &HostList,
    tasks: &[Job],
    regen_live_at: &[Option<Arc<Live>>],
    try_t4: bool,
    t4_snapshots: &mut [Option<Snapshot>],
    passes: &mut bool,
    descriptors: &mut Vec<scratch::Desc>,
    barriers: &mut Vec<D3D12_RESOURCE_BARRIER>,
    update_producer: &[Option<usize>],
    build_memory: &mut Vec<scratch::BuildMem>,
    descriptor_statistics: &mut Vec<(usize, bool)>,
    tops: &mut Vec<scratch::Top>,
    top_job_indices: &mut Vec<usize>,
    last_map_owner: &mut HashMap<u64, Option<usize>>,
    dropped_structures: &mut Vec<Structure>,
    last_tlas_refusal: &mut HashMap<u64, usize>,
    last_post_refusal: &mut BTreeMap<u64, usize>,
) {
    if regen_live_at.iter().any(Option::is_some) {
        // Regenerate instance translations for any TLAS that saw an earlier Phase C BLAS refusal,
        // using the exact `regen_live_at[*k]` snapshot captured at job `*k`'s Phase C position so
        // later BLAS builds in the same batch are never leaked backwards.
        let mut strip_jobs: HashSet<usize> = HashSet::new();
        let mut regenerated_full_jobs: HashSet<usize> = HashSet::new();
        let mut regen_uavs: Vec<PooledUav> = Vec::new();
        let mut regen_table_upload = None;
        let mut regen_bound_table = None;
        let mut regen_batch = InstanceBatch::default();
        for (descriptor, k, _) in descriptors.iter_mut() {
            let Some(fresh_live) = regen_live_at[*k].as_ref() else {
                continue;
            };
            if descriptor.SourceAccelerationStructureData != 0 {
                // Regenerating an in-place TLAS update can change instance active/inactive state,
                // which D3D12/Vulkan forbids for PERFORM_UPDATE; strip it instead.
                strip_jobs.insert(*k);
                continue;
            }
            let task = &tasks[*k];
            let Some((source, bias, source_uav)) = task.instances.as_ref() else {
                continue;
            };
            let Some(array) = task.array.clone() else {
                strip_jobs.insert(*k);
                continue;
            };
            let Some(transient_uav) = take_transient_uav(
                u64::from(task.count) * 64,
                true,
                "ray tracing instances (regen)",
            ) else {
                strip_jobs.insert(*k);
                continue;
            };
            let Some(addresses) = instance_table(&mut regen_table_upload, fresh_live, |lv| {
                upload_instance_table(host_list, lv)
            }) else {
                strip_jobs.insert(*k);
                continue;
            };
            let ptlas_pass = prepared.ptlas_instances_pass();
            let (first, synchronize) = regen_batch.push(array.at, *passes);
            if first {
                crate::barriers::flush_for_dispatch(host_list);
                if let Some((pass, inert_resource, _)) = ptlas_pass {
                    pass.bind(host_list);
                    host_list.keep(inert_resource);
                } else {
                    prepared.copies.instances.bind(host_list);
                }
                host_list.keep(&prepared.counts);
            }
            host_list.hold(Box::new(array.clone()));
            let array_gpu = prepared.copies.gpu + array.at;
            let out_gpu = transient_uav.gpu;
            if try_t4 && *k < t4_snapshots.len() {
                t4_snapshots[*k] = Some(Snapshot {
                    buffer: transient_uav.resource().clone(),
                    len: u64::from(task.count) * 64,
                });
            }
            host_list.mark_work();
            // SAFETY: an open list, live buffers.
            unsafe {
                if let Some((_, _, inert_gpu)) = ptlas_pass {
                    let constants = [
                        task.count,
                        fresh_live.entries,
                        *bias,
                        0,
                        inert_gpu as u32,
                        (inert_gpu >> 32) as u32,
                    ];
                    host_list.list.SetComputeRoot32BitConstants(
                        0,
                        ptlas::INSTANCES_PTLAS_CONSTANTS,
                        constants.as_ptr().cast(),
                        0,
                    );
                } else {
                    let constants = [task.count, fresh_live.entries, *bias, 0];
                    host_list
                        .list
                        .SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                }
                host_list
                    .list
                    .SetComputeRootShaderResourceView(1, *source - u64::from(*bias));
                if regen_bound_table != Some(addresses) {
                    host_list
                        .list
                        .SetComputeRootShaderResourceView(2, addresses[0]);
                    host_list
                        .list
                        .SetComputeRootShaderResourceView(3, addresses[1]);
                    regen_bound_table = Some(addresses);
                }
                host_list.list.SetComputeRootUnorderedAccessView(4, out_gpu);
                if first {
                    host_list.list.SetComputeRootUnorderedAccessView(
                        5,
                        prepared.counts_gpu + u64::from(RT_COUNTS) * 4,
                    );
                }
                host_list
                    .list
                    .SetComputeRootUnorderedAccessView(6, array_gpu);
                match synchronize {
                    InstanceWait::None => {}
                    InstanceWait::PriorWork => {
                        if let Some(source_resource) = source_uav {
                            host_list.list.ResourceBarrier(&[
                                uav_barrier_for(&prepared.copies._pool),
                                uav_barrier_for(&prepared.counts),
                                uav_barrier_for(source_resource),
                            ]);
                        } else {
                            host_list.list.ResourceBarrier(&[
                                uav_barrier_for(&prepared.copies._pool),
                                uav_barrier_for(&prepared.counts),
                            ]);
                        }
                    }
                    InstanceWait::SameArray => host_list
                        .list
                        .ResourceBarrier(&[uav_barrier_for(&prepared.copies._pool)]),
                }
                host_list.list.Dispatch(task.count.div_ceil(64), 1, 1);
            }
            *passes = true;
            descriptor.Inputs.Anonymous.InstanceDescs = out_gpu;
            // Refresh holds/ranges on MAP (if this job owns MAP[dest]) and on `tops`.
            // Persist update/refit ineligibility so no later batch can reactivate an
            // inactive regenerated instance via PERFORM_UPDATE until a clean full build.
            if last_map_owner.get(&task.dest) == Some(&Some(*k)) {
                if let Some(m) = map().as_mut()
                    && let Some(s) = m.get_mut(&task.dest)
                {
                    s.holds = Some(fresh_live.holds.clone());
                    s.ranges = Some(fresh_live.ranges.clone());
                    s.updatable = false;
                }
                refit_note(task.dest, None);
                ptlas::note(task.dest, None);
            }
            for (top, &top_k) in tops.iter_mut().zip(top_job_indices.iter()) {
                if top_k == *k {
                    top.4 = Some(fresh_live.holds.clone());
                }
            }
            regenerated_full_jobs.insert(*k);
            regen_uavs.push(transient_uav);
        }
        // Any same-batch PERFORM_UPDATE whose producer was a regenerated full TLAS could flip an
        // inactive regenerated instance back to active if a BLAS was rebuilt in between; strip it.
        strip_updates_of_regenerated_producers(
            update_producer,
            &regenerated_full_jobs,
            &mut strip_jobs,
        );
        if !regen_uavs.is_empty() {
            barriers.clear();
            barriers.push(uav_barrier_for(&prepared.counts));
            barriers.push(uav_barrier_for(&prepared.copies._pool));
            barriers.extend(regen_uavs.iter().map(|regen_uav| {
                transition(
                    regen_uav.resource(),
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )
            }));
            // SAFETY: an open list, live buffers in unordered access.
            unsafe { host_list.list.ResourceBarrier(barriers) };
            for regen_uav in regen_uavs {
                host_list.hold(Box::new(regen_uav));
            }
        }
        if !strip_jobs.is_empty() {
            // Any in-place `PERFORM_UPDATE` whose producer job was stripped must also be stripped
            // (recursively) so D3D12 never records an update targeting an unbuilt source structure.
            expand_stripped_dependents(update_producer, &mut strip_jobs);
            let mut paired_descriptors: Vec<(
                (
                    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
                    Option<u32>,
                ),
                usize,
            )> = descriptors
                .drain(..)
                .map(|(d, k, slot)| ((d, slot), k))
                .collect();
            let stripped = strip_dependent_tlas_builds_by_index(
                |k| strip_jobs.contains(&k),
                &mut paired_descriptors,
                build_memory,
                descriptor_statistics,
                tops,
                top_job_indices,
            );
            descriptors.extend(
                paired_descriptors
                    .into_iter()
                    .map(|((d, slot), k)| (d, k, slot)),
            );
            if !stripped.is_empty() {
                let to_evict =
                    apply_stripped_map_ownership(&stripped, |k| tasks[k].dest, last_map_owner);
                if !to_evict.is_empty() {
                    let mut map_result = map();
                    if let Some(this_map_result) = map_result.as_mut() {
                        for destination in to_evict {
                            if let Some(previous) = gone(this_map_result, destination) {
                                dropped_structures.push(previous);
                            }
                        }
                    }
                }
                for item in stripped {
                    let destination = tasks[item].dest;
                    last_tlas_refusal
                        .entry(destination)
                        .and_modify(|previous| *previous = (*previous).max(item))
                        .or_insert(item);
                    record_post_refusals(last_post_refusal, &tasks[item].posts, item);
                }
            }
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn record_direct_job_builds(
    prepared: &Ready,
    host_list: &HostList,
    list4: &ID3D12GraphicsCommandList4,
    jobs: &[Job],
    post: Option<&Arc<PostBuild>>,
    descriptors: &mut [scratch::Desc],
    build_memory: &[scratch::BuildMem],
    scratch: Option<&PooledUav>,
    build_resources: &[Option<(ID3D12Resource, Option<ID3D12Resource>)>],
    base: u64,
    narrow_rt: bool,
    lean: bool,
    parallel_rt: bool,
    parallel_mode: bool,
    pure_tlas: bool,
    rt_ranges: &[(u64, u64)],
    barriers: &mut Vec<D3D12_RESOURCE_BARRIER>,
    writes: &[(usize, Arc<Range>)],
) -> bool {
    let mut recorded = true;
    // SAFETY: an open list; the structures, scratch and inputs live while
    // the list holds them. Geometry descriptions live through the calls.
    unsafe {
        // (the post-build buffer's GPU address: a live buffer)
        let post_gpu = post.map_or(0, |this_post| this_post.resource.GetGPUVirtualAddress());
        let mut batch = (descriptors.len() > 1).then(BuildBatch::default);
        let layer_scratch = scratch.map(|this_scratch| this_scratch.resource().clone());
        let mut segment: Option<Vec<ID3D12Resource>> = narrow_rt.then(Vec::new);
        let mut segment_has_top = false;
        let post_resource = post
            .filter(|_| !lean)
            .map(|this_post| this_post.resource.clone());
        for ((descriptor, k, slot), &(location, scratch_size, result_size)) in
            descriptors.iter_mut().zip(build_memory)
        {
            descriptor.ScratchAccelerationStructureData = match location {
                Ok(title) => title,
                Err(displacement) => base + displacement,
            };
            let ordered_before = batch.as_mut().is_some_and(|batch| {
                batch.push(
                    jobs[*k].top,
                    descriptor.DestAccelerationStructureData,
                    result_size,
                    descriptor.ScratchAccelerationStructureData,
                    scratch_size,
                )
            });
            if ordered_before {
                if let Some(named) =
                    narrow_rt_uav_barriers(segment.as_deref().filter(|_| !segment_has_top))
                {
                    list4.ResourceBarrier(&named);
                } else if parallel_mode {
                    rt_global_barrier(
                        host_list,
                        D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
                            | D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                        D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
                            | D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                        D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
                            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                        D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
                            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
                            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                    );
                } else {
                    list4.ResourceBarrier(&[uav_barrier()]);
                }
                segment = narrow_rt.then(Vec::new);
                segment_has_top = false;
            }
            segment_has_top |= jobs[*k].top;
            if let Some(stored) = segment.as_mut() {
                match build_resources[*k].as_ref().and_then(|build_resource| {
                    built_rt_resources(build_resource, location.is_ok(), layer_scratch.as_ref())
                }) {
                    Some([destination, scratch]) => {
                        stored.extend([destination, scratch]);
                        if let Some(post_resource) =
                            post_resource.as_ref().filter(|_| slot.is_some())
                        {
                            stored.push(post_resource.clone());
                        }
                    }
                    None => segment = None,
                }
            }
            let details =
                slot.map(
                    |this_slot| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                        DestBuffer: post_gpu + 8 * u64::from(this_slot),
                        InfoType:
                            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                    },
                );
            if nvapi_triangles(&jobs[*k].geometries) {
                if !nvapi::build_blas_ex(list4, descriptor, details.as_ref()) {
                    tracing::warn!(dest = jobs[*k].dest, "NVAPI triangle BLAS build refused");
                    recorded = false;
                    break;
                }
            } else {
                list4.BuildRaytracingAccelerationStructure(
                    descriptor,
                    details.as_ref().map(slice::from_ref),
                );
            }
        }
        if parallel_rt {
            // Loom C50A/C67A: defer the post-build RT barrier until opposite-level RT,
            // trace dispatch, draw, copy, conflicting scratch/dest, or Close().
            crate::barriers::defer_rt_post_barrier(host_list, rt_ranges, pure_tlas);
        } else if parallel_mode {
            // Scoped post-build Enhanced Barrier (orders TLAS reads, RT trace in both compute
            // and graphics shaders on direct lists, and post-build copies).
            let shading = if host_list.list.GetType() == D3D12_COMMAND_LIST_TYPE_COMPUTE {
                D3D12_BARRIER_SYNC_COMPUTE_SHADING
            } else {
                D3D12_BARRIER_SYNC_ALL_SHADING
            };
            rt_global_barrier(
                host_list,
                D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
                    | D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                shading
                    | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
                    | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
                    | D3D12_BARRIER_SYNC_COPY,
                D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
                    | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
                    | D3D12_BARRIER_ACCESS_SHADER_RESOURCE
                    | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                    | D3D12_BARRIER_ACCESS_COPY_SOURCE,
            );
        } else {
            barriers.clear();
            if let (Some(stored), false) = (segment.as_mut(), writes.is_empty()) {
                stored.push(prepared.copies._pool.clone());
            }
            match narrow_rt_uav_barriers(segment.as_deref().filter(|_| !segment_has_top)) {
                Some(named) => barriers.extend(named),
                None => barriers.push(uav_barrier()),
            }
            if lean && let Some(this_post) = post {
                barriers.push(transition(
                    &this_post.resource,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                ));
            }
            list4.ResourceBarrier(barriers);
        }
    }
    recorded
}

/// Instance dispatches share a pipeline and can overlap when they write
/// different pool allocations. The diagnostic count uses an atomic add.
#[derive(Default)]
struct InstanceBatch {
    arrays: HashSet<u64>,
}

#[derive(Debug, PartialEq, Eq)]
enum InstanceWait {
    None,
    PriorWork,
    SameArray,
}

impl InstanceBatch {
    /// Whether to bind the pass and whether to order preceding GPU work.
    fn push(&mut self, location: u64, already_ordered: bool) -> (bool, InstanceWait) {
        let first = self.arrays.is_empty();
        let repeated = !self.arrays.insert(location);
        let wait = if first && !already_ordered {
            InstanceWait::PriorWork
        } else if repeated {
            // This orders all preceding writes to the pool, so only
            // remember the array about to be written in the new interval.
            self.arrays.clear();
            self.arrays.insert(location);
            InstanceWait::SameArray
        } else {
            InstanceWait::None
        };
        (first, wait)
    }
}

/// Builds at one level can overlap while both results and scratch are
/// disjoint. Updates in this path read their own destination. A TLAS can
/// read any mapped BLAS, so changing levels ends the batch.
#[derive(Default)]
pub(crate) struct BuildBatch {
    top: Option<bool>,
    results: BTreeMap<u64, u64>,
    scratch: BTreeMap<u64, u64>,
}

impl BuildBatch {
    /// Adds a build and says whether a UAV barrier must precede it.
    pub(crate) fn push(
        &mut self,
        top: bool,
        destination: u64,
        result_size: u64,
        scratch: u64,
        scratch_size: u64,
    ) -> bool {
        let dest_end = destination.saturating_add(result_size.max(1));
        let scratch_end = scratch.saturating_add(scratch_size.max(1));
        let overlaps = |spans: &BTreeMap<u64, u64>, location, finish| {
            spans
                .range(..finish)
                .next_back()
                .is_some_and(|(_, &last_end)| location < last_end)
        };
        let barrier = self.top.is_some_and(|previous| previous != top)
            || overlaps(&self.results, destination, dest_end)
            || overlaps(&self.scratch, scratch, scratch_end);
        if barrier {
            self.results.clear();
            self.scratch.clear();
        }
        self.top = Some(top);
        self.results.insert(destination, dest_end);
        self.scratch.insert(scratch, scratch_end);
        barrier
    }
}

/// A top level built for refits ([`tl_refit_every`]): the description of its last full build
/// (instance count, flags without PERFORM_UPDATE), where it was built, and the updates since.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Refit {
    count: u32,
    flags: u32,
    gpu: u64,
    updates: u32,
    record_id: u64,
}

/// By destination: the top levels built for refits. An entry goes with any change of what is
/// mapped there ([`put`], [`gone`]), and the build that maps it again writes it back.
static REFITS: Mutex<Option<HashMap<u64, Refit>>> = Mutex::new(None);

fn refit_get(destination: u64) -> Option<Refit> {
    REFITS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .and_then(|refits| refits.get(&destination).copied())
}

fn refit_note(destination: u64, refit: Option<Refit>) {
    if tl_refit_every().is_none() {
        return;
    }
    let mut refits = REFITS.lock().unwrap_or_else(|error| error.into_inner());
    let or_insert_with = refits.get_or_insert_with(HashMap::new);
    match refit {
        Some(this_refit) => {
            or_insert_with.insert(destination, this_refit);
        }
        None => {
            or_insert_with.remove(&destination);
        }
    }
}

/// Whether a top-level build of `count` instances with `flags` is an update of the structure
/// mapped at its destination ((top, takes updates, address)) rather than a full build.
fn refit_plan(
    previous: Option<Refit>,
    mapped: Option<(bool, bool, u64)>,
    total: u32,
    flag_bits: u32,
    every: u32,
) -> bool {
    let (Some(p), Some((top, updatable, gpu))) = (previous, mapped) else {
        return false;
    };
    top && updatable
        && gpu == p.gpu
        && p.count == total
        && p.flags == flag_bits & !0x20
        && p.updates + 1 < every
}

/// `VELO_RT_TL_REFIT` (on by default under Wine, off on Windows; `0` turns it off, `1` on):
/// top levels are built with `ALLOW_UPDATE` and updated in place while their description holds,
/// with a full build every `VELO_RT_TL_REFIT_EVERY` builds (default 8).
fn tl_refit_every() -> Option<u32> {
    static EVERY: OnceLock<Option<u32>> = OnceLock::new();
    *EVERY.get_or_init(|| {
        let enabled = refit_on_from(env::var("VELO_RT_TL_REFIT").ok().as_deref(), crate::host::on_wine());
        let every = refit_every_from(env::var("VELO_RT_TL_REFIT_EVERY").ok().as_deref());
        if enabled {
            tracing::info!(
                every,
                "host ray tracing: top levels refit (VELO_RT_TL_REFIT): updated in place while their description \
                 holds, a full build every {every}"
            );
        }
        enabled.then_some(every)
    })
}

fn refit_on_from(value: Option<&str>, wine: bool) -> bool {
    match value.map(str::trim) {
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("no") =>
        {
            false
        }
        Some(v)
            if v == "1"
                || v.eq_ignore_ascii_case("on")
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("yes") =>
        {
            true
        }
        _ => wine,
    }
}

fn refit_every_from(value: Option<&str>) -> u32 {
    value
        .and_then(|this_value| this_value.trim().parse::<u32>().ok())
        .map_or(8, |this_value| this_value.clamp(1, 1000))
}

/// D3D12's (and the title's build descriptions') `ALLOW_COMPACTION` build flag.
const ALLOW_COMPACTION: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompactionSource {
    TitleDynamic,
    TitleStatic,
    VeloOwn,
}

static COMPACTION_REJECTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn compaction_source(flag_bits: u32, owned: bool) -> Option<CompactionSource> {
    if flag_bits & ALLOW_COMPACTION == 0 {
        None
    } else if owned {
        Some(CompactionSource::VeloOwn)
    } else if flag_bits & D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32
        != 0
    {
        Some(CompactionSource::TitleDynamic)
    } else {
        Some(CompactionSource::TitleStatic)
    }
}

fn count_compaction_sources(into: &[AtomicU64; 3], tasks: impl Iterator<Item = (u32, bool)>) {
    for source in tasks.filter_map(|(flag_bits, owned)| compaction_source(flag_bits, owned)) {
        into[source as usize].fetch_add(1, Ordering::Relaxed);
    }
}

fn reject_compaction<'a>(tasks: impl Iterator<Item = &'a Job>) {
    t4::rejected(crate::t4::Reject::Compaction);
    count_compaction_sources(
        &COMPACTION_REJECTS,
        tasks.map(|task| (task.flags, task.own_compaction)),
    );
}

#[cfg(test)]
mod compaction_source_tests {
    use super::*;

    #[test]
    fn compaction_rejects_are_split_by_who_asked() {
        assert_eq!(compaction_source(0, false), None);
        assert_eq!(compaction_source(0x1, true), None);
        assert_eq!(compaction_source(0x20 | 0x1, false), None);
        assert_eq!(
            compaction_source(ALLOW_COMPACTION, false),
            Some(CompactionSource::TitleStatic)
        );
        assert_eq!(
            compaction_source(ALLOW_COMPACTION | 0x4, false),
            Some(CompactionSource::TitleStatic)
        );
        assert_eq!(
            compaction_source(ALLOW_COMPACTION | 0x1, false),
            Some(CompactionSource::TitleDynamic)
        );
        assert_eq!(
            compaction_source(ALLOW_COMPACTION | 0x1 | 0x20, false),
            Some(CompactionSource::TitleDynamic)
        );
        assert_eq!(
            compaction_source(ALLOW_COMPACTION, true),
            Some(CompactionSource::VeloOwn)
        );
        assert_eq!(
            compaction_source(ALLOW_COMPACTION | 0x1, true),
            Some(CompactionSource::VeloOwn)
        );

        let counts: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
        let batch = [
            (ALLOW_COMPACTION | 0x1, false),
            (ALLOW_COMPACTION | 0x1, false),
            (ALLOW_COMPACTION, false),
            (ALLOW_COMPACTION, true),
            (0x1, false),
            (0, true),
        ];
        count_compaction_sources(&counts, batch.into_iter());
        count_compaction_sources(&counts, [(ALLOW_COMPACTION, true)].into_iter());
        assert_eq!(
            counts.each_ref().map(|item| item.load(Ordering::Relaxed)),
            [2, 1, 2]
        );
        assert_eq!(
            [
                CompactionSource::TitleDynamic as usize,
                CompactionSource::TitleStatic as usize,
                CompactionSource::VeloOwn as usize
            ],
            [0, 1, 2]
        );
    }
}

pub(crate) fn compaction_rejects() -> [u64; 3] {
    COMPACTION_REJECTS
        .each_ref()
        .map(|item| item.load(Ordering::Relaxed))
}

/// A [`PostBuild`] of `qwords` qwords, zeroed; `None` (counted: no buffer) when it cannot be
/// made, and then the call's structures have no compacted size.
fn post_build(qwords: u64) -> Option<Arc<PostBuild>> {
    let (resource, payload) = host()?
        .shared_scratch(crate::hostmem::Pool::RayTracing, qwords * 8)
        .or_else(|| {
            C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
            None
        })?;
    crate::host::name(&resource, || "host ray tracing: compacted sizes".into());
    // SAFETY: the mapping of a buffer of that many bytes.
    unsafe { ptr::write_bytes(payload, 0, qwords as usize * 8) };
    Some(Arc::new(PostBuild {
        resource,
        data: payload,
        producer: OnceLock::new(),
        compact_seen_at: AtomicU64::new(0),
    }))
}

/// After the builds of [`record_jobs`] on `l` (their post-build information
/// written into `post`, in unordered access), each title ask for a compacted size of a
/// structure built here is answered: the qword copied from `post` into the host copy of the
/// title's destination, declared written, so that the layer puts it back into title memory
/// after the submission, where the title reads it (`gbuf_readback_size_qword_then_alloc_q`,
/// two BVH frames later). As a title copy into that memory is (`list.rs` `copy_owned`): a
/// buffer object there leaves its class first; a destination whose copy is the GPU's own
/// memory, or that has no copy, is not answered (counted).
#[inline(never)]
fn give_sizes(
    host_list: &HostList,
    post: Option<&Arc<PostBuild>>,
    tasks: &[Job],
    descriptors: &[(
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
        usize,
        Option<u32>,
    )],
    last_post_refusal: &BTreeMap<u64, usize>,
    lean: bool,
    lazy_post: bool,
) -> Vec<(u64, usize)> {
    let mut recorded_slots: Vec<(u64, usize)> = Vec::new();
    if let Some(post) = post {
        if !lean && !lazy_post {
            // SAFETY: an open list; the buffer was written by this list's builds.
            unsafe {
                host_list.list.ResourceBarrier(&[
                    transition(
                        &post.resource,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    ),
                    uav_barrier(),
                ]);
            }
        }
        host_list.keep(&post.resource);
    }
    let mut copied = false;
    let mut post_transitioned = !lazy_post;
    for (_, k, slot) in descriptors {
        let task = &tasks[*k];
        if task.posts.is_empty() {
            continue;
        }
        let (Some(post), Some(slot)) = (post, slot) else {
            // Built without ALLOW_COMPACTION, or the call's post-build buffer could not be
            // made.
            let reason = if task.flags & ALLOW_COMPACTION == 0 {
                C_POST_UNFLAGGED
            } else {
                C_POST_NO_BUFFER
            };
            C[reason].fetch_add(task.posts.len() as u64, Ordering::Relaxed);
            continue;
        };
        for &dest in &task.posts {
            if !post_publication_allowed(last_post_refusal, dest, *k) {
                continue;
            }
            // At a piece's address (`crate::pieces`): not memory; refused.
            if pieces::holds(dest, 8) {
                pieces::refused(crate::pieces::Refused::PostBuild, dest, 8);
                continue;
            }
            bufobj::destination(dest as usize, 8);
            // The destination is a slot of the title's staging buffer, memory the GPU owns
            // (the write-combined heap): the size is stored there when the list has run, and
            // the slot remembers its answer for the title's own copy of it into the entry's
            // readback buffer ([`size_copied`]), which is what its CPU reads.
            if regions::owned(dest as usize, 8) {
                let origin = post.data as usize + 8 * *slot as usize;
                host_list.defer_write(dest as *mut u8, Written::Mapped(origin), 8);
                SLOTS
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(dest, (post.clone(), origin));
                recorded_slots.push((dest, origin));
                continue;
            }
            let Some(duplicate) = shadow::find(dest, 8).filter(|item| takes_post_size(item, dest))
            else {
                C[C_POST_NO_COPY].fetch_add(1, Ordering::Relaxed);
                continue;
            };
            // Loom C66: transition `post.resource` to COPY_SOURCE lazily only when an
            // actual GPU `CopyBufferRegion` is recorded (zero legacy barrier when only
            // CPU `defer_write` or no post-asks are present).
            if !post_transitioned {
                // SAFETY: an open list; the post-build Enhanced Barrier in `record_jobs`
                // already ordered builds.
                unsafe {
                    host_list.list.ResourceBarrier(&[transition(
                        &post.resource,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                }
                post_transitioned = true;
            }
            duplicate.refresh(host_list, dest, 8, Ask::sized(Who::RtRange, 8));
            duplicate.gpu_writes(host_list, dest, 8);
            // SAFETY: an open list; both buffers live while the list holds them (the copy is
            // kept by its refresh).
            unsafe {
                host_list.list.CopyBufferRegion(
                    &duplicate.buffer,
                    duplicate.offset(dest),
                    &post.resource,
                    8 * u64::from(*slot),
                    8,
                )
            };
            C[C_POST_GIVEN].fetch_add(1, Ordering::Relaxed);
            copied = true;
        }
    }
    if copied {
        // Preserve the ordering after GPU copies into title memory.
        // SAFETY: an open list.
        unsafe { host_list.list.ResourceBarrier(&[uav_barrier()]) };
    }
    recorded_slots
}

/// Shading stages to wait on before a parallel RT build/compaction: `ALL_SHADING`
/// on `DIRECT` lists (covering preceding graphics-stage UAV writers as legacy
/// `uav_barrier()` did) and `COMPUTE_SHADING` on `COMPUTE`-only lists.
#[inline]
unsafe fn rt_pre_shading_sync(host_list: &HostList) -> D3D12_BARRIER_SYNC {
    if unsafe { host_list.list.GetType() } == D3D12_COMMAND_LIST_TYPE_DIRECT {
        D3D12_BARRIER_SYNC_ALL_SHADING
    } else {
        D3D12_BARRIER_SYNC_COMPUTE_SHADING
    }
}

/// Scoped Enhanced Barrier for ray-tracing build/copy synchronization (Loom C50A/C67A).
unsafe fn rt_global_barrier(
    host_list: &HostList,
    sync_before: D3D12_BARRIER_SYNC,
    sync_after: D3D12_BARRIER_SYNC,
    access_before: D3D12_BARRIER_ACCESS,
    access_after: D3D12_BARRIER_ACCESS,
) {
    let barrier = D3D12_GLOBAL_BARRIER {
        SyncBefore: sync_before,
        SyncAfter: sync_after,
        AccessBefore: access_before,
        AccessAfter: access_after,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 {
            pGlobalBarriers: &barrier,
        },
    };
    unsafe { host_list.list7.Barrier(&[group]) };
}

/// Thread groups a pass of ours dispatches at most in x; its threads step by the threads
/// dispatched (D3D12's limit is 65535).
const MOST_GROUPS: u32 = 65535;

/// The instance counts the title asked top-level sizes for ([`prebuild`]): the host's size to
/// the largest count answered with it. The title sizes a top level's memory once, by a
/// prebuild of its capacity (`xmem_bvh_tlas_prebuild`), and builds any count up to that there.
static TOP_ASKS: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());

fn top_asks() -> MutexGuard<'static, BTreeMap<u64, u32>> {
    TOP_ASKS.lock().unwrap_or_else(|error| error.into_inner())
}

/// The top levels' instance arrays by the structure's name, from its first build until the
/// title gives the memory at that name back ([`arrays_end`]). Taken with no other lock of this
/// module held but the pool's inside it.
static ARRAYS: Mutex<BTreeMap<u64, Arc<Range>>> = Mutex::new(BTreeMap::new());

fn arrays() -> MutexGuard<'static, BTreeMap<u64, Arc<Range>>> {
    ARRAYS.lock().unwrap_or_else(|error| error.into_inner())
}

/// The title gives `len` bytes of structure memory at `at` back: the instance arrays of the
/// top levels named there go (a list or record that holds one keeps it until it is reset or
/// replaced).
fn arrays_end(location: u64, length: u64) {
    let ended: Vec<Arc<Range>> = {
        let mut arrays_result = arrays();
        let names: Vec<u64> = arrays_result
            .range(location..location + length.max(1))
            .map(|(&n, _)| n)
            .collect();
        names
            .into_iter()
            .filter_map(|name| arrays_result.remove(&name))
            .collect()
    };
    drop(ended);
}

/// The range of top-level `job`'s instance array: one for the structure's name, at one place
/// from its first build on. The structure is built in place at its name, so a list recorded
/// before a build and run after it traces the new structure: the array it bound when it was
/// recorded ([`structure`]) must be the one that build writes, in the same list order. So the
/// array is made for every count the title can build there: the largest count it asked a
/// top-level size for that fits the range it gave the structure ([`TOP_ASKS`]: its capacity),
/// and no less than this build's. A build of more instances than the array holds gets a new
/// one at another place (counted: must be 0; a list recorded before then reads the old one,
/// which is short of the new structure's instances). `None` when the pool has no room
/// (counted): the top level gets no host structure.
#[inline(never)]
fn instance_array(task: &Job) -> Option<Arc<Range>> {
    let length = u64::from(task.count) * 4;
    if let Some(r) = arrays().get(&task.dest).filter(|item| item.len >= length) {
        return Some(r.clone());
    }
    // (the title's arena entries take a lock of its own: with none of ours held)
    let given = range_at(task.dest).map_or(0, |value| value.1);
    let most = top_asks()
        .range(..=given)
        .map(|(_, &total)| total)
        .max()
        .unwrap_or(0);
    let created = allocate(u64::from(most.max(task.count)) * 4, 0, true);
    match &created {
        Some(this_created) => {
            if arrays().insert(task.dest, this_created.clone()).is_some() {
                POS[X_ARRAYS_MOVED].fetch_add(1, Ordering::Relaxed);
            }
        }
        None => {
            map().as_mut().and_then(|value| gone(value, task.dest));
        }
    }
    created
}

/// Records [`TRIANGLES`] for each bottom level of `writes` (its job in `jobs`, its range):
/// Records [`TRIANGLES`] (or [`TRIANGLES_F32_I16_NOTF`] for `R32G32B32_FLOAT` + `R16_UINT` +
/// no-transform 4-byte-aligned inputs) for each bottom level of `writes`.
fn write_copies(
    copies: &Copies,
    host_list: &HostList,
    tasks: &[Job],
    writes: &[(usize, Arc<Range>)],
) {
    host_list.used_pipeline("[layer: position copies]");
    cardzones::own(host_list, "layer: position copies for the builds");
    // SAFETY: an open list; both `triangles` and `triangles_fast` share `copies.triangles.root`.
    unsafe {
        host_list
            .list
            .SetComputeRootSignature(&copies.triangles.root)
    };
    let alignment = |number: u64| (number & !15, (number & 15) as u32);
    let mut current_fast: Option<bool> = None;
    let mut previous_views = None;
    for (k, span) in writes {
        let task = &tasks[*k];
        let geometries = task.geometries.len() as u32;
        let mut first = 0u32;
        for (index, geometry) in task.geometries.iter().enumerate() {
            let triangles = triangles_of(geometry);
            // SAFETY: triangle descriptions (`geometry` makes only those).
            let t = unsafe { geometry.Anonymous.Triangles };
            let index_size = match t.IndexFormat {
                DXGI_FORMAT_R16_UINT => 2,
                DXGI_FORMAT_R32_UINT => 4,
                _ => 0,
            };
            // (a view nothing reads, where a geometry has no such buffer: the vertices', or the
            // pool's)
            let any = if t.VertexBuffer.StartAddress != 0 {
                t.VertexBuffer.StartAddress
            } else {
                copies.gpu
            };
            let (vb, vbias) = alignment(any);
            let (ib, ibias) = alignment(if index_size != 0 && t.IndexBuffer != 0 {
                t.IndexBuffer
            } else {
                any
            });
            let (tf, tbias) = alignment(if t.Transform3x4 != 0 {
                t.Transform3x4
            } else {
                any
            });
            let use_fast = copies.triangles_fast.is_some()
                && t.VertexFormat.0 as u32 == 6
                && index_size == 2
                && t.Transform3x4 == 0
                && (vbias & 3) == 0
                && (t.VertexBuffer.StrideInBytes as u32 & 3) == 0;
            if current_fast != Some(use_fast) {
                let pipeline_state = if use_fast {
                    &copies.triangles_fast.as_ref().expect("checked").pso
                } else {
                    &copies.triangles.pso
                };
                // SAFETY: `triangles` and `triangles_fast` share `copies.triangles.root`.
                unsafe { host_list.list.SetPipelineState(pipeline_state) };
                current_fast = Some(use_fast);
            }
            let groups = triangles.div_ceil(128).clamp(1, MOST_GROUPS);
            let constants = [
                triangles,
                first,
                index as u32,
                geometries,
                t.VertexFormat.0 as u32,
                t.VertexBuffer.StrideInBytes as u32,
                t.VertexCount,
                vbias,
                index_size,
                ibias,
                u32::from(t.Transform3x4 != 0),
                tbias,
                groups * 128,
                0,
                0,
                0,
            ];
            let output = copies.gpu + span.at;
            let [bind_vb, bind_ib, bind_tf, bind_out] =
                changed_position_views(&mut previous_views, [vb, ib, tf, output]);
            // SAFETY: an open list; the inputs live while the list holds them (their copies, the
            // call's decode buffer), the pool as long as the process.
            unsafe {
                host_list.list.SetComputeRoot32BitConstants(
                    0,
                    constants.len() as u32,
                    constants.as_ptr().cast(),
                    0,
                );
                if bind_vb {
                    host_list.list.SetComputeRootShaderResourceView(1, vb);
                }
                if bind_ib {
                    host_list.list.SetComputeRootShaderResourceView(2, ib);
                }
                if bind_tf {
                    host_list.list.SetComputeRootShaderResourceView(3, tf);
                }
                if bind_out {
                    host_list.list.SetComputeRootUnorderedAccessView(4, output);
                }
                host_list.list.Dispatch(groups, 1, 1);
            }
            first += triangles;
        }
        host_list.hold(Box::new(span.clone()));
        POS[X_WRITTEN].fetch_add(1, Ordering::Relaxed);
        POS[X_TRIANGLES].fetch_add(u64::from(first), Ordering::Relaxed);
    }
}

fn changed_position_views(previous: &mut Option<[u64; 4]>, current: [u64; 4]) -> [bool; 4] {
    previous
        .replace(current)
        .map_or([true; 4], |old| array::from_fn(|i| old[i] != current[i]))
}

/// Counts (diagnostics) the instances of a top-level build (`described`, as the call read them)
/// whose bottom level has a copy, and those whose bottom level has a host structure without
/// one, by the instance pass's table of (title, host) pairs and the copies' offsets beside it;
/// and those that name no host structure at an address whose structure ended with its memory
/// ([`ENDED`]).
#[cfg(feature = "diagnostics")]
fn count_instances(described: &[[u32; 16]], table: &[u64], offsets: &[u32]) {
    let (mut with, mut without) = (0u64, 0u64);
    let mut unnamed: Vec<u64> = Vec::new();
    for item in described {
        let bottom = u64::from(item[14]) | u64::from(item[15]) << 32;
        if bottom == 0 {
            continue;
        }
        // (the table's title addresses are sorted, as the pass searches them)
        let (mut low, mut high) = (0, offsets.len());
        while low < high {
            let mid = (low + high) / 2;
            if table[2 * mid] < bottom {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if low < offsets.len() && table[2 * low] == bottom {
            if offsets[low] != NONE {
                with += 1;
            } else {
                without += 1;
            }
        } else {
            unnamed.push(bottom);
        }
    }
    POS[X_WITH].fetch_add(with, Ordering::Relaxed);
    POS[X_WITHOUT].fetch_add(without, Ordering::Relaxed);
    if !unnamed.is_empty() {
        let with_result = self::with(&ENDED, |e| {
            unnamed
                .iter()
                .filter(|this_unnamed| e.contains_key(this_unnamed))
                .count()
        });
        C[C_NAMED_ENDED].fetch_add(with_result as u64, Ordering::Relaxed);
    }
}

fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: ManuallyDrop::new(None),
            }),
        },
    }
}

fn uav_barrier_for(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: borrowed pointer; barrier does not release it (same as host::transition).
                pResource: unsafe { mem::transmute_copy(resource) },
            }),
        },
    }
}

const NARROW_RT_CAP: usize = 64;
const NARROW_RT_NAMED: usize = 0;
const NARROW_RT_GLOBAL: usize = 1;
static NARROW_RT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn narrow_rt_barriers_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    perf_flags::env_bool(
        &ON,
        "VELO_V2_NARROW_RT_BARRIERS",
        "per-resource UAV barriers between and after host ray-tracing builds (VH-08)",
    )
}

fn built_rt_resources(
    assembled: &(ID3D12Resource, Option<ID3D12Resource>),
    title_scratch_used: bool,
    layer_scratch: Option<&ID3D12Resource>,
) -> Option<[ID3D12Resource; 2]> {
    let scratch = if title_scratch_used {
        assembled.1.as_ref()
    } else {
        layer_scratch
    }?;
    Some([assembled.0.clone(), scratch.clone()])
}

fn unique_within_cap(keys: impl IntoIterator<Item = usize>, limit: usize) -> Option<Vec<usize>> {
    let mut visited = HashSet::new();
    let mut picked = Vec::new();
    for (index, lookup_key) in keys.into_iter().enumerate() {
        if visited.insert(lookup_key) {
            if picked.len() == limit {
                return None;
            }
            picked.push(index);
        }
    }
    (!picked.is_empty()).then_some(picked)
}

fn narrow_rt_uav_barriers(
    stored: Option<&[ID3D12Resource]>,
) -> Option<Vec<D3D12_RESOURCE_BARRIER>> {
    let picked = stored.and_then(|w| {
        unique_within_cap(w.iter().map(|item| item.as_raw() as usize), NARROW_RT_CAP)
    });
    let Some((picked, stored)) = picked.zip(stored) else {
        NARROW_RT[NARROW_RT_GLOBAL].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    NARROW_RT[NARROW_RT_NAMED].fetch_add(1, Ordering::Relaxed);
    #[cfg(test)]
    NARROW_RT_BATCHES.with(|b| {
        b.borrow_mut().push(
            picked
                .iter()
                .map(|&this_picked| stored[this_picked].as_raw() as usize)
                .collect(),
        )
    });
    Some(
        picked
            .into_iter()
            .map(|this_picked| uav_barrier_for(&stored[this_picked]))
            .collect(),
    )
}

#[cfg(test)]
thread_local! {
    static NARROW_RT_BATCHES: std::cell::RefCell<Vec<Vec<usize>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Checks whether an existing structure `(top, updatable, build_flags, geom_sig)` can legally be
/// updated in place with `PERFORM_UPDATE` (`flags` and `geom_sig`).
///
/// D3D12 and Vulkan (`VK_BUILD_ACCELERATION_STRUCTURE_MODE_UPDATE_KHR`, including
/// `VUID-vkCmdBuildAccelerationStructuresKHR-primitiveCount-03769`) require the non-update build
/// flags, level, geometry count/types/flags/formats/counts, transform presence, and primitive or
/// instance counts to match the original build.
#[inline]
fn update_compatible(
    existing: (bool, bool, u32, u64),
    top: bool,
    flag_bits: u32,
    geom_signature: u64,
) -> bool {
    existing.0 == top
        && existing.1
        && existing.2 == (flag_bits & !0x20)
        && existing.3 == geom_signature
}

/// The structure each of `jobs` updates in place, from map `m` before the call records them:
/// the one at an update's destination that takes it ([`update_compatible`]). `None` for a full
/// build, and for a job whose destination an earlier job of the call builds again (that one's
/// structure is not made yet).
fn standing_entry<'a, T>(
    b_tree_map: Option<&'a BTreeMap<u64, T>>,
    tasks: &[Job],
    index: usize,
    metadata: impl Fn(&T) -> (bool, bool, u32, u64),
) -> Option<&'a T> {
    let task = tasks.get(index)?;
    if task.flags & 0x20 == 0
        || tasks[..index]
            .iter()
            .any(|earlier| earlier.dest == task.dest)
    {
        return None;
    }
    let get_result = b_tree_map?.get(&task.dest)?;
    let signature = geom_signature(task.top, task.count, &task.geometries);
    update_compatible(metadata(get_result), task.top, task.flags, signature).then_some(get_result)
}

fn standing<'a>(
    b_tree_map: Option<&'a BTreeMap<u64, Structure>>,
    tasks: &[Job],
    index: usize,
) -> Option<&'a Structure> {
    standing_entry(b_tree_map, tasks, index, |s| {
        (s.top, s.updatable, s.build_flags, s.geom_sig)
    })
}

enum Refused<T> {
    Kept,
    Gone(Option<T>),
}

impl<T> Refused<T> {
    fn taken(self) -> Option<T> {
        match self {
            Refused::Kept => None,
            Refused::Gone(missing) => missing,
        }
    }
}

fn refused_entry<T>(
    b_tree_map: &mut BTreeMap<u64, T>,
    destination: u64,
    (top, flag_bits, geom_signature, may_keep): (bool, u32, u64, bool),
    metadata: impl Fn(&T) -> ((bool, bool, u32, u64), bool),
    take: impl FnOnce(&mut BTreeMap<u64, T>, u64) -> Option<T>,
) -> Refused<T> {
    let keeps_standing = may_keep
        && !top
        && flag_bits & 0x20 != 0
        && b_tree_map.get(&destination).is_some_and(|value| {
            let (existing, submitted) = metadata(value);
            submitted && update_compatible(existing, top, flag_bits, geom_signature)
        });
    if keeps_standing {
        Refused::Kept
    } else {
        Refused::Gone(take(b_tree_map, destination))
    }
}

fn structure_standing(structure: &Structure) -> ((bool, bool, u32, u64), bool) {
    (
        (
            structure.top,
            structure.updatable,
            structure.build_flags,
            structure.geom_sig,
        ),
        structure.submitted.load(Ordering::Acquire),
    )
}

fn refused_structure(b_tree_map: &mut BTreeMap<u64, Structure>, task: &Job) -> Refused<Structure> {
    let geom_sig = geom_signature(task.top, task.count, &task.geometries);
    refused_entry(
        b_tree_map,
        task.dest,
        (task.top, task.flags, geom_sig, !task.unplaced),
        structure_standing,
        gone,
    )
}

fn reusable_decoded_ibs_entry<T, V: Clone>(
    b_tree_map: Option<&BTreeMap<u64, T>>,
    tasks: &[Job],
    index: usize,
    metadata: impl Fn(&T) -> (bool, bool, u32, u64),
    is_submitted: impl Fn(&T) -> bool,
    decoded: impl Fn(&T) -> Option<V>,
) -> Option<V> {
    let task = tasks.get(index)?;
    if task.early_refused || task.top || task.decodes.is_empty() || task.flags & 0x20 == 0 {
        return None;
    }
    standing_entry(b_tree_map, tasks, index, &metadata)
        .filter(|item| {
            let (top, updatable, _, _) = metadata(item);
            !top && updatable && is_submitted(item)
        })
        .and_then(decoded)
}

fn reusable_decoded_ibs(
    b_tree_map: Option<&BTreeMap<u64, Structure>>,
    tasks: &[Job],
    index: usize,
) -> Option<Arc<CachedDecodedIbs>> {
    reusable_decoded_ibs_entry(
        b_tree_map,
        tasks,
        index,
        |s| (s.top, s.updatable, s.build_flags, s.geom_sig),
        |s| s.submitted.load(Ordering::Acquire),
        |s| s.decoded_ibs.clone(),
    )
}

/// Whether a build with `flags` writes its compacted size (D3D12 post-build information) into
/// a qword of the call's [`PostBuild`]: built with `ALLOW_COMPACTION`, and, for an update
/// (`standing`: whether the structure it updates may still be compacted), only while that
/// structure may be compacted, whose copy reads its newest size ([`Structure::compacted_size`]),
/// or where the title asks. A compacted structure the title updates every frame asks for
/// nothing: each size it wrote was a query and a copy on the card for no reader.
fn takes_size(flag_bits: u32, standing: Option<bool>, requested: bool) -> bool {
    flag_bits & ALLOW_COMPACTION != 0 && (standing.unwrap_or(true) || requested)
}

/// Assigns one post-build compacted-size slot per job that requested one so a later state
/// change on another job can never steal an existing job's slot.
fn plan_size_slots(needs_slot: &[bool]) -> (Vec<Option<u32>>, u32) {
    let mut slots = Vec::with_capacity(needs_slot.len());
    let mut following = 0u32;
    for &need in needs_slot {
        if need {
            slots.push(Some(following));
            following += 1;
        } else {
            slots.push(None);
        }
    }
    (slots, following)
}

/// Every block-backed full build (including failed updates promoted to full, spanned or
/// unspanned) must check the current title range. Valid in-place updates and slab builds keep
/// their existing semantics.
#[inline]
fn full_build_bounds_required(has_block: bool, updating: bool) -> bool {
    has_block && !updating
}

static LARGER_UNSPANNED: AtomicU64 = AtomicU64::new(0);

fn log_refused_larger(dest: u64, writes: u64, room: u64, update_asked: bool, unspanned: bool) {
    let refused = LARGER_UNSPANNED.fetch_add(1, Ordering::Relaxed) + 1;
    if refused <= 16 {
        tracing::warn!(
            at = format_args!("{dest:#x}"),
            writes,
            room,
            update_asked,
            unspanned,
            refused,
            "host ray tracing: a build larger than the range the title gave the structure; refused              (the first 16 are said)"
        );
    }
}

fn build_room(spanned: Option<u64>, title_range: Option<u64>) -> Option<u64> {
    match (spanned, title_range) {
        (Some(spanned), Some(span)) => Some(spanned.min(span)),
        (spanned, span) => spanned.or(span),
    }
}

/// Verifies `writes` bytes at `dest` fit within `build_room(spanned, title_range)` without
/// `u64` end overflow. Returns `Err(room)` when the build must be refused.
fn check_build_bounds(
    destination: u64,
    writes: u64,
    spanned: Option<u64>,
    title_range: Option<u64>,
) -> Result<(), u64> {
    let Some(space_left) = build_room(spanned, title_range) else {
        return Ok(());
    };
    if destination.checked_add(writes).is_none() || writes > space_left {
        Err(space_left)
    } else {
        Ok(())
    }
}

/// True when a block-backed full BLAS build overflows the title's valid range (`room > 0`, no
/// address wrap-around) and should be promoted to a host slab instead of refused in a loop.
/// TLAS builds, stale/missing title ranges (`title_range == Some(0)`), and wrapping destinations
/// remain strictly refused.
fn promote_oversized_blas_to_slab(
    top: bool,
    destination: u64,
    write_bytes: u64,
    spanned: Option<u64>,
    title_range: Option<u64>,
) -> bool {
    if top {
        return false;
    }
    let Some(valid_title_range) = title_range else {
        return false;
    };
    if valid_title_range == 0 || destination.checked_add(write_bytes).is_none() {
        return false;
    }
    check_build_bounds(destination, write_bytes, spanned, Some(valid_title_range)).is_err()
}

/// Binary-searches a sorted Phase B `Live::table` (`[title0, gpu0, title1, gpu1, ...]`)
/// to test whether any refused BLAS title address was present in that snapshot.
fn live_may_contain_any(entries: u32, table: &[u64], targets: &[u64]) -> bool {
    !targets.is_empty()
        && ((entries > 0 && table.is_empty()) || live_table_contains_any(table, targets))
}

fn should_pre_evict_refused(
    tasks: impl Iterator<Item = (u64, bool)> + Clone,
    pre_refused: &[bool],
    number: usize,
) -> bool {
    let Some((destination, is_top)) = tasks.clone().nth(number) else {
        return false;
    };
    let shared_with_live_job = tasks.clone().enumerate().any(|(index, (other_dest, _))| {
        index != number && other_dest == destination && !pre_refused[index]
    });
    let has_earlier_live_tlas = !is_top
        && tasks
            .take(number)
            .enumerate()
            .any(|(index, (_, other_top))| other_top && !pre_refused[index]);
    !shared_with_live_job && !has_earlier_live_tlas
}

fn strip_updates_of_regenerated_producers(
    update_producer: &[Option<usize>],
    regenerated_full_jobs: &HashSet<usize>,
    strip_jobs: &mut HashSet<usize>,
) {
    if regenerated_full_jobs.is_empty() {
        return;
    }
    for (index, producer) in update_producer.iter().enumerate() {
        if producer.is_some_and(|this_producer| regenerated_full_jobs.contains(&this_producer)) {
            strip_jobs.insert(index);
        }
    }
}

fn record_post_refusals(
    last_post_refusal: &mut BTreeMap<u64, usize>,
    posts: &[u64],
    job_index: usize,
) {
    for &post in posts {
        last_post_refusal
            .entry(post)
            .and_modify(|previous| *previous = (*previous).max(job_index))
            .or_insert(job_index);
    }
}

fn post_publication_allowed(
    last_post_refusal: &BTreeMap<u64, usize>,
    destination: u64,
    job_index: usize,
) -> bool {
    last_post_refusal
        .get(&destination)
        .is_none_or(|&rk| job_index > rk)
}

fn live_table_contains_any(live_table: &[u64], refused_blases: &[u64]) -> bool {
    let entries = live_table.len() / 2;
    if entries == 0 || refused_blases.is_empty() {
        return false;
    }
    refused_blases.iter().any(|&target| {
        let mut low = 0usize;
        let mut high = entries;
        while low < high {
            let mid = low + (high - low) / 2;
            let lookup_key = live_table[mid * 2];
            if lookup_key < target {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        low < entries && live_table[low * 2] == target
    })
}

/// Transitively adds any `PERFORM_UPDATE` job whose same-batch producer was stripped,
/// preventing an update descriptor from targeting an unbuilt source acceleration structure.
fn expand_stripped_dependents(update_producer: &[Option<usize>], strip_jobs: &mut HashSet<usize>) {
    loop {
        let mut added = false;
        for (index, &prod) in update_producer.iter().enumerate() {
            if let Some(this_prod) = prod
                && strip_jobs.contains(&this_prod)
                && strip_jobs.insert(index)
            {
                added = true;
            }
        }
        if !added {
            break;
        }
    }
}

/// Returns the destinations to evict from `MAP` when `stripped` jobs are removed: a destination
/// is evicted iff a stripped job `k` is still its final map owner in `last_map_owner`.
fn apply_stripped_map_ownership(
    stripped: &[usize],
    dest_of: impl Fn(usize) -> u64,
    last_map_owner: &mut HashMap<u64, Option<usize>>,
) -> Vec<u64> {
    let mut to_evict = Vec::new();
    for &item in stripped {
        let destination = dest_of(item);
        if last_map_owner.get(&destination) == Some(&Some(item)) {
            last_map_owner.insert(destination, None);
            to_evict.push(destination);
        }
    }
    to_evict
}

/// Filters dependent non-empty TLAS builds out of `(descs, build_memory, desc_stats, tops, top_job_indices)`
/// strictly by job index whenever a TLAS's actual Phase B `live` snapshot contained a refused BLAS.
/// Unrelated TLAS builds and surviving later jobs sharing a destination are preserved intact.
#[allow(clippy::too_many_arguments)]
fn strip_dependent_tlas_builds_by_index<D, M, S, T>(
    is_dependent_tlas: impl Fn(usize) -> bool,
    descriptors: &mut Vec<(D, usize)>,
    build_memory: &mut Vec<M>,
    descriptor_statistics: &mut Vec<S>,
    tops: &mut Vec<T>,
    top_job_indices: &mut Vec<usize>,
) -> Vec<usize> {
    let mut stripped = Vec::new();
    let mut stripped_set = HashSet::new();
    let mut kept_descriptors = Vec::with_capacity(descriptors.len());
    let mut kept_memory = Vec::with_capacity(build_memory.len());
    let mut kept_statistics = Vec::with_capacity(descriptor_statistics.len());
    for (((descriptor, k), memory), stat) in descriptors
        .drain(..)
        .zip(build_memory.drain(..))
        .zip(descriptor_statistics.drain(..))
    {
        if is_dependent_tlas(k) {
            stripped.push(k);
            stripped_set.insert(k);
        } else {
            kept_descriptors.push((descriptor, k));
            kept_memory.push(memory);
            kept_statistics.push(stat);
        }
    }
    *descriptors = kept_descriptors;
    *build_memory = kept_memory;
    *descriptor_statistics = kept_statistics;
    let mut kept_tops = Vec::with_capacity(tops.len());
    let mut kept_top_index = Vec::with_capacity(top_job_indices.len());
    for (top, index) in tops.drain(..).zip(top_job_indices.drain(..)) {
        if !stripped_set.contains(&index) {
            kept_tops.push(top);
            kept_top_index.push(index);
        }
    }
    *tops = kept_tops;
    *top_job_indices = kept_top_index;
    stripped
}

/// Stable signature of an RT structure's geometry/instance layout for validating in-place
/// `PERFORM_UPDATE` compatibility.
fn geom_signature(top: bool, total: u32, geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut default_hasher = DefaultHasher::new();
    top.hash(&mut default_hasher);
    total.hash(&mut default_hasher);
    if !top {
        geometries.len().hash(&mut default_hasher);
        for geometry in geometries {
            geometry.Type.0.hash(&mut default_hasher);
            geometry.Flags.0.hash(&mut default_hasher);
            if geometry.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
                // SAFETY: `d.Type` is `D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES`.
                let t = unsafe { geometry.Anonymous.Triangles };
                t.VertexFormat.0.hash(&mut default_hasher);
                t.VertexCount.hash(&mut default_hasher);
                t.IndexFormat.0.hash(&mut default_hasher);
                t.IndexCount.hash(&mut default_hasher);
                (t.Transform3x4 != 0).hash(&mut default_hasher);
            } else if geometry.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS {
                // SAFETY: `d.Type` is `D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS`.
                let a = unsafe { geometry.Anonymous.AABBs };
                a.AABBCount.hash(&mut default_hasher);
            }
        }
    }
    default_hasher.finish()
}

/// Deduplicated resources that need a UAV barrier ahead of
/// `CopyRaytracingAccelerationStructure` and its accompanying positions-pool
/// copy dispatch in [`copied`]: always `from`, `dest` when distinct from `from`
/// (ordering against prior reads/writes to a reused destination buffer on the
/// same list), and `pool` when the positions copy dispatch runs (RAW/WAR on
/// `ready.copies._pool`).
fn pre_copy_uav_targets<T: Copy + Eq>(
    origin: T,
    destination: T,
    pool: Option<T>,
) -> ([T; 3], usize) {
    let mut output = [origin; 3];
    let mut length = 1;
    if destination != origin {
        output[length] = destination;
        length += 1;
    }
    if let Some(this_pool) = pool
        && !output[..length].contains(&this_pool)
    {
        output[length] = this_pool;
        length += 1;
    }
    (output, length)
}

// ---- our passes ----

/// A compute pass of ours.
struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

impl Pass {
    fn bind(&self, host_list: &HostList) {
        // SAFETY: an open list; the objects live as long as the process.
        unsafe {
            host_list.list.SetComputeRootSignature(&self.root);
            host_list.list.SetPipelineState(&self.pso);
        }
    }
}

/// Root parameters: `constants` constants at b0, then root SRVs and UAVs from register 0 each.
struct RootShape {
    constants: u32,
    srvs: u32,
    uavs: u32,
}

const DECODE_ROOT: RootShape = RootShape {
    constants: 4,
    srvs: 1,
    uavs: 1,
};
/// [`INSTANCES`]: the copies' offsets beside the table (t2), the instance array (u2).
const INSTANCES_ROOT: RootShape = RootShape {
    constants: 4,
    srvs: 3,
    uavs: 3,
};
/// [`ptlas::INSTANCES_PTLAS`]: adds 2 root constants `(inert_lo, inert_hi)` for the stand-in BLAS.
const INSTANCES_PTLAS_ROOT: RootShape = RootShape {
    constants: ptlas::INSTANCES_PTLAS_CONSTANTS,
    srvs: 3,
    uavs: 3,
};
const TRIANGLES_ROOT: RootShape = RootShape {
    constants: 16,
    srvs: 3,
    uavs: 1,
};
const COPY_ROOT: RootShape = RootShape {
    constants: 4,
    srvs: 0,
    uavs: 1,
};

/// Compiles `source` for compute pipeline creation with `-O3` (`D3DCOMPILE_OPTIMIZATION_LEVEL3`).
fn compile_compute_blob(what: &str, source: &str) -> Option<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if compiled.is_err() {
        let text = errors.map(|error| {
            // SAFETY: the blob's own bytes.
            let from_raw_parts_result = unsafe {
                slice::from_raw_parts(error.GetBufferPointer().cast::<u8>(), error.GetBufferSize())
            };
            String::from_utf8_lossy(from_raw_parts_result).into_owned()
        });
        tracing::warn!(
            what,
            errors = text.unwrap_or_default(),
            "host ray tracing: a pass of ours does not compile"
        );
        return None;
    }
    code
}

/// One of our passes, `source` compiled for a root signature of `shape`.
fn pass(device: &ID3D12Device, contents: &str, source: &str, shape: &RootShape) -> Option<Pass> {
    let code = compile_compute_blob(contents, source)?;
    let mut parameters = vec![crate::host::root_param_constants(0, shape.constants)];
    parameters.extend(
        (0..shape.srvs)
            .map(|index| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, index)),
    );
    parameters.extend(
        (0..shape.uavs)
            .map(|index| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, index)),
    );
    let root = crate::host::root_signature_from_params(device, &parameters).ok()?;
    pass_with_blob(device, contents, &code, &root)
}

/// Compiles `source` against an existing `ID3D12RootSignature`.
fn pass_with_root(
    device: &ID3D12Device,
    contents: &str,
    source: &str,
    root: &ID3D12RootSignature,
) -> Option<Pass> {
    let code = compile_compute_blob(contents, source)?;
    pass_with_blob(device, contents, &code, root)
}

fn pass_with_blob(
    device: &ID3D12Device,
    what: &str,
    code: &ID3DBlob,
    root: &ID3D12RootSignature,
) -> Option<Pass> {
    // SAFETY: the blob's own bytes; the root signature outlives the call.
    let pipeline_state = unsafe {
        let raw_bytes =
            slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: mem::transmute_copy(root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: raw_bytes.as_ptr().cast(),
                BytecodeLength: raw_bytes.len(),
            },
            ..Default::default()
        })
    };
    match pipeline_state {
        Ok(pipeline_state) => Some(Pass {
            root: root.clone(),
            pso: pipeline_state,
        }),
        Err(e) => {
            tracing::warn!(what, error = %e, "host ray tracing: a pass of ours has no pipeline");
            None
        }
    }
}

/// The bytes [`DECODE`] writes for `triangles` triangles, on 256 bytes: 12 a pair.
fn decoded_indices(triangles: u32) -> u64 {
    (u64::from(triangles.div_ceil(2)) * 12).next_multiple_of(256)
}

/// The console's packed index buffer (DXGI format 53) as 16-bit
/// indices (R16_UINT, what the title's prebuilds are told; an index is one of the buffer's
/// 16-bit values), in triangle order, one pair of triangles a thread: the pair's six indices are
/// three whole dwords at 12 bytes a pair, so no two threads write one dword (a store to a
/// `RWByteAddressBuffer` is of dwords). The last pair of an odd count has a second triangle of
/// 0 0 0, past the build's index count. At `bias` bytes into t0: a 12-byte header (dword 0 bits
/// 16:0 the block records, dword 1 the triangle dwords), the 16-byte block records, a dword per
/// triangle (corners in bits 6:0, 13:7, 20:14, block in 31:21), then the 16-bit indices; a
/// block's base in indices is its record's dword 0 bit 14 << 16 | dword 1 bits 15:0. A triangle
/// past the triangle dwords is 0 0 0. `swap`: corners 0 and 2 change places (the geometry's
/// stride bit 15).
const DECODE: &str = r"
cbuffer C : register(b0) { uint triangles; uint swap; uint bias; uint limit; };
ByteAddressBuffer ib : register(t0);
RWByteAddressBuffer outb : register(u0);
uint u16at(uint o) {
    uint a = bias + o;
    uint w = ib.Load(a & ~3u);
    return (w >> ((a & 2u) * 8u)) & 0xFFFFu;
}
uint3 corners(uint t, uint first, uint words, uint blocks) {
    if (t >= triangles || t >= words) return uint3(0u, 0u, 0u);
    uint tri = ib.Load(bias + first + 4u * t);
    if (limit != 0u && (tri >> 21) >= blocks) return uint3(0u, 0u, 0u);
    uint2 rec = ib.Load2(bias + 12u + 16u * (tri >> 21));
    uint base = (((rec.x >> 14) & 1u) << 16) | (rec.y & 0xFFFFu);
    uint at = first + 4u * words;
    uint c0 = tri & 0x7Fu;
    uint c1 = (tri >> 7) & 0x7Fu;
    uint c2 = (tri >> 14) & 0x7Fu;
    if (swap != 0u) { uint c = c0; c0 = c2; c2 = c; }
    uint3 v = uint3(u16at(at + 2u * (base + c0)), u16at(at + 2u * (base + c1)), u16at(at + 2u * (base + c2)));
    if (limit != 0u && (v.x >= limit || v.y >= limit || v.z >= limit)) return uint3(0u, 0u, 0u);
    return v;
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint p = id.x;
    if (2u * p >= triangles) return;
    uint blocks = ib.Load(bias) & 0x1FFFFu;
    uint words = ib.Load(bias + 4u);
    uint first = 12u + 16u * blocks;
    uint3 a = corners(2u * p, first, words, blocks);
    uint3 b = corners(2u * p + 1u, first, words, blocks);
    outb.Store3(12u * p, uint3(a.x | (a.y << 16), a.z | (b.x << 16), b.y | (b.z << 16)));
}
";

/// `VELO_RT_SANITIZE=1` (off by default): [`DECODE`] emits a
/// degenerate triangle for an out-of-range block or vertex index, and [`POSITIONS`] emits
/// a quiet NaN (inactive triangle) for NaN, infinite, or >1e10 coordinates.
fn rt_sanitize() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        env::var("VELO_RT_SANITIZE").is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true"))
    })
}

fn decode_limit(task: &Job, number: usize) -> u32 {
    if !rt_sanitize() {
        return 0;
    }
    // SAFETY: a triangles geometry (a decode is made for those alone).
    let total = unsafe { task.geometries[number].Anonymous.Triangles.VertexCount };
    if total == 0 { u32::MAX } else { total }
}

/// Bytes of vertex format 16's header before the vertex buffer ([`POSITIONS`]).
const HEADER: u64 = 32;

/// [`POSITIONS`] on the CPU, for the report: one vertex (dwords `d0`, `d1`) with its geometry's
/// header (8 dwords).
#[cfg(feature = "diagnostics")]
fn quantised(header: &[u32; 8], d0: u32, d1: u32) -> [f64; 3] {
    let q = [d0 >> 8, ((d1 & 0xFFFF) << 8) | (d0 & 0xFF), d1 >> 16];
    let from_fn_result: [f32; 3] =
        array::from_fn(|i| q[i] as f32 * f32::from_bits(header[4 + i]) + f32::from_bits(header[i]));
    let map_result = from_fn_result.map(f64::from);
    match header[3] {
        0 => [map_result[2], map_result[1], map_result[0]],
        1 => [map_result[1], map_result[2], map_result[0]],
        _ => map_result,
    }
}

/// The console's vertex format 16, a quantised position of 8 bytes, as the console's builder
/// decodes it (`LeafRehydration` block 404), written as R32G32B32_FLOAT
/// for every vertex of a geometry, one vertex a thread. [`HEADER`] bytes before the vertex
/// buffer (at `bias` bytes into t0): the offset (3 floats) and a mode dword, then the scale (3
/// floats) at -16. A vertex is two dwords d0, d1 at the stride's step: a = d0 bits 31:8, b = d1
/// bits 15:0 << 8 | d0 bits 7:0, c = d1 bits 31:16, as unsigned integers;
/// p = (a, b, c) * scale + offset per component. The mode orders p's components as x, y, z:
/// 0 (p2, p1, p0), 1 (p1, p2, p0), any other (p0, p1, p2).
const POSITIONS: &str = r"
cbuffer C : register(b0) { uint vertices; uint stride; uint bias; uint sanitize; };
ByteAddressBuffer vb : register(t0);
RWByteAddressBuffer outb : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint v = id.x;
    if (v >= vertices) return;
    uint4 head = vb.Load4(bias);
    float3 offset = asfloat(head.xyz);
    float3 scale = asfloat(vb.Load3(bias + 16u));
    uint2 d = vb.Load2(bias + 32u + stride * v);
    float3 q = float3(float(d.x >> 8), float(((d.y & 0xFFFFu) << 8) | (d.x & 0xFFu)), float(d.y >> 16));
    float3 p = q * scale + offset;
    float3 o = head.w == 0u ? p.zyx : (head.w == 1u ? p.yzx : p);
    uint3 u = asuint(o);
    uint3 m = u & 0x7FFFFFFFu;
    if (sanitize != 0u && (m.x > 0x501502F9u || m.y > 0x501502F9u || m.z > 0x501502F9u)) {
        u = uint3(0x7FC00000u, 0x7FC00000u, 0x7FC00000u);
    }
    outb.Store3(12u * v, u);
}
";

/// The title's instance descriptions (64 bytes, the bottom level's title address at +56) with
/// that address replaced by its host structure's, found in the table of (title, host) pairs
/// sorted by title address, and with the flags byte (+55) cut to the four D3D12 instance flags
/// (the title's `rt_instance_flags_to_d3d12` can set 0xC0 there, which is no D3D12 flag). An instance whose structure is not there gets mask 0 and no
/// structure (it stays in its place, so instance indices do not move), and is counted.
///
/// Beside the table, a dword an entry (t2), the pool
/// offset of the entry's copy or [`NONE`]; instance i's goes to dword i of the instance array
/// (u2), [`NONE`] for an instance that names no bottom level or one with no host structure.
const INSTANCES: &str = r"
cbuffer C : register(b0) { uint count; uint entries; uint bias; uint unused; };
ByteAddressBuffer src : register(t0);
ByteAddressBuffer table : register(t1);
RWByteAddressBuffer outb : register(u0);
RWByteAddressBuffer misses : register(u1);
ByteAddressBuffer copies : register(t2);
RWByteAddressBuffer arrayb : register(u2);
bool before(uint2 a, uint2 b) { return a.y < b.y || (a.y == b.y && a.x < b.x); }
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    if (i >= count) return;
    uint at = bias + 64u * i;
    uint4 d0 = src.Load4(at);
    uint4 d1 = src.Load4(at + 16u);
    uint4 d2 = src.Load4(at + 32u);
    uint4 d3 = src.Load4(at + 48u);
    // Of the flags byte only the four D3D12 instance flags: the title's can hold 0xC0.
    d3.y &= 0x0FFFFFFFu;
    uint2 blas = d3.zw;
    uint copy = 4294967295u;
    if (blas.x != 0u || blas.y != 0u) {
        uint lo = 0u;
        uint hi = entries;
        while (lo < hi) {
            uint mid = (lo + hi) / 2u;
            if (before(table.Load2(16u * mid), blas)) lo = mid + 1u; else hi = mid;
        }
        bool found = false;
        uint2 found_gpu = uint2(0u, 0u);
        if (lo < entries) {
            uint4 entry = table.Load4(16u * lo);
            found = entry.x == blas.x && entry.y == blas.y;
            found_gpu = entry.zw;
        }
        if (found) {
            d3.zw = found_gpu;
            copy = copies.Load(4u * lo);
        } else {
            d3.x &= 0x00FFFFFFu;
            d3.zw = uint2(0u, 0u);
            uint was;
            misses.InterlockedAdd(0, 1u, was);
        }
    }
    outb.Store4(64u * i, d0);
    outb.Store4(64u * i + 16u, d1);
    outb.Store4(64u * i + 32u, d2);
    outb.Store4(64u * i + 48u, d3);
    arrayb.Store(4u * i, copy);
}
";

/// A bottom level's copy of its triangles' positions ([`Range`]), one geometry a dispatch,
/// from the inputs its build reads: vertices at `vbias` bytes into t0 (stride, count, the DXGI
/// format the build takes: the decoded format 16 is R32G32B32_FLOAT), indices at `ibias` into
/// t1 (2 or 4 bytes; 0: none, the vertices in threes), the Transform3x4 at `tbias` into t2
/// (when `transform`), into u0 from the range's start. A vertex is decoded as D3D12 reads it:
/// UNORM n / (2^b - 1), SNORM max(n / (2^(b-1) - 1), -1), a two-component format's z 0, a
/// fourth component not read. An index past the vertices reads the last vertex (a root view
/// has no bounds). Thread 0 writes the geometry's dword of the header (and the first
/// geometry's the count, the last's the total); the threads step by `threads`.
const TRIANGLES: &str = r"
cbuffer C : register(b0) {
    uint triangles; uint first; uint geometry; uint geometries;
    uint format; uint stride; uint vertices; uint vbias;
    uint index_size; uint ibias; uint transform; uint tbias;
    uint threads; uint unused0; uint unused1; uint unused2;
};
ByteAddressBuffer vb : register(t0);
ByteAddressBuffer ib : register(t1);
ByteAddressBuffer tf : register(t2);
RWByteAddressBuffer outb : register(u0);
uint3 bytes3(uint a) {
    uint rem = a & 3u;
    if (rem <= 1u) {
        uint w = vb.Load(a & ~3u) >> (rem * 8u);
        return uint3(w & 0xFFu, (w >> 8u) & 0xFFu, (w >> 16u) & 0xFFu);
    }
    uint2 w = vb.Load2(a & ~3u);
    if (rem == 2u) {
        return uint3((w.x >> 16u) & 0xFFu, w.x >> 24u, w.y & 0xFFu);
    }
    return uint3(w.x >> 24u, w.y & 0xFFu, (w.y >> 8u) & 0xFFu);
}
uint2 bytes2(uint a) {
    uint rem = a & 3u;
    if (rem <= 2u) {
        uint w = vb.Load(a & ~3u) >> (rem * 8u);
        return uint2(w & 0xFFu, (w >> 8u) & 0xFFu);
    }
    uint2 w = vb.Load2(a & ~3u);
    return uint2(w.x >> 24u, w.y & 0xFFu);
}
uint3 halves3(uint a) {
    uint2 w = vb.Load2(a & ~3u);
    return (a & 2u) == 0u
        ? uint3(w.x & 0xFFFFu, w.x >> 16u, w.y & 0xFFFFu)
        : uint3(w.x >> 16u, w.y & 0xFFFFu, w.y >> 16u);
}
uint2 halves2(uint a) {
    if ((a & 2u) == 0u) {
        uint w = vb.Load(a & ~3u);
        return uint2(w & 0xFFFFu, w >> 16u);
    }
    uint2 w = vb.Load2(a & ~3u);
    return uint2(w.x >> 16u, w.y & 0xFFFFu);
}
float3 unorm16_3(uint3 h) { return float3(h) / 65535.0; }
float2 unorm16_2(uint2 h) { return float2(h) / 65535.0; }
float3 snorm16_3(uint3 h) { return max(float3(asint(h << 16u) >> 16) / 32767.0, -1.0); }
float2 snorm16_2(uint2 h) { return max(float2(asint(h << 16u) >> 16) / 32767.0, -1.0); }
float3 unorm8_3(uint3 b) { return float3(b) / 255.0; }
float2 unorm8_2(uint2 b) { return float2(b) / 255.0; }
float3 snorm8_3(uint3 b) { return max(float3(asint(b << 24u) >> 24) / 127.0, -1.0); }
float2 snorm8_2(uint2 b) { return max(float2(asint(b << 24u) >> 24) / 127.0, -1.0); }
float3 vertex(uint v) {
    if (vertices == 0u) return float3(0.0, 0.0, 0.0);
    uint a = vbias + stride * min(v, vertices - 1u);
    switch (format) {
        case 6u:  return asfloat(vb.Load3(a));
        case 10u: return f16tof32(halves3(a));
        case 34u: return float3(f16tof32(halves2(a)), 0.0);
        case 13u: return snorm16_3(halves3(a));
        case 37u: return float3(snorm16_2(halves2(a)), 0.0);
        case 11u: return unorm16_3(halves3(a));
        case 35u: return float3(unorm16_2(halves2(a)), 0.0);
        case 24u: {
            uint w = vb.Load(a);
            return float3(float(w & 0x3FFu), float((w >> 10) & 0x3FFu), float((w >> 20) & 0x3FFu)) / 1023.0;
        }
        case 28u: return unorm8_3(bytes3(a));
        case 31u: return snorm8_3(bytes3(a));
        case 49u: return float3(unorm8_2(bytes2(a)), 0.0);
        case 51u: return float3(snorm8_2(bytes2(a)), 0.0);
        default:  return float3(0.0, 0.0, 0.0);
    }
}
uint3 indices_of(uint t) {
    if (index_size == 0u) return uint3(3u * t, 3u * t + 1u, 3u * t + 2u);
    if (index_size == 2u) {
        uint a = ibias + 6u * t;
        uint2 w = ib.Load2(a & ~3u);
        return (a & 2u) == 0u
            ? uint3(w.x & 0xFFFFu, w.x >> 16u, w.y & 0xFFFFu)
            : uint3(w.x >> 16u, w.y & 0xFFFFu, w.y >> 16u);
    }
    return ib.Load3(ibias + 12u * t);
}
float3 placed(float3 p, float4 r0, float4 r1, float4 r2) {
    return float3(dot(r0.xyz, p) + r0.w, dot(r1.xyz, p) + r1.w, dot(r2.xyz, p) + r2.w);
}
groupshared uint gs[128u * 9u];
[numthreads(128, 1, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u) {
        if (geometry == 0u) outb.Store(0u, geometries);
        outb.Store(4u + 4u * geometry, first);
        if (geometry + 1u == geometries) outb.Store(8u + 4u * geometry, first + triangles);
    }
    uint area = 4u * (geometries + 2u);
    float4 r0 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r1 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r2 = float4(0.0, 0.0, 0.0, 0.0);
    if (transform != 0u && gid.x * 128u < triangles) {
        r0 = asfloat(tf.Load4(tbias));
        r1 = asfloat(tf.Load4(tbias + 16u));
        r2 = asfloat(tf.Load4(tbias + 32u));
    }
    for (uint base_t = gid.x * 128u; base_t < triangles; base_t += threads) {
        uint t = base_t + gtid.x;
        if (t < triangles) {
            uint3 idx = indices_of(t);
            float3 p0 = vertex(idx.x);
            float3 p1 = vertex(idx.y);
            float3 p2 = vertex(idx.z);
            if (transform != 0u) {
                p0 = placed(p0, r0, r1, r2);
                p1 = placed(p1, r0, r1, r2);
                p2 = placed(p2, r0, r1, r2);
            }
            uint dst = gtid.x * 9u;
            uint3 u0 = asuint(p0);
            uint3 u1 = asuint(p1);
            uint3 u2 = asuint(p2);
            gs[dst + 0u] = u0.x; gs[dst + 1u] = u0.y; gs[dst + 2u] = u0.z;
            gs[dst + 3u] = u1.x; gs[dst + 4u] = u1.y; gs[dst + 5u] = u1.z;
            gs[dst + 6u] = u2.x; gs[dst + 7u] = u2.y; gs[dst + 8u] = u2.z;
        }
        GroupMemoryBarrierWithGroupSync();
        uint n = min(128u, triangles - base_t);
        uint dwords = n * 9u;
        uint quads = dwords >> 2u;
        uint base_byte = area + 36u * (first + base_t);
        for (uint q = gtid.x; q < quads; q += 128u) {
            uint o = q * 4u;
            outb.Store4(base_byte + o * 4u, uint4(gs[o], gs[o + 1u], gs[o + 2u], gs[o + 3u]));
        }
        uint rem = dwords & 3u;
        if (gtid.x < rem) {
            uint o = quads * 4u + gtid.x;
            outb.Store(base_byte + o * 4u, gs[o]);
        }
        if (base_t + threads < triangles) {
            GroupMemoryBarrierWithGroupSync();
        }
    }
}
";

/// Coalesced fast path for [`TRIANGLES`] when `format == 6` (`R32G32B32_FLOAT`),
/// `index_size == 2` (`R16_UINT`), `transform == 0`, `(vbias & 3) == 0`, and `(stride & 3) == 0`.
/// Gathers 9 dwords per triangle into threadgroup shared memory (`gs`), synchronizes uniformly,
/// then writes 16-byte `Store4` transactions per threadgroup (plus at most 3 trailing dwords).
const TRIANGLES_F32_I16_NOTF: &str = r"
cbuffer C : register(b0) {
    uint triangles; uint first; uint geometry; uint geometries;
    uint format; uint stride; uint vertices; uint vbias;
    uint index_size; uint ibias; uint transform; uint tbias;
    uint threads; uint unused0; uint unused1; uint unused2;
};
ByteAddressBuffer vb : register(t0);
ByteAddressBuffer ib : register(t1);
ByteAddressBuffer tf : register(t2);
RWByteAddressBuffer outb : register(u0);
groupshared uint gs[128u * 9u];
[numthreads(128, 1, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u) {
        if (geometry == 0u) outb.Store(0u, geometries);
        outb.Store(4u + 4u * geometry, first);
        if (geometry + 1u == geometries) outb.Store(8u + 4u * geometry, first + triangles);
    }
    uint area = 4u * (geometries + 2u);
    for (uint base_t = gid.x * 128u; base_t < triangles; base_t += threads) {
        uint t = base_t + gtid.x;
        if (t < triangles) {
            uint a = ibias + 6u * t;
            uint2 w = ib.Load2(a & ~3u);
            uint3 idx = (a & 2u) == 0u
                ? uint3(w.x & 0xFFFFu, w.x >> 16u, w.y & 0xFFFFu)
                : uint3(w.x >> 16u, w.y & 0xFFFFu, w.y >> 16u);
            uint3 p0 = uint3(0u, 0u, 0u);
            uint3 p1 = uint3(0u, 0u, 0u);
            uint3 p2 = uint3(0u, 0u, 0u);
            if (vertices != 0u) {
                uint maxv = vertices - 1u;
                p0 = vb.Load3(vbias + stride * min(idx.x, maxv));
                p1 = vb.Load3(vbias + stride * min(idx.y, maxv));
                p2 = vb.Load3(vbias + stride * min(idx.z, maxv));
            }
            uint dst = gtid.x * 9u;
            gs[dst + 0u] = p0.x; gs[dst + 1u] = p0.y; gs[dst + 2u] = p0.z;
            gs[dst + 3u] = p1.x; gs[dst + 4u] = p1.y; gs[dst + 5u] = p1.z;
            gs[dst + 6u] = p2.x; gs[dst + 7u] = p2.y; gs[dst + 8u] = p2.z;
        }
        GroupMemoryBarrierWithGroupSync();
        uint n = min(128u, triangles - base_t);
        uint dwords = n * 9u;
        uint quads = dwords >> 2u;
        uint base_byte = area + 36u * (first + base_t);
        for (uint q = gtid.x; q < quads; q += 128u) {
            uint o = q * 4u;
            outb.Store4(base_byte + o * 4u, uint4(gs[o], gs[o + 1u], gs[o + 2u], gs[o + 3u]));
        }
        uint rem = dwords & 3u;
        if (gtid.x < rem) {
            uint o = quads * 4u + gtid.x;
            outb.Store(base_byte + o * 4u, gs[o]);
        }
        if (base_t + threads < triangles) {
            GroupMemoryBarrierWithGroupSync();
        }
    }
}
";

/// A range of the pool copied to another: `quads` 16-byte units from byte `source` to byte
/// `dest` of u0, the threads stepping by `threads`.
const COPY: &str = r"
cbuffer C : register(b0) { uint source; uint dest; uint quads; uint threads; };
RWByteAddressBuffer pool : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    for (uint q = id.x; q < quads; q += threads) {
        pool.Store4(dest + 16u * q, pool.Load4(source + 16u * q));
    }
}
";

// ---- what the report says of the structures the committed hits' samples name ----

/// A bottom level's geometry as the host built it.
#[cfg(feature = "diagnostics")]
#[derive(Clone)]
struct Geometry {
    vertex_format: u32,
    stride: u64,
    vertices: u32,
    /// The host's (a packed buffer: R16 after the decode).
    index_format: u32,
    indices: u32,
    transform: bool,
    /// From the title's packed format 53, decoded.
    packed: bool,
    /// From the title's quantised vertex format 16, decoded.
    quantised: bool,
    opaque: bool,
    source: Source,
}

/// Where a geometry's triangles are in title memory, as its build named them: what the report
/// needs to read one triangle again.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Source {
    vertices_at: u64,
    indices_at: u64,
    /// 0: none.
    transform_at: u64,
    /// The low 15 bits, as the build masks it (bit 15 is `swap`).
    stride: u64,
    vertex_format: u32,
    /// The title's: 0 none, 57 R16, 42 R32, 53 packed.
    index_format: u32,
    /// Packed indices: corners 0 and 2 change places.
    swap: bool,
    vertices: u32,
    indices: u32,
}

/// How a bottom level's host structure was last made, and its geometries.
#[cfg(feature = "diagnostics")]
struct Made {
    how: String,
    geometries: Vec<Geometry>,
}

#[cfg(feature = "diagnostics")]
static MADE: Mutex<Option<HashMap<u64, Made>>> = Mutex::new(None);
/// Title addresses whose structure ended with its memory ([`released`]) and where none was
/// made since ([`put`]): an instance that names one ([`count_instances`]) is the title naming a
/// prebuilt structure after its resource's memory was taken back.
#[cfg(feature = "diagnostics")]
static ENDED: Mutex<Option<HashMap<u64, ()>>> = Mutex::new(None);
/// Top levels by title address: the instance descriptions as each of their last
/// [`KEPT_BUILDS`] builds read them, the last first. A top level is built every frame from
/// another instance list, so a sample's instance is looked for by its ID among these. The
/// samples are the first lanes after the report before cleared them, so their build is a
/// whole report interval back: about 65 frames in one run (a report every 5 s at 13 frames a
/// second), one build of a top level a frame.
#[cfg(feature = "diagnostics")]
static TOPS: Mutex<Option<HashMap<u64, VecDeque<Arc<Vec<[u32; 16]>>>>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
const KEPT_BUILDS: usize = 192;
/// The top level last bound to each (program, structure view).
#[cfg(feature = "diagnostics")]
static BOUND_TOPS: Mutex<Option<HashMap<(usize, u32), u64>>> = Mutex::new(None);

/// Opaque bits of rehydrated leaves, by [`leaf_flags`]:
/// structures read, their leaves, leaves whose opaque bit is set, leaves opaque whose geometry
/// is not, leaves not opaque whose geometry is, leaves naming a geometry past the call's,
/// structures not readable, structures whose leaf arrays lie in a buffer the card owns.
#[cfg(feature = "diagnostics")]
const L_STRUCTURES: usize = 0;
#[cfg(feature = "diagnostics")]
const L_LEAVES: usize = 1;
#[cfg(feature = "diagnostics")]
const L_OPAQUE: usize = 2;
#[cfg(feature = "diagnostics")]
const L_LEAF_ONLY: usize = 3;
#[cfg(feature = "diagnostics")]
const L_GEOMETRY_ONLY: usize = 4;
#[cfg(feature = "diagnostics")]
const L_NO_GEOMETRY: usize = 5;
#[cfg(feature = "diagnostics")]
const L_UNREADABLE: usize = 6;
#[cfg(feature = "diagnostics")]
const L_TAKEN: usize = 7;
/// [`L_STRUCTURES`].. since the last report (the report takes them) and since the start.
#[cfg(feature = "diagnostics")]
static LEAVES: [[AtomicU64; 8]; 2] = [const { [const { AtomicU64::new(0) }; 8] }; 2];
/// One line for each of the first [`MISMATCHED_KEPT`] structures with a leaf whose opaque bit
/// differs from its geometry's flag, and how many of them the report has said.
#[cfg(feature = "diagnostics")]
static MISMATCHED: Mutex<(Vec<String>, usize)> = Mutex::new((Vec::new(), 0));
#[cfg(feature = "diagnostics")]
const MISMATCHED_KEPT: usize = 8;
/// A leaf count above this is taken as a header misread.
#[cfg(feature = "diagnostics")]
const MOST_LEAVES: u32 = 1 << 22;

/// Counts the opaque bits of the leaves of the dehydrated source of the rehydrate description
/// at `desc` (the `i`th of its call; `cpu` the call's array of header CPU addresses, or 0)
/// against `job`'s geometries' flags as the host build takes them (`D3D12_RAYTRACING_GEOMETRY_
/// FLAG_OPAQUE`, [`geometry`]). The console's `LeafRehydration` stores each leaf's flags byte
/// as its node's flags, and its bit 0 is the node's opaque bit.
/// Where the DLL's Rehydrate takes them: the header at
/// `cpu[i]`, else at the source (desc +0x20); its +0xC the leaf count, its +0x34 the offset of
/// the leaf arrays from the source. Leaves in groups of 2048: group g's arrays at source +
/// [+0x34] + g * 0x20000, for n leaves: the geometry index (24 bits) of leaf l at 3l, its
/// flags byte at 3n + l. Read with [`peek`]'s reader: the report's reads, not the layer's.
#[cfg(feature = "diagnostics")]
fn leaf_flags(task: &Job, descriptor: u64, cpu: u64, number: u64) {
    let add = |this_number: usize, inner_number: u64| {
        for leave in &LEAVES {
            leave[this_number].fetch_add(inner_number, Ordering::Relaxed);
        }
    };
    let claimed = |location: u64, length: usize| regions::touches_taken(location as usize, length);
    let geometry_opaque: Vec<bool> = task
        .geometries
        .iter()
        .map(|this_geometry| this_geometry.Flags.0 & 1 != 0)
        .collect();
    let source = peek::<u64>(descriptor + 0x20).unwrap_or(0);
    let header = if cpu != 0 {
        peek::<u64>(cpu + 8 * number).unwrap_or(0)
    } else {
        source
    };
    if header != 0 && claimed(header, 0x38) {
        add(L_TAKEN, 1);
        return;
    }
    let Some(h) = peek::<[u32; 14]>(header) else {
        add(L_UNREADABLE, 1);
        return;
    };
    let (leaves, base) = (h[3], h[13]);
    if source == 0 || leaves > MOST_LEAVES {
        add(L_UNREADABLE, 1);
        return;
    }
    let mut raw_bytes = Vec::new();
    let (mut opaque, mut leaf_only, mut geometry_only, mut none) = (0u64, 0u64, 0u64, 0u64);
    for index in 0..leaves.div_ceil(2048) {
        let n = (leaves - index * 2048).min(2048) as usize;
        let location = source + u64::from(base) + u64::from(index) * 0x20000;
        if claimed(location, 4 * n) {
            add(L_TAKEN, 1);
            return;
        }
        raw_bytes.resize(4 * n, 0);
        if !crate::host::read_title(location as *const u8, &mut raw_bytes) {
            add(L_UNREADABLE, 1);
            return;
        }
        for this_index in 0..n {
            let geometry = u32::from_le_bytes([
                raw_bytes[3 * this_index],
                raw_bytes[3 * this_index + 1],
                raw_bytes[3 * this_index + 2],
                0,
            ]);
            let leaf = raw_bytes[3 * n + this_index] & 1 != 0;
            opaque += u64::from(leaf);
            match geometry_opaque.get(geometry as usize) {
                None => none += 1,
                Some(&g) if g != leaf => {
                    if leaf {
                        leaf_only += 1;
                    } else {
                        geometry_only += 1;
                    }
                }
                Some(_) => {}
            }
        }
    }
    add(L_STRUCTURES, 1);
    add(L_LEAVES, u64::from(leaves));
    add(L_OPAQUE, opaque);
    add(L_LEAF_ONLY, leaf_only);
    add(L_GEOMETRY_ONLY, geometry_only);
    add(L_NO_GEOMETRY, none);
    if leaf_only + geometry_only > 0 {
        let mut mismatched = MISMATCHED.lock().unwrap_or_else(|error| error.into_inner());
        if mismatched.0.len() < MISMATCHED_KEPT {
            mismatched.0.push(format!(
                "    structure {:#x}: {} geometries ({} opaque), {leaves} leaves ({opaque} opaque), {} differ from their \
                 geometry's flag: {leaf_only} leaf opaque and geometry not, {geometry_only} geometry opaque and leaf \
                 not; {none} name no geometry",
                task.dest,
                geometry_opaque.len(),
                geometry_opaque.iter().filter(|&&this_geometry_opaque| this_geometry_opaque).count(),
                leaf_only + geometry_only,
            ));
        }
    }
}

/// `f` on one of the maps above (taken after [`map`]'s lock where both are held).
#[cfg(feature = "diagnostics")]
fn with<K, V, R>(
    hash_map: &Mutex<Option<HashMap<K, V>>>,
    callback: impl FnOnce(&mut HashMap<K, V>) -> R,
) -> R {
    callback(
        hash_map
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_or_insert_with(HashMap::new),
    )
}

/// The samples of the committed hits of site `n` (ordinal, a site with a candidate body; `k`
/// its view's place in program `program`, `label` its name in the report) as report lines,
/// from the counts buffer's mapping `counts` (whose sample count it clears). Under each hit:
/// the instance it names, found by its ID among the kept top-level builds ([`find`]), and its
/// triangle checked against title memory ([`check`]); then what the layer knows of each
/// instance found.
#[cfg(feature = "diagnostics")]
fn samples(
    counts: *mut u32,
    program: usize,
    digest: u64,
    number: usize,
    this_number: usize,
    label: &str,
) -> Vec<String> {
    use velo_shader::emit::sites::{
        SAMPLE_DWORDS, SAMPLE_SITES, SAMPLES_AT, SAMPLES_KEPT, SITE_SAMPLES,
    };
    if number as u32 >= SAMPLE_SITES {
        return Vec::new();
    }
    let area = (SAMPLES_AT + number as u32 * SITE_SAMPLES) as usize;
    // SAFETY: the mapping holds COUNT_DWORDS dwords, the site's area among them.
    let dword = |inner_number: usize| unsafe { counts.add(inner_number).read_volatile() };
    let callback = |w: u32| f32::from_bits(w);
    let bound = with(&BOUND_TOPS, |m| {
        m.get(&(program, this_number as u32)).copied()
    });
    let mut lines = Vec::new();
    // The instances found, with the geometry the sample names.
    let mut named: Vec<(Found, u32)> = Vec::new();
    let first = area + 1;
    let visited = dword(area);
    let records = visited.min(SAMPLES_KEPT) as usize;
    if visited > 0 {
        lines.push(format!(
            "    {digest:016x} {label}, committed hit: {visited} lanes, the first {records}:"
        ));
    }
    for this_index in 0..records {
        let w: Vec<u32> = (0..SAMPLE_DWORDS as usize)
            .map(|item| dword(first + this_index * SAMPLE_DWORDS as usize + item))
            .collect();
        lines.push(format!(
            "      origin ({}, {}, {}) direction ({}, {}, {}) t min {} t max {}; query: t {} instance index {} ID {} \
             geometry {} primitive {} {} face",
            callback(w[0]),
            callback(w[1]),
            callback(w[2]),
            callback(w[3]),
            callback(w[4]),
            callback(w[5]),
            callback(w[6]),
            callback(w[7]),
            callback(w[8]),
            w[9],
            w[10],
            w[11],
            w[12],
            if w[13] != 0 { "front" } else { "back" }
        ));
        let (index, identifier, geometry) = (w[9], w[10], w[11]);
        let Some(located) = find(bound, index, identifier) else {
            lines.push(format!("        instance index {index} ID {identifier}: no kept build of a top level has that ID at that index"));
            continue;
        };
        lines.push(format!(
            "        instance index {index} ID {identifier}: {}; {}",
            located.at(),
            check(&located, &w)
        ));
        if !named.iter().any(|(n, g)| {
            n.top == located.top && n.back == located.back && n.index == index && *g == geometry
        }) {
            named.push((located, geometry));
        }
    }
    // (a count of 0 again: the next lanes are kept)
    // SAFETY: as above.
    unsafe { counts.add(area).write_volatile(0) };
    if named.is_empty() {
        return lines;
    }
    lines.push(match bound {
        Some(top) => format!("      top level last bound to this view: {top:#x}"),
        None => "      (no top level bound to this site's view is known)".to_owned(),
    });
    for (located, geometry) in named {
        let d = located.d;
        let bottom = u64::from(d[14]) | u64::from(d[15]) << 32;
        let table_rows: Vec<String> = (0..3)
            .map(|this_index| {
                format!(
                    "({}, {}, {}, {})",
                    callback(d[4 * this_index]),
                    callback(d[4 * this_index + 1]),
                    callback(d[4 * this_index + 2]),
                    callback(d[4 * this_index + 3])
                )
            })
            .collect();
        lines.push(format!(
            "      instance {} ({}): transform {}; ID {} mask {:#x} contribution {} flags {:#x}; bottom level {bottom:#x}",
            located.index,
            located.at(),
            table_rows.join(" "),
            d[12] & 0xFF_FFFF,
            d[12] >> 24,
            d[13] & 0xFF_FFFF,
            d[13] >> 24,
        ));
        let Some(m) = with(&MADE, |m| {
            m.get(&bottom)
                .map(|item| (item.how.clone(), item.geometries.clone()))
        }) else {
            lines.push(
                "        bottom level: no host structure is known at that address".to_owned(),
            );
            continue;
        };
        let created = Made {
            how: m.0,
            geometries: m.1,
        };
        let g = match created.geometries.get(geometry as usize) {
            Some(this_geometry) => format!(
                "geometry {geometry}: vertex format {}{} stride {} vertices {}, index format {}{} indices {}, {}, {}; in \
                 title memory: vertices at {:#x}, indices at {:#x} (format {}{}), transform {}",
                this_geometry.vertex_format,
                if this_geometry.quantised {
                    " (decoded from the quantised format 16)"
                } else {
                    ""
                },
                this_geometry.stride,
                this_geometry.vertices,
                this_geometry.index_format,
                if this_geometry.packed {
                    " (decoded from the packed format)"
                } else {
                    ""
                },
                this_geometry.indices,
                if this_geometry.transform {
                    "a Transform3x4"
                } else {
                    "no transform"
                },
                if this_geometry.opaque {
                    "opaque"
                } else {
                    "not opaque"
                },
                this_geometry.source.vertices_at,
                this_geometry.source.indices_at,
                this_geometry.source.index_format,
                if this_geometry.source.swap {
                    ", corners 0 and 2 swapped"
                } else {
                    ""
                },
                if this_geometry.source.transform_at != 0 {
                    format!("at {:#x}", this_geometry.source.transform_at)
                } else {
                    "none".to_owned()
                },
            ),
            None => format!("geometry {geometry}: not among them"),
        };
        lines.push(format!(
            "        bottom level: {}, {} geometries; {g}",
            created.how,
            created.geometries.len()
        ));
    }
    lines
}

/// A sample's instance as a kept top-level build describes it.
#[cfg(feature = "diagnostics")]
struct Found {
    top: u64,
    /// Builds before the top level's last (0: the last).
    back: usize,
    /// Of the top level's kept builds, those with the sample's ID at that index.
    with_id: usize,
    /// Those all describe the instance alike, so which of them the sample saw does not matter.
    alike: bool,
    kept: usize,
    index: u32,
    /// The top level is the one last bound to the sample's view.
    bound: bool,
    /// The instance's description as that build read it.
    d: [u32; 16],
}

#[cfg(feature = "diagnostics")]
impl Found {
    /// Which build it is, for the report.
    fn at(&self) -> String {
        format!(
            "{} of top level {:#x}{} ({} of its {} kept builds have that ID there{})",
            if self.back == 0 {
                "the last build".to_owned()
            } else {
                format!("{} builds before the last", self.back)
            },
            self.top,
            if self.bound {
                ""
            } else {
                ", not the one last bound to this view"
            },
            self.with_id,
            self.kept,
            if self.with_id < 2 {
                ""
            } else if self.alike {
                ", all with the same description"
            } else {
                ", not all with the same description"
            },
        )
    }
}

/// The latest kept build with instance ID `id` at instance index `index`: among the builds of
/// the top level last bound to the view (`bound`) first, then among the other top levels'.
#[cfg(feature = "diagnostics")]
fn find(bound: Option<u64>, index: u32, identifier: u32) -> Option<Found> {
    with(&TOPS, |m| {
        let mut others: Vec<u64> = m
            .keys()
            .copied()
            .filter(|&lookup_key| Some(lookup_key) != bound)
            .collect();
        others.sort_unstable();
        bound.into_iter().chain(others).find_map(|top| {
            let builds = m.get(&top)?;
            let location = |b: &Arc<Vec<[u32; 16]>>| {
                b.get(index as usize)
                    .filter(|item| item[12] & 0xFF_FFFF == identifier)
                    .copied()
            };
            let (back, d) = builds
                .iter()
                .enumerate()
                .find_map(|(this_index, build)| location(build).map(|item| (this_index, item)))?;
            Some(Found {
                top,
                back,
                with_id: builds
                    .iter()
                    .filter(|build| location(*build).is_some())
                    .count(),
                alike: builds
                    .iter()
                    .filter_map(location)
                    .all(|another| another == d),
                kept: builds.len(),
                index,
                bound: Some(top) == bound,
                d,
            })
        })
    })
}

/// A query hit's triangle (sample record `w`) read from title memory, placed by its geometry's
/// Transform3x4 and by the found instance's transform, and the sample's ray intersected with
/// it on the CPU in double precision, beside the query's t and face. Title memory now is not
/// necessarily what the build read (a structure may have been rebuilt since, or its buffers
/// reused); the bottom level's geometries are those of its last build.
#[cfg(feature = "diagnostics")]
fn check(located: &Found, w: &[u32]) -> String {
    let callback = |number: usize| f64::from(f32::from_bits(w[number]));
    let (geometry, primitive) = (w[11], w[12]);
    let bottom = u64::from(located.d[14]) | u64::from(located.d[15]) << 32;
    let source = with(&MADE, |m| {
        m.get(&bottom).map(|item| {
            item.geometries
                .get(geometry as usize)
                .map(|this_geometry| this_geometry.source)
        })
    });
    let source = match source {
        None => {
            return format!(
                "triangle: no host structure is known at the bottom level's address {bottom:#x}"
            );
        }
        Some(None) => {
            return format!("triangle: geometry {geometry} is not among the bottom level's");
        }
        Some(Some(this_source)) => this_source,
    };
    let (indices, v) = match triangle(&source, primitive) {
        Ok(t) => t,
        Err(error) => {
            return format!("triangle (geometry {geometry} primitive {primitive}): {error}");
        }
    };
    let instance: [f64; 12] = array::from_fn(|i| f64::from(f32::from_bits(located.d[i])));
    let world = v.map(|item| apply(&instance, item));
    let (o, d, t_minimum, t_maximum) = (
        [callback(0), callback(1), callback(2)],
        [callback(3), callback(4), callback(5)],
        callback(6),
        callback(7),
    );
    let cpu = match intersect(o, d, world) {
        None => "no intersection".to_owned(),
        Some((t, b1, b2, clockwise)) => {
            // D3D12 decides the face in object space: an instance transform that mirrors does
            // not turn it round; the instance flag TRIANGLE_FRONT_COUNTERCLOCKWISE (0x2) does.
            let front = clockwise ^ (det3(&instance) < 0.0) ^ (located.d[13] >> 24 & 2 != 0);
            format!(
                "t {t:.6}{} (barycentrics {b1:.4}, {b2:.4}) {} face",
                if t < t_minimum || t > t_maximum {
                    ", outside t min..t max"
                } else {
                    ""
                },
                if front { "front" } else { "back" }
            )
        }
    };
    let this_callback = |p: [f64; 3]| format!("({:.4}, {:.4}, {:.4})", p[0], p[1], p[2]);
    format!(
        "triangle (geometry {geometry} primitive {primitive}, indices {} {} {}; world-space vertices from title memory \
         as it holds them now) {} {} {}; CPU: {cpu}; query: t {} {} face",
        indices[0],
        indices[1],
        indices[2],
        this_callback(world[0]),
        this_callback(world[1]),
        this_callback(world[2]),
        f32::from_bits(w[8]),
        if w[13] != 0 { "front" } else { "back" },
    )
}

/// Reads a `T` of title memory for the report, with no count of a read inside a buffer the
/// card owns: the count is of the layer's reads, and this one is the report's.
#[cfg(feature = "diagnostics")]
fn peek<T: Copy + Default>(location: u64) -> Option<T> {
    if location == 0 {
        return None;
    }
    let mut v = T::default();
    // SAFETY: `v` is plain data of that many bytes.
    let raw_bytes = unsafe { slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_title(location as *const u8, raw_bytes).then_some(v)
}

/// Triangle `p` of a geometry from title memory: its three indices and its vertices in the
/// bottom level's space (the geometry's Transform3x4 applied), or what failed.
#[cfg(feature = "diagnostics")]
fn triangle(source: &Source, number: u32) -> Result<([u32; 3], [[f64; 3]; 3]), String> {
    let triangles = if source.index_format == 0 {
        source.vertices / 3
    } else {
        source.indices / 3
    };
    if number >= triangles {
        return Err(format!(
            "primitive {number} is past the geometry's {triangles} triangles"
        ));
    }
    let unreadable = |location: u64| format!("indices at {location:#x} not readable");
    let i: [u32; 3] = match source.index_format {
        0 => [3 * number, 3 * number + 1, 3 * number + 2],
        57 => {
            let location = source.indices_at + 6 * u64::from(number);
            peek::<[u16; 3]>(location)
                .ok_or_else(|| unreadable(location))?
                .map(u32::from)
        }
        42 => {
            let location = source.indices_at + 12 * u64::from(number);
            peek::<[u32; 3]>(location).ok_or_else(|| unreadable(location))?
        }
        53 => packed(source, number)?,
        another => return Err(format!("index format {another} not decoded")),
    };
    if component(source.vertex_format).is_none() {
        return Err(format!(
            "vertex format {} not decoded",
            source.vertex_format
        ));
    }
    // Format 16: its header, before the vertices ([`POSITIONS`]).
    let header = if source.vertex_format == 16 {
        let location = source.vertices_at.saturating_sub(HEADER);
        Some(
            peek::<[u32; 8]>(location)
                .ok_or_else(|| format!("the format 16 header at {location:#x} not readable"))?,
        )
    } else {
        None
    };
    let mut v = [[0.0; 3]; 3];
    for (this_index, &x) in i.iter().enumerate() {
        if x >= source.vertices {
            return Err(format!(
                "indices {i:?}: {x} is past the geometry's {} vertices",
                source.vertices
            ));
        }
        let location = source.vertices_at + source.stride * u64::from(x);
        let mut b = [0u8; 12];
        if location == 0
            || !crate::host::read_title(
                location as *const u8,
                &mut b[..vertex_bytes(source.vertex_format) as usize],
            )
        {
            return Err(format!(
                "indices {i:?}: vertex {x} at {location:#x} not readable"
            ));
        }
        v[this_index] = match &header {
            Some(this_header) => {
                let callback = |this_number: usize| {
                    u32::from_le_bytes([
                        b[4 * this_number],
                        b[4 * this_number + 1],
                        b[4 * this_number + 2],
                        b[4 * this_number + 3],
                    ])
                };
                quantised(this_header, callback(0), callback(1))
            }
            None => position(source.vertex_format, &b)
                .ok_or_else(|| format!("vertex format {} not decoded", source.vertex_format))?,
        };
    }
    if source.transform_at != 0 {
        let ok_or_else_result = peek::<[f32; 12]>(source.transform_at).ok_or_else(|| {
            format!(
                "the Transform3x4 at {:#x} not readable",
                source.transform_at
            )
        })?;
        let map_result = ok_or_else_result.map(f64::from);
        v = v.map(|item| apply(&map_result, item));
    }
    Ok((i, v))
}

/// Triangle `p` of a packed index buffer (format 53) from title memory, decoded as [`DECODE`]
/// decodes it, with the corner swap.
#[cfg(feature = "diagnostics")]
fn packed(source: &Source, number: u32) -> Result<[u32; 3], String> {
    let ib = source.indices_at;
    let unreadable = |location: u64| format!("packed indices: {location:#x} not readable");
    let [head, data_words] = peek::<[u32; 2]>(ib).ok_or_else(|| unreadable(ib))?;
    if number >= data_words {
        return Err(format!(
            "primitive {number} is past the packed buffer's {data_words} triangle dwords (decoded as 0 0 0, an inactive triangle)"
        ));
    }
    let first = ib + 12 + 16 * u64::from(head & 0x1_FFFF);
    let triangle_at = first + 4 * u64::from(number);
    let tri = peek::<u32>(triangle_at).ok_or_else(|| unreadable(triangle_at))?;
    let record_at = ib + 12 + 16 * u64::from(tri >> 21);
    let record = peek::<[u32; 2]>(record_at).ok_or_else(|| unreadable(record_at))?;
    let base = u64::from((((record[0] >> 14) & 1) << 16) | (record[1] & 0xFFFF));
    let location = first + 4 * u64::from(data_words);
    let mut c = [tri & 0x7F, (tri >> 7) & 0x7F, (tri >> 14) & 0x7F];
    if source.swap {
        c.swap(0, 2);
    }
    let mut i = [0u32; 3];
    for (index, corner) in c.into_iter().enumerate() {
        let a = location + 2 * (base + u64::from(corner));
        i[index] = u32::from(peek::<u16>(a).ok_or_else(|| unreadable(a))?);
    }
    Ok(i)
}

/// A vertex position of a format [`component`] takes but 16 ([`quantised`]), from its bytes: x,
/// y, z, with D3D12's third component 0 for a two-component format (a fourth is not read).
#[cfg(feature = "diagnostics")]
fn position(format: u32, raw_bytes: &[u8; 12]) -> Option<[f64; 3]> {
    let u16at =
        |number: usize| u16::from_le_bytes([raw_bytes[2 * number], raw_bytes[2 * number + 1]]);
    let float = |number: usize| {
        f64::from(f32::from_le_bytes([
            raw_bytes[4 * number],
            raw_bytes[4 * number + 1],
            raw_bytes[4 * number + 2],
            raw_bytes[4 * number + 3],
        ]))
    };
    let float16 = |number: usize| half(u16at(number));
    let unorm16 = |number: usize| f64::from(u16at(number)) / 65535.0;
    let snorm16 = |number: usize| (f64::from(u16at(number) as i16) / 32767.0).max(-1.0);
    let unorm8 = |number: usize| f64::from(raw_bytes[number]) / 255.0;
    let snorm8 = |number: usize| (f64::from(raw_bytes[number] as i8) / 127.0).max(-1.0);
    let (n, c): (usize, &dyn Fn(usize) -> f64) = match format {
        6 => (3, &float),
        10 => (3, &float16),
        34 => (2, &float16),
        13 => (3, &snorm16),
        37 => (2, &snorm16),
        11 => (3, &unorm16),
        35 => (2, &unorm16),
        28 => (3, &unorm8),
        49 => (2, &unorm8),
        31 => (3, &snorm8),
        51 => (2, &snorm8),
        24 => {
            let w = u32::from_le_bytes([raw_bytes[0], raw_bytes[1], raw_bytes[2], raw_bytes[3]]);
            return Some([0, 10, 20].map(|item| f64::from((w >> item) & 0x3FF) / 1023.0));
        }
        _ => return None,
    };
    Some(array::from_fn(|i| if i < n { c(i) } else { 0.0 }))
}

/// An IEEE half.
#[cfg(feature = "diagnostics")]
fn half(number: u16) -> f64 {
    let sign = if number & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((number >> 10) & 0x1F);
    let mantissa = f64::from(number & 0x3FF);
    sign * match exponent {
        0 => mantissa * 2f64.powi(-24),
        31 if mantissa == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        this_exponent => (1.0 + mantissa / 1024.0) * 2f64.powi(this_exponent - 15),
    }
}

/// A 3x4 row-major affine transform applied to `p`.
#[cfg(feature = "diagnostics")]
fn apply(m: &[f64; 12], p: [f64; 3]) -> [f64; 3] {
    array::from_fn(|r| m[4 * r] * p[0] + m[4 * r + 1] * p[1] + m[4 * r + 2] * p[2] + m[4 * r + 3])
}

/// The determinant of a 3x4 transform's 3x3 part.
#[cfg(feature = "diagnostics")]
fn det3(m: &[f64; 12]) -> f64 {
    dot(
        [m[0], m[1], m[2]],
        cross([m[4], m[5], m[6]], [m[8], m[9], m[10]]),
    )
}

#[cfg(feature = "diagnostics")]
fn sub(first: [f64; 3], second: [f64; 3]) -> [f64; 3] {
    [
        first[0] - second[0],
        first[1] - second[1],
        first[2] - second[2],
    ]
}

#[cfg(feature = "diagnostics")]
fn dot(first: [f64; 3], second: [f64; 3]) -> f64 {
    first[0] * second[0] + first[1] * second[1] + first[2] * second[2]
}

#[cfg(feature = "diagnostics")]
fn cross(first: [f64; 3], second: [f64; 3]) -> [f64; 3] {
    [
        first[1] * second[2] - first[2] * second[1],
        first[2] * second[0] - first[0] * second[2],
        first[0] * second[1] - first[1] * second[0],
    ]
}

/// The ray `o + t d` against triangle `v` (Moller-Trumbore): t, the barycentrics of vertices
/// 1 and 2, and whether the corners run clockwise seen along the ray (D3D12's front face, in
/// its left-handed space, before the instance's flags); `None` where the ray's line passes
/// outside the triangle or along its plane.
#[cfg(feature = "diagnostics")]
fn intersect(o: [f64; 3], d: [f64; 3], v: [[f64; 3]; 3]) -> Option<(f64, f64, f64, bool)> {
    let (e1, e2) = (sub(v[1], v[0]), sub(v[2], v[0]));
    let cross_result = cross(d, e2);
    let det = dot(e1, cross_result);
    if det == 0.0 {
        return None;
    }
    let sub_result = sub(o, v[0]);
    let b1 = dot(sub_result, cross_result) / det;
    let result = cross(sub_result, e1);
    let b2 = dot(d, result) / det;
    if !(0.0..=1.0).contains(&b1) || b2 < 0.0 || b1 + b2 > 1.0 {
        return None;
    }
    // det = -d . (e1 x e2): positive when the corners run clockwise seen along d.
    Some((dot(e2, result) / det, b1, b2, det > 0.0))
}

// ---- the report ----

/// The positions' line of the report: the pool, the copies and arrays in
/// it, what was written, and what a replacement that reads positions counted
/// ([`POSITION_COUNTS_AT`], `delta` the counts buffer's dwords since the last report).
#[cfg(feature = "diagnostics")]
fn positions_report(frames: f64, delta: &[u32]) {
    let x: Vec<u64> = POS
        .iter()
        .map(|position| position.swap(0, Ordering::Relaxed))
        .collect();
    let per = |number: usize| x[number] as f64 / frames;
    let mb = |number: u64| number as f64 / (1 << 20) as f64;
    let Some((size, used, most, copies, copy_bytes, triangles, arrays, array_bytes)) =
        ranges().as_ref().map(|item| {
            (
                item.size,
                item.used,
                item.most,
                item.copies,
                item.copy_bytes,
                item.triangles,
                item.arrays,
                item.array_bytes,
            )
        })
    else {
        return;
    };
    let d = |number: u32| {
        delta
            .get((POSITION_COUNTS_AT + number) as usize)
            .copied()
            .unwrap_or(0)
    };
    let blocks: Vec<String> = ["site 1", "sites 2 and 5", "site 3", "sites 4 and 6"]
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let second = 3 * index as u32;
            format!(
                "{name}: lanes {:.0}, with positions {:.0}, normals of length 0 {:.0}",
                f64::from(d(second)) / frames,
                f64::from(d(second + 1)) / frames,
                f64::from(d(second + 2)) / frames
            )
        })
        .collect();
    tracing::debug!(
        "  host ray tracing, vertex positions: pool {:.0} MB, {:.1} MB in use, at most {:.1} \
         MB; copies alive {copies} ({:.1} MB, {triangles} triangles), instance arrays alive {arrays} ({:.2} MB); per \
         frame: copies written {:.2} (in their own range again {:.2}) with {:.0} triangles, copies of a copy {:.2}, \
         copies refused (no room) {:.2}, instance arrays written {:.2}, arrays refused (no room: no host top level) \
         {:.2}, arrays made anew at another place for a top level that had one {:.2} (must be 0); instances whose bottom level has a copy {:.1}, whose bottom level has a host structure without one \
         {:.1}; read by replacements, lanes per frame: {}; at the facing test {:.0}, passing it {:.0}",
        mb(size),
        mb(used),
        mb(most),
        mb(copy_bytes),
        mb(array_bytes),
        per(X_WRITTEN),
        per(X_IN_PLACE),
        per(X_TRIANGLES),
        per(X_COPIED),
        per(X_REFUSED),
        per(X_ARRAYS),
        per(X_ARRAYS_REFUSED),
        per(X_ARRAYS_MOVED),
        per(X_WITH),
        per(X_WITHOUT),
        blocks.join("; "),
        f64::from(d(12)) / frames,
        f64::from(d(13)) / frames,
    );
}

/// Counter values at the last report: the sites' cells, instance misses.
#[cfg(feature = "diagnostics")]
static LAST: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// The title's failed allocations of structure memory at the last report.
#[cfg(feature = "diagnostics")]
static FAILURES_SEEN: AtomicU64 = AtomicU64::new(0);

/// The report's lines (diagnostics): what the hooks built, refused and bound, and the counts
/// of the sites with a candidate body.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let reporting = REPORTING.lock().unwrap_or_else(|error| error.into_inner());
    let c: Vec<u64> = C
        .iter()
        .map(|item| item.swap(0, Ordering::Relaxed))
        .collect();
    for (reported, &i) in REPORTED.iter().zip(&DRIVING) {
        reported.fetch_add(c[i], Ordering::Relaxed);
    }
    drop(reporting);
    let pc: Vec<Vec<u64>> = P
        .iter()
        .map(|item| {
            item.iter()
                .map(|this_item| this_item.swap(0, Ordering::Relaxed))
                .collect()
        })
        .collect();
    let declared = mem::take(&mut *DECLARED.lock().unwrap_or_else(|error| error.into_inner()));
    let per = |number: usize| c[number] as f64 / frames;
    let tier = TIER.load(Ordering::Relaxed);
    let Some(ready) = made() else {
        tracing::debug!(
            "  host ray tracing: not running (builder hooked {}, tier {}.{}); prebuilds answered by the console \
             library per frame {:.2}",
            crate::bvh::hooked(),
            tier / 10,
            tier % 10,
            per(C_PREBUILD_CONSOLE),
        );
        return;
    };
    let (alive, bytes, tops) = map_read().as_ref().map_or((0, 0, 0), |value| {
        (
            value.len(),
            value.values().map(|item| item.size).sum::<u64>(),
            value.values().filter(|item| item.top).count(),
        )
    });
    let refused: Vec<String> = Refusal::ALL
        .iter()
        .enumerate()
        .filter(|(this_index, _)| c[C_REFUSED + this_index] > 0)
        .map(|(this_index, r)| format!("{} {:.2}", r.name(), per(C_REFUSED + this_index)))
        .collect();
    // SAFETY: the counts buffer's mapping, COUNTS_DWORDS dwords; shaders add to it while it
    // is read (a count may be one behind).
    let current_time: Vec<u32> = unsafe {
        slice::from_raw_parts(ready.counts_data as *const u32, COUNTS_DWORDS as usize).to_vec()
    };
    let mut last = LAST.lock().unwrap_or_else(|error| error.into_inner());
    if last.len() != current_time.len() {
        *last = vec![0; current_time.len()];
    }
    let delta: Vec<u32> = current_time
        .iter()
        .zip(last.iter())
        .map(|(n, l)| n.wrapping_sub(*l))
        .collect();
    *last = current_time;
    let misses = delta[RT_COUNTS as usize];
    let leaves: Vec<u64> = LEAVES[0]
        .iter()
        .map(|leave| leave.swap(0, Ordering::Relaxed))
        .collect();
    let all: Vec<u64> = LEAVES[1]
        .iter()
        .map(|leave| leave.load(Ordering::Relaxed))
        .collect();
    let lp = |number: usize| format!("{:.1} ({})", leaves[number] as f64 / frames, all[number]);
    tracing::debug!(
        "  host ray tracing (tier {}.{}), per frame: builds {:.2}, updates {:.2}, top-level builds \
         {:.2} (the table of the bottom levels made again {:.2} times), rehydrates {:.2}, copies {:.2}, rehydrates in the range of the structure they replace {:.2}, packed index buffers decoded {:.2}, quantised \
         (format 16) geometries decoded {:.2} with {:.0} vertices; updates without a structure (full builds) {:.2}, \
         updates given no compacted size (not compacted again, not asked) {:.2}, \
         copies without a source {:.2}; refused: {}; instances naming no host structure {:.1}; structures alive \
         {alive} ({tops} top levels), {:.1} MB; the layer's scratch (rehydrates) at most {:.1} MB a call; frees {:.2} of a structure, {:.2} \
         of other memory; no buffer {:.2}, not one of our lists {:.2}; rehydrated leaves' opaque bit against \
         their geometry's flag, per frame (since the start): structures read {}, leaves {}, opaque {}, differing \
         {} of which leaf opaque and geometry not {} and geometry opaque and leaf not {}, naming no geometry {}; \
         structures not read: unreadable {}, in a buffer the card owns {}",
        tier / 10,
        tier % 10,
        per(C_BUILDS),
        per(C_UPDATES),
        per(C_TOPS),
        TABLES.swap(0, Ordering::Relaxed) as f64 / frames,
        per(C_REHYDRATES),
        per(C_COPIES),
        per(C_IN_PLACE),
        per(C_DECODED),
        per(C_POSITIONS),
        per(C_POSITION_VERTICES),
        per(C_UPDATE_WITHOUT),
        per(C_UPDATE_UNSIZED),
        per(C_COPY_WITHOUT),
        if refused.is_empty() {
            "none".to_owned()
        } else {
            refused.join(", ")
        },
        f64::from(misses) / frames,
        bytes as f64 / (1 << 20) as f64,
        SCRATCH_MOST.load(Ordering::Relaxed) as f64 / (1 << 20) as f64,
        per(C_FREED),
        per(C_FREED_OTHER),
        per(C_NO_MEMORY),
        per(C_NO_LIST),
        lp(L_STRUCTURES),
        lp(L_LEAVES),
        lp(L_OPAQUE),
        format!(
            "{:.1} ({})",
            (leaves[L_LEAF_ONLY] + leaves[L_GEOMETRY_ONLY]) as f64 / frames,
            all[L_LEAF_ONLY] + all[L_GEOMETRY_ONLY]
        ),
        lp(L_LEAF_ONLY),
        lp(L_GEOMETRY_ONLY),
        lp(L_NO_GEOMETRY),
        lp(L_UNREADABLE),
        lp(L_TAKEN),
    );
    tracing::debug!(
        "  host ray tracing build UAV barriers, per frame: per-resource {:.2}, global {:.2}",
        NARROW_RT[NARROW_RT_NAMED].swap(0, Ordering::Relaxed) as f64 / frames,
        NARROW_RT[NARROW_RT_GLOBAL].swap(0, Ordering::Relaxed) as f64 / frames,
    );
    {
        let (leases, leased, slabs, slab_bytes, own) = slab_counts();
        let mb = |number: u64| number as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, prebuilt structures (rehydrated, ended with their memory): ranges held {leases} ({:.1} MB) \
             in {slabs} buffers of the layer's ({:.1} MB; of them {own} of one structure); per frame: buffers made \
             {:.2}, released {:.2}; structures ended with their memory {:.2} (of them in no such buffer {:.2}); \
             rehydrates at an address where a structure stands {:.2}; instances of top-level builds naming a \
             structure ended with its memory {:.2} (must be 0)",
            mb(leased),
            mb(slab_bytes),
            per(C_SLABS_MADE),
            per(C_SLABS_RELEASED),
            per(C_ENDED_WITH_MEMORY),
            per(C_ENDED_UNLEASED),
            per(C_REHYDRATE_OVER),
            per(C_NAMED_ENDED),
        );
    }
    {
        let from_fn_result: [u64; 3] =
            array::from_fn(|i| TRANSFORM_CHECK[i].swap(0, Ordering::Relaxed));
        let check = format!(
            "checked at the list's submission: the same as at the call {:.1}, changed since the call {:.1} (must be \
             0), not readable {:.1}",
            from_fn_result[T_SAME] as f64 / frames,
            from_fn_result[T_CHANGED] as f64 / frames,
            from_fn_result[T_UNREADABLE] as f64 / frames
        );
        tracing::debug!(
            "  host ray tracing, geometry transforms per frame: {:.1} put in the lists' upload memory as the title's \
             bytes at its build and rehydrate calls ({:.1} KB); {check}",
            per(C_TRANSFORMS),
            per(C_TRANSFORMS) * 48.0 / 1024.0,
        );
    }
    let [
        host_slots,
        empty_slots,
        retired,
        run,
        unready,
        dispatches,
        none_shown,
    ] = heap_counts();
    tracing::debug!(
        "  host ray tracing: structures in view-heap slots (since the start): slots showing a host top level \
         {host_slots}, the empty one {empty_slots}; made while the host side was not ready {unready}; remakes after \
         a build retired {retired}, run {run}; dispatches of programs that pick structures from the heap \
         {dispatches}, with no slot showing one {none_shown}"
    );
    {
        let mut unbuilt =
            mem::take(&mut *UNBUILT.lock().unwrap_or_else(|error| error.into_inner()));
        unbuilt.sort_by(|a, second| second.1.cmp(&a.1).then_with(|| a.0.cmp(&second.0)));
        let walks = {
            let contents: Vec<String> = unbuilt
                .iter()
                .map(|this_unbuilt| {
                    format!("{} {:.2}", this_unbuilt.0, this_unbuilt.1 as f64 / frames)
                })
                .collect();
            if contents.is_empty() {
                "none".to_owned()
            } else {
                contents.join(", ")
            }
        };
        let mb = |number: usize| c[number] as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, the title's calls per frame: builds {:.2}, rehydrates {:.2}, copies {:.2}; \
             compaction copies {:.2} \
             ({:.2} MB compacted to {:.2} MB over these frames), compaction copies made as clones: source without \
             ALLOW_COMPACTION {:.2}, its compacted size not read back yet {:.2}; updates of a structure whose update \
             before left another compacted size than its build's {:.2} (taken to be 0); copies of another mode {:.2}; the \
             title's asks for a compacted size {:.2}, given (copied into its readback) {:.2}, not given: structure \
             without ALLOW_COMPACTION {:.2}, no post-build buffer {:.2}, destination with no copy the title reads \
             {:.2}, the rest (no host structure built) {:.2}; asks of another type {:.2}; builds with \
             ALLOW_COMPACTION {:.2}; \
             dispatches of programs that walk the console's structures, which nothing builds: {}",
            per(C_CALL_BUILDS),
            per(C_CALL_REHYDRATES),
            per(C_CALL_COPIES),
            per(C_COMPACTED),
            mb(C_COMPACTED_FROM),
            mb(C_COMPACTED_TO),
            per(C_COMPACT_UNFLAGGED),
            per(C_COMPACT_UNREAD),
            per(C_UPDATE_RESIZED),
            per(C_COPY_OTHER_MODE),
            per(C_POST_ASKED),
            per(C_POST_GIVEN),
            per(C_POST_UNFLAGGED),
            per(C_POST_NO_BUFFER),
            per(C_POST_NO_COPY),
            c[C_POST_ASKED].saturating_sub(
                c[C_POST_GIVEN] + c[C_POST_UNFLAGGED] + c[C_POST_NO_BUFFER] + c[C_POST_NO_COPY]
            ) as f64
                / frames,
            per(C_POST_OTHER_TYPE),
            per(C_POST_COMPACTABLE),
            walks,
        );
    }
    {
        let zero: Vec<String> = Refusal::ALL
            .iter()
            .enumerate()
            .filter(|(this_index, _)| c[C_PREBUILD_ZERO + this_index] > 0)
            .map(|(this_index, r)| format!("{} {:.2}", r.name(), per(C_PREBUILD_ZERO + this_index)))
            .collect();
        tracing::debug!(
            "  host ray tracing, the title's prebuilds per frame: answered with the host's sizes, bottom levels \
             {:.2}, top levels {:.2}; answered 0 (the title allocates and builds nothing): {}; by the console \
             library {:.2}; with a stream description {:.2}",
            per(C_PREBUILD_BOTTOM),
            per(C_PREBUILD_TOP),
            if zero.is_empty() {
                "none".to_owned()
            } else {
                zero.join(", ")
            },
            per(C_PREBUILD_CONSOLE),
            per(C_PREBUILD_STREAM),
        );
    }
    {
        let (arena, arena_bytes, other, other_bytes) = block_counts();
        let mb = |number: u64| number as f64 / (1 << 20) as f64;
        let failed = bvh::alloc_failures();
        let failed_delta = failed.map(|this_failed| {
            this_failed.saturating_sub(FAILURES_SEEN.swap(this_failed, Ordering::Relaxed))
        });
        tracing::debug!(
            "  host ray tracing, the title's structure memory (host buffers named by their card address): blocks \
             alive, the arena's {arena} ({:.1} MB), the others' (top levels, cube, quad) {other} ({:.1} MB); per \
             frame: blocks made {:.2}, released {:.2}, made by the title's function for want of a buffer {:.2}; \
             builds and copies refused: the host's size larger than the range the title gave {:.2} (must be 0), at an \
             address in no range the title handed out {:.2}; frees of an address neither a range of the arena nor \
             a block {:.2}; structure buffers kept aside for meeting streamed memory's range {:.2}, met it when it \
             was reserved {} (must be 0); the title's failed allocations {}; builds refused for their scratch in \
             the title's buffer: none named {:.2}, not memory the card owns {:.2}, smaller than the host's need \
             {:.2}, a host address not on 256 bytes {:.2} (all must be 0)",
            mb(arena_bytes),
            mb(other_bytes),
            per(C_BLOCKS_MADE),
            per(C_BLOCKS_RELEASED),
            per(C_BLOCKS_TITLE),
            per(C_LARGER),
            per(C_UNPLACED),
            per(C_FREED_NEITHER),
            per(C_ASIDE),
            MET_AT_OPEN.load(Ordering::Relaxed),
            match (failed, failed_delta) {
                (Some(n), Some(d)) =>
                    format!("{:.2} per frame ({n} since the start)", d as f64 / frames),
                _ => "not known for this build".to_owned(),
            },
            per(C_SCRATCH_NONE),
            per(C_SCRATCH_NOT_OWNED),
            per(C_SCRATCH_SHORT),
            per(C_SCRATCH_UNALIGNED),
        );
    }
    for (class, what) in [
        (Class::Positions, "the positions' pool"),
        (Class::Structures, "blocks of the title's structure memory"),
    ] {
        let n = sparse::counts(class);
        let mb = |number: u64| number as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, {what} as reserved buffers mapped where they are used (tiled resources tier {}): \
             reserved buffers alive {} ({:.1} MB reserved, {:.1} MB with memory, {} chunks mapped); per frame: \
             chunks mapped {:.2}, unmapped {:.2}; since the start: spans refused for want of heap memory {} (must \
             be 0), buffers made whole in place of reserved ones {}",
            n.tier,
            n.buffers,
            mb(n.reserved),
            mb(n.held),
            n.mapped,
            n.maps as f64 / frames,
            n.unmaps as f64 / frames,
            n.refused,
            n.whole,
        );
    }
    positions_report(frames, &delta);
    {
        let mut m = MISMATCHED.lock().unwrap_or_else(|error| error.into_inner());
        let said = m.1;
        if m.0.len() > said {
            tracing::debug!(
                "  host ray tracing, rehydrated structures whose leaves' opaque bit differs from their geometry's \
                 flag (the first {MISMATCHED_KEPT}):\n{}",
                m.0[said..].join("\n")
            );
            m.1 = m.0.len();
        }
    }
    // Per program: its bindings, then each site's agreement.
    let mut programs = Vec::new();
    let mut examples: Vec<String> = Vec::new();
    for (this_index, n) in pc.iter().enumerate() {
        let Some(digest) = sites::program_hash(this_index) else {
            break;
        };
        let mut sites = Vec::new();
        for item in 0..sites::sites_listed() {
            let Some((h, site, of, record)) = sites::counter_site(item) else {
                break;
            };
            if h != digest {
                continue;
            }
            // Numbered from 1, as the design numbers them, with the entry offset.
            let label = format!("site {} of {of} (E {record:#x})", site + 1);
            let cell = |number: usize| delta.get(4 * item + number).copied().unwrap_or(0);
            // (a site without a candidate body counts nothing)
            if !sites::has_body(item) {
                continue;
            }
            // The structure slot the site's view is bound at (`structure` keys by it).
            let resource_view = sites::view_slot(item as u32).unwrap_or(0) as usize;
            // (lanes traced, candidates, commits, committed hits)
            let lanes = cell(0);
            if lanes == 0 {
                continue;
            }
            let per = |number: usize| f64::from(cell(number)) / f64::from(lanes);
            sites.push(format!(
                "{label} (candidate body): {lanes} lanes traced, {} candidates ({:.2} per lane), {} commits ({:.2} per lane), committed hits {:.2}%",
                cell(1),
                per(1),
                cell(2),
                per(2),
                100.0 * per(3)
            ));
            examples.extend(samples(
                ready.counts_data as *mut u32,
                this_index,
                digest,
                item,
                resource_view,
                &label,
            ));
        }
        if n.iter().all(|&item| item == 0) && sites.is_empty() {
            continue;
        }
        let per = |number: usize| n[number] as f64 / frames;
        programs.push(format!(
            "{digest:016x}: structure views bound to a host top level {:.2}, to the empty one {:.2}, dispatches \
             dropped before the host side was ready {:.2}, bound with its walks {:.2}; sites with a candidate \
             body (lanes over these frames): {}",
            per(P_BOUND_HOST),
            per(P_BOUND_EMPTY),
            per(P_DROPPED),
            per(P_WALKS_BOUND),
            if sites.is_empty() { "none".to_owned() } else { sites.join("; ") }
        ));
    }
    for (digest, n) in &declared {
        let per = |number: usize| n[number] as f64 / frames;
        programs.push(format!(
            "{digest}: (a replacement with declared structure views) structure views bound to a host top level \
             {:.2}, to the empty one {:.2}, dispatches dropped before the host side was ready {:.2}",
            per(P_BOUND_HOST),
            per(P_BOUND_EMPTY),
            per(P_DROPPED),
        ));
    }
    tracing::debug!(
        "  host ray tracing, query programs per frame: {}",
        if programs.is_empty() {
            "none".to_owned()
        } else {
            programs.join(" | ")
        }
    );
    if !examples.is_empty() {
        tracing::debug!(
            "  host ray tracing, committed hits' samples (lanes since the last report):\n{}",
            examples.join("\n")
        );
    }
}

#[cfg(test)]
mod narrow_rt_barrier_tests {
    use super::{NARROW_RT_CAP, unique_within_cap};

    #[test]
    fn unique_within_cap_keeps_the_first_of_each_repeated_resource() {
        assert_eq!(
            unique_within_cap([7, 3, 7, 9, 3, 9, 7], NARROW_RT_CAP),
            Some(vec![0, 1, 3])
        );
    }

    #[test]
    fn unique_within_cap_takes_exactly_the_cap_and_refuses_one_more() {
        let at_cap: Vec<usize> = (0..NARROW_RT_CAP)
            .flat_map(|index| [index, index])
            .collect();
        let picked =
            unique_within_cap(at_cap.iter().copied(), NARROW_RT_CAP).expect("cap unique fits");
        assert_eq!(
            picked,
            (0..NARROW_RT_CAP)
                .map(|index| 2 * index)
                .collect::<Vec<_>>()
        );
        assert_eq!(unique_within_cap(0..=NARROW_RT_CAP, NARROW_RT_CAP), None);
    }

    #[test]
    fn unique_within_cap_of_nothing_asks_for_the_global_barrier() {
        assert_eq!(unique_within_cap(std::iter::empty(), NARROW_RT_CAP), None);
    }
}

#[cfg(test)]
mod live_parts_tests {
    #[test]
    fn runs_matches_linear_first_fit_for_one_million_operations() {
        use super::{BTreeMap, Runs};

        let mut current_state = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = || {
            current_state ^= current_state << 13;
            current_state ^= current_state >> 7;
            current_state ^= current_state << 17;
            current_state
        };
        let capacity = 32_768;
        let mut fast = Runs::new(capacity);
        let mut slow = BTreeMap::from([(0, capacity)]);
        let mut alive = Vec::new();
        let mut peak_gaps = 0;
        let mut rejected = 0;
        for operation in 0..1_000_000 {
            if !alive.is_empty() && random() % 100 < 48 {
                let index = random() as usize % alive.len();
                let (location, length) = alive.swap_remove(index);
                fast.give(location, length);
                // Independent reference coalesces by walking neighboring
                // entries of the map after inserting the returned allocation.
                assert_eq!(slow.insert(location, length), None);
                let mut origin = location;
                if let Some((&left, &size)) = slow.range(..location).next_back()
                    && left + size == location
                {
                    slow.remove(&location);
                    slow.insert(left, size + length);
                    origin = left;
                }
                if let Some(right) = slow.remove(&(location + length)) {
                    *slow.get_mut(&origin).unwrap() += right;
                }
            } else {
                let length = 1 + random() % if operation % 11 == 0 { 2048 } else { 128 };
                let first = slow
                    .iter()
                    .find(|&(_, &available)| available >= length)
                    .map(|(&location, &available)| (location, available));
                let expected = first.map(|(location, available)| {
                    slow.remove(&location);
                    if available > length {
                        slow.insert(location + length, available - length);
                    }
                    location
                });
                assert_eq!(
                    fast.take(length),
                    expected,
                    "allocation at operation {operation} for {length} bytes"
                );
                if let Some(location) = expected {
                    alive.push((location, length));
                } else {
                    rejected += 1;
                }
            }
            peak_gaps = peak_gaps.max(slow.len());
            if operation % 257 == 0 {
                assert_eq!(fast.free, slow, "free runs at operation {operation}");
            }
        }
        assert_eq!(fast.free, slow);
        assert!(peak_gaps > 100 && rejected > 1000);
    }

    #[test]
    fn runs_rewinds_to_start_of_coalesced_gap() {
        let mut runs = super::Runs::new(1000);
        for (location, size) in [(0, 8), (8, 16), (24, 12), (36, 16)] {
            assert_eq!(runs.take(size), Some(location));
        }
        runs.give(0, 8);
        runs.give(24, 12);
        assert_eq!(runs.take(32), Some(52));
        assert_eq!((runs.resume, runs.prefix_max), (52, 12));
        runs.give(8, 16);
        assert_eq!(runs.resume, 0);
        assert_eq!(runs.take(32), Some(0));
    }

    #[test]
    fn oversized_spares_enforce_both_bytes_and_count() {
        use super::{OVERSIZED_SPARE_BYTES, oversized_spare_fits};

        let mib = 1 << 20;
        let mut retained = Vec::new();
        for length in [20 * mib, 10 * mib, 3 * mib, 2 * mib, mib, 33 * mib] {
            if oversized_spare_fits(retained.iter().copied(), 4, length) {
                retained.push(length);
            }
        }
        assert_eq!(retained, [20 * mib, 10 * mib, 2 * mib]);
        assert_eq!(retained.iter().sum::<u64>(), OVERSIZED_SPARE_BYTES);
        assert!(!oversized_spare_fits([mib; 4].into_iter(), 4, mib));
        assert!(!oversized_spare_fits(
            [].into_iter(),
            4,
            OVERSIZED_SPARE_BYTES + 1
        ));
        assert!(!oversized_spare_fits([].into_iter(), 0, mib));
    }

    #[test]
    fn obsolete_live_bucket_drops_cache_ownership_but_keeps_reader_holds() {
        use super::{
            Arc, BTreeMap, ChunkHolds, DirtyBuckets, LiveChunk, remove_obsolete_live_chunks,
        };

        let chunk = || {
            Arc::new(LiveChunk {
                table: Vec::new(),
                offsets: Vec::new(),
                holds: Arc::new(ChunkHolds {
                    buffers: Vec::new(),
                    leases: Vec::new(),
                    spans: Vec::new(),
                }),
                ranges: None,
            })
        };
        let mut buckets = BTreeMap::from([(1, chunk()), (2, chunk())]);
        let reader = buckets[&1].holds.clone();
        let weak = Arc::downgrade(&reader);
        let is_dirty = DirtyBuckets {
            full_rebuild: false,
            buckets: Some([1].into_iter().collect()),
        };
        let retired = remove_obsolete_live_chunks(&mut buckets, &is_dirty);
        assert_eq!(buckets.keys().copied().collect::<Vec<_>>(), [2]);
        assert_eq!(retired.len(), 1);
        assert_eq!(is_dirty.buckets.as_ref().unwrap().len(), 1);
        assert_eq!(weak.strong_count(), 2);
        drop(reader);
        assert_eq!(weak.strong_count(), 1);
        drop(retired);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    #[ignore = "requires a D3D12 adapter"]
    fn destroyed_heap_detaches_shown_without_touching_live_handle() {
        use super::{Arc, Holds, Shown, Slots, host};

        let device = host().expect("D3D12 host");
        let (resource, _) = device
            .upload_buffer(crate::hostmem::Pool::RayTracing, 4096)
            .expect("buffer");
        let displayed = |gpu| Shown {
            resource: resource.clone(),
            gpu,
            span: None,
            holds: Some(Arc::new(Holds {
                buffers: Vec::new(),
                leases: Vec::new(),
                spans: Vec::new(),
                chunk_holds: Vec::new(),
            })),
        };
        let mut slots = Slots::default();
        let dead = displayed(10);
        let reader = dead.holds.clone().unwrap();
        let dead_holds = Arc::downgrade(&reader);
        slots.register_handle(1, 21, 31, Some(dead));
        slots.register_handle(2, 22, 32, Some(displayed(11)));
        let retired = slots.detach_heap(1);
        assert_eq!(slots.by_handle[&22].2.as_ref().unwrap().gpu, 11);
        assert!(!slots.by_handle.contains_key(&21));
        assert_eq!(retired.len(), 1);
        drop(retired);
        assert_eq!(dead_holds.strong_count(), 1);
        drop(reader);
        assert!(dead_holds.upgrade().is_none());
    }

    use super::live_parts;

    #[test]
    fn live_parts_keeps_entry_arrays_aligned_and_filters_optional_holds() {
        let buffers = [1u8, 2, 3, 4];
        let leases = [10u8];
        let spans = [20u8];
        let ranges = [30u8, 40];
        let items = [
            (
                true,
                0x01,
                0x101,
                99,
                &buffers[0],
                Some(&leases[0]),
                Some(&spans[0]),
                Some(&ranges[0]),
            ),
            (false, 0x10, 0x110, 1, &buffers[1], None, None, None),
            (
                false,
                0x20,
                0x220,
                2,
                &buffers[2],
                Some(&leases[0]),
                None,
                Some(&ranges[0]),
            ),
            (
                false,
                0x30,
                0x330,
                3,
                &buffers[3],
                None,
                Some(&spans[0]),
                Some(&ranges[1]),
            ),
        ];
        let (table, offsets, buffers, leases, spans, ranges) =
            live_parts(items, 3, |r| usize::from(*r));
        assert_eq!(table, [0x10, 0x110, 0x20, 0x220, 0x30, 0x330]);
        assert_eq!(offsets, [1, 2, 3]);
        assert_eq!(buffers, [2, 3, 4]);
        assert_eq!(leases, [10]);
        assert_eq!(spans, [20]);
        assert_eq!(ranges, [30, 40]);
    }

    #[test]
    fn live_parts_holds_shared_slab_once_without_dropping_ranges() {
        let slab = 7u8;
        let spans = [10u8, 20];
        let items = [
            (
                false,
                0x10,
                0x110,
                1,
                &slab,
                None::<&u8>,
                None::<&u8>,
                Some(&spans[0]),
            ),
            (false, 0x20, 0x220, 2, &slab, None, None, Some(&spans[1])),
        ];
        let (table, offsets, buffers, _, _, spans) = live_parts(items, 2, |r| usize::from(*r));
        assert_eq!(table, [0x10, 0x110, 0x20, 0x220]);
        assert_eq!(offsets, [1, 2]);
        assert_eq!(buffers, [7]);
        assert_eq!(spans, [10, 20]);
    }

    #[test]
    fn updates_of_compacted_structures_write_no_compacted_size() {
        use super::{ALLOW_COMPACTION, takes_size};
        const ALLOW_UPDATE: u32 = 0x1;
        let flag_bits = ALLOW_UPDATE | ALLOW_COMPACTION;
        // A full build, and an update of a structure that may still be compacted: sized.
        assert!(takes_size(flag_bits, None, false));
        assert!(takes_size(flag_bits | 0x20, Some(true), false));
        // An update of a compacted structure: no size, unless the title asks for one.
        assert!(!takes_size(flag_bits | 0x20, Some(false), false));
        assert!(takes_size(flag_bits | 0x20, Some(false), true));
        // Never without ALLOW_COMPACTION.
        assert!(!takes_size(ALLOW_UPDATE, None, true));
    }

    #[test]
    fn unspanned_full_builds_are_bounded_by_the_title_range() {
        use super::build_room;
        assert_eq!(build_room(Some(4096), Some(8192)), Some(4096));
        assert_eq!(build_room(Some(4096), None), Some(4096));
        assert_eq!(build_room(None, Some(42_112)), Some(42_112));
        assert_eq!(build_room(None, Some(0)), Some(0));
        assert_eq!(build_room(None, None), None);
    }

    #[test]
    fn triangles_shader_hoists_transform_loads_and_compiles() {
        use super::{TRIANGLES, TRIANGLES_F32_I16_NOTF, compile_compute_blob};

        let loop_position = TRIANGLES
            .find("for (uint base_t = gid.x * 128u;")
            .expect("triangle loop present");
        let (before_loop, in_loop) = TRIANGLES.split_at(loop_position);
        assert!(before_loop.contains("if (transform != 0u && gid.x * 128u < triangles)"));
        assert!(before_loop.contains("groupshared uint gs[128u * 9u];"));
        assert_eq!(before_loop.matches("tf.Load4(").count(), 3);
        assert_eq!(in_loop.matches("tf.Load4(").count(), 0);
        assert!(in_loop.contains("outb.Store4("));

        // Compile both built-in cs_5_1 shaders via D3DCompile (-O3) to verify syntax and
        // register bindings without needing a GPU device.
        for (name, source) in [
            ("TRIANGLES", TRIANGLES),
            ("TRIANGLES_F32_I16_NOTF", TRIANGLES_F32_I16_NOTF),
        ] {
            let blob = compile_compute_blob(name, source)
                .unwrap_or_else(|| panic!("{name} shader failed to compile"));
            // SAFETY: valid COM blob returned by D3DCompile.
            assert!(unsafe { blob.GetBufferSize() } > 0, "{name} blob empty");
        }
    }

    #[test]
    fn scratch_ranges_follow_address_order_and_ignore_duplicate_starts() {
        use super::{ordered_scratch_addresses, scratch_range};
        let inputs = [0x5000, 0x1000, 0, 0x1100, 0x1000];
        let sorted = ordered_scratch_addresses(&inputs);
        assert_eq!(scratch_range(&sorted, 0x1000, 0x1000), 0x100);
        assert_eq!(scratch_range(&sorted, 0x1100, 0x200), 0x200);
        assert_eq!(scratch_range(&sorted, 0x5000, 0x800), 0x800);
        assert_eq!(inputs[0], 0x5000);
        assert!(matches!(
            ordered_scratch_addresses(&sorted),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn position_views_rebind_only_when_their_gpu_address_changes() {
        use super::changed_position_views;
        let mut previous = None;
        assert_eq!(
            changed_position_views(&mut previous, [0, 2, 3, 4]),
            [true; 4]
        );
        assert_eq!(
            changed_position_views(&mut previous, [0, 2, 3, 4]),
            [false; 4]
        );
        assert_eq!(
            changed_position_views(&mut previous, [0, 5, 3, 6]),
            [false, true, false, true]
        );
        assert_eq!(
            changed_position_views(&mut previous, [0, 5, 3, 6]),
            [false; 4]
        );
    }

    #[test]
    fn instance_dispatches_bind_once_and_wait_for_prior_work_or_a_reused_array() {
        use super::{InstanceBatch, InstanceWait};
        let mut instances = InstanceBatch::default();
        assert_eq!(
            instances.push(0x1000, false),
            (true, InstanceWait::PriorWork)
        );
        assert_eq!(instances.push(0x2000, true), (false, InstanceWait::None));
        assert_eq!(
            instances.push(0x1000, true),
            (false, InstanceWait::SameArray)
        );
        assert_eq!(instances.push(0x2000, true), (false, InstanceWait::None));
        assert_eq!(
            instances.push(0x2000, true),
            (false, InstanceWait::SameArray)
        );

        let mut with_decodes = InstanceBatch::default();
        assert_eq!(with_decodes.push(0x1000, true), (true, InstanceWait::None));
    }

    #[test]
    fn instance_upload_reuses_only_the_same_snapshot_and_retries_failure() {
        use super::instance_table;
        use std::sync::Arc;
        let first = Arc::new(1);
        let second = Arc::new(1);
        let mut cached = None;
        assert_eq!(
            instance_table(&mut cached, &first, |_| Some([16, 32])),
            Some([16, 32])
        );
        assert_eq!(
            instance_table(&mut cached, &first, |_| panic!("already uploaded")),
            Some([16, 32])
        );
        assert_eq!(instance_table(&mut cached, &second, |_| None), None);
        assert_eq!(
            instance_table(&mut cached, &first, |_| panic!(
                "failed upload did not replace it"
            )),
            Some([16, 32])
        );
        assert_eq!(
            instance_table(&mut cached, &second, |_| Some([48, 64])),
            Some([48, 64])
        );
    }

    #[test]
    fn builds_share_an_end_barrier_until_result_scratch_or_level_changes() {
        use super::BuildBatch;
        let mut batch = BuildBatch::default();
        assert!(!batch.push(false, 0x1000, 0x100, 0x8000, 0x100));
        assert!(!batch.push(false, 0x1100, 0x100, 0x8100, 0x100));
        assert!(batch.push(false, 0x1200, 0x100, 0x8180, 0x100));
        assert!(!batch.push(false, 0x1000, 0x100, 0x8000, 0x100));
        assert!(batch.push(false, 0x1000, 0x100, 0x9000, 0x100));
        assert!(batch.push(true, 0x2000, 0x100, 0xA000, 0x100));
        assert!(!batch.push(true, 0x2100, 0x100, 0xA100, 0x100));
        assert!(batch.push(false, 0x3000, 0x100, 0xB000, 0x100));
    }

    #[test]
    fn lean_barriers_default_on_and_parses_off() {
        use super::parse_lean_barriers;
        assert!(parse_lean_barriers(None));
        assert!(parse_lean_barriers(Some("1")));
        assert!(parse_lean_barriers(Some("on")));
        for off in ["0", " 0 ", "off", "false", "no"] {
            assert!(!parse_lean_barriers(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn tl_refit_plan_and_defaults_behave_conservatively() {
        use super::{Refit, refit_every_from, refit_on_from, refit_plan};
        assert!(!refit_on_from(None, false));
        assert!(refit_on_from(None, true));
        assert!(refit_on_from(Some("1"), false));
        assert!(!refit_on_from(Some("0"), true));
        assert_eq!(refit_every_from(None), 8);
        assert_eq!(refit_every_from(Some("0")), 1);

        let previous = Refit {
            count: 10,
            flags: 0x5,
            gpu: 0x1000,
            updates: 0,
            record_id: 0,
        };
        assert!(refit_plan(
            Some(previous),
            Some((true, true, 0x1000)),
            10,
            0x5,
            8
        ));
        assert!(!refit_plan(
            Some(previous),
            Some((true, true, 0x1000)),
            11,
            0x5,
            8
        ));
        assert!(!refit_plan(
            Some(Refit {
                updates: 7,
                ..previous
            }),
            Some((true, true, 0x1000)),
            10,
            0x5,
            8
        ));
        assert!(!refit_plan(
            Some(previous),
            Some((false, true, 0x1000)),
            10,
            0x5,
            8
        ));
    }

    #[test]
    fn static_copy_range_sharing_and_in_place_reuse_guard() {
        use super::{can_reuse_range_in_place, can_share_copy_range};
        assert!(can_share_copy_range(false, false));
        assert!(!can_share_copy_range(true, false));
        assert!(!can_share_copy_range(false, true));
        assert!(!can_share_copy_range(true, true));

        assert!(can_reuse_range_in_place(true, 256, 256));
        assert!(can_reuse_range_in_place(true, 512, 256));
        assert!(!can_reuse_range_in_place(false, 512, 256));
        assert!(!can_reuse_range_in_place(true, 128, 256));

        let raw_value = std::sync::Arc::new(super::Range {
            at: 0,
            len: 256,
            triangles: 4,
            array: false,
            span: None,
            owners: std::sync::atomic::AtomicUsize::new(0),
        });
        let source = super::RangeOwner::new(raw_value);
        assert!(source.is_exclusive());
        // Keep-alive clones (Live::ranges, TLAS, HostList::hold) do NOT break exclusivity.
        let keepalive_live = source.arc();
        let keepalive_list = source.arc();
        assert_eq!(std::sync::Arc::strong_count(&keepalive_live), 3);
        assert!(source.is_exclusive());
        // Sharing with a compacted/cloned BLAS breaks exclusivity for both owners -> COW.
        let compacted = source.share();
        assert!(!source.is_exclusive());
        assert!(!compacted.is_exclusive());
        drop(source);
        assert!(compacted.is_exclusive());
        drop((keepalive_live, keepalive_list, compacted));

        let (off0, tot0) = super::live_upload_layout(0, 0);
        assert_eq!((off0, tot0), (256, 512));
        let (off1, tot1) = super::live_upload_layout(100, 50);
        assert_eq!(off1 % 256, 0);
        assert!(off1 >= 100 * 8);
        assert_eq!(tot1 % 256, 0);
        assert!(tot1 >= off1 + 50 * 4);
    }

    #[test]
    fn decoded_ibs_match_checks_all_key_fields() {
        use super::{DecodedIbKey, decoded_ibs_match};
        let decoded_ib_key = DecodedIbKey {
            geom: 0,
            ib: 0x1000,
            indices: 96,
            swap: false,
            header: [5, 8],
        };
        let k1 = DecodedIbKey {
            geom: 1,
            ib: 0x2000,
            indices: 48,
            swap: true,
            header: [3, 4],
        };
        let entries = vec![(decoded_ib_key, 0), (k1, 256)];
        assert!(decoded_ibs_match(&entries, &[decoded_ib_key, k1]));
        assert!(!decoded_ibs_match(&entries, &[decoded_ib_key]));
        let mut difference = k1;
        difference.header = [3, 5];
        assert!(!decoded_ibs_match(&entries, &[decoded_ib_key, difference]));
        difference = k1;
        difference.ib = 0x3000;
        assert!(!decoded_ibs_match(&entries, &[decoded_ib_key, difference]));
        difference = k1;
        difference.indices = 45;
        assert!(!decoded_ibs_match(&entries, &[decoded_ib_key, difference]));
        difference = k1;
        difference.swap = false;
        assert!(!decoded_ibs_match(&entries, &[decoded_ib_key, difference]));
    }

    #[test]
    fn opt_out_flags_parse_defaults_and_disable_values() {
        use super::parse_opt_out;
        assert!(parse_opt_out(None));
        assert!(parse_opt_out(Some("1")));
        assert!(parse_opt_out(Some(" on ")));
        for off in [Some("0"), Some("off"), Some("FALSE"), Some("no")] {
            assert!(!parse_opt_out(off), "{off:?}");
        }
    }

    #[test]
    fn traversal_flags_sets_allow_data_access_on_all_blas_under_sm_6_10_only() {
        use super::{ALLOW_DATA_ACCESS, traversal_flags_with};
        const ALLOW_UPDATE: u32 = 0x1;
        const ALLOW_COMPACTION: u32 = 0x2;
        const FAST_TRACE: u32 = 0x4;
        const FAST_BUILD: u32 = 0x8;
        const PERFORM_UPDATE: u32 = 0x20;

        // SM 6.10 off: ALLOW_DATA_ACCESS never set.
        assert_eq!(
            traversal_flags_with(false, FAST_BUILD, true, true, false) & ALLOW_DATA_ACCESS,
            0
        );
        assert_eq!(
            traversal_flags_with(false, ALLOW_UPDATE, true, true, false) & ALLOW_DATA_ACCESS,
            0
        );
        assert_eq!(
            traversal_flags_with(true, FAST_TRACE, true, true, false) & ALLOW_DATA_ACCESS,
            0
        );

        // SM 6.10 on: every BLAS (static, compacted, updatable, perform-update) gets ALLOW_DATA_ACCESS.
        assert_eq!(
            traversal_flags_with(false, FAST_BUILD, true, true, true),
            FAST_TRACE | ALLOW_DATA_ACCESS
        );
        assert_eq!(
            traversal_flags_with(false, ALLOW_COMPACTION | FAST_TRACE, true, true, true),
            ALLOW_COMPACTION | FAST_TRACE | ALLOW_DATA_ACCESS
        );
        assert_eq!(
            traversal_flags_with(false, ALLOW_UPDATE | FAST_BUILD, true, true, true),
            ALLOW_UPDATE | FAST_BUILD | ALLOW_DATA_ACCESS
        );
        assert_eq!(
            traversal_flags_with(
                false,
                ALLOW_UPDATE | PERFORM_UPDATE | FAST_BUILD,
                true,
                true,
                true
            ),
            ALLOW_UPDATE | PERFORM_UPDATE | FAST_BUILD | ALLOW_DATA_ACCESS
        );
        // TLAS must NEVER receive ALLOW_DATA_ACCESS even if requested.
        assert_eq!(
            traversal_flags_with(true, FAST_TRACE, true, true, true),
            FAST_BUILD
        );
        assert_eq!(
            traversal_flags_with(true, FAST_TRACE, false, true, true),
            FAST_TRACE
        );
    }

    #[test]
    fn drain_idle_rt_spares_clears_empty_pools_cleanly() {
        let (released, raw_bytes) = super::drain_idle_rt_spares();
        assert_eq!(released.len(), 0);
        assert_eq!(raw_bytes, 0);
    }

    #[test]
    fn update_compatible_rejects_flag_and_geometry_mismatches() {
        use super::{
            D3D12_RAYTRACING_GEOMETRY_DESC, D3D12_RAYTRACING_GEOMETRY_DESC_0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_NONE, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC, D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32_FLOAT,
            geom_signature, update_compatible,
        };

        let make_triangle =
            |vcount, icount, ifmt, transform, flag_bits| D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: flag_bits,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        Transform3x4: transform,
                        IndexFormat: ifmt,
                        VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                        IndexCount: icount,
                        VertexCount: vcount,
                        IndexBuffer: 0,
                        VertexBuffer: Default::default(),
                    },
                },
            };

        let base_geom = [make_triangle(
            100,
            300,
            DXGI_FORMAT_R16_UINT,
            0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        )];
        let signature_base = geom_signature(false, 1, &base_geom);
        let existing = (false, true, 0x05, signature_base);

        assert!(update_compatible(existing, false, 0x25, signature_base));
        assert!(update_compatible(
            existing,
            false,
            0x25,
            geom_signature(false, 1, &base_geom)
        ));
        assert!(!update_compatible(existing, false, 0x29, signature_base));
        assert!(!update_compatible(existing, true, 0x25, signature_base));
        assert!(!update_compatible(
            (false, false, 0x05, signature_base),
            false,
            0x25,
            signature_base
        ));

        let difference_vcount = [make_triangle(
            101,
            300,
            DXGI_FORMAT_R16_UINT,
            0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        )];
        let difference_icount = [make_triangle(
            100,
            303,
            DXGI_FORMAT_R16_UINT,
            0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        )];
        let difference_ifmt = [make_triangle(
            100,
            300,
            DXGI_FORMAT_R32_UINT,
            0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        )];
        let difference_xform = [make_triangle(
            100,
            300,
            DXGI_FORMAT_R16_UINT,
            0x1000,
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        )];
        let difference_gflag = [make_triangle(
            100,
            300,
            DXGI_FORMAT_R16_UINT,
            0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
        )];
        for alt in [
            &difference_vcount,
            &difference_icount,
            &difference_ifmt,
            &difference_xform,
            &difference_gflag,
        ] {
            let signature = geom_signature(false, 1, alt);
            assert!(!update_compatible(existing, false, 0x25, signature));
        }

        let tlas_signature_10 = geom_signature(true, 10, &[]);
        let tlas_signature_11 = geom_signature(true, 11, &[]);
        assert!(update_compatible(
            (true, true, 0x01, tlas_signature_10),
            true,
            0x21,
            tlas_signature_10
        ));
        assert!(!update_compatible(
            (true, true, 0x01, tlas_signature_10),
            true,
            0x21,
            tlas_signature_11
        ));
    }

    #[test]
    fn pre_copy_uav_targets_includes_dest_and_positions_pool_without_duplicates() {
        use super::pre_copy_uav_targets;
        let (targets, length) = pre_copy_uav_targets(1u32, 2, Some(3));
        assert_eq!(&targets[..length], &[1, 2, 3]);
        let (targets, length) = pre_copy_uav_targets(1u32, 2, None);
        assert_eq!(&targets[..length], &[1, 2]);
        let (targets, length) = pre_copy_uav_targets(1u32, 1, Some(3));
        assert_eq!(&targets[..length], &[1, 3]);
        let (targets, length) = pre_copy_uav_targets(1u32, 1, None);
        assert_eq!(&targets[..length], &[1]);
    }

    #[test]
    fn block_backed_full_build_bounds_spanned_and_promoted_updates_with_checked_math() {
        use super::{check_build_bounds, checked_block_range, full_build_bounds_required};

        // Block-backed full builds (including failed updates promoted to full) always require
        // the current title range check; valid updates and non-block/slab builds keep semantics.
        assert!(full_build_bounds_required(true, false));
        assert!(!full_build_bounds_required(true, true));
        assert!(!full_build_bounds_required(false, false));
        assert!(!full_build_bounds_required(false, true));

        // Checked block range math: overflow, out-of-range, arena clamping, missing/stale.
        assert_eq!(
            checked_block_range(u64::MAX - 1024, 4096, u64::MAX - 512, true, 256),
            None
        );
        assert_eq!(
            checked_block_range(0x1000, 0x2000, 0x0800, true, 0x1000),
            None
        );
        assert_eq!(
            checked_block_range(0x1000, 0x2000, 0x3000, true, 0x1000),
            None
        );
        assert_eq!(
            checked_block_range(0x1000, 0x2000, 0x2800, true, 0x2000),
            Some(0x800)
        );
        assert_eq!(
            checked_block_range(0x1000, 0x2000, 0x1800, true, 0),
            Some(0)
        );
        assert_eq!(
            checked_block_range(0x1000, 0x2000, 0x1000, false, 0),
            Some(0x2000)
        );
        assert_eq!(
            checked_block_range(0x1000, 0x2000, 0x1400, false, 0),
            Some(0)
        );

        // Spanned full build clamped to min(span, title_range): exact fit passes, +1 byte fails,
        // and missing/stale allocation (title_range = 0) is refused even with a large span.
        assert_eq!(
            check_build_bounds(0x1_0000, 4096, Some(8192), Some(4096)),
            Ok(())
        );
        assert_eq!(
            check_build_bounds(0x1_0000, 4097, Some(8192), Some(4096)),
            Err(4096)
        );
        assert_eq!(
            check_build_bounds(0x1_0000, 256, Some(8192), Some(0)),
            Err(0)
        );

        // Checked destination-end arithmetic refuses u64 wrap-around even when writes <= room.
        assert_eq!(
            check_build_bounds(u64::MAX - 1023, 2048, Some(4096), Some(4096)),
            Err(4096)
        );

        // Failed update promoted to full (larger full size vs standing span & title range).
        assert_eq!(
            check_build_bounds(0x2_0000, 16_384, Some(8192), Some(12_288)),
            Err(8192)
        );
        assert_eq!(
            check_build_bounds(0x2_0000, 10_240, Some(12_288), Some(8192)),
            Err(8192)
        );

        // Valid in-place update (title_range = None) and slab build (both None) preserve semantics.
        assert_eq!(check_build_bounds(0x2_0000, 4096, Some(4096), None), Ok(()));
        assert_eq!(check_build_bounds(0x2_0000, 65_536, None, None), Ok(()));
    }

    #[test]
    fn oversized_blas_update_growth_promotes_to_slab_and_bounds_slab_count() {
        use super::{
            COMPACT_STATIC_MAX_BYTES, CompactEligibility, LOW_END_SLAB, SLAB, SlabPool,
            oversized_slab_capacity, oversized_spare_cap_for, partition_pending_compactions,
            pick_oversized_spare, promote_oversized_blas_to_slab, slab_alloc_size,
            update_needs_slab,
        };

        // Existing slab-backed BLAS stays in slab even after compaction shrinks its size <= room.
        assert!(update_needs_slab(false, true, 2_489_580, 1_500_000));
        assert!(update_needs_slab(false, false, 2_489_580, 4_963_876));
        assert!(!update_needs_slab(false, true, 0, 1_500_000));
        assert!(!update_needs_slab(true, true, 2_489_580, 4_963_876));

        // Oversized BLAS update promoted to full rebuild falls back to slab when title range is valid.
        let destination = 0x2_81f5_7700;
        let space_left = 2_489_580;
        let writes = 4_963_876;
        assert!(promote_oversized_blas_to_slab(
            false,
            destination,
            writes,
            None,
            Some(space_left)
        ));
        assert!(promote_oversized_blas_to_slab(
            false,
            destination,
            writes,
            Some(space_left),
            Some(space_left)
        ));
        // TLAS, stale/missing title range, and u64 wrap-around remain refused.
        assert!(!promote_oversized_blas_to_slab(
            true,
            destination,
            writes,
            None,
            Some(space_left)
        ));
        assert!(!promote_oversized_blas_to_slab(
            false,
            destination,
            writes,
            Some(space_left),
            Some(0)
        ));
        assert!(!promote_oversized_blas_to_slab(
            false,
            u64::MAX - 1023,
            2048,
            None,
            Some(4096)
        ));
        assert!(!promote_oversized_blas_to_slab(
            false,
            destination,
            1_000_000,
            None,
            Some(space_left)
        ));

        // Dedicated oversized slab capacity adds bounded growth headroom only for Staging.
        let cap_4m = oversized_slab_capacity(writes, SLAB);
        assert!(cap_4m > writes && cap_4m <= 6 << 20);
        let cap_2m = oversized_slab_capacity(writes, LOW_END_SLAB);
        assert!(cap_2m > writes && cap_2m <= 6 << 20);
        assert_eq!(
            slab_alloc_size(SlabPool::Staging, writes.next_multiple_of(256), SLAB),
            (cap_4m, true)
        );
        // Compact pool uses exact length with zero padding on both low-end (2 MiB) and 5090 (4 MiB).
        let compact_low = (1536u64 << 10).next_multiple_of(256);
        assert_eq!(
            slab_alloc_size(SlabPool::Compact, compact_low, LOW_END_SLAB),
            (compact_low, true)
        );
        let compact_high = (5u64 << 20).next_multiple_of(256);
        assert_eq!(
            slab_alloc_size(SlabPool::Compact, compact_high, SLAB),
            (compact_high, true)
        );
        // Low-end (<10 GiB) retains zero oversized spares (matches ebe9722); >=10 GiB keeps up to 4.
        assert_eq!(oversized_spare_cap_for(8 << 30), 0);
        assert_eq!(oversized_spare_cap_for(16 << 30), 4);
        // Keeping Lease.len exact (separate from Lease.room) preserves compaction eligibility
        // for 14.3-16 MiB staging BLASes even though their padded backing room exceeds 16 MiB.
        let near_cap_request = 15u64 << 20;
        let (padded_room, dedicated) = slab_alloc_size(SlabPool::Staging, near_cap_request, SLAB);
        assert!(dedicated && padded_room > COMPACT_STATIC_MAX_BYTES);
        let keep_alive = std::sync::Arc::new((near_cap_request, padded_room));
        let mut waiting = std::collections::VecDeque::from([(
            0x5000u64,
            std::sync::Arc::downgrade(&keep_alive),
            1u64,
        )]);
        let (prepared, remainder) = partition_pending_compactions(
            &mut waiting,
            |pair| pair.0,
            |_, _, _| CompactEligibility::Ready(0x1_0000, near_cap_request),
        );
        assert_eq!(
            prepared.len(),
            1,
            "15 MiB staging BLAS must remain compact-eligible via exact lease.len"
        );
        assert!(remainder.is_empty());

        // Simulate 60 frames of a dynamic oversized BLAS growing, rebuilding, and cycling through
        // spare reuse; total fresh slabs created must stay strictly bounded (no per-frame storm).
        let mut live_cap: Option<u64> = None;
        let mut spares: Vec<u64> = Vec::new();
        let mut slabs_made = 0u32;
        for frame in 0..60u64 {
            let need = if frame < 20 {
                writes + frame * 16_384
            } else if frame < 40 {
                writes + 1_500_000 + (frame - 20) * 8_192
            } else {
                writes + (frame - 40) * 8_192
            };
            if frame == 40
                && let Some(previous) = live_cap.take()
            {
                spares.push(previous);
            }
            if live_cap.is_some_and(|limit| limit >= need) {
                continue;
            }
            if let Some(previous) = live_cap.take() {
                spares.push(previous);
            }
            let reused = pick_oversized_spare(&spares, need, |&limit| limit)
                .map(|index| spares.swap_remove(index));
            let limit = match reused {
                Some(limit) => limit,
                None => {
                    slabs_made += 1;
                    oversized_slab_capacity(need, SLAB)
                }
            };
            live_cap = Some(limit);
        }
        assert!(
            slabs_made <= 3,
            "expected bounded oversized slabs across 60 frames, got {slabs_made}"
        );
    }

    #[test]
    fn refused_blas_propagates_only_to_snapshot_dependent_tlas_by_job_index() {
        use super::{
            Slots, live_table_contains_any, plan_size_slots, strip_dependent_tlas_builds_by_index,
        };

        let (slots, total) = plan_size_slots(&[true, false, true, false, true]);
        assert_eq!(total, 3);
        assert_eq!(slots, vec![Some(0), None, Some(1), None, Some(2)]);

        // Sorted Live::table pairs: (title_addr, gpu_addr)
        let snap_has_refused = [0x1000u64, 0xA000, 0x2000, 0xB000, 0x4000, 0xD000];
        let snap_unrelated = [0x1000u64, 0xA000, 0x4000, 0xD000];
        assert!(live_table_contains_any(&snap_has_refused, &[0x2000]));
        assert!(!live_table_contains_any(&snap_unrelated, &[0x2000]));
        assert!(!live_table_contains_any(&[], &[0x2000]));

        // Batch with repeated TLAS destination 0x9000:
        // 0=BLAS, 1=dependent TLAS@0x9000, 2=unrelated TLAS@0x8000, 3=empty TLAS@0x9000.
        let mut descriptors = vec![(10u32, 0usize), (20, 1), (30, 2), (40, 3)];
        let mut memory = vec![100u64, 200, 300, 400];
        let mut statistics = vec![(0usize, false), (1, false), (1, false), (1, false)];
        let mut tops = vec!["tlas_dep_9000", "tlas_unrel_8000", "tlas_empty_9000"];
        let mut top_index = vec![1usize, 2, 3];

        let stripped = strip_dependent_tlas_builds_by_index(
            |k| k == 1,
            &mut descriptors,
            &mut memory,
            &mut statistics,
            &mut tops,
            &mut top_index,
        );
        assert_eq!(stripped, vec![1]);
        assert_eq!(descriptors, vec![(10, 0), (30, 2), (40, 3)]);
        assert_eq!(memory, vec![100, 300, 400]);
        assert_eq!(statistics.len(), 3);
        // Only job 1's top entry is dropped; job 3 (same dest 0x9000) and job 2 survive intact.
        assert_eq!(tops, vec!["tlas_unrel_8000", "tlas_empty_9000"]);
        assert_eq!(top_index, vec![2, 3]);

        // Forward order (0=stripped@0x9000, 1=empty survivor@0x9000): owner is Some(1) -> must NOT evict.
        let mut owner_forward: std::collections::HashMap<u64, Option<usize>> =
            std::collections::HashMap::new();
        owner_forward.insert(0x9000, Some(1));
        let evicted_forward =
            super::apply_stripped_map_ownership(&[0], |_| 0x9000, &mut owner_forward);
        assert!(evicted_forward.is_empty());
        assert_eq!(owner_forward.get(&0x9000), Some(&Some(1)));

        // Reversed order (0=empty survivor@0x9000, 1=stripped@0x9000): owner is Some(1) -> MUST evict.
        let mut owner_rev: std::collections::HashMap<u64, Option<usize>> =
            std::collections::HashMap::new();
        owner_rev.insert(0x9000, Some(1));
        let evicted_rev = super::apply_stripped_map_ownership(&[1], |_| 0x9000, &mut owner_rev);
        assert_eq!(evicted_rev, vec![0x9000]);
        assert_eq!(owner_rev.get(&0x9000), Some(&None));

        // Dependent PERFORM_UPDATE chain (job 0 -> job 1 -> job 2): stripping producer 0 strips 1 and 2.
        let update_producer = [None, Some(0), Some(1), None];
        let mut strip_set: std::collections::HashSet<usize> = [0].into_iter().collect();
        super::expand_stripped_dependents(&update_producer, &mut strip_set);
        assert!(strip_set.contains(&0));
        assert!(strip_set.contains(&1));
        assert!(strip_set.contains(&2));
        assert!(!strip_set.contains(&3));

        // Pending-publication tokens cancel cleanly without retaining ended addresses,
        // and per-registration handle tokens prevent A -> B -> A stale removal.
        let mut hs = Slots::default();
        hs.cancel_pending(0xDEAD);
        assert!(
            hs.pending.is_empty(),
            "cancelling unscheduled address must not insert"
        );
        let tok1 = hs.schedule_pending(0x9000);
        hs.cancel_pending(0x9000);
        assert!(!hs.take_pending(0x9000, tok1));
        assert!(hs.pending.is_empty());
        let tok2 = hs.schedule_pending(0x9000);
        assert!(hs.take_pending(0x9000, tok2));
        assert!(hs.pending.is_empty());

        // Chunked snapshot with entries > 0 and omitted CPU table conservatively triggers regen,
        // while a truly empty snapshot (entries == 0) does not.
        assert!(super::live_may_contain_any(4, &[], &[0x1000]));
        assert!(!super::live_may_contain_any(0, &[], &[0x1000]));
        assert!(super::live_may_contain_any(
            2,
            &[0x1000, 0xAAAA, 0x2000, 0xBBBB],
            &[0x2000]
        ));
        assert!(!super::live_may_contain_any(
            2,
            &[0x1000, 0xAAAA, 0x2000, 0xBBBB],
            &[0x3000]
        ));

        // Future BLAS refusal after an earlier live TLAS must NOT pre-evict before Phase B.
        let batch_earlier_tlas = [(0x9000, true), (0x1000, false), (0x9001, true)];
        let refused_1 = [false, true, false];
        assert!(!super::should_pre_evict_refused(
            batch_earlier_tlas.into_iter(),
            &refused_1,
            1
        ));
        // Without an earlier live TLAS, pre-eviction is allowed.
        let batch_no_earlier = [(0x1000, false), (0x9000, true)];
        let refused_0 = [true, false];
        assert!(super::should_pre_evict_refused(
            batch_no_earlier.into_iter(),
            &refused_0,
            0
        ));

        // Regenerated full TLAS producer strips any subsequent same-batch update targeting it.
        let prod_regen = [None, None, Some(1), Some(2)];
        let regen_full: std::collections::HashSet<usize> = [1].into_iter().collect();
        let mut strip_regen: std::collections::HashSet<usize> = std::collections::HashSet::new();
        super::strip_updates_of_regenerated_producers(&prod_regen, &regen_full, &mut strip_regen);
        super::expand_stripped_dependents(&prod_regen, &mut strip_regen);
        assert!(!strip_regen.contains(&1));
        assert!(strip_regen.contains(&2));
        assert!(strip_regen.contains(&3));

        // Earlier successful post-build must not republish over a later refused post destination,
        // whereas a later successful job after an earlier refusal may publish.
        let mut post_ref = std::collections::BTreeMap::new();
        super::record_post_refusals(&mut post_ref, &[0x7000], 2);
        assert!(!super::post_publication_allowed(&post_ref, 0x7000, 0));
        assert!(!super::post_publication_allowed(&post_ref, 0x7000, 2));
        assert!(super::post_publication_allowed(&post_ref, 0x7000, 3));
        assert!(super::post_publication_allowed(&post_ref, 0x7008, 0));

        // Discarded recording cancels its own REFITS + pending tokens while preserving newer owners.
        let rec1 = super::alloc_record_id();
        let rec2 = super::alloc_record_id();
        super::refit_note(
            0xF100,
            Some(super::Refit {
                count: 1,
                flags: 1,
                gpu: 0xAA,
                updates: 0,
                record_id: rec1,
            }),
        );
        super::refit_note(
            0xF200,
            Some(super::Refit {
                count: 1,
                flags: 1,
                gpu: 0xBB,
                updates: 0,
                record_id: rec2,
            }),
        );
        let (tok_d1, tok_d2) = {
            let mut heap_slots_result = super::heap_slots();
            let or_insert_with = heap_slots_result.get_or_insert_with(Slots::default);
            (
                or_insert_with.schedule_pending(0xF100),
                or_insert_with.schedule_pending(0xF200),
            )
        };
        // Independent recordings cannot select an unsubmitted provisional source for update/refit;
        // same recording or submitted source is allowed.
        assert!(!super::is_update_source_ready(rec1, false, rec2));
        assert!(super::is_update_source_ready(rec1, false, rec1));
        assert!(super::is_update_source_ready(rec1, true, rec2));

        {
            let _unsubmitted = super::UnsubmittedCancel {
                submitted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                record_id: rec1,
                dests: vec![],
                refit_dests: vec![0xF100, 0xF200],
                pending_tokens: vec![(0xF100, tok_d1)],
                post_slots: vec![],
                restore_committed: std::sync::Mutex::new(std::collections::HashMap::new()),
            };
        }
        assert!(
            super::refit_get(0xF100).is_none(),
            "discarded recording must remove its own REFIT"
        );
        assert_eq!(
            super::refit_get(0xF200).map(|item| item.record_id),
            Some(rec2),
            "newer REFIT owner must survive"
        );
        {
            let mut heap_slots_result = super::heap_slots();
            let or_insert_with = heap_slots_result.get_or_insert_with(Slots::default);
            assert!(
                !or_insert_with.take_pending(0xF100, tok_d1),
                "discarded pending token must be cancelled"
            );
            assert!(
                or_insert_with.take_pending(0xF200, tok_d2),
                "unrelated pending token must survive"
            );
        }
        super::refit_note(0xF200, None);

        hs.register_handle(1, 0x1111, 0xA000, None);
        let old_tok = hs.by_handle[&0x1111].1;
        // Rebind A -> B -> A
        hs.register_handle(1, 0x1111, 0xB000, None);
        hs.register_handle(1, 0x1111, 0xA000, None);
        let new_tok = hs.by_handle[&0x1111].1;
        assert_ne!(old_tok, new_tok);
        assert!(hs.remove_stale_handle(0x1111, 0xA000, old_tok).is_none());
        assert_eq!(hs.by_handle.get(&0x1111).map(|item| item.1), Some(new_tok));

        // Deferred SwapShown matches build_gen cleanly without mutating unrelated generations.
        let gen_a = super::BUILD_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let gen_b = super::BUILD_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        assert!(gen_b > gen_a);
        // Dropping SwapShown for a destination not in HEAP_SLOTS/MAP is a safe no-op.
        drop(super::SwapShown {
            dest: 0xDEAD_BEEF_0000,
            gpu: 0x1000,
            span: None,
            holds: None,
            build_gen: gen_a,
        });
    }

    #[test]
    fn owned_compaction_waits_for_the_exact_producer_fence_before_reading() {
        use super::{CompactEligibility, QueueFence, classify_owned_compaction};
        use crate::queues::{COMPUTE, GRAPHICS};
        use std::cell::Cell;

        let reads = Cell::new(0);
        let producer = QueueFence {
            queue: COMPUTE,
            value: 41,
        };
        let classify = |generation, current, submitted, compute_done| {
            let mut completed = [0; 2];
            completed[GRAPHICS] = 99;
            completed[COMPUTE] = compute_done;
            classify_owned_compaction(
                generation,
                current,
                submitted,
                |f| f.reached(|q| completed[q]),
                3840,
                || {
                    reads.set(reads.get() + 1);
                    // A nonzero value can be visible before the producer retires.
                    1000
                },
            )
        };
        assert_eq!(classify(8, 8, None, 99), CompactEligibility::Waiting);
        assert_eq!(
            classify(8, 8, Some(producer), 40),
            CompactEligibility::Waiting
        );
        assert_eq!(
            classify(8, 8, Some(producer), u64::MAX),
            CompactEligibility::Waiting
        );
        assert_eq!(
            classify(u64::MAX, 1, Some(producer), 41),
            CompactEligibility::Discard
        );
        assert_eq!(
            classify(8, 9, Some(producer), 41),
            CompactEligibility::Discard
        );
        assert_eq!(reads.get(), 0);
        assert_eq!(
            classify(8, 8, Some(producer), 41),
            CompactEligibility::Ready(8, 1024)
        );
        assert_eq!(reads.get(), 1);
    }

    #[test]
    fn compaction_threshold_uses_the_aligned_result_and_skips_updateable_blas() {
        use super::{
            CompactEligibility, QueueFence, classify_owned_compaction, static_compactable,
        };
        let classify = |source, raw_value| {
            classify_owned_compaction(
                8,
                8,
                Some(QueueFence {
                    queue: crate::queues::GRAPHICS,
                    value: 1,
                }),
                |_| true,
                source,
                || raw_value,
            )
        };
        assert_eq!(classify(4096, 3072), CompactEligibility::Ready(8, 3072));
        assert_eq!(classify(4096, 3073), CompactEligibility::Discard);
        assert_eq!(
            classify(20 * 1024, 18 * 1024),
            CompactEligibility::Ready(8, 18 * 1024)
        );
        assert_eq!(
            classify(20 * 1024, 18 * 1024 + 1),
            CompactEligibility::Discard
        );
        assert_eq!(classify(4096, u64::MAX), CompactEligibility::Discard);
        assert!(static_compactable(false, false, true));
        assert!(
            !static_compactable(false, true, true),
            "ALLOW_UPDATE keeps its original placement"
        );
        assert!(!static_compactable(true, false, true));
    }

    #[test]
    fn static_compaction_pass_caps_source_bytes_and_count() {
        use super::{COMPACT_STATIC_MAX_COUNT, CompactEligibility, partition_pending_compactions};
        use std::collections::VecDeque;
        use std::sync::Arc;

        for (size, expected) in [(1u64 << 20, 16), (4096, COMPACT_STATIC_MAX_COUNT)] {
            let leases: Vec<_> = (0..80).map(|_| Arc::new(size)).collect();
            let mut waiting: VecDeque<_> = leases
                .iter()
                .enumerate()
                .map(|(index, lease)| (index as u64, Arc::downgrade(lease), 1))
                .collect();
            let (prepared, remainder) = partition_pending_compactions(
                &mut waiting,
                |size| *size,
                |_, _, generation| CompactEligibility::Ready(generation, 2048),
            );
            assert_eq!(prepared.len(), expected);
            assert_eq!(remainder.len(), leases.len() - expected);
        }
    }

    #[test]
    fn static_compaction_publishes_after_execute_and_retires_sources_after_fence() {
        use super::{
            CompactCommitOutcome, CompactEligibility, CompactPending, PendingCompact,
            allocate_compact_copies, apply_compact_entries, partition_pending_compactions,
            take_ready_compactions,
        };
        use std::collections::{BTreeMap, VecDeque};
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicU32, AtomicUsize, Ordering},
        };

        #[derive(Debug)]
        struct FakeLease {
            id: u64,
            gpu: u64,
            len: u64,
            compacting: AtomicU32,
            drops: Arc<AtomicUsize>,
        }
        impl Drop for FakeLease {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::Relaxed);
            }
        }
        struct FakeStruct {
            top: bool,
            lease: Arc<FakeLease>,
            record_id: u64,
            compactable: bool,
            submitted: bool,
            compacted_len: Option<u64>,
        }

        static TEST_REQUEUE: Mutex<VecDeque<PendingCompact<FakeLease>>> =
            Mutex::new(VecDeque::new());
        fn test_requeue(entries: Vec<PendingCompact<FakeLease>>) {
            TEST_REQUEUE.lock().unwrap().extend(entries);
        }
        fn test_unmark(lease: &FakeLease) {
            lease.compacting.fetch_sub(1, Ordering::AcqRel);
        }

        let new_drops = Arc::new(AtomicUsize::new(0));
        let old_drops = Arc::new(AtomicUsize::new(0));
        let make_lease = |identifier, gpu, length, drops: &Arc<AtomicUsize>| FakeLease {
            id: identifier,
            gpu,
            len: length,
            compacting: AtomicU32::new(0),
            drops: drops.clone(),
        };

        // 1. Normal submit-and-commit swap + deduplication + C-4 MAP=None preservation.
        {
            let queue: Mutex<VecDeque<PendingCompact<FakeLease>>> = Mutex::new(VecDeque::new());
            let old_l = Arc::new(make_lease(1, 0x1000, 4096, &old_drops));
            let mut b_tree_map: BTreeMap<u64, FakeStruct> = BTreeMap::new();
            b_tree_map.insert(
                0xA000,
                FakeStruct {
                    top: false,
                    lease: old_l.clone(),
                    record_id: 42,
                    compactable: true,
                    submitted: true,
                    compacted_len: Some(1024),
                },
            );
            // Push duplicate pending entry to verify F2 deduplication.
            queue
                .lock()
                .unwrap()
                .push_back((0xA000, Arc::downgrade(&old_l), 42));
            queue
                .lock()
                .unwrap()
                .push_back((0xA000, Arc::downgrade(&old_l), 42));

            // Early exit when MAP is None must preserve the pending queue (C-4).
            let none_ready = take_ready_compactions(&queue, |_| None);
            assert!(none_ready.is_empty());
            assert_eq!(queue.lock().unwrap().len(), 2);

            let prepared = take_ready_compactions(&queue, |waiting| {
                Some(partition_pending_compactions(
                    waiting,
                    |l| l.len,
                    |location, current, expected_generation| {
                        let Some(s) = b_tree_map.get(&location).filter(|item| {
                            !item.top
                                && item.compactable
                                && item.record_id == expected_generation
                                && Arc::ptr_eq(&item.lease, current)
                        }) else {
                            return CompactEligibility::Discard;
                        };
                        if !s.submitted {
                            return CompactEligibility::Waiting;
                        }
                        match s.compacted_len {
                            Some(compacted_length) if compacted_length + 256 <= current.len => {
                                CompactEligibility::Ready(s.record_id, compacted_length)
                            }
                            Some(_) => CompactEligibility::Discard,
                            None => CompactEligibility::Waiting,
                        }
                    },
                ))
            });
            assert_eq!(
                prepared.len(),
                1,
                "F2: duplicate pending (dest, lease) must be deduplicated"
            );
            let copies = allocate_compact_copies(prepared, &queue, |length| {
                Some(make_lease(2, 0x2000, length, &new_drops))
            });
            assert_eq!(copies.len(), 1);
            copies[0].1.compacting.fetch_add(1, Ordering::AcqRel);
            assert_eq!(old_l.compacting.load(Ordering::Acquire), 1);
            // Still on old_l at record time!
            assert_eq!(b_tree_map[&0xA000].lease.id, 1);

            let waiting = CompactPending::new(copies, test_requeue, test_unmark);
            assert_eq!(
                b_tree_map[&0xA000].lease.id, 1,
                "recording cannot publish the target"
            );
            let mut bottoms = 0usize;
            let mut is_dirty = Vec::new();
            let mut fence_retirement = Vec::new();
            // The submitter takes the recorded leases only after execute succeeds.
            apply_compact_entries(
                waiting.take_for_submit(),
                |location, expected_old, expected_rec, new_l| {
                    let get_mut_result = b_tree_map.get_mut(&location).expect("standing BLAS");
                    assert!(
                        Arc::ptr_eq(&get_mut_result.lease, expected_old)
                            && get_mut_result.record_id == expected_rec
                            && get_mut_result.submitted
                    );
                    let previous = std::mem::replace(&mut get_mut_result.lease, new_l);
                    get_mut_result.compactable = false;
                    get_mut_result.compacted_len = None;
                    is_dirty.push(location);
                    (CompactCommitOutcome::Swapped, Some(previous))
                },
                |n| bottoms += n,
                |_| {},
                |leases| fence_retirement = leases,
            );
            assert_eq!(b_tree_map[&0xA000].lease.id, 2);
            assert_eq!(b_tree_map[&0xA000].lease.gpu, 0x2000);
            assert!(!b_tree_map[&0xA000].compactable);
            assert_eq!(old_l.compacting.load(Ordering::Acquire), 1);
            assert_eq!(bottoms, 1);
            assert_eq!(is_dirty, vec![0xA000]);
            test_unmark(&old_l);
            drop(old_l);
            assert_eq!(old_drops.load(Ordering::Relaxed), 0);
            drop(fence_retirement);
            assert_eq!(old_drops.load(Ordering::Relaxed), 1);
        }

        // 2. Unsubmitted list discard: releases unused target lease, unmarks compacting, re-queues source.
        {
            TEST_REQUEUE.lock().unwrap().clear();
            let before_new_drops = new_drops.load(Ordering::Relaxed);
            let old_l = Arc::new(make_lease(10, 0x10000, 4096, &old_drops));
            let new_l = Arc::new(make_lease(11, 0x20000, 1024, &new_drops));
            old_l.compacting.fetch_add(1, Ordering::AcqRel);
            {
                let _unsubmitted = CompactPending::new(
                    vec![(0xB000, old_l.clone(), 55, new_l)],
                    test_requeue,
                    test_unmark,
                );
            }
            assert_eq!(
                old_l.compacting.load(Ordering::Acquire),
                0,
                "discard must unmark compacting"
            );
            assert_eq!(
                new_drops.load(Ordering::Relaxed),
                before_new_drops + 1,
                "discarded unsubmitted compaction must release unused target lease"
            );
            let requeued: Vec<(u64, u64, u64)> = TEST_REQUEUE
                .lock()
                .unwrap()
                .drain(..)
                .filter_map(|(location, w, generation)| {
                    w.upgrade().map(|item| (location, item.id, generation))
                })
                .collect();
            assert_eq!(
                requeued,
                vec![(0xB000, 10, 55)],
                "source entry must be re-queued on discard"
            );
        }

        // 3. Interleaved BLAS rebuilds before land:
        //    (a) committed new-lease rebuild, (b) provisional rebuild, AND
        //    (c) same-Arc<Lease> in-place rehydrate with newer record_id -> all rejected safely!
        {
            let before_new_drops = new_drops.load(Ordering::Relaxed);
            let old_l = Arc::new(make_lease(20, 0x30000, 4096, &old_drops));
            let stale_new = Arc::new(make_lease(21, 0x31000, 1024, &new_drops));
            let rebuilt_l = Arc::new(make_lease(22, 0x32000, 4096, &old_drops));
            let old_prov = Arc::new(make_lease(23, 0x33000, 4096, &old_drops));
            let stale_prov_new = Arc::new(make_lease(24, 0x34000, 1024, &new_drops));
            let prov_l = Arc::new(make_lease(25, 0x35000, 4096, &old_drops));
            let same_arc_l = Arc::new(make_lease(26, 0x36000, 4096, &old_drops));
            let same_arc_new = Arc::new(make_lease(27, 0x37000, 1024, &new_drops));

            let mut b_tree_map: BTreeMap<u64, FakeStruct> = BTreeMap::new();
            b_tree_map.insert(
                0xC000,
                FakeStruct {
                    top: false,
                    lease: rebuilt_l.clone(),
                    record_id: 200,
                    compactable: true,
                    submitted: true,
                    compacted_len: Some(2048),
                },
            );
            b_tree_map.insert(
                0xC100,
                FakeStruct {
                    top: false,
                    lease: prov_l.clone(),
                    record_id: 201,
                    compactable: true,
                    submitted: false,
                    compacted_len: None,
                },
            );
            // F1: exact same Arc<Lease> reused in place, but record_id advanced 100 -> 202!
            b_tree_map.insert(
                0xC200,
                FakeStruct {
                    top: false,
                    lease: same_arc_l.clone(),
                    record_id: 202,
                    compactable: true,
                    submitted: true,
                    compacted_len: Some(2048),
                },
            );

            let mut bottoms = 0usize;
            let mut prov_requeued = Vec::new();
            apply_compact_entries(
                vec![
                    (0xC000, old_l.clone(), 98, stale_new),
                    (0xC100, old_prov.clone(), 99, stale_prov_new),
                    (0xC200, same_arc_l.clone(), 100, same_arc_new),
                ],
                |location, expected_old, expected_rec, new_l| {
                    let Some(s) = b_tree_map.get_mut(&location) else {
                        return (CompactCommitOutcome::SkippedStale, Some(new_l));
                    };
                    if !s.top
                        && s.compactable
                        && s.record_id == expected_rec
                        && s.submitted
                        && Arc::ptr_eq(&s.lease, expected_old)
                    {
                        let previous = std::mem::replace(&mut s.lease, new_l);
                        (CompactCommitOutcome::Swapped, Some(previous))
                    } else if !s.top && !s.submitted {
                        (CompactCommitOutcome::RequeueProvisional, Some(new_l))
                    } else {
                        (CompactCommitOutcome::SkippedStale, Some(new_l))
                    }
                },
                |n| bottoms += n,
                |p| prov_requeued = p,
                drop,
            );
            assert_eq!(bottoms, 0, "stale compactions must not bump BOTTOMS");
            assert_eq!(
                b_tree_map[&0xC000].lease.id, 22,
                "committed rebuild must survive"
            );
            assert_eq!(
                b_tree_map[&0xC100].lease.id, 25,
                "provisional rebuild must survive"
            );
            assert_eq!(
                b_tree_map[&0xC200].lease.id, 26,
                "F1: same-Arc rehydrate with newer record_id must survive"
            );
            assert_eq!(
                new_drops.load(Ordering::Relaxed),
                before_new_drops + 3,
                "all three unused compacted leases must be released"
            );
            assert_eq!(prov_requeued.len(), 1);
            assert_eq!(prov_requeued[0].0, 0xC100);
            assert_eq!(prov_requeued[0].1.upgrade().map(|item| item.id), Some(23));
        }

        // 4. `Lease::take` partial-exhaustion re-queue (C-4):
        {
            let queue: Mutex<VecDeque<PendingCompact<FakeLease>>> = Mutex::new(VecDeque::new());
            let leases: Vec<Arc<FakeLease>> = (0..4u64)
                .map(|index| {
                    Arc::new(make_lease(
                        100 + index,
                        0x50000 + index * 0x1000,
                        4096,
                        &old_drops,
                    ))
                })
                .collect();
            let prepared: Vec<(u64, Arc<FakeLease>, u64, u64)> = leases
                .iter()
                .enumerate()
                .map(|(index, this_lease)| {
                    (
                        0xD000 + (index as u64) * 0x100,
                        this_lease.clone(),
                        300 + index as u64,
                        1024,
                    )
                })
                .collect();
            let mut grants_left = 2usize;
            let copies = allocate_compact_copies(prepared, &queue, |length| {
                if grants_left == 0 {
                    return None;
                }
                grants_left -= 1;
                Some(make_lease(
                    200 + grants_left as u64,
                    0x60000,
                    length,
                    &new_drops,
                ))
            });
            assert_eq!(copies.len(), 2);
            let remaining: Vec<u64> = queue
                .lock()
                .unwrap()
                .iter()
                .map(|(location, _, _)| *location)
                .collect();
            assert_eq!(
                remaining,
                vec![0xD200, 0xD300],
                "failed entry and all subsequent ready entries must be re-queued"
            );
        }
    }

    #[test]
    fn same_batch_rebuild_invalidates_decoded_ib_reuse_while_valid_update_reuses() {
        use super::{
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO, D3D12_RAYTRACING_GEOMETRY_DESC,
            D3D12_RAYTRACING_GEOMETRY_DESC_0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC, D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32G32B32_FLOAT, DecodedIbKey, Job, geom_signature,
            reusable_decoded_ibs_entry,
        };
        use std::collections::BTreeMap;

        let make_triangle = |vcount, icount| D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: 0,
                    IndexFormat: DXGI_FORMAT_R16_UINT,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: icount,
                    VertexCount: vcount,
                    IndexBuffer: 0,
                    VertexBuffer: Default::default(),
                },
            },
        };
        let make_job = |destination,
                        top,
                        flag_bits,
                        geom: D3D12_RAYTRACING_GEOMETRY_DESC,
                        with_decode: bool| Job {
            dest: destination,
            top,
            flags: flag_bits,
            count: 1,
            geometries: vec![geom],
            decodes: if with_decode {
                vec![(0, (0x5000, 0), 10, false)]
            } else {
                Vec::new()
            },
            decode_keys: if with_decode {
                vec![DecodedIbKey {
                    geom: 0,
                    ib: 0x5000,
                    indices: 30,
                    swap: false,
                    header: [0, 0],
                }]
            } else {
                Vec::new()
            },
            cached_ibs: None,
            positions: Vec::new(),
            transforms: Vec::new(),
            instances: None,
            array: None,
            info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default(),
            block: None,
            span: None,
            scratch: None,
            scratch_buffer: None,
            posts: Vec::new(),
            early_refused: false,
            own_compaction: false,
            ptlas_fallback: false,
            unplaced: false,
            #[cfg(feature = "diagnostics")]
            sources: Vec::new(),
            #[cfg(feature = "diagnostics")]
            described: Vec::new(),
        };

        let geom = make_triangle(64, 30);
        let signature = geom_signature(false, 1, &[geom]);
        // Entry format: ((top, updatable, build_flags, geom_sig), submitted, decoded_id)
        let mut standing_map: BTreeMap<u64, ((bool, bool, u32, u64), bool, u32)> = BTreeMap::new();
        standing_map.insert(0xA000, ((false, true, 0x05, signature), true, 77));
        standing_map.insert(0xB000, ((false, true, 0x05, signature), true, 88));
        standing_map.insert(0xC000, ((false, true, 0x05, signature), false, 99));

        // 1. Same-batch rebuild -> update at 0xA000 must NOT reuse pre-batch decoded IBs.
        let same_dest_batch = [
            make_job(0xA000, false, 0x05, geom, true),
            make_job(0xA000, false, 0x25, geom, true),
        ];
        assert_eq!(
            reusable_decoded_ibs_entry(
                Some(&standing_map),
                &same_dest_batch,
                0,
                |e| e.0,
                |e| e.1,
                |e| Some(e.2)
            ),
            None
        );
        assert_eq!(
            reusable_decoded_ibs_entry(
                Some(&standing_map),
                &same_dest_batch,
                1,
                |e| e.0,
                |e| e.1,
                |e| Some(e.2)
            ),
            None
        );

        // 2. Rebuild at 0xB000 followed by compatible update at 0xA000 (submitted producer) validly reuses 0xA000's cache.
        let other_dest_batch = [
            make_job(0xB000, false, 0x05, geom, true),
            make_job(0xA000, false, 0x25, geom, true),
        ];
        assert_eq!(
            reusable_decoded_ibs_entry(
                Some(&standing_map),
                &other_dest_batch,
                1,
                |e| e.0,
                |e| e.1,
                |e| Some(e.2)
            ),
            Some(77)
        );

        // 3. P0-RT1: Provisional (unsubmitted) producer at 0xC000 must NOT allow cross-recording decoded-IB reuse;
        //    once producer submits, reuse becomes eligible.
        let provisional_batch = [make_job(0xC000, false, 0x25, geom, true)];
        assert_eq!(
            reusable_decoded_ibs_entry(
                Some(&standing_map),
                &provisional_batch,
                0,
                |e| e.0,
                |e| e.1,
                |e| Some(e.2)
            ),
            None,
            "P0-RT1: unsubmitted provisional producer decoded IBs must not be reused across recordings"
        );
        standing_map.get_mut(&0xC000).unwrap().1 = true;
        assert_eq!(
            reusable_decoded_ibs_entry(
                Some(&standing_map),
                &provisional_batch,
                0,
                |e| e.0,
                |e| e.1,
                |e| Some(e.2)
            ),
            Some(99)
        );

        // 4. Incompatible geometry on update at 0xA000 must NOT reuse decoded IBs.
        let incompat_batch = [make_job(0xA000, false, 0x25, make_triangle(65, 30), true)];
        assert_eq!(
            reusable_decoded_ibs_entry(
                Some(&standing_map),
                &incompat_batch,
                0,
                |e| e.0,
                |e| e.1,
                |e| Some(e.2)
            ),
            None
        );

        // 5. P0-RT2: Ordered early-refusal placement/scratch failure preserves batch order:
        //    [valid TLAS, early-refused BLAS] must NOT pre-evict the BLAS ahead of the earlier TLAS;
        //    [early-refused BLAS, valid TLAS] MUST pre-evict the BLAS before the later TLAS.
        let tlas_job = make_job(0x9000, true, 0x01, geom, false);
        let mut bad_blas = make_job(0x1000, false, 0x01, geom, true);
        bad_blas.posts.push(0x7770);
        super::mark_job_early_refused(&mut bad_blas);
        assert!(bad_blas.early_refused);
        assert!(bad_blas.decodes.is_empty());
        assert_eq!(bad_blas.posts, vec![0x7770]);

        let tlas_then_bad = [tlas_job, bad_blas];
        let pre_ref_1: Vec<bool> = tlas_then_bad
            .iter()
            .map(|this_tlas_then_bad| this_tlas_then_bad.early_refused)
            .collect();
        assert!(
            !super::should_pre_evict_refused(
                tlas_then_bad
                    .iter()
                    .map(|this_tlas_then_bad| (this_tlas_then_bad.dest, this_tlas_then_bad.top)),
                &pre_ref_1,
                1
            ),
            "P0-RT2: later early-refused BLAS must not be evicted before earlier live TLAS"
        );

        let mut bad_blas_2 = make_job(0x1000, false, 0x01, geom, true);
        bad_blas_2.posts.push(0x7778);
        super::mark_job_early_refused(&mut bad_blas_2);
        let bad_then_tlas = [bad_blas_2, make_job(0x9000, true, 0x01, geom, false)];
        let pre_ref_2: Vec<bool> = bad_then_tlas
            .iter()
            .map(|bad_then_tla| bad_then_tla.early_refused)
            .collect();
        assert!(
            super::should_pre_evict_refused(
                bad_then_tlas
                    .iter()
                    .map(|bad_then_tla| (bad_then_tla.dest, bad_then_tla.top)),
                &pre_ref_2,
                0
            ),
            "P0-RT2: earlier early-refused BLAS must be pre-evicted before later live TLAS"
        );
        let mut post_ref = std::collections::BTreeMap::new();
        super::record_post_refusals(&mut post_ref, &bad_then_tlas[0].posts, 0);
        assert!(!super::post_publication_allowed(&post_ref, 0x7778, 0));
    }

    #[test]
    fn keeps_standing_on_update_refusal() {
        use super::{Refused, refused_entry};
        use std::collections::BTreeMap;

        const SIG: u64 = 0x5EED;
        type Entry = ((bool, bool, u32, u64), bool);
        let standing: Entry = ((false, true, 0x05, SIG), true);
        let mut m: BTreeMap<u64, Entry> = BTreeMap::new();
        m.insert(0xA000, standing);
        m.insert(0xB000, standing);
        m.insert(0xC000, ((false, true, 0x05, SIG), false));
        m.insert(0xD000, standing);
        m.insert(0xE000, ((true, true, 0x05, SIG), true));
        m.insert(0xF000, standing);
        m.insert(0xF100, ((false, false, 0x05, SIG), true));
        let refuse = |b_tree_map: &mut BTreeMap<u64, Entry>, destination, update| {
            refused_entry(b_tree_map, destination, update, |e| *e, |m, d| m.remove(&d))
        };

        assert!(matches!(
            refuse(&mut m, 0xA000, (false, 0x25, SIG, true)),
            Refused::Kept
        ));
        assert_eq!(m.get(&0xA000), Some(&standing));

        assert!(
            refuse(&mut m, 0x9000, (false, 0x25, SIG, true))
                .taken()
                .is_none()
        );
        assert!(
            refuse(&mut m, 0x9000, (false, 0x05, SIG, true))
                .taken()
                .is_none()
        );
        assert!(!m.contains_key(&0x9000));

        for (destination, update) in [
            (0xA000, (false, 0x05, SIG, true)),
            (0xB000, (false, 0x25, SIG, false)),
            (0xC000, (false, 0x25, SIG, true)),
            (0xD000, (false, 0x25, SIG ^ 1, true)),
            (0xE000, (true, 0x25, SIG, true)),
            (0xF000, (false, 0x27, SIG, true)),
            (0xF100, (false, 0x25, SIG, true)),
        ] {
            assert!(
                refuse(&mut m, destination, update).taken().is_some(),
                "{destination:#x} must be evicted"
            );
            assert!(!m.contains_key(&destination));
        }
        assert!(m.is_empty());
    }
}

#[cfg(test)]
mod static_compaction_hardware_tests {
    use super::*;
    use crate::bvh;
    use crate::cardmem;
    use crate::host::Host;
    use std::env;

    fn break_on_debug_messages(host: &Host, enabled: bool) -> bool {
        let Ok(queue) = host.device.cast::<ID3D12InfoQueue>() else {
            return false;
        };
        [
            D3D12_MESSAGE_SEVERITY_CORRUPTION,
            D3D12_MESSAGE_SEVERITY_ERROR,
            D3D12_MESSAGE_SEVERITY_WARNING,
        ]
        .into_iter()
        .all(|severity| unsafe { queue.SetBreakOnSeverity(severity, enabled) }.is_ok())
    }

    fn two_blas_sharing_scratch_take_named_barriers(parallel_blas: &str, named_expected: u64) {
        let mut layer: Option<ID3D12Debug> = None;
        unsafe {
            let debug = D3D12GetDebugInterface(&mut layer).is_ok() && layer.is_some();
            env::set_var("VELO_D3D12_DEBUG", if debug { "1" } else { "0" });
            env::set_var("VELO_RT_PARALLEL_BLAS", parallel_blas);
            env::set_var("VELO_V2_NARROW_RT_BARRIERS", "1");
        }
        cardmem::ask(Some(6 << 30));
        bvh::set_hooked_for_test(true);
        let host = host().expect("D3D12 host");
        let rt = ready().expect("D3D12 ray tracing");
        let (vertices, mapped) = host
            .upload_buffer(crate::hostmem::Pool::RayTracing, 36)
            .expect("triangle upload");
        let points = [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        crate::host::write_mapped(mapped, points.as_ptr().cast(), size_of_val(&points));
        let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: unsafe { vertices.GetGPUVirtualAddress() },
                        StrideInBytes: 12,
                    },
                    VertexCount: 3,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    ..Default::default()
                },
            },
        };
        let dests = [0x7100_0000_0000u64, 0x7200_0000_0000];
        let mut tasks: Vec<Job> = dests
            .iter()
            .map(|&dest| Job {
                dest,
                top: false,
                flags: 0,
                count: 1,
                geometries: vec![geometry],
                decodes: Vec::new(),
                decode_keys: Vec::new(),
                cached_ibs: None,
                positions: Vec::new(),
                transforms: Vec::new(),
                instances: None,
                array: None,
                info: Default::default(),
                block: None,
                span: None,
                scratch: None,
                scratch_buffer: None,
                posts: Vec::new(),
                early_refused: false,
                own_compaction: false,
                ptlas_fallback: false,
                unplaced: false,
                #[cfg(feature = "diagnostics")]
                described: Vec::new(),
                #[cfg(feature = "diagnostics")]
                sources: vec![Source {
                    vertices_at: 0,
                    indices_at: 0,
                    transform_at: 0,
                    stride: 12,
                    vertex_format: 0,
                    index_format: 0,
                    swap: false,
                    vertices: 3,
                    indices: 0,
                }],
            })
            .collect();
        for task in &mut tasks {
            size_job(rt, task);
        }
        let scratch_bytes = tasks
            .iter()
            .map(|this_job| this_job.info.ScratchDataSizeInBytes)
            .max()
            .unwrap_or(0)
            .max(1)
            .next_multiple_of(256);
        let shared = buffer(
            scratch_bytes,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            "narrow barrier test scratch",
        )
        .expect("scratch");
        let shared_gpu = unsafe { shared.GetGPUVirtualAddress() };
        for task in &mut tasks {
            task.scratch = Some((shared_gpu, scratch_bytes));
            task.scratch_buffer = Some(shared.clone());
        }
        let named_before = NARROW_RT[NARROW_RT_NAMED].load(Ordering::Relaxed);
        let global_before = NARROW_RT[NARROW_RT_GLOBAL].load(Ordering::Relaxed);
        NARROW_RT_BATCHES.with(|second| second.borrow_mut().clear());
        let breaks = break_on_debug_messages(host, true);
        let build = host.new_list().expect("build list");
        let _ = record_jobs(rt, &build, tasks, true, false, false);
        assert_eq!(
            NARROW_RT[NARROW_RT_NAMED].load(Ordering::Relaxed) - named_before,
            named_expected
        );
        assert_eq!(
            NARROW_RT[NARROW_RT_GLOBAL].load(Ordering::Relaxed),
            global_before
        );
        let batches = NARROW_RT_BATCHES.with(|second| second.take());
        let shared_raw = shared.as_raw() as usize;
        let dest_raws: Vec<usize> = {
            let mapping = map_read();
            let mapping = mapping.as_ref().expect("structures mapped");
            dests
                .iter()
                .map(|dest| {
                    mapping
                        .get(dest)
                        .expect("bottom level mapped")
                        .resource
                        .as_raw() as usize
                })
                .collect()
        };
        assert_eq!(batches.len() as u64, named_expected);
        assert!(
            batches.iter().all(|batch| batch.contains(&shared_raw)
                && dest_raws.iter().any(|dest_raw| batch.contains(dest_raw))),
            "every named barrier covers a destination and the shared scratch: {batches:?} {dest_raws:?}"
        );
        assert!(
            dest_raws
                .iter()
                .take(batches.len())
                .all(|dest_raw| batches.iter().any(|batch| batch.contains(dest_raw))),
            "each build before a named barrier has its destination named: {batches:?} {dest_raws:?}"
        );
        build.close();
        host.execute(&[&build]);
        break_on_debug_messages(host, false);
        assert_eq!(
            breaks,
            host.debug_layer(),
            "break on debug layer messages armed with the layer"
        );
        {
            let mapping = map_read();
            let mapping = mapping.as_ref().expect("structures mapped");
            assert!(
                dests.iter().all(|dest| mapping.contains_key(dest)),
                "both bottom levels built"
            );
        }
        drop((build, shared));
        unsafe { host.device.GetDeviceRemovedReason() }.expect("D3D12 device health");
        if host.debug_layer() {
            assert_eq!(
                host.log_messages(),
                None,
                "D3D12 reported validation errors"
            );
        }
    }

    #[test]
    #[ignore = "requires D3D12 ray tracing on a real adapter"]
    fn d3d12_rt_narrow_barriers_between_builds_sharing_scratch_parallel() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::d3d12_rt_narrow_barriers_between_builds_sharing_scratch_parallel"
            ),
            Some("6144"),
            || two_blas_sharing_scratch_take_named_barriers("1", 1),
        );
    }

    #[test]
    #[ignore = "requires D3D12 ray tracing on a real adapter"]
    fn d3d12_rt_narrow_barriers_between_and_after_builds_legacy() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::d3d12_rt_narrow_barriers_between_and_after_builds_legacy"
            ),
            Some("6144"),
            || two_blas_sharing_scratch_take_named_barriers("0", 2),
        );
    }

    #[test]
    #[ignore = "requires D3D12 ray tracing on a real adapter"]
    fn d3d12_rt_static_compaction_post_execute_and_trim() {
        cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::d3d12_rt_static_compaction_post_execute_and_trim"
            ),
            Some("6144"),
            || {
                let mut layer: Option<ID3D12Debug> = None;
                // SAFETY: the isolated child sets its switches before creating the host.
                unsafe {
                    env::remove_var("VELO_RT_OWN_COMPACTION");
                    // The debug runtime is optional on the hardware test host.
                    let debug = D3D12GetDebugInterface(&mut layer).is_ok() && layer.is_some();
                    env::set_var("VELO_D3D12_DEBUG", if debug { "1" } else { "0" });
                    env::set_var("VELO_OPT_RT_LIVE_LEAN", "1");
                }
                cardmem::ask(Some(6 << 30));
                bvh::set_hooked_for_test(true);
                let host = host().expect("D3D12 host");
                let rt = ready().expect("D3D12 ray tracing");
                assert!(own_compaction());
                let (vertices, mapped) = host
                    .upload_buffer(crate::hostmem::Pool::RayTracing, 36)
                    .expect("triangle upload");
                let points = [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
                crate::host::write_mapped(mapped, points.as_ptr().cast(), size_of_val(&points));
                let triangles = D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: unsafe { vertices.GetGPUVirtualAddress() },
                        StrideInBytes: 12,
                    },
                    VertexCount: 3,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    ..Default::default()
                };
                let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
                    Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                    Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
                    Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                        Triangles: triangles,
                    },
                };
                let destination = 0x7000_0000_0000;
                let mut task = Job {
                    dest: destination,
                    top: false,
                    flags: ALLOW_COMPACTION,
                    count: 1,
                    geometries: vec![geometry],
                    decodes: Vec::new(),
                    decode_keys: Vec::new(),
                    cached_ibs: None,
                    positions: Vec::new(),
                    transforms: Vec::new(),
                    instances: None,
                    array: None,
                    info: Default::default(),
                    block: None,
                    span: None,
                    scratch: None,
                    scratch_buffer: None,
                    posts: Vec::new(),
                    early_refused: false,
                    own_compaction: false,
                    ptlas_fallback: false,
                    unplaced: false,
                    #[cfg(feature = "diagnostics")]
                    described: Vec::new(),
                    #[cfg(feature = "diagnostics")]
                    sources: Vec::new(),
                };
                size_job(rt, &mut task);
                assert!(task.info.ResultDataMaxSizeInBytes > 0);
                // Give the source deliberate slack so the saving threshold is
                // deterministic across drivers even for a single triangle.
                task.info.ResultDataMaxSizeInBytes += 128 << 10;
                let build = host.new_list().expect("build list");
                assert!(record_jobs(rt, &build, vec![task], true, false, false));
                build.close();
                host.execute(&[&build]);
                let gpu = || map_read().as_ref().unwrap()[&destination].gpu;
                let initial = gpu();
                let source = Arc::downgrade(
                    map_read().as_ref().unwrap()[&destination]
                        .lease
                        .as_ref()
                        .unwrap(),
                );
                let original_live = opt::live_lean().expect("memoized BLAS table");
                assert_eq!(original_live.table.as_slice(), &[destination, initial]);
                let original_gen = BOTTOMS.load(Ordering::Acquire);

                let cancelled = plan_ready_static_compactions(crate::host::finished())
                    .expect("driver reported compacted size");
                let never_sent = host.new_list().expect("unsubmitted compaction list");
                cancelled
                    .record(&never_sent.list)
                    .expect("record compaction");
                never_sent.close();
                assert_eq!(gpu(), initial);
                drop((never_sent, cancelled));
                assert_eq!(slabs(SlabPool::Compact).leases, 0, "abandoned target freed");
                assert_eq!(gpu(), initial, "a failed submission preserves the source");

                let earlier = compacted_count();
                let released_before = C[C_SLABS_RELEASED].load(Ordering::Relaxed);
                for _ in 0..COMPACT_STATIC_EVERY {
                    let tick = host.new_list().expect("submission");
                    tick.close();
                    host.execute(&[&tick]);
                    if compacted_count() > earlier {
                        break;
                    }
                }
                assert_eq!(compacted_count(), earlier + 1);
                let compacted = gpu();
                assert_ne!(compacted, initial);
                assert!(BOTTOMS.load(Ordering::Acquire) > original_gen);
                let compact_live = opt::live_lean().expect("BLAS table rebuilt after compaction");
                assert!(!Arc::ptr_eq(&compact_live, &original_live));
                assert_eq!(compact_live.table.as_slice(), &[destination, compacted]);
                assert!(
                    source.upgrade().is_some(),
                    "older TLAS snapshots still retain the original lease"
                );
                drop((original_live, build));
                let tick = host.new_list().expect("retirement sweep");
                tick.close();
                host.execute(&[&tick]);
                trim_spare_slabs();
                assert!(source.upgrade().is_none());
                assert!(C[C_SLABS_RELEASED].load(Ordering::Relaxed) > released_before);
                unsafe { host.device.GetDeviceRemovedReason() }.expect("D3D12 device health");
                if host.debug_layer() {
                    assert_eq!(
                        host.log_messages(),
                        None,
                        "D3D12 reported validation errors"
                    );
                }
            },
        );
    }
}

#[cfg(test)]
mod native_position_readback {
    use super::*;
    use crate::nvapi;

    #[test]
    fn elide_native_position_copies_defaults_on_and_preserves_safety_gates() {
        let raw_value = std::env::var(crate::perf_flags::RT_NVAPI_ELIDE_COPIES).ok();
        assert_eq!(
            crate::perf_flags::rt_nvapi_elide_copies(),
            crate::perf_flags::flag_on_with_default(raw_value.as_deref(), !crate::host::on_wine())
        );
        crate::perf_flags::with_forced(crate::perf_flags::RT_NVAPI_ELIDE_COPIES, false, || {
            assert!(!crate::perf_flags::rt_nvapi_elide_copies());
        });
        assert!(elide_native_position_copies_with(true, true, || true));
        // Opt-out, inactive op98 (probe fail / non-NVIDIA), or non-clean shader_replace all keep copies.
        assert!(!elide_native_position_copies_with(false, true, || panic!(
            "must short-circuit when op98 inactive"
        )));
        assert!(!elide_native_position_copies_with(true, false, || panic!(
            "must short-circuit when opted out"
        )));
        assert!(!elide_native_position_copies_with(true, true, || false));
    }

    fn trace(
        prepared: &Ready,
        blas: u64,
        test_setup: &[u8],
        pool_views: Option<[u64; 2]>,
    ) -> [[f32; 3]; 3] {
        let host = host().unwrap();
        let mut instance = [0u32; 16];
        for item in [0, 5, 10] {
            instance[item] = 1.0f32.to_bits();
        }
        instance[12] = 0xff00_0000;
        instance[14] = blas as u32;
        instance[15] = (blas >> 32) as u32;
        let (upload, pointer) = host
            .upload_buffer(crate::hostmem::Pool::RayTracing, 256)
            .unwrap();
        crate::host::write_mapped(pointer, instance.as_ptr().cast(), size_of_val(&instance));
        // SAFETY: all AS inputs, scratch and result resources live through synchronous execution.
        unsafe {
            let inputs = host_inputs(true, 0, 1, &[], upload.GetGPUVirtualAddress());
            let mut size = Default::default();
            prepared
                .device
                .GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut size);
            let result = buffer(
                size.ResultDataMaxSizeInBytes,
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                "parity TLAS",
            )
            .unwrap();
            let scratch = buffer(
                size.ScratchDataSizeInBytes,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                "parity scratch",
            )
            .unwrap();
            let list = host.new_list().unwrap();
            let list4: ID3D12GraphicsCommandList4 = list.list.cast().unwrap();
            list.mark_work();
            list4.BuildRaytracingAccelerationStructure(
                &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: result.GetGPUVirtualAddress(),
                    Inputs: inputs,
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
                },
                None,
            );
            list4.ResourceBarrier(&[uav_barrier()]);
            list.close();
            host.execute(&[&list]);
            let read = nvapi::run_op98_probe_on_tlas(
                &host.device,
                result.GetGPUVirtualAddress(),
                [0.25, 0.25, 0.0],
                [0.0, 0.0, 1.0],
                Some(test_setup),
                pool_views,
            )
            .unwrap();
            assert!(read.hit);
            read.committed_vertices
        }
    }

    fn instance_offsets(location: u64) -> ID3D12Resource {
        let host = host().unwrap();
        let index = u32::try_from(location).unwrap();
        let (upload, pointer) = host
            .upload_buffer(crate::hostmem::Pool::RayTracing, 256)
            .unwrap();
        crate::host::write_mapped(pointer, (&raw const index).cast(), 4);
        let offsets = buffer(
            256,
            D3D12_RESOURCE_STATE_COPY_DEST,
            "parity instance offsets",
        )
        .unwrap();
        let list = host.new_list().unwrap();
        list.mark_work();
        unsafe {
            list.list.CopyBufferRegion(&offsets, 0, &upload, 0, 4);
            list.list.ResourceBarrier(&[transition(
                &offsets,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
        list.close();
        host.execute(&[&list]);
        offsets
    }

    #[test]
    #[ignore = "requires native NVIDIA D3D12 and the emitted readback fixture"]
    fn native_rt_vertex_readback() {
        crate::shader_replace::open().unwrap();
        crate::bvh::set_hooked_for_test(true);
        let host = host().unwrap();
        let prepared = ready().unwrap();
        assert!(velo_shader::emit::sites::nvapi_op98());
        let elide = crate::perf_flags::rt_nvapi_elide_copies()
            && !crate::shader_replace::replacements_read_positions();
        assert_eq!(elide_native_position_copies(), elide);
        let test_setup = std::fs::read("committed-readback.dxil").unwrap();
        assert!(velo_shader::emit::uses_nvapi_op98(&test_setup));
        let portable = std::fs::read("pool-readback.dxil").unwrap();
        assert!(!velo_shader::emit::uses_nvapi_op98(&portable));
        // The rejected shape must never reach the driver or enter the size memo.
        let mixed = [
            D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
        ]
        .map(|category| D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: category,
            ..Default::default()
        });
        assert!(host_prebuild(prepared, host_inputs(false, 0, 2, &mixed, 0), &mixed).is_none());
        eprintln!("mixed triangle/AABB BLAS refused before driver submission");
        let begin = POS[X_WRITTEN].load(Ordering::Relaxed);
        for (case, z) in [
            ("identity", 1.0f32),
            ("update", 2.0),
            ("transform", 3.0),
            ("quantized", 4.0),
        ] {
            let (vertices, pointer) = host
                .upload_buffer(crate::hostmem::Pool::RayTracing, 256)
                .unwrap();
            let gpu = unsafe { vertices.GetGPUVirtualAddress() };
            let quantized = case == "quantized";
            let transformed = case == "transform";
            let base = if transformed { 1.0 } else { z };
            let points = [[0.0f32, 0.0, base], [1.0, 0.0, base], [0.0, 1.0, base]];
            if quantized {
                // Guest format 16. Decode uint24 x/y and uint16 z at stride 8 with a real scale/offset header.
                let data_words = [
                    0,
                    0,
                    (z - 0.5).to_bits(),
                    2,
                    0.5f32.to_bits(),
                    0.5f32.to_bits(),
                    0.25f32.to_bits(),
                    0,
                    0,
                    2 << 16,
                    2 << 8,
                    2 << 16,
                    2,
                    2 << 16,
                ];
                crate::host::write_mapped(
                    pointer,
                    data_words.as_ptr().cast(),
                    size_of_val(&data_words),
                );
            } else {
                crate::host::write_mapped(pointer, points.as_ptr().cast(), size_of_val(&points));
            }
            let transform = [
                1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0,
            ];
            let geo = D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                            StartAddress: gpu,
                            StrideInBytes: 12,
                        },
                        VertexCount: 3,
                        VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                        ..Default::default()
                    },
                },
            };
            let destination = 0x7100_0000_0000
                + if transformed {
                    0x100000
                } else if quantized {
                    0x200000
                } else {
                    0
                };
            let flag_bits = match case {
                "identity" => 1,
                "update" => 0x21,
                _ => ALLOW_COMPACTION,
            };
            let mut task = Job {
                dest: destination,
                top: false,
                flags: flag_bits,
                count: 1,
                geometries: vec![geo],
                decodes: vec![],
                decode_keys: vec![],
                cached_ibs: None,
                positions: if quantized {
                    vec![(0, (gpu, 0), 3, 8)]
                } else {
                    vec![]
                },
                transforms: if transformed {
                    vec![(0, transform.as_ptr() as u64, transform.map(f32::to_bits))]
                } else {
                    vec![]
                },
                instances: None,
                array: None,
                info: Default::default(),
                block: None,
                span: None,
                scratch: None,
                scratch_buffer: None,
                posts: vec![],
                early_refused: false,
                own_compaction: false,
                ptlas_fallback: false,
                unplaced: false,
                #[cfg(feature = "diagnostics")]
                described: vec![],
                #[cfg(feature = "diagnostics")]
                sources: vec![Source {
                    vertices_at: 0,
                    indices_at: 0,
                    transform_at: 0,
                    stride: 12,
                    vertex_format: 6,
                    index_format: 0,
                    swap: false,
                    vertices: 3,
                    indices: 0,
                }],
            };
            size_job(prepared, &mut task);
            assert!(!task.early_refused);
            let size = task.info.ResultDataMaxSizeInBytes;
            let updates = C[C_UPDATES].load(Ordering::Relaxed);
            let list = host.new_list().unwrap();
            record_jobs(prepared, &list, vec![task], case != "update", false, false);
            list.close();
            host.execute(&[&list]);
            if case == "update" {
                assert_eq!(C[C_UPDATES].load(Ordering::Relaxed), updates + 1);
            }
            let (blas, range) = {
                let lock_guard = map_read();
                let s = &lock_guard.as_ref().unwrap()[&destination];
                (s.gpu, s.range.as_ref().map(RangeOwner::arc))
            };
            let expected = [[1.0, 0.0, z], [0.0, 0.0, z], [0.0, 1.0, z]];
            let oracle = if elide {
                assert!(range.is_none());
                expected
            } else {
                let offsets = instance_offsets(range.unwrap().at);
                let views = [
                    unsafe { offsets.GetGPUVirtualAddress() },
                    prepared.copies.gpu,
                ];
                let pool = trace(prepared, blas, &portable, Some(views));
                assert_eq!(pool, expected);
                pool
            };
            assert_eq!(
                trace(prepared, blas, &test_setup, None).map(|item| item.map(f32::to_bits)),
                oracle.map(|this_oracle| this_oracle.map(f32::to_bits)),
                "{case}"
            );
            eprintln!("{case} 0 mismatched triangles");
            if quantized {
                for (label, chosen_mode) in [
                    (
                        "clone",
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE,
                    ),
                    (
                        "compact",
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT,
                    ),
                ] {
                    let duplicate = buffer(
                        size,
                        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                        "parity AS copy",
                    )
                    .unwrap();
                    let list = host.new_list().unwrap();
                    list.mark_work();
                    let list4: ID3D12GraphicsCommandList4 = list.list.cast().unwrap();
                    let target = unsafe { duplicate.GetGPUVirtualAddress() };
                    unsafe {
                        list4.CopyRaytracingAccelerationStructure(target, blas, chosen_mode);
                        list4.ResourceBarrier(&[uav_barrier()]);
                    }
                    list.close();
                    host.execute(&[&list]);
                    assert_eq!(
                        trace(prepared, target, &test_setup, None),
                        oracle,
                        "{label}"
                    );
                    eprintln!("{label} 0 mismatched triangles");
                }
            }
        }
        let writes = POS[X_WRITTEN].load(Ordering::Relaxed) - begin;
        assert_eq!(writes, if elide { 0 } else { 4 });
        eprintln!("BLAS position copy writes={writes} elided={elide}");
    }
}
