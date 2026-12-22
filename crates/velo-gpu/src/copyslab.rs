//! Standing PC-memory slabs for small (< 1 MiB) mirrored title buffer copies
//! (`VELO_COPY_SLABS`, on by default) and single-maker deduplication
//! (`VELO_ONE_MAKER`, on by default) in `crate::shadow::lookup`.
//!
//! - **Standing slabs:** Pre-places and maps 64 KiB..960 KiB buffers in 4 MiB
//!   Write-Back L0 custom heaps on a background worker (`velo-copy-slabs`),
//!   avoiding 100-420 ms frame-thread kernel `CreateCommittedResource` stalls.
//!   Returned pieces wait until every external COM reference is gone and every
//!   in-flight GPU submission finishes (`crate::host::retire`), and are then
//!   zeroed before reuse so unwritten reads see zeros just like committed
//!   buffers.
//! - **One maker:** Prevents 2-8 recording threads from racing to allocate
//!   identical host copies for the same newly touched title buffer
//!   simultaneously, with a TLS re-entrancy guard and 200 ms timeout.

use crate::heaps;
use crate::host;
use crate::hostmem;
use crate::hostmem::Pool;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::env;
use std::mem;
use std::ptr;
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

const STEP: u64 = 64 << 10;
/// Size classes 1..=15 (64 KiB to 960 KiB), index = class - 1.
const CLASSES: usize = 15;
/// Target bytes per standing PC slab heap.
const HEAP_TARGET: u64 = 4 << 20;

fn class_of(size: u64) -> Option<usize> {
    if size == 0 || !size.is_multiple_of(STEP) {
        return None;
    }
    let c = (size / STEP) as usize;
    (1..=CLASSES).contains(&c).then_some(c - 1)
}

fn class_bytes(number: usize) -> u64 {
    (number as u64 + 1) * STEP
}

fn pieces_per_heap(number: usize) -> u64 {
    (HEAP_TARGET / class_bytes(number)).max(4)
}

// ------------------------------------------------------------ switches

/// `VELO_COPY_SLABS` (on by default; `0`/`off`/`false`/`no` disables).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !env::var("VELO_COPY_SLABS").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
        });
        tracing::info!(
            on,
            bound_mb = bound() >> 20,
            "copy slabs: standing PC heaps for small (<1 MiB) mirrored buffer copies (VELO_COPY_SLABS)"
        );
        on
    })
}

fn bound() -> u64 {
    static B: OnceLock<u64> = OnceLock::new();
    *B.get_or_init(|| {
        env::var("VELO_COPY_SLABS_MB")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(256)
            .clamp(16, 4096)
            << 20
    })
}

/// `VELO_ONE_MAKER` (on by default; `0`/`off`/`false`/`no` disables).
pub(crate) fn one_maker_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !env::var("VELO_ONE_MAKER").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
        });
        tracing::info!(
            on,
            "one maker: deduplicate concurrent host copy creation in shadow::lookup (VELO_ONE_MAKER)"
        );
        on
    })
}

// ------------------------------------------------------------ standing PC slabs

struct Piece {
    resource: ID3D12Resource,
    data: *mut u8,
    heap: usize,
    /// Stamped by the worker when this piece enters the zeroed free stock.
    free_since: Instant,
}
// SAFETY: D3D12 resources are free-threaded; `data` is a persistent CPU mapping
// of `resource` that remains valid for its lifetime.
unsafe impl Send for Piece {}

struct SlabHeap {
    _heap: ID3D12Heap,
    /// Successfully placed and mapped pieces (creation may stop partway).
    pieces: usize,
}

struct Class {
    /// An index is reused only after all pieces at that index are destroyed.
    heaps: Vec<Option<SlabHeap>>,
    free: Vec<Piece>,
    dirty: Vec<Piece>,
    parked: Vec<Piece>,
}

