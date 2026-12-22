//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers: made and let go every frame, they would
//! otherwise make and release a heap at the boundary, also while the card's
//! use is past the layer's target, where it stays on a small card. So
//! memory the reserved buffers give back is the card's again, but for one
//! heap. A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use crate::cardmem;
use crate::cardmem::Figures;
use crate::cardmem::Need;
use crate::cardmem::commit;
use crate::host;
use crate::hostmem::Place;
use crate::made;
use crate::perf_flags;
use crate::residency;
use crate::residency::Priority;
use std::collections::BTreeMap;
use std::env;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size, and the largest buffer cut from one (larger ones are
/// committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
const LOW_END: u64 = 10 << 30;
pub(crate) const TINY_CARD: u64 = 7 << 30;
const LOW_RAM: u64 = 16 << 30;
const HEAP_RETRY_DELAY: Duration = Duration::from_secs(1);

pub(crate) fn low_end(dedicated: u64) -> bool {
    dedicated != 0 && dedicated < LOW_END
}

const MID_CARD: u64 = 16 << 30;
const GEOMETRY_CARD: u64 = 6656 << 20;
const GEOMETRY_TILES_HEAP: u64 = 4 << 20;
const LARGE_CARD_SLAB_HEAP: u64 = 16 << 20;
const LARGE_CARD_GEOMETRY_HEAP: u64 = 32 << 20;

fn split_card(dedicated: u64, mid: bool) -> bool {
    low_end(dedicated) || (mid && dedicated != 0 && dedicated < MID_CARD)
}

fn split(dedicated: u64) -> bool {
    split_card(dedicated, cardmem::mid_tier())
}

fn isolated_on_large_card(dedicated: u64, mid: bool, isolate: bool) -> bool {
    isolate && dedicated != 0 && !split_card(dedicated, mid)
}

fn geometry_tiles(category: Kind, pool: crate::hostmem::Pool, dedicated: u64, length: u64) -> Kind {
    geometry_tiles_with(
        category,
        pool,
        dedicated,
        length,
        cardmem::mid_tier(),
        perf_flags::card_subheaps(),
    )
}

fn geometry_tiles_with(
    category: Kind,
    pool: crate::hostmem::Pool,
    dedicated: u64,
    length: u64,
    mid: bool,
    isolate: bool,
) -> Kind {
    use crate::hostmem::Pool::{Geometry, RayTracing};
    if category != Kind::CardTiles {
        return category;
    }
    let small_card = dedicated != 0 && dedicated <= GEOMETRY_CARD;
    if pool == Geometry && small_card && length <= GEOMETRY_TILES_HEAP {
        return Kind::CardGeomTiles;
    }
    if !isolated_on_large_card(dedicated, mid, isolate) {
        return category;
    }
    match pool {
        Geometry if length <= LARGE_CARD_GEOMETRY_HEAP => Kind::CardGeomTiles,
        RayTracing if length <= LARGE_CARD_SLAB_HEAP / 2 => Kind::CardRtTiles,
        _ => category,
    }
}

fn fit_or_card(category: Kind, size: u64, dedicated: u64) -> Kind {
    let fits = piece_len(category, size, heap_size(category, dedicated)).is_some();
    if fits || category == Kind::Card || !category.on_card() || split(dedicated) {
        category
    } else {
        Kind::Card
    }
}

/// Avoid initializing the host recursively if a buffer is made during setup.
pub(crate) fn dedicated() -> u64 {
    static DEDICATED: OnceLock<u64> = OnceLock::new();
    if let Some(&raw_bytes) = DEDICATED.get() {
        return raw_bytes;
    }
    host::host_if_initialized().map_or(0, |value| *DEDICATED.get_or_init(|| value.adapter_memory()))
}

fn physical_ram() -> u64 {
    static TOTAL: OnceLock<u64> = OnceLock::new();
    *TOTAL.get_or_init(|| physical_memory().map_or(0, |(total, _)| total))
}

fn low_ram() -> bool {
    (1..=LOW_RAM).contains(&physical_ram())
}

pub(crate) fn idle_pool_ttl() -> Duration {
    Duration::from_secs(if low_ram() { 30 } else { 60 })
}

/// Clamp VELO_PC_HEAP_MB to 32–128 MiB and round up to a supported size.
fn pc_heap_override(contents: Option<&str>) -> Option<u64> {
    let mib = contents?.trim().parse::<u64>().ok()?;
    Some(mib.clamp(32, 128).next_power_of_two() << 20)
}

fn pc_heap_size(dedicated: u64, ram: u64, override_bytes: Option<u64>) -> u64 {
    override_bytes.unwrap_or_else(|| {
        if low_end(dedicated) || (1..=(32 << 30)).contains(&ram) {
            64 << 20
        } else {
            HEAP
        }
    })
}

fn heap_size(category: Kind, dedicated: u64) -> u64 {
    if category.on_card() {
        return card_heap_size(category, dedicated);
    }
    static OVERRIDE: OnceLock<Option<u64>> = OnceLock::new();
    let override_bytes =
        *OVERRIDE.get_or_init(|| pc_heap_override(env::var("VELO_PC_HEAP_MB").ok().as_deref()));
    pc_heap_size(dedicated, physical_ram(), override_bytes)
}

fn physical_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data filled by GlobalMemoryStatusEx.
    let mut memory: MEMORYSTATUSEX = unsafe { mem::zeroed() };
    memory.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    (unsafe { GlobalMemoryStatusEx(&mut memory) } != 0)
        .then_some((memory.ullTotalPhys, memory.ullAvailPhys))
}

fn card_heap_size(category: Kind, dedicated: u64) -> u64 {
    card_heap_size_with(category, dedicated, cardmem::mid_tier())
}

fn card_heap_size_with(category: Kind, dedicated: u64, mid: bool) -> u64 {
    if !split_card(dedicated, mid) {
        return match category {
            Kind::CardSlabs | Kind::CardRtTiles if dedicated != 0 => LARGE_CARD_SLAB_HEAP,
            Kind::CardGeomTiles if dedicated != 0 => LARGE_CARD_GEOMETRY_HEAP,
            _ => HEAP,
        };
    }
    match category {
        Kind::Card if dedicated < TINY_CARD => 32 << 20,
        Kind::Card => 64 << 20,
        Kind::CardTiles => 16 << 20,
        Kind::CardGeomTiles => GEOMETRY_TILES_HEAP,
        Kind::CardSlabs | Kind::CardRtTiles if dedicated < TINY_CARD => 2 << 20,
        Kind::CardSlabs | Kind::CardRtTiles => 8 << 20,
        _ => unreachable!("PC heaps handled above"),
    }
}

fn piece_len(kind: Kind, size: u64, heap: u64) -> Option<u64> {
    let limit = if matches!(kind, Kind::CardSlabs | Kind::CardGeomTiles) {
        heap
    } else {
        heap / 2
    };
    let length = size.max(1).checked_next_multiple_of(STEP)?;
    (length <= MOST.min(limit)).then_some(length)
}

/// Dedicated VRAM threshold for large-card relaxed caching/spare budgets:
/// 19.5 GiB (covers 20/24/32 GB GPUs while keeping 16 GB GPUs — whose DXGI
/// local budget is only ~14.3-14.8 GB — on tight-budget VRAM policies).
const LARGE_CARD_VRAM: u64 = 19_968 << 20;

pub(crate) fn large_card(dedicated_vram: u64) -> bool {
    dedicated_vram >= LARGE_CARD_VRAM
}

pub(crate) fn host_vram() -> Option<u64> {
    host::host()
        .map(|item| item.adapter_memory())
        .filter(|&item| item > 0)
}

/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
    CardSlabs,
    CardTiles,
    CardRtTiles,
    CardGeomTiles,
}

const CARD_KINDS: [Kind; 5] = [
    Kind::Card,
    Kind::CardSlabs,
    Kind::CardTiles,
    Kind::CardRtTiles,
    Kind::CardGeomTiles,
];
const PC_KINDS: [Kind; 3] = [Kind::Upload, Kind::ReadBack, Kind::Shared];
const KIND_COUNT: usize = CARD_KINDS.len() + PC_KINDS.len();

impl Kind {
    fn on_card(self) -> bool {
        matches!(
            self,
            Kind::Card
                | Kind::CardSlabs
                | Kind::CardTiles
                | Kind::CardRtTiles
                | Kind::CardGeomTiles
        )
    }

    fn resolved(self, dedicated: u64) -> Kind {
        self.resolved_with(dedicated, cardmem::mid_tier(), perf_flags::card_subheaps())
    }

    fn resolved_with(self, dedicated: u64, mid: bool, isolate: bool) -> Kind {
        if !self.on_card() || split_card(dedicated, mid) {
            return self;
        }
        match self {
            Kind::CardSlabs | Kind::CardRtTiles | Kind::CardGeomTiles
                if isolated_on_large_card(dedicated, mid, isolate) =>
            {
                self
            }
            _ => Kind::Card,
        }
    }

