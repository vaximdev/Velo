//! Which title memory the title wrote since a host copy took it (decision
//! 0007, "Copies of title memory"). The runtime reserves title GPU memory
//! with write watching (`velo-hle` xmem), so the kernel keeps a dirty bit
//! per 4 KiB page; asking for a range's written pages also clears them. Host
//! copies of the same memory can overlap (nested buffers, textures in
//! buffers), so what one asks is kept here for the others: a journal of
//! each page's last write, numbered by the asking.
//!
//! Physical-page views (xmem's sections) cannot be write-watched. There a
//! copy leaves each 64 KiB block it took read-only, and our vectored handler
//! takes the first write to it: it notes the block as written and gives the
//! write access back. The runtime tells us when it maps or unmaps views
//! ([`title_memory_remapped`]), which resets their protection. Blocks found
//! wholly uncommitted are skipped while they remain so; one query can
//! confirm a whole region, including ordinary reservations between views.
//!
//! A system call writing into a guarded block fails (none is known to).

use crate::bufobj;
use crate::finals;
use crate::gut_uma;
use crate::heapfeed;
use crate::host;
use crate::perf_flags;
use crate::stall;
use crate::stall::Doing;
use crate::texevents;
use crate::titleviews;
use crate::vmcalls;
use crate::vmcalls::Vm;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::marker::PhantomData;
use std::mem;
use std::sync::Condvar;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::RwLockReadGuard;
use std::sync::RwLockWriteGuard;
use std::sync::TryLockError;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};
use windows_sys::Win32;

use crate::pagetable::{PageBits, PageU64};

/// The unit tracked and copied: 64 KiB, the console's page (the kernel's
/// 4 KiB pages fold into it). Finer units made the checks of the world's
/// big buffers cost more than the copies they saved.
pub(crate) const PAGE: usize = 64 << 10;
/// The kernel's page, the unit of its answers.
const KERNEL_PAGE: usize = 4096;

struct Journal {
    /// Numbers the askings; 0 is "never".
    asked: u64,
    /// Page number → the asking that last found it written.
    written: PageU64,
    /// Room for the kernel's answer.
    found: Vec<usize>,
    /// Page ranges asked ahead for a submission's refreshes ([`ask_ahead`])
    /// and the asking that did: `writes` answers for a range inside one
    /// from the journal, without another kernel call.
    ahead: Vec<(usize, usize)>,
    ahead_asked: u64,
    /// The ahead asking stands for a whole submission ([`ask_once`]): no
    /// other ahead asking is made, and `ahead` stays, until
    /// [`ask_once_end`].
    kept: bool,
}

static JOURNAL: RwLock<Journal> = RwLock::new(Journal {
    asked: 0,
    written: PageU64::new(),
    found: Vec::new(),
    ahead: Vec::new(),
    ahead_asked: 0,
    kept: false,
});

/// Mirrors `Journal::kept` so callers can skip redundant `ask_ahead` /
/// `ask_ahead_done` work without acquiring `GUARDS` or `JOURNAL`.
static KEPT: AtomicBool = AtomicBool::new(false);

/// Whether a submission-wide `ask_once` is currently active.
pub(crate) fn kept() -> bool {
    KEPT.load(Ordering::Acquire)
}

/// Ranges of one submission closer than this are asked about together:
/// walking the pages between them costs less than another kernel call (a
/// call that resets written pages costs 30-70 microseconds whatever the
/// range).
const AHEAD_GAP: usize = (8 << 20) / PAGE;
/// The most one asking covers (its answer needs 8 bytes per 4 KiB page).
const AHEAD_MAX: usize = (1 << 30) / PAGE;

/// Asks the kernel about many ranges `(start, end)` at once, before the
/// [`writes`] of each: ranges close together are one asking, and `writes`
/// then answers from the journal until [`ask_ahead_done`]. The world's
/// submissions refresh thousands of host copies (6,664 askings a frame,
/// 456 ms, in one run). Ranges that are not write-watched, or lie alone, are
/// left to `writes`.
pub(crate) fn ask_ahead(spans: &[(usize, usize)]) {
    if kept() {
        return;
    }
    let unowned;
    let spans = if gut_uma::any() {
        unowned = gut_uma::without_owned(spans);
        &unowned[..]
    } else {
        spans
    };
    let _zone = velo_tracy::zone!("write watch: ask ahead");
    ASK_PIECES.with_borrow_mut(|(pieces, views)| {
        unviewed_pieces(spans, pieces, views);
        if pieces.len() < 2 {
            return;
        }
        let mut journal_write_result = journal_write();
        if journal_write_result.kept {
            return;
        }
        let j = &mut *journal_write_result;
        j.asked += 1;
        j.ahead_asked = j.asked;
        j.ahead.clear();
        ask_grouped(j, pieces, AHEAD_GAP);
        #[cfg(feature = "diagnostics")]
        calls::covering(&j.ahead, spans);
        normalize_ahead(&mut j.ahead);
    });
}

thread_local! {
    static ASK_PIECES: std::cell::RefCell<(Vec<(usize, usize)>, Vec<usize>)> =
        const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
}

#[cfg(test)]
thread_local! {
    static BETWEEN_ASK_ONCE_PASSES: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

fn unviewed_pieces(
    spans: &[(usize, usize)],
    pieces: &mut Vec<(usize, usize)>,
    views: &mut Vec<usize>,
) {
    pieces.clear();
    views.clear();
    {
        let guards_result = guards();
        for &(begin, finish) in spans {
            if begin >= finish {
                continue;
            }
            let piece = (begin / PAGE, finish.div_ceil(PAGE));
            if known_view(&guards_result, piece.0) {
                views.push(piece.0);
            } else {
                pieces.push(piece);
            }
        }
    }
    for _ in 0..views.len() {
        vmcalls::spared();
    }
    pieces.sort_unstable();
    views.sort_unstable();
}

fn ask_grouped(journal: &mut Journal, pieces: &[(usize, usize)], gap: usize) {
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let mut latest = pieces[i].1;
        let mut k = i + 1;
        while k < pieces.len()
            && pieces[k].0 <= latest + gap
            && latest.max(pieces[k].1) - first <= AHEAD_MAX
        {
            latest = latest.max(pieces[k].1);
            k += 1;
        }
        ask_run(journal, &pieces[i..k]);
        i = k;
    }
}

/// Sorts and merges overlapping or adjacent `[first, last)` page runs in
/// `ahead` so `ahead_covers` can answer queries in O(log K) via binary search.
/// Merging is sound because every run in `ahead` was queried under the same
/// `Journal::ahead_asked` timestamp, so the union of `ahead` is the exact set
/// of pages whose `Journal::written` entries are current for `ahead_asked`.
fn normalize_ahead(ahead: &mut Vec<(usize, usize)>) {
    if ahead.len() <= 1 {
        return;
    }
    ahead.sort_unstable();
    let mut write = 0usize;
    for read in 1..ahead.len() {
        let (begin, finish) = ahead[read];
        if begin <= ahead[write].1 {
            ahead[write].1 = ahead[write].1.max(finish);
        } else {
            write += 1;
            ahead[write] = (begin, finish);
        }
    }
    ahead.truncate(write + 1);
}

/// Inserts `[first, last)` into an already-normalized (sorted, disjoint,
/// non-adjacent) `ahead` vector, merging any overlapping or adjacent runs in
/// place so `ahead_covers` remains valid immediately after every insert.
fn insert_ahead_run(ahead: &mut Vec<(usize, usize)>, mut first: usize, mut latest: usize) {
    if first >= latest {
        return;
    }
    // First index whose end >= first (could overlap or touch on the left).
    let low = ahead.partition_point(|&(_, b)| b < first);
    let mut high = low;
    while high < ahead.len() && ahead[high].0 <= latest {
        first = first.min(ahead[high].0);
        latest = latest.max(ahead[high].1);
        high += 1;
    }
    if low == high {
        ahead.insert(low, (first, latest));
    } else {
        ahead[low] = (first, latest);
        if high > low + 1 {
            ahead.drain(low + 1..high);
        }
    }
}

/// Whether the normalized (sorted, disjoint) page runs in `ahead` cover
/// `[first, last)`.
#[inline]
fn ahead_covers(ahead: &[(usize, usize)], first: usize, latest: usize) -> bool {
    let partition_point_result = ahead.partition_point(|&(a, _)| a <= first);
    partition_point_result > 0 && first <= latest && latest <= ahead[partition_point_result - 1].1
}

/// Asks about any non-view byte ranges in `ranges` not yet covered by `ahead`
/// (already normalized), merging each successful ask into `ahead` immediately
/// so later ranges covered by the union of earlier asks in the same batch do
/// not trigger redundant kernel calls. Returns the raw `(first, last)` page
/// pairs passed to `ask` for `calls::covering` diagnostics.
fn ask_once_uncovered(
    ahead: &mut Vec<(usize, usize)>,
    spans: &[(usize, usize)],
    mut is_known_view: impl FnMut(usize) -> bool,
    mut ask: impl FnMut(usize, usize) -> bool,
) -> Vec<(usize, usize)> {
    let mut added = Vec::new();
    for &(begin, finish) in spans {
        if begin >= finish {
            continue;
        }
        let (first, latest) = (begin / PAGE, finish.div_ceil(PAGE));
        if ahead_covers(ahead, first, latest) {
            continue;
        }
        if is_known_view(first) {
            continue;
        }
        if ask(first, latest) {
            added.push((first, latest));
            insert_ahead_run(ahead, first, latest);
        }
    }
    added
}

/// Since the last frame line: the kernel askings that took a millisecond
/// or more, their microseconds, and the longest asking's. An asking walks
/// page tables, some ten microseconds for most ranges; in one run the 2,644
/// askings of a frame took 219 ms in the lines where the pass over the
/// heap's views ran long, 25-50 ms in the others. These numbers say
/// whether a few askings wait for something or all of them are slow.
#[cfg(feature = "diagnostics")]
static SLOW: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
fn slow(micros: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if micros >= 1000 {
        SLOW[0].fetch_add(1, Relaxed);
        SLOW[1].fetch_add(micros, Relaxed);
    }
    SLOW[2].fetch_max(micros, Relaxed);
}

/// [`SLOW`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn slow_asks() -> [u64; 3] {
    [0, 1, 2].map(|item| SLOW[item].swap(0, Ordering::Relaxed))
}

/// The submission's refreshes are done: `writes` asks the kernel again.
pub(crate) fn ask_ahead_done() {
    if kept() {
        return;
    }
    let mut journal_write_result = journal_write();
    if !journal_write_result.kept {
        journal_write_result.ahead.clear();
    }
}

/// A submission asks the kernel once, before its first refresh, about
/// every range its lists refresh: asks about `ranges` as [`ask_ahead`]
/// does, and lets that asking stand until [`ask_once_end`].
///
/// A submission's refreshes are done in groups, between the title's own
/// buffer copies (each copy flushes the refreshes recorded before it), and
/// every group asked the kernel again: 2,644 askings a frame, 70 a
/// submission. The journal answers all of them from one asking made when
/// the submission starts (one run, with card buffers: 375-450 ms a frame
/// against 573-647, the picture unchanged over four minutes).
///
/// What changes: memory the title's other threads write while the
/// submission is being prepared is seen by the next submission's asking,
/// not by this one's later groups. What this submission's lists read was
/// written before they were submitted, so before the asking. Our own
/// writes into title memory while preparing are told to the journal
/// ([`wrote`]) or end the asking ([`ask_once_end`]).
pub(crate) fn ask_once(spans: &[(usize, usize)]) {
    let _zone = velo_tracy::zone!("write watch: one asking");
    ASK_PIECES.with_borrow_mut(|(pieces, views)| {
        unviewed_pieces(spans, pieces, views);
        let mut journal_write_result = journal_write();
        let j = &mut *journal_write_result;
        j.asked += 1;
        j.ahead_asked = j.asked;
        j.ahead.clear();
        if pieces.len() >= 2 {
            ask_grouped(j, pieces, AHEAD_GAP);
            #[cfg(feature = "diagnostics")]
            calls::covering(&j.ahead, spans);
            normalize_ahead(&mut j.ahead);
        }
        #[cfg(test)]
        BETWEEN_ASK_ONCE_PASSES.with_borrow_mut(|hook| {
            if let Some(hook) = hook {
                hook();
            }
        });
        // `ask_ahead` leaves a range that lies alone to `writes`, which asks
        // once per flush: with one asking for the submission that was every
        // such range asked again at each of its 70 flushes (one run: 2,300
        // askings a frame with the switch on, as without it). They are asked
        // here, once; what is not write-watched stays with `writes`.
        let mut ahead = mem::take(&mut j.ahead);
        let added = ask_once_uncovered(
            &mut ahead,
            spans,
            |first| views.binary_search(&first).is_ok(),
            |first, latest| ask_kernel(j, first, latest),
        );
        j.ahead = ahead;
        #[cfg(feature = "diagnostics")]
        if !added.is_empty() {
            calls::covering(&added, spans);
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = added;
        j.kept = !j.ahead.is_empty();
        KEPT.store(j.kept, Ordering::Release);
    });
}

/// The submission's one asking stands no longer: its refreshes are done,
/// or title memory was written in a way the journal was not told.
pub(crate) fn ask_once_end() {
    if !kept() {
        return;
    }
    let mut journal_write_result = journal_write();
    if journal_write_result.kept {
        journal_write_result.kept = false;
        KEPT.store(false, Ordering::Release);
        journal_write_result.ahead.clear();
    }
}

/// We wrote title memory `[at, at + len)` while a submission's one asking
/// stands (the title's buffer copies, done at submission): its pages count
/// as written after that asking, so the refreshes that follow copy them.
pub(crate) fn wrote(location: usize, length: usize) {
    if !kept() || length == 0 {
        return;
    }
    let mut journal_write_result = journal_write();
    if !journal_write_result.kept {
        return;
    }
    journal_write_result.asked += 1;
    let current_time = journal_write_result.asked;
    journal_write_result.ahead_asked = current_time;
    for page in location / PAGE..location.saturating_add(length).div_ceil(PAGE) {
        journal_write_result.written.insert(page, current_time);
    }
}

/// One kernel asking for `pieces` (page ranges in order); by halves if it
/// fails, as a run across two reservations or into memory that is not
/// write-watched does. A piece alone is left to [`writes`].
fn ask_run(journal: &mut Journal, pieces: &[(usize, usize)]) {
    if pieces.len() < 2 {
        return;
    }
    let first = pieces[0].0;
    let latest = pieces.iter().map(|piece| piece.1).max().unwrap_or(first);
    if ask_kernel(journal, first, latest) {
        journal.ahead.push((first, latest));
        return;
    }
    let (left, right) = pieces.split_at(pieces.len() / 2);
    ask_run(journal, left);
    ask_run(journal, right);
}

/// Asks the kernel for the written pages of pages `[first, last)` and notes
/// them in the journal under the ahead asking; false (and nothing changed)
/// if the range is not write-watched memory of one reservation.
fn ask_kernel(journal: &mut Journal, first: usize, latest: usize) -> bool {
    let _zone = velo_tracy::zone!("write watch: GetWriteWatch over the asked run");
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    let mut total = (latest - first) * PAGE / KERNEL_PAGE;
    journal.found.resize(total.max(journal.found.len()), 0);
    let mut granularity = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // SAFETY: the answer buffer holds `count` entries.
    let failed = vmcalls::timed(
        || unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                (first * PAGE) as *const _,
                (latest - first) * PAGE,
                journal.found.as_mut_ptr().cast(),
                &mut total,
                &mut granularity,
            )
        },
        |r| {
            if *r == 0 { Vm::Watch } else { Vm::WatchFailed }
        },
    ) != 0;
    #[cfg(feature = "diagnostics")]
    calls::note(0, first, latest, failed);
    if failed {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::Watches, 1);
        add(C::WatchUs, started.elapsed().as_micros() as u64);
        slow(started.elapsed().as_micros() as u64);
    }
    let current_time = journal.ahead_asked;
    let Journal {
        found: located,
        written: stored,
        ..
    } = journal;
    let mut last_page = usize::MAX;
    for &location in &located[..total] {
        let page = location / PAGE;
        if page != last_page {
            last_page = page;
            stored.insert(page, current_time);
        }
    }
    true
}