struct Slabs {
    classes: Vec<Mutex<Class>>,
    bytes: AtomicU64,
    heaps_released: AtomicU64,
    wake: Condvar,
    wake_lock: Mutex<bool>,
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Slabs {}
// SAFETY: as above.
unsafe impl Sync for Slabs {}

static SLABS: OnceLock<Option<Slabs>> = OnceLock::new();

fn slabs() -> Option<&'static Slabs> {
    if !on() {
        return None;
    }
    SLABS
        .get_or_init(|| {
            // Require a live D3D12 host before spawning the background worker.
            let _host = host::host()?;
            let this_slabs = Slabs {
                classes: (0..CLASSES)
                    .map(|_| {
                        Mutex::new(Class {
                            heaps: Vec::new(),
                            free: Vec::new(),
                            dirty: Vec::new(),
                            parked: Vec::new(),
                        })
                    })
                    .collect(),
                bytes: AtomicU64::new(0),
                heaps_released: AtomicU64::new(0),
                wake: Condvar::new(),
                wake_lock: Mutex::new(false),
            };
            let spawned = Builder::new().name("velo-copy-slabs".into()).spawn(worker);
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "VELO_COPY_SLABS: failed to spawn worker; staying off");
                return None;
            }
            Some(this_slabs)
        })
        .as_ref()
}

fn nudge(slabs: &Slabs) {
    *slabs
        .wake_lock
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = true;
    slabs.wake.notify_one();
}

fn make_heap(this_slabs: &Slabs, number: usize) -> bool {
    let Some(host) = host::host() else {
        return false;
    };
    let piece = class_bytes(number);
    let pieces_per_heap_result = pieces_per_heap(number);
    let size = piece * pieces_per_heap_result;
    if this_slabs.bytes.load(Relaxed) + size > bound() {
        return false;
    }
    let descriptor = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain heap creation.
    let made = unsafe { host.device.CreateHeap(&descriptor, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::warn!(error = ?made.err(), size, "VELO_COPY_SLABS: standing heap creation failed (said once)");
        });
        return false;
    };
    host::name(&heap, || format!("copy slabs, class {} KiB", piece >> 10));
    hostmem::heap(Pool::Copies, &heap);
    let mut pieces = Vec::with_capacity(pieces_per_heap_result as usize);
    let current_time = Instant::now();
    for this_index in 0..pieces_per_heap_result {
        let d3_d12_resource_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: piece,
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
        let mut this_resource: Option<ID3D12Resource> = None;
        // SAFETY: placed in a disjoint 64 KiB-aligned slice of our standing heap.
        let positioned = unsafe {
            host.device.CreatePlacedResource(
                &heap,
                this_index * piece,
                &d3_d12_resource_desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut this_resource,
            )
        };
        let Some(r) = positioned.ok().and(this_resource) else {
            break;
        };
        let mut payload = ptr::null_mut();
        // SAFETY: live write-back buffer mapped persistently for the run.
        if unsafe { r.Map(0, None, Some(&mut payload)) }.is_err() {
            break;
        }
        pieces.push(Piece {
            resource: r,
            data: payload.cast(),
            heap: 0,
            free_since: current_time,
        });
    }
    if pieces.is_empty() {
        return false;
    }
    let mut class = this_slabs.classes[number]
        .lock()
        .unwrap_or_else(|this_error| this_error.into_inner());
    let index = class
        .heaps
        .iter()
        .position(Option::is_none)
        .unwrap_or(class.heaps.len());
    let heap = Some(SlabHeap {
        _heap: heap,
        pieces: pieces.len(),
    });
    if index == class.heaps.len() {
        class.heaps.push(heap);
    } else {
        class.heaps[index] = heap;
    }
    let current_time = Instant::now();
    for this_piece in &mut pieces {
        this_piece.heap = index;
        this_piece.free_since = current_time;
    }
    this_slabs.bytes.fetch_add(size, Relaxed);
    class.free.extend(pieces);
    true
}

