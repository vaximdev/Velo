use super::slow_submit;
use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::panic;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::Builder;
use std::time::Duration;

pub(super) type Payload = Box<dyn Any + Send>;
const BATCH: usize = 64;
const HIGH_WATER: usize = 4096;
const BYTE_WATERMARK: u128 = 64 * 1024 * 1024;
// Zero is used for opaque batches that can hold buffers or slabs. Charge
// one allocation-granularity unit per payload when its size is unknown.
const UNKNOWN_PAYLOAD_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Backlog {
    pub(super) ready_bytes: u128,
    pub(super) unresolved_bytes: u128,
    pub(super) estimated_bytes: u128,
}

#[derive(Default)]
struct Submission {
    bytes: u128,
    items: VecDeque<(usize, bool, Payload)>,
}

#[derive(Default)]
struct Pending {
    finished: u64,
    dropping: bool,
    queued: usize,
    ready_items: usize,
    ready_bytes: u128,
    queued_bytes: u128,
    estimated_bytes: u128,
    by_submission: BTreeMap<u64, Submission>,
}

impl Pending {
    fn ready(&self) -> bool {
        self.ready_items != 0
    }

    fn under_pressure(&self) -> bool {
        self.ready_items >= HIGH_WATER || self.ready_bytes >= BYTE_WATERMARK
    }

    fn defer(&mut self, location: u64, raw_bytes: usize, payload: Payload) -> bool {
        // Already-ready arrivals join the newest ready stamp, so a steady
        // stream of immediate releases cannot starve an older stamp.
        let location = location.max(self.finished);
        let estimated = raw_bytes == 0;
        let raw_bytes = if estimated {
            UNKNOWN_PAYLOAD_BYTES
        } else {
            raw_bytes
        };
        let submission = self.by_submission.entry(location).or_default();
        submission.items.push_back((raw_bytes, estimated, payload));
        submission.bytes += raw_bytes as u128;
        self.queued_bytes += raw_bytes as u128;
        if estimated {
            self.estimated_bytes += raw_bytes as u128;
        }
        self.queued += 1;
        if location == self.finished {
            self.ready_items += 1;
            self.ready_bytes += raw_bytes as u128;
            true
        } else {
            false
        }
    }

    fn complete(&mut self, location: u64) {
        if location <= self.finished {
            return;
        }
        use std::ops::Bound::{Excluded, Included};

        // Count only newly completed stamps, using their existing totals.
        // The worker remains responsible for moving and dropping payloads.
        for (_, submission) in self
            .by_submission
            .range((Excluded(self.finished), Included(location)))
        {
            self.ready_items += submission.items.len();
            self.ready_bytes += submission.bytes;
        }
        self.finished = location;
    }

    fn take_ready(&mut self, batch: &mut Vec<Payload>) {
        while batch.len() < BATCH
            && let Some(mut record) = self.by_submission.first_entry()
            && *record.key() <= self.finished
        {
            let submission = record.get_mut();
            let take = submission.items.len().min(BATCH - batch.len());
            for (raw_bytes, estimated, item) in submission.items.drain(..take) {
                submission.bytes -= raw_bytes as u128;
                self.ready_bytes -= raw_bytes as u128;
                self.queued_bytes -= raw_bytes as u128;
                if estimated {
                    self.estimated_bytes -= raw_bytes as u128;
                }
                batch.push(item);
            }
            self.queued -= take;
            self.ready_items -= take;
            if submission.items.is_empty() {
                record.remove();
            }
        }
    }

    fn backlog(&self) -> Backlog {
        Backlog {
            ready_bytes: self.ready_bytes,
            unresolved_bytes: self.queued_bytes - self.ready_bytes,
            estimated_bytes: self.estimated_bytes,
        }
    }
}

/// A completed fence advances a watermark. The submitter never moves or
/// destroys a batch; the worker takes at most 64 objects under the queue lock
/// and destroys them after releasing it. A partially drained stamp stays
/// ready even if there are no more submissions or completion notifications.
#[derive(Default)]
pub(super) struct Reaper {
    pending: Mutex<Pending>,
    changed: Condvar,
    pressure: AtomicBool,
}

impl Reaper {
    #[inline(never)]
    pub(super) fn start() -> Option<Arc<Self>> {
        let reaper = Arc::new(Self::default());
        let reader = reaper.clone();
        Builder::new()
            .name("velo-completion-reap".into())
            .spawn(move || reader.run())
            .inspect_err(|error| tracing::warn!(%error, "submit: completion reaper unavailable"))
            .ok()?;
        Some(reaper)
    }

