//! What each frame spent its time on: counters that always run, and a recorder of the last 64
//! frames for finding out why one was late.
//!
//! The engine reports events as they happen (`note_*`, `add_*`, `record_bink_*`), which adds to
//! atomics and nothing else. [`on_present_end`] closes the frame. With `VELO_FLIGHT_RECORDER` set
//! to `1` or a file path it also puts the frame in a [`ring`], and if the frame was late by
//! [`FRAME_GAP_TRIGGER_US`] or [`PRE_SUBMIT_TRIGGER_US`], gives a copy of the ring to the thread
//! that writes reports ([`dump`]). No step on the way there locks or allocates.

mod bink;
mod clock;
mod dump;
mod record;
mod ring;

use std::sync::atomic::Ordering::{AcqRel, Relaxed};
use std::sync::atomic::{AtomicU32, AtomicU64};

pub use bink::{
    BinkSnapshot, bink_snapshot, record_bink_decode, record_bink_init, record_bink_pool,
    record_bink_upload, record_bink_wait,
};
pub use clock::{qpc_freq, qpc_now, qpc_to_us};
pub use dump::{RecorderMode, enabled, init, parse_mode};
pub use record::{
    FRAME_GAP_TRIGGER_US, FlightFrame, PRE_SUBMIT_TRIGGER_US, TriggerReason, encode_fg_state,
    format_fg_state,
};
pub use ring::{LockFreeFlightRing, RING_LEN};

static OPEN: OpenFrame = OpenFrame::new();
static RING: LockFreeFlightRing = LockFreeFlightRing::new();
static HITCHES: Hitches = Hitches::new();

/// From the end of the last present to the call of this one, in microseconds.
static LAST_CPU_US: AtomicU32 = AtomicU32::new(0);

/// The frame being made. Any thread adds to it. Times are in ticks, and 0 is "not yet".
struct OpenFrame {
    /// Frames closed so far.
    presents: AtomicU64,
    prev_present_end: AtomicU64,
    phases_begin: AtomicU64,
    first_subrender_task: AtomicU64,
    first_submit_begin: AtomicU64,
    last_submit_end: AtomicU64,
    present_call: AtomicU64,
    bink_us: AtomicU64,
    tex_drain_us: AtomicU64,
    submits: AtomicU32,
    max_submit_us: AtomicU32,
}

impl OpenFrame {
    const fn new() -> Self {
        Self {
            presents: AtomicU64::new(0),
            prev_present_end: AtomicU64::new(0),
            phases_begin: AtomicU64::new(0),
            first_subrender_task: AtomicU64::new(0),
            first_submit_begin: AtomicU64::new(0),
            last_submit_end: AtomicU64::new(0),
            present_call: AtomicU64::new(0),
            bink_us: AtomicU64::new(0),
            tex_drain_us: AtomicU64::new(0),
            submits: AtomicU32::new(0),
            max_submit_us: AtomicU32::new(0),
        }
    }
}

/// Stores the time if this is the first event of its kind in the frame.
#[inline]
fn stamp_first(event: &AtomicU64) {
    if event.load(Relaxed) == 0 {
        let _ = event.compare_exchange(0, qpc_now(), Relaxed, Relaxed);
    }
}

/// Takes the time of an event for the frame that ends at `end`. Threads run ahead of the present,
/// so a later time is the next frame's: it is put back, and this frame has none.
fn take_until(event: &AtomicU64, finish: u64) -> u64 {
    let time = event.swap(0, AcqRel);
    if time <= finish {
        return time;
    }
    let _ = event.compare_exchange(0, time, AcqRel, Relaxed);
    0
}

