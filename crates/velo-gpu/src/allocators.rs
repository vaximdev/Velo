//! The host's command allocators, shared by the lists a thread records one
//! after another in a frame.
//!
//! D3D12's rules: an allocator backs any number of lists, but only one of
//! them may be recording at a time; it may be reset only once the card
//! runs no list recorded from it; a list may be reset onto any allocator of
//! its type once it is closed, its earlier submission still running or
//! not. Its memory grows with what is recorded and is reused, not given
//! back, at its reset.
//!
//! So an allocator is taken by a thread for the frame (`crate::queue`'s
//! presents) it is taken in, and every list that thread opens in that frame
//! records from it while no other list is recording from it (a second list
//! the thread has open at the same time takes a second allocator). Each
//! list opened on it holds a [`Lease`] until its recording is done with:
//! the list is opened again (its submission has finished by then), given
//! back once its flight has landed, or dropped. When the frame has moved on
//! and every lease is back, the allocator is reset and kept for the next
//! thread that needs one. The lists the card may still run hold their
//! leases, and only those: that is what keeps an allocator from being reset
//! under them, whichever thread recorded, submitted or landed them.

use crate::host;
use crate::made;
use crate::queue;
use std::cell::RefCell;
use std::sync::MutexGuard;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};

use windows::Win32::Graphics::Direct3D12::*;

/// The kinds of allocator: for direct lists (both host queues run them,
/// `crate::queues::COMPUTE_TYPE`) and for the copy queue's.
pub(crate) const DIRECT: usize = 0;
pub(crate) const COPY: usize = 1;
const KINDS: [D3D12_COMMAND_LIST_TYPE; 2] =
    [D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_TYPE_COPY];

/// One thread's reset-and-free allocators, by kind (LIFO for hot reuse, #5573).
struct Home<T> {
    by_kind: Mutex<[Vec<T>; 2]>,
}

impl<T> Home<T> {
    fn new() -> Self {
        Self {
            by_kind: Mutex::new([Vec::new(), Vec::new()]),
        }
    }

    fn push(&self, category: usize, item: T, free_counts: &[AtomicUsize; 2]) {
        self.by_kind
            .lock()
            .unwrap_or_else(|error| error.into_inner())[category]
            .push(item);
        free_counts[category].fetch_add(1, Relaxed);
    }

    fn pop(&self, category: usize, free_counts: &[AtomicUsize; 2]) -> Option<T> {
        let item = self
            .by_kind
            .lock()
            .unwrap_or_else(|error| error.into_inner())[category]
            .pop();
        if item.is_some() {
            free_counts[category].fetch_sub(1, Relaxed);
        }
        item
    }

    fn drain_all(&self, free_counts: &[AtomicUsize; 2]) -> Vec<T> {
        let mut by_kind = self
            .by_kind
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut drained = Vec::with_capacity(by_kind[DIRECT].len() + by_kind[COPY].len());
        for (category, q) in by_kind.iter_mut().enumerate() {
            free_counts[category].fetch_sub(q.len(), Relaxed);
            drained.append(q);
        }
        drained
    }
}

/// Reset allocators currently held across all threads' [`Home`] pools, by kind.
static HOME_FREE_COUNT: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// `VELO_ALLOCATOR_AFFINE=0` reverts to the global shared `FREE` stack instead
/// of per-thread affine [`Home`] pools (default ON).
fn allocator_affine_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VELO_ALLOCATOR_AFFINE")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

/// One allocator and what it is used for.
struct Pooled {
    allocator: ID3D12CommandAllocator,
    kind: usize,
    home: Weak<Home<Arc<Pooled>>>,
    recycle_at: u32,
    state: Mutex<State>,
}

// SAFETY: D3D12 allocators may be used from any thread; every use of this
// one (a list opened on it, its reset) is claimed under `state` first, so
// two threads never use it at once.
unsafe impl Send for Pooled {}
// SAFETY: as above.
unsafe impl Sync for Pooled {}

#[derive(Default)]
struct State {
    /// Leases out: lists recorded from it since its reset whose recording
    /// is not done with.
    leases: u32,
    /// Lists recorded on this allocator since its last reset (`M4` spike check).
    lists_since_reset: u32,
    /// One of those lists is recording.
    recording: bool,
    /// In a thread's allocators for the frame ([`Taken`]): lists may still
    /// be opened on it.
    taken: bool,
    /// The last frame a list was opened on it, for the counts.
    frame: u64,
    resets: u32,
}

impl Drop for Pooled {
    fn drop(&mut self) {
        COUNTS[ALIVE].fetch_sub(1, Relaxed);
    }
}