#[inline]
fn asked_any_in(
    journal: &Journal,
    first: usize,
    latest: usize,
    mut predicate: impl FnMut(usize, u64) -> bool,
) -> Option<bool> {
    ahead_covers(&journal.ahead, first, latest).then(|| {
        let mut any = false;
        journal
            .written
            .for_each_in_range(first, latest, |p, w| any = any || predicate(p, w));
        any
    })
}

#[inline]
fn writes_ahead_into(
    journal: &Journal,
    first: usize,
    latest: usize,
    output: &mut Vec<(usize, u64)>,
) -> Option<u64> {
    if ahead_covers(&journal.ahead, first, latest) {
        journal
            .written
            .for_each_in_range(first, latest, |p, w| output.push((p, w)));
        Some(journal.ahead_asked)
    } else {
        None
    }
}

/// Zero-allocation check of whether any page written in `[start, end)` matches
/// `pred` when the submission's ahead asking covers the range. Returns `None`
/// if the kernel would have to be asked.
pub(crate) fn asked_any(
    begin: usize,
    finish: usize,
    predicate: impl FnMut(usize, u64) -> bool,
) -> Option<bool> {
    let (first, latest) = (begin / PAGE, finish.div_ceil(PAGE));
    let journal_read_result = journal_read();
    asked_any_in(&journal_read_result, first, latest, predicate)
}

/// Queries and resets hardware write-watch dirty bits at 4 KiB granularity for
/// `[start, start + len)`, updating the shared 64 KiB journal so overlapping
/// `Shadow` copies never miss writes, and unioning any 64 KiB pages recorded
/// in the journal after `since` (e.g. cleared by `ask_once`).
///
/// Returns `None` if the range is not `MEM_WRITE_WATCH` memory. When `since == 0`
/// (initial baseline), resets dirty bits and returns `Some((now, Vec::new()))`.
/// Otherwise returns `Some((now, merged_byte_spans_relative_to_start))`.
pub(crate) fn dirty_4k_spans(
    begin: usize,
    length: usize,
    since: u64,
) -> Option<(u64, Vec<(usize, usize)>)> {
    if length == 0 {
        return Some((since, Vec::new()));
    }
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    let finish = begin.checked_add(length)?;
    let a4 = begin & !(KERNEL_PAGE - 1);
    let b4 = finish.next_multiple_of(KERNEL_PAGE);
    let mut total = (b4 - a4) / KERNEL_PAGE;
    let (first_64k, last_64k) = (begin / PAGE, finish.div_ceil(PAGE));

    let mut j_guard = journal_write();
    let this_j_guard = &mut *j_guard;
    this_j_guard
        .found
        .resize(total.max(this_j_guard.found.len()), 0);
    let mut granularity = 0u32;
    // SAFETY: `j.found` holds at least `count` entries; `a4..b4` is page-aligned.
    let rc = unsafe {
        GetWriteWatch(
            WRITE_WATCH_FLAG_RESET,
            a4 as *const _,
            b4 - a4,
            this_j_guard.found.as_mut_ptr().cast(),
            &mut total,
            &mut granularity,
        )
    };
    if rc != 0 {
        return None;
    }

    this_j_guard.asked += 1;
    let current_time = this_j_guard.asked;
    let mut spans: Vec<(usize, usize)> = Vec::new();
    if since > 0 {
        this_j_guard
            .written
            .for_each_in_range(first_64k, last_64k, |p, w| {
                if w > since {
                    let s = (p * PAGE).max(begin);
                    let e = ((p + 1) * PAGE).min(finish);
                    if s < e {
                        spans.push((s - begin, e - begin));
                    }
                }
            });
    }
    let gran = (granularity as usize).max(KERNEL_PAGE);
    for index in 0..total {
        let address = this_j_guard.found[index];
        this_j_guard.written.insert(address / PAGE, current_time);
        if since > 0 {
            let s = address.max(begin);
            let e = address.saturating_add(gran).min(finish);
            if s < e {
                spans.push((s - begin, e - begin));
            }
        }
    }
    drop(j_guard);

    if since == 0 || spans.is_empty() {
        return Some((current_time, Vec::new()));
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (left, right) in spans {
        match merged.last_mut() {
            Some(latest) if left <= latest.1 => latest.1 = latest.1.max(right),
            _ => merged.push((left, right)),
        }
    }
    Some((current_time, merged))
}

/// The pages of `[start, end)` (whole pages) as last written, for pages
/// written since tracking began: fills `out` (cleared first) with
/// `(page number, asking)` in page order and returns this asking's number,
/// which is higher than any in the list but those the kernel just reported.
/// `None` if the memory is neither write-watched nor view memory, which is
/// guarded.
pub(crate) fn writes_into(
    begin: usize,
    finish: usize,
    output: &mut Vec<(usize, u64)>,
) -> Option<u64> {
    let _zone = velo_tracy::zone_fine!("write watch: writes in a range");
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    output.clear();
    let (first, latest) = (begin / PAGE, finish.div_ceil(PAGE));
    // Fast read-only path: when asked ahead for the submission, parallel
    // refresh threads share the journal without serializing on a mutex.
    {
        let journal_read_result = journal_read();
        if let Some(requested) = writes_ahead_into(&journal_read_result, first, latest, output) {
            return Some(requested);
        }
    }
    let mut journal_write_result = journal_write();
    let j = &mut *journal_write_result;
    // Re-check after acquiring the write lock.
    if let Some(requested) = writes_ahead_into(j, first, latest, output) {
        return Some(requested);
    }
    let mut total = (latest - first) * PAGE / KERNEL_PAGE;
    j.found.resize(total.max(j.found.len()), 0);
    let mut granularity = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // A known view: the asking would fail.
    let resource_view = known_view(&guards(), first);
    if resource_view {
        vmcalls::spared();
    }
    // SAFETY: the answer buffer holds `count` entries.
    let failed = resource_view
        || vmcalls::timed(
            || unsafe {
                GetWriteWatch(
                    WRITE_WATCH_FLAG_RESET,
                    (first * PAGE) as *const _,
                    (latest - first) * PAGE,
                    j.found.as_mut_ptr().cast(),
                    &mut total,
                    &mut granularity,
                )
            },
            |r| {
                if *r == 0 { Vm::Watch } else { Vm::WatchFailed }
            },
        ) != 0;
    #[cfg(feature = "diagnostics")]
    if !resource_view {
        calls::note(1, first, latest, failed);
        calls::covered(first, latest, begin, finish);
    }
    let guarded = if failed {
        total = 0;
        #[cfg(feature = "diagnostics")]
        let guarding = std::time::Instant::now();
        let stored = guard(first * PAGE, latest * PAGE);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(
            crate::copystat::C::GuardUs,
            guarding.elapsed().as_micros() as u64,
        );
        stored?
    } else {
        Vec::new()
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::Watches, 1);
        add(C::WatchUs, started.elapsed().as_micros() as u64);
        slow(started.elapsed().as_micros() as u64);
    }
    j.asked += 1;
    let current_time = j.asked;
    let Journal {
        found: located,
        written: stored,
        ..
    } = j;
    let mut last_page = usize::MAX;
    for &location in &located[..total] {
        let page = location / PAGE;
        if page != last_page {
            last_page = page;
            stored.insert(page, current_time);
        }
    }
    for page in guarded {
        stored.insert(page, current_time);
    }
    stored.for_each_in_range(first, latest, |p, w| output.push((p, w)));
    Some(current_time)
}

/// Guarded blocks of view memory.
const BLOCK: usize = PAGE;

struct Guards {
    /// Blocks we made read-only.
    protected: PageBits,
    /// Of those, the ones not written since a copy took them.
    clean: PageBits,
    /// Blocks already copied as zeros. While they remain wholly uncommitted,
    /// the copy can skip hundreds of MB of failing kernel reads per world frame.
    absent: PageBits,
    /// Other addresses of guarded blocks' bytes, made read-only with them:
    /// alias block → the guarded blocks whose bytes it shows. The title
    /// maps some physical pages twice and writes them through the other
    /// address (Bink decodes its video planes 0x600000000 below the
    /// textures the GPU samples); guarding only the texture's address saw
    /// none of those writes, and the planes changed only at the hash every
    /// eighth frame (three decode slots shown in turn, two of them stale).
    alias: BTreeMap<usize, BTreeSet<usize>>,
    /// Guarded block → its alias blocks (the reverse of `alias`).
    alias_of: BTreeMap<usize, BTreeSet<usize>>,
    /// Blocks found to be view memory by a guarding,
    /// kept until the runtime maps or unmaps them ([`title_memory_remapped`]).
    views: PageBits,
    /// When each guarded block was last made read-only, kept only with
    /// [`hot`] on: a write fault soon after makes the block hot.
    guarded_at: BTreeMap<usize, std::time::Instant>,
    /// Hot blocks → until when they rest unguarded ([`hot`]).
    hot: BTreeMap<usize, std::time::Instant>,
}

/// How long a block the title writes again soon after it was guarded is
/// left open (`VELO_GUARD_HOT=<ms>`; 20 under Wine unless set, off
/// elsewhere; `0`: off). Hot-guard cooldown: a write fault that opens a block within that time of
/// its guarding makes it rest that long unguarded. Meanwhile every
/// guarding of a range holding it reports it written (it is not clean), so
/// its copy takes it at every refresh: no write is missed, with no fault and
/// no change of protection. Under Wine both cost far more than on Windows
/// (a fault is a signal, and each protection change waits for Wine's one
/// lock over the address space); the prologue's streaming makes thousands a
/// second. Measured there (RTX 5070 Ti, Proton): frames over 70 ms 331 ->
/// 286 with 20 ms, the frame rate after it unchanged; 50 ms cut as many
/// but cost 1.4 fps.
fn hot() -> Option<std::time::Duration> {
    static HOT: OnceLock<Option<std::time::Duration>> = OnceLock::new();
    *HOT.get_or_init(|| {
        let given = env::var("VELO_GUARD_HOT")
            .ok()
            .and_then(|value| value.trim().parse::<f64>().ok());
        let ms = match given {
            Some(millis) => millis,
            None if host::on_wine() => 20.0,
            None => 0.0,
        };
        let keep = (ms > 0.0 && ms.is_finite())
            .then(|| std::time::Duration::from_secs_f64(ms.min(10_000.0) / 1000.0));
        tracing::info!(
            ms = keep.map_or(0.0, |d| d.as_secs_f64() * 1000.0),
            "guards: hot blocks rest unguarded"
        );
        keep
    })
}

static GUARDS: Mutex<Guards> = Mutex::new(Guards {
    protected: PageBits::new(),
    clean: PageBits::new(),
    absent: PageBits::new(),
    alias: BTreeMap::new(),
    alias_of: BTreeMap::new(),
    views: PageBits::new(),
    guarded_at: BTreeMap::new(),
    hot: BTreeMap::new(),
});

// The other addresses of a guarded block's bytes. The title shows some
// physical pages at more than one address and writes them through one the
// copy did not take (see [`Guards::alias`]); the runtime's own writes into
// physical pages are told at every address they show at (`velo-hle`
// xmem `written`), so only the title's threads' writes are in question.
// Every other address of a guarded block is made read-only too, and a
// write through one faults and marks the block written
// ([`protect_aliases`]): one more protection change per alias when the
// block is guarded, and per alias when it is written.

/// A page shown at more addresses than this is guarded at the address a
/// copy took alone (copy-time bound:
/// the title shows one page wherever it has nothing, at thousands of
/// addresses, and guarding all of them would be thousands of protection
/// changes for a page nothing writes).
pub(crate) const MANY_VIEWS: usize = 64;

/// Diagnostics, since the start: blocks found to have other views when
/// they were guarded (those views were made read-only), guarded blocks
/// noted written because a view of their bytes was mapped
/// ([`views_mapped`]), and pages left to one view because they have more
/// than [`MANY_VIEWS`].
pub(crate) static ALIASES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Whether block `block` is known view memory: memory found to be a view
/// stays known as one until the runtime changes its mapping.
///
/// Physical-page views cannot be write-watched, so every asking of the
/// kernel about one fails, and a failing asking costs as much as one that
/// answers: under Wine it waits for the lock over the process's memory map,
/// which the title's changes of mapping hold (about a millisecond each in
/// the world, `crate::vmcalls`). A texture in view memory was asked about
/// twice before its guards were looked at (`texture.rs`: `writes(.., false)`
/// then `writes(.., true)`), at every submission that samples it; a
/// submission's one asking split runs holding a view in halves until they
/// failed alone. So a range whose first block is a known view
/// goes straight to the guards (or is answered "not write-watched"), and is
/// left out of the askings ahead; nothing else changes: the guards decide
/// what was written, as they did after the failing askings.
///
/// What is known: blocks a guarding took as a view (by the guards' own
/// notes, or `is_view`), and blocks the guards hold read-only or absent.
/// What forgets: [`title_memory_remapped`] over the block. If a block known
/// as a view became write-watched memory without the runtime telling us, it
/// is guarded instead of watched: writes by the title's threads still fault
/// and are noted, and the kernel's are opened by [`kernel_write_begins`].
fn known_view(guards: &Guards, block: usize) -> bool {
    guards.views.contains(block)
        || guards.protected.contains(block)
        || guards.absent.contains(block)
}

fn guards() -> MutexGuard<'static, Guards> {
    locked(&GUARDS, 0)
}

