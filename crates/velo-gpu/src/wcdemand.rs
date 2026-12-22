//! The title's write-combined heap, committed as it is used.
//!
//! The title commits the whole heap at start (`xmem_init_memtype_heaps`,
//! the console's size for it) and its allocator hands out ranges of it;
//! an allocation that finds no room stops the title at a break. The
//! allocator keeps its books beside the heap, not in it, and takes and
//! frees through two entries of its class (`xmem_extheap_alloc_vfn`,
//! `xmem_extheap_free_vfn`).
//! Nothing of the title's needs a byte of the heap
//! outside a live allocation, and none relies on an allocation's memory
//! being cleared.
//!
//! So the heap is only reserved here ([`on_demand`], asked by
//! `XMemVirtualAlloc`), at a size no quality option reaches, and the two
//! entries are detoured: an allocation's pages are committed when the
//! allocator hands it out ([`allocated`]), and when it is freed the pages
//! no neighbour shares are kept committed up to the LRU budget (64 MiB by default)
//! or given back ([`freeing`]). The process then holds what the title has
//! allocated plus a bounded hot page cache, eliminating kernel commit/decommit
//! churn.
//!
//! On the console a freed range stays readable. A read or write of the
//! heap outside a live allocation (the title's after a free, or one of
//! ours of a buffer just released) faults here; the handler commits the
//! page and has the instruction run again, and the count is in the memory
//! line ([`figures`]).

use crate::perf_flags;
use crate::queue;
use crate::regions;
use std::array;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
use std::io;
use std::ops::Range;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, VirtualAlloc, VirtualFree};

/// The host's page.
const PAGE: usize = 4096;

/// The title's allocator object for the heap, 0 until [`arm`].
static ALLOCATOR: AtomicUsize = AtomicUsize::new(0);
/// The heap's reservation and the protection its pages are committed with,
/// zeros until [`reserved`].
static RANGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static PROTECT: AtomicUsize = AtomicUsize::new(0);
static FAST: OnceLock<bool> = OnceLock::new();

struct LiveRange {
    len: usize,
    generation: u64,
    credited: u64,
}

struct Live {
    ranges: BTreeMap<usize, LiveRange>,
    next: u64,
    kept: Kept,
}

impl Live {
    fn add(&mut self, location: usize, length: usize, counters: &[AtomicU64; 8]) -> u64 {
        let generation = self.next;
        self.next = self.next.wrapping_add(1);
        if let Some(previous) = self.ranges.insert(
            location,
            LiveRange {
                len: length,
                generation,
                credited: 0,
            },
        ) {
            counters[0].fetch_sub(previous.credited, Relaxed);
        }
        generation
    }

    fn credit(
        &mut self,
        location: usize,
        generation: u64,
        raw_bytes: u64,
        counters: &[AtomicU64; 8],
    ) -> bool {
        let Some(span) = self
            .ranges
            .get_mut(&location)
            .filter(|this_range| this_range.generation == generation)
        else {
            return false;
        };
        span.credited = raw_bytes;
        let current_time = counters[0].fetch_add(raw_bytes, Relaxed) + raw_bytes;
        counters[1].fetch_max(current_time, Relaxed);
        true
    }
}

/// A live allocation protects its pages from eviction even while an eager
/// commit is underway. The fast path also owns the LRU under this same guard.
static LIVE: Mutex<Live> = Mutex::new(Live {
    ranges: BTreeMap::new(),
    next: 0,
    kept: Kept::new(),
});
/// Bytes committed now and at most, pages committed by the handler, and
/// commits the host refused; then, since [`figures`] last took them, the
/// commits of [`allocated`], nanoseconds in them, the decommits of
/// [`freeing`] and nanoseconds in them (each under the live allocations'
/// lock, in every build).
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const COMMITS: usize = 4;
const COMMIT_NS: usize = 5;
const DECOMMITS: usize = 6;
const DECOMMIT_NS: usize = 7;
/// Frames presented when [`figures`] last took the per-frame counts.
static FIGURES_FRAME: AtomicU64 = AtomicU64::new(0);