    #[inline(never)]
    pub(super) fn defer(&self, location: u64, raw_bytes: usize, payload: Payload) {
        let mut waiting = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if waiting.defer(location, raw_bytes, payload) {
            self.pressure
                .store(waiting.under_pressure(), Ordering::Relaxed);
            self.changed.notify_all();
        }
    }

    #[inline(never)]
    pub(super) fn defer_batch(
        &self,
        location: u64,
        items: impl IntoIterator<Item = (usize, Payload)>,
    ) -> usize {
        let mut iter = items.into_iter().peekable();
        if iter.peek().is_none() {
            return 0;
        }
        let mut waiting = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut total = 0usize;
        let mut any_ready = false;
        for (raw_bytes, item) in iter {
            if waiting.defer(location, raw_bytes, item) {
                any_ready = true;
            }
            total += 1;
        }
        if any_ready {
            self.pressure
                .store(waiting.under_pressure(), Ordering::Relaxed);
            self.changed.notify_all();
        }
        total
    }

    #[inline(never)]
    pub(super) fn complete(&self, location: u64) {
        let mut waiting = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        waiting.complete(location);
        if waiting.ready() {
            self.pressure
                .store(waiting.under_pressure(), Ordering::Relaxed);
            self.changed.notify_all();
        }
    }

    pub(super) fn waiting(&self) -> usize {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pending.queued
    }

    pub(super) fn backlog(&self) -> Backlog {
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .backlog()
    }

    /// Called before the global submission lock. A large backlog of completed
    /// objects slows producers without making a sender destroy them. Work
    /// waiting on an uncompleted stamp never gates submission.
    #[inline(never)]
    pub(super) fn wait_for_room(&self, on_pressure: impl FnOnce()) {
        if !self.pressure.load(Ordering::Relaxed) {
            return;
        }
        on_pressure();
        let waiting = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        drop(
            self.changed
                .wait_while(waiting, |p| p.under_pressure())
                .unwrap_or_else(|error| error.into_inner()),
        );
    }

    pub(super) fn flush_ready(&self, allowance: Duration) -> bool {
        let waiting = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (waiting, _) = self
            .changed
            .wait_timeout_while(waiting, allowance, |p| p.ready() || p.dropping)
            .unwrap_or_else(|error| error.into_inner());
        !waiting.ready() && !waiting.dropping
    }

