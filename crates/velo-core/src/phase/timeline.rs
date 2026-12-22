//! The timeline of each frame, as a CSV row in the file `VELO_PHASE_LOG` names.
//!
//! Times count from the end of the previous present. Every [`SUMMARY_EVERY`] rows the averages
//! follow, with the render phases that took the longest. For one frame, the one `VELO_GANTT_FRAME`
//! names or the next after [`capture_gantt_next`], each task of the workers is written as well.

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::env;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::mem;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{AcqRel, Relaxed, Release};
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};
use std::time::Instant;

/// A frame with fewer draws is a menu or a loading screen, and gets no row.
const LEAST_DRAWS: u64 = 800;
const SUMMARY_EVERY: u64 = 120;
/// Phases listed in a summary.
const LISTED_PHASES: usize = 15;
/// Workers told apart. Any more share the last place.
const WORKERS: usize = 16;

const COLUMNS: &str = "frame,draws,frame_ms,reflex_ms,tick_ms,flip_ms,post_ms,rp_start_ms,\
    rp_end_ms,rp_dur_ms,sub_first_ms,sub_last_ms,sub_imbal_ms,sub_busy_avg_ms,sub_max_task_ms,\
    sub_max_phase,sub_workers,hsub_n,hsub_first_ms,hsub_last_ms,hsub_tot_ms,hsub_max_ms,copy_ms,\
    pres_start_ms,pres_dur_ms,sub_max_role";

static ENABLED: AtomicBool = AtomicBool::new(false);
static GANTT: AtomicBool = AtomicBool::new(false);
static LOG: OnceLock<(Instant, Mutex<Log>)> = OnceLock::new();

thread_local! {
    /// The part of split work this thread does, and how long it waited in it.
    static ROLE: Cell<(SubrenderRole, u64)> = const { Cell::new((SubrenderRole::None, 0)) };
}

/// The parts a render phase is split into across workers.
#[derive(Clone, Copy, Default)]
pub enum SubrenderRole {
    #[default]
    None,
    A,
    A1,
    A2,
    B,
    C,
    P11A,
    P11B,
}

impl SubrenderRole {
    fn name(self) -> &'static str {
        match self {
            Self::None => "",
            Self::A => "A",
            Self::A1 => "A1",
            Self::A2 => "A2",
            Self::B => "B",
            Self::C => "C",
            Self::P11A => "P11 A",
            Self::P11B => "P11 B",
        }
    }
}

/// Opens the log if `VELO_PHASE_LOG` names one. Call before the hooks are installed.
pub fn init() {
    let Ok(file_path) = env::var("VELO_PHASE_LOG") else {
        return;
    };
    let file_path = file_path.trim();
    if file_path.is_empty() {
        return;
    }
    if let Ok(file) = File::create(file_path) {
        let log = Log::new(Box::new(BufWriter::new(file)));
        let _ = LOG.set((Instant::now(), Mutex::new(log)));
        ENABLED.store(true, Release);
    }
}

#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

/// Microseconds since [`init`]; 0 without a log.
#[inline]
pub fn now_us() -> u64 {
    LOG.get()
        .map_or(0, |(begin, _)| begin.elapsed().as_micros() as u64)
}

/// Has the tasks of the next frame written.
pub fn capture_gantt_next() {
    GANTT.store(true, Release);
}

/// Runs `event` on the log, with the time from before the wait for it.
fn log(event: impl FnOnce(&mut Log, u64)) {
    if !enabled() {
        return;
    }
    let current_time = now_us();
    if let Some((_, log)) = LOG.get() {
        event(
            &mut log.lock().unwrap_or_else(PoisonError::into_inner),
            current_time,
        );
    }
}

/// The title's update begins, after a sleep of `reflex_sleep_us` for latency.
pub fn tick_begin(reflex_sleep_us: u64) {
    log(|log, current_time| {
        log.frame.tick.begin = current_time;
        log.frame.reflex_sleep_us += reflex_sleep_us;
    });
}

pub fn tick_end() {
    log(|log, current_time| log.frame.tick.end = current_time);
}

/// The title changes over to its next frame heap.
pub fn flip() {
    log(|log, current_time| log.frame.flip = current_time);
}

/// The update hands the frame to the render thread.
pub fn frame_posted() {
    log(|log, current_time| log.frame.posted = current_time);
}

pub(super) fn phases_begin() {
    log(|log, current_time| log.frame.phases.begin = current_time);
}

pub(super) fn phases_end() {
    log(|log, current_time| {
        log.frame.phases.end = current_time;
        if GANTT.swap(false, AcqRel) {
            log.end_gantt();
        }
    });
}

/// This thread takes a part of split work, or none.
pub fn set_subrender_role(role: SubrenderRole) {
    ROLE.set((role, 0));
}