/// A heap is fully idle only if every mapped piece is in the zeroed
/// free list. The last piece to enter it starts the heap's idle hold.
fn surplus_heaps(
    pieces_by_heap: impl Iterator<Item = usize>,
    free_pieces: impl Iterator<Item = (usize, Instant)>,
    minimum_stock: usize,
    current_time: Instant,
    ttl: Duration,
) -> Vec<usize> {
    let mut heaps_left = 0;
    let mut stock: Vec<_> = pieces_by_heap
        .map(|total| {
            heaps_left += usize::from(total > 0);
            (total, 0, None)
        })
        .collect();
    if heaps_left <= 1 {
        return Vec::new();
    }
    let mut free_stock = 0;
    for (heap, since) in free_pieces {
        let (_, free, empty_since) = &mut stock[heap];
        *free += 1;
        *empty_since = (*empty_since).max(Some(since));
        free_stock += 1;
    }
    let mut released = Vec::new();
    for (index, (total, free, empty_since)) in stock.into_iter().enumerate() {
        if heaps_left <= 1 {
            break;
        }
        if total == free
            && free_stock - free >= minimum_stock
            && empty_since.is_some_and(|since| current_time.saturating_duration_since(since) >= ttl)
        {
            released.push(index);
            free_stock -= free;
            heaps_left -= 1;
        }
    }
    released
}

fn trim_idle(slabs: &Slabs, current_time: Instant) {
    let ttl = heaps::idle_pool_ttl();
    for (index, class) in slabs.classes.iter().enumerate() {
        let pieces_per_heap_result = pieces_per_heap(index);
        let (pieces, heaps) = {
            let mut class = class.lock().unwrap_or_else(|error| error.into_inner());
            if class.heaps.iter().flatten().take(2).count() < 2 {
                continue;
            }
            let mut ids = surplus_heaps(
                class
                    .heaps
                    .iter()
                    .map(|heap| heap.as_ref().map_or(0, |heap| heap.pieces)),
                class
                    .free
                    .iter()
                    .map(|this_free| (this_free.heap, this_free.free_since)),
                2 * (pieces_per_heap_result as usize / 4 + 1),
                current_time,
                ttl,
            );
            if ids.is_empty() {
                continue;
            }
            // A free piece normally has only our resource reference.
            // Keep the heap if a violated reference invariant is detected.
            let mut referenced = BTreeSet::new();
            for item in &class.free {
                if ids.binary_search(&item.heap).is_ok() && host::references(&item.resource) != 1 {
                    referenced.insert(item.heap);
                }
            }
            ids.retain(|identifier| !referenced.contains(identifier));
            if ids.is_empty() {
                continue;
            }
            let pieces: Vec<_> = class
                .free
                .extract_if(.., |p| ids.binary_search(&p.heap).is_ok())
                .collect();
            let heaps: Vec<_> = ids
                .into_iter()
                .filter_map(|identifier| class.heaps[identifier].take())
                .collect();
            (pieces, heaps)
        };
        let total = heaps.len() as u64;
        // Free placed resources before their heaps, outside the queue lock.
        drop(pieces);
        drop(heaps);
        slabs
            .bytes
            .fetch_sub(total * pieces_per_heap_result * class_bytes(index), Relaxed);
        slabs.heaps_released.fetch_add(total, Relaxed);
    }
}

/// Heap count, committed and limit bytes, pieces in use or pending reuse,
/// and heap releases since startup.
pub(crate) fn summary() -> (usize, u64, u64, usize, u64) {
    let Some(s) = SLABS.get().and_then(Option::as_ref) else {
        return (0, 0, bound(), 0, 0);
    };
    let mut heaps = 0;
    let mut occupied = 0;
    for class in &s.classes {
        let class = class.lock().unwrap_or_else(|error| error.into_inner());
        heaps += class.heaps.iter().flatten().count();
        let pieces: usize = class.heaps.iter().flatten().map(|heap| heap.pieces).sum();
        occupied += pieces - class.free.len();
    }
    (
        heaps,
        s.bytes.load(Relaxed),
        bound(),
        occupied,
        s.heaps_released.load(Relaxed),
    )
}

