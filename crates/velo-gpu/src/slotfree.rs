//! The title's view slots go back to its pool only when no list in flight
//! can name them, and their host slots keep what they showed until then.
//!
//! The title gives a view slot back with `desc_view_pool_free`, a lock-free
//! push onto a list that is last in, first out, with no frame count and no
//! fence: the slot freed last is the next one handed out.
//! Two of its paths free a slot
//! while frames in flight still pick it by the index in their data (a
//! material's parameter change, the mip record's release): lists recorded
//! before the free, and for the mip record's release lists of the frame
//! being recorded at the free, recorded after it, carry the index (the same
//! section). On the console that shows nothing: at most one frame is in
//! flight, and a slot handed out again names nothing until its texture's
//! reads are complete, then complete memory. Here the slot's next view is of
//! a host texture whose bytes are copied in at the next submission, and a
//! list sent before reads the texture's piece of the heap as it was left.
//!
//! So the push waits: [`defer`] (from the detour of `desc_view_pool_free`,
//! on the title's thread) queues the slot, and it is pushed ([`send`], and
//! at each later free) when [`FRAMES`] frames have begun since and every
//! submission started by then has finished. The frames counted are the
//! title's submit thread's (`crate::frame::current`: the frame-begin items it
//! has processed), not its render thread's, and a frame's lists are all
//! submitted once the submit thread begins the next frame. While the render
//! thread records frame M, the last frame whose lists can name the slot is
//! M, and the count is M-2 at least: the render thread waits for the present
//! before the last, no more.
//! Once it has recorded M, that last frame is M+1, which the update thread
//! builds then and whose draw data may name the slot, and the count is M-1
//! at least. Either way the count rises by three before every such list is
//! submitted. Until the
//! push no view can be written in the slot: the pool does not have it. The
//! layer's own state is as before: the detour tells it at the title's call
//! that the slot is freed (`crate::descriptor` `view_slot_freeing`,
//! `view_slot_freed`), and its record reads as no view from then
//! ([`defer`] clears the word the push will overwrite with the list's link;
//! no title code reads a freed slot's record).
//!
//! The same wait keeps the host slot: a slot freed while it showed a texture
//! of `crate::texevents`' registry keeps showing it while the slot waits here
//! (`crate::texevents::freed_held`), for the lists above, which may run up to
//! the push. Just before the push [`send`] ends that hold, and the host slot
//! is made from its record, null (`crate::texevents::slot_returning`): after
//! the push the pool may give the slot to a view on any thread at once, and
//! that view's making must find the hold over. So no record is ever written
//! in a slot whose hold stands, and one clock, this module's, ends both.
//!
//! The pool has no count of its own and `desc_view_pool_alloc` returns 0
//! from an empty list, untested by its callers. More than [`LIMIT`] slots
//! waiting is taken as a fault of this module's: the oldest are pushed
//! early, their holds ended first all the same, counted and said once.
//!
//! What the push calls is the title's function as it was, which is a
//! compare-and-exchange loop on the pool's globals and may run on any
//! thread.