/// The detours on the allocator's entries are in place for the allocator
/// object at `allocator`: from now on the heap's reservation is not
/// committed. Call before the title runs.
pub fn arm(allocator: usize) {
    ALLOCATOR.store(allocator, Relaxed);
}

/// Whether a reservation with these arguments of `XMemVirtualAlloc` is the
/// heap's and is to be made without its commit.
pub fn on_demand(category: u32, flag_bits: u64, protect: u32) -> bool {
    ALLOCATOR.load(Relaxed) != 0 && regions::is_wc_heap(category, flag_bits, protect)
}

/// The heap was reserved at `[base, base + len)`, its pages to be
/// committed with the host protection `protect`.
pub fn reserved(base: usize, length: usize, protect: u32) {
    perf_flags::env_bool_default_on(&FAST, "VELO_WCDEMAND_FAST", "off-lock WC eager commit");
    PROTECT.store(protect as usize, Relaxed);
    RANGE[1].store(base + length, Relaxed);
    RANGE[0].store(base, Release);
    install();
}

fn in_range(location: usize) -> bool {
    let base = RANGE[0].load(Acquire);
    base != 0 && base <= location && location < RANGE[1].load(Relaxed)
}

fn live() -> MutexGuard<'static, Live> {
    LIVE.lock().unwrap_or_else(|error| error.into_inner())
}

