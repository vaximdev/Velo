//! Time spent on Bink movies and the reuse of their staging buffers, since the start.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::add_bink_us;

/// Makes the totals and the struct they are read into from one list.
macro_rules! totals {
    ($($(#[$doc:meta])* $field:ident,)*) => {
        struct Totals {
            $($field: AtomicU64,)*
        }

        static TOTALS: Totals = Totals {
            $($field: AtomicU64::new(0),)*
        };

        #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
        pub struct BinkSnapshot {
            $($(#[$doc])* pub $field: u64,)*
        }

        pub fn bink_snapshot() -> BinkSnapshot {
            BinkSnapshot {
                $($field: TOTALS.$field.load(Relaxed),)*
            }
        }
    };
}

totals! {
    /// Movies opened.
    sightings,
    /// Decodes and waits.
    calls,
    init_us,
    decode_us,
    wait_us,
    upload_us,
    /// The longest single step of any kind.
    max_us,
    /// Staging buffers that were reused, and that had to be made.
    pool_hits,
    pool_misses,
}

#[inline]
fn add(total: &AtomicU64, micros: u64) {
    total.fetch_add(micros, Relaxed);
    TOTALS.max_us.fetch_max(micros, Relaxed);
    add_bink_us(micros);
}

/// A movie was opened, in `us`.
#[inline]
pub fn record_bink_init(micros: u64) {
    TOTALS.sightings.fetch_add(1, Relaxed);
    add(&TOTALS.init_us, micros);
}

#[inline]
pub fn record_bink_decode(micros: u64) {
    TOTALS.calls.fetch_add(1, Relaxed);
    add(&TOTALS.decode_us, micros);
}

#[inline]
pub fn record_bink_wait(micros: u64) {
    TOTALS.calls.fetch_add(1, Relaxed);
    add(&TOTALS.wait_us, micros);
}

#[inline]
pub fn record_bink_upload(micros: u64) {
    add(&TOTALS.upload_us, micros);
}

/// A staging buffer was needed; `hit` if one could be reused.
#[inline]
pub fn record_bink_pool(hit: bool) {
    let total = if hit {
        &TOTALS.pool_hits
    } else {
        &TOTALS.pool_misses
    };
    total.fetch_add(1, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one test that records, so the totals change by exactly this.
    #[test]
    fn each_step_adds_to_its_own_total() {
        let earlier = bink_snapshot();
        record_bink_init(120);
        record_bink_decode(450);
        record_bink_wait(30);
        record_bink_upload(980);
        record_bink_pool(true);
        record_bink_pool(false);
        let expected = BinkSnapshot {
            sightings: earlier.sightings + 1,
            calls: earlier.calls + 2,
            init_us: earlier.init_us + 120,
            decode_us: earlier.decode_us + 450,
            wait_us: earlier.wait_us + 30,
            upload_us: earlier.upload_us + 980,
            max_us: earlier.max_us.max(980),
            pool_hits: earlier.pool_hits + 1,
            pool_misses: earlier.pool_misses + 1,
        };
        assert_eq!(bink_snapshot(), expected);
    }
}