/// The write-watch journal, shared read lock taken.
fn journal_read() -> RwLockReadGuard<'static, Journal> {
    let g = match JOURNAL.try_read() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = stall::doing(Doing::JournalLock, 0);
            let journal = JOURNAL.read().unwrap_or_else(|error| error.into_inner());
            let micros = started.elapsed().as_micros() as u64;
            LOCK_WAITS[1].fetch_add(micros, Ordering::Relaxed);
            if micros >= 100 {
                LOCK_WAITS[3].fetch_add(1, Ordering::Relaxed);
            }
            journal
        }
    };
    stall::took_shared(1);
    g
}

/// The write-watch journal, exclusive write lock taken.
fn journal_write() -> RwLockWriteGuard<'static, Journal> {
    let g = match JOURNAL.try_write() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = stall::doing(Doing::JournalLock, 0);
            let journal = JOURNAL.write().unwrap_or_else(|error| error.into_inner());
            let micros = started.elapsed().as_micros() as u64;
            LOCK_WAITS[1].fetch_add(micros, Ordering::Relaxed);
            if micros >= 100 {
                LOCK_WAITS[3].fetch_add(1, Ordering::Relaxed);
            }
            journal
        }
    };
    stall::took(1);
    g
}

/// Diagnostics, since the last frame-rate line: the time threads waited
/// for the guards' lock and the journal's (microseconds), and the waits of
/// 100 us or more.
pub(crate) static LOCK_WAITS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// `lock`'s guard, the wait counted in [`LOCK_WAITS`] (`which`: 0 the
/// guards, 1 the journal) when it is not free at once.
fn locked<T>(lock: &'static Mutex<T>, which: usize) -> MutexGuard<'static, T> {
    let g = match lock.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let subject = if which == 0 {
                Doing::GuardsLock
            } else {
                Doing::JournalLock
            };
            let _noted = stall::doing(subject, 0);
            let this_lock = lock.lock().unwrap_or_else(|error| error.into_inner());
            let micros = started.elapsed().as_micros() as u64;
            LOCK_WAITS[which].fetch_add(micros, Ordering::Relaxed);
            if micros >= 100 {
                LOCK_WAITS[2 + which].fetch_add(1, Ordering::Relaxed);
            }
            this_lock
        }
    };
    stall::took(which);
    g
}

/// For [`crate::stall`]: whether the guards' lock and the journal's are
/// held now, and what can be seen without waiting (reads in place and
/// changes of mapping).
pub(crate) fn locks_state() -> (bool, bool, String) {
    let mut contents = String::new();
    let guards_held = matches!(GUARDS.try_lock(), Err(std::sync::TryLockError::WouldBlock));
    let journal_held = matches!(
        JOURNAL.try_write(),
        Err(std::sync::TryLockError::WouldBlock)
    );
    match SPANS.try_lock() {
        Ok(s) => {
            contents += &format!(
                "reads in place {} (first {:x?}), changes of mapping {:x?}, threads waiting {}",
                s.reads.len(),
                s.reads.iter().take(6).collect::<Vec<_>>(),
                s.changes.iter().take(6).collect::<Vec<_>>(),
                s.waiting
            );
        }
        Err(_) => contents += "the spans' lock held",
    }
    (guards_held, journal_held, contents)
}

/// First block in `[first, last)` absent from `set`, or `last` if every block
/// in `[first, last)` is present. Allocates nothing and stops at the first gap.
#[inline]
fn first_missing(page_bits: &PageBits, first: usize, latest: usize) -> usize {
    page_bits.first_missing(first, latest)
}

/// Maximal contiguous runs `[d_start, d_end)` of blocks in `[first, last)`
/// that are absent from `set`. Returns an empty `Vec` (zero heap allocation)
/// when every block in `[first, last)` is present.
fn missing_runs(page_bits: &PageBits, first: usize, latest: usize) -> Vec<(usize, usize)> {
    page_bits.missing_runs(first, latest)
}

/// For view memory: the pages of `[start, end)`'s blocks written since
/// they were last guarded (all of a block's pages), guarding them again
/// before the caller copies them. `None` if the memory is not a view.
fn guard(begin: usize, finish: usize) -> Option<Vec<usize>> {
    let _zone = velo_tracy::zone_fine!("guards: guard a range");
    // A range whose first block the guards hold already (read-only by our
    // hand, or noted absent) is a view: no question to Windows. The
    // question walks the page tables to the end of the pages that share the
    // first one's state, and a guarded view is one long run of read-only
    // pages: 0.6 ms for the title's 174 MB heap, 16 times a frame, and most
    // of the 68 ms a frame of "guards".
    let (first, latest) = (begin / BLOCK, finish.div_ceil(BLOCK));
    let mut guards_result = guards();
    let mut in_views = guards_result.views.contains(first);
    if !in_views
        && !guards_result.protected.contains(first)
        && !guards_result.absent.contains(first)
    {
        drop(guards_result);
        if !is_view(begin, finish) {
            return None;
        }
        install();
        guards_result = guards();
        in_views = guards_result.views.contains(first);
    } else if !HANDLER_INSTALLED.load(Ordering::Acquire) {
        // Never invoke AddVectoredExceptionHandler while holding GUARDS
        // (on_write acquires GUARDS inside RtlDispatchException).
        drop(guards_result);
        install();
        guards_result = guards();
        in_views = guards_result.views.contains(first);
    }
    if !in_views {
        guards_result.views.insert_range(first, latest);
    }
    Some(guard_view_locked(&mut guards_result, first, latest))
}

/// [`guard`] for memory known to be a view, with `GUARDS` already held.
fn guard_view_locked(guards: &mut Guards, first: usize, latest: usize) -> Vec<usize> {
    let _zone = velo_tracy::zone_fine!("guards: guard a view");
    let mut stored = Vec::new();
    // Nearly all blocks queried per frame (~150,000) are clean: extract only
    // the missing (dirty) runs via 64-block bitwise scans — zero heap
    // allocation when all blocks are clean.
    let dirty_runs = missing_runs(&guards.clean, first, latest);
    if dirty_runs.is_empty() {
        // Nothing written, mapped or new since the range was last taken.
        return stored;
    }
    let mut uncommitted_until = first;
    for (d_start, d_end) in dirty_runs {
        let mut run: Option<usize> = None;
        for block in d_start..d_end {
            let mut open = true;
            if guards.absent.contains(block) {
                // Ordinary commits need no runtime mapping notification. Reuse
                // this asking's query for the following blocks in the same region.
                if block >= uncommitted_until {
                    uncommitted_until = uncommitted_end(block);
                }
                open = block >= uncommitted_until;
                if open {
                    guards.absent.remove(block);
                }
            }
            if open {
                stored.extend(block * BLOCK / PAGE..(block + 1) * BLOCK / PAGE);
                if guards.protected.contains(block) {
                    // Written through the runtime, still read-only.
                    guards.clean.insert(block);
                    // A view of its bytes mapped since ([`views_mapped`]) is
                    // guarded now (none changes if all are read-only already).
                    protect_aliases(guards, block, block + 1);
                } else if !guards.hot.is_empty() && still_hot(guards, block) {
                    // Resting unguarded ([`hot`]): reported written above, not
                    // made read-only.
                } else {
                    run.get_or_insert(block);
                    continue;
                }
            }
            if let Some(origin) = run.take() {
                protect(guards, origin, block);
            }
        }
        if let Some(origin) = run.take() {
            protect(guards, origin, d_end);
        }
    }
    stored
}

/// Whether `block` rests unguarded ([`hot`]) now; a rest that ended is
/// forgotten.
fn still_hot(guards: &mut Guards, block: usize) -> bool {
    match guards.hot.get(&block) {
        Some(&until) if std::time::Instant::now() < until => true,
        Some(_) => {
            guards.hot.remove(&block);
            false
        }
        None => false,
    }
}

/// A title write fault opened `block` ([`install`]'s handler): if it was
/// guarded less than [`hot`]'s time ago, it rests unguarded that long.
fn faulted(guards: &mut Guards, block: usize) {
    let Some(keep) = hot() else { return };
    if let Some(location) = guards.guarded_at.remove(&block) {
        let current_time = std::time::Instant::now();
        if current_time.duration_since(location) < keep {
            guards.hot.insert(block, current_time + keep);
        }
    }
}

/// Whether `[start, end)` is view memory. The title's views lie in
/// placeholders, mapped and unmapped block by block as it streams, so a
/// range can begin in a block that is not mapped right now: the first
/// pages of the range that are there decide. A range with nothing there
/// counts as a view (its blocks are noted absent, and looked at again when
/// the runtime maps them).
///
/// Looking at the first address only took such a range for "not a view":
/// its copy was marked not watched for good and copied whole at every
/// refresh, around its unmapped pages (one run: 300 such ranges, 570 MB
/// copied a frame for them, 255 copies a frame reading around holes).
fn is_view(begin: usize, finish: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    let mut location = begin;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let timed_result = vmcalls::timed(
            || unsafe {
                VirtualQuery(
                    location as *const _,
                    &mut information,
                    size_of_val(&information),
                )
            },
            |_| Vm::Query,
        );
        if timed_result == 0 {
            return false;
        }
        if information.Type == MEM_MAPPED {
            return true;
        }
        // Committed memory that is no view (the title's heaps, ours).
        if information.State == MEM_COMMIT {
            return false;
        }
        // A hole (a placeholder, or free): on to what follows it.
        let following = (information.BaseAddress as usize).saturating_add(information.RegionSize);
        if following <= location || following >= finish {
            return true;
        }
        location = following;
    }
}

/// Makes blocks `[from, to)` read-only and notes them guarded and clean;
/// block by block if they span views, leaving out any that fail, and
/// noting those not committed (unmapped) absent.
fn protect(guards: &mut Guards, origin: usize, destination: usize) {
    let _zone = velo_tracy::zone!("guards: protect blocks");
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, VirtualProtect};
    let set = |origin: usize, destination: usize| {
        let mut previous = 0;
        // SAFETY: title view memory; only its protection changes.
        vmcalls::timed(
            || unsafe {
                VirtualProtect(
                    (origin * BLOCK) as *const _,
                    (destination - origin) * BLOCK,
                    PAGE_READONLY,
                    &mut previous,
                )
            },
            |_| Vm::Protect,
        ) != 0
    };
    let current_time = hot().map(|_| std::time::Instant::now());
    let note = |guards: &mut Guards, origin: usize, destination: usize| {
        guards.protected.insert_range(origin, destination);
        guards.clean.insert_range(origin, destination);
        if let Some(current_time) = current_time {
            guards
                .guarded_at
                .extend((origin..destination).map(|index| (index, current_time)));
        }
    };
    if set(origin, destination) {
        note(guards, origin, destination);
    } else {
        for block in origin..destination {
            if set(block, block + 1) {
                note(guards, block, block + 1);
            } else if block < uncommitted_end(block) {
                guards.absent.insert(block);
            }
        }
    }
    protect_aliases(guards, origin, destination);
}

/// The runtime mapped a view at `[at, at + len)` of bytes that other views
/// show (`crate::titleviews::title_memory_view`): it is read-write, so a guarded
/// block at another address of the same bytes can be written through it
/// unseen. Such blocks are noted written (no protection changes: they stay
/// read-only, and their next check reports them and guards the new view).
pub(crate) fn views_mapped(location: usize, length: usize) {
    if length == 0 {
        return;
    }
    let mut guards_result = guards();
    if guards_result.protected.is_empty() {
        return;
    }
    let this_guards_result = &mut *guards_result;
    titleviews::aliases_of_range(location, length, MANY_VIEWS, |a| {
        let block = a / BLOCK;
        if this_guards_result.protected.contains(block) && this_guards_result.clean.remove(block) {
            ALIASES[1].fetch_add(1, Ordering::Relaxed);
        }
    });
}

/// Whether every block of `[at, at + len)` is one we made read-only
/// ourselves ([`protect`]: a `VirtualProtect` to `PAGE_READONLY` that
/// succeeded, so all its pages were committed, and no guard page or other
/// protection of the title's is left on them) and that has not been
/// remapped since: [`title_memory_remapped`] takes a block off before the
/// runtime changes its mapping, under a [`title_memory_remapping`] that a
/// caller holding [`title_memory_reading_now`] over the range excludes.
/// Opening a block ([`open_into`]) takes it off before making it
/// read-write. So while the caller holds that reading, the bytes can be
/// read in place with no fault and no side effect (`crate::safecopy`).
///
/// What it assumes, as the guards do: the title changes the protection of
/// view memory only through the runtime (no protection call of the title's
/// on a guarded block: one would already break the guards).
///
/// Not if the guards' lock is held (by this thread, or another): the
/// caller reads through the kernel.
///
/// 0 if it is; else why not: 1 the guards'
/// lock is held, 2 some block is view memory the guards know but not
/// read-only by us now (open for writing, absent, an alias), 3 some block
/// is memory the guards do not keep (write-watched heaps, windows outside
/// title memory, anything else).
pub(crate) fn read_only_why(location: usize, length: usize) -> u8 {
    if length == 0 {
        return 3;
    }
    let (first, latest) = (
        location / BLOCK,
        location.saturating_add(length).div_ceil(BLOCK),
    );
    let g = match GUARDS.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return 1,
    };
    if first_missing(&g.protected, first, latest) == latest {
        return 0;
    }
    let known = |number: usize| {
        g.protected.contains(number)
            || g.absent.contains(number)
            || g.views.contains(number)
            || g.alias.contains_key(&number)
            || g.alias_of.contains_key(&number)
    };
    if (first..latest).all(known) { 2 } else { 3 }
}

/// Sets one block's protection; true if it was set.
fn set_block(block: usize, protection: u32) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut previous = 0;
    // SAFETY: title view memory; only its protection changes.
    vmcalls::timed(
        || unsafe {
            VirtualProtect(
                (block * BLOCK) as *const _,
                BLOCK,
                protection,
                &mut previous,
            )
        },
        |_| Vm::Protect,
    ) != 0
}

/// Makes the other addresses of the guarded blocks among `[from, to)`
/// read-only too (see [`Guards::alias`]), so that a write through any of
/// them faults and marks the block written.
fn protect_aliases(guards: &mut Guards, origin: usize, destination: usize) {
    use windows_sys::Win32::System::Memory::PAGE_READONLY;
    for block in origin..destination {
        if !guards.protected.contains(block) {
            continue;
        }
        let aliases = titleviews::aliases_of_block(block * BLOCK);
        if aliases.len() >= MANY_VIEWS {
            ALIASES[2].fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if !aliases.is_empty() && !guards.alias_of.contains_key(&block) {
            ALIASES[0].fetch_add(1, Ordering::Relaxed);
        }
        for alias in aliases {
            let a = alias / BLOCK;
            // Read-only already: guarded itself, or an alias of another.
            let read_only = guards.protected.contains(a) || guards.alias.contains_key(&a);
            if !read_only && !set_block(a, PAGE_READONLY) {
                continue;
            }
            guards.alias.entry(a).or_default().insert(block);
            guards.alias_of.entry(block).or_default().insert(a);
        }
    }
}

/// Forgets the alias links of guarded block `block`, giving write access
/// back to aliases that guard nothing else (and are not guarded blocks).
/// The number of aliases whose protection changed.
fn release_aliases(guards: &mut Guards, block: usize) -> usize {
    use windows_sys::Win32::System::Memory::PAGE_READWRITE;
    let mut opened = 0;
    for item in guards.alias_of.remove(&block).unwrap_or_default() {
        let Some(displayed) = guards.alias.get_mut(&item) else {
            continue;
        };
        displayed.remove(&block);
        if displayed.is_empty() {
            guards.alias.remove(&item);
            if !guards.protected.contains(item) {
                opened += usize::from(set_block(item, PAGE_READWRITE));
            }
        }
    }
    opened
}

/// The end (exclusive) of the whole uncommitted blocks starting at `block`.
fn uncommitted_end(block: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let timed_result = vmcalls::timed(
        || unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) },
        |_| Vm::Query,
    );
    if timed_result != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

