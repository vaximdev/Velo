use super::fallback_title;
use super::paced_interval;
use crate::dlssfg;
use crate::host;
use crate::monitor;
use std::time::Duration;

/// What the swap chain and its next present do now, read on demand so nothing runs per frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentFacts {
    pub size: Option<[u32; 2]>,
    pub refresh_hz: Option<u32>,
    pub vsync_on: bool,
    pub tearing_allowed: bool,
    pub explicit_sync_interval: Option<u32>,
    pub sync_interval: u32,
    pub flags: u32,
}

/// The frame interval the pacer holds and the one the title asked for, in microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameRateFacts {
    pub effective_us: u64,
    pub title_asked_us: u64,
}

/// Reads the swap chain size, refresh and the sync interval and flags the next present uses.
pub fn present_facts() -> PresentFacts {
    let generating = dlssfg::generated_each() > 0;
    let (sync_interval, flag_bits) = host::present_sync_and_flags(generating);
    PresentFacts {
        size: host::shown_client_size(),
        refresh_hz: monitor::chosen_refresh_hz(),
        vsync_on: host::vsync_on(),
        tearing_allowed: host::tearing_allowed(),
        explicit_sync_interval: host::explicit_sync_interval(),
        sync_interval,
        flags: flag_bits.0,
    }
}

/// Reads the paced and the title-asked frame intervals.
pub fn frame_rate_facts() -> FrameRateFacts {
    let effective = paced_interval();
    let requested = super::clock()
        .as_ref()
        .map_or_else(fallback_title, |clock| clock.interval);
    FrameRateFacts {
        effective_us: micros(effective),
        title_asked_us: micros(requested),
    }
}

fn micros(interval: Duration) -> u64 {
    u64::try_from(interval.as_micros()).unwrap_or(u64::MAX)
}