fn zero(piece: &Piece, raw_bytes: u64) {
    // SAFETY: `p.data` is valid for `bytes` and no copy or GPU submission holds `p`.
    unsafe { ptr::write_bytes(piece.data, 0, raw_bytes as usize) };
}

fn worker() {
    // Below frame threads.
    // SAFETY: plain call on our own thread.
    unsafe {
        use windows::Win32::System::Threading::*;
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let s = loop {
        if let Some(s) = slabs() {
            break s;
        }
        thread::sleep(Duration::from_millis(10));
    };
    for index in 0..CLASSES {
        make_heap(s, index);
    }
    if tracing::enabled!(tracing::Level::DEBUG) {
        let (heaps, bytes, ..) = summary();
        tracing::debug!(
            mb = bytes >> 20,
            heaps,
            "VELO_COPY_SLABS: initial standing PC heaps ready"
        );
    }
    let mut trimmed_at = Instant::now();
    loop {
        {
            let mut woken = s
                .wake_lock
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if !*woken {
                woken = s
                    .wake
                    .wait_timeout(woken, Duration::from_millis(50))
                    .unwrap_or_else(|error| error.into_inner())
                    .0;
            }
            *woken = false;
        }
        for index in 0..CLASSES {
            let mut is_dirty = mem::take(
                &mut s.classes[index]
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .dirty,
            );
            if !is_dirty.is_empty() {
                for item in &is_dirty {
                    zero(item, class_bytes(index));
                }
                let current_time = Instant::now();
                for item in &mut is_dirty {
                    item.free_since = current_time;
                }
                s.classes[index]
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .free
                    .extend(is_dirty);
            }
            let free_again: Vec<Piece> = {
                let mut this_class = s.classes[index]
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let (pieces, stay): (Vec<Piece>, Vec<Piece>) = mem::take(&mut this_class.parked)
                    .into_iter()
                    .partition(|item| host::references(&item.resource) == 1);
                this_class.parked = stay;
                pieces
            };
            for item in free_again {
                host::retire(Back {
                    piece: Some(item),
                    class: index,
                });
            }
            let stock = {
                let this_class = s.classes[index]
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                (this_class.free.len() + this_class.dirty.len()) as u64
            };
            if stock < pieces_per_heap(index) / 4 + 1 {
                make_heap(s, index);
            }
        }
        if trimmed_at.elapsed() >= Duration::from_secs(1) {
            trimmed_at = Instant::now();
            trim_idle(s, trimmed_at);
        }
    }
}

struct Back {
    piece: Option<Piece>,
    class: usize,
}

impl Drop for Back {
    fn drop(&mut self) {
        let Some(this_piece) = self.piece.take() else {
            return;
        };
        let Some(s) = slabs() else { return };
        let mut this_class = s.classes[self.class]
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if host::references(&this_piece.resource) != 1 {
            this_class.parked.push(this_piece);
            return;
        }
        this_class.dirty.push(this_piece);
    }
}

/// A standing slab piece owned by a `Shadow` copy.
pub(crate) struct Slab {
    piece: Option<Piece>,
    class: usize,
}

impl Slab {
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self
            .piece
            .as_ref()
            .expect("slab holds piece until give_back")
            .resource
    }

    pub(crate) fn data(&self) -> *mut u8 {
        self.piece
            .as_ref()
            .map_or(ptr::null_mut(), |this_piece| this_piece.data)
    }
}

/// Starts the standing slab worker proactively before gameplay begins.
pub(crate) fn warm() {
    let _ = slabs();
}