/// What a list holds of the allocator it was opened on, until its recording
/// is done with: dropped, it gives the allocator back.
pub(crate) struct Lease {
    pooled: Arc<Pooled>,
    /// The list is recording (opened and not closed yet).
    recording: AtomicBool,
}

impl Lease {
    /// The list was closed: the allocator may take another list.
    pub(crate) fn closed(&self) {
        if self.recording.swap(false, Relaxed) {
            lock(&self.pooled).recording = false;
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut current_state = lock(&self.pooled);
        if *self.recording.get_mut() {
            current_state.recording = false;
        }
        current_state.leases -= 1;
        if current_state.leases == 0 && !current_state.taken {
            drop(current_state);
            free(self.pooled.clone());
        }
    }
}

fn lock(pooled: &Pooled) -> MutexGuard<'_, State> {
    pooled
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Allocators reset, with no list recorded from them, by kind.
static FREE: Mutex<[Vec<Arc<Pooled>>; 2]> = Mutex::new([Vec::new(), Vec::new()]);

/// `VELO_ALLOCATOR_TRIM=0` disables 1-by-1 release of peak-spiked / excess
/// command allocators (default ON: frees permanently inflated NVIDIA UMD
/// commit after heavy loading frames).
fn allocator_trim_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VELO_ALLOCATOR_TRIM")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

fn allocator_recycle_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = !matches!(
            std::env::var("VELO_V2_ALLOC_RECYCLE")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        );
        tracing::info!(
            enabled,
            "allocators: v2 command allocator recycle after 256 resets (VELO_V2_ALLOC_RECYCLE)"
        );
        enabled
    })
}

const MAX_RESETS: u32 = 256;
const RECYCLE_SPREAD: u32 = 32;
static RECYCLE_SEQ: AtomicU32 = AtomicU32::new(0);

fn recycle_threshold(sequence: u32) -> u32 {
    MAX_RESETS + sequence % RECYCLE_SPREAD
}

fn recycle_due(resets: u32, recycle_at: u32) -> bool {
    resets >= recycle_at
}

const SPIKE_LISTS: u32 = 64;
const FREE_CAP: usize = 24;
const SPIKE_LISTS_OPT: u32 = 512;
const FREE_CAP_OPT: usize = 96;

/// `VELO_ALLOCATOR_POOL_OPT=0` reverts to the legacy `SPIKE_LISTS=64 / FREE_CAP=24`
/// trim thresholds (default ON: prevents 8-worker per-frame command-allocator
/// destroy/recreate churn and NVIDIA `WaitForSynchronizationObjectFromCpu` stalls).
fn allocator_pool_opt_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VELO_ALLOCATOR_POOL_OPT")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

/// Resets an allocator no lease and no thread holds and keeps it for reuse
/// (returned to its owning thread's [`Home`] pool when `VELO_ALLOCATOR_AFFINE`
/// is ON, else to the global `FREE` stack), or drops it 1-by-1 when it spiked
/// past the spike threshold or the free pool is full.
fn free(pooled: Arc<Pooled>) {
    let option = allocator_pool_opt_on();
    let spike_limit = if option { SPIKE_LISTS_OPT } else { SPIKE_LISTS };
    let free_cap = if option { FREE_CAP_OPT } else { FREE_CAP };
    let (spiked, resets) = {
        let mut lock_result = lock(&pooled);
        let this_lists_since_reset = lock_result.lists_since_reset;
        lock_result.lists_since_reset = 0;
        (this_lists_since_reset > spike_limit, lock_result.resets)
    };
    if allocator_trim_on() && spiked {
        // Drop the spiked allocator 1-by-1 so NVIDIA's D3D12 UMD releases
        // its permanently retained peak commit instead of hoarding it forever.
        drop(pooled);
        return;
    }
    if allocator_recycle_on() && recycle_due(resets, pooled.recycle_at) {
        COUNTS[RECYCLED].fetch_add(1, Relaxed);
        drop(pooled);
        return;
    }
    let affine = allocator_affine_on();
    let home = if affine {
        match pooled.home.upgrade() {
            Some(h) => Some(h),
            None => return,
        }
    } else {
        None
    };
    // SAFETY: every list recorded from it since its reset gave its lease
    // back: none is recording, and none the card may still run.
    if let Err(error) = unsafe { pooled.allocator.Reset() } {
        host::fail(format_args!("a command allocator did not reset ({error})"));
    }
    COUNTS[RESET].fetch_add(1, Relaxed);
    {
        let mut lock_result = lock(&pooled);
        lock_result.resets = lock_result.resets.saturating_add(1);
    }
    let category = pooled.kind;
    if let Some(home) = home {
        if allocator_trim_on() && HOME_FREE_COUNT[category].load(Relaxed) >= free_cap {
            drop(pooled);
            return;
        }
        home.push(category, pooled, &HOME_FREE_COUNT);
        return;
    }
    let mut free_list = FREE.lock().unwrap_or_else(|error| error.into_inner());
    if allocator_trim_on() && free_list[category].len() >= free_cap {
        drop(free_list);
        drop(pooled);
        return;
    }
    free_list[category].push(pooled);
}