/// The allocator object `allocator` handed out `[at, at + len)`: its pages
/// are committed before the caller has the address.
pub fn allocated(allocator: usize, at: usize, len: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let len = len.max(1);
    let (origin, destination) = (at & !(PAGE - 1), (at + len).next_multiple_of(PAGE));
    let mut current_state = Some(live());
    let active = current_state.as_mut().expect("live lock acquired");
    let generation = active.add(at, len, &COUNTS);
    let fast = FAST.get().copied().unwrap_or(false);
    // `VELO_WC_KEEP`: pages a free kept committed serve it with no host call.
    let keep = keep_budget_bytes() != 0;
    if keep {
        let everything = with_kept(fast, &mut active.kept, |retained| {
            retained.take(origin, destination);
            retained.all(origin, destination)
        });
        if everything {
            active.credit(at, generation, (destination - origin) as u64, &COUNTS);
            return;
        }
    }
    if fast {
        // Free and trim cannot decommit pages reached by this live entry.
        // The allocator only hands the caller its address after we return.
        drop(current_state.take());
    }
    let started = Instant::now();
    // SAFETY: pages of the heap's reservation; committing a committed page
    // leaves it as it is.
    let finished = unsafe {
        VirtualAlloc(
            origin as *const _,
            destination - origin,
            MEM_COMMIT,
            PROTECT.load(Relaxed) as u32,
        )
    };
    COUNTS[COMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    COUNTS[COMMITS].fetch_add(1, Relaxed);
    if finished.is_null() {
        let error = io::Error::last_os_error();
        COUNTS[3].fetch_add(1, Relaxed);
        tracing::error!(at = format_args!("{at:#x}"), len, %error, "write-combined heap: an allocation's pages could not be committed");
        return;
    }
    let mut current_state = current_state.unwrap_or_else(live);
    if current_state.credit(at, generation, (destination - origin) as u64, &COUNTS) && keep {
        with_kept(fast, &mut current_state.kept, |retained| {
            retained.mark(origin, destination, true)
        });
    }
}

/// The allocator object `allocator` is about to free the allocation at
/// `at`: the pages no live neighbour shares are kept up to the LRU budget
/// (or given back when `VELO_WC_KEEP=0`).
pub fn freeing(allocator: usize, location: usize) {
    if location == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(location) {
        return;
    }
    let mut current_state = live();
    let Live {
        ranges: spans,
        kept: retained,
        ..
    } = &mut *current_state;
    let Some(LiveRange {
        len: length,
        credited,
        ..
    }) = spans.remove(&location)
    else {
        return;
    };
    let below = spans
        .range(..location)
        .next_back()
        .map_or(0, |(&a, r)| a + r.len);
    let above = spans
        .range(location..)
        .next()
        .map_or(usize::MAX, |(&a, _)| a);
    let origin = (location & !(PAGE - 1)).max(below.next_multiple_of(PAGE));
    let destination = (location + length)
        .next_multiple_of(PAGE)
        .min(above & !(PAGE - 1));
    // Failed eager commits and VEH first-touch commits record no live credit.
    COUNTS[0].fetch_sub(credited, Relaxed);
    if origin < destination {
        let allowance = keep_budget_bytes();
        if allowance != 0 {
            with_kept(FAST.get().copied().unwrap_or(false), retained, |retained| {
                keep_range(retained, spans, origin, destination, allowance);
            });
            return;
        }
        let started = Instant::now();
        // SAFETY: whole pages of the heap's reservation that no live
        // allocation reaches; the allocator has not freed the range yet,
        // so none is handed it meanwhile.
        unsafe { VirtualFree(origin as *mut _, destination - origin, MEM_DECOMMIT) };
        COUNTS[DECOMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        COUNTS[DECOMMITS].fetch_add(1, Relaxed);
    }
}

/// Bytes of the heap committed for live allocations now and at most (a
/// page two allocations share counted for each), successful commits by
/// the handler, and eager commits the host
/// refused; then per frame since the last call, commits, milliseconds in
/// them, decommits and milliseconds in them. `None` while the heap is the
/// title's own commit.
pub(crate) fn figures() -> Option<([u64; 4], [f64; 4])> {
    if RANGE[0].load(Relaxed) == 0 {
        return None;
    }
    let current_time = queue::presented();
    let frames = current_time
        .saturating_sub(FIGURES_FRAME.swap(current_time, Relaxed))
        .max(1) as f64;
    let per_frame = [COMMITS, COMMIT_NS, DECOMMITS, DECOMMIT_NS].map(|item| {
        let n = COUNTS[item].swap(0, Relaxed) as f64 / frames;
        if item == COMMIT_NS || item == DECOMMIT_NS {
            n / 1e6
        } else {
            n
        }
    });
    Some((array::from_fn(|i| COUNTS[i].load(Relaxed)), per_frame))
}

fn parse_keep_budget(contents: Option<&str>) -> usize {
    let mib = match contents
        .map(|this_text| this_text.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("0" | "off" | "false" | "no") => 0,
        Some(value) => value
            .parse::<u64>()
            .ok()
            .filter(|&mib| mib >= 2)
            .map_or(64, |mib| mib.min(256)),
        None => 64,
    };
    (mib as usize) << 20
}

/// Bytes of freed pages kept committed at most (`VELO_WC_KEEP`).
fn keep_budget_bytes() -> usize {
    static BUDGET: OnceLock<usize> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let raw_value = env::var("VELO_WC_KEEP")
            .ok();
        let budget = parse_keep_budget(raw_value.as_deref());
        tracing::info!(
            on = budget != 0,
            budget_mb = budget >> 20,
            "write-combined heap: freed pages kept committed up to LRU budget to avoid VirtualAlloc/VirtualFree churn (VELO_WC_KEEP)"
        );
        budget
    })
}

/// The kept ranges, under the live allocations' lock always (that lock
/// first, then this).
struct Kept {
    /// The reservation's start, 0 until [`Kept::reserve`].
    base: usize,
    /// Pages of the reservation known committed, a bit each from its start.
    bits: Vec<u64>,
    /// Kept ranges by start: end and age.
    ranges: BTreeMap<usize, (usize, u64)>,
    /// The same by age: (age, start).
    ages: BTreeSet<(u64, usize)>,
    bytes: usize,
    next: u64,
}

static KEPT: Mutex<Kept> = Mutex::new(Kept::new());

fn kept() -> MutexGuard<'static, Kept> {
    let mut this_kept = KEPT.lock().unwrap_or_else(|error| error.into_inner());
    this_kept.reserve(RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
    this_kept
}