/// Hands out a zeroed, mapped PC slab of `size` bytes (a 64 KiB multiple under
/// 1 MiB) if one is available; `None` falls back to `Host::shared_buffer`.
pub(crate) fn take(size: u64) -> Option<Slab> {
    let class_of_result = class_of(size)?;
    let slabs_result = slabs()?;
    let raw_bytes = class_bytes(class_of_result);
    let piece = loop {
        let (p, here) = {
            let mut this_class = slabs_result.classes[class_of_result]
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner());
            match this_class.free.pop() {
                Some(p) => (Some(p), false),
                None => (this_class.dirty.pop(), true),
            }
        };
        let Some(p) = p else { break None };
        if here {
            zero(&p, raw_bytes);
        }
        if host::references(&p.resource) != 1 {
            tracing::error!(
                "VELO_COPY_SLABS: piece still referenced at hand-out; re-parking until refs drop"
            );
            // Re-park instead of `mem::forget` so the COM ref and its 4 MiB heap
            // can be reclaimed safely once external references finish.
            slabs_result.classes[class_of_result]
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner())
                .parked
                .push(p);
            nudge(slabs_result);
            continue;
        }
        break Some(p);
    };
    let Some(piece) = piece else {
        nudge(slabs_result);
        return None;
    };
    if slabs_result.classes[class_of_result]
        .lock()
        .unwrap_or_else(|this_error| this_error.into_inner())
        .free
        .len() as u64
        <= pieces_per_heap(class_of_result) / 4
    {
        nudge(slabs_result);
    }
    Some(Slab {
        piece: Some(piece),
        class: class_of_result,
    })
}

/// Parks a dropped `Shadow`'s slab piece so the worker retires, zeroes, and
/// recycles it once all COM references and in-flight GPU submissions finish.
pub(crate) fn give_back(mut slab: Slab) {
    let Some(piece) = slab.piece.take() else {
        return;
    };
    let Some(s) = slabs() else { return };
    s.classes[slab.class]
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .parked
        .push(piece);
    nudge(s);
}

// ------------------------------------------------------------ one maker

type MakeKey = (u64, u64, usize, bool);

struct Making {
    keys: Mutex<HashMap<MakeKey, u32>>,
    done: Condvar,
}

fn making() -> &'static Making {
    static M: OnceLock<Making> = OnceLock::new();
    M.get_or_init(|| Making {
        keys: Mutex::new(HashMap::new()),
        done: Condvar::new(),
    })
}

