use super::READ_SPINS;
use super::READ_YIELDS_WAIT;
use super::Stripe;
use super::TEST_BEFORE_WAIT;
use super::TEST_WAIT_ON_ADDR;
use super::VIEW_TAG;
use super::read_record_on_stripe;
use super::store_words;
use std::cell::{Cell, RefCell};
use std::hint;
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::Duration;

#[derive(Debug, PartialEq)]
enum Step {
    Yielded {
        spins: u32,
    },
    Slept {
        spins: u32,
        duration: Duration,
    },
    WaitReset {
        spins: u32,
        backoff: u32,
        yields: u32,
    },
    FirstHalf,
    Copied,
}

thread_local! {
    static CHECK_FIRST_HALF: Cell<bool> = const { Cell::new(false) };
    static SPINS: Cell<u32> = const { Cell::new(0) };
    static STEPS: RefCell<Option<Sender<(Step, Sender<()>)>>> = const { RefCell::new(None) };
}

// Only the instrumented reader pauses. Dropping the reply lets it continue.
fn pause_at(step: Step) {
    STEPS.with_borrow(|steps| {
        if let Some(steps) = steps {
            let (resume, wait) = channel();
            if steps.send((step, resume)).is_ok() {
                let _ = wait.recv();
            }
        }
    });
}

pub(super) fn spin_loop() {
    hint::spin_loop();
    SPINS.set(SPINS.get().saturating_add(1));
}

pub(super) fn yield_now() {
    thread::yield_now();
    pause_at(Step::Yielded {
        spins: SPINS.replace(0),
    });
}

pub(super) fn sleep(duration: Duration) {
    thread::sleep(duration);
    pause_at(Step::Slept {
        spins: SPINS.replace(0),
        duration,
    });
}

pub(super) fn after_wait_reset(spins: u32, backoff: u32, yields: u32) {
    pause_at(Step::WaitReset {
        spins,
        backoff,
        yields,
    });
}

pub(super) fn check_wait_reset(raw_handle: u64) {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

    let stripe = Stripe {
        sequence: AtomicU64::new(0),
        waiters: AtomicU32::new(0),
    };
    thread::scope(|scope| {
        let stripe = &stripe;
        let (steps, events) = channel();
        let (before_wait, waiting) = channel();
        let writer = stripe.write();
        let reader = scope.spawn(move || {
            TEST_WAIT_ON_ADDR.set(Some(true));
            TEST_BEFORE_WAIT.with(|c| *c.borrow_mut() = Some(before_wait));
            STEPS.set(Some(steps));
            read_record_on_stripe::<8>(raw_handle, true, stripe)
        });

        let following = || {
            events
                .recv_timeout(Duration::from_secs(5))
                .expect("reader checkpoint")
        };
        for _ in 0..READ_YIELDS_WAIT {
            let (step, resume) = following();
            assert!(matches!(step, Step::Yielded { .. }));
            drop(resume);
        }
        let resume = waiting
            .recv_timeout(Duration::from_secs(5))
            .expect("first address wait");
        assert_eq!(stripe.waiters.load(SeqCst), 1);
        drop(writer);
        // The reader calls WaitOnAddress with the previous odd sequence
        // while this writer holds the next one.
        let writer = stripe.write();
        drop(resume);
        let (step, resume) = following();
        assert_eq!(
            step,
            Step::WaitReset {
                spins: READ_SPINS,
                backoff: 1,
                yields: READ_YIELDS_WAIT
            }
        );
        let expected = [VIEW_TAG, 9, 9, 9, 9, 9, 9, 9];
        // SAFETY: the live, aligned slot is exclusively held on this stripe.
        unsafe { store_words(raw_handle, expected) };
        drop(writer);
        drop(events);
        drop(resume);
        assert_eq!(reader.join().unwrap(), expected);
    });
}

pub(super) fn after_first_half() {
    if CHECK_FIRST_HALF.get() {
        pause_at(Step::FirstHalf);
    }
}

pub(super) fn read_words<const N: usize>(raw_handle: u64) -> [u32; N] {
    let data_words = super::read_words(raw_handle);
    pause_at(Step::Copied);
    data_words
}