fn with_kept<T>(fast: bool, inline: &mut Kept, workload: impl FnOnce(&mut Kept) -> T) -> T {
    if fast {
        inline.reserve(RANGE[0].load(Acquire), RANGE[1].load(Relaxed));
        workload(inline)
    } else {
        workload(&mut kept())
    }
}

impl Kept {
    const fn new() -> Kept {
        Kept {
            base: 0,
            bits: Vec::new(),
            ranges: BTreeMap::new(),
            ages: BTreeSet::new(),
            bytes: 0,
            next: 0,
        }
    }

    /// Room for a bit per page of `[base, end)`, once.
    fn reserve(&mut self, base: usize, finish: usize) {
        if !self.bits.is_empty() || finish <= base {
            return;
        }
        self.base = base;
        self.bits = vec![0; ((finish - base) / PAGE).div_ceil(64)];
    }

    /// Bit numbers of the pages of `[from, to)`.
    fn pages(&self, origin: usize, destination: usize) -> Range<usize> {
        let most = self.bits.len() * 64;
        let page = |location: usize| (location.saturating_sub(self.base) / PAGE).min(most);
        page(origin)..page(destination)
    }

    fn mark(&mut self, origin: usize, destination: usize, enabled: bool) {
        for item in self.pages(origin, destination) {
            if enabled {
                self.bits[item / 64] |= 1 << (item % 64);
            } else {
                self.bits[item / 64] &= !(1 << (item % 64));
            }
        }
    }

    /// Whether every page of `[from, to)` is known committed.
    fn all(&self, origin: usize, destination: usize) -> bool {
        let mut pages = self.pages(origin, destination);
        origin >= self.base
            && pages.len() == (destination - origin) / PAGE
            && pages.all(|page| self.bits[page / 64] >> (page % 64) & 1 != 0)
    }

    fn insert(&mut self, begin: usize, finish: usize, age: u64) {
        self.ranges.insert(begin, (finish, age));
        self.ages.insert((age, begin));
        self.bytes += finish - begin;
    }

    /// Takes `[from, to)` out of the kept ranges (what is kept either side
    /// stays, with its age).
    fn take(&mut self, origin: usize, destination: usize) {
        let mut hit: Vec<(usize, usize, u64)> = Vec::new();
        if let Some((&s, &(e, age))) = self.ranges.range(..origin).next_back()
            && e > origin
        {
            hit.push((s, e, age));
        }
        hit.extend(
            self.ranges
                .range(origin..destination)
                .map(|(&s, &(e, age))| (s, e, age)),
        );
        for (s, e, age) in hit {
            self.ranges.remove(&s);
            self.ages.remove(&(age, s));
            self.bytes -= e - s;
            if s < origin {
                self.insert(s, origin, age);
            }
            if e > destination {
                self.insert(destination, e, age);
            }
        }
    }

    /// `[from, to)` kept, the youngest.
    fn keep(&mut self, origin: usize, destination: usize) {
        self.take(origin, destination);
        let age = self.next;
        self.next += 1;
        self.insert(origin, destination, age);
    }

    fn oldest(&mut self) -> Option<(usize, usize)> {
        let (_, begin) = self.ages.pop_first()?;
        let (finish, _) = self.ranges.remove(&begin)?;
        self.bytes -= finish - begin;
        Some((begin, finish))
    }

    /// Past `budget`, the oldest kept ranges let go: those to decommit
    /// (marked not committed here), and how many a live allocation of
    /// `live` still reaches (left committed, never expected).
    fn trim(
        &mut self,
        allowance: usize,
        alive: &BTreeMap<usize, LiveRange>,
    ) -> (Vec<(usize, usize)>, usize) {
        let (mut output, mut under_live) = (Vec::new(), 0);
        while self.bytes > allowance {
            let Some((s, e)) = self.oldest() else { break };
            if alive
                .range(..e)
                .next_back()
                .is_some_and(|(&a, r)| (a + r.len).next_multiple_of(PAGE) > s)
            {
                under_live += 1;
                continue;
            }
            self.mark(s, e, false);
            output.push((s, e));
        }
        (output, under_live)
    }
}

