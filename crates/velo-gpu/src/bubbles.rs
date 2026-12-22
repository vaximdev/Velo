//! Indirect budget zeroing policy.

use crate::perf_flags;
use std::sync::OnceLock;

pub(super) const BUDGET_WORDS: usize = 10;

pub(super) fn budget_zero_at_close() -> bool {
    #[cfg(test)]
    if let Some(enabled) = BUDGET_ZERO_AT_CLOSE_OVERRIDE.with(std::cell::Cell::get) {
        return enabled;
    }
    static ENABLED: OnceLock<bool> = OnceLock::new();
    perf_flags::env_bool_default_on(
        &ENABLED,
        "VELO_BUDGET_ZERO_AT_CLOSE",
        "indirect budget zero at close",
    )
}

#[cfg(test)]
thread_local! {
    static BUDGET_ZERO_AT_CLOSE_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn with_budget_zero_at_close<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            BUDGET_ZERO_AT_CLOSE_OVERRIDE.with(|cell| cell.set(self.0));
        }
    }
    let _restore = Restore(BUDGET_ZERO_AT_CLOSE_OVERRIDE.with(|cell| cell.replace(Some(enabled))));
    callback()
}

pub(super) fn zero_at_begin(zero_at_close: bool, previously_submitted: bool) -> bool {
    !zero_at_close || !previously_submitted
}

#[cfg(test)]
pub(super) fn force_wbi_for_test() -> bool {
    std::env::var("VELO_TEST_BUDGET_FORCE_WBI").as_deref() == Ok("1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_use_zeros_even_when_zeroing_at_close_is_enabled() {
        assert!(zero_at_begin(true, false));
    }

    #[test]
    fn only_a_submitted_close_enables_transition_only_recording() {
        assert!(!zero_at_begin(true, true));
        assert!(zero_at_begin(false, true));
    }
}