/// Gives write access back to the guarded blocks of `[start, end)` and
/// notes them written; true if any was guarded.
fn open(guards: &mut Guards, begin: usize, finish: usize) -> bool {
    if begin >= finish || (guards.protected.is_empty() && guards.alias.is_empty()) {
        return false;
    }
    let (first, latest) = (begin / BLOCK, finish.div_ceil(BLOCK));
    // Zero-allocation fast path for single-block writes (every VEH fault in
    // `on_write` and single-piece `writing`/`our_write`) when no aliases exist.
    if first + 1 == latest && guards.alias.is_empty() {
        if guards.protected.remove(first) {
            guards.clean.remove(first);
            set_block(first, Win32::System::Memory::PAGE_READWRITE);
            return true;
        }
        return false;
    }
    let mut to_open = Vec::new();
    let opened = open_into(guards, begin, finish, &mut to_open);
    open_blocks(to_open);
    opened
}

/// Before our writes into title memory at `ranges` (address, length), all
/// their guarded blocks are given write access back together, one
/// protection change per run of adjoining blocks across all of them; the
/// `writing` of each that follows then finds nothing to open.
///
/// What shaders wrote goes back by 64 KiB piece (927 pieces a frame in
/// one run); opened piece by piece, each protection change waited for the lock
/// over the process's memory map that the title's changes of mapping hold
/// under Wine (`crate::vmcalls`). What it costs: a piece opened ahead whose
/// bytes turn out to need no write counts as written at its copy's next
/// refresh, which then copies it once more.
pub(crate) fn opening(ranges: impl Iterator<Item = (usize, usize)>) {
    // What shaders wrote goes back there: not final any longer
    // (`crate::finals`).
    let ranges: Vec<(usize, usize)> = ranges.collect();
    for &(location, length) in &ranges {
        finals::written(location, length, true);
    }
    let ranges = ranges.into_iter();
    // The byte ranges whose guarded blocks are opened.
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (location, length) in ranges {
        spans.push((location, location.saturating_add(length)));
    }
    let mut guards_result = guards();
    // Every opening under one hold (a block taken off the guards here is
    // read-only until `open_blocks` below, and a write to it meanwhile must
    // find the lock held).
    let mut to_open = Vec::new();
    for (left, right) in spans {
        open_into(&mut guards_result, left, right, &mut to_open);
    }
    open_blocks(to_open);
}

/// [`open`]'s notes; the blocks to give write access back to are put in
/// `to_open` if `later`, else opened here one by one.
fn open_into(guards: &mut Guards, begin: usize, finish: usize, to_open: &mut Vec<usize>) -> bool {
    if begin >= finish || (guards.protected.is_empty() && guards.alias.is_empty()) {
        return false;
    }
    let (first, latest) = (begin / BLOCK, finish.div_ceil(BLOCK));
    // Single-block fast path (e.g. 64 KiB pieces in `opening`) when `first` is
    // not itself an alias: avoids allocating `blocks` and `shown` `Vec`s.
    if first + 1 == latest && (guards.alias.is_empty() || !guards.alias.contains_key(&first)) {
        if guards.protected.remove(first) {
            guards.clean.remove(first);
            to_open.push(first);
            let _ = release_aliases(guards, first);
            return true;
        }
        return false;
    }
    let span = first..latest;
    let mut blocks = Vec::new();
    guards
        .protected
        .for_each_in_range(first, latest, |b| blocks.push(b));
    // Aliases in the range: the guarded blocks whose bytes they show are
    // written as well.
    let displayed: Vec<usize> = if guards.alias.is_empty() {
        Vec::new()
    } else {
        guards
            .alias
            .range(span)
            .flat_map(|(_, s)| s.iter().copied())
            .collect()
    };
    let mut opened = false;
    for block in blocks.into_iter().chain(displayed) {
        if guards.protected.remove(block) {
            guards.clean.remove(block);
            // A block we made read-only.
            to_open.push(block);
            opened = true;
        }
        // Written: its aliases need no guard until it is guarded again.
        // Leaving them guarded for a write of ours at the block's own
        // address made the relay's protection changes fewer (one run: about
        // 7,000 a frame to 2,000-2,900) but their time did not fall: the
        // calls it saved were the cheap ones.
        opened |= release_aliases(guards, block) > 0;
    }
    opened
}

/// Gives write access back to `to_open` (blocks [`open_into`] took off the
/// guards), one protection change per run of adjoining blocks.
fn open_blocks(mut to_open: Vec<usize>) {
    let _zone = velo_tracy::zone!("guards: open blocks");
    use windows_sys::Win32::System::Memory::PAGE_READWRITE;
    if !to_open.is_empty() {
        to_open.sort_unstable();
        to_open.dedup();
        let mut i = 0;
        while i < to_open.len() {
            let mut k = i + 1;
            while k < to_open.len() && to_open[k] == to_open[k - 1] + 1 {
                k += 1;
            }
            // One call for the run; block by block if it spans views and
            // fails (as `protect` does when it guards).
            if !set_blocks(to_open[i], to_open[k - 1] + 1, PAGE_READWRITE) {
                for &block in &to_open[i..k] {
                    set_block(block, PAGE_READWRITE);
                }
            }
            i = k;
        }
    }
}

/// Sets blocks `[from, to)`'s protection in one call; true if it was set.
fn set_blocks(origin: usize, destination: usize, protection: u32) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut previous = 0;
    // SAFETY: title view memory; only its protection changes.
    vmcalls::timed(
        || unsafe {
            VirtualProtect(
                (origin * BLOCK) as *const _,
                (destination - origin) * BLOCK,
                protection,
                &mut previous,
            )
        },
        |_| Vm::Protect,
    ) != 0
}

/// Before our own write into title memory `[at, at + len)` through the
/// kernel (which does not fault into our handler): opens its guarded blocks
/// ([`write_begins`]). The consumers are told ([`write_told`]) when what it
/// returns is dropped, so it is held until the bytes are in, whole or in
/// part.
#[must_use]
pub(crate) fn writing(location: usize, length: usize) -> Writing {
    write_begins(location, length);
    Writing(location, length)
}

/// Our write into title memory that [`writing`] opened: dropped once the
/// bytes are in.
pub(crate) struct Writing(usize, usize);

impl Drop for Writing {
    fn drop(&mut self) {
        write_told(self.0, self.1, false);
    }
}

/// What has to come before a write of ours into title memory `[at, at +
/// len)`: what is final there stops being so, and its guarded blocks are
/// opened. It tells no consumer of the bytes: [`write_told`] does, once they are
/// in.
fn write_begins(location: usize, length: usize) {
    // Not final any longer (`crate::finals`): the guards see this write.
    finals::written(location, length, false);
    // The length is the title's (`fread`'s size times count, saturated).
    let finish = location.saturating_add(length);
    let mut guards_result = guards();
    open(&mut guards_result, location, finish);
    #[cfg(feature = "diagnostics")]
    unobserve(location, finish);
}

/// A write of ours into title memory `[at, at + len)` is done (after
/// [`write_begins`]): the consumers that take the bytes at their own pace
/// are told. Each reads title memory when it acts, so told before the bytes
/// are in, one that acts meanwhile takes them half written and nothing
/// tells it again.
fn write_told(location: usize, length: usize, background: bool) {
    // Textures of the title's events (`crate::texevents`) there: counted, and
    // uploaded again.
    texevents::ours(location, length, background);
}

/// [`writing`] and then our own write `write` into title memory `[at, at +
/// len)` (`crate::host::write_mapped` of what shaders wrote), with the
/// guards' lock held from the opening until the bytes are in. `write` may
/// store only runs of the range (`crate::shadow`'s merge of what the card
/// changed): the range is what is told and opened, once.
///
/// Between the two another thread's guarding ([`guard`]: a refresh, the
/// submission's asking) could find the blocks just opened, report them
/// written, and make them read-only again, before our bytes went in.
/// Under Wine the write (a read of our own process into the title page,
/// which checks the page is writable first) then failed, piece by piece,
/// and what the shaders wrote never reached title memory; on Windows the
/// kernel's write goes through a read-only page and no guard sees it, so
/// the copies that took the block before it keep the old bytes. Either
/// way for good: the block stays clean.
pub(crate) fn our_write<R>(location: usize, length: usize, write: impl FnOnce() -> R) -> R {
    // What shaders wrote, put back: not final any longer
    // (`crate::finals`; a title copy done here was told so already).
    finals::written(location, length, true);
    // Buffer objects of `crate::bufobj`'s class there leave it.
    bufobj::layer_writes(location, length);
    // Textures of the title's events (`crate::texevents`) there: what the
    // card wrote through a view of the memory is in title memory only now,
    // so they are counted and uploaded again, as for [`writing`].
    texevents::ours(location, length, false);
    let finish = location.saturating_add(length);
    // Committed title heaps (`XMemVirtualAlloc`) are never protected by `watch`
    // read-only guards (they use OS `MEM_WRITE_WATCH` instead). Skip acquiring
    // the global `GUARDS` lock when writing into committed heaps (unless
    // diagnostics `writers::observing()` is active).
    #[cfg(feature = "diagnostics")]
    let skip_guards =
        crate::regions::in_committed_heap(location, length) && !crate::writers::observing();
    #[cfg(not(feature = "diagnostics"))]
    let skip_guards = crate::regions::in_committed_heap(location, length);
    let r = if skip_guards {
        write()
    } else {
        let mut guards_result = guards();
        open(&mut guards_result, location, finish);
        #[cfg(feature = "diagnostics")]
        unobserve(location, finish);
        let write_result = write();
        drop(guards_result);
        write_result
    };
    // In the heap fed in the card's memory: the bytes go up to it too.
    heapfeed::layer_wrote(location, length);
    r
}

/// Before the runtime writes title memory `[at, at + len)` (a file read into
/// it, a storage read and its decode into the destination): the guarded
/// blocks are opened and nothing is told yet. [`kernel_wrote`] follows when
/// the bytes are in.
pub fn kernel_write_begins(location: usize, length: usize) {
    write_begins(location, length);
}

/// After [`kernel_write_begins`]: the runtime's write into title memory
/// `[at, at + len)` is done, whole or in part.
pub fn kernel_wrote(location: usize, length: usize) {
    write_told(location, length, false);
}

/// Like kernel_wrote, specifically for a completed DirectStorage fill
/// (including a partial write on failure). Other notifications may arrive
/// before completion, for example an overlapped ReadFile.
pub fn storage_wrote(location: usize, length: usize) {
    static ON: OnceLock<bool> = OnceLock::new();
    let background = perf_flags::env_bool(
        &ON,
        "VELO_TEXEVENTS_OURS_ASYNC",
        "prepare storage texture writes",
    );
    write_told(location, length, background);
}

// Reads of title memory in place and changes of its mapping keep apart
// where their bytes meet.
//
// The runtime does not change a mapping in one step. To unmap one page of
// a view it unmaps the whole view and maps what stays again
// (`xmem.rs` `unmap`), and a view it maps is a reservation until the next
// call commits it (`map`, then `commit`). For that moment pages the title
// never gave up are "reserved, never committed", and a thread reading
// them in place takes an access violation: two runs, in a read of
// a texture's memory that had asked whether it was all mapped and been
// told yes. Asking cannot help; not changing the mapping while such a read
// is under way does.
//
// Only where their bytes meet, not whatever memory each touches: with one
// lock over all of title memory each read in place waited for every
// change of mapping anywhere, and each change for the read under way.
// While the world streams in the title changes mappings 650-1,100 times a
// frame, many a page at a time (`XMemMapPhysicalPagesScatter` maps each
// page on its own). With the one lock the refreshes waited 203 ms of an 801
// ms frame for title memory to hold still; holding only the bytes touched,
// 0 ms of a 486 ms frame (medians, a pair of runs).

/// Reads of title memory in place under way, and changes of its mapping,
/// by the bytes they touch.
struct Spans {
    /// To tell them apart.
    next: u64,
    /// Reads under way: number, start and end.
    reads: Vec<(u64, usize, usize)>,
    /// Changes: number, start, end, and whether under way (else waiting for
    /// the reads over its bytes to end; no read begins over them meanwhile,
    /// so that one read after another cannot keep a change waiting).
    changes: Vec<(u64, usize, usize, bool)>,
    /// Threads waiting on [`SPANS_LEFT`].
    waiting: usize,
}

static SPANS: Mutex<Spans> = Mutex::new(Spans {
    next: 0,
    reads: Vec::new(),
    changes: Vec::new(),
    waiting: 0,
});

/// Told when a read or a change ends while a thread waits.
static SPANS_LEFT: Condvar = Condvar::new();

fn spans() -> MutexGuard<'static, Spans> {
    SPANS.lock().unwrap_or_else(|error| error.into_inner())
}

/// Waits until a read or a change ends (`what`: a read waiting, or a
/// change, at `at`, for [`crate::stall`]).
fn spans_wait(
    mut spans: MutexGuard<'static, Spans>,
    subject: Doing,
    location: usize,
) -> MutexGuard<'static, Spans> {
    let _noted = stall::doing(subject, location as u64);
    spans.waiting += 1;
    let mut wait_result = SPANS_LEFT
        .wait(spans)
        .unwrap_or_else(|error| error.into_inner());
    wait_result.waiting -= 1;
    wait_result
}

/// Whether `[a, b)` and `[c, d)` share a byte.
fn meet(number: usize, this_number: usize, inner_number: usize, d: usize) -> bool {
    number < d && inner_number < this_number
}

impl Spans {
    fn read(&mut self, location: usize, finish: usize) -> Span {
        self.next += 1;
        self.reads.push((self.next, location, finish));
        Span(self.next, false)
    }
}

/// Cache-line-isolated count of active or pending remaps in [`SPANS`].
/// Readers check this after publishing their private [`ReaderSlot`], avoiding
/// the global [`SPANS`] mutex whenever no remap is in flight.
#[repr(align(64))]
struct ActiveChanges(AtomicU32);

static ACTIVE_CHANGES: ActiveChanges = ActiveChanges(AtomicU32::new(0));