/// A free's pages `[from, to)` kept; past the budget the oldest kept are
/// decommitted. `live` is the live allocations (their lock held).
fn keep_range(
    retained: &mut Kept,
    alive: &BTreeMap<usize, LiveRange>,
    origin: usize,
    destination: usize,
    allowance: usize,
) {
    retained.keep(origin, destination);
    let (missing, under_live) = retained.trim(allowance, alive);
    if under_live != 0 {
        tracing::warn!(
            under_live,
            "write-combined heap: a kept range under a live allocation; left committed"
        );
    }
    for (s, e) in missing {
        let started = Instant::now();
        // SAFETY: whole pages of the heap's reservation that no live
        // allocation reaches (checked by `trim`, under the live lock).
        unsafe { VirtualFree(s as *mut _, e - s, MEM_DECOMMIT) };
        COUNTS[DECOMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        COUNTS[DECOMMITS].fetch_add(1, Relaxed);
    }
}

/// The fault path only commits an already reserved page. It does not update
/// the allocator's eager-commit credits or the LRU's known-committed bits.
fn commit_fault_page(page: usize, protect: u32) -> bool {
    // SAFETY: callers supply a page of an owned reservation. An overlapping
    // decommit can make this instruction fault again, as in the legacy path.
    !unsafe { VirtualAlloc(page as *const _, PAGE, MEM_COMMIT, protect) }.is_null()
}

/// Installs the handler for an access of the heap outside a live
/// allocation, once.
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn outside(exception_pointers: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*exception_pointers).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        if what > 1 || !in_range(at) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let page = at & !(PAGE - 1);
        if !commit_fault_page(page, PROTECT.load(Relaxed) as u32) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if COUNTS[2].fetch_add(1, Relaxed) < 8 && !FAST.get().copied().unwrap_or(false) {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                code = format_args!("{:#x}", r.ExceptionAddress as usize),
                write = what == 1,
                "write-combined heap: an access outside a live allocation, its page committed"
            );
        }
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: Once = Once::new();
    // SAFETY: a handler that reads the record it is given and commits
    // memory of ours.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(outside));
    });
}