/// This thread waited in its part.
pub fn subrender_role_wait(micros: u64) {
    let (role, waited) = ROLE.get();
    ROLE.set((role, waited.saturating_add(micros)));
}

/// The worker `tid` ran a task. `phase` is where the table of its render phase is in the title, and
/// from bit 40 on its number.
pub fn subrender_task(thread_id: u64, start_us: u64, end_us: u64, phase: usize) {
    let (role, waited_us) = ROLE.get();
    let task = Task {
        span: Span {
            begin: start_us,
            end: end_us,
        },
        phase,
        role,
        waited_us,
    };
    log(|log, _| log.task(thread_id, &task, GANTT.load(Relaxed)));
}

/// A submit to the card ran.
pub fn host_submit_done(start_us: u64, end_us: u64) {
    log(|log, _| {
        let submits = &mut log.frame.submits;
        if submits.count == 0 {
            submits.first = start_us;
        }
        submits.count += 1;
        submits.last = end_us;
        let took = end_us.saturating_sub(start_us);
        submits.total_us += took;
        submits.longest_us = submits.longest_us.max(took);
    });
}

/// Copies were sent, in `us`.
pub fn copy_send_done(micros: u64) {
    log(|log, _| log.frame.copy_us += micros);
}

pub fn present_begin() {
    log(|log, current_time| log.frame.present = current_time);
}

/// The present returned, which ends the frame.
pub fn present_end(draws: u64) {
    static GANTT_FRAME: LazyLock<Option<u64>> = LazyLock::new(|| {
        let frame = env::var("VELO_GANTT_FRAME").ok()?.trim().parse().ok()?;
        (frame != 0).then_some(frame)
    });
    log(|log, current_time| {
        if log.end_frame(current_time, draws) == *GANTT_FRAME {
            capture_gantt_next();
        }
    });
}

/// From one time to another, 0 being no time.
#[derive(Clone, Copy, Default)]
struct Span {
    begin: u64,
    end: u64,
}

impl Span {
    fn length(self) -> u64 {
        if self.begin == 0 {
            0
        } else {
            self.end.saturating_sub(self.begin)
        }
    }
}

struct Task {
    span: Span,
    phase: usize,
    role: SubrenderRole,
    waited_us: u64,
}

/// What a worker did in a frame.
#[derive(Clone, Copy, Default)]
struct Worker {
    first: u64,
    last: u64,
    busy_us: u64,
    tasks: u64,
    longest: Longest,
}

#[derive(Clone, Copy, Default)]
struct Longest {
    us: u64,
    phase: usize,
    role: SubrenderRole,
}

#[derive(Default)]
struct Submits {
    count: u32,
    first: u64,
    last: u64,
    total_us: u64,
    longest_us: u64,
}

/// The frame being made.
#[derive(Default)]
struct Frame {
    start: u64,
    tick: Span,
    reflex_sleep_us: u64,
    flip: u64,
    posted: u64,
    phases: Span,
    workers: [Worker; WORKERS],
    submits: Submits,
    copy_us: u64,
    present: u64,
}

/// The workers of a frame together.
#[derive(Default)]
struct Workers {
    count: u64,
    /// The first start and the last end of any.
    first: u64,
    last: u64,
    /// How long the first to finish was without work.
    imbalance_us: u64,
    busy_avg_us: u64,
    longest: Longest,
}

impl Frame {
    fn workers(&self) -> Workers {
        let busy = || {
            self.workers
                .iter()
                .filter(|worker_thread| worker_thread.tasks > 0)
        };
        let total = busy().count() as u64;
        if total == 0 {
            return Workers::default();
        }
        let latest = busy()
            .map(|worker_thread| worker_thread.last)
            .max()
            .unwrap_or(0);
        let soonest = busy()
            .map(|worker_thread| worker_thread.last)
            .min()
            .unwrap_or(0);
        let mut longest = Longest::default();
        for worker_thread in busy() {
            if worker_thread.longest.us > longest.us {
                longest = worker_thread.longest;
            }
        }
        Workers {
            count: total,
            first: busy()
                .map(|worker_thread| worker_thread.first)
                .min()
                .unwrap_or(0),
            last: latest,
            imbalance_us: latest - soonest,
            busy_avg_us: busy()
                .map(|worker_thread| worker_thread.busy_us)
                .sum::<u64>()
                / total,
            longest,
        }
    }
}

/// How often a render phase ran, and for how long.
#[derive(Clone, Copy, Default)]
struct PhaseTotal {
    calls: u64,
    us: u64,
    longest_us: u64,
}

