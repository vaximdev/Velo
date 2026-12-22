//! Large pages for memory of the title. `VELO_GUEST_LARGE_PAGES` controls them, apart from
//! `VELO_LARGE_PAGES`, and they are used where possible unless it says otherwise.

#[cfg(any(windows, test))]
use super::{LargePageMode, is_on};

/// Why memory of the title is not in large pages.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestPageFallback {
    Disabled,
    IneligibleSize,
    UnsupportedPageSize,
    /// With the Win32 error.
    PrivilegeUnavailable(u32),
    /// With the Win32 error.
    AllocationFailed(u32),
}

/// Reads the value of `VELO_GUEST_LARGE_PAGES`. A word it does not know turns them off.
#[cfg(any(windows, test))]
fn mode(value: Option<&std::ffi::OsStr>) -> LargePageMode {
    let Some(value) = value else {
        return LargePageMode::Auto;
    };
    match value.to_str().map(str::trim) {
        Some(data_word) if data_word.eq_ignore_ascii_case("auto") => LargePageMode::Auto,
        Some(data_word) if is_on(data_word) => LargePageMode::On,
        _ => LargePageMode::Off,
    }
}

#[cfg(windows)]
pub use on_windows::{log_guest_startup, record_guest_commit, try_guest_slab};

#[cfg(windows)]
mod on_windows {
    use std::env;
    use std::mem;
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

    use windows_sys::Win32::Foundation::{
        ERROR_GEN_FAILURE, ERROR_NO_SYSTEM_RESOURCES, ERROR_PRIVILEGE_NOT_HELD, GetLastError,
    };

    use super::super::{
        DEFAULT_LARGE_PAGE_BYTES, LargePageMode, enable_lock_memory_privilege, round_up_large_page,
        sys,
    };
    use super::{GuestPageFallback, mode};

    fn enabled() -> bool {
        static MODE: LazyLock<LargePageMode> =
            LazyLock::new(|| mode(env::var_os("VELO_GUEST_LARGE_PAGES").as_deref()));
        *MODE != LargePageMode::Off
    }

    /// At least `bytes` in large pages, with the size it got. The caller owns it as a whole: it
    /// must not commit, decommit, protect or watch parts of it.
    pub fn try_guest_slab(raw_bytes: usize) -> Result<(NonNull<u8>, usize), GuestPageFallback> {
        // On a fragmented machine even a refusal can take long, so the first one is the last.
        static REFUSED: AtomicU32 = AtomicU32::new(0);

        if !enabled() {
            return Err(GuestPageFallback::Disabled);
        }
        if raw_bytes < DEFAULT_LARGE_PAGE_BYTES {
            return Err(GuestPageFallback::IneligibleSize);
        }
        let raw_bytes = round_up_large_page(raw_bytes, DEFAULT_LARGE_PAGE_BYTES)
            .ok_or(GuestPageFallback::IneligibleSize)?;
        let rejected = REFUSED.load(Relaxed);
        if rejected != 0 {
            return Err(GuestPageFallback::AllocationFailed(rejected));
        }
        let probe = enable_lock_memory_privilege();
        if probe.large_page_min_bytes != DEFAULT_LARGE_PAGE_BYTES {
            return Err(GuestPageFallback::UnsupportedPageSize);
        }
        if !probe.privilege_granted {
            return Err(GuestPageFallback::PrivilegeUnavailable(probe.last_error));
        }
        sys::allocate(raw_bytes, true)
            .map(|memory| (memory, raw_bytes))
            .ok_or_else(|| {
                // SAFETY: reads the error the allocation just left on this thread.
                let error = match unsafe { GetLastError() } {
                    0 => ERROR_GEN_FAILURE,
                    error => error,
                };
                REFUSED.store(error, Relaxed);
                GuestPageFallback::AllocationFailed(error)
            })
    }

    /// The memory given to the title until its first present.
    struct Startup {
        standard_bytes: usize,
        large_bytes: usize,
        /// The first reason large pages were not used.
        fallback: Option<GuestPageFallback>,
        logged: bool,
    }

    fn startup() -> MutexGuard<'static, Startup> {
        static STARTUP: Mutex<Startup> = Mutex::new(Startup {
            standard_bytes: 0,
            large_bytes: 0,
            fallback: None,
            logged: false,
        });
        STARTUP.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts memory given to the title. After [`log_guest_startup`] it does nothing.
    pub fn record_guest_commit(
        standard_bytes: usize,
        large_bytes: usize,
        fallback: Option<GuestPageFallback>,
    ) {
        let mut startup = startup();
        if !startup.logged {
            startup.standard_bytes = startup.standard_bytes.saturating_add(standard_bytes);
            startup.large_bytes = startup.large_bytes.saturating_add(large_bytes);
            startup.fallback = startup.fallback.or(fallback);
        }
    }

    /// Logs what [`record_guest_commit`] counted, the first time it is called.
    #[inline(never)]
    pub fn log_guest_startup() {
        let mut startup = startup();
        if mem::replace(&mut startup.logged, true) {
            return;
        }
        let (standard, large) = (startup.standard_bytes, startup.large_bytes);
        let fallback = startup.fallback;
        drop(startup);
        let mib = |raw_bytes: usize| raw_bytes as f64 / f64::from(1 << 20);
        tracing::info!(
            target: "velo_core::large_pages",
            large_page_mib = mib(large),
            standard_4k_mib = mib(standard),
            fallback_reason = reason(fallback, enabled(), large),
            "guest RAM startup page allocation bytes"
        );
    }

    pub(super) fn reason(
        fallback: Option<GuestPageFallback>,
        enabled: bool,
        large_bytes: usize,
    ) -> &'static str {
        use GuestPageFallback::*;
        match fallback {
            Some(AllocationFailed(ERROR_NO_SYSTEM_RESOURCES)) => "insufficient_system_resources",
            Some(AllocationFailed(ERROR_PRIVILEGE_NOT_HELD) | PrivilegeUnavailable(_)) => {
                "privilege_unavailable"
            }
            Some(AllocationFailed(_)) => "allocation_failed",
            Some(UnsupportedPageSize) => "unsupported_page_size",
            Some(IneligibleSize) => "ineligible_size",
            Some(Disabled) => "disabled",
            None if !enabled => "disabled",
            None if large_bytes == 0 => "no_eligible_slabs",
            None => "none",
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn they_are_used_unless_the_variable_says_otherwise() {
        let of = |value: &str| mode(Some(OsStr::new(value)));
        assert_eq!(mode(None), LargePageMode::Auto);
        assert_eq!(of(" Auto "), LargePageMode::Auto);
        assert_eq!(of("1"), LargePageMode::On);
        for off in ["0", "false", "", "unknown"] {
            assert_eq!(of(off), LargePageMode::Off, "{off:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_log_names_the_reason() {
        use super::on_windows::reason;
        let because = |fallback| reason(Some(fallback), true, 0);
        assert_eq!(
            because(GuestPageFallback::AllocationFailed(1450)),
            "insufficient_system_resources"
        );
        assert_eq!(
            because(GuestPageFallback::AllocationFailed(1314)),
            "privilege_unavailable"
        );
        assert_eq!(
            because(GuestPageFallback::AllocationFailed(8)),
            "allocation_failed"
        );
        assert_eq!(reason(None, false, 0), "disabled");
        assert_eq!(reason(None, true, 0), "no_eligible_slabs");
        assert_eq!(reason(None, true, 1), "none");
    }
}