/// Maximum concurrent threads using the lock-free reader fast path; any excess
/// threads fall back cleanly to the [`SPANS`] mutex.
const READER_SLOTS: usize = 64;

/// Cache-line-isolated per-thread slot for lock-free in-place read tracking.
#[repr(align(64))]
struct ReaderSlot {
    /// Non-zero while the owning thread holds a fast-path [`Reading`] guard.
    active: AtomicU32,
    /// True while owned by a live thread's TLS lease; recycled on thread exit.
    claimed: AtomicBool,
}

static READER_SLOTS_TABLE: [ReaderSlot; READER_SLOTS] = [const {
    ReaderSlot {
        active: AtomicU32::new(0),
        claimed: AtomicBool::new(false),
    }
}; READER_SLOTS];

struct ReaderSlotLease(Option<usize>);

impl Drop for ReaderSlotLease {
    fn drop(&mut self) {
        if let Some(index) = self.0 {
            READER_SLOTS_TABLE[index]
                .claimed
                .store(false, Ordering::Release);
        }
    }
}

thread_local! {
    static READER_LEASE: ReaderSlotLease = {
        use std::sync::atomic::Ordering::{AcqRel, Relaxed};
        let mut found = None;
        for (i, slot) in READER_SLOTS_TABLE.iter().enumerate() {
            if slot.claimed.compare_exchange(false, true, AcqRel, Relaxed).is_ok() {
                found = Some(i);
                break;
            }
        }
        ReaderSlotLease(found)
    };
}

/// Tries to acquire a lock-free fast-path [`Reading`] guard using this thread's
/// cache-padded [`ReaderSlot`] and a Dekker `SeqCst` handshake with
/// [`ACTIVE_CHANGES`]. Returns `None` if a remap is active, this thread is
/// already inside a fast-path read (reentrant), or all slots are claimed.
#[inline]
fn try_fast_read() -> Option<Reading> {
    use std::sync::atomic::Ordering::{Relaxed, SeqCst};
    let index = READER_LEASE.try_with(|lease| lease.0).ok().flatten()?;
    let slot = &READER_SLOTS_TABLE[index];
    if slot.active.load(Relaxed) != 0 {
        return None;
    }
    slot.active.store(1, SeqCst);
    if ACTIVE_CHANGES.0.load(SeqCst) == 0 {
        return Some(Reading {
            inner: ReadingInner::Fast(index),
            _not_send: PhantomData,
        });
    }
    // A remap is in flight: release our fast-path claim and wake any remapper
    // waiting on READER_SLOTS_TABLE before falling back to exact range checks
    // under SPANS.
    release_fast_slot(index);
    None
}

#[inline]
fn release_fast_slot(index: usize) {
    use std::sync::atomic::Ordering::SeqCst;
    READER_SLOTS_TABLE[index].active.store(0, SeqCst);
    if ACTIVE_CHANGES.0.load(SeqCst) != 0 {
        let spans_result = spans();
        if spans_result.waiting > 0 {
            SPANS_LEFT.notify_all();
        }
    }
}

/// A read's or a change's place in [`SPANS`] (its number, and whether a
/// change), given up when dropped.
struct Span(u64, bool);

impl Drop for Span {
    fn drop(&mut self) {
        let mut spans_result = spans();
        if self.1 {
            spans_result.changes.retain(|change| change.0 != self.0);
            ACTIVE_CHANGES.0.fetch_sub(1, Ordering::SeqCst);
        } else if let Some(i) = spans_result.reads.iter().position(|read| read.0 == self.0) {
            spans_result.reads.swap_remove(i);
        }
        if spans_result.waiting > 0 {
            SPANS_LEFT.notify_all();
        }
    }
}

/// Since the last frame-rate line: changes of title memory's mapping, the
/// microseconds they waited for reads in place, and those they were under
/// way.
pub(crate) static REMAPS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Since the last frame-rate line: views of title memory mapped and the
/// pages they show, views taken away and their pages, of those the views
/// taken away for a part of them only (the rest mapped again) and the
/// pages mapped again; then the faults of title threads in such a view's
/// gap, waited out and run again, and those that found the change ended
/// and the address mapped again ([`install_gap`]); then the views that
/// ended where the next page was of another section, where it was not at
/// the next place of the same section, and the pages mapped one by one
/// for lying over placeholders that could not be joined; then the views
/// taken away to be mapped again as part of a longer one.
pub(crate) static VIEW_CALLS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
/// The lowest and the end of the highest address a change of mapping ever
/// held: a fault outside is not a gap's.
static CHANGED: [std::sync::atomic::AtomicUsize; 2] = [
    std::sync::atomic::AtomicUsize::new(usize::MAX),
    std::sync::atomic::AtomicUsize::new(0),
];

/// Why a view of title memory ended short of the pages asked for
/// ([`title_memory_view_short`]).
#[derive(Clone, Copy)]
pub enum ViewShort {
    /// The next page is of another section (another allocation).
    Section,
    /// The next page is of the same section, not at the next place.
    Place,
    /// The pages lie over placeholders that could not be joined: mapped
    /// one by one.
    Placeholders,
    /// Not short: a neighbouring view was taken away and mapped again as
    /// part of this one.
    Joined,
}

/// A view of title memory ended short `n` times (or pages) for `why`.
pub fn title_memory_view_short(reason: ViewShort, number: usize) {
    let i = match reason {
        ViewShort::Section => 8,
        ViewShort::Place => 9,
        ViewShort::Placeholders => 10,
        ViewShort::Joined => 11,
    };
    VIEW_CALLS[i].fetch_add(number as u64, Ordering::Relaxed);
}
/// The runtime's views of title memory alive now.
pub(crate) static VIEWS_ALIVE: AtomicU64 = AtomicU64::new(0);

/// The runtime mapped (`map`) or took away a view of `pages` pages of
/// title memory, and `alive` views are mapped now.
pub fn title_memory_view_call(mapping: bool, pages: usize, alive: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let i = if mapping { 0 } else { 2 };
    VIEW_CALLS[i].fetch_add(1, Relaxed);
    VIEW_CALLS[i + 1].fetch_add(pages as u64, Relaxed);
    VIEWS_ALIVE.store(alive as u64, Relaxed);
}

/// The runtime took a view away for a part of it only and maps `again`
/// pages of it again where they were.
pub fn title_memory_view_cut(again: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    VIEW_CALLS[4].fetch_add(1, Relaxed);
    VIEW_CALLS[5].fetch_add(again as u64, Relaxed);
}

thread_local! {
    /// The changes of mapping this thread has under way or waits to make.
    static CHANGING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Windows cannot cut a mapped view: to change one page of a view of
/// several, the runtime takes the whole view away and maps the rest again
/// where it was, and for that moment the rest is not mapped either. On
/// the console those pages never stop being mapped. A thread that touches
/// one of them in the gap faults; this handler waits until the change over
/// the address has ended and has the instruction run again. The change may
/// have ended before the handler looks (the fault takes its time to get
/// here; one run died of a read whose page was mapped again by then):
/// an address inside what changes ever held that can be read, or written,
/// now is run again too. Anything else is not ours and goes on to the
/// next handler.
fn install_gap() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_gap(exception_pointers: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*exception_pointers).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `ContextRecord` is valid for the faulting thread.
        if crate::safecopy::is_in_place_rip(unsafe { (*(*exception_pointers).ContextRecord).Rip }) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // (The thread that makes a change touches none of its bytes.)
        if CHANGING.get() != 0 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        use std::sync::atomic::Ordering::Relaxed;
        let (subject, location) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        const READ: usize = 0;
        const WRITE: usize = 1;
        if (subject != READ && subject != WRITE)
            || location < CHANGED[0].load(Relaxed)
            || location >= CHANGED[1].load(Relaxed)
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let retained = |this_spans: &Spans| {
            this_spans
                .changes
                .iter()
                .any(|change| change.1 <= location && location < change.2)
        };
        let mut spans_result = spans();
        if retained(&spans_result) {
            while retained(&spans_result) {
                spans_result = spans_wait(spans_result, Doing::Handler, location);
            }
            drop(spans_result);
            VIEW_CALLS[6].fetch_add(1, Relaxed);
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // Looked at under the spans' lock: no change begins meanwhile.
        let again = accessible(location, subject == WRITE);
        drop(spans_result);
        if again {
            VIEW_CALLS[7].fetch_add(1, Relaxed);
            EXCEPTION_CONTINUE_EXECUTION
        } else {
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: Once = Once::new();
    // SAFETY: the handler only reads the spans and waits on them.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_gap));
    });
}

/// What the runtime holds while it changes what title memory shows
/// ([`title_memory_remapping`]).
pub struct Remapping {
    _held: Span,
    since: std::time::Instant,
}

impl Drop for Remapping {
    fn drop(&mut self) {
        REMAPS[2].fetch_add(self.since.elapsed().as_micros() as u64, Ordering::Relaxed);
        CHANGING.set(CHANGING.get().saturating_sub(1));
    }
}

/// The runtime is about to map, unmap or move physical pages of title
/// memory `[at, at + len)`: until what it returns is dropped, no read of
/// those bytes in place is under way and none begins
/// ([`title_memory_reading`]). Taken around the whole change, the unmapping
/// and the mapping again, over all the bytes whose mapping it changes.
///
/// The caller (`velo_hle` `XMemMapPhysicalPages`) holds its mapping table
/// across this wait, so one change waiting for a reader holds up every
/// other mapping call; the time spent here shows as "ms of them waiting for
/// reads in place" in the mapping line of the frame report. The comment at
/// the call has the steps that lift it.
pub fn title_memory_remapping(location: usize, length: usize) -> Remapping {
    use std::sync::atomic::Ordering::Relaxed;
    install_gap();
    CHANGED[0].fetch_min(location, Relaxed);
    CHANGED[1].fetch_max(location.saturating_add(length), Relaxed);
    CHANGING.set(CHANGING.get() + 1);
    let started = std::time::Instant::now();
    let retained = {
        let finish = location.saturating_add(length);
        let mut spans_result = spans();
        spans_result.next += 1;
        let identifier = spans_result.next;
        spans_result
            .changes
            .push((identifier, location, finish, false));
        ACTIVE_CHANGES.0.fetch_add(1, Ordering::SeqCst);
        while spans_result
            .reads
            .iter()
            .any(|read| meet(read.1, read.2, location, finish))
            || spans_result
                .changes
                .iter()
                .any(|change| change.3 && meet(change.1, change.2, location, finish))
            || READER_SLOTS_TABLE
                .iter()
                .any(|reader_slots_table| reader_slots_table.active.load(Ordering::SeqCst) != 0)
        {
            spans_result = spans_wait(spans_result, Doing::ChangeWait, location);
        }
        if let Some(this_changes) = spans_result
            .changes
            .iter_mut()
            .find(|change| change.0 == identifier)
        {
            this_changes.3 = true;
        }
        Span(identifier, true)
    };
    REMAPS[0].fetch_add(1, Relaxed);
    REMAPS[1].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
    Remapping {
        _held: retained,
        since: std::time::Instant::now(),
    }
}

enum ReadingInner {
    Fast(usize),
    Slow(#[allow(dead_code)] Span),
}

impl Drop for ReadingInner {
    fn drop(&mut self) {
        if let ReadingInner::Fast(index) = *self {
            release_fast_slot(index);
        }
    }
}

/// What a read of title memory in place holds ([`title_memory_reading`]).
/// Bound to the acquiring thread (`!Send` / `!Sync`) so its fast-path slot
/// lease cannot outlive the thread.
pub struct Reading {
    #[allow(dead_code)]
    inner: ReadingInner,
    _not_send: PhantomData<*const ()>,
}

/// For reading title memory `[at, at + len)` in place: until what it
/// returns is dropped, the runtime changes no mapping of those bytes, so
/// memory found mapped stays mapped. Not to be taken twice by one thread,
/// nor held across anything that maps title memory.
///
/// Always uses exact-range `SPANS` tracking (never a global fast-path
/// `ReaderSlot`) because callers such as `velo-hle` `files.rs` hold this guard
/// across blocking kernel `ReadFile` disk I/O; holding a global `ReaderSlot`
/// across disk I/O would stall all unrelated `XMemMapPhysicalPages` remaps.
pub fn title_memory_reading(location: usize, length: usize) -> Reading {
    let finish = location.saturating_add(length);
    let mut spans_result = spans();
    while spans_result
        .changes
        .iter()
        .any(|change| meet(change.1, change.2, location, finish))
    {
        spans_result = spans_wait(spans_result, Doing::ReadingWait, location);
    }
    Reading {
        inner: ReadingInner::Slow(spans_result.read(location, finish)),
        _not_send: PhantomData,
    }
}

/// [`title_memory_reading`] if it can be had at once: `None` while the
/// runtime changes a mapping of those bytes (or waits to), for a caller
/// that has another way to read and would rather not wait.
pub fn title_memory_reading_now(location: usize, length: usize) -> Option<Reading> {
    if let Some(fast) = try_fast_read() {
        return Some(fast);
    }
    let finish = location.saturating_add(length);
    let mut spans_result = spans();
    if spans_result
        .changes
        .iter()
        .any(|change| meet(change.1, change.2, location, finish))
    {
        return None;
    }
    Some(Reading {
        inner: ReadingInner::Slow(spans_result.read(location, finish)),
        _not_send: PhantomData,
    })
}

/// The runtime mapped or unmapped title memory `[at, at + len)`: what it
/// shows is new and read-write, so it is no longer guarded (nor known
/// unmapped).
pub fn title_memory_remapped(location: usize, length: usize) {
    finals::remapped(location, length);
    #[cfg(feature = "diagnostics")]
    let _counted = vmcalls::remapped(length);
    unguarded(location, length);
}

/// The runtime takes the view over title memory `[at, at + len)` away and
/// maps the same pages again at the same addresses, as a part of another
/// view (Windows cannot cut a mapped view or make one longer: to change a
/// page beside these the runtime takes their view away whole). What the
/// bytes show does not change, for the title or for the card: no placed
/// texture arrives or goes. Only the protection is the new view's, read-write: the
/// guards there are given up, and the views the runtime told us of are
/// forgotten until it tells them again. Called before the view goes.
pub fn title_memory_view_again(location: usize, length: usize) {
    unguarded(location, length);
}

/// [`title_memory_remapped`] and [`title_memory_view_again`]: the views
/// told of `[at, at + len)` are forgotten and its guards given up.
fn unguarded(location: usize, length: usize) {
    // The views the runtime told us of there are no longer what it shows.
    titleviews::views_gone(location, length);
    if length == 0 {
        return;
    }
    let (first, latest) = (
        location / BLOCK,
        location.saturating_add(length).div_ceil(BLOCK),
    );
    let span = first..latest;
    // Other bytes now, with their own protection.
    #[cfg(feature = "diagnostics")]
    if crate::writers::observing() {
        OBSERVED
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|block, _| !span.contains(block));
    }
    let mut guards_result = guards();
    // Single-block fast path (common for `XMemMapPhysicalPagesScatter`
    // single-page remaps): zero `Vec` allocations under `GUARDS`.
    if first + 1 == latest {
        guards_result.absent.remove(first);
        guards_result.views.remove(first);
        if !guards_result.hot.is_empty() {
            guards_result.hot.remove(&first);
        }
        if !guards_result.guarded_at.is_empty() {
            guards_result.guarded_at.remove(&first);
        }
        if guards_result.protected.remove(first) {
            guards_result.clean.remove(first);
            let _opened = release_aliases(&mut guards_result, first);
            #[cfg(feature = "diagnostics")]
            vmcalls::aliases_released(_opened);
        }
        if !guards_result.alias.is_empty()
            && let Some(displayed) = guards_result.alias.remove(&first)
        {
            for block in displayed {
                if let Some(set) = guards_result.alias_of.get_mut(&block) {
                    set.remove(&first);
                    if set.is_empty() {
                        guards_result.alias_of.remove(&block);
                    }
                }
            }
        }
        return;
    }
    guards_result.absent.remove_range(first, latest);
    guards_result.views.remove_range(first, latest);
    if !guards_result.hot.is_empty() || !guards_result.guarded_at.is_empty() {
        let missing: Vec<usize> = guards_result
            .hot
            .range(span.clone())
            .map(|(&second, _)| second)
            .collect();
        for block in missing {
            guards_result.hot.remove(&block);
        }
        let missing: Vec<usize> = guards_result
            .guarded_at
            .range(span.clone())
            .map(|(&second, _)| second)
            .collect();
        for block in missing {
            guards_result.guarded_at.remove(&block);
        }
    }
    if !guards_result.protected.is_empty() {
        if guards_result.alias_of.is_empty() {
            guards_result.protected.remove_range(first, latest);
            guards_result.clean.remove_range(first, latest);
        } else {
            let mut blocks = Vec::new();
            guards_result
                .protected
                .for_each_in_range(first, latest, |second| blocks.push(second));
            guards_result.protected.remove_range(first, latest);
            guards_result.clean.remove_range(first, latest);
            for block in blocks {
                // Its aliases elsewhere still show the old pages, read-only by us.
                let _opened = release_aliases(&mut guards_result, block);
                #[cfg(feature = "diagnostics")]
                vmcalls::aliases_released(_opened);
            }
        }
    }
    // Aliases mapped anew here are read-write and show other bytes now.
    if !guards_result.alias.is_empty() {
        let aliases: Vec<usize> = guards_result.alias.range(span).map(|(&a, _)| a).collect();
        for aliase in aliases {
            for block in guards_result.alias.remove(&aliase).unwrap_or_default() {
                if let Some(set) = guards_result.alias_of.get_mut(&block) {
                    set.remove(&aliase);
                    if set.is_empty() {
                        guards_result.alias_of.remove(&block);
                    }
                }
            }
        }
    }
}