/// A thread's allocators for the frame, by kind, and its affine free pool.
struct Taken {
    frame: u64,
    by_kind: [Vec<Arc<Pooled>>; 2],
    home: Option<Arc<Home<Arc<Pooled>>>>,
}

fn drain_preserving_capacity<T>(items: &mut Vec<T>, mut consume: impl FnMut(T)) {
    for item in items.drain(..) {
        consume(item);
    }
}

impl Taken {
    /// The frame moved on (or the thread ends): its allocators take no
    /// more lists, and those with no lease out are reset.
    fn let_go(&mut self) {
        for kind_vec in &mut self.by_kind {
            drain_preserving_capacity(kind_vec, |pooled| {
                let mut current_state = lock(&pooled);
                current_state.taken = false;
                if current_state.leases == 0 {
                    drop(current_state);
                    free(pooled);
                }
            });
        }
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.let_go();
        if let Some(home) = self.home.take() {
            drop(home.drain_all(&HOME_FREE_COUNT));
        }
    }
}

thread_local! {
    static TAKEN: RefCell<Taken> = const {
        RefCell::new(Taken { frame: 0, by_kind: [Vec::new(), Vec::new()], home: None })
    };
}

/// Opens a list on an allocator of `kind` of this thread's (`with` resets a
/// list onto it, or makes one on it): the lease it holds, and what `with`
/// gave.
fn open_with<T>(
    category: usize,
    with: impl FnOnce(&ID3D12CommandAllocator) -> windows::core::Result<T>,
) -> windows::core::Result<(Lease, T)> {
    let frame = queue::presented();
    let pooled = TAKEN
        .try_with(|claimed| -> windows::core::Result<Arc<Pooled>> {
            let mut claimed = claimed.borrow_mut();
            if claimed.frame != frame {
                claimed.let_go();
                claimed.frame = frame;
            }
            let located = claimed.by_kind[category]
                .iter()
                .find(|item| claim(item, frame))
                .cloned();
            match located {
                Some(this_located) => Ok(this_located),
                None => {
                    let home = allocator_affine_on().then(|| {
                        claimed
                            .home
                            .get_or_insert_with(|| Arc::new(Home::new()))
                            .clone()
                    });
                    let take_result = take(category, true, home.as_ref())?;
                    claim(&take_result, frame);
                    claimed.by_kind[category].push(take_result.clone());
                    Ok(take_result)
                }
            }
        })
        .unwrap_or_else(|_| {
            // The thread is ending: one allocator for this list alone.
            let take_result = take(category, false, None)?;
            claim(&take_result, frame);
            Ok(take_result)
        })?;
    let lease = Lease {
        pooled,
        recording: AtomicBool::new(true),
    };
    COUNTS[LISTS].fetch_add(1, Relaxed);
    let created = with(&lease.pooled.allocator)?;
    Ok((lease, created))
}

/// Claims `pooled` for a list to record on, if none is recording on it.
fn claim(pooled: &Pooled, frame: u64) -> bool {
    let mut current_state = lock(pooled);
    if current_state.recording {
        return false;
    }
    current_state.recording = true;
    current_state.leases += 1;
    current_state.lists_since_reset = current_state.lists_since_reset.saturating_add(1);
    if current_state.frame != frame {
        current_state.frame = frame;
        COUNTS[USED].fetch_add(1, Relaxed);
    }
    true
}

