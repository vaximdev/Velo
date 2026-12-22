//! The clock of the recorder: the performance counter, which the title and the graphics driver
//! read too. Elsewhere it is a monotonic clock in nanoseconds.

use std::sync::OnceLock;

#[cfg(windows)]
mod source {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceCounter(count: *mut i64) -> i32;
        fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
    }

    #[inline]
    pub fn ticks() -> i64 {
        let mut total = 0;
        // SAFETY: a valid place for the result. It cannot fail on Windows XP or later.
        unsafe { QueryPerformanceCounter(&mut total) };
        total
    }

    pub fn ticks_per_second() -> i64 {
        let mut frequency = 0;
        // SAFETY: as above.
        unsafe { QueryPerformanceFrequency(&mut frequency) };
        frequency
    }
}

#[cfg(not(windows))]
mod source {
    use std::sync::LazyLock;
    use std::time::Instant;

    pub fn ticks() -> i64 {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        i64::try_from(START.elapsed().as_nanos()).unwrap_or(i64::MAX)
    }

    pub fn ticks_per_second() -> i64 {
        1_000_000_000
    }
}

/// The time in ticks. Never 0, which stands for "no time" in a frame.
#[inline]
pub fn qpc_now() -> u64 {
    source::ticks().max(1) as u64
}

/// Ticks per second, at least 1.
#[inline]
pub fn qpc_freq() -> u64 {
    static FREQUENCY: OnceLock<u64> = OnceLock::new();
    *FREQUENCY.get_or_init(|| source::ticks_per_second().max(1) as u64)
}

/// A number of ticks in whole microseconds.
#[inline]
pub fn qpc_to_us(ticks: u64, freq: u64) -> u64 {
    (u128::from(ticks) * 1_000_000 / u128::from(freq.max(1))) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_convert_without_overflow() {
        assert_eq!(qpc_to_us(25, 10_000_000), 2);
        assert_eq!(qpc_to_us(u64::MAX, 1_000_000), u64::MAX);
        assert_eq!(qpc_to_us(3, 0), 3_000_000);
        let begin = qpc_now();
        assert!(begin > 0 && qpc_now() >= begin && qpc_freq() > 0);
    }
}