/// Whether [`install`] has registered the write-fault vectored handler.
static HANDLER_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Registers the handler that takes writes to guarded blocks, once, ahead
/// of the crash reporter's.
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_write(exception_pointers: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*exception_pointers).ExceptionRecord };
        const WRITE: usize = 1;
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `ContextRecord` is valid for the faulting thread.
        if crate::safecopy::is_in_place_rip(unsafe { (*(*exception_pointers).ContextRecord).Rip }) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let location = r.ExceptionInformation[1];
        let _noted = stall::doing(Doing::Handler, location as u64);
        // Held across both checks: another thread may have opened the block
        // since this one faulted, and a copy may have guarded it again since
        // (then it is ours again, not read-only for some other reason).
        let mut guards_result = guards();
        // A block read-only only to name its writer ([`observe`]): it has
        // its protection back; a guard on it is still opened below. Under
        // the guards' lock, which `observe` holds while it makes blocks
        // read-only: asked before it, a thread that waited here for the lock
        // found the block made read-only again behind its answer, by a
        // refresh that followed another thread's write to the same block,
        // and passed the fault on as the title's own.
        #[cfg(feature = "diagnostics")]
        let observed = unobserve(location, location + 1);
        if open(&mut guards_result, location, location + 1) {
            faulted(&mut guards_result, location / BLOCK);
            // The writer log takes the locks of the title's events: not
            // under the guards'.
            drop(guards_result);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::GuardFaults, 1);
            #[cfg(feature = "diagnostics")]
            {
                *FAULTED
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .entry(location / BLOCK)
                    .or_insert(0) += 1;
                // SAFETY: the system passes the faulting thread's context.
                crate::writers::fault(unsafe { (*exception_pointers).ContextRecord }, location);
            }
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        #[cfg(feature = "diagnostics")]
        if observed {
            drop(guards_result);
            // SAFETY: the system passes the faulting thread's context.
            crate::writers::fault(unsafe { (*exception_pointers).ContextRecord }, location);
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if writable(location) {
            EXCEPTION_CONTINUE_EXECUTION
        } else {
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: Once = Once::new();
    // SAFETY: the handler only touches our guard state and protections.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_write));
        HANDLER_INSTALLED.store(true, Ordering::Release);
    });
}

/// Diagnostics, with `crate::writers::observing`: blocks of write-watched
/// memory made read-only after a refresh took them, with the protection
/// they had, only so that the first write to each is a fault whose writer
/// can be named. Nothing a copy holds depends on them.
#[cfg(feature = "diagnostics")]
static OBSERVED: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());

/// A refresh asked about title memory `[start, end)`: with
/// `crate::writers::observing`, its blocks that are not view memory (which
/// has its guards) are made read-only until their next write.
///
/// A write the kernel makes for the title into such a block fails, as into
/// a guarded one; the runtime's own are announced ([`writing`]), and one
/// that races a refresh on another thread can still find the block
/// read-only again.
#[cfg(feature = "diagnostics")]
pub(crate) fn observe(begin: usize, finish: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    if !crate::writers::observing() || begin >= finish {
        return;
    }
    let guards_result = guards();
    let mut observed = OBSERVED.lock().unwrap_or_else(|error| error.into_inner());
    for block in begin / BLOCK..finish.div_ceil(BLOCK) {
        if guards_result.protected.contains(block)
            || guards_result.absent.contains(block)
            || guards_result.views.contains(block)
            || observed.contains_key(&block)
        {
            continue;
        }
        let mut previous = 0;
        // SAFETY: title memory; only its protection changes.
        if unsafe {
            VirtualProtect(
                (block * BLOCK) as *const _,
                BLOCK,
                PAGE_READONLY,
                &mut previous,
            )
        } == 0
        {
            continue;
        }
        if previous == PAGE_READWRITE {
            observed.insert(block, previous);
        } else {
            // Not plain read-write memory: as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, previous, &mut previous) };
        }
    }
}

/// Gives the blocks of `[start, end)` made read-only by [`observe`] their
/// protection back; whether any was.
#[cfg(feature = "diagnostics")]
fn unobserve(begin: usize, finish: usize) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    if !crate::writers::observing() {
        return false;
    }
    let mut observed = OBSERVED.lock().unwrap_or_else(|error| error.into_inner());
    let blocks: Vec<(usize, u32)> = observed
        .range(begin / BLOCK..finish.div_ceil(BLOCK))
        .map(|(&b, &p)| (b, p))
        .collect();
    for &(block, protection) in &blocks {
        observed.remove(&block);
        let mut previous = 0;
        // SAFETY: title memory; only its protection changes.
        unsafe {
            VirtualProtect(
                (block * BLOCK) as *const _,
                BLOCK,
                protection,
                &mut previous,
            )
        };
    }
    !blocks.is_empty()
}

/// Diagnostics: guard faults taken per block since the start.
#[cfg(feature = "diagnostics")]
static FAULTED: Mutex<BTreeMap<usize, u64>> = Mutex::new(BTreeMap::new());

/// Whether `at` is committed memory that can be read now, or written with
/// `write` (read-only memory is another handler's: a guard's).
fn accessible(location: usize, write: bool) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe {
        VirtualQuery(
            location as *const _,
            &mut information,
            size_of_val(&information),
        )
    };
    let can = match information.Protect {
        PAGE_READWRITE | PAGE_EXECUTE_READWRITE => true,
        PAGE_READONLY | PAGE_EXECUTE_READ => !write,
        _ => false,
    };
    n != 0 && information.State == MEM_COMMIT && can
}

/// Whether `at` is committed read-write memory now.
fn writable(location: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe {
        VirtualQuery(
            location as *const _,
            &mut information,
            size_of_val(&information),
        )
    };
    n != 0 && information.State == MEM_COMMIT && information.Protect == PAGE_READWRITE
}

/// Diagnostics: every call of the kernel's write watch by the page range it
/// asked about, so the calls a report counts are named: each range by the
/// host copies' spans asked in it and the creation each lies in.
#[cfg(feature = "diagnostics")]
pub(crate) mod calls {
    use crate::bufobj::seen;
    use crate::regions;
    use std::cmp::Reverse;
    use std::collections::{BTreeSet, HashMap};
    use std::sync::Mutex;

    use super::PAGE;

    /// (site, first page, last page, failed) -> calls since the last report.
    static CALLS: Mutex<Option<HashMap<(u8, usize, usize, bool), u64>>> = Mutex::new(None);

    /// (first page, last page) -> the spans `(start, end)` of the host
    /// copies asked about in that range since the last report (at most
    /// [`SPANS`]), and whether others were left out.
    type Covered = HashMap<(usize, usize), (BTreeSet<(usize, usize)>, bool)>;
    static COVERED: Mutex<Option<Covered>> = Mutex::new(None);

    /// The spans kept per range.
    const SPANS: usize = 4;

    pub(super) fn note(site: u8, first: usize, latest: usize, failed: bool) {
        let mut calls = CALLS.lock().unwrap_or_else(|error| error.into_inner());
        *calls
            .get_or_insert_with(HashMap::new)
            .entry((site, first, latest, failed))
            .or_insert(0) += 1;
    }

    /// A host copy's span `[start, end)` was asked about in the kernel call
    /// over pages `[first, last)`.
    pub(super) fn covered(first: usize, latest: usize, begin: usize, finish: usize) {
        let mut mapping = COVERED.lock().unwrap_or_else(|error| error.into_inner());
        let (spans, more) = mapping
            .get_or_insert_with(HashMap::new)
            .entry((first, latest))
            .or_default();
        if spans.len() < SPANS || spans.contains(&(begin, finish)) {
            spans.insert((begin, finish));
        } else {
            *more = true;
        }
    }

    /// The spans `ranges` of an asking ahead, each under the page range of
    /// `ahead` (the kernel calls that asking made) that holds it.
    pub(super) fn covering(ahead: &[(usize, usize)], spans: &[(usize, usize)]) {
        for &(begin, finish) in spans {
            if begin >= finish {
                continue;
            }
            let (first, latest) = (begin / PAGE, finish.div_ceil(PAGE));
            if let Some(&(left, right)) = ahead
                .iter()
                .find(|&&(left, right)| left <= first && latest <= right)
            {
                covered(left, right, begin, finish);
            }
        }
    }

    /// A span in words: its start and size, and the creation it lies in
    /// (`crate::bufobj::seen`: start, size, flags, what became of it, its
    /// creator), or none.
    fn span_words(begin: usize, finish: usize) -> String {
        let location = format!("{begin:#x}+{:#x}", finish - begin);
        match seen::holding(begin) {
            Some(d) if d.start == begin && d.len == finish - begin => {
                format!("{location}, the creation of {}", d.words())
            }
            Some(d) => format!("{location}, in the creation of {}", d.words()),
            None => format!("{location}, in no creation"),
        }
    }

    /// The ranges asked most since the last report, with where they lie and
    /// the copies asked about in them.
    pub(crate) fn report(frames: f64) {
        let Some(mapping) = CALLS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        else {
            return;
        };
        let covered = COVERED
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .unwrap_or_default();
        let total: u64 = mapping.values().sum();
        let mut table_rows: Vec<_> = mapping.into_iter().collect();
        table_rows.sort_by_key(|&(item, this_item)| (Reverse(this_item), item));
        let distinct = table_rows.len();
        let words: Vec<String> = table_rows
            .iter()
            .take(16)
            .map(|&((site, first, latest, failed), item)| {
                let (begin, length) = (first * PAGE, (latest - first) * PAGE);
                let copies = match covered.get(&(first, latest)) {
                    Some((spans, more)) if !spans.is_empty() => format!(
                        "copies {}{}",
                        spans
                            .iter()
                            .map(|&(left, right)| span_words(left, right))
                            .collect::<Vec<_>>()
                            .join(" | "),
                        if *more { " | and others" } else { "" },
                    ),
                    _ => "no copy named".to_owned(),
                };
                format!(
                    "{:.2} a frame {begin:#x}+{length:#x} {} ({}{}; {copies})",
                    item as f64 / frames,
                    if site == 0 {
                        "in the submission's one asking"
                    } else {
                        "by a refresh alone"
                    },
                    regions::describe(regions::base_of(begin)),
                    if failed {
                        ", refused by the kernel"
                    } else {
                        ""
                    },
                )
            })
            .collect();
        tracing::debug!(
            "  write watch calls by the range asked, per frame {:.1} over {distinct} distinct ranges; the most asked: {}",
            total as f64 / frames,
            words.join("; "),
        );
    }
}

#[cfg(test)]
mod dirty_4k_tests {
    use super::*;