#[cfg(test)]
mod keep_tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn keep_budget_accepts_mib_and_legacy_switches() {
        for (raw_value, mib) in [
            (None, 64),
            (Some(""), 64),
            (Some(" "), 64),
            (Some("1"), 64),
            (Some(" On "), 64),
            (Some("true"), 64),
            (Some("yes"), 64),
            (Some("0"), 0),
            (Some("OFF"), 0),
            (Some("false"), 0),
            (Some("no"), 0),
            (Some("2"), 2),
            (Some(" 16 "), 16),
            (Some("32"), 32),
            (Some("512"), 256),
            (Some("18446744073709551615"), 256),
            (Some("invalid"), 64),
            (Some("-16"), 64),
        ] {
            assert_eq!(parse_keep_budget(raw_value), mib << 20, "{raw_value:?}");
        }
    }

    fn reserved() -> Kept {
        let mut retained = Kept::new();
        retained.reserve(0x10000, 0x10000 + 64 * PAGE);
        retained
    }

    #[test]
    fn kept_ranges_split_and_age() {
        let mut retained = Kept::new();
        retained.keep(0x1000, 0x5000);
        retained.keep(0x8000, 0x9000);
        assert_eq!(retained.bytes, 0x5000);
        retained.take(0x2000, 0x3000);
        assert_eq!(retained.bytes, 0x4000);
        assert_eq!(retained.oldest(), Some((0x1000, 0x2000)));
        assert_eq!(retained.oldest(), Some((0x3000, 0x5000)));
        assert_eq!(retained.oldest(), Some((0x8000, 0x9000)));
        assert_eq!((retained.oldest(), retained.bytes), (None, 0));
        retained.keep(0x1000, 0x3000);
        retained.keep(0x2000, 0x4000);
        assert_eq!(retained.bytes, 0x3000);
        assert_eq!(retained.oldest(), Some((0x1000, 0x2000)));
    }

    #[test]
    fn committed_pages_serve_an_allocation_again() {
        let mut reserved_result = reserved();
        let (left, right) = (0x10000 + 4 * PAGE, 0x10000 + 8 * PAGE);
        assert!(!reserved_result.all(left, right));
        reserved_result.mark(left, right, true);
        reserved_result.keep(left, right);
        reserved_result.take(left, right);
        assert_eq!(reserved_result.bytes, 0);
        assert!(reserved_result.all(left, right));
        assert!(!reserved_result.all(left, right + PAGE));
        assert!(!reserved_result.all(0x1000, 0x3000));
    }

    #[test]
    fn past_the_budget_the_oldest_are_let_go() {
        let mut reserved_result = reserved();
        let page = |number: usize| 0x10000 + number * PAGE;
        for item in [0, 2, 4] {
            reserved_result.mark(page(item), page(item + 2), true);
            reserved_result.keep(page(item), page(item + 2));
        }
        let none = BTreeMap::new();
        assert_eq!(reserved_result.trim(6 * PAGE, &none), (vec![], 0));
        assert_eq!(
            reserved_result.trim(4 * PAGE, &none),
            (vec![(page(0), page(2))], 0)
        );
        assert_eq!(reserved_result.bytes, 4 * PAGE);
        assert!(!reserved_result.all(page(0), page(2)));
        assert!(reserved_result.all(page(2), page(6)));
        let alive = BTreeMap::from([(
            page(3),
            LiveRange {
                len: 16,
                generation: 0,
                credited: 0,
            },
        )]);
        assert_eq!(
            reserved_result.trim(0, &alive),
            (vec![(page(4), page(6))], 1)
        );
        assert_eq!(reserved_result.bytes, 0);
        assert!(reserved_result.all(page(2), page(4)));
    }

    #[test]
    fn stale_commit_cannot_credit_an_address_reused_after_a_failed_commit() {
        let counters = [const { AtomicU64::new(0) }; 8];
        let current_state = Mutex::new(Live {
            ranges: BTreeMap::new(),
            next: 0,
            kept: reserved(),
        });
        let location = 0x12000;
        let previous = current_state.lock().unwrap().add(location, 64, &counters);
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                let mut current_state = current_state.lock().unwrap();
                assert!(!current_state.credit(location, previous, PAGE as u64, &counters));
            });
            let mut current_state = current_state.lock().unwrap();
            let reused = current_state.add(location, 64, &counters);
            assert!(current_state.credit(location, reused, PAGE as u64, &counters));
            drop(current_state);
            barrier.wait();
        });
        assert_eq!(counters[0].load(Relaxed), PAGE as u64);
        assert_eq!(counters[1].load(Relaxed), PAGE as u64);
    }

    #[test]
    fn concurrent_first_touches_commit_reserved_pages_without_live_metadata() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE};
        const PAGES: usize = 64;
        // SAFETY: the test owns this reservation until all threads join.
        let base =
            unsafe { VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE, PAGE_READWRITE) }
                as usize;
        assert_ne!(base, 0);
        struct Reservation(usize);
        impl Drop for Reservation {
            fn drop(&mut self) {
                // SAFETY: the reservation belongs to this test.
                unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
            }
        }
        let _reservation = Reservation(base);
        std::thread::scope(|scope| {
            for worker_thread in 0..8 {
                scope.spawn(move || {
                    for page in (0..PAGES).cycle().take(PAGES * 4) {
                        let address = base + page * PAGE;
                        assert!(commit_fault_page(address, PAGE_READWRITE));
                        // SAFETY: the page was committed and each worker owns
                        // a distinct byte, even when the commits overlap.
                        unsafe {
                            ((address + worker_thread) as *mut u8).write((worker_thread + 1) as u8)
                        };
                    }
                });
            }
        });
        for page in 0..PAGES {
            // SAFETY: each byte was initialized before the threads joined.
            let raw_bytes =
                unsafe { std::slice::from_raw_parts((base + page * PAGE) as *const u8, 8) };
            assert_eq!(raw_bytes, &[1, 2, 3, 4, 5, 6, 7, 8]);
        }
    }
}