use crate::descriptor;
use crate::frame;
use crate::host;
use crate::texevents;
use std::collections::VecDeque;
use std::mem;
use std::ops;
use std::sync::Mutex;
use std::sync::atomic::{
    AtomicBool, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

/// Frames the submit thread must have begun since a free before its stamp
/// is taken (module comment).
const FRAMES: u64 = 3;

/// Slots waiting at most. The pool holds 327,680; a driven run frees up to
/// some 2,800 a frame.
const LIMIT: usize = 65_536;

/// Max ready slots returned inline on a single title `defer` call. Keeps
/// per-free work O(1) while still draining at 2x the free rate under
/// sustained streaming storms (overflow above [`LIMIT`] bypasses this cap).
const DEFER_DRAIN_CAP: usize = 2;

/// Max ready slots returned per `Host::submit` `send` call. Spreads a
/// burst of thousands of `+3 frame` frees smoothly across submissions
/// instead of hitching a single frame (overflow above [`LIMIT`] bypasses
/// this cap).
const SEND_DRAIN_CAP: usize = 128;

struct Waiting {
    slot: u64,
    /// The frame of the free.
    frame: u64,
    /// The last submission started when [`FRAMES`] frames had begun since
    /// the free; 0 until then.
    stamp: u64,
}

struct Queue {
    entries: VecDeque<Waiting>,
    /// Length of the stamped prefix `entries[0..stamped]` whose entries all
    /// have `stamp != 0`; every entry at `stamped..` still has `stamp == 0`.
    /// Advancing this cursor avoids rescanning thousands of already-stamped
    /// entries on every `defer` / `send`.
    stamped: usize,
}

impl Queue {
    const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            stamped: 0,
        }
    }

    fn push(&mut self, slot: u64, frame: u64) {
        self.entries.push_back(Waiting {
            slot,
            frame,
            stamp: 0,
        });
    }

    /// Stamps newly eligible entries starting at `self.stamped` and drains all
    /// entries whose wait is over (or that exceed `LIMIT`).
    #[cfg(test)]
    fn take_ready(&mut self, frame: u64, started: u64, finished: u64) -> (Vec<u64>, u64, u64) {
        self.take_ready_bounded(frame, started, finished, usize::MAX)
    }

    /// Stamps newly eligible entries starting at `self.stamped` and drains up
    /// to `max_normal` entries whose wait is over. Any backlog exceeding
    /// [`LIMIT`] is drained immediately regardless of `max_normal` so the
    /// title's view pool cannot starve.
    fn take_ready_bounded(
        &mut self,
        frame: u64,
        started: u64,
        finished: u64,
        maximum_normal: usize,
    ) -> (Vec<u64>, u64, u64) {
        if self.entries.is_empty() {
            return (Vec::new(), 0, 0);
        }
        // Oldest first, so the frames and the stamps rise along the queue.
        let stamp_value = started.max(1);
        while let Some(record) = self.entries.get_mut(self.stamped) {
            if frame < record.frame.saturating_add(FRAMES) {
                break;
            }
            record.stamp = stamp_value;
            self.stamped += 1;
        }
        let mut prepared = Vec::new();
        let mut early = 0u64;
        let mut waited_frames = 0u64;
        while let Some(w) = self.entries.front() {
            let over = self.entries.len() > LIMIT;
            if !over && (prepared.len() >= maximum_normal || w.stamp == 0 || finished < w.stamp) {
                break;
            }
            let was_stamped = w.stamp != 0;
            early += u64::from(over && (!was_stamped || finished < w.stamp));
            waited_frames += frame.saturating_sub(w.frame);
            prepared.push(w.slot);
            self.entries.pop_front();
            if was_stamped {
                self.stamped -= 1;
            }
        }
        (prepared, early, waited_frames)
    }
}

#[repr(align(64))]
struct Aligned<T>(T);

impl<T> ops::Deref for Aligned<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
/// Lock-free mirror of `!QUEUE.entries.is_empty()` so [`send`] skips locking
/// `QUEUE` when idle. Isolated on its own cache line away from [`FRAME`].
static HAS_WAITING: Aligned<AtomicBool> = Aligned(AtomicBool::new(false));

/// `desc_view_pool_free` as it was (`apps/velo` `hooks`), as an address;
/// 0 until the detour is placed. Write-once, isolated from hot counters.
static PUSH: Aligned<AtomicUsize> = Aligned(AtomicUsize::new(0));

const DEFERRED: usize = 0;
const PUSHED: usize = 1;
const EARLY: usize = 2;
const WAITED_FRAMES: usize = 3;
/// Host slots made null while their slot waits here: of texture and other
/// views (must be 0: `crate::texevents::freed_held` keeps a registry
/// texture's), of buffer views (the draws' pass over the buffer views picked
/// by index, `crate::draw`, looks at a freed one again and makes it null).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
const NULLED_WAITING: usize = 4;
const COUNTS: usize = 6;
static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static MOST: AtomicU64 = AtomicU64::new(0);
static EARLY_SAID: AtomicU64 = AtomicU64::new(0);
/// Diagnostics: the slots in [`QUEUE`], by their record's address, for
/// [`nulled`].
#[cfg(feature = "diagnostics")]
static WAITING: Mutex<Option<std::collections::HashSet<u64>>> = Mutex::new(None);

/// Diagnostics: whether the slot at `slot` (its record's address) waits
/// here for its push.
#[cfg(feature = "diagnostics")]
pub(crate) fn waits(slot: u64) -> bool {
    WAITING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .is_some_and(|waiting| waiting.contains(&slot))
}