#[test]
fn contended_reader_retries_until_the_record_is_published() {
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let record = &raw mut slot.0;
    let raw_handle = record as u64;
    let first = [1; 8];
    let latest = [2; 8];

    thread::scope(|scope| {
        let (steps, events) = channel();
        let following = || {
            events
                .recv_timeout(Duration::from_secs(10))
                .expect("reader did not reach checkpoint")
        };
        let writer = super::writing(raw_handle);
        // SAFETY: this aligned slot outlives the reader; it has not started yet.
        unsafe { store_words(raw_handle, [first[0]]) };
        let reader = scope.spawn(move || {
            TEST_WAIT_ON_ADDR.set(Some(false));
            STEPS.set(Some(steps));
            super::read_record_with_mode::<8>(raw_handle, false)
        });

        let (step, resume) = following();
        assert_eq!(
            step,
            Step::Slept {
                spins: READ_SPINS,
                duration: Duration::from_millis(1)
            }
        );
        // SAFETY: the reader is paused after sleeping. Finish the partial record.
        unsafe { store_words(raw_handle, first) };
        drop(writer);
        drop(resume);

        // Other tests may briefly write a different slot in the same stripe.
        let resume = loop {
            let (step, resume) = following();
            if step == Step::Copied {
                break resume;
            }
        };
        let writer = super::writing(raw_handle);
        // SAFETY: the reader copied the first record and is paused before validation.
        unsafe { store_words(raw_handle, latest) };
        drop(writer);
        drop(events);
        drop(resume);
        assert_eq!(reader.join().unwrap(), latest);
    });
}

#[test]
fn yield_mode_yields_before_sleeping_and_still_falls_back_to_sleep() {
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let record = &raw mut slot.0;
    let raw_handle = record as u64;
    let expected = [7; 8];

    let before_statistics = super::read_record_stats();
    thread::scope(|scope| {
        let (steps, events) = channel();
        let following = || {
            events
                .recv_timeout(Duration::from_secs(10))
                .expect("reader did not reach checkpoint")
        };
        let writer = super::writing(raw_handle);
        let reader = scope.spawn(move || {
            TEST_WAIT_ON_ADDR.set(Some(false));
            STEPS.set(Some(steps));
            super::read_record_with_mode::<8>(raw_handle, true)
        });

        // First yield arrives right after initial READ_SPINS.
        let (step, resume) = following();
        assert_eq!(step, Step::Yielded { spins: READ_SPINS });
        drop(resume);

        // Remaining READ_YIELDS - 1 yields each follow READ_YIELD_SPINS pauses.
        for _ in 1..super::READ_YIELDS {
            let (step, resume) = following();
            assert_eq!(
                step,
                Step::Yielded {
                    spins: super::READ_YIELD_SPINS
                }
            );
            drop(resume);
        }

        // After exhausting bounded yields, falls back to 1 ms sleep (writer progress preserved).
        let (step, resume) = following();
        assert_eq!(
            step,
            Step::Slept {
                spins: super::READ_YIELD_SPINS,
                duration: Duration::from_millis(1)
            }
        );
        // SAFETY: writer holds the stripe lock; reader is paused after sleep.
        unsafe { store_words(raw_handle, expected) };
        drop(writer);
        drop(resume);

        while let Ok((step, resume)) = events.recv_timeout(Duration::from_millis(50)) {
            drop(resume);
            if step == Step::Copied {
                break;
            }
        }
        assert_eq!(reader.join().unwrap(), expected);
    });

    let after_statistics = super::read_record_stats();
    assert!(
        after_statistics[0] > before_statistics[0],
        "spins counter must advance"
    );
    assert!(
        after_statistics[1] >= before_statistics[1] + u64::from(super::READ_YIELDS),
        "yields counter must advance"
    );
    assert!(
        after_statistics[2] >= before_statistics[2] + 1,
        "sleeps counter must advance"
    );
}

#[test]
fn stripe_hash_disperses_page_aligned_and_sequential_slots_and_resets_after_sleep() {
    use std::collections::HashSet;
    let base = 0x0000_0200_1000_0000u64;
    // 64 consecutive boundaries across 32B, 2 KiB, 4 KiB, 64 KiB, and 2 MiB strides previously aliased to 1 stripe.
    for stride in [32u64, 2048, 4096, 65536, 2 * 1024 * 1024] {
        let distinct: HashSet<usize> = (0..64u64)
            .map(|index| super::stripe_index(base + index * stride))
            .collect();
        assert!(
            distinct.len() >= 56,
            "stride {stride} collapsed into only {} stripes out of 64 probes",
            distinct.len()
        );
        let fast_distinct: HashSet<usize> = (0..64u64)
            .map(|index| super::fast_stripe_index(base + index * stride))
            .collect();
        assert!(
            fast_distinct.len() >= 60,
            "fast stride {stride} collapsed into only {} stripes out of 64 probes",
            fast_distinct.len()
        );
    }

    // Verify post-sleep reset restores full spin budget instead of cascading straight into back-to-back 1 ms sleeps.
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let record = &raw mut slot.0;
    let raw_handle = record as u64;
    thread::scope(|scope| {
        let (steps, events) = channel();
        let following = || {
            events
                .recv_timeout(Duration::from_secs(10))
                .expect("checkpoint")
        };
        let writer = super::writing(raw_handle);
        let reader = scope.spawn(move || {
            TEST_WAIT_ON_ADDR.set(Some(false));
            STEPS.set(Some(steps));
            super::read_record_with_mode::<8>(raw_handle, false)
        });
        let (step1, resume1) = following();
        assert_eq!(
            step1,
            Step::Slept {
                spins: READ_SPINS,
                duration: Duration::from_millis(1)
            }
        );
        drop(resume1);
        let (step2, resume2) = following();
        assert_eq!(
            step2,
            Step::Slept {
                spins: READ_SPINS,
                duration: Duration::from_millis(1)
            }
        );
        unsafe { store_words(raw_handle, [9; 8]) };
        drop(writer);
        drop(events);
        drop(resume2);
        assert_eq!(reader.join().unwrap(), [9; 8]);
    });
}

