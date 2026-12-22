use crate::vehfree;
use std::cell::{Cell, UnsafeCell};
use std::env;
use std::sync::OnceLock;

use windows_sys::Win32::System::Threading::{
    AcquireSRWLockExclusive, ReleaseSRWLockExclusive, SRWLOCK, SRWLOCK_INIT,
};

struct PoolLock(UnsafeCell<SRWLOCK>);

// SAFETY: an SRWLOCK is made to be shared between threads; it is only used through its API.
unsafe impl Sync for PoolLock {}

static POOL: PoolLock = PoolLock(UnsafeCell::new(SRWLOCK_INIT));

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = vehfree::on(env::var("VELO_VEH_LOCK").ok().as_deref(), true);
        tracing::info!(
            on,
            "veh pool: the pool's alloc and free detours run one at a time (VELO_VEH_LOCK)"
        );
        on
    })
}

pub(crate) fn held<R>(callback: impl FnOnce() -> R) -> R {
    if !enabled() {
        return callback();
    }
    let _held = Held::take();
    callback()
}

struct Held {
    outer: bool,
}

impl Held {
    fn take() -> Self {
        let outer = DEPTH.with(|d| {
            let depth = d.get();
            d.set(depth + 1);
            depth == 0
        });
        if outer {
            // SAFETY: the static lock, taken once by this thread (its depth was 0).
            unsafe { AcquireSRWLockExclusive(POOL.0.get()) };
        }
        Held { outer }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get() - 1));
        if self.outer {
            // SAFETY: taken by this thread in `take`.
            unsafe { ReleaseSRWLockExclusive(POOL.0.get()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    #[test]
    fn a_thread_takes_the_lock_again_inside_itself() {
        let actual = held(|| held(|| held(|| 7)));
        assert_eq!(actual, 7);
        assert_eq!(DEPTH.with(Cell::get), 0);
    }

    #[test]
    fn detours_on_different_threads_never_overlap() {
        let inside = Arc::new(AtomicBool::new(false));
        let overlaps = Arc::new(AtomicU32::new(0));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let inside = inside.clone();
                let overlaps = overlaps.clone();
                std::thread::spawn(move || {
                    for _ in 0..500 {
                        held(|| {
                            if inside.swap(true, Ordering::SeqCst) {
                                overlaps.fetch_add(1, Ordering::SeqCst);
                            }
                            held(std::hint::spin_loop);
                            inside.store(false, Ordering::SeqCst);
                        });
                    }
                })
            })
            .collect();
        for this_thread in threads {
            this_thread.join().unwrap();
        }
        assert_eq!(overlaps.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_panic_inside_gives_the_lock_back() {
        let caught = std::panic::catch_unwind(|| held(|| panic!("inside")));
        assert!(caught.is_err());
        assert_eq!(DEPTH.with(Cell::get), 0);
        let another = std::thread::spawn(|| held(|| 1)).join().unwrap();
        assert_eq!(another, 1);
    }
}