    #[test]
    fn dirty_4k_spans_tracks_merges_overlaps_and_fallbacks() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x0020_0000;
        let length = 128 * 1024;
        // SAFETY: allocates a private 128 KiB write-watched region freed at test end.
        let pointer = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                length,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        };
        assert!(!pointer.is_null());
        let base = pointer as usize;

        // Initial reset (since=0) returns empty spans and a nonzero generation.
        let (g0, spans0) =
            dirty_4k_spans(base, length, 0).expect("write-watched region must succeed");
        assert!(g0 > 0);
        assert!(spans0.is_empty());

        // Unmodified memory returns empty spans.
        let (g1, spans1) = dirty_4k_spans(base, length, g0).unwrap();
        assert!(spans1.is_empty());

        // Write disjoint 4 KiB pages 0 and 3 -> two separate 4 KiB spans.
        unsafe {
            *(base as *mut u8) = 1;
            *((base + 3 * 4096 + 17) as *mut u8) = 2;
        }
        let (g2, spans2) = dirty_4k_spans(base, length, g1).unwrap();
        assert_eq!(spans2, vec![(0, 4096), (3 * 4096, 4 * 4096)]);

        // Write adjacent pages 1 and 2 -> merged into one 8 KiB span.
        unsafe {
            *((base + 4096) as *mut u8) = 3;
            *((base + 2 * 4096) as *mut u8) = 4;
        }
        let (g3, spans3) = dirty_4k_spans(base, length, g2).unwrap();
        assert_eq!(spans3, vec![(4096, 3 * 4096)]);

        // Journal overlap: write page in second 64 KiB block, then have `writes()` clear
        // the kernel dirty bit first. `dirty_4k_spans(..., g3)` MUST still report it via JOURNAL.
        unsafe {
            *((base + PAGE + 500) as *mut u8) = 5;
        }
        let _ = writes_into(base + PAGE, base + 2 * PAGE, &mut Vec::new());
        let (_g4, spans4) = dirty_4k_spans(base, length, g3).unwrap();
        assert_eq!(spans4, vec![(PAGE, 2 * PAGE)]);

        // Non-write-watched memory returns None (triggers clean fallback).
        let plain = vec![0u8; 8192];
        assert!(dirty_4k_spans(plain.as_ptr() as usize, plain.len(), 0).is_none());

        unsafe {
            VirtualFree(pointer, 0, MEM_RELEASE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_guards() -> Guards {
        Guards {
            protected: PageBits::new(),
            clean: PageBits::new(),
            absent: PageBits::new(),
            alias: BTreeMap::new(),
            alias_of: BTreeMap::new(),
            views: PageBits::new(),
            guarded_at: BTreeMap::new(),
            hot: BTreeMap::new(),
        }
    }

    #[test]
    fn normalize_ahead_and_ahead_covers_match_page_union() {
        // Empty
        let mut ahead = Vec::new();
        normalize_ahead(&mut ahead);
        assert!(ahead.is_empty());
        assert!(!ahead_covers(&ahead, 0, 1));
        assert!(!ahead_covers(&ahead, 0, 0));

        // Unsorted, overlapping, nested, and adjacent runs normalize to disjoint sorted spans.
        let mut ahead = vec![(20, 30), (5, 10), (10, 15), (7, 12), (25, 40), (50, 55)];
        normalize_ahead(&mut ahead);
        assert_eq!(ahead, vec![(5, 15), (20, 40), (50, 55)]);

        assert!(ahead_covers(&ahead, 5, 15));
        assert!(ahead_covers(&ahead, 8, 12));
        assert!(ahead_covers(&ahead, 20, 40));
        assert!(ahead_covers(&ahead, 50, 55));
        assert!(!ahead_covers(&ahead, 4, 10));
        assert!(!ahead_covers(&ahead, 14, 16));
        assert!(!ahead_covers(&ahead, 15, 20));
        assert!(!ahead_covers(&ahead, 54, 56));
        // Explicit boundary cases: empty, reversed, spanning two adjacent runs,
        // touching an endpoint without containment, and arithmetic near usize::MAX.
        assert!(ahead_covers(&ahead, 5, 5));
        assert!(ahead_covers(&ahead, 15, 15));
        assert!(!ahead_covers(&ahead, 16, 16));
        assert!(!ahead_covers(&ahead, 0, 0));
        assert!(!ahead_covers(&ahead, 12, 8));
        assert!(!ahead_covers(&ahead, 20, 19));
        // Touching endpoints without being contained:
        assert!(!ahead_covers(&ahead, 4, 5));
        assert!(!ahead_covers(&ahead, 15, 16));
        assert!(!ahead_covers(&ahead, 4, 6));
        assert!(!ahead_covers(&ahead, 14, 16));
        assert!(!ahead_covers(&ahead, 19, 21));
        assert!(!ahead_covers(&ahead, 39, 41));
        // Spanning two adjacent runs merged by normalize_ahead ((5, 10) + (10, 15) -> (5, 15)):
        assert!(ahead_covers(&ahead, 8, 12));
        assert!(ahead_covers(&ahead, 5, 15));
        // Spanning across a 1-page gap between disjoint runs ((15, 20) gap):
        assert!(!ahead_covers(&ahead, 14, 21));

        // Arithmetic near usize::MAX:
        let maximum = usize::MAX;
        let mut high = vec![
            (maximum - 20, maximum - 10),
            (maximum - 10, maximum),
            (maximum - 15, maximum - 5),
        ];
        normalize_ahead(&mut high);
        assert_eq!(high, vec![(maximum - 20, maximum)]);
        assert!(ahead_covers(&high, maximum - 20, maximum));
        assert!(ahead_covers(&high, maximum - 1, maximum));
        assert!(ahead_covers(&high, maximum, maximum));
        assert!(!ahead_covers(&high, maximum - 21, maximum));
        assert!(!ahead_covers(&high, maximum, maximum - 1));
        let mut high_set = PageBits::new();
        high_set.insert_range(maximum - 4, maximum);
        assert_eq!(first_missing(&high_set, maximum - 4, maximum), maximum);
        assert_eq!(missing_runs(&high_set, maximum - 4, maximum), Vec::new());
        high_set.remove(maximum - 2);
        assert_eq!(first_missing(&high_set, maximum - 4, maximum), maximum - 2);
        assert_eq!(
            missing_runs(&high_set, maximum - 4, maximum),
            vec![(maximum - 2, maximum - 1)]
        );
        assert_eq!(first_missing(&high_set, maximum, maximum), maximum);
        assert_eq!(missing_runs(&high_set, maximum, maximum), Vec::new());

        // Randomized equivalence: normalize_ahead, incremental insert_ahead_run,
        // and ahead_covers vs exact page-union coverage.
        let mut random_seed = 0x5EED_CAFE_1234_5678u64;
        let mut following = || {
            random_seed ^= random_seed << 13;
            random_seed ^= random_seed >> 7;
            random_seed ^= random_seed << 17;
            random_seed
        };
        for _ in 0..500 {
            let mut covered = [false; 128];
            let mut raw_value = Vec::new();
            let mut incremental = Vec::new();
            let total = (following() % 16) as usize;
            for _ in 0..total {
                let first = (following() % 120) as usize;
                let length = 1 + (following() % 16) as usize;
                let second = (first + length).min(128);
                raw_value.push((first, second));
                insert_ahead_run(&mut incremental, first, second);
                for slot in &mut covered[first..second] {
                    *slot = true;
                }
            }
            let mut norm = raw_value;
            normalize_ahead(&mut norm);
            assert_eq!(incremental, norm);
            for pair in norm.windows(2) {
                assert!(pair[0].0 < pair[0].1);
                assert!(pair[0].1 < pair[1].0);
            }
            for _ in 0..64 {
                let first = (following() % 128) as usize;
                let second = (first + 1 + (following() % 20) as usize).min(128);
                let expected = covered[first..second].iter().all(|&item| item);
                assert_eq!(
                    ahead_covers(&norm, first, second),
                    expected,
                    "norm={norm:?} query=({first},{second})"
                );
            }
        }
    }

    #[test]
    fn ask_once_uncovered_normalizes_incrementally_and_counts_kernel_asks() {
        let callback = |page: usize| page * PAGE;

        // 1. Adjacent asks merge immediately so a later query spanning their union issues 0 extra asks.
        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[
                (callback(10), callback(20)),
                (callback(20), callback(30)),
                (callback(15), callback(25)),
            ],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(ahead, vec![(10, 30)]);
        assert_eq!(asks, 2);
        assert_eq!(added, vec![(10, 20), (20, 30)]);

        // 2. Partially overlapping asks merge immediately so a third range covered by their union issues 0 asks.
        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[
                (callback(10), callback(22)),
                (callback(18), callback(30)),
                (callback(12), callback(28)),
            ],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(ahead, vec![(10, 30)]);
        assert_eq!(asks, 2);
        assert_eq!(added, vec![(10, 22), (18, 30)]);

        // 3. Nested, disjoint, empty, reversed, out-of-order, pre-existing ahead, and known-view ranges.
        let mut ahead = vec![(100, 110)];
        let mut asks = 0usize;
        let mut views = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[
                (callback(50), callback(50)),   // empty -> ignored
                (callback(60), callback(55)),   // reversed -> ignored
                (callback(102), callback(108)), // nested inside pre-existing ahead -> 0 asks
                (callback(40), callback(50)),   // out-of-order disjoint -> ask #1
                (callback(42), callback(48)),   // nested inside newly added (40, 50) -> 0 asks
                (callback(10), callback(20)),   // out-of-order before (40, 50) -> ask #2
                (callback(70), callback(75)),   // known view -> skipped without ask
                (callback(110), callback(120)), // adjacent to pre-existing (100, 110) -> ask #3, merges to (100, 120)
                (callback(105), callback(115)), // spans pre-existing + newly added -> covered, 0 asks
                (callback(200), callback(210)), // failed kernel ask -> not added
            ],
            |first| {
                if first == 70 {
                    views += 1;
                    true
                } else {
                    false
                }
            },
            |first, _last| {
                asks += 1;
                first != 200
            },
        );
        assert_eq!(ahead, vec![(10, 20), (40, 50), (100, 120)]);
        assert_eq!(views, 1);
        assert_eq!(asks, 4); // (40,50), (10,20), (110,120), failed (200,210)
        assert_eq!(added, vec![(40, 50), (10, 20), (110, 120)]);

        // 4. Address arithmetic near usize::MAX (div_ceil(PAGE) must not overflow).
        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let top_start = usize::MAX - 2 * PAGE + 1;
        let added = ask_once_uncovered(
            &mut ahead,
            &[(top_start, usize::MAX)],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(asks, 1);
        let expected_pair = (top_start / PAGE, usize::MAX.div_ceil(PAGE));
        assert_eq!(ahead, vec![expected_pair]);
        assert_eq!(added, vec![expected_pair]);
        assert!(ahead_covers(&ahead, expected_pair.0, expected_pair.1));
    }

    #[test]
    fn first_missing_and_missing_runs_match_reference() {
        let mut full = PageBits::new();
        full.insert_range(100, 200);
        assert_eq!(first_missing(&full, 100, 200), 200);
        let runs = missing_runs(&full, 100, 200);
        assert!(runs.is_empty());
        // All-clean fast path must perform zero heap allocation.
        assert_eq!(runs.capacity(), 0);

        // Empty or inverted ranges.
        assert_eq!(first_missing(&full, 150, 150), 150);
        assert_eq!(first_missing(&full, 160, 150), 150);
        assert_eq!(missing_runs(&full, 150, 150).capacity(), 0);
        assert_eq!(missing_runs(&full, 160, 150).capacity(), 0);

        // Randomized equivalence against element-by-element scan.
        let mut random_seed = 0xDEAD_BEEF_9876_5432u64;
        let mut following = || {
            random_seed ^= random_seed << 13;
            random_seed ^= random_seed >> 7;
            random_seed ^= random_seed << 17;
            random_seed
        };
        for _ in 0..500 {
            let mut page_bits = PageBits::new();
            let density = (following() % 101) as usize;
            for index in 0..128usize {
                if ((following() % 100) as usize) < density {
                    page_bits.insert(index);
                }
            }
            let first = (following() % 128) as usize;
            let latest = first + (following() % (129 - first) as u64) as usize;
            let expected_first = (first..latest)
                .find(|&index| !page_bits.contains(index))
                .unwrap_or(latest);
            assert_eq!(first_missing(&page_bits, first, latest), expected_first);

            let runs = missing_runs(&page_bits, first, latest);
            let mut expanded = Vec::new();
            for &(left, right) in &runs {
                assert!(left < right);
                expanded.extend(left..right);
            }
            for pair in runs.windows(2) {
                assert!(pair[0].1 < pair[1].0, "runs must be non-adjacent: {runs:?}");
            }
            let expected_missing: Vec<usize> = (first..latest)
                .filter(|&index| !page_bits.contains(index))
                .collect();
            assert_eq!(expanded, expected_missing);
            if expected_missing.is_empty() {
                assert_eq!(runs.capacity(), 0);
            }
        }
    }

    #[test]
    fn open_into_single_block_and_multi_block_match() {
        let mut empty_guards_result = empty_guards();
        // Empty guards -> fast false, no pushes.
        let mut to_open = Vec::new();
        assert!(!open_into(
            &mut empty_guards_result,
            4 * BLOCK,
            5 * BLOCK,
            &mut to_open
        ));
        assert!(to_open.is_empty());

        // Single-block hit (no aliases).
        empty_guards_result.protected.insert_range(4, 7);
        empty_guards_result.clean.insert_range(4, 7);
        assert!(open_into(
            &mut empty_guards_result,
            5 * BLOCK + 128,
            5 * BLOCK + 129,
            &mut to_open
        ));
        assert_eq!(to_open, vec![5]);
        assert!(!empty_guards_result.protected.contains(5));
        assert!(!empty_guards_result.clean.contains(5));
        assert!(
            empty_guards_result.protected.contains(4) && empty_guards_result.protected.contains(6)
        );

        // Single-block miss (already opened).
        to_open.clear();
        assert!(!open_into(
            &mut empty_guards_result,
            5 * BLOCK,
            5 * BLOCK + 1,
            &mut to_open
        ));
        assert!(to_open.is_empty());

        // Alias-block write opens the shown guarded block even if alias itself is also protected
        // (protected alias skips VirtualProtect in release_aliases so this is pure state test).
        empty_guards_result.protected.insert(10);
        empty_guards_result.clean.insert(10);
        empty_guards_result.protected.insert(20);
        empty_guards_result.clean.insert(20);
        empty_guards_result.alias.entry(20).or_default().insert(10);
        empty_guards_result
            .alias_of
            .entry(10)
            .or_default()
            .insert(20);
        to_open.clear();
        assert!(open_into(
            &mut empty_guards_result,
            20 * BLOCK,
            20 * BLOCK + 1,
            &mut to_open
        ));
        assert!(to_open.contains(&20));
        assert!(to_open.contains(&10));
        assert!(!empty_guards_result.protected.contains(10));
        assert!(!empty_guards_result.protected.contains(20));
        assert!(empty_guards_result.alias.is_empty());
        assert!(empty_guards_result.alias_of.is_empty());
    }

    #[test]
    fn lock_free_reading_slots_enforce_strict_mutual_exclusion_with_remaps() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

        const BASE: usize = 0x7000_0000;
        const LEN: usize = 0x10_0000;
        let stop = AtomicBool::new(false);
        let active_readers = AtomicUsize::new(0);
        let active_remappers = AtomicUsize::new(0);
        let violations = AtomicUsize::new(0);

        // Verify reentrant nested read falls back cleanly without clobbering outer fast slot.
        {
            let outer = title_memory_reading_now(BASE, 4096).expect("outer fast read");
            let nested = title_memory_reading_now(BASE + 4096, 4096).expect("nested slow read");
            drop(nested);
            drop(outer);
        }

        // Verify blocking `title_memory_reading` on a disjoint range does NOT block remaps on `BASE`.
        {
            let _disjoint_io = title_memory_reading(BASE + 0x100_0000, 4096);
            let _remap = title_memory_remapping(BASE, LEN);
        }

        std::thread::scope(|s| {
            for thread_id in 0..6usize {
                let stop = &stop;
                let active_readers = &active_readers;
                let active_remappers = &active_remappers;
                let violations = &violations;
                s.spawn(move || {
                    let mut i = 0usize;
                    while !stop.load(SeqCst) {
                        let off =
                            ((i.wrapping_mul(4096) + thread_id * 8192) % (LEN - 4096)) & !4095;
                        let lock_guard = if i & 3 == 0 {
                            Some(title_memory_reading(BASE + off, 4096))
                        } else {
                            title_memory_reading_now(BASE + off, 4096)
                        };
                        if let Some(_g) = lock_guard {
                            active_readers.fetch_add(1, SeqCst);
                            if active_remappers.load(SeqCst) != 0 {
                                violations.fetch_add(1, SeqCst);
                            }
                            std::hint::spin_loop();
                            if active_remappers.load(SeqCst) != 0 {
                                violations.fetch_add(1, SeqCst);
                            }
                            active_readers.fetch_sub(1, SeqCst);
                        }
                        i += 1;
                    }
                });
            }
            for _ in 0..2 {
                let active_readers = &active_readers;
                let active_remappers = &active_remappers;
                let violations = &violations;
                s.spawn(move || {
                    for _ in 0..400 {
                        let _remap = title_memory_remapping(BASE, LEN);
                        active_remappers.fetch_add(1, SeqCst);
                        if active_readers.load(SeqCst) != 0 {
                            violations.fetch_add(1, SeqCst);
                        }
                        std::hint::spin_loop();
                        if active_readers.load(SeqCst) != 0 {
                            violations.fetch_add(1, SeqCst);
                        }
                        active_remappers.fetch_sub(1, SeqCst);
                    }
                });
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
            stop.store(true, SeqCst);
        });

        assert_eq!(
            violations.load(SeqCst),
            0,
            "reader and overlapping remapper overlapped!"
        );
        assert_eq!(ACTIVE_CHANGES.0.load(SeqCst), 0);
        assert!(
            READER_SLOTS_TABLE
                .iter()
                .all(|reader_slots_table| reader_slots_table.active.load(SeqCst) == 0)
        );
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_watch_clean_guard_and_ahead_bsearch() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1. Clean & sparse-dirty 174 MiB view heap (2,784 x 64 KiB blocks).
        const BLOCKS: usize = 2_784;
        const ITERS_GUARD: usize = 20_000;
        let clean_all_bt: BTreeSet<usize> = (0..BLOCKS).collect();
        let mut clean_sparse_bt = clean_all_bt.clone();
        clean_sparse_bt.remove(&10);
        clean_sparse_bt.remove(&1_392);
        clean_sparse_bt.remove(&2_780);
        let mut clean_all = PageBits::new();
        clean_all.insert_range(0, BLOCKS);
        let mut clean_sparse = PageBits::new();
        clean_sparse.insert_range(0, BLOCKS);
        clean_sparse.remove(10);
        clean_sparse.remove(1_392);
        clean_sparse.remove(2_780);

        let old_guard_scan = |b_tree_set: &BTreeSet<usize>| -> usize {
            let clean: Vec<usize> = b_tree_set.range(0..BLOCKS).copied().collect();
            let mut next_clean = 0;
            let mut is_dirty = 0usize;
            for block in 0..=BLOCKS {
                while next_clean < clean.len() && clean[next_clean] < block {
                    next_clean += 1;
                }
                let is_clean = next_clean < clean.len() && clean[next_clean] == block;
                if block < BLOCKS && !is_clean {
                    is_dirty += 1;
                }
            }
            is_dirty
        };

        let t0 = Instant::now();
        let mut old_clean_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            old_clean_sum += old_guard_scan(black_box(&clean_all_bt));
        }
        let old_clean_millis = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let mut new_clean_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            let runs = missing_runs(black_box(&clean_all), 0, BLOCKS);
            new_clean_sum += runs.len();
        }
        let new_clean_millis = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_clean_sum, 0);
        assert_eq!(new_clean_sum, 0);

        let t2 = Instant::now();
        let mut old_sparse_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            old_sparse_sum += old_guard_scan(black_box(&clean_sparse_bt));
        }
        let old_sparse_millis = t2.elapsed().as_secs_f64() * 1000.0;

        let t3 = Instant::now();
        let mut new_sparse_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            let runs = missing_runs(black_box(&clean_sparse), 0, BLOCKS);
            for (left, right) in runs {
                new_sparse_sum += right - left;
            }
        }
        let new_sparse_millis = t3.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_sparse_sum, new_sparse_sum);

        // 2. ahead_covers binary search vs linear scan over 256 runs.
        let mut ahead: Vec<(usize, usize)> = (0..256)
            .map(|index| (index * 100, index * 100 + 80))
            .collect();
        normalize_ahead(&mut ahead);
        let queries: Vec<(usize, usize)> = (0..1024)
            .map(|index| {
                let run = (index * 37) % 256;
                if index % 5 == 0 {
                    (run * 100 + 85, run * 100 + 90) // miss
                } else {
                    (run * 100 + 10, run * 100 + 40) // hit
                }
            })
            .collect();
        const ROUNDS: usize = 4_000;

        let t4 = Instant::now();
        let mut old_hits = 0usize;
        for _ in 0..ROUNDS {
            for &(first, latest) in &queries {
                if black_box(&ahead)
                    .iter()
                    .any(|&(left, right)| left <= first && latest <= right)
                {
                    old_hits += 1;
                }
            }
        }
        let old_ahead_millis = t4.elapsed().as_secs_f64() * 1000.0;

        let t5 = Instant::now();
        let mut new_hits = 0usize;
        for _ in 0..ROUNDS {
            for &(first, latest) in &queries {
                if ahead_covers(black_box(&ahead), first, latest) {
                    new_hits += 1;
                }
            }
        }
        let new_ahead_millis = t5.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_hits, new_hits);

        println!(
            "watch all-clean guard (2784 blks x {ITERS_GUARD}): old={old_clean_millis:.2} ms -> new={new_clean_millis:.2} ms ({:.2}x)",
            old_clean_millis / new_clean_millis
        );
        println!(
            "watch sparse-dirty guard (3/2784 dirty x {ITERS_GUARD}): old={old_sparse_millis:.2} ms -> new={new_sparse_millis:.2} ms ({:.2}x)",
            old_sparse_millis / new_sparse_millis
        );
        println!(
            "watch ahead lookup (256 runs x {} queries): old={old_ahead_millis:.2} ms -> new={new_ahead_millis:.2} ms ({:.2}x)",
            ROUNDS * queries.len(),
            old_ahead_millis / new_ahead_millis
        );
    }

    #[test]
    fn asked_any_and_writes_ahead_into_reuse_buffer_and_honor_ahead_bounds() {
        let mut journal = Journal {
            asked: 42,
            written: PageU64::new(),
            found: Vec::new(),
            ahead: vec![(10, 20), (30, 40)],
            ahead_asked: 42,
            kept: false,
        };
        journal.written.insert(12, 39);
        journal.written.insert(15, 42);
        journal.written.insert(35, 41);

        // Uncovered range returns None without touching `out`.
        let mut output = Vec::with_capacity(16);
        let cap_before = output.capacity();
        assert_eq!(asked_any_in(&journal, 5, 15, |_, _| true), None);
        assert_eq!(writes_ahead_into(&journal, 20, 30, &mut output), None);
        assert!(output.is_empty());

        // Covered range checks predicate without allocating.
        assert_eq!(asked_any_in(&journal, 10, 20, |_, w| w >= 42), Some(true));
        assert_eq!(asked_any_in(&journal, 10, 20, |_, w| w > 42), Some(false));
        assert_eq!(asked_any_in(&journal, 16, 20, |_, _| true), Some(false));

        // Covered writes fill `out` in order and preserve caller capacity across reuse.
        assert_eq!(writes_ahead_into(&journal, 10, 20, &mut output), Some(42));
        assert_eq!(output, vec![(12, 39), (15, 42)]);
        output.clear();
        assert_eq!(writes_ahead_into(&journal, 30, 40, &mut output), Some(42));
        assert_eq!(output, vec![(35, 41)]);
        assert_eq!(output.capacity(), cap_before);
    }

    #[test]
    #[ignore]
    fn benchmark_asked_any_and_writes_into_zero_alloc() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut journal = Journal {
            asked: 100,
            written: PageU64::new(),
            found: Vec::new(),
            ahead: vec![(0, 4096)],
            ahead_asked: 100,
            kept: false,
        };
        for index in (0..4096).step_by(2) {
            journal
                .written
                .insert(index, if index % 64 == 0 { 100 } else { 50 });
        }

        const QUERIES: usize = 200_000;
        let spans: Vec<(usize, usize)> =
            (0..64).map(|index| (index * 64, index * 64 + 64)).collect();

        // 1. asked() allocating Vec vs asked_any_in() short-circuiting without allocation.
        let t0 = Instant::now();
        let mut old_any = 0usize;
        for index in 0..QUERIES {
            let (first, latest) = spans[index & 63];
            let hit = ahead_covers(&journal.ahead, first, latest).then(|| {
                let collect_range_result: Vec<(usize, u64)> =
                    journal.written.collect_range(first, latest);
                black_box(&collect_range_result)
                    .iter()
                    .any(|&(_, item)| item >= 100)
            });
            old_any += usize::from(hit == Some(true));
        }
        let old_any_millis = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let mut new_any = 0usize;
        for index in 0..QUERIES {
            let (first, latest) = spans[index & 63];
            let hit = asked_any_in(black_box(&journal), first, latest, |_, w| w >= 100);
            new_any += usize::from(hit == Some(true));
        }
        let new_any_millis = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_any, new_any);

        // 2. writes() allocating fresh Vec per call vs writes_ahead_into() reusing scratch Vec.
        let t2 = Instant::now();
        let mut old_pages = 0usize;
        for index in 0..QUERIES {
            let (first, latest) = spans[index & 63];
            let collect_range_result: Vec<(usize, u64)> =
                journal.written.collect_range(first, latest);
            old_pages += black_box(&collect_range_result).len();
        }
        let old_writes_millis = t2.elapsed().as_secs_f64() * 1000.0;

        let t3 = Instant::now();
        let mut new_pages = 0usize;
        let mut scratch = Vec::new();
        for index in 0..QUERIES {
            let (first, latest) = spans[index & 63];
            scratch.clear();
            let _ = writes_ahead_into(black_box(&journal), first, latest, &mut scratch);
            new_pages += black_box(&scratch).len();
        }
        let new_writes_millis = t3.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_pages, new_pages);

        println!(
            "watch asked_any vs allocating asked (32 entries/range x {QUERIES}): old={old_any_millis:.2} ms -> new={new_any_millis:.2} ms ({:.2}x)",
            old_any_millis / new_any_millis
        );
        println!(
            "watch writes_into vs allocating writes (32 entries/range x {QUERIES}): old={old_writes_millis:.2} ms -> new={new_writes_millis:.2} ms ({:.2}x)",
            old_writes_millis / new_writes_millis
        );
    }
}