    fn spares(self, dedicated: u64) -> usize {
        match self {
            Kind::Card if !split(dedicated) => card_spares(),
            Kind::CardSlabs | Kind::CardRtTiles | Kind::CardGeomTiles => 0,
            _ => 1,
        }
    }

    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> Place {
        if self.on_card() {
            Place::Card
        } else {
            Place::Pc
        }
    }
}

struct Heap {
    heap: ID3D12Heap,
    size: u64,
    /// Free pieces: offset to length, none touching another.
    free: BTreeMap<u64, u64>,
    /// Their bytes.
    free_bytes: u64,
    /// When this heap became empty (for `#3571` 60 s PC-heap hold).
    empty_since: Option<Instant>,
    ledgered: bool,
}

/// How long extra empty PC (`Upload`/`ReadBack`/`Shared`) heaps are
/// retained before release to eliminate `CreateHeap` / OS-zeroing thrash (`#3571`).
/// `VELO_HEAP_HOLD_S=0` restores immediate release.
fn pc_empty_hold() -> Duration {
    static HOLD: OnceLock<Duration> = OnceLock::new();
    *HOLD.get_or_init(|| {
        let seconds = env::var("VELO_HEAP_HOLD_S")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(60);
        Duration::from_secs(seconds)
    })
}

/// Minimum idle dwell before a periodic soft-pressure sweep releases an empty
/// `Kind::Card` heap (`VELO_CARD_HEAP_HOLD_S`, default 3 s) to avoid 1 Hz
/// `CreateHeap` / destroy thrash across frame-to-frame transient buffers.
fn card_empty_hold() -> Duration {
    static HOLD: OnceLock<Duration> = OnceLock::new();
    *HOLD.get_or_init(|| {
        let seconds = env::var("VELO_CARD_HEAP_HOLD_S")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(3);
        Duration::from_secs(seconds)
    })
}

#[inline]
fn card_heap_ready_to_trim(
    empty: bool,
    empty_since: Option<Instant>,
    current_time: Instant,
    hold: Duration,
) -> bool {
    empty
        && (hold.is_zero()
            || empty_since.is_some_and(|this_empty_since| {
                current_time.saturating_duration_since(this_empty_since) >= hold
            }))
}

impl Heap {
    fn empty(&self) -> bool {
        self.free_bytes == self.size
    }
}

struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    refused_at: Option<Instant>,
}

type Pools = [Mutex<Pool>; KIND_COUNT];

const fn empty_pools() -> Pools {
    [const {
        Mutex::new(Pool {
            heaps: Vec::new(),
            refused_at: None,
        })
    }; KIND_COUNT]
}

static POOLS: Pools = empty_pools();

/// Serialize growth per kind, without holding the table across CreateHeap.
static CREATE: [Mutex<()>; KIND_COUNT] = [const { Mutex::new(()) }; KIND_COUNT];

static PLACED: AtomicU64 = AtomicU64::new(0);
static RETURNED: AtomicU64 = AtomicU64::new(0);
static HEAPS_RELEASED: AtomicU64 = AtomicU64::new(0);
static CREATED: [AtomicU64; KIND_COUNT] = [const { AtomicU64::new(0) }; KIND_COUNT];
static RELEASED: [AtomicU64; KIND_COUNT] = [const { AtomicU64::new(0) }; KIND_COUNT];
static PC_RELEASED_BYTES: [AtomicU64; KIND_COUNT] = [const { AtomicU64::new(0) }; KIND_COUNT];
static PC_RELEASE_IMMEDIATELY: AtomicBool = AtomicBool::new(false);
static PC_PRESSURE: Mutex<PcPressure> = Mutex::new(PcPressure {
    sampled_at: None,
    consecutive: 0,
});

fn lock_pool(table: &Pools, category: Kind) -> MutexGuard<'_, Pool> {
    table[category as usize]
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn pool(category: Kind) -> MutexGuard<'static, Pool> {
    lock_pool(&POOLS, category)
}

fn retry_pc_heaps(dedicated: u64) -> bool {
    low_end(dedicated) || low_ram()
}