struct Log {
    out: Box<dyn Write + Send>,
    frame: Frame,
    /// Frames ended, with or without a row.
    ended: u64,
    rows: u64,
    /// The place of each worker by its thread id, in the order they were first seen.
    places: HashMap<u64, usize>,
    phases: HashMap<usize, PhaseTotal>,
    /// The sums of [`AVERAGES`].
    sums: [u64; AVERAGES.len()],
}

/// The names the averages have in a summary, in the order [`Log::row`] adds them up.
const AVERAGES: [&str; 15] = [
    "avg_frame",
    "reflex",
    "tick",
    "flip_at",
    "post_at",
    "rp_dur",
    "sub_first",
    "sub_last",
    "sub_imbal",
    "sub_busy_avg",
    "sub_max_task",
    "hsub_tot",
    "hsub_last",
    "copy",
    "pres",
];

fn ms(micros: u64) -> f64 {
    micros as f64 / 1000.0
}

/// A time in milliseconds after `start`, or -1 if there is none.
fn after(begin: u64, time: u64) -> f64 {
    if time == 0 {
        -1.0
    } else {
        time.wrapping_sub(begin) as i64 as f64 / 1000.0
    }
}

impl Log {
    fn new(mut output: Box<dyn Write + Send>) -> Self {
        let _ = writeln!(output, "{COLUMNS}");
        Self {
            out: output,
            frame: Frame::default(),
            ended: 0,
            rows: 0,
            places: HashMap::new(),
            phases: HashMap::new(),
            sums: [0; AVERAGES.len()],
        }
    }

    fn task(&mut self, thread_id: u64, task: &Task, gantt: bool) {
        let following = self.places.len().min(WORKERS - 1);
        let place = *self.places.entry(thread_id).or_insert(following);
        let took = task.span.end.saturating_sub(task.span.begin);

        let worker_thread = &mut self.frame.workers[place];
        if worker_thread.tasks == 0 {
            worker_thread.first = task.span.begin;
        }
        worker_thread.last = task.span.end;
        worker_thread.busy_us += took;
        worker_thread.tasks += 1;
        if took > worker_thread.longest.us {
            worker_thread.longest = Longest {
                us: took,
                phase: task.phase,
                role: task.role,
            };
        }

        let total = self.phases.entry(task.phase).or_default();
        total.calls += 1;
        total.us += took;
        total.longest_us = total.longest_us.max(took);

        if gantt {
            let start = self.frame.phases.begin;
            let _ = writeln!(
                self.out,
                "# GANTT w={place} pid={:2} fn=GAME+0x{:08x} start={:.2}ms end={:.2}ms dur={:.2}ms role={} wait={:.3}ms",
                task.phase >> 40 & 0xFFFF,
                task.phase & 0xFF_FFFF_FFFF,
                after(start, task.span.begin),
                after(start, task.span.end),
                ms(took),
                task.role.name(),
                ms(task.waited_us),
            );
        }
    }

    fn end_gantt(&mut self) {
        let Span { begin, end: finish } = self.frame.phases;
        let _ = writeln!(self.out, "# GANTT_END rp_dur={:.2}ms", after(begin, finish));
        let _ = self.out.flush();
    }

    /// Closes the frame and returns its number.
    fn end_frame(&mut self, current_time: u64, draws: u64) -> Option<u64> {
        let following = Frame {
            start: current_time,
            ..Frame::default()
        };
        let frame = mem::replace(&mut self.frame, following);
        self.ended += 1;
        if draws >= LEAST_DRAWS {
            self.row(&frame, current_time, draws);
            if self.rows % SUMMARY_EVERY == 0 {
                self.summary();
            }
        }
        Some(self.ended)
    }

    fn row(&mut self, frame: &Frame, current_time: u64, draws: u64) {
        let workers = frame.workers();
        let start = frame.start;
        let entire = current_time.saturating_sub(start);
        let present = Span {
            begin: frame.present,
            end: current_time,
        }
        .length();
        let location = |time| after(start, time);
        let _ = writeln!(
            self.out,
            "{},{draws},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},0x{:x},{},{},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{}",
            self.ended,
            ms(entire),
            ms(frame.reflex_sleep_us),
            ms(frame.tick.length()),
            location(frame.flip),
            location(frame.posted),
            location(frame.phases.begin),
            location(frame.phases.end),
            ms(frame.phases.length()),
            location(workers.first),
            location(workers.last),
            ms(workers.imbalance_us),
            ms(workers.busy_avg_us),
            ms(workers.longest.us),
            workers.longest.phase,
            workers.count,
            frame.submits.count,
            location(frame.submits.first),
            location(frame.submits.last),
            ms(frame.submits.total_us),
            ms(frame.submits.longest_us),
            ms(frame.copy_us),
            location(frame.present),
            ms(present),
            workers.longest.role.name(),
        );
        self.rows += 1;
        let since_start = |time: u64| time.saturating_sub(start);
        let values = [
            entire,
            frame.reflex_sleep_us,
            frame.tick.length(),
            since_start(frame.flip),
            since_start(frame.posted),
            frame.phases.length(),
            since_start(workers.first),
            since_start(workers.last),
            workers.imbalance_us,
            workers.busy_avg_us,
            workers.longest.us,
            frame.submits.total_us,
            since_start(frame.submits.last),
            frame.copy_us,
            present,
        ];
        for (running_sum, value) in self.sums.iter_mut().zip(values) {
            *running_sum += value;
        }
    }