thread_local! {
    /// Keys this thread is already making (prevents nested self-deadlock).
    static MINE: RefCell<Vec<MakeKey>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct MakerGuard {
    key: MakeKey,
}

impl Drop for MakerGuard {
    fn drop(&mut self) {
        let making_result = making();
        {
            let mut keys = making_result
                .keys
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(this_key) = keys.get_mut(&self.key) {
                *this_key -= 1;
                if *this_key == 0 {
                    keys.remove(&self.key);
                }
            }
        }
        MINE.with(|v| {
            let mut v = v.borrow_mut();
            if let Some(location) = v.iter().rposition(|item| *item == self.key) {
                v.remove(location);
            }
        });
        making_result.done.notify_all();
    }
}

pub(crate) enum Turn {
    Make(Option<MakerGuard>),
    Waited,
}

/// Deduplicates concurrent `shadow::lookup` copy creation for `(start, end, object, in_class)`.
pub(crate) fn turn(begin: u64, finish: u64, object: usize, in_class: bool) -> Turn {
    if !one_maker_on() {
        return Turn::Make(None);
    }
    let lookup_key = (begin, finish, object, in_class);
    if MINE.with(|v| v.borrow().contains(&lookup_key)) {
        return Turn::Make(None);
    }
    let making_result = making();
    let mut keys = making_result
        .keys
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if keys.contains_key(&lookup_key) {
        let began = Instant::now();
        let most = Duration::from_millis(200);
        while keys.contains_key(&lookup_key) {
            let left = most.saturating_sub(began.elapsed());
            if left.is_zero() {
                break;
            }
            keys = making_result
                .done
                .wait_timeout(keys, left)
                .unwrap_or_else(|error| error.into_inner())
                .0;
        }
        if !keys.contains_key(&lookup_key) {
            return Turn::Waited;
        }
    }
    *keys.entry(lookup_key).or_insert(0) += 1;
    drop(keys);
    MINE.with(|v| v.borrow_mut().push(lookup_key));
    Turn::Make(Some(MakerGuard { key: lookup_key }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slab_release_requires_full_idle_hold_and_headroom() {
        let begin = Instant::now();
        let ttl = Duration::from_secs(60);
        let current_time = begin + ttl;
        let minimum = 2 * (8 / 4 + 1);
        let free = |heap, n| (0..n).map(move |_| (heap, begin));

        assert!(surplus_heaps([8].into_iter(), free(0, 8), minimum, current_time, ttl).is_empty());
        let low_stock = free(0, 8).chain(free(1, 5));
        assert!(
            surplus_heaps([8, 8].into_iter(), low_stock, minimum, current_time, ttl).is_empty()
        );

        let checked_out = free(0, 7).chain(free(1, 7));
        assert!(
            surplus_heaps([8, 8].into_iter(), checked_out, minimum, current_time, ttl).is_empty()
        );

        let just_returned = free(0, 7).chain([(0, current_time)]).chain(free(1, 6));
        assert!(
            surplus_heaps(
                [8, 8].into_iter(),
                just_returned,
                minimum,
                current_time,
                ttl
            )
            .is_empty()
        );

        let surplus = free(0, 8).chain(free(1, 8));
        assert!(
            surplus_heaps(
                [8, 8].into_iter(),
                surplus.clone(),
                minimum,
                current_time - Duration::from_millis(1),
                ttl
            )
            .is_empty()
        );
        assert_eq!(
            surplus_heaps([8, 8].into_iter(), surplus, minimum, current_time, ttl),
            [0]
        );

        // A partial heap must account for every successfully placed piece.
        let partial = free(0, 3).chain(free(1, 6));
        assert_eq!(
            surplus_heaps([3, 8].into_iter(), partial, minimum, current_time, ttl),
            [0]
        );
    }

    #[test]
    fn slab_release_rechecks_headroom_after_releasing_the_first_of_three_heaps() {
        let begin = Instant::now();
        let ttl = Duration::from_secs(60);
        let free = |heap, n| (0..n).map(move |_| (heap, begin));
        let stock = free(0, 8).chain(free(1, 8)).chain(free(2, 5));
        let minimum = 2 * (8 / 4 + 1);
        assert_eq!(
            surplus_heaps([8, 8, 8].into_iter(), stock, minimum, begin + ttl, ttl),
            [0]
        );
    }

    #[test]
    fn size_classes_cover_64k_to_960k_only() {
        assert_eq!(class_of(0), None);
        assert_eq!(class_of(4096), None);
        assert_eq!(class_of(64 << 10), Some(0));
        assert_eq!(class_of(960 << 10), Some(14));
        assert_eq!(class_of(1 << 20), None);
        assert_eq!(class_bytes(0), 64 << 10);
        assert_eq!(class_bytes(14), 960 << 10);
        assert!(pieces_per_heap(0) >= 64);
        assert!(pieces_per_heap(14) >= 4);
    }

    #[test]
    fn one_maker_deduplicates_and_avoids_self_deadlock() {
        let Turn::Make(lock_guard) = turn(0x1000, 0x2000, 0, false) else {
            panic!("first caller should make");
        };
        assert!(lock_guard.is_some());
        // Nested call on the same thread proceeds immediately without deadlocking.
        let Turn::Make(nested) = turn(0x1000, 0x2000, 0, false) else {
            panic!("nested same-thread call must not wait");
        };
        assert!(nested.is_none());
        // Another thread waits until `guard` drops, then gets `Turn::Waited`.
        let raw_handle =
            std::thread::spawn(|| matches!(turn(0x1000, 0x2000, 0, false), Turn::Waited));
        std::thread::sleep(Duration::from_millis(15));
        drop(lock_guard);
        assert!(
            raw_handle.join().unwrap(),
            "second thread should observe Turn::Waited"
        );
    }
}
