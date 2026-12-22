//! Reports of late frames: when to make one, and the thread `velo-flight-rec` that writes it.

use std::cell::UnsafeCell;
use std::env;
use std::fmt;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io;
use std::io::Write as _;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64};
use std::thread::{self, Thread};

use super::clock::{qpc_freq, qpc_to_us};
use super::record::{FlightFrame, TriggerReason, format_fg_state};
use super::ring::{LockFreeFlightRing, RING_LEN};

/// The least time between two reports.
const COOLDOWN_US: u64 = 2_000_000;

/// The log target of a report, which filters may name.
const TARGET: &str = "velo_core::flight";

static ENABLED: AtomicBool = AtomicBool::new(false);
/// The thread that writes, or `None` if it did not start.
static WRITER: OnceLock<Option<Thread>> = OnceLock::new();
static OUTBOX: [Parcel; 2] = [const { Parcel::new() }; 2];

/// When the last report was made, in ticks.
static LAST: AtomicU64 = AtomicU64::new(0);
/// Late frames since then that got none: too soon after it, or no parcel was free.
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static WRITTEN: AtomicU64 = AtomicU64::new(0);

/// What `VELO_FLIGHT_RECORDER` asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecorderMode {
    Off,
    /// Reports go to the log.
    Log,
    /// Reports are added to a file.
    File(PathBuf),
}

/// Reads the value of `VELO_FLIGHT_RECORDER`: a switch word, or a path, which is told by a slash or
/// a dot in it.
pub fn parse_mode(value: Option<&str>) -> RecorderMode {
    let value = value.unwrap_or_default().trim();
    let is_any = |data_words: &[&str]| {
        data_words
            .iter()
            .any(|data_word| data_word.eq_ignore_ascii_case(value))
    };
    if is_any(&["", "0", "off", "false", "no"]) {
        RecorderMode::Off
    } else if is_any(&["1", "on", "true", "yes"]) {
        RecorderMode::Log
    } else if value.contains(['/', '\\', '.']) {
        RecorderMode::File(value.into())
    } else {
        tracing::warn!(
            value,
            "VELO_FLIGHT_RECORDER: expected 0, 1, or a file path; disabled"
        );
        RecorderMode::Off
    }
}

/// Starts the recorder if `VELO_FLIGHT_RECORDER` asks for it. Only the first call counts.
pub fn init() {
    let mode = parse_mode(env::var("VELO_FLIGHT_RECORDER").ok().as_deref());
    if mode == RecorderMode::Off {
        return;
    }
    qpc_freq();
    ENABLED.store(true, Release);
    WRITER.get_or_init(|| match start_writer(mode.clone()) {
        Ok(writer) => {
            tracing::info!(
                target: TARGET,
                ?mode,
                "flight recorder: armed (64-frame lock-free ring, trigger >33.5ms gap or >20.0ms pre-submit)"
            );
            Some(writer)
        }
        Err(error) => {
            ENABLED.store(false, Release);
            tracing::warn!(target: TARGET, "flight recorder: could not start writer thread: {error}");
            None
        }
    });
}

/// Whether frames are recorded.
#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

pub(super) fn written() -> u64 {
    WRITTEN.load(Relaxed)
}

/// Hands the writer a copy of `ring` if `frame`, its last, was late and no report was made lately.
pub(super) fn offer(ring: &LockFreeFlightRing, frame: &FlightFrame, freq: u64) {
    let reason = frame.trigger_reason(freq);
    if !reason.is_triggered() {
        return;
    }
    if !cooled_down(&LAST, frame.present_end, freq) {
        SKIPPED.fetch_add(1, Relaxed);
        return;
    }
    let Some(Some(writer)) = WRITER.get() else {
        return;
    };
    let dispatched = OUTBOX.iter().any(|parcel| {
        parcel.fill(|summary| {
            summary.present_id = frame.present_id;
            summary.reason = reason;
            summary.freq = freq;
            summary.skipped = SKIPPED.swap(0, Relaxed);
            summary.len = ring.snapshot(&mut summary.frames);
        })
    });
    if dispatched {
        writer.unpark();
    } else {
        SKIPPED.fetch_add(1, Relaxed);
    }
}