    fn summary(&mut self) {
        let table_rows = self.rows as f64;
        let _ = write!(self.out, "# SUMMARY ow_n={}", self.rows);
        for (name, running_sum) in AVERAGES.iter().zip(self.sums) {
            let _ = write!(
                self.out,
                " {name}={:.2}ms",
                running_sum as f64 / table_rows / 1000.0
            );
        }
        let _ = writeln!(self.out);

        let mut phases: Vec<_> = self.phases.iter().collect();
        phases.sort_by_key(|(_, total)| Reverse(total.us));
        for (phase, total) in phases.into_iter().take(LISTED_PHASES) {
            let _ = writeln!(
                self.out,
                "# PHASE vtable=GAME+0x{phase:x} calls={} avg_ms={:.3} tot_ms_per_fr={:.2} max_ms={:.2}",
                total.calls,
                total.us as f64 / total.calls.max(1) as f64 / 1000.0,
                total.us as f64 / table_rows / 1000.0,
                ms(total.longest_us),
            );
        }
        let _ = self.out.flush();
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Arc;

    use super::*;

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, raw_bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(raw_bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Shared {
        fn lines(&self) -> Vec<String> {
            let raw_bytes = self.0.lock().unwrap().clone();
            let contents = String::from_utf8(raw_bytes).unwrap();
            contents.lines().map(str::to_owned).collect()
        }
    }

    fn task(begin: u64, finish: u64, phase: usize) -> Task {
        Task {
            span: Span { begin, end: finish },
            phase,
            role: SubrenderRole::A1,
            waited_us: 0,
        }
    }

    #[test]
    fn a_row_has_the_times_of_its_frame() {
        let shared = Shared::default();
        let mut log = Log::new(Box::new(shared.clone()));
        log.end_frame(10_000, 0);
        log.frame.tick = Span {
            begin: 11_000,
            end: 14_000,
        };
        log.frame.phases = Span {
            begin: 12_000,
            end: 20_000,
        };
        log.task(7, &task(12_500, 15_500, 0x10), false);
        log.task(8, &task(13_000, 14_000, 0x20), false);
        log.frame.present = 25_000;
        assert_eq!(log.end_frame(26_000, 900), Some(2));
        let lines = shared.lines();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[1],
            "2,900,16.00,0.00,3.00,-1.00,-1.00,2.00,10.00,8.00,2.50,5.50,1.50,2.00,3.00,0x10,2,0,-1.00,-1.00,0.00,0.00,0.00,15.00,1.00,A1"
        );
        assert_eq!(lines[0].split(',').count(), lines[1].split(',').count());
    }

    #[test]
    fn a_summary_follows_enough_rows() {
        let shared = Shared::default();
        let mut log = Log::new(Box::new(shared.clone()));
        for frame in 1..=SUMMARY_EVERY {
            log.task(1, &task(frame * 10_000, frame * 10_000 + 500, 0x30), false);
            log.end_frame(frame * 10_000 + 1_000, 1_000);
            log.end_frame(frame * 10_000 + 2_000, 5);
        }
        let lines = shared.lines();
        assert_eq!(lines.len() as u64, 1 + SUMMARY_EVERY + 2);
        let summary = &lines[lines.len() - 2];
        assert!(summary.starts_with("# SUMMARY ow_n=120 avg_frame="));
        assert!(summary.contains(" sub_max_task=0.50ms "));
        assert_eq!(
            lines[lines.len() - 1],
            "# PHASE vtable=GAME+0x30 calls=120 avg_ms=0.500 tot_ms_per_fr=0.50 max_ms=0.50"
        );
    }

    #[test]
    fn tasks_are_listed_in_a_capture() {
        let shared = Shared::default();
        let mut log = Log::new(Box::new(shared.clone()));
        log.frame.phases = Span {
            begin: 1_000,
            end: 5_000,
        };
        log.task(1, &task(2_000, 3_500, 11 << 40 | 0x1234), true);
        log.end_gantt();
        assert_eq!(
            shared.lines()[1..],
            [
                "# GANTT w=0 pid=11 fn=GAME+0x00001234 start=1.00ms end=2.50ms dur=1.50ms role=A1 wait=0.000ms",
                "# GANTT_END rp_dur=4.00ms",
            ]
        );
    }
}
