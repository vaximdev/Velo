//! Optional VELO_THIN_TRACE_MS diagnostics. Only the last recording to finish
//! is summarized. Its lifetime can begin well before the submission.

use super::{Recording, held};
use crate::host;
use std::fmt;
use std::mem;
use std::sync::Arc;
use std::time::{Duration, Instant};

const CAPACITY: usize = 64;

#[cfg(windows)]
fn thread_cycles() -> Option<u64> {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::GetCurrentThread;

    // The windows-sys binding needs the separate WindowsProgramming feature.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> i32;
    }
    let mut cycles = 0;
    // SAFETY: the pseudo-handle is valid on this thread and the output is
    // writable for the duration of the synchronous query.
    let succeeded = unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) };
    (succeeded != 0).then_some(cycles)
}

#[cfg(not(windows))]
fn thread_cycles() -> Option<u64> {
    None
}

pub(super) struct Start {
    at: Instant,
    cycles: Option<u64>,
}

impl Start {
    pub(super) fn now() -> Self {
        let cycles = thread_cycles();
        Self {
            at: Instant::now(),
            cycles,
        }
    }

    pub(super) fn finish(self, calls: u64, closed: bool, worker_thread: bool) -> Chunk {
        let duration = self.at.elapsed();
        let cycles = self
            .cycles
            .and_then(|earlier| thread_cycles()?.checked_sub(earlier));
        Chunk {
            start: self.at,
            duration,
            calls,
            closed,
            worker: worker_thread,
            tid: host::thread_id(),
            cycles,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Chunk {
    start: Instant,
    duration: Duration,
    calls: u64,
    closed: bool,
    worker: bool,
    tid: u32,
    cycles: Option<u64>,
}

#[derive(Clone, Default)]
pub(super) struct RecordingTrace {
    pub(super) queued: Option<Instant>,
    pub(super) handoffs: usize,
    finished: Option<Instant>,
    queue_us: u64,
    translate_us: u64,
    longest_chunk_us: u64,
    // Inline in the optional Arc. Overwrite the oldest entry so CLOSE and
    // the tail of a long recording are always available.
    history: Vec<Chunk>,
    overflow: usize,
    dropped_until: Option<Instant>,
}

pub(super) fn last_done(
    slots: &[Option<Arc<Recording>>],
    submit: Instant,
) -> Option<Arc<RecordingTrace>> {
    slots
        .iter()
        .flatten()
        .filter_map(|item| {
            let nested = held(&item.inner);
            let this_trace = nested.trace.as_ref()?;
            (this_trace.finished? >= submit).then(|| Arc::clone(this_trace))
        })
        .max_by_key(|item| item.finished)
}

impl RecordingTrace {
    pub(super) fn resume(&mut self, current_time: Instant) {
        if let Some(queued) = self.queued.take() {
            self.queue_us += current_time.saturating_duration_since(queued).as_micros() as u64;
        }
    }

    pub(super) fn chunk(&mut self, sample: Chunk) {
        let micros = sample.duration.as_micros() as u64;
        self.translate_us += micros;
        self.longest_chunk_us = self.longest_chunk_us.max(micros);
        if self.history.len() < CAPACITY {
            self.history.push(sample);
        } else {
            let previous = mem::replace(&mut self.history[self.overflow % CAPACITY], sample);
            self.dropped_until = Some(previous.start + previous.duration);
            self.overflow += 1;
        }
        if sample.closed {
            // Includes the return to the recording lock after translating CLOSE.
            self.finished = Some(Instant::now());
        }
    }

    fn chunks(&self) -> impl Iterator<Item = &Chunk> {
        let (newer, older) = self.history.split_at(self.overflow % CAPACITY);
        older.iter().chain(newer)
    }

    fn window(&self, submit: Instant, finished: Instant) -> Window {
        // Only one translator owns this recording at a time. Its intervals
        // are ordered and disjoint. Clip before rounding to microseconds.
        let mut cursor = self.dropped_until.unwrap_or(submit).clamp(submit, finished);
        let mut w = Window {
            unknown: cursor - submit,
            ..Window::default()
        };
        for chunk in self.chunks() {
            let begin = chunk.start.max(cursor);
            let finish = (chunk.start + chunk.duration).min(finished);
            if begin >= finish {
                continue;
            }
            let overlap = finish - begin;
            if w.translate.is_zero() {
                w.leading = begin - cursor;
            } else {
                w.inter_chunk += begin - cursor;
            }
            w.translate += overlap;
            if chunk.closed {
                // This chunk can contain earlier calls in addition to CLOSE.
                w.close_chunk += overlap;
            }
            // Thread cycles are counts, not elapsed time. There is no way
            // to assign them or individual calls to a fraction of a chunk.
            if overlap == chunk.duration {
                w.full_chunks += 1;
                w.full_calls += chunk.calls;
                if let Some(cycles) = chunk.cycles {
                    w.cycle_samples += 1;
                    w.full_cycles += cycles;
                }
            } else {
                w.partial_chunks += 1;
            }
            cursor = finish;
        }
        w.trailing = finished - cursor;
        w
    }

    pub(super) fn report(&self, submit: Instant) {
        let Some(finished) = self.finished else {
            return;
        };
        let w = self.window(submit, finished);
        tracing::info!(
            finished_after_submit_us = (finished - submit).as_micros() as u64,
            queue_us = self.queue_us,
            translate_us = self.translate_us,
            longest_chunk_us = self.longest_chunk_us,
            handoffs = self.handoffs,
            chunks = self.overflow + self.history.len(),
            "deferred lists: lifetime of the last recording to finish in this batch"
        );
        tracing::info!(
            translate_overlap_us = w.translate.as_micros() as u64,
            close_chunk_overlap_us = w.close_chunk.as_micros() as u64,
            uncovered_us = (w.leading + w.inter_chunk + w.trailing).as_micros() as u64,
            leading_us = w.leading.as_micros() as u64,
            inter_chunk_us = w.inter_chunk.as_micros() as u64,
            trailing_us = w.trailing.as_micros() as u64,
            overflow_chunks = self.overflow,
            unknown_us = w.unknown.as_micros() as u64,
            full_chunks = w.full_chunks,
            partial_chunks = w.partial_chunks,
            full_calls = w.full_calls,
            full_cycles = w.full_cycles,
            cycle_samples = w.cycle_samples,
            timeline = %Timeline(self, submit),
            "deferred lists: last recording during submission (start_ns,duration_ns,calls,close,tid,worker,whole_chunk_cycles)"
        );
    }
}

#[derive(Default)]
struct Window {
    translate: Duration,
    close_chunk: Duration,
    leading: Duration,
    inter_chunk: Duration,
    trailing: Duration,
    unknown: Duration,
    full_chunks: usize,
    partial_chunks: usize,
    full_calls: u64,
    full_cycles: u64,
    cycle_samples: usize,
}

// Signed offsets from submission. Each row describes the *whole* chunk,
// even when it straddles the start of the window.
struct Timeline<'a>(&'a RecordingTrace, Instant);

impl fmt::Display for Timeline<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, chunk) in self.0.chunks().enumerate() {
            if index != 0 {
                formatter.write_str(";")?;
            }
            let displacement = chunk.start.saturating_duration_since(self.1).as_nanos() as i128
                - self.1.saturating_duration_since(chunk.start).as_nanos() as i128;
            write!(
                formatter,
                "{displacement},{},{},{},{},{},",
                chunk.duration.as_nanos(),
                chunk.calls,
                u8::from(chunk.closed),
                chunk.tid,
                u8::from(chunk.worker)
            )?;
            match chunk.cycles {
                Some(this_cycles) => write!(formatter, "{this_cycles}")?,
                None => formatter.write_str("-")?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us(number: u64) -> Duration {
        Duration::from_micros(number)
    }

    fn sample(begin: Instant, duration: Duration, closed: bool) -> Chunk {
        Chunk {
            start: begin,
            duration,
            calls: 7,
            closed,
            worker: true,
            tid: 23,
            cycles: Some(50),
        }
    }

    #[test]
    fn worker_then_inline_drain_record_the_actual_calls_and_close() {
        let mut front = super::super::Front::default();
        front.begin(0, std::ptr::null());
        let this_recording = front.recording.clone().unwrap();
        // Enable tracing just for this fixture and reserve both drains locally.
        {
            let mut nested = held(&this_recording.inner);
            nested.trace = Some(Arc::default());
            nested.scheduled = true;
        }
        front.hand_over();
        assert!(this_recording.run(true).is_none());
        held(&this_recording.inner).scheduled = true;
        front.close();
        assert!(this_recording.run(false).is_none());
        let snapshot = held(&this_recording.inner).trace.clone().unwrap();
        let table_rows: Vec<_> = snapshot
            .chunks()
            .map(|chunk| (chunk.calls, chunk.worker, chunk.closed))
            .collect();
        assert_eq!(table_rows, [(1, true, false), (1, false, true)]);
        assert!(snapshot.finished.is_some());
    }

    #[test]
    fn queue_time_counts_only_scheduled_intervals() {
        let begin = Instant::now();
        let mut recording_trace = RecordingTrace {
            queued: Some(begin),
            ..Default::default()
        };
        recording_trace.resume(begin + us(75));
        recording_trace.resume(begin + us(100));
        recording_trace.chunk(sample(begin + us(100), us(22), false));
        recording_trace.chunk(sample(begin + us(130), us(49), false));
        recording_trace.queued = Some(begin + us(200));
        recording_trace.resume(begin + us(250));
        assert_eq!(
            (
                recording_trace.queue_us,
                recording_trace.translate_us,
                recording_trace.longest_chunk_us
            ),
            (125, 71, 49)
        );
    }

    #[test]
    fn clip_both_boundaries_without_charging_whole_chunk_calls_or_cycles() {
        let base = Instant::now();
        let mut recording_trace = RecordingTrace::default();
        for (begin, finish) in [(0, 10), (10, 18), (20, 24), (27, 33), (35, 40), (40, 55)] {
            recording_trace.chunk(sample(base + us(begin), us(finish - begin), false));
        }
        let w = recording_trace.window(base + us(15), base + us(30));
        assert_eq!(w.translate, us(10));
        assert_eq!(
            (w.leading, w.inter_chunk, w.trailing),
            (us(0), us(5), us(0))
        );
        assert_eq!((w.full_chunks, w.partial_chunks, w.full_calls), (1, 2, 7));
        assert_eq!((w.cycle_samples, w.full_cycles), (1, 50));

        let w = recording_trace.window(base + us(18), base + us(27));
        assert_eq!((w.leading, w.translate, w.trailing), (us(2), us(4), us(3)));
        assert_eq!((w.inter_chunk, w.partial_chunks), (us(0), 0));
        let w = recording_trace.window(base + us(11), base + us(13));
        assert_eq!((w.translate, w.full_calls, w.full_cycles), (us(2), 0, 0));
        assert_eq!(w.partial_chunks, 1);
    }

    #[test]
    fn distinguish_close_chunk_from_finish_and_preserve_worker_identity() {
        let base = Instant::now();
        let mut recording_trace = RecordingTrace::default();
        recording_trace.chunk(sample(base, us(8), false));
        assert!(recording_trace.finished.is_none());
        recording_trace.chunk(Chunk {
            tid: 42,
            worker: false,
            cycles: None,
            calls: 3,
            ..sample(base + us(10), us(6), true)
        });
        assert!(recording_trace.finished.is_some());
        let submit = base + us(5);
        let w = recording_trace.window(submit, base + us(20));
        assert_eq!(
            (w.translate, w.close_chunk, w.inter_chunk, w.trailing),
            (us(9), us(6), us(2), us(4))
        );
        assert_eq!((w.full_calls, w.cycle_samples, w.full_cycles), (3, 0, 0));
        assert_eq!(
            recording_trace
                .window(base + us(14), base + us(20))
                .close_chunk,
            us(2)
        );
        assert_eq!(
            Timeline(&recording_trace, submit).to_string(),
            "-5000,8000,7,0,23,1,50;5000,6000,3,1,42,0,-"
        );
    }

    #[test]
    fn overflow_keeps_the_tail_and_marks_only_the_unobserved_prefix_unknown() {
        let base = Instant::now();
        let mut recording_trace = RecordingTrace::default();
        for index in 0..130 {
            recording_trace.chunk(sample(base + us(index * 2), us(1), index == 129));
        }
        assert_eq!(recording_trace.overflow, 66);
        assert_eq!(recording_trace.chunks().count(), CAPACITY);
        assert!(recording_trace.history.len() <= CAPACITY);
        assert_eq!(
            recording_trace.chunks().next().unwrap().start,
            base + us(132)
        );
        assert!(recording_trace.chunks().last().unwrap().closed);
        assert_eq!(recording_trace.translate_us, 130);
        let w = recording_trace.window(base + us(100), base + us(260));
        assert_eq!((w.unknown, w.leading, w.translate), (us(31), us(1), us(64)));
        assert_eq!(
            (w.inter_chunk, w.trailing, w.close_chunk),
            (us(63), us(1), us(1))
        );
        let w = recording_trace.window(base + us(256), base + us(260));
        assert_eq!(
            (w.unknown, w.translate, w.inter_chunk),
            (us(0), us(2), us(1))
        );
    }

    #[test]
    fn selection_shares_only_the_last_finished_snapshot() {
        let base = Instant::now();
        let task = |finished| {
            let r = Arc::new(Recording::new(0));
            held(&r.inner).trace = Some(Arc::new(RecordingTrace {
                finished,
                ..Default::default()
            }));
            r
        };
        let latest = task(Some(base + us(9)));
        let slots = [
            None,
            Some(task(None)),
            Some(latest.clone()),
            Some(task(Some(base + us(4)))),
        ];
        assert!(last_done(&slots, base + us(10)).is_none());
        assert_eq!(
            last_done(&slots, base).unwrap().finished,
            Some(base + us(9))
        );
        let snapshot = last_done(&slots, base + us(9)).unwrap();
        let mut nested = held(&latest.inner);
        assert!(Arc::ptr_eq(&snapshot, nested.trace.as_ref().unwrap()));
        nested
            .trace_mut()
            .unwrap()
            .chunk(sample(base + us(10), us(2), false));
        assert!(snapshot.history.is_empty());
    }
}