    fn run(&self) {
        let mut batch = Vec::with_capacity(BATCH);
        let mut waiting = self
            .pending
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        loop {
            waiting = self
                .changed
                .wait_while(waiting, |p| !p.ready())
                .unwrap_or_else(|this_error| this_error.into_inner());
            let was_full = waiting.under_pressure();
            waiting.take_ready(&mut batch);
            waiting.dropping = true;
            if was_full && !waiting.under_pressure() {
                self.pressure.store(false, Ordering::Relaxed);
                self.changed.notify_all();
            }
            drop(waiting);
            let started = slow_submit::info_start();
            for item in batch.drain(..) {
                if panic::catch_unwind(AssertUnwindSafe(|| drop(item))).is_err() {
                    tracing::error!("submit: a completed resource panicked during release");
                }
            }
            slow_submit::record_worker_reap(started);
            waiting = self
                .pending
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner());
            waiting.dropping = false;
            if !waiting.ready() {
                self.changed.notify_all();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    struct CountDrop(Arc<AtomicUsize>);

    impl Drop for CountDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Relaxed);
        }
    }

    #[test]
    fn reaps_multiple_batches_with_one_completion_and_accepts_already_finished_work() {
        let reaper = Reaper::start().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        for timestamp in std::iter::repeat_n(2, BATCH * 3 + 1).chain([3]) {
            reaper.defer(timestamp, 0, Box::new(CountDrop(drops.clone())));
        }
        reaper.complete(1);
        assert_eq!(drops.load(Relaxed), 0);
        reaper.complete(2);
        assert!(reaper.flush_ready(Duration::from_secs(5)));
        assert_eq!(drops.load(Relaxed), BATCH * 3 + 1);
        reaper.defer(1, 0, Box::new(CountDrop(drops.clone())));
        reaper.complete(1);
        assert!(reaper.flush_ready(Duration::from_secs(5)));
        assert_eq!(drops.load(Relaxed), BATCH * 3 + 2);
        reaper.complete(3);
        assert!(reaper.flush_ready(Duration::from_secs(5)));
        assert_eq!(drops.load(Relaxed), BATCH * 3 + 3);
        assert_eq!(reaper.waiting(), 0);
    }

    #[test]
    fn batch_size_is_bounded_even_if_a_single_stamp_fills_all_batches() {
        let queued = BATCH * 2 + 1;
        let mut waiting = Pending::default();
        for index in 0..queued {
            waiting.defer(0, 0, Box::new(index));
        }
        let mut batch = Vec::new();
        for expected in [BATCH, BATCH, 1] {
            waiting.take_ready(&mut batch);
            assert_eq!(batch.len(), expected);
            batch.clear();
        }
        assert!(!waiting.ready());
    }

    #[test]
    fn backpressure_counts_only_completed_items_and_charges_unknown_bytes() {
        let mut waiting = Pending::default();
        let raw_bytes = BYTE_WATERMARK as usize;
        let unknown_to_fill = raw_bytes / UNKNOWN_PAYLOAD_BYTES;
        assert!(unknown_to_fill < HIGH_WATER);
        waiting.defer(1, 0, Box::new(()));
        waiting.defer(2, raw_bytes, Box::new(()));
        for _ in 0..unknown_to_fill {
            waiting.defer(3, 0, Box::new(()));
        }
        assert!(!waiting.under_pressure());
        assert_eq!(
            waiting.backlog().unresolved_bytes,
            BYTE_WATERMARK * 2 + UNKNOWN_PAYLOAD_BYTES as u128
        );

        waiting.complete(1);
        assert!(waiting.ready());
        assert!(!waiting.under_pressure());
        waiting.complete(2);
        assert!(waiting.under_pressure());

        let mut batch = Vec::new();
        waiting.take_ready(&mut batch);
        assert_eq!(batch.len(), 2);
        assert!(!waiting.ready());
        assert!(!waiting.under_pressure());

        waiting.complete(3);
        waiting.complete(2);
        waiting.complete(3);
        assert!(waiting.under_pressure());
        assert_eq!(waiting.ready_items, unknown_to_fill);
        assert_eq!(waiting.backlog().ready_bytes, BYTE_WATERMARK);
        assert_eq!(waiting.backlog().estimated_bytes, BYTE_WATERMARK);
        assert_eq!(waiting.backlog().unresolved_bytes, 0);
        batch.clear();
        waiting.take_ready(&mut batch);
        assert_eq!(batch.len(), BATCH);
        assert_eq!(waiting.ready_items, unknown_to_fill - BATCH);
        assert_eq!(
            waiting.backlog().estimated_bytes,
            BYTE_WATERMARK - (BATCH * UNKNOWN_PAYLOAD_BYTES) as u128
        );
        assert!(!waiting.under_pressure());
    }

    #[test]
    fn immediate_arrivals_do_not_jump_a_completed_submission() {
        let reaper = Reaper::default();
        reaper.defer(1, 0, Box::new(1u32));
        reaper.defer(2, 0, Box::new(2u32));
        reaper.complete(2);
        reaper.defer(0, 0, Box::new(3u32));
        let mut batch = Vec::new();
        reaper.pending.lock().unwrap().take_ready(&mut batch);
        let order: Vec<u32> = batch
            .into_iter()
            .map(|item| *item.downcast::<u32>().unwrap())
            .collect();
        assert_eq!(order, [1, 2, 3]);
    }

    #[test]
    fn unwinding_one_payload_does_not_strand_the_rest() {
        struct PanicOnDrop;
        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                panic!("fixture retirement panic");
            }
        }
        let reaper = Reaper::start().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        reaper.defer(1, 0, Box::new(PanicOnDrop));
        reaper.defer(1, 0, Box::new(CountDrop(drops.clone())));
        reaper.complete(1);
        assert!(reaper.flush_ready(Duration::from_secs(5)));
        assert_eq!(drops.load(Relaxed), 1);
    }

    #[test]
    fn defer_batch_enqueues_all_under_one_lock_and_tracks_bytes_and_pressure() {
        let reaper = Reaper::start().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let n = BATCH * 2 + 7;
        let enqueued = reaper.defer_batch(
            5,
            (0..n).map(|_| (1024usize, Box::new(CountDrop(drops.clone())) as Payload)),
        );
        assert_eq!(enqueued, n);
        assert_eq!(reaper.waiting(), n);
        assert_eq!(drops.load(Relaxed), 0);

        // Empty batch is a no-op.
        assert_eq!(reaper.defer_batch(5, std::iter::empty()), 0);
        assert_eq!(reaper.waiting(), n);

        reaper.complete(5);
        assert!(reaper.flush_ready(Duration::from_secs(5)));
        assert_eq!(drops.load(Relaxed), n);
        assert_eq!(reaper.waiting(), 0);
    }
}
