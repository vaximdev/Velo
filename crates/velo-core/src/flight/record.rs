//! One recorded frame, and what makes it worth a report.

use super::clock::qpc_to_us;

/// A frame longer than this is late. It is a little over the 33,333 us of a steady 30 fps, which
/// a movie, or frame generation from 30 to 60, keeps up without a fault.
pub const FRAME_GAP_TRIGGER_US: u64 = 33_500;

/// So is a frame whose first submit comes later than this.
pub const PRE_SUBMIT_TRIGGER_US: u64 = 20_000;

/// Times are in ticks of [`qpc_now`](super::qpc_now), 0 if the event did not occur.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct FlightFrame {
    pub present_id: u64,
    pub prev_present_end: u64,
    pub phases_begin: u64,
    pub first_subrender_task: u64,
    pub first_submit_begin: u64,
    pub last_submit_end: u64,
    pub present_call: u64,
    pub present_end: u64,
    pub pso_wait_us: u64,
    pub bink_us: u64,
    pub tex_drain_us: u64,
    pub rt_compact_count: u32,
    pub draws: u32,
    /// See [`encode_fg_state`].
    pub fg_state: u32,
    pub submits: u32,
    pub max_submit_us: u32,
}

impl FlightFrame {
    /// From the end of the previous present to `event`; 0 if either is missing.
    #[inline]
    fn since_previous(&self, event: u64, freq: u64) -> u64 {
        if self.prev_present_end == 0 {
            return 0;
        }
        qpc_to_us(event.saturating_sub(self.prev_present_end), freq)
    }

    /// The whole frame, from present to present, in microseconds.
    #[inline]
    pub fn frame_gap_us(&self, freq: u64) -> u64 {
        self.since_previous(self.present_end, freq)
    }

    /// How long the frame ran before anything was submitted, in microseconds.
    #[inline]
    pub fn pre_submit_gap_us(&self, freq: u64) -> u64 {
        self.since_previous(self.first_submit_begin, freq)
    }

    #[inline]
    pub fn trigger_reason(&self, freq: u64) -> TriggerReason {
        let long = self.frame_gap_us(freq) > FRAME_GAP_TRIGGER_US;
        let late = self.pre_submit_gap_us(freq) > PRE_SUBMIT_TRIGGER_US;
        match (long, late) {
            (false, false) => TriggerReason::None,
            (true, false) => TriggerReason::FrameGap,
            (false, true) => TriggerReason::PreSubmitGap,
            (true, true) => TriggerReason::Both,
        }
    }
}

/// Which limits a frame passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerReason {
    None,
    FrameGap,
    PreSubmitGap,
    Both,
}

impl TriggerReason {
    #[inline]
    pub const fn is_triggered(self) -> bool {
        !matches!(self, Self::None)
    }

    /// As reports spell it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::FrameGap => "frame_gap>33.5ms",
            Self::PreSubmitGap => "pre_submit_gap>20.0ms",
            Self::Both => "frame_gap>33.5ms+pre_submit_gap>20.0ms",
        }
    }
}

const FG_BACKEND: u32 = 0b11;
const FG_ACTIVE: u32 = 1 << 2;
const FG_TAGGED: u32 = 1 << 3;
const FG_GENERATED_AT: u32 = 4;
const FG_GENERATED: u32 = 0xF;
const FG_STREAK_AT: u32 = 8;

/// The state of frame generation in one number:
///
/// | bits | |
/// |---|---|
/// | 0-1 | backend: 0 none, 1 Streamline, 2 NGX, 3 XeFG |
/// | 2 | generating now |
/// | 3 | the frame came with valid depth and motion vectors |
/// | 4-7 | frames generated per frame |
/// | 8-15 | frames in a row that came without |
#[inline]
pub const fn encode_fg_state(
    backend: u8,
    active: bool,
    generated: u8,
    tagged: bool,
    untagged_streak: u8,
) -> u32 {
    let mut current_state = backend as u32 & FG_BACKEND;
    if active {
        current_state |= FG_ACTIVE;
    }
    if tagged {
        current_state |= FG_TAGGED;
    }
    current_state |= (generated as u32 & FG_GENERATED) << FG_GENERATED_AT;
    current_state | (untagged_streak as u32) << FG_STREAK_AT
}

/// A state of [`encode_fg_state`] as reports show it, such as `sl:on:2x:tag`.
pub fn format_fg_state(current_state: u32) -> String {
    let backend = match current_state & FG_BACKEND {
        0 => return "off".into(),
        1 => "sl",
        2 => "ngx",
        _ => "xefg",
    };
    let factor = (current_state >> FG_GENERATED_AT & FG_GENERATED) + 1;
    let streak = current_state >> FG_STREAK_AT & 0xFF;
    match (
        current_state & FG_ACTIVE != 0,
        current_state & FG_TAGGED != 0,
    ) {
        (true, true) => format!("{backend}:on:{factor}x:tag"),
        (true, false) => format!("{backend}:on:{factor}x:untag{streak}"),
        (false, _) if streak > 0 => format!("{backend}:off:untag{streak}"),
        (false, _) => format!("{backend}:off"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With a clock of 1 MHz a tick is a microsecond.
    const FREQ: u64 = 1_000_000;

    fn frame(submit_us: u64, end_us: u64) -> FlightFrame {
        FlightFrame {
            prev_present_end: 500_000,
            first_submit_begin: 500_000 + submit_us,
            present_end: 500_000 + end_us,
            ..FlightFrame::default()
        }
    }

    #[test]
    fn a_frame_triggers_past_either_limit() {
        use TriggerReason::*;
        for (submit, finish, reason) in [
            (12_000, 33_333, None),
            (20_000, 33_500, None),
            (5_000, 34_000, FrameGap),
            (24_500, 29_200, PreSubmitGap),
            (25_000, 40_000, Both),
        ] {
            assert_eq!(frame(submit, finish).trigger_reason(FREQ), reason);
        }
    }

    #[test]
    fn the_first_frame_and_missing_events_have_no_gap() {
        let first = FlightFrame {
            prev_present_end: 0,
            ..frame(50_000, 100_000)
        };
        assert_eq!(first.trigger_reason(FREQ), TriggerReason::None);
        let nothing_submitted = FlightFrame {
            first_submit_begin: 0,
            ..frame(0, 10_000)
        };
        assert_eq!(nothing_submitted.pre_submit_gap_us(FREQ), 0);
    }

    #[test]
    fn frame_generation_states_read_back() {
        for (current_state, contents) in [
            (encode_fg_state(0, false, 0, false, 0), "off"),
            (encode_fg_state(1, true, 1, true, 0), "sl:on:2x:tag"),
            (encode_fg_state(1, true, 1, false, 2), "sl:on:2x:untag2"),
            (encode_fg_state(1, false, 0, false, 3), "sl:off:untag3"),
            (encode_fg_state(2, false, 0, true, 0), "ngx:off"),
            (encode_fg_state(3, true, 3, true, 255), "xefg:on:4x:tag"),
        ] {
            assert_eq!(format_fg_state(current_state), contents);
        }
        assert_eq!(encode_fg_state(3, true, 15, true, 255), 0xFFFF);
    }
}