/// Moves `last` on to `now` if the cooldown is over. Of two threads at once, one gets `true`.
fn cooled_down(latest: &AtomicU64, current_time: u64, freq: u64) -> bool {
    let previous = latest.load(Relaxed);
    let waiting = previous != 0
        && current_time
            .checked_sub(previous)
            .is_some_and(|ticks| qpc_to_us(ticks, freq) < COOLDOWN_US);
    !waiting
        && latest
            .compare_exchange(previous, current_time.max(1), AcqRel, Relaxed)
            .is_ok()
}

fn start_writer(chosen_mode: RecorderMode) -> io::Result<Thread> {
    let builder = thread::Builder::new().name("velo-flight-rec".into());
    let raw_handle = builder.spawn(move || {
        loop {
            let mut idle = true;
            for parcel in &OUTBOX {
                if let Some(summary) = parcel.take() {
                    summary.write(&chosen_mode);
                    WRITTEN.fetch_add(1, Relaxed);
                    idle = false;
                }
            }
            if idle {
                // An unpark since the last look makes this return at once.
                thread::park();
            }
        }
    })?;
    Ok(raw_handle.thread().clone())
}

const EMPTY: u8 = 0;
const FILLING: u8 = 1;
const FULL: u8 = 2;

/// Room for one report on its way to the writer. `state` says whose it is.
struct Parcel {
    state: AtomicU8,
    report: UnsafeCell<Report>,
}

// SAFETY: `report` is touched only by the thread that moved `state` from EMPTY to FILLING, until it
// sets FULL, and by the single writer from then until it sets EMPTY.
unsafe impl Sync for Parcel {}

impl Parcel {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(EMPTY),
            report: UnsafeCell::new(Report::EMPTY),
        }
    }

    /// Has `fill` write a report, unless the parcel is in use.
    fn fill(&self, fill: impl FnOnce(&mut Report)) -> bool {
        let claimed = self
            .state
            .compare_exchange(EMPTY, FILLING, AcqRel, Relaxed)
            .is_ok();
        if claimed {
            // SAFETY: claimed just now.
            fill(unsafe { &mut *self.report.get() });
            self.state.store(FULL, Release);
        }
        claimed
    }

    /// The report, if there is one. For the writer thread only.
    fn take(&self) -> Option<Report> {
        if self.state.load(Acquire) != FULL {
            return None;
        }
        // SAFETY: FULL makes it the writer's.
        let summary = unsafe { *self.report.get() };
        self.state.store(EMPTY, Release);
        Some(summary)
    }
}

/// The frames up to a late one.
#[derive(Clone, Copy)]
struct Report {
    present_id: u64,
    reason: TriggerReason,
    freq: u64,
    skipped: u64,
    /// How many of `frames` are used.
    len: usize,
    frames: [FlightFrame; RING_LEN],
}

impl Report {
    const EMPTY: Self = Self {
        present_id: 0,
        reason: TriggerReason::None,
        freq: 1,
        skipped: 0,
        len: 0,
        // SAFETY: a frame is integers only.
        frames: unsafe { mem::zeroed() },
    };

    fn write(&self, chosen_mode: &RecorderMode) {
        let text = self.text();
        match chosen_mode {
            RecorderMode::Off => {}
            RecorderMode::Log => tracing::warn!(target: TARGET, "{text}"),
            RecorderMode::File(path) => match append(path, &text) {
                Ok(()) => tracing::warn!(
                    target: TARGET,
                    present_id = self.present_id,
                    reason = self.reason.label(),
                    frames = self.len,
                    path = %path.display(),
                    "flight recorder: wrote 64-frame hitch dump"
                ),
                Err(error) => tracing::warn!(
                    target: TARGET,
                    %error,
                    path = %path.display(),
                    "flight recorder: file write failed; dump follows:\n{text}"
                ),
            },
        }
    }

    /// A line about the report, then a table of the frames in CSV.
    fn text(&self) -> String {
        let mut output = String::with_capacity(160 * (self.len + 1));
        let _ = writeln!(
            output,
            "flight recorder dump: present_id={} reason={} frames={} suppressed={}",
            self.present_id,
            self.reason.label(),
            self.len,
            self.skipped,
        );
        output += "present_id,gap_ms,pre_submit_ms,phases_ms,first_task_ms,submits,max_submit_ms,\
                present_ms,pso_ms,bink_ms,tex_drain_ms,rt_compact,draws,fg\n";
        for frame in &self.frames[..self.len] {
            let _ = self.row(&mut output, frame);
        }
        output
    }

