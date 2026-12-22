//! Counts the threads that are in the render phases.

use std::cell::Cell;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32};

static TRACKED: AtomicBool = AtomicBool::new(false);
static THREADS: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static NESTING: Nesting = const { Nesting(Cell::new(0)) };
}

/// How often this thread entered without leaving.
struct Nesting(Cell<u32>);

impl Drop for Nesting {
    /// A thread that ends in the middle of the phases is not in them any more.
    fn drop(&mut self) {
        if self.0.replace(0) > 0 {
            one_less();
        }
    }
}

fn one_less() {
    let _ = THREADS.fetch_update(AcqRel, Relaxed, |threads| Some(threads.saturating_sub(1)));
}

/// Starts counting. Call before the title starts.
pub fn enable_run_phases_tracking() {
    TRACKED.store(true, Relaxed);
}

/// Whether any thread is in the render phases. Always `false` without tracking.
#[inline]
pub fn in_run_phases() -> bool {
    THREADS.load(Acquire) > 0
}

/// Counts a call that enters, and returns whether it is the outermost of this thread.
pub(super) fn enter() -> bool {
    let outermost = TRACKED.load(Relaxed)
        && NESTING.with(|Nesting(depth)| {
            let earlier = depth.get();
            depth.set(earlier.saturating_add(1));
            earlier == 0
        });
    if outermost {
        THREADS.fetch_add(1, Release);
    }
    outermost
}

/// Counts a call that leaves, and returns whether this thread is out now. One too many does nothing.
pub(super) fn exit() -> bool {
    let output = TRACKED.load(Relaxed)
        && NESTING.with(|Nesting(depth)| {
            let earlier = depth.get();
            depth.set(earlier.saturating_sub(1));
            earlier == 1
        });
    if output {
        one_less();
    }
    output
}

#[cfg(test)]
mod tests {
    use super::super::{run_phases_enter, run_phases_exit};
    use super::*;

    /// The count is one for the process, so this is a single test.
    #[test]
    fn threads_count_while_they_are_inside() {
        let on_another_thread = |run: fn()| std::thread::spawn(run).join().unwrap();
        enable_run_phases_tracking();
        run_phases_exit();
        assert!(!in_run_phases(), "leaving without entering");

        run_phases_enter();
        on_another_thread(run_phases_exit);
        assert!(in_run_phases(), "another thread cannot leave for this one");
        run_phases_enter();
        run_phases_exit();
        assert!(in_run_phases(), "the outer call is still open");
        run_phases_exit();
        assert!(!in_run_phases());

        on_another_thread(|| {
            run_phases_enter();
            assert!(in_run_phases());
        });
        assert!(!in_run_phases(), "the thread ended inside");
    }
}