/// The detour is placed: `push` is `desc_view_pool_free` as it was.
pub fn placed(push: usize) {
    PUSH.store(push, Relaxed);
}

/// The title freed the view slot at `slot` (its record's address), and the
/// layer has been told: the record reads as no view from here on, and the
/// slot goes back to the title's pool when no list in flight can name it
/// (module comment). The slots that can go back now do.
pub fn defer(slot: u64) {
    descriptor::invalidate_record(slot);
    FRAME[DEFERRED].fetch_add(1, Relaxed);
    #[cfg(feature = "diagnostics")]
    WAITING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get_or_insert_with(Default::default)
        .insert(slot);
    let push = PUSH.load(Relaxed);
    let (prepared, early, waited_frames) = {
        let mut queue = QUEUE.lock().unwrap_or_else(|error| error.into_inner());
        let frame = frame::current();
        queue.push(slot, frame);
        MOST.fetch_max(queue.entries.len() as u64, Relaxed);
        let output = if push != 0 {
            let (started, finished) = (host::started(), host::finished());
            queue.take_ready_bounded(frame, started, finished, DEFER_DRAIN_CAP)
        } else {
            (Vec::new(), 0, 0)
        };
        HAS_WAITING.store(!queue.entries.is_empty(), Release);
        output
    };
    if push != 0 {
        finish_send(push, prepared, early, waited_frames);
    }
}

/// Pushes the slots whose wait is over (module comment), each after the
/// layer's hold on its host slot is ended; from [`defer`] and once a
/// submission (`Host::submit`). The holds are ended outside the queue's
/// lock: ending one takes the registry's lock and makes the host slot.
pub(crate) fn send() {
    let push = PUSH.load(Relaxed);
    if push == 0 || !HAS_WAITING.load(Acquire) {
        return;
    }
    let (prepared, early, waited_frames) = {
        let mut queue = QUEUE.lock().unwrap_or_else(|error| error.into_inner());
        if queue.entries.is_empty() {
            HAS_WAITING.store(false, Release);
            return;
        }
        let frame = frame::current();
        let (started, finished) = (host::started(), host::finished());
        let ready_bounded = queue.take_ready_bounded(frame, started, finished, SEND_DRAIN_CAP);
        if queue.entries.is_empty() {
            HAS_WAITING.store(false, Release);
        }
        ready_bounded
    };
    finish_send(push, prepared, early, waited_frames);
}

fn finish_send(push: usize, prepared: Vec<u64>, early: u64, waited_frames: u64) {
    if waited_frames > 0 {
        FRAME[WAITED_FRAMES].fetch_add(waited_frames, Relaxed);
    }
    if early > 0 {
        FRAME[EARLY].fetch_add(early, Relaxed);
        if EARLY_SAID.swap(1, Relaxed) == 0 {
            tracing::warn!(
                "freed view slots: more than {LIMIT} wait to go back to the title's pool; the oldest go back before \
                 their lists have finished (said once; counted in the periodic line)"
            );
        }
    }
    if prepared.is_empty() {
        return;
    }
    FRAME[PUSHED].fetch_add(prepared.len() as u64, Relaxed);
    #[cfg(feature = "diagnostics")]
    if let Some(waiting) = WAITING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_mut()
    {
        for &slot in &prepared {
            waiting.remove(&slot);
        }
    }
    // SAFETY: `desc_view_pool_free(slot)` as it was, for a slot the title
    // freed and nothing has taken since; a compare-and-exchange loop on the
    // pool's list, on any thread.
    let push: extern "system" fn(u64) -> u64 = unsafe { mem::transmute(push) };
    for slot in prepared {
        // Before the push: once the pool has the slot, a view written there
        // on another thread is made at once and must find no hold.
        texevents::slot_returning(slot);
        descriptor::view_slot_returning(slot);
        // The original push stores the link over the tag. Bracket it too,
        // without holding the stripe while notifying host slot users above.
        let _writing = descriptor::writing(slot);
        push(slot);
    }
}