/// A reset allocator of `kind`, kept in this thread's [`Home`] pool (or global
/// `FREE` when affine pooling is off) or made, taken by a thread (`taken`) or
/// by one list alone.
fn take(
    category: usize,
    claimed: bool,
    home: Option<&Arc<Home<Arc<Pooled>>>>,
) -> windows::core::Result<Arc<Pooled>> {
    let retained = if let Some(this_home) = home {
        this_home.pop(category, &HOME_FREE_COUNT)
    } else if !allocator_affine_on() {
        FREE.lock().unwrap_or_else(|error| error.into_inner())[category].pop()
    } else {
        None
    };
    let pooled = match retained {
        Some(this_retained) => this_retained,
        None => {
            let Some(host) = host::host() else {
                return Err(windows::core::Error::empty());
            };
            made::at(
                if category == COPY {
                    "copy command allocator"
                } else {
                    "command allocator"
                },
                0,
            );
            // SAFETY: plain object creation.
            let allocator: ID3D12CommandAllocator =
                unsafe { host.device.CreateCommandAllocator(KINDS[category]) }?;
            COUNTS[ALIVE].fetch_add(1, Relaxed);
            Arc::new(Pooled {
                allocator,
                kind: category,
                home: home.map(Arc::downgrade).unwrap_or_default(),
                recycle_at: recycle_threshold(RECYCLE_SEQ.fetch_add(1, Relaxed)),
                state: Mutex::default(),
            })
        }
    };
    lock(&pooled).taken = claimed;
    Ok(pooled)
}

/// Opens the closed list `list`, of `kind`, for recording on one of this
/// thread's allocators: the lease it holds until its recording is done
/// with. The list's earlier submission need not have finished.
pub(crate) fn open(
    category: usize,
    list: &ID3D12GraphicsCommandList,
) -> windows::core::Result<Lease> {
    // SAFETY: a closed list of ours, onto an allocator of its type no other
    // list is recording on.
    open_with(category, |allocator| unsafe { list.Reset(allocator, None) }).map(|(lease, ())| lease)
}

/// A new list of `kind`, open for recording on one of this thread's
/// allocators, and its lease.
pub(crate) fn create(
    category: usize,
    device: &ID3D12Device,
) -> windows::core::Result<(Lease, ID3D12GraphicsCommandList)> {
    // SAFETY: plain object creation, on an allocator of its type no other
    // list is recording on.
    open_with(category, |allocator| unsafe {
        device.CreateCommandList(0, KINDS[category], allocator, None)
    })
}

/// A new list of `kind`, closed, on no allocator ([`open`] opens it).
pub(crate) fn closed_list(
    category: usize,
    device: &ID3D12Device,
) -> windows::core::Result<ID3D12GraphicsCommandList> {
    use windows::core::Interface;
    // SAFETY: plain object creation.
    unsafe {
        device.cast::<ID3D12Device4>()?.CreateCommandList1(
            0,
            KINDS[category],
            D3D12_COMMAND_LIST_FLAG_NONE,
        )
    }
}

const USED: usize = 0;
const RESET: usize = 1;
const LISTS: usize = 2;
const SKIPPED: usize = 3;
const ALIVE: usize = 4;
const RECYCLED: usize = 5;
/// Since the last report: allocators a list was opened on in a frame
/// (counted once a frame each), allocator resets, lists opened on them,
/// host lists a submission did not send as they held nothing
/// ([`skipped`]); and allocators alive.
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// A submission did not send a host list: it was given back with nothing
/// recorded since (a title list submitted again with no reset).
pub(crate) fn skipped() {
    COUNTS[SKIPPED].fetch_add(1, Relaxed);
}

/// Since the last report (diagnostics): host lists sent that hold no work
/// by `crate::host::HostList::untouched` (no draw, dispatch, copy, clear,
/// texture state or bottom-of-pipe write; barriers on no texture and state
/// alone do not count).
#[cfg(feature = "diagnostics")]
static UNTOUCHED: AtomicU64 = AtomicU64::new(0);

/// A host list with no work by that measure was sent (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn sent_untouched() {
    UNTOUCHED.fetch_add(1, Relaxed);
}