    fn row(&self, contents: &mut String, frame: &FlightFrame) -> fmt::Result {
        let millis = |micros: u64| micros as f64 / 1000.0;
        // Milliseconds from one event to another, or -1 if either did not occur.
        let between = |origin: u64, destination: u64| {
            if origin == 0 || destination == 0 {
                -1.0
            } else {
                let length = millis(qpc_to_us(destination.abs_diff(origin), self.freq));
                if destination < origin {
                    -length
                } else {
                    length
                }
            }
        };
        let begin = frame.prev_present_end;
        let present = if frame.present_end < frame.present_call {
            -1.0
        } else {
            between(frame.present_call, frame.present_end)
        };
        writeln!(
            contents,
            "{},{:.2},{:.2},{:.2},{:.2},{},{:.2},{:.2},{:.2},{:.2},{:.2},{},{},{}",
            frame.present_id,
            millis(frame.frame_gap_us(self.freq)),
            millis(frame.pre_submit_gap_us(self.freq)),
            between(begin, frame.phases_begin),
            between(begin, frame.first_subrender_task),
            frame.submits,
            millis(frame.max_submit_us.into()),
            present,
            millis(frame.pso_wait_us),
            millis(frame.bink_us),
            millis(frame.tex_drain_us),
            frame.rt_compact_count,
            frame.draws,
            format_fg_state(frame.fg_state),
        )
    }
}

fn append(file_path: &Path, contents: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file_path)?;
    file.write_all(contents.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_is_a_switch_or_a_path() {
        for off in [None, Some(""), Some("0"), Some("OFF"), Some("2")] {
            assert_eq!(parse_mode(off), RecorderMode::Off, "{off:?}");
        }
        for enabled in ["1", "true", " Yes "] {
            assert_eq!(parse_mode(Some(enabled)), RecorderMode::Log, "{enabled:?}");
        }
        for file_path in ["C:\\temp\\flight.csv", "flight.csv", "/tmp/flight"] {
            assert_eq!(
                parse_mode(Some(file_path)),
                RecorderMode::File(file_path.into())
            );
        }
    }

    #[test]
    fn a_report_lists_the_times_of_each_frame() {
        // Ticks of a microsecond.
        let location = |micros: u64| 1_000_000 + micros;
        let mut summary = Report {
            present_id: 42,
            reason: TriggerReason::PreSubmitGap,
            freq: 1_000_000,
            skipped: 3,
            len: 1,
            ..Report::EMPTY
        };
        summary.frames[0] = FlightFrame {
            present_id: 42,
            prev_present_end: location(0),
            phases_begin: location(1_000),
            first_submit_begin: location(24_500),
            present_call: location(28_800),
            present_end: location(29_200),
            submits: 4,
            max_submit_us: 3_200,
            draws: 6500,
            ..FlightFrame::default()
        };
        let contents = summary.text();
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[0],
            "flight recorder dump: present_id=42 reason=pre_submit_gap>20.0ms frames=1 suppressed=3"
        );
        assert_eq!(
            lines[2],
            "42,29.20,24.50,1.00,-1.00,4,3.20,0.40,0.00,0.00,0.00,0,6500,off"
        );
        assert_eq!(lines[1].split(',').count(), lines[2].split(',').count());
    }

    #[test]
    fn a_parcel_holds_one_report_until_it_is_taken() {
        let parcel = Parcel::new();
        assert!(parcel.take().is_none());
        assert!(parcel.fill(|summary| summary.present_id = 7));
        assert!(!parcel.fill(|_| unreachable!()));
        assert_eq!(parcel.take().map(|summary| summary.present_id), Some(7));
        assert!(parcel.take().is_none());
    }

    #[test]
    fn reports_keep_their_distance() {
        let latest = AtomicU64::new(0);
        const MHZ: u64 = 1_000_000;
        assert!(cooled_down(&latest, 5, MHZ), "the first");
        assert!(!cooled_down(&latest, 4 + COOLDOWN_US, MHZ));
        assert!(cooled_down(&latest, 5 + COOLDOWN_US, MHZ));
    }
}