#[test]
fn descriptor_snapshot_discards_mixed_halves_across_sequence_rollover() {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    #[repr(align(32))]
    struct Slot([u32; 8]);
    let previous = [0x4549_5676, 1, u32::MAX, 4, 5, 6, 7, 8];
    let updated = [0x4549_5676, 1, 1, 104, 105, 106, 107, 108];
    let mut slot = Slot(previous);
    let raw_handle = (&raw mut slot.0) as u64;
    let stripe = Stripe {
        sequence: AtomicU64::new(u64::MAX - 1),
        waiters: AtomicU32::new(0),
    };

    thread::scope(|scope| {
        let (steps, events) = channel();
        let stripe = &stripe;
        let reader = scope.spawn(move || {
            STEPS.set(Some(steps));
            CHECK_FIRST_HALF.set(true);
            read_record_on_stripe::<8>(raw_handle, false, stripe)
        });
        let (step, resume) = events
            .recv_timeout(Duration::from_secs(10))
            .expect("first half");
        assert_eq!(step, Step::FirstHalf);
        {
            let _writing = stripe.write();
            // SAFETY: this writer owns the isolated stripe. Finish the
            // same-address publication after the reader took the old header.
            unsafe { store_words(raw_handle, updated) };
        }
        assert_eq!(stripe.sequence.load(Ordering::Acquire), 0);
        drop(events);
        drop(resume);
        assert_eq!(reader.join().unwrap(), updated);
    });
}

#[test]
fn wait_on_addr_parks_after_short_yield_budget_with_zero_sleeps() {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let raw_handle = (&raw mut slot.0) as u64;
    let expected = [VIEW_TAG, 7, 11, 13, 17, 19, 23, 29];
    let stripe = Stripe {
        sequence: AtomicU64::new(0),
        waiters: AtomicU32::new(0),
    };

    thread::scope(|scope| {
        let stripe = &stripe;
        let (steps, events) = channel();
        let (before_wait, waiting) = channel();
        let writer = stripe.write();
        let reader = scope.spawn(move || {
            TEST_WAIT_ON_ADDR.set(Some(true));
            super::TEST_READER_WAITS.set(0);
            super::TEST_READER_SLEEPS.set(0);
            TEST_BEFORE_WAIT.with(|c| *c.borrow_mut() = Some(before_wait));
            STEPS.set(Some(steps));
            let data_words = read_record_on_stripe::<8>(raw_handle, true, stripe);
            (
                data_words,
                super::TEST_READER_WAITS.get(),
                super::TEST_READER_SLEEPS.get(),
            )
        });

        let following = || {
            events
                .recv_timeout(Duration::from_secs(5))
                .expect("reader checkpoint")
        };
        let (step, resume) = following();
        assert_eq!(step, Step::Yielded { spins: READ_SPINS });
        drop(resume);
        for _ in 1..READ_YIELDS_WAIT {
            let (step, resume) = following();
            assert_eq!(
                step,
                Step::Yielded {
                    spins: super::READ_YIELD_SPINS
                }
            );
            drop(resume);
        }
        let resume_wait = waiting
            .recv_timeout(Duration::from_secs(5))
            .expect("reader must park after READ_YIELDS_WAIT");
        assert_eq!(stripe.waiters.load(SeqCst), 1);
        // SAFETY: exclusive stripe write guard held on live aligned slot.
        unsafe { store_words(raw_handle, expected) };
        drop(writer);
        drop(resume_wait);
        drop(events);

        let (data_words, waits, sleeps) = reader.join().unwrap();
        assert_eq!(data_words, expected);
        assert_eq!(
            waits, 1,
            "must park via WaitOnAddress after short yield budget"
        );
        assert_eq!(
            sleeps, 0,
            "writer completion must wake reader without Sleep(1)"
        );
        assert_eq!(stripe.waiters.load(SeqCst), 0);
    });
}
