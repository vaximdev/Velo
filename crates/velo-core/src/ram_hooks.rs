//! Work to do once, when shader warmup is over, to give memory back.
//!
//! `velo-gpu` knows when that moment comes; `apps/velo` owns the allocator and knows what to do
//! (`mi_collect`). Neither depends on the other, so they meet here.

use std::sync::{Mutex, PoisonError};

/// The hooks still to run, or `None` once they have run.
static PENDING: Mutex<Option<Vec<fn()>>> = Mutex::new(Some(Vec::new()));

/// Adds a hook. One added after the hooks ran is never called.
pub fn register_post_warmup(hook: fn()) {
    let mut waiting = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(hooks) = waiting.as_mut() {
        hooks.push(hook);
    }
}

/// Runs the hooks on this thread, the first time it is called. Returns whether this was that time.
pub fn run_post_warmup_once() -> bool {
    // The lock is released before the hooks run, so one of them may call back into this module.
    let claimed = PENDING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    let Some(hooks) = claimed else {
        return false;
    };
    hooks.iter().for_each(|hook| hook());
    true
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn hooks_run_the_first_time_only() {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        let total: fn() = || {
            RUNS.fetch_add(1, Ordering::Relaxed);
        };
        register_post_warmup(total);
        assert!(run_post_warmup_once());
        register_post_warmup(total);
        assert!(!run_post_warmup_once());
        assert_eq!(RUNS.load(Ordering::Relaxed), 1);
    }
}