enum Grown {
    Made(ID3D12Heap, bool),
    Refused,
    RefusedOom,
    Denied,
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with no lock held, so
/// that a creation (a driver call of 128 MiB) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Concurrent growth for one kind is serialized.
#[track_caller]
fn take(
    device: &ID3D12Device,
    category: Kind,
    heap_size: u64,
    length: u64,
) -> Option<(ID3D12Heap, usize, u64)> {
    let retry_pc = !category.on_card() && retry_pc_heaps(dedicated());
    let grow = |need| {
        take_with_commit_retry(
            &POOLS,
            category,
            heap_size,
            length,
            retry_pc,
            Instant::now,
            commit::give_back_on(),
            commit::reclaim_emergency,
            |descriptor| {
                let retained = if category.on_card() {
                    match cardmem::reserve(heap_size, need) {
                        Some(retained) => Some(retained),
                        None => return Grown::Denied,
                    }
                } else {
                    None
                };
                match create_heap(device, category, heap_size, descriptor) {
                    Ok(heap) => {
                        let ledgered =
                            retained.is_some_and(|retained| retained.commit(heap_size) != 0);
                        Grown::Made(heap, ledgered)
                    }
                    Err(error) => {
                        if let Some(retained) = retained {
                            let _ = retained.commit(0);
                        }
                        if commit::is_oom_hresult(error) {
                            Grown::RefusedOom
                        } else {
                            Grown::Refused
                        }
                    }
                }
            },
        )
    };
    match grow(Need::Required) {
        Err(Denied) => {
            cardmem::relieve();
            grow(Need::Emergency).ok().flatten()
        }
        Ok(claimed) => claimed,
    }
}

#[track_caller]
fn create_heap(
    device: &ID3D12Device,
    category: Kind,
    heap_size: u64,
    descriptor: &D3D12_HEAP_DESC,
) -> Result<ID3D12Heap, windows::core::HRESULT> {
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: the heap description and output are live across the call.
    unsafe { device.CreateHeap(descriptor, &mut heap) }.map_err(|error| error.code())?;
    let heap = heap.ok_or(Win32::Foundation::E_OUTOFMEMORY)?;
    CREATED[category as usize].fetch_add(1, Ordering::Relaxed);
    made::at("heap of placed buffers", heap_size);
    crate::hostmem::heap_of_pieces(category.place(), heap_size);
    residency::set_heap(
        device,
        &heap,
        if category.on_card() {
            Priority::Critical
        } else {
            Priority::Low
        },
    );
    host::name(&heap, || format!("heap of placed buffers ({category:?})"));
    Ok(heap)
}

struct Denied;

#[cfg(test)]
fn take_with(
    table: &Pools,
    category: Kind,
    heap_size: u64,
    length: u64,
    retry_pc: bool,
    current_time: impl Fn() -> Instant,
    mut create: impl FnMut(&D3D12_HEAP_DESC) -> Grown,
) -> Result<Option<(ID3D12Heap, usize, u64)>, Denied> {
    take_with_commit_retry(
        table,
        category,
        heap_size,
        length,
        retry_pc,
        current_time,
        false,
        || 0,
        |d| create(d),
    )
}

#[allow(clippy::too_many_arguments)]
fn take_with_commit_retry(
    table: &Pools,
    kind: Kind,
    heap_size: u64,
    length: u64,
    retry_pc: bool,
    current_time: impl Fn() -> Instant,
    commit_give_back: bool,
    reclaim: impl FnOnce() -> u64,
    mut create: impl FnMut(&D3D12_HEAP_DESC) -> Grown,
) -> Result<Option<(ID3D12Heap, usize, u64)>, Denied> {
    let try_existing = || -> Option<Option<(ID3D12Heap, usize, u64)>> {
        let mut pool = lock_pool(table, kind);
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(index, this_heap)| {
                let this_this_heap = this_heap.as_ref().filter(|item| item.size == heap_size)?;
                let (&location, &n) = this_this_heap
                    .free
                    .iter()
                    .find(|&(_, &item)| item >= length)?;
                Some((this_this_heap.free_bytes, index, location, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, location, n)) = fullest
            && let Some(this_heap) = pool.heaps[i].as_mut()
        {
            this_heap.free.remove(&location);
            if n > length {
                this_heap.free.insert(location + length, n - length);
            }
            this_heap.free_bytes -= length;
            this_heap.empty_since = None;
            return Some(Some((this_heap.heap.clone(), i, location)));
        }
        if pool.refused_at.is_some_and(|when| {
            (!kind.on_card() && !retry_pc)
                || current_time().saturating_duration_since(when) < HEAP_RETRY_DELAY
        }) {
            return Some(None);
        }
        None
    };
    if let Some(located) = try_existing() {
        return Ok(located);
    }
    // Serialize heap creation per kind and re-check `POOLS` so concurrent
    // misses share the single 128 MiB heap just created instead of allocating
    // N * 128 MiB simultaneously.
    let _creating = CREATE[kind as usize]
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(located) = try_existing() {
        return Ok(located);
    }
    let descriptor = D3D12_HEAP_DESC {
        SizeInBytes: heap_size,
        Properties: match kind {
            Kind::Card
            | Kind::CardSlabs
            | Kind::CardTiles
            | Kind::CardRtTiles
            | Kind::CardGeomTiles => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Kind::Upload => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_UPLOAD,
                ..Default::default()
            },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut grown = create(&descriptor);
    if matches!(grown, Grown::RefusedOom) {
        let mut first_refusal = true;
        let retried = commit::retry_once_with(
            commit_give_back,
            "placed buffer heap",
            heap_size,
            |_| true,
            reclaim,
            || {
                if mem::take(&mut first_refusal) {
                    return Err(Grown::RefusedOom);
                }
                // Reclaim may have freed a piece in an existing heap of this kind.
                if let Some(Some(existing)) = try_existing() {
                    return Ok(Err(existing));
                }
                match create(&descriptor) {
                    Grown::Made(h, l) => Ok(Ok((h, l))),
                    another => Err(another),
                }
            },
        );
        match retried {
            Ok(Err(existing)) => {
                lock_pool(table, kind).refused_at = None;
                return Ok(Some(existing));
            }
            Ok(Ok((h, l))) => grown = Grown::Made(h, l),
            Err(error) => grown = error,
        }
    }
    let (heap, ledgered) = match grown {
        Grown::Made(heap, ledgered) => (heap, ledgered),
        Grown::Denied => return Err(Denied),
        Grown::Refused | Grown::RefusedOom => {
            let mut pool = lock_pool(table, kind);
            if pool.refused_at.is_none() {
                tracing::warn!(
                    ?kind,
                    "no heap for placed buffers: committing buffers of this kind"
                );
            }
            pool.refused_at = Some(current_time());
            return Ok(None);
        }
    };
    let mut free = BTreeMap::new();
    if heap_size > length {
        free.insert(length, heap_size - length);
    }
    let created = Heap {
        heap: heap.clone(),
        size: heap_size,
        free,
        free_bytes: heap_size - length,
        empty_since: None,
        ledgered,
    };
    let mut pool = lock_pool(table, kind);
    pool.refused_at = None;
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(created);
            i
        }
        None => {
            pool.heaps.push(Some(created));
            pool.heaps.len() - 1
        }
    };
    Ok(Some((heap, number, 0)))
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(category: Kind, heap: usize, location: u64, length: u64) {
    put_back(category, heap, location, length);
    RETURNED.fetch_add(1, Ordering::Relaxed);
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back").
fn put_back(category: Kind, heap: usize, mut location: u64, mut length: u64) {
    let card = category.on_card();
    let immediate =
        card || PC_RELEASE_IMMEDIATELY.load(Ordering::Relaxed) || pc_empty_hold().is_zero();
    let spares = category.spares(dedicated());
    let released = {
        let mut pool = pool(category);
        let Some(Some(this_heap)) = pool.heaps.get_mut(heap) else {
            return;
        };
        this_heap.free_bytes += length;
        if let Some((&earlier, &n)) = this_heap.free.range(..location).next_back()
            && earlier + n == location
        {
            this_heap.free.remove(&earlier);
            location = earlier;
            length += n;
        }
        if let Some(&n) = this_heap.free.get(&(location + length)) {
            this_heap.free.remove(&(location + length));
            length += n;
        }
        this_heap.free.insert(location, length);
        let is_empty = this_heap.empty();
        if is_empty {
            this_heap.empty_since = Some(Instant::now());
        }
        let other_empty = || {
            pool.heaps
                .iter()
                .enumerate()
                .filter(|(index, this_heap)| {
                    *index != heap && this_heap.as_ref().is_some_and(Heap::empty)
                })
                .count()
        };
        if immediate && is_empty && other_empty() >= spares {
            pool.heaps[heap].take()
        } else {
            None
        }
    };
    if let Some(heap) = released {
        release_heap(category, heap);
    }
}

fn release_heap(category: Kind, heap: Heap) {
    crate::hostmem::heap_of_pieces_gone(category.place(), heap.size);
    HEAPS_RELEASED.fetch_add(1, Ordering::Relaxed);
    RELEASED[category as usize].fetch_add(1, Ordering::Relaxed);
    if !category.on_card() {
        PC_RELEASED_BYTES[category as usize].fetch_add(heap.size, Ordering::Relaxed);
    }
    let credit = if heap.ledgered { heap.size } else { 0 };
    drop(heap);
    cardmem::credit(credit);
}

fn card_spares() -> usize {
    static KEPT: OnceLock<usize> = OnceLock::new();
    if let Some(&n) = KEPT.get() {
        return n;
    }
    let raw_value = env::var("VELO_HEAP_SPARES").ok();
    let vram = dedicated();
    if vram == 0 {
        return card_spares_for(raw_value.as_deref(), 0);
    }
    *KEPT.get_or_init(|| card_spares_for(raw_value.as_deref(), vram))
}

const CARD_SPARES_LARGE: usize = 6;

fn card_spares_for(contents: Option<&str>, dedicated_vram: u64) -> usize {
    match contents.and_then(|this_text| this_text.trim().parse::<usize>().ok()) {
        Some(n) => n.clamp(1, 32),
        None if large_card(dedicated_vram) => CARD_SPARES_LARGE,
        None => 1,
    }
}

/// How many empty `Kind::Card` heaps to retain during a periodic sweep when
/// VRAM is near or over target (`None`: leave `card_spares()` untouched).
fn card_pressure_spare_limit(figures: Option<Figures>) -> Option<usize> {
    let this_figures = figures?;
    if this_figures.used > this_figures.target() {
        Some(0)
    } else if this_figures.idle_trim_due() {
        Some(1)
    } else {
        None
    }
}

fn trim_card_slots<T>(
    slots: &mut [Option<T>],
    keep: usize,
    current_time: Instant,
    soft_hold: Duration,
    details: impl Fn(&T) -> (bool, Option<Instant>),
    released: &mut Vec<T>,
) {
    let hold = if keep == 0 { Duration::ZERO } else { soft_hold };
    let mut empty_count = slots
        .iter()
        .filter(|this_slot| this_slot.as_ref().is_some_and(|x| details(x).0))
        .count();
    if empty_count > keep {
        for slot in slots {
            if empty_count <= keep {
                break;
            }
            if slot.as_ref().is_some_and(|x| {
                let (empty, empty_since) = details(x);
                card_heap_ready_to_trim(empty, empty_since, current_time, hold)
            }) {
                if let Some(this_slot) = slot.take() {
                    released.push(this_slot);
                    empty_count -= 1;
                }
            }
        }
    }
}

const PC_CALM_SAMPLE_INTERVAL: Duration = Duration::from_secs(4);
const PC_PRESSURE_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const PC_PRESSURE_HOLD: Duration = Duration::from_secs(3);

struct PcPressure {
    sampled_at: Option<Instant>,
    consecutive: u8,
}

impl PcPressure {
    /// A positive sample starts one-second polling until pressure clears.
    /// Hosts with more headroom confirm pressure before shortening the hold.
    fn poll(
        &mut self,
        current_time: Instant,
        immediate_host: bool,
        sample: impl FnOnce() -> bool,
    ) -> Option<Duration> {
        let interval = if self.consecutive == 0 {
            PC_CALM_SAMPLE_INTERVAL
        } else {
            PC_PRESSURE_SAMPLE_INTERVAL
        };
        if self
            .sampled_at
            .is_none_or(|then| current_time.saturating_duration_since(then) >= interval)
        {
            self.sampled_at = Some(current_time);
            self.consecutive = if sample() {
                (self.consecutive + 1).min(2)
            } else {
                0
            };
        }
        match (immediate_host, self.consecutive) {
            (true, 1..) => Some(Duration::ZERO),
            (false, 2..) => Some(PC_PRESSURE_HOLD),
            _ => None,
        }
    }
}

/// Releases extra empty PC (`Upload`/`ReadBack`/`Shared`) heaps that have
/// remained idle past [`pc_empty_hold`] (`#3571`), keeping one spare per kind;
/// also trims excess empty `Kind::Card` heaps under VRAM pressure (honoring
/// [`card_empty_hold`] near target when `keep > 0`, and releasing immediately
/// over target when `keep == 0`).
/// Immediately releases empty card-local `ID3D12Heap` slabs beyond `keep`
/// spares per card kind (zero hold delay) so WDDM VRAM measurably drops during
/// proactive high-tier trims and OOM commit-refusal recovery.
pub(crate) fn drain_empty_card_heaps(keep: usize) -> u64 {
    let current_time = Instant::now();
    let mut released = Vec::new();
    for category in CARD_KINDS {
        let mut heaps = Vec::new();
        trim_card_slots(
            &mut pool(category).heaps,
            keep,
            current_time,
            Duration::ZERO,
            |h| (h.empty(), h.empty_since),
            &mut heaps,
        );
        released.extend(heaps.into_iter().map(|heap| (category, heap)));
    }
    let mut raw_bytes = 0u64;
    for (category, heap) in released {
        raw_bytes = raw_bytes.saturating_add(heap.size);
        release_heap(category, heap);
    }
    raw_bytes
}

pub(crate) fn trim_idle() {
    trim_idle_at(
        Instant::now(),
        dedicated(),
        physical_ram(),
        pc_under_pressure,
        || card_pressure_spare_limit(cardmem::figures()),
    );
}

fn trim_idle_at(
    current_time: Instant,
    dedicated: u64,
    ram: u64,
    sample_pc: impl FnOnce() -> bool,
    card_limit: impl FnOnce() -> Option<usize>,
) {
    let immediate_host = low_end(dedicated) || (1..=LOW_RAM).contains(&ram);
    let pressure_hold = {
        let mut pressure = PC_PRESSURE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let hold = pressure.poll(current_time, immediate_host, sample_pc);
        PC_RELEASE_IMMEDIATELY.store(hold == Some(Duration::ZERO), Ordering::Relaxed);
        hold
    };
    let idle_hold = pc_empty_hold();
    let card_limit = card_limit();
    if pressure_hold.is_none() && idle_hold.is_zero() && card_limit.is_none() {
        return;
    }
    let mut released = Vec::new();
    if pressure_hold.is_some() || !idle_hold.is_zero() {
        let hold = pressure_hold.map_or(idle_hold, |hold| hold.min(idle_hold));
        for category in PC_KINDS {
            let mut heaps = Vec::new();
            trim_card_slots(
                &mut pool(category).heaps,
                1,
                current_time,
                hold,
                |h| (h.empty(), h.empty_since),
                &mut heaps,
            );
            released.extend(heaps.into_iter().map(|heap| (category, heap)));
        }
    }
    if let Some(keep) = card_limit {
        for category in CARD_KINDS {
            let mut heaps = Vec::new();
            trim_card_slots(
                &mut pool(category).heaps,
                keep.min(category.spares(dedicated)),
                current_time,
                card_empty_hold(),
                |h| (h.empty(), h.empty_since),
                &mut heaps,
            );
            released.extend(heaps.into_iter().map(|heap| (category, heap)));
        }
    }
    for (category, heap) in released {
        release_heap(category, heap);
    }
    if tracing::enabled!(tracing::Level::DEBUG) {
        for (kind, heaps_created, heaps_released, heaps_live) in card_census() {
            tracing::debug!(
                ?kind,
                heaps_created,
                heaps_released,
                heaps_live,
                "placed buffer heap census"
            );
        }
    }
}

fn pc_under_pressure() -> bool {
    let shared = host::host_if_initialized()
        .and_then(|value| value.video_memory())
        .map(|[_, _, allowance, consumed]| (allowance, consumed));
    pc_pressure_for(physical_memory(), shared)
}

fn pc_pressure_for(physical: Option<(u64, u64)>, non_local: Option<(u64, u64)>) -> bool {
    non_local.is_some_and(|(allowance, consumed)| {
        allowance != 0 && u128::from(consumed) * 4 > u128::from(allowance) * 3
    }) || physical.is_some_and(|(total, available)| available < (total / 16).max(512 << 20))
}

pub(crate) fn card_census() -> [(Kind, u64, u64, usize); CARD_KINDS.len()] {
    CARD_KINDS.map(|category| {
        let i = category as usize;
        (
            category,
            CREATED[i].load(Ordering::Relaxed),
            RELEASED[i].load(Ordering::Relaxed),
            pool(category).heaps.iter().flatten().count(),
        )
    })
}

#[derive(Default)]
pub(crate) struct VramSnapshot {
    pub(crate) card: HeapTotals,
    pub(crate) pc: HeapTotals,
}

#[derive(Default)]
pub(crate) struct HeapTotals {
    pub(crate) live: usize,
    pub(crate) live_bytes: u64,
    pub(crate) empty: usize,
    pub(crate) empty_bytes: u64,
    pub(crate) lost_pieces: u64,
}

pub(crate) fn vram_snapshot() -> VramSnapshot {
    let summarize = |kinds: &[Kind]| {
        let mut totals = HeapTotals::default();
        for &category in kinds {
            for heap in pool(category).heaps.iter().flatten() {
                totals.live += 1;
                totals.live_bytes += heap.size;
                if heap.empty() {
                    totals.empty += 1;
                    totals.empty_bytes += heap.size;
                }
            }
        }
        totals
    };
    VramSnapshot {
        card: summarize(&CARD_KINDS),
        pc: summarize(&PC_KINDS),
    }
}

/// On each PC pool, live heaps include empty spares. Released figures are cumulative.
#[derive(Default)]
pub(crate) struct PcCensus {
    pub(crate) live: usize,
    pub(crate) live_bytes: u64,
    pub(crate) empty: usize,
    pub(crate) empty_bytes: u64,
    pub(crate) released: u64,
    pub(crate) released_bytes: u64,
}

pub(crate) fn pc_census() -> [(Kind, PcCensus); PC_KINDS.len()] {
    PC_KINDS.map(|category| {
        let i = category as usize;
        let mut census = PcCensus {
            released: RELEASED[i].load(Ordering::Relaxed),
            released_bytes: PC_RELEASED_BYTES[i].load(Ordering::Relaxed),
            ..PcCensus::default()
        };
        for heap in pool(category).heaps.iter().flatten() {
            census.live += 1;
            census.live_bytes += heap.size;
            if heap.empty() {
                census.empty += 1;
                census.empty_bytes += heap.size;
            }
        }
        (category, census)
    })
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods {
    query: Piece::query,
    add_ref: Piece::add_ref,
    release: Piece::release,
};

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(
        current: *mut c_void,
        interface_id: *const GUID,
        output: *mut *mut c_void,
    ) -> HRESULT {
        if output.is_null() {
            return Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !interface_id.is_null() && *interface_id == IUnknown::IID {
                Piece::add_ref(current);
                *output = current;
                return Win32::Foundation::S_OK;
            }
            *output = ptr::null_mut();
        }
        Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(current: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*current.cast::<Piece>() }
            .refs
            .fetch_add(1, Ordering::Relaxed)
            + 1
    }

    unsafe extern "system" fn release(current: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*current.cast::<Piece>() }
            .refs
            .fetch_sub(1, Ordering::AcqRel)
            - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(current.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`. On `None` the caller can make a
/// committed buffer, including when the placed resource refuses its tag.
/// Its bytes are not zeroed.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    category: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    current_state: D3D12_RESOURCE_STATES,
    flag_bits: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let dedicated = dedicated();
    let category = fit_or_card(category.resolved(dedicated), size, dedicated);
    buffer_with(
        device,
        category,
        pool,
        size,
        current_state,
        flag_bits,
        heap_size(category, dedicated),
        |buffer, piece| {
            // SAFETY: the live resource takes its own reference on success.
            unsafe { buffer.SetPrivateDataInterface(&KEY, piece) }
        },
    )
}

#[track_caller]
fn buffer_with(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    current_state: D3D12_RESOURCE_STATES,
    flag_bits: D3D12_RESOURCE_FLAGS,
    raw_bytes: u64,
    attach: impl FnOnce(&ID3D12Resource, &IUnknown) -> windows::core::Result<()>,
) -> Option<ID3D12Resource> {
    let length = piece_len(kind, size, raw_bytes)?;
    let (heap, number, location) = take(device, kind, raw_bytes, length)?;
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flag_bits,
        ..Default::default()
    };
    let mut created: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe {
        device.CreatePlacedResource(
            &heap,
            location,
            &descriptor,
            current_state,
            None,
            &mut created,
        )
    };
    let Some(buffer) = placed.as_ref().ok().and(created) else {
        give(kind, number, location, length);
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at: location,
        len: length,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // The last release of the piece balances this on either path.
    crate::hostmem::piece(pool, kind.place(), length);
    PLACED.fetch_add(1, Ordering::Relaxed);
    if let Err(error) = attach(&buffer, &unknown) {
        // Destroy the unpublished resource before the piece's last reference
        // returns the range to the pool.
        drop(buffer);
        drop(unknown);
        static SAID: Once = Once::new();
        SAID.call_once(|| tracing::warn!(%error, ?kind, size, "a placed buffer refused its heap piece: committed instead (said once)"));
        return None;
    }
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(
    device: &ID3D12Device,
    category: Kind,
    pool: crate::hostmem::Pool,
    length: u64,
) -> Option<Tiles> {
    if length == 0 || !length.is_multiple_of(STEP) {
        return None;
    }
    let dedicated = dedicated();
    let category = fit_or_card(
        geometry_tiles(category, pool, dedicated, length).resolved(dedicated),
        length,
        dedicated,
    );
    let raw_bytes = heap_size(category, dedicated);
    let length = piece_len(category, length, raw_bytes)?;
    let (heap, number, location) = take(device, category, raw_bytes, length)?;
    crate::hostmem::piece(pool, category.place(), length);
    Some(Tiles {
        heap,
        number,
        at: location,
        len: length,
        kind: category,
        pool,
    })
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = POOLS
        .iter()
        .map(|pool| {
            pool.lock()
                .unwrap_or_else(|error| error.into_inner())
                .heaps
                .iter()
                .flatten()
                .count() as u64
        })
        .sum();
    [
        PLACED.load(Ordering::Relaxed),
        RETURNED.load(Ordering::Relaxed),
        0, // Retained for the pieces-lost telemetry field.
        heaps,
        HEAPS_RELEASED.load(Ordering::Relaxed),
    ]
}

pub(crate) fn driving_counts() -> [u64; 5] {
    [
        PLACED.load(Ordering::Relaxed),
        RETURNED.load(Ordering::Relaxed),
        0, // Retained for the pieces-lost telemetry field.
        CREATED
            .iter()
            .map(|created| created.load(Ordering::Relaxed))
            .sum(),
        HEAPS_RELEASED.load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hostmem;
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_11_0, ID3DDestructionNotifier};

    #[test]
    fn private_data_failure_rolls_back_card_and_pc_buffers() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::private_data_failure_rolls_back_card_and_pc_buffers"
            ),
            None,
            || {
                static RETURNED_AT_DESTRUCTION: AtomicU64 = AtomicU64::new(u64::MAX);
                unsafe extern "system" fn destroyed(_: *mut c_void) {
                    RETURNED_AT_DESTRUCTION
                        .store(RETURNED.load(Ordering::Relaxed), Ordering::Relaxed);
                }

                let mut device: Option<ID3D12Device> = None;
                // SAFETY: the output is live and a null adapter selects the default.
                unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.unwrap();
                let device = device.unwrap();
                let pool = hostmem::Pool::Copies;
                for (category, current_state) in [
                    (Kind::Card, D3D12_RESOURCE_STATE_COMMON),
                    (Kind::Upload, D3D12_RESOURCE_STATE_GENERIC_READ),
                ] {
                    RETURNED_AT_DESTRUCTION.store(u64::MAX, Ordering::Relaxed);
                    let returned = RETURNED.load(Ordering::Relaxed);
                    let place = category.place() as usize;
                    let earlier = hostmem::now();
                    let failed = buffer_with(
                        &device,
                        category,
                        pool,
                        STEP,
                        current_state,
                        D3D12_RESOURCE_FLAG_NONE,
                        HEAP,
                        |buffer, _| {
                            let notifier = buffer.cast::<ID3DDestructionNotifier>().unwrap();
                            // SAFETY: the callback uses only static data and ignores the context pointer.
                            unsafe {
                                notifier
                                    .RegisterDestructionCallback(Some(destroyed), std::ptr::null())
                            }
                            .unwrap();
                            Err(E_FAIL.into())
                        },
                    );
                    assert!(failed.is_none(), "{category:?}: the caller must fall back");
                    assert_eq!(
                        RETURNED_AT_DESTRUCTION.load(Ordering::Relaxed),
                        returned,
                        "{category:?}: resource dropped first"
                    );
                    assert_eq!(
                        RETURNED.load(Ordering::Relaxed),
                        returned + 1,
                        "{category:?}: range returned once"
                    );
                    assert_eq!(counts()[2], 0);
                    let census = vram_snapshot();
                    assert_eq!((census.card.lost_pieces, census.pc.lost_pieces), (0, 0));
                    assert_eq!(
                        hostmem::now().pools[pool as usize][place],
                        earlier.pools[pool as usize][place]
                    );
                    {
                        let pool = super::pool(category);
                        let parent = pool.heaps[0].as_ref().unwrap();
                        assert_eq!(parent.size, HEAP);
                        assert_eq!(parent.free_bytes, HEAP);
                        assert_eq!(parent.free, BTreeMap::from([(0, HEAP)]));
                    }

                    // Make a second spare so the failed buffer's parent can be reclaimed.
                    let (heap, parent, location) = take(&device, category, HEAP, HEAP).unwrap();
                    assert_eq!((parent, location), (0, 0));
                    let (spare, slot, spare_at) = take(&device, category, HEAP, HEAP).unwrap();
                    assert_ne!(parent, slot);
                    drop((heap, spare));
                    put_back(category, slot, spare_at, HEAP);
                    put_back(category, parent, location, HEAP);
                    trim_idle_at(Instant::now(), 0, LOW_RAM, || true, || Some(0));
                    assert!(
                        super::pool(category).heaps[parent].is_none(),
                        "{category:?}: failed buffer's parent reclaimed"
                    );
                    assert_eq!(RETURNED.load(Ordering::Relaxed), returned + 1);
                }
            },
        );
    }

    #[test]
    fn pc_heap_size_follows_physical_ram_and_override() {
        let vram = 24 << 30;
        for (ram, mib) in [(15, 64), (23, 64), (31, 64), (32, 64), (47, 128), (63, 128)] {
            assert_eq!(pc_heap_size(vram, ram << 30, None), mib << 20);
        }
        assert_eq!(pc_heap_size(8 << 30, 63 << 30, None), 64 << 20);
        assert_eq!(pc_heap_size(vram, 0, None), 128 << 20);
        for (value, mib) in [
            (" 32 ", 32),
            ("64", 64),
            ("128", 128),
            ("1", 32),
            ("256", 128),
        ] {
            let raw_bytes = pc_heap_override(Some(value));
            assert_eq!(pc_heap_size(vram, 63 << 30, raw_bytes), mib << 20);
            assert_eq!(pc_heap_size(8 << 30, 15 << 30, raw_bytes), mib << 20);
        }
        assert_eq!(pc_heap_override(Some("bad")), None);
        for category in PC_KINDS {
            assert_eq!(piece_len(category, 32 << 20, 64 << 20), Some(32 << 20));
            assert_eq!(piece_len(category, 32 << 20, 32 << 20), None);
        }
    }

    #[test]
    fn heap_size_reads_pc_override_for_all_pc_kinds_without_resizing_card_heaps() {
        // The override is read once per process. Test each value in a fresh libtest instance.
        const EXPECTED_MIB: &str = "VELO_TEST_PC_HEAP_EXPECTED_MIB";
        let name = concat!(
            module_path!(),
            "::heap_size_reads_pc_override_for_all_pc_kinds_without_resizing_card_heaps"
        )
        .split_once("::")
        .unwrap()
        .1;
        if let Ok(mib) = std::env::var(EXPECTED_MIB) {
            let raw_bytes = mib.parse::<u64>().unwrap() << 20;
            for vram in [8 << 30, 24 << 30] {
                for category in PC_KINDS {
                    assert_eq!(heap_size(category, vram), raw_bytes);
                }
            }
            assert_eq!(heap_size(Kind::Card, 8 << 30), 64 << 20);
            assert_eq!(heap_size(Kind::Card, 24 << 30), 128 << 20);
            return;
        }
        for (value, mib) in [("32", "32"), ("64", "64"), ("128", "128")] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(EXPECTED_MIB, mib)
                .env("VELO_PC_HEAP_MB", value)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "VELO_PC_HEAP_MB={value}: {}
{stdout}
{}",
                output.status,
                String::from_utf8_lossy(&output.stderr),
            );
        }
    }

    #[test]
    fn idle_sweep_samples_pc_pressure_on_large_hosts_and_limits_the_calm_rate() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::idle_sweep_samples_pc_pressure_on_large_hosts_and_limits_the_calm_rate"
            ),
            None,
            || {
                let begin = Instant::now();
                let calls = std::cell::Cell::new(0);
                let sweep = |seconds, pressured| {
                    trim_idle_at(
                        begin + Duration::from_secs(seconds),
                        24 << 30,
                        32 << 30,
                        || {
                            calls.set(calls.get() + 1);
                            pressured
                        },
                        || None,
                    )
                };
                sweep(0, false);
                for second in 1..4 {
                    sweep(second, true);
                }
                assert_eq!(calls.get(), 1);
                sweep(4, true);
                assert_eq!(calls.get(), 2);
                assert_eq!(PC_PRESSURE.lock().unwrap().consecutive, 1);
                sweep(5, true);
                assert_eq!(calls.get(), 3);
                assert_eq!(PC_PRESSURE.lock().unwrap().consecutive, 2);
                assert!(!PC_RELEASE_IMMEDIATELY.load(Ordering::Relaxed));
                sweep(6, false);
                sweep(7, true);
                assert_eq!(calls.get(), 4);
                assert_eq!(PC_PRESSURE.lock().unwrap().consecutive, 0);
            },
        );
    }

    #[test]
    fn pc_pressure_confirmation_keeps_a_three_second_hold_on_large_hosts() {
        let begin = Instant::now();
        let second = Duration::from_secs(1);
        let mut monitor = PcPressure {
            sampled_at: None,
            consecutive: 0,
        };
        assert_eq!(monitor.poll(begin, false, || true), None);
        assert_eq!(monitor.poll(begin + second, false, || false), None);
        assert_eq!(monitor.poll(begin + second * 5, false, || true), None);
        assert_eq!(
            monitor.poll(begin + second * 6, false, || true),
            Some(second * 3)
        );
        assert_eq!(monitor.poll(begin + second * 7, false, || false), None);

        let mut monitor = PcPressure {
            sampled_at: None,
            consecutive: 0,
        };
        assert_eq!(monitor.poll(begin, true, || true), Some(Duration::ZERO));
    }

    #[test]
    fn pc_pressure_applies_to_32_and_64_gib_hosts() {
        for ram in [32_u64 << 30, 64 << 30] {
            let threshold = ram / 16;
            let allowance = ram / 2;
            assert!(pc_pressure_for(Some((ram, threshold - 1)), None));
            assert!(!pc_pressure_for(Some((ram, threshold)), None));
            assert!(pc_pressure_for(
                Some((ram, ram / 2)),
                Some((allowance, allowance * 3 / 4 + 1))
            ));
            assert!(!pc_pressure_for(
                Some((ram, ram / 2)),
                Some((allowance, allowance * 3 / 4))
            ));
        }
        assert!(pc_pressure_for(
            Some((4 << 30, (512 << 20) - 1)),
            Some((0, 1))
        ));
        assert!(!pc_pressure_for(None, Some((0, 1))));
    }

    #[test]
    fn card_spares_are_six_from_a_20_gb_class_card_and_follow_the_switch() {
        const GIB: u64 = 1 << 30;
        assert_eq!(card_spares_for(None, 0), 1);
        assert_eq!(card_spares_for(None, 12 * GIB), 1);
        assert_eq!(card_spares_for(None, 16_376 << 20), 1);
        assert_eq!(card_spares_for(None, 16 * GIB), 1);
        assert_eq!(card_spares_for(None, 20 * GIB), 6);
        assert_eq!(card_spares_for(None, 24 * GIB), 6);
        assert_eq!(card_spares_for(None, 32 * GIB), 6);
        assert_eq!(card_spares_for(Some("x"), 32 * GIB), 6);
        assert_eq!(card_spares_for(Some("6"), 8 * GIB), 6);
        assert_eq!(card_spares_for(Some(" 2 "), 32 * GIB), 2);
        assert_eq!(card_spares_for(Some("0"), 32 * GIB), 1);
        assert_eq!(card_spares_for(Some("99"), 32 * GIB), 32);
        assert!(!large_card(16 * GIB));
        assert!(large_card(20 * GIB));
        assert!(large_card(24 * GIB));
    }

    #[test]
    fn card_pressure_spare_limit_tightens_near_and_over_target() {
        let callback = |allowance: u64, consumed: u64| {
            Some(crate::cardmem::Figures {
                budget: allowance,
                system: allowance,
                used: consumed,
                non_local: [0, 0],
            })
        };
        let allowance = 14_400 << 20;
        let target = crate::cardmem::Figures {
            budget: allowance,
            system: allowance,
            used: 0,
            non_local: [0, 0],
        }
        .target();
        let reserve = crate::cardmem::Figures {
            budget: allowance,
            system: allowance,
            used: 0,
            non_local: [0, 0],
        }
        .reserve();
        assert_eq!(card_pressure_spare_limit(None), None);
        assert_eq!(
            card_pressure_spare_limit(callback(allowance, target - reserve - 1)),
            None
        );
        assert_eq!(
            card_pressure_spare_limit(callback(allowance, target - reserve)),
            Some(1)
        );
        assert_eq!(
            card_pressure_spare_limit(callback(allowance, target)),
            Some(1)
        );
        assert_eq!(
            card_pressure_spare_limit(callback(allowance, target + 1)),
            Some(0)
        );
    }

    #[test]
    fn soft_card_trim_requires_three_second_empty_hold() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let hold = Duration::from_secs(3);
        assert!(!card_heap_ready_to_trim(
            false,
            Some(t0),
            t0 + Duration::from_secs(10),
            hold
        ));
        assert!(!card_heap_ready_to_trim(
            true,
            None,
            t0 + Duration::from_secs(10),
            hold
        ));
        assert!(!card_heap_ready_to_trim(
            true,
            Some(t0),
            t0 + Duration::from_millis(2_999),
            hold
        ));
        assert!(card_heap_ready_to_trim(
            true,
            Some(t0),
            t0 + Duration::from_secs(3),
            hold
        ));
        assert!(card_heap_ready_to_trim(true, None, t0, Duration::ZERO));
    }

    #[test]
    fn one_second_old_empty_card_heap_retained_near_target_and_released_over_target() {
        use std::time::{Duration, Instant};

        #[derive(Debug, Clone, PartialEq, Eq)]
        struct FakeCardHeap {
            id: u32,
            empty: bool,
            empty_since: Option<Instant>,
        }

        let allowance = 14_400 << 20;
        let target = crate::cardmem::Figures {
            budget: allowance,
            system: allowance,
            used: 0,
            non_local: [0, 0],
        }
        .target();
        let t0 = Instant::now();
        let t_1s = t0 + Duration::from_secs(1);
        let t_3s = t0 + Duration::from_secs(3);
        let soft_hold = Duration::from_secs(3);

        // Near-target tier (`used == target` -> `keep == 1`):
        // Even with two 1-second-old empty heaps (`empty_count > keep`), `keep > 0`
        // keeps the 3-second dwell so neither trims at 1 s; at 3 s one spare trims.
        let near_keep = card_pressure_spare_limit(Some(crate::cardmem::Figures {
            budget: allowance,
            system: allowance,
            used: target,
            non_local: [0, 0],
        }))
        .expect("near-target limit");
        assert_eq!(near_keep, 1);
        let mut near_slots = vec![
            Some(FakeCardHeap {
                id: 0,
                empty: true,
                empty_since: Some(t0),
            }),
            Some(FakeCardHeap {
                id: 1,
                empty: true,
                empty_since: Some(t0),
            }),
        ];
        let mut near_released = Vec::new();
        trim_card_slots(
            &mut near_slots,
            near_keep,
            t_1s,
            soft_hold,
            |h| (h.empty, h.empty_since),
            &mut near_released,
        );
        assert!(
            near_released.is_empty(),
            "keep > 0 must retain 1s-old empty card heaps"
        );
        assert_eq!(near_slots.iter().flatten().count(), 2);

        trim_card_slots(
            &mut near_slots,
            near_keep,
            t_3s,
            soft_hold,
            |h| (h.empty, h.empty_since),
            &mut near_released,
        );
        assert_eq!(near_released.len(), 1);
        assert_eq!(near_slots.iter().flatten().count(), 1);

        // Over-target tier (`used == target + 1` -> `keep == 0`):
        // Zero-spare pressure uses `Duration::ZERO`, releasing a 1-second-old empty
        // card heap immediately while leaving any non-empty card heap untouched.
        let over_keep = card_pressure_spare_limit(Some(crate::cardmem::Figures {
            budget: allowance,
            system: allowance,
            used: target + 1,
            non_local: [0, 0],
        }))
        .expect("over-target limit");
        assert_eq!(over_keep, 0);
        let mut over_slots = vec![
            Some(FakeCardHeap {
                id: 10,
                empty: true,
                empty_since: Some(t0),
            }),
            Some(FakeCardHeap {
                id: 11,
                empty: false,
                empty_since: None,
            }),
        ];
        let mut over_released = Vec::new();
        trim_card_slots(
            &mut over_slots,
            over_keep,
            t_1s,
            soft_hold,
            |h| (h.empty, h.empty_since),
            &mut over_released,
        );
        assert_eq!(over_released.len(), 1);
        assert_eq!(over_released[0].id, 10);
        assert!(over_slots[0].is_none());
        assert!(over_slots[1].is_some());
    }
}

#[cfg(test)]
mod lifetime_heap_tests {
    use super::*;

    #[test]
    fn card_take_retries_growth_after_a_transient_heap_refusal() {
        let table = empty_pools();
        let start = Instant::now();
        for category in CARD_KINDS {
            let calls = std::cell::Cell::new(0);
            let take_at = |current_time| {
                let size = card_heap_size(category, 6 << 30);
                take_with(
                    &table,
                    category,
                    size,
                    STEP,
                    false,
                    || current_time,
                    |descriptor| {
                        assert_eq!(descriptor.SizeInBytes, size);
                        calls.set(calls.get() + 1);
                        Grown::Refused
                    },
                )
            };
            assert!(matches!(take_at(start), Ok(None)));
            assert_eq!(calls.get(), 1, "{category:?} first CreateHeap");
            assert!(matches!(
                take_at(start + HEAP_RETRY_DELAY - Duration::from_millis(1)),
                Ok(None)
            ));
            assert_eq!(calls.get(), 1, "{category:?} cooling down");
            assert!(matches!(take_at(start + HEAP_RETRY_DELAY), Ok(None)));
            assert_eq!(calls.get(), 2, "{category:?} retries CreateHeap");
        }
    }

    #[test]
    fn a_held_kind_never_blocks_a_take_of_another_kind() {
        let table = empty_pools();
        let begin = Instant::now();
        let retained = lock_pool(&table, Kind::Card);
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let table = &table;
            for category in [Kind::Upload, Kind::CardSlabs, Kind::CardTiles] {
                let done = done.clone();
                scope.spawn(move || {
                    let size = heap_size(category, 6 << 30);
                    let taken = take_with(
                        table,
                        category,
                        size,
                        STEP,
                        false,
                        || begin,
                        |_| Grown::Refused,
                    );
                    done.send((category, matches!(taken, Ok(None)))).unwrap();
                });
            }
            let mut visited = Vec::new();
            for _ in 0..3 {
                let actual = finished.recv_timeout(Duration::from_secs(5));
                visited.push(actual);
            }
            drop(retained);
            for actual in visited {
                let (category, rejected) =
                    actual.expect("a take of another kind waited on the held Card pool");
                assert!(rejected, "{category:?}: refused growth leaves no piece");
            }
        });
        assert!(lock_pool(&table, Kind::Card).refused_at.is_none());
        for category in [Kind::Upload, Kind::CardSlabs, Kind::CardTiles] {
            assert!(
                lock_pool(&table, category).refused_at.is_some(),
                "{category:?}"
            );
        }
    }

    #[test]
    fn a_denied_growth_does_not_start_the_refusal_cooldown() {
        let table = empty_pools();
        let begin = Instant::now();
        let calls = std::cell::Cell::new(0);
        let size = card_heap_size(Kind::CardSlabs, 6 << 30);
        let denied = take_with(
            &table,
            Kind::CardSlabs,
            size,
            STEP,
            false,
            || begin,
            |_| {
                calls.set(calls.get() + 1);
                Grown::Denied
            },
        );
        assert!(matches!(denied, Err(Denied)));
        let refused = take_with(
            &table,
            Kind::CardSlabs,
            size,
            STEP,
            false,
            || begin,
            |_| {
                calls.set(calls.get() + 1);
                Grown::Refused
            },
        );
        assert!(matches!(refused, Ok(None)));
        assert_eq!(calls.get(), 2);
        assert!(lock_pool(&table, Kind::CardSlabs).heaps.is_empty());
    }

    #[test]
    fn heap_sizes_and_piece_limits_follow_physical_vram() {
        let tiny = 6 << 30;
        let small = 8 << 30;
        for (kind, tiny_mib, small_mib) in [
            (Kind::Card, 32, 64),
            (Kind::CardSlabs, 2, 8),
            (Kind::CardTiles, 16, 16),
            (Kind::CardRtTiles, 2, 8),
            (Kind::CardGeomTiles, 4, 4),
        ] {
            assert_eq!(kind.resolved_with(tiny, false, true), kind);
            assert_eq!(card_heap_size(kind, tiny), tiny_mib << 20);
            assert_eq!(card_heap_size(kind, small), small_mib << 20);
            let entire = matches!(kind, Kind::CardSlabs | Kind::CardGeomTiles);
            let limit = if entire {
                tiny_mib << 20
            } else {
                tiny_mib << 19
            };
            assert_eq!(
                piece_len(kind, limit, card_heap_size(kind, tiny)),
                Some(limit)
            );
            assert_eq!(piece_len(kind, limit + 1, card_heap_size(kind, tiny)), None);
        }
    }

    #[test]
    fn high_vram_keeps_the_legacy_card_heap_for_transient_kinds_and_with_the_kill_switch() {
        for vram in [16 << 30, 20 << 30, 96 << 30] {
            for mid in [false, true] {
                for category in CARD_KINDS {
                    assert_eq!(category.resolved_with(vram, mid, false), Kind::Card);
                }
                for category in [Kind::Card, Kind::CardTiles] {
                    assert_eq!(category.resolved_with(vram, mid, true), Kind::Card);
                    assert_eq!(card_heap_size_with(category, vram, mid), 128 << 20);
                    assert_eq!(
                        piece_len(category, 32 << 20, card_heap_size_with(category, vram, mid)),
                        Some(32 << 20)
                    );
                }
            }
            assert_eq!(
                card_spares_for(None, vram),
                if vram >= 20 << 30 { 6 } else { 1 }
            );
        }
        for category in [Kind::Card, Kind::CardTiles] {
            assert_eq!(category.resolved_with(10 << 30, false, true), Kind::Card);
            assert_eq!(card_heap_size_with(category, 10 << 30, false), 128 << 20);
        }
    }

    #[test]
    fn high_vram_isolates_stationary_slab_ray_tracing_and_geometry_heaps() {
        use crate::hostmem::Pool as Use;
        for vram in [10 << 30, 16 << 30, 20 << 30, 32 << 30, 96 << 30] {
            for (category, mib) in [
                (Kind::CardSlabs, 16),
                (Kind::CardRtTiles, 16),
                (Kind::CardGeomTiles, 32),
            ] {
                assert_eq!(
                    category.resolved_with(vram, false, true),
                    category,
                    "{vram} {category:?}"
                );
                assert_eq!(
                    card_heap_size_with(category, vram, false),
                    mib << 20,
                    "{vram} {category:?}"
                );
                assert_eq!(category.spares(vram), 0);
            }
            assert_eq!(
                geometry_tiles_with(Kind::CardTiles, Use::Geometry, vram, 4 << 20, false, true),
                Kind::CardGeomTiles
            );
            assert_eq!(
                geometry_tiles_with(Kind::CardTiles, Use::RayTracing, vram, STEP, false, true),
                Kind::CardRtTiles
            );
            assert_eq!(
                geometry_tiles_with(Kind::CardTiles, Use::RayTracing, vram, 1 << 20, false, true),
                Kind::CardRtTiles
            );
            assert_eq!(
                geometry_tiles_with(
                    Kind::CardTiles,
                    Use::RayTracing,
                    vram,
                    16 << 20,
                    false,
                    true
                ),
                Kind::CardTiles
            );
            assert_eq!(
                geometry_tiles_with(Kind::CardTiles, Use::Copies, vram, STEP, false, true),
                Kind::CardTiles
            );
            assert_eq!(
                geometry_tiles_with(Kind::CardTiles, Use::Geometry, vram, 4 << 20, false, false),
                Kind::CardTiles
            );
            assert_eq!(
                geometry_tiles_with(Kind::Card, Use::Geometry, vram, 4 << 20, false, true),
                Kind::Card
            );
        }
        assert_eq!(Kind::CardSlabs.resolved_with(0, false, true), Kind::Card);
        assert_eq!(card_heap_size_with(Kind::CardSlabs, 0, false), 128 << 20);
        assert_eq!(
            geometry_tiles_with(Kind::CardTiles, Use::Geometry, 0, 4 << 20, false, true),
            Kind::CardTiles
        );
        assert_eq!(
            piece_len(Kind::CardRtTiles, 8 << 20, LARGE_CARD_SLAB_HEAP),
            Some(8 << 20)
        );
        assert_eq!(
            piece_len(Kind::CardRtTiles, (8 << 20) + 1, LARGE_CARD_SLAB_HEAP),
            None
        );
        assert_eq!(
            piece_len(Kind::CardSlabs, 16 << 20, LARGE_CARD_SLAB_HEAP),
            Some(16 << 20)
        );
        assert_eq!(
            piece_len(Kind::CardGeomTiles, 32 << 20, LARGE_CARD_GEOMETRY_HEAP),
            Some(32 << 20)
        );
        for raw_value in [None, Some(""), Some("1"), Some("on")] {
            assert!(
                crate::perf_flags::flag_on_default_on(raw_value),
                "{raw_value:?}"
            );
        }
        for raw_value in [Some("0"), Some(" off "), Some("FALSE"), Some("no")] {
            assert!(
                !crate::perf_flags::flag_on_default_on(raw_value),
                "{raw_value:?}"
            );
        }
    }

    #[test]
    fn mid_tier_cards_split_the_card_heaps_below_sixteen_gib() {
        for vram in [10u64 << 30, 12 << 30, 16_048 << 20] {
            for (category, mib) in [
                (Kind::Card, 64),
                (Kind::CardTiles, 16),
                (Kind::CardSlabs, 8),
                (Kind::CardRtTiles, 8),
                (Kind::CardGeomTiles, 4),
            ] {
                assert_eq!(
                    category.resolved_with(vram, true, true),
                    category,
                    "{vram} {category:?}"
                );
                assert_eq!(
                    card_heap_size_with(category, vram, true),
                    mib << 20,
                    "{vram} {category:?}"
                );
            }
            assert!(split_card(vram, true));
            assert!(!split_card(vram, false));
        }
        assert!(!split_card(0, true));
        assert!(!split_card(16 << 30, true));
        assert!(split_card(6 << 30, false));
    }

    #[test]
    fn geometry_tiles_get_their_own_small_heap_on_small_cards() {
        use crate::hostmem::Pool as Use;
        let piece = STEP;
        assert_eq!(
            geometry_tiles(Kind::CardTiles, Use::Geometry, 6 << 30, piece),
            Kind::CardGeomTiles
        );
        assert_eq!(
            geometry_tiles(Kind::CardTiles, Use::Geometry, 6656 << 20, 4 << 20),
            Kind::CardGeomTiles
        );
        assert_eq!(
            geometry_tiles(Kind::CardTiles, Use::Geometry, 6 << 30, (4 << 20) + 1),
            Kind::CardTiles
        );
        assert_eq!(
            geometry_tiles(Kind::CardTiles, Use::Geometry, 6 << 30, 8 << 20),
            Kind::CardTiles
        );
        assert_eq!(
            geometry_tiles(Kind::CardTiles, Use::Geometry, (6656 << 20) + 1, piece),
            Kind::CardTiles
        );
        assert_eq!(
            geometry_tiles(Kind::CardTiles, Use::Geometry, 0, piece),
            Kind::CardTiles
        );
        assert_eq!(
            geometry_tiles(Kind::CardTiles, Use::RayTracing, 6 << 30, piece),
            Kind::CardTiles
        );
        assert_eq!(
            geometry_tiles(Kind::Card, Use::Geometry, 6 << 30, piece),
            Kind::Card
        );
        let (heap, length) = (card_heap_size(Kind::CardTiles, 6 << 30), 8 << 20);
        assert_eq!(
            piece_len(
                geometry_tiles(Kind::CardTiles, Use::Geometry, 6 << 30, length),
                length,
                heap
            ),
            Some(length)
        );
        assert!(Kind::CardGeomTiles.on_card());
        assert_eq!(Kind::CardGeomTiles.spares(6 << 30), 0);
        assert_eq!(
            piece_len(Kind::CardGeomTiles, 4 << 20, 4 << 20),
            Some(4 << 20)
        );
        assert_eq!(piece_len(Kind::CardGeomTiles, (4 << 20) + 1, 4 << 20), None);
    }

    #[test]
    #[ignore = "requires a real D3D12 adapter"]
    fn d3d12_lowend_heaps_split_and_trim_under_6gb_budget() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::d3d12_lowend_heaps_split_and_trim_under_6gb_budget"
            ),
            Some("6144"),
            || {
                crate::cardmem::ask(Some(6 << 30));
                let host = crate::host::host().expect("D3D12 host");
                assert_eq!(host.adapter_memory(), 6 << 30);
                assert_eq!(
                    crate::cardmem::figures().expect("DXGI budget").budget,
                    6 << 30
                );
                let card = tiles(&host.device, Kind::Card, crate::hostmem::Pool::Copies, STEP)
                    .expect("transient");
                let slab = tiles(
                    &host.device,
                    Kind::CardSlabs,
                    crate::hostmem::Pool::RayTracing,
                    STEP,
                )
                .expect("slab");
                let rt = tiles(
                    &host.device,
                    Kind::CardRtTiles,
                    crate::hostmem::Pool::RayTracing,
                    STEP,
                )
                .expect("RT tiles");
                let tile = tiles(
                    &host.device,
                    Kind::CardTiles,
                    crate::hostmem::Pool::Geometry,
                    STEP,
                )
                .expect("geometry tiles");
                let pieces = [&card, &slab, &rt, &tile];
                for (index, piece) in pieces.iter().enumerate() {
                    for item in &pieces[index + 1..] {
                        assert_ne!(piece.heap(), item.heap());
                    }
                    assert_eq!(
                        unsafe { piece.heap().GetDesc().SizeInBytes },
                        card_heap_size(piece.kind, 6 << 30)
                    );
                }
                let consumed = host.video_memory().expect("live heap usage")[1];
                drop((card, slab, rt, tile));
                trim_idle();
                let census = card_census();
                for category in [Kind::CardSlabs, Kind::CardRtTiles] {
                    let (_, created, released, alive) = census
                        .iter()
                        .copied()
                        .find(|this_census| this_census.0 == category)
                        .unwrap();
                    assert_eq!((created, released, alive), (1, 1, 0));
                }
                let trimmed = host.video_memory().expect("trimmed heap usage")[1];
                assert!(
                    consumed.saturating_sub(trimmed) >= 2 << 20,
                    "DXGI usage {consumed} -> {trimmed}"
                );
            },
        );
    }

    #[test]
    fn commit_refusal_reclaims_retries_once_and_clears_refused_at() {
        let table = empty_pools();
        let begin = Instant::now();
        let size = card_heap_size(Kind::Card, 8 << 30);

        // Double OOM refusal with VELO_COMMIT_GIVE_BACK=1: triggers reclaim ONCE, retries ONCE (2 attempts), sets refused_at.
        let mut attempts = 0u32;
        let mut reclaims = 0u32;
        let res = take_with_commit_retry(
            &table,
            Kind::Card,
            size,
            STEP,
            false,
            || begin,
            true,
            || {
                reclaims += 1;
                64 << 20
            },
            |_| {
                attempts += 1;
                Grown::RefusedOom
            },
        );
        assert!(matches!(res, Ok(None)));
        assert_eq!(
            attempts, 2,
            "must retry CreateHeap strictly once on E_OUTOFMEMORY"
        );
        assert_eq!(reclaims, 1, "must run emergency reclaim strictly once");
        assert!(lock_pool(&table, Kind::Card).refused_at.is_some());

        // Subsequent call inside HEAP_RETRY_DELAY honors cooldown without retrying.
        let mut cooled_attempts = 0u32;
        let cooled = take_with_commit_retry(
            &table,
            Kind::Card,
            size,
            STEP,
            false,
            || begin + HEAP_RETRY_DELAY - Duration::from_millis(1),
            true,
            || 0,
            |_| {
                cooled_attempts += 1;
                Grown::RefusedOom
            },
        );
        assert!(matches!(cooled, Ok(None)));
        assert_eq!(cooled_attempts, 0);

        // VELO_COMMIT_GIVE_BACK=0 skips reclaim and retry completely.
        let table_off = empty_pools();
        let (mut attempts_off, mut reclaims_off) = (0u32, 0u32);
        let res_off = take_with_commit_retry(
            &table_off,
            Kind::Card,
            size,
            STEP,
            false,
            || begin,
            false,
            || {
                reclaims_off += 1;
                0
            },
            |_| {
                attempts_off += 1;
                Grown::RefusedOom
            },
        );
        assert!(matches!(res_off, Ok(None)));
        assert_eq!(
            (attempts_off, reclaims_off),
            (1, 0),
            "VELO_COMMIT_GIVE_BACK=0 must not retry or reclaim"
        );
        assert!(lock_pool(&table_off, Kind::Card).refused_at.is_some());
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn d3d12_heaps_commit_refusal_first_oom_recovers_and_keeps_refused_at_none() {
        let host = crate::host::host().expect("D3D12 host");
        let table = empty_pools();
        let begin = Instant::now();
        let size = 16 << 20;
        let mut attempts = 0u32;
        let mut reclaims = 0u32;
        let res = take_with_commit_retry(
            &table,
            Kind::Card,
            size,
            STEP,
            false,
            || begin,
            true,
            || {
                reclaims += 1;
                size
            },
            |descriptor| {
                attempts += 1;
                if attempts == 1 {
                    Grown::RefusedOom
                } else {
                    match create_heap(&host.device, Kind::Card, size, descriptor) {
                        Ok(heap) => Grown::Made(heap, false),
                        Err(_) => Grown::RefusedOom,
                    }
                }
            },
        );
        assert!(
            matches!(res, Ok(Some(_))),
            "first CreateHeap E_OUTOFMEMORY must recover on single retry"
        );
        assert_eq!((attempts, reclaims), (2, 1));
        assert!(
            lock_pool(&table, Kind::Card).refused_at.is_none(),
            "recovered allocation must leave refused_at == None"
        );
    }
}