/// Diagnostics: the host slot of the title slot at `handle` was made null;
/// `buffer`: it held a buffer view. Counted if the slot waits here; of
/// texture and other views, counted by `what` it showed (the texture's
/// description) for the periodic line, and the first [`SAID`] since the
/// start or the title's last frame reset ([`frame_reset`]) said with `how`
/// (who made it null). What it showed, if it was so counted.
#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
pub(crate) fn nulled(
    handle: u64,
    buffer: bool,
    what: impl FnOnce() -> String,
    how: impl FnOnce() -> String,
) -> Option<String> {
    #[cfg(feature = "diagnostics")]
    if PUSH.load(Relaxed) != 0
        && WAITING
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .is_some_and(|waiting| waiting.contains(&handle))
    {
        FRAME[NULLED_WAITING + usize::from(buffer)].fetch_add(1, Relaxed);
        if !buffer {
            let what = what();
            if NULLED_SAID.fetch_add(1, Relaxed) < SAID {
                tracing::trace!(
                    "freed view slots: the host slot of {handle:#x} made null while the slot is held back: it showed \
                     {what}; {} (frame {})",
                    how(),
                    crate::frame::current()
                );
            }
            *NULLED_BY
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get_or_insert_with(Default::default)
                .entry(what.clone())
                .or_insert(0) += 1;
            return Some(what);
        }
    }
    None
}

/// The title's frame reset begins (`crate::dlss::resetting`): diagnostics
/// builds say the next [`SAID`] nulls of [`nulled`] again, those of what the
/// reset releases.
pub(crate) fn frame_reset() {
    #[cfg(feature = "diagnostics")]
    {
        NULLED_SAID.store(0, Relaxed);
        tracing::debug!(
            "freed view slots: the title's frame reset begins (frame {})",
            crate::frame::current()
        );
    }
}

/// The nulls [`nulled`] says at most, from the start and from each frame
/// reset.
#[cfg(feature = "diagnostics")]
const SAID: u64 = 200;
#[cfg(feature = "diagnostics")]
static NULLED_SAID: AtomicU64 = AtomicU64::new(0);
/// Since the last line: the nulls [`nulled`] counted of texture and other
/// views, by what the slot showed.
#[cfg(feature = "diagnostics")]
static NULLED_BY: Mutex<Option<std::collections::HashMap<String, u64>>> = Mutex::new(None);