/// The report's line, per frame (every build, beside the host objects
/// made).
pub(crate) fn log(frames: f64) {
    let [used, reset, lists, skipped, recycled] =
        [USED, RESET, LISTS, SKIPPED, RECYCLED].map(|item| COUNTS[item].swap(0, Relaxed));
    let free = if allocator_affine_on() {
        HOME_FREE_COUNT[DIRECT].load(Relaxed) + HOME_FREE_COUNT[COPY].load(Relaxed)
    } else {
        FREE.lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(Vec::len)
            .sum::<usize>()
    };
    #[cfg(feature = "diagnostics")]
    let untouched = format!(
        "; host lists sent that hold no work (no draw, dispatch, copy, clear, texture state or bottom-of-pipe write) {:.1}",
        UNTOUCHED.swap(0, Relaxed) as f64 / frames
    );
    #[cfg(not(feature = "diagnostics"))]
    let untouched = "";
    tracing::debug!(
        "command allocators a frame: {:.1} recorded into, {:.1} lists opened on them ({:.1} an allocator), {:.1} reset; \
         {:.2} recycled after their reset limit; \
         {} alive, {free} of them reset and free; host lists not sent as they held nothing {:.1}{untouched}",
        used as f64 / frames,
        lists as f64 / frames,
        lists as f64 / used.max(1) as f64,
        reset as f64 / frames,
        recycled as f64 / frames,
        COUNTS[ALIVE].load(Relaxed),
        skipped as f64 / frames,
    );
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use super::{
        COPY, DIRECT, Home, MAX_RESETS, RECYCLE_SPREAD, drain_preserving_capacity, recycle_due,
        recycle_threshold,
    };

    #[test]
    fn recycle_threshold_never_drops_before_the_reset_limit_and_spreads_a_cohort() {
        let thresholds: Vec<u32> = (0..RECYCLE_SPREAD * 3).map(recycle_threshold).collect();
        assert!(
            thresholds
                .iter()
                .all(|&threshold| (MAX_RESETS..MAX_RESETS + RECYCLE_SPREAD).contains(&threshold))
        );
        let distinct: std::collections::BTreeSet<u32> = thresholds[..RECYCLE_SPREAD as usize]
            .iter()
            .copied()
            .collect();
        assert_eq!(distinct.len(), RECYCLE_SPREAD as usize);
        assert_eq!(
            recycle_threshold(u32::MAX),
            MAX_RESETS + u32::MAX % RECYCLE_SPREAD
        );
    }

    #[test]
    fn recycle_is_due_only_once_the_allocator_reached_its_threshold() {
        let location = recycle_threshold(0);
        assert_eq!(location, MAX_RESETS);
        assert!(!recycle_due(0, location));
        assert!(!recycle_due(MAX_RESETS - 1, location));
        assert!(recycle_due(MAX_RESETS, location));
        assert!(recycle_due(u32::MAX, location));
        let late = recycle_threshold(RECYCLE_SPREAD - 1);
        assert!(!recycle_due(MAX_RESETS, late));
        assert!(recycle_due(late, late));
    }

    #[test]
    fn draining_allocators_keeps_the_per_kind_vector_allocation() {
        let mut allocators = Vec::with_capacity(8);
        allocators.extend([1u32, 2, 3]);
        let allocation = allocators.as_ptr();
        let capacity = allocators.capacity();
        let mut visited = Vec::new();
        drain_preserving_capacity(&mut allocators, |item| visited.push(item));
        assert_eq!(visited, [1, 2, 3]);
        assert!(allocators.is_empty());
        assert_eq!(allocators.as_ptr(), allocation);
        assert_eq!(allocators.capacity(), capacity);
    }

    #[test]
    fn home_keeps_allocators_affine_per_thread_and_tracks_free_count() {
        let free_counts = [AtomicUsize::new(0), AtomicUsize::new(0)];
        let heavy = Arc::new(Home::new());
        let light = Arc::new(Home::new());

        heavy.push(DIRECT, "heavy-1", &free_counts);
        heavy.push(DIRECT, "heavy-2", &free_counts);
        light.push(DIRECT, "light-1", &free_counts);
        light.push(COPY, "light-copy", &free_counts);
        assert_eq!(free_counts[DIRECT].load(Relaxed), 3);
        assert_eq!(free_counts[COPY].load(Relaxed), 1);

        assert_eq!(light.pop(DIRECT, &free_counts), Some("light-1"));
        assert_eq!(light.pop(DIRECT, &free_counts), None);
        assert_eq!(heavy.pop(DIRECT, &free_counts), Some("heavy-2"));
        assert_eq!(heavy.pop(DIRECT, &free_counts), Some("heavy-1"));
        assert_eq!(light.pop(COPY, &free_counts), Some("light-copy"));
        assert_eq!(free_counts[DIRECT].load(Relaxed), 0);
        assert_eq!(free_counts[COPY].load(Relaxed), 0);
    }

    #[test]
    fn dropping_home_drains_buffered_items_and_invalidates_weak_return() {
        let free_counts = [AtomicUsize::new(0), AtomicUsize::new(0)];
        let home = Arc::new(Home::new());
        let weak = Arc::downgrade(&home);

        home.push(DIRECT, 10u32, &free_counts);
        home.push(COPY, 20u32, &free_counts);
        assert_eq!(free_counts[DIRECT].load(Relaxed), 1);
        assert_eq!(free_counts[COPY].load(Relaxed), 1);

        let drained = home.drain_all(&free_counts);
        assert_eq!(drained, [10, 20]);
        assert_eq!(free_counts[DIRECT].load(Relaxed), 0);
        assert_eq!(free_counts[COPY].load(Relaxed), 0);

        drop(home);
        assert!(weak.upgrade().is_none());
    }
}