fn capped(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// The render phases begin.
#[inline]
pub fn note_phases_begin() {
    if enabled() {
        stamp_first(&OPEN.phases_begin);
    }
}

/// A subrender worker takes a task.
#[inline]
pub fn note_subrender_task() {
    if enabled() {
        stamp_first(&OPEN.first_subrender_task);
    }
}

/// A submit begins. Pass the result to [`note_submit_end`]. The first one of a frame is timed even
/// with the recorder off, for the hitch counters; the others are then 0.
#[inline]
pub fn note_submit_begin() -> u64 {
    let first = OPEN.first_submit_begin.load(Relaxed) == 0;
    if !(first || enabled()) {
        return 0;
    }
    let current_time = qpc_now();
    if first {
        let _ = OPEN
            .first_submit_begin
            .compare_exchange(0, current_time, Relaxed, Relaxed);
    }
    current_time
}

/// The submit that began at `begin` ends.
#[inline]
pub fn note_submit_end(begin: u64) {
    OPEN.submits.fetch_add(1, Relaxed);
    if begin != 0 && enabled() {
        let finish = qpc_now();
        let took = qpc_to_us(finish.saturating_sub(begin), qpc_freq());
        OPEN.last_submit_end.fetch_max(finish, Relaxed);
        OPEN.max_submit_us.fetch_max(capped(took), Relaxed);
    }
}

/// `Present` is about to be called.
#[inline(never)]
pub fn note_present_call() {
    OPEN.present_call.store(qpc_now(), Relaxed);
}

/// Time spent in `texevents::take()`.
#[inline]
pub fn add_tex_drain_us(micros: u64) {
    if micros > 0 {
        OPEN.tex_drain_us.fetch_add(micros, Relaxed);
    }
}

/// Time spent on Bink's decoder and uploads.
#[inline]
pub fn add_bink_us(micros: u64) {
    if micros > 0 {
        OPEN.bink_us.fetch_add(micros, Relaxed);
    }
}

/// How long the last frame took without the wait in the present, in milliseconds.
pub fn last_cpu_ms() -> f32 {
    LAST_CPU_US.load(Relaxed) as f32 / 1000.0
}

fn cpu_us(previous_present_end: u64, present_call: u64, freq: u64) -> u32 {
    match present_call.checked_sub(previous_present_end) {
        Some(ticks) if previous_present_end != 0 => capped(qpc_to_us(ticks, freq)),
        _ => 0,
    }
}

/// Closes the frame whose present returned at `now`. The rest is what the caller counted itself.
pub fn on_present_end(
    current_time: u64,
    draws: u64,
    pipeline_state_wait_us: u64,
    rt_compact_count: u32,
    fg_state: u32,
) {
    let freq = qpc_freq();
    let frame = FlightFrame {
        present_id: OPEN.presents.fetch_add(1, Relaxed) + 1,
        prev_present_end: OPEN.prev_present_end.swap(current_time, AcqRel),
        first_submit_begin: take_until(&OPEN.first_submit_begin, current_time),
        phases_begin: take_until(&OPEN.phases_begin, current_time),
        first_subrender_task: take_until(&OPEN.first_subrender_task, current_time),
        last_submit_end: OPEN.last_submit_end.swap(0, Relaxed),
        present_call: take_until(&OPEN.present_call, current_time),
        present_end: current_time,
        bink_us: OPEN.bink_us.swap(0, Relaxed),
        tex_drain_us: OPEN.tex_drain_us.swap(0, Relaxed),
        submits: OPEN.submits.swap(0, Relaxed),
        max_submit_us: OPEN.max_submit_us.swap(0, Relaxed),
        draws: capped(draws),
        pso_wait_us: pipeline_state_wait_us,
        rt_compact_count,
        fg_state,
    };
    let cpu = cpu_us(frame.prev_present_end, frame.present_call, freq);
    LAST_CPU_US.store(cpu, Relaxed);
    HITCHES.count(&frame, freq);
    if enabled() {
        RING.push(&frame);
        dump::offer(&RING, &frame, freq);
    }
}

/// How often and how badly frames were late since the start.
struct Hitches {
    long_frames: AtomicU64,
    late_submits: AtomicU64,
    longest_frame_us: AtomicU64,
    latest_submit_us: AtomicU64,
}

impl Hitches {
    const fn new() -> Self {
        Self {
            long_frames: AtomicU64::new(0),
            late_submits: AtomicU64::new(0),
            longest_frame_us: AtomicU64::new(0),
            latest_submit_us: AtomicU64::new(0),
        }
    }

    fn count(&self, frame: &FlightFrame, freq: u64) {
        let gap = frame.frame_gap_us(freq);
        let before_submit = frame.pre_submit_gap_us(freq);
        self.longest_frame_us.fetch_max(gap, Relaxed);
        self.latest_submit_us.fetch_max(before_submit, Relaxed);
        if gap > FRAME_GAP_TRIGGER_US {
            self.long_frames.fetch_add(1, Relaxed);
        }
        if before_submit > PRE_SUBMIT_TRIGGER_US {
            self.late_submits.fetch_add(1, Relaxed);
        }
    }
}

/// The hitch counters for telemetry: long frames, late first submits, the longest frame and the
/// latest first submit in microseconds, and the reports written.
pub fn driving_counts() -> [u64; 5] {
    [
        HITCHES.long_frames.load(Relaxed),
        HITCHES.late_submits.load(Relaxed),
        HITCHES.longest_frame_us.load(Relaxed),
        HITCHES.latest_submit_us.load(Relaxed),
        dump::written(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_time_ends_at_the_present_call_and_needs_a_previous_frame() {
        const MHZ: u64 = 1_000_000;
        assert_eq!(cpu_us(0, 42_000, MHZ), 0);
        assert_eq!(cpu_us(1_000, 0, MHZ), 0);
        assert_eq!(cpu_us(1_000, 42_000, MHZ), 41_000);
        assert_eq!(cpu_us(1, u64::MAX, MHZ), u32::MAX);
    }

    #[test]
    fn a_time_past_the_end_of_the_frame_stays_for_the_next() {
        let event = AtomicU64::new(100);
        assert_eq!(take_until(&event, 100), 100);
        assert_eq!(event.load(Relaxed), 0);
        event.store(101, Relaxed);
        assert_eq!(take_until(&event, 100), 0);
        assert_eq!(event.load(Relaxed), 101);
    }

    #[test]
    fn hitches_count_only_what_passes_the_limits() {
        let hitches = Hitches::new();
        let frame = |submit, finish| FlightFrame {
            prev_present_end: 1,
            first_submit_begin: 1 + submit,
            present_end: 1 + finish,
            ..FlightFrame::default()
        };
        const MHZ: u64 = 1_000_000;
        hitches.count(&frame(PRE_SUBMIT_TRIGGER_US, FRAME_GAP_TRIGGER_US), MHZ);
        assert_eq!(hitches.long_frames.load(Relaxed), 0);
        assert_eq!(hitches.late_submits.load(Relaxed), 0);
        hitches.count(&frame(25_000, 40_000), MHZ);
        assert_eq!(hitches.long_frames.load(Relaxed), 1);
        assert_eq!(hitches.late_submits.load(Relaxed), 1);
        assert_eq!(hitches.longest_frame_us.load(Relaxed), 40_000);
        assert_eq!(hitches.latest_submit_us.load(Relaxed), 25_000);
    }
}