#[cfg(test)]
mod ask_once_tests {
    use super::*;
    use std::ptr;
    use std::time::Duration;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };

    const MEM_WRITE_WATCH: u32 = 0x0020_0000;

    struct Region {
        base: usize,
    }

    impl Region {
        fn new(length: usize) -> Region {
            // SAFETY: a fresh reservation of our own, freed on drop.
            let pointer = unsafe {
                VirtualAlloc(
                    ptr::null(),
                    length,
                    MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                    PAGE_READWRITE,
                )
            };
            assert!(!pointer.is_null());
            Region {
                base: pointer as usize,
            }
        }
    }

    impl Drop for Region {
        fn drop(&mut self) {
            // SAFETY: the reservation made in `new`.
            unsafe { VirtualFree(self.base as *mut _, 0, MEM_RELEASE) };
        }
    }

    fn local_journal() -> Journal {
        Journal {
            asked: 1,
            written: PageU64::new(),
            found: Vec::new(),
            ahead: Vec::new(),
            ahead_asked: 1,
            kept: false,
        }
    }

    #[test]
    fn a_write_between_the_grouped_and_single_passes_is_never_missed() {
        let pages = 2 + 2 * AHEAD_GAP + 4;
        let region = Region::new(pages * PAGE);
        let single = region.base + (pages - 1) * PAGE;
        let stored = 100usize;
        let ranges = [
            (region.base, region.base + PAGE),
            (region.base + PAGE, region.base + 2 * PAGE),
            (single, single + PAGE),
        ];
        let (since, _) = dirty_4k_spans(single, PAGE, 0).expect("write-watched");

        let (start_tx, start_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let writer = std::thread::spawn(move || {
            start_rx.recv().expect("start");
            let (requested, spans) = dirty_4k_spans(single, PAGE, since).expect("write-watched");
            // SAFETY: inside the committed region the test owns.
            unsafe { ((single + stored) as *mut u8).write_volatile(7) };
            let _ = done_tx.send(());
            (requested, spans)
        });
        let mut begin = Some(start_tx);
        BETWEEN_ASK_ONCE_PASSES.with_borrow_mut(|hook| {
            *hook = Some(Box::new(move || {
                if let Some(begin) = begin.take() {
                    begin.send(()).expect("writer waiting");
                    let _ = done_rx.recv_timeout(Duration::from_millis(300));
                }
            }));
        });
        ask_once(&ranges);
        BETWEEN_ASK_ONCE_PASSES.with_borrow_mut(|hook| *hook = None);
        let (writer_asked, writer_spans) = writer.join().expect("writer");
        let (_, later_spans) = dirty_4k_spans(single, PAGE, writer_asked).expect("write-watched");
        ask_once_end();

        let visited = writer_spans
            .iter()
            .chain(&later_spans)
            .any(|&(left, right)| left <= stored && stored < right);
        assert!(
            visited,
            "the store after dirty_4k_spans returned {writer_asked} was lost: writer spans {writer_spans:?}, later spans {later_spans:?}"
        );
    }

    #[test]
    fn grouped_runs_join_pieces_only_within_the_gap_and_the_default_gap_stays_8_mib() {
        assert_eq!(AHEAD_GAP * PAGE, 8 << 20);
        let region = Region::new(200 * PAGE);
        let pieces = [(0, 1), (5, 6), (22, 23), (167, 168), (170, 171)];
        let location = |p: &[(usize, usize)]| -> Vec<(usize, usize)> {
            let base = region.base / PAGE;
            p.iter()
                .map(|&(left, right)| (base + left, base + right))
                .collect()
        };
        for &(gap, expected) in &[
            (8usize, &[(0usize, 6usize), (167, 171)][..]),
            (16, &[(0, 23), (167, 171)][..]),
            (AHEAD_GAP, &[(0, 23), (167, 171)][..]),
            (200, &[(0, 171)][..]),
        ] {
            let mut local_journal_result = local_journal();
            ask_grouped(&mut local_journal_result, &location(&pieces), gap);
            normalize_ahead(&mut local_journal_result.ahead);
            assert_eq!(
                local_journal_result.ahead,
                location(expected),
                "gap {gap} pages"
            );
        }
    }
}