/// The periodic line (diagnostics builds): per frame, the frees held back
/// and the slots pushed, how long they waited, those pushed early for the
/// limit (must be 0), and the host slots made null while they waited
/// ([`nulled`]), then those of texture and other views by what they showed.
pub(crate) fn line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64);
        let waiting = QUEUE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entries
            .len();
        if c[DEFERRED] > 0.0 || waiting > 0 {
            tracing::debug!(
                "freed view slots per frame: {:.1} held back from the title's pool, {:.1} given back (after {:.1} frames \
                 on average), {:.2} given back early for the limit of {LIMIT} waiting (expected 0); host slots made \
                 null while their slot was held back: of texture and other views {:.2} (expected 0), of buffer views \
                 {:.2}; now {waiting} wait, the most since the start {}",
                c[DEFERRED] / frames,
                c[PUSHED] / frames,
                if c[PUSHED] > 0.0 {
                    c[WAITED_FRAMES] / c[PUSHED]
                } else {
                    0.0
                },
                c[EARLY] / frames,
                c[NULLED_WAITING] / frames,
                c[NULLED_WAITING + 1] / frames,
                MOST.load(Relaxed),
            );
        }
        let by = NULLED_BY
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .unwrap_or_default();
        if !by.is_empty() {
            let mut by: Vec<(String, u64)> = by.into_iter().collect();
            by.sort_unstable_by(|first, second| {
                second.1.cmp(&first.1).then_with(|| first.0.cmp(&second.0))
            });
            let kinds = by.len();
            let most: Vec<String> = by
                .iter()
                .take(16)
                .map(|(subject, n)| format!("{n} of {subject}"))
                .collect();
            tracing::debug!(
                "freed view slots: host slots of texture and other views made null while held back since the last \
                 line, by what they showed ({kinds} kinds, the 16 most): {}",
                most.join("; ")
            );
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ref_take_ready(
        waitings: &mut VecDeque<Waiting>,
        frame: u64,
        started: u64,
        finished: u64,
    ) -> (Vec<u64>, u64, u64) {
        if waitings.is_empty() {
            return (Vec::new(), 0, 0);
        }
        for waiting in waitings.iter_mut() {
            if waiting.stamp != 0 {
                continue;
            }
            if frame < waiting.frame.saturating_add(FRAMES) {
                break;
            }
            waiting.stamp = started.max(1);
        }
        let mut prepared = Vec::new();
        let mut early = 0u64;
        let mut waited_frames = 0u64;
        while let Some(w) = waitings.front() {
            let over = waitings.len() > LIMIT;
            if !over && (w.stamp == 0 || finished < w.stamp) {
                break;
            }
            early += u64::from(over && (w.stamp == 0 || finished < w.stamp));
            waited_frames += frame.saturating_sub(w.frame);
            prepared.push(w.slot);
            waitings.pop_front();
        }
        (prepared, early, waited_frames)
    }

    #[test]
    fn queue_stamp_cursor_matches_full_scan_and_limit_eviction() {
        let mut fast = Queue::new();
        let mut reference: VecDeque<Waiting> = VecDeque::new();
        let mut slot = 0x1000u64;
        let mut frame = 1u64;
        let mut started = 1u64;
        let mut finished = 0u64;

        let check_invariant = |queue: &Queue, waitings: &VecDeque<Waiting>| {
            assert_eq!(queue.entries.len(), waitings.len());
            assert!(queue.stamped <= queue.entries.len());
            for (this_index, (record, waiting)) in
                queue.entries.iter().zip(waitings.iter()).enumerate()
            {
                assert_eq!(
                    (record.slot, record.frame, record.stamp),
                    (waiting.slot, waiting.frame, waiting.stamp)
                );
                if this_index < queue.stamped {
                    assert_ne!(record.stamp, 0, "prefix index {this_index} must be stamped");
                } else {
                    assert_eq!(
                        record.stamp, 0,
                        "suffix index {this_index} must be unstamped"
                    );
                }
            }
        };

        // Steady-state frames with staggered submissions & finishes.
        for step in 0..400u64 {
            if step % 20 == 0 {
                frame += 1;
            }
            if step % 7 == 0 {
                started += 1;
            }
            if step % 11 == 0 && finished < started {
                finished += 1;
            }
            for _ in 0..5 {
                slot += 0x20;
                fast.push(slot, frame);
                reference.push_back(Waiting {
                    slot,
                    frame,
                    stamp: 0,
                });
                let prepared = fast.take_ready(frame, started, finished);
                let exp = ref_take_ready(&mut reference, frame, started, finished);
                assert_eq!(prepared, exp);
                check_invariant(&fast, &reference);
            }
        }

        // Drain everything.
        frame += FRAMES + 1;
        started += 1;
        finished = started;
        let prepared = fast.take_ready(frame, started, finished);
        let exp = ref_take_ready(&mut reference, frame, started, finished);
        assert_eq!(prepared, exp);
        assert!(fast.entries.is_empty());
        assert_eq!(fast.stamped, 0);

        // Exceed LIMIT while stamped == 0 (all unstamped -> early eviction must not underflow stamped).
        for _ in 0..=LIMIT + 10 {
            slot += 0x20;
            fast.push(slot, frame);
            reference.push_back(Waiting {
                slot,
                frame,
                stamp: 0,
            });
        }
        let prepared = fast.take_ready(frame, started, finished);
        let exp = ref_take_ready(&mut reference, frame, started, finished);
        assert_eq!(prepared, exp);
        assert_eq!(prepared.1, 11);
        assert_eq!(fast.stamped, 0);
        check_invariant(&fast, &reference);

        // Exceed LIMIT with a mix of stamped (unfinished) and unstamped entries.
        frame += FRAMES;
        started += 10;
        let prepared = fast.take_ready(frame, started, finished);
        let exp = ref_take_ready(&mut reference, frame, started, finished);
        assert_eq!(prepared, exp);
        assert_eq!(fast.stamped, LIMIT);
        for _ in 0..5 {
            slot += 0x20;
            fast.push(slot, frame);
            reference.push_back(Waiting {
                slot,
                frame,
                stamp: 0,
            });
        }
        let prepared = fast.take_ready(frame, started, finished);
        let exp = ref_take_ready(&mut reference, frame, started, finished);
        assert_eq!(prepared, exp);
        assert_eq!(prepared.1, 5);
        assert_eq!(fast.stamped, LIMIT - 5);
        check_invariant(&fast, &reference);
    }

    #[test]
    fn take_ready_bounded_spreads_burst_and_bypasses_cap_over_limit() {
        let mut queue = Queue::new();
        let burst = 2_800usize;
        for index in 0..burst {
            queue.push(0x1000 + (index as u64) * 0x20, 1);
        }
        // Frame 1 + FRAMES (=4) stamps all 2,800 entries; once finished >= stamp,
        // bounded calls drain strictly in FIFO order without exceeding the cap.
        let (first_defer, early, _) = queue.take_ready_bounded(4, 10, 10, DEFER_DRAIN_CAP);
        assert_eq!(early, 0);
        assert_eq!(first_defer.len(), DEFER_DRAIN_CAP);
        assert_eq!(queue.entries.len(), burst - DEFER_DRAIN_CAP);
        assert_eq!(queue.stamped, queue.entries.len());

        let (first_send, early, _) = queue.take_ready_bounded(4, 10, 10, SEND_DRAIN_CAP);
        assert_eq!(early, 0);
        assert_eq!(first_send.len(), SEND_DRAIN_CAP);
        assert_eq!(
            queue.entries.len(),
            burst - DEFER_DRAIN_CAP - SEND_DRAIN_CAP
        );
        assert_eq!(queue.stamped, queue.entries.len());

        let mut drained = Vec::with_capacity(burst);
        drained.extend(first_defer);
        drained.extend(first_send);
        while !queue.entries.is_empty() {
            let (batch, early, _) = queue.take_ready_bounded(4, 10, 10, SEND_DRAIN_CAP);
            assert_eq!(early, 0);
            assert!(!batch.is_empty() && batch.len() <= SEND_DRAIN_CAP);
            drained.extend(batch);
            assert_eq!(queue.stamped, queue.entries.len());
        }
        assert_eq!(drained.len(), burst);
        for (index, &slot) in drained.iter().enumerate() {
            assert_eq!(slot, 0x1000 + (index as u64) * 0x20);
        }

        // Overflow above LIMIT bypasses the normal cap immediately so the pool cannot starve.
        for index in 0..(LIMIT + 17) {
            queue.push(0x10_0000 + (index as u64) * 0x20, 10);
        }
        let (overflow, early, _) = queue.take_ready_bounded(10, 20, 20, DEFER_DRAIN_CAP);
        assert_eq!(overflow.len(), 17);
        assert_eq!(early, 17);
        assert_eq!(queue.entries.len(), LIMIT);
        assert_eq!(queue.stamped, 0);
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_slotfree_cursor_vs_full_scan() {
        use std::time::Instant;

        // Driven run: ~2,800 frees/frame x 3+ frames queued (~8,400 entries, first 2,800 stamped waiting on GPU finish).
        let mut fast = Queue::new();
        let mut waitings: VecDeque<Waiting> = VecDeque::new();
        for index in 1..=4u64 {
            for this_index in 0..2_800u64 {
                let s = (index << 20) + this_index * 32;
                fast.push(s, index);
                waitings.push_back(Waiting {
                    slot: s,
                    frame: index,
                    stamp: 0,
                });
            }
        }
        // Frame 4: frame-1 entries get stamped with stamp=10 (still in flight, finished=9).
        let _ = fast.take_ready(4, 10, 9);
        let _ = ref_take_ready(&mut waitings, 4, 10, 9);

        let defers = 2_800u64;
        let t0 = Instant::now();
        for index in 0..defers {
            let s = (5u64 << 20) + index * 32;
            waitings.push_back(Waiting {
                slot: s,
                frame: 4,
                stamp: 0,
            });
            let (prepared, _, _) = ref_take_ready(&mut waitings, 4, 10, 9);
            std::hint::black_box(prepared);
        }
        let old_dt = t0.elapsed();

        let t1 = Instant::now();
        for index in 0..defers {
            let s = (5u64 << 20) + index * 32;
            fast.push(s, 4);
            let (prepared, _, _) = fast.take_ready(4, 10, 9);
            std::hint::black_box(prepared);
        }
        let new_dt = t1.elapsed();

        eprintln!(
            "{defers} defers in one frame (2,800 stamped + 8,400 queued): old(O(N^2) rescan)={:.3} ms -> new(O(1) cursor)={:.3} ms, speedup={:.1}x",
            old_dt.as_secs_f64() * 1e3,
            new_dt.as_secs_f64() * 1e3,
            old_dt.as_secs_f64() / new_dt.as_secs_f64(),
        );
    }
}
