use crate::perf_flags;
use crate::submitzones;
use std::cell::Cell;
use std::env;
use std::marker::PhantomData;
use std::mem;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::mpsc::{Receiver, SyncSender};
use std::thread::Builder;
use std::time::{Duration, Instant};

use crate::submitzones::Place;

const DEFAULT_MS: u64 = 12;
const STAGES: usize = 21;
const NAMES: [&str; STAGES] = [
    "sweep",
    "lock",
    "plan",
    "blocked",
    "begin",
    "ask_once",
    "steps",
    "preludes",
    "flush",
    "snapshots",
    "pieces_send",
    "texture_send",
    "small_send",
    "card_before",
    "execute",
    "after",
    "sync",
    "most",
    "reap",
    "reap_wait",
    "other",
];
const SHOWN: usize = 5;
const GAP: Duration = Duration::from_millis(250);
const QUEUED: usize = 16;

fn stage(place: Place) -> usize {
    match place {
        Place::Sweep => 0,
        Place::Lock => 1,
        Place::Plan => 2,
        Place::Blocked => 3,
        Place::Begin => 4,
        Place::AskOnce => 5,
        Place::Steps => 6,
        Place::Preludes => 7,
        Place::Flush => 8,
        Place::Snapshots => 9,
        Place::PiecesSend => 10,
        Place::TextureSend => 11,
        Place::SmallSend => 12,
        Place::CardBefore => 13,
        Place::Execute => 14,
        Place::After => 15,
        Place::Sync => 16,
        Place::Most => 17,
        Place::Reap => 18,
        Place::ReapWait => 19,
        _ => 20,
    }
}

pub(super) fn threshold_from(raw: Option<&str>) -> Option<Duration> {
    let raw = raw?.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("off") {
        return None;
    }
    let millis: u64 = match raw.parse() {
        Ok(millis) => millis,
        Err(_) => {
            tracing::warn!(
                "ignoring VELO_SLOW_SUBMIT_MS={raw:?}: expected whole milliseconds, 0, or off"
            );
            return None;
        }
    };
    (millis > 0).then(|| Duration::from_millis(millis))
}

struct Settings {
    info_phases: bool,
    threshold: Option<Duration>,
}

impl Settings {
    fn from_env(contents: Option<&str>, details_phases: bool) -> Self {
        Self {
            info_phases: details_phases,
            threshold: threshold_from(contents),
        }
    }
}

fn settings() -> &'static Settings {
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        let raw_value = env::var("VELO_SLOW_SUBMIT_MS").ok();
        Settings::from_env(
            raw_value.as_deref(),
            perf_flags::submit_phase_clocks_enabled(),
        )
    })
}

struct Clock {
    started: Instant,
    at: Instant,
    stage: usize,
    spent: [Duration; STAGES],
}

impl Clock {
    fn new(current_time: Instant) -> Self {
        Self {
            started: current_time,
            at: current_time,
            stage: STAGES - 1,
            spent: [Duration::ZERO; STAGES],
        }
    }

    fn to_at(&mut self, place: Place, current_time: Instant) {
        self.spent[self.stage] += current_time.saturating_duration_since(self.at);
        self.at = current_time;
        self.stage = stage(place);
    }

    fn finish(&mut self, current_time: Instant) -> Duration {
        self.spent[self.stage] += current_time.saturating_duration_since(self.at);
        self.at = current_time;
        current_time.saturating_duration_since(self.started)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Detail {
    TexCreate,
    TexEventsDue,
    UploadAlloc,
    Ecl,
    CopyWait,
    Copyback,
    DrainHeld,
    PresentWait,
}

const DETAILS: [&str; 8] = [
    "tex_create",
    "texevents::due",
    "upload_alloc",
    "ecl",
    "copy_wait",
    "copyback::behind",
    "drain_held",
    "present_wait",
];

struct DetailClock {
    spent: [Duration; DETAILS.len()],
    active: Option<(Detail, Instant)>,
}

thread_local! {
    static DETAIL: Cell<Option<DetailClock>> = const { Cell::new(None) };
}

pub(crate) struct Measuring(Option<Detail>);

impl DetailClock {
    fn switch(&mut self, following: Option<Detail>, current_time: Instant) -> Option<Detail> {
        let earlier = mem::replace(
            &mut self.active,
            following.map(|detail| (detail, current_time)),
        );
        earlier.map(|(detail, location)| {
            self.spent[detail as usize] += current_time.saturating_duration_since(location);
            detail
        })
    }
}

impl Drop for Measuring {
    fn drop(&mut self) {
        let _ = DETAIL.try_with(|cell| {
            if let Some(mut clock) = cell.take() {
                clock.switch(self.0, Instant::now());
                cell.set(Some(clock));
            }
        });
    }
}

#[inline]
pub(crate) fn begin_detail(detail: Detail) -> Option<Measuring> {
    settings().threshold?;
    DETAIL
        .try_with(|cell| {
            let mut clock = cell.take()?;
            let previous = clock.switch(Some(detail), Instant::now());
            cell.set(Some(clock));
            Some(Measuring(previous))
        })
        .ok()
        .flatten()
}

#[inline]
pub(crate) fn measure<T>(detail: Detail, workload: impl FnOnce() -> T) -> T {
    let _timer = begin_detail(detail);
    workload()
}

pub(super) fn report<T>(label: &'static str, detail: Detail, workload: impl FnOnce() -> T) -> T {
    if settings().threshold.is_none() {
        return workload();
    }
    let mut stages = Stages::begin(false, 0);
    stages.label = label;
    measure(detail, workload)
}

struct Sample {
    label: &'static str,
    detail: [Duration; DETAILS.len()],
    spent: [Duration; STAGES],
    total: Duration,
    ended: Instant,
    late: bool,
    lists: usize,
    skipped: u64,
    warn: bool,
}

struct Limiter {
    last: Option<Instant>,
    skipped: u64,
}

impl Limiter {
    const fn new() -> Self {
        Self {
            last: None,
            skipped: 0,
        }
    }

    fn admit(&mut self, current_time: Instant) -> Option<u64> {
        if self
            .last
            .is_some_and(|latest| current_time.saturating_duration_since(latest) < GAP)
        {
            self.skipped += 1;
            return None;
        }
        Some(mem::take(&mut self.skipped))
    }

    fn wrote(&mut self, current_time: Instant) {
        self.last = Some(current_time);
    }
}

static DROPPED: AtomicU64 = AtomicU64::new(0);

struct TimeCounter {
    ns: AtomicU64,
    max_us: AtomicU64,
}

impl TimeCounter {
    const fn new() -> Self {
        Self {
            ns: AtomicU64::new(0),
            max_us: AtomicU64::new(0),
        }
    }

    fn add(&self, time: Duration) {
        if !time.is_zero() {
            self.ns.fetch_add(time.as_nanos() as u64, Ordering::Relaxed);
            self.max_us
                .fetch_max(time.as_micros() as u64, Ordering::Relaxed);
        }
    }

    fn read(&self) -> (u64, u64) {
        (
            self.ns.load(Ordering::Relaxed) / 1_000,
            self.max_us.load(Ordering::Relaxed),
        )
    }
}

static PHASES: [TimeCounter; STAGES] = [const { TimeCounter::new() }; STAGES];
static TOTAL: TimeCounter = TimeCounter::new();
static ASK_ONCE_STEPS: TimeCounter = TimeCounter::new();
static TEX_DRAIN: TimeCounter = TimeCounter::new();
static WORKER_REAP: TimeCounter = TimeCounter::new();
static HELD_WAIT: [TimeCounter; 5] = [const { TimeCounter::new() }; 5];
static SUBMITS: AtomicU64 = AtomicU64::new(0);

#[inline(never)]
pub(crate) fn info_start() -> Option<Instant> {
    (settings().info_phases && tracing::enabled!(tracing::Level::INFO)).then(Instant::now)
}

pub(super) fn record_worker_reap(begin: Option<Instant>) {
    if let Some(begin) = begin {
        WORKER_REAP.add(begin.elapsed());
    }
}

#[inline(never)]
pub(super) fn record_tex_drain(begin: Option<Instant>) {
    if let Some(begin) = begin {
        TEX_DRAIN.add(begin.elapsed());
    }
}

pub(crate) fn record_held_wait(queue_kind: u32, begin: Option<Instant>) {
    if let Some(begin) = begin {
        HELD_WAIT[queue_kind.min(4) as usize].add(begin.elapsed());
    }
}

pub(super) fn info_line() {
    let submits = SUBMITS.load(Ordering::Relaxed);
    if submits == 0 {
        return;
    }
    let phases = PHASES.each_ref().map(TimeCounter::read);
    tracing::info!(
        submits,
        submit_us = ?TOTAL.read(),
        lock_wait_us = ?phases[stage(Place::Lock)],
        tex_drain_us = ?TEX_DRAIN.read(),
        ask_once_steps_us = ?ASK_ONCE_STEPS.read(),
        execute_lists_us = ?phases[stage(Place::Execute)],
        reap_us = ?phases[stage(Place::Reap)],
        reap_wait_us = ?phases[stage(Place::ReapWait)],
        worker_reap_us = ?WORKER_REAP.read(),
        held_wait_us = ?HELD_WAIT.each_ref().map(TimeCounter::read),
        phases_us = ?NAMES.iter().copied().zip(phases).collect::<Vec<_>>(),
        "host submit cumulative timings (total, max; held waits by queue kind)"
    );
}

fn writer() -> Option<&'static SyncSender<Sample>> {
    static WRITER: OnceLock<Option<SyncSender<Sample>>> = OnceLock::new();
    WRITER
        .get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel(QUEUED);
            match Builder::new()
                .name("velo-slow-submit".into())
                .spawn(move || write_lines(rx, &DROPPED, Instant::now, |text| {
                    if settings().threshold.is_some() {
                        tracing::warn!("{text}");
                    } else {
                        tracing::info!("{text}");
                    }
                }))
            {
                Ok(_) => Some(tx),
                Err(err) => {
                    tracing::warn!("host: no slow submission lines this run, their writer thread did not start: {err}");
                    None
                }
            }
        })
        .as_ref()
}

pub(super) fn start() {
    let settings = settings();
    if settings.threshold.is_some()
        || (settings.info_phases && tracing::enabled!(tracing::Level::INFO))
    {
        writer();
    }
}

fn hand_off(writer: &SyncSender<Sample>, sample: Sample, discarded: &AtomicU64) {
    if writer.try_send(sample).is_err() {
        discarded.fetch_add(1, Ordering::Relaxed);
    }
}

fn write_lines(
    samples: Receiver<Sample>,
    discarded: &AtomicU64,
    mut current_time: impl FnMut() -> Instant,
    mut write: impl FnMut(String),
) {
    let mut submissions = Limiter::new();
    let mut presents = Limiter::new();
    let mut releases = Limiter::new();
    for mut sample in samples {
        let limiter = match sample.label {
            "present" => &mut presents,
            "release_held helper" => &mut releases,
            _ => &mut submissions,
        };
        let Some(skipped) = limiter.admit(sample.ended) else {
            continue;
        };
        sample.skipped = skipped + discarded.swap(0, Ordering::Relaxed);
        write(line(&sample));
        limiter.wrote(current_time());
    }
}

pub(super) struct Stages {
    label: &'static str,
    outer: Option<DetailClock>,
    detailed: bool,
    _thread_local: PhantomData<*const ()>,
    clock: Option<(Clock, Duration, &'static SyncSender<Sample>)>,
    info_clock: Option<Clock>,
    info: bool,
    warn: bool,
    late: bool,
    lists: usize,
}

impl Stages {
    pub(super) fn begin(late: bool, lists: usize) -> Self {
        let settings = settings();
        let log_details = settings.info_phases && tracing::enabled!(tracing::Level::INFO);
        Self::begin_with(settings, log_details, writer, Instant::now, late, lists)
    }

    fn begin_with(
        settings: &Settings,
        log_details: bool,
        writer: impl FnOnce() -> Option<&'static SyncSender<Sample>>,
        current_time: impl FnOnce() -> Instant,
        late: bool,
        lists: usize,
    ) -> Self {
        let details = settings.info_phases && lists != 0 && log_details;
        let threshold = settings
            .threshold
            .or_else(|| details.then(|| Duration::from_millis(DEFAULT_MS)));
        let warning = threshold.and_then(|threshold| Some((threshold, writer()?)));
        let (clock, details_clock) = match warning {
            Some((threshold, writer)) => {
                (Some((Clock::new(current_time()), threshold, writer)), None)
            }
            None => (None, details.then(|| Clock::new(current_time()))),
        };
        let detailed = settings.threshold.is_some() && clock.is_some();
        let outer = if detailed {
            DETAIL.with(|d| {
                d.replace(Some(DetailClock {
                    spent: [Duration::ZERO; DETAILS.len()],
                    active: None,
                }))
            })
        } else {
            None
        };
        Self {
            label: "submission",
            clock,
            info_clock: details_clock,
            info: details,
            warn: settings.threshold.is_some(),
            outer,
            detailed,
            _thread_local: PhantomData,
            late,
            lists,
        }
    }

    #[inline(never)]
    pub(super) fn to(&mut self, place: Place) {
        submitzones::to(place);
        self.clock_to(place);
    }

    /// Refine the timings inside a Tracy zone without ending its parent.
    #[inline(never)]
    pub(super) fn clock_to(&mut self, place: Place) {
        self.to_with(place, Instant::now);
    }

    fn to_with(&mut self, place: Place, current_time: impl FnOnce() -> Instant) {
        if let Some((clock, _, _)) = &mut self.clock {
            clock.to_at(place, current_time());
        } else if let Some(clock) = &mut self.info_clock {
            clock.to_at(place, current_time());
        }
    }

    fn finish_with(&mut self, current_time: impl FnOnce() -> Instant) {
        let (clock, warning) = match self.clock.take() {
            Some((clock, threshold, writer)) => (Some(clock), Some((threshold, writer))),
            None => (self.info_clock.take(), None),
        };
        let Some(mut clock) = clock else {
            return;
        };
        let current_time = current_time();
        let total = clock.finish(current_time);
        if self.info {
            for (counter, time) in PHASES.iter().zip(clock.spent) {
                counter.add(time);
            }
            ASK_ONCE_STEPS
                .add(clock.spent[stage(Place::AskOnce)] + clock.spent[stage(Place::Steps)]);
            TOTAL.add(total);
            SUBMITS.fetch_add(1, Ordering::Relaxed);
        }
        let Some((threshold, writer)) = warning else {
            return;
        };
        let detail = if self.detailed {
            DETAIL
                .try_with(|d| d.replace(self.outer.take()))
                .ok()
                .flatten()
                .map_or([Duration::ZERO; DETAILS.len()], |clock| clock.spent)
        } else {
            [Duration::ZERO; DETAILS.len()]
        };
        if total < threshold {
            return;
        }
        let sample = Sample {
            label: self.label,
            detail,
            spent: clock.spent,
            total,
            ended: current_time,
            late: self.late,
            lists: self.lists,
            skipped: 0,
            warn: self.warn,
        };
        hand_off(writer, sample, &DROPPED);
    }
}

impl Drop for Stages {
    fn drop(&mut self) {
        self.finish_with(Instant::now);
    }
}

fn line(sample: &Sample) -> String {
    let spent = &sample.spent;
    let mut order: Vec<usize> = (0..STAGES)
        .filter(|&index| !spent[index].is_zero())
        .collect();
    order.sort_by(|&first, &second| spent[second].cmp(&spent[first]).then(first.cmp(&second)));
    let stages = order
        .iter()
        .take(if sample.warn { SHOWN } else { STAGES })
        .map(|&this_order| {
            format!(
                "{} {:.2}",
                NAMES[this_order],
                spent[this_order].as_secs_f64() * 1e3
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let details = DETAILS
        .iter()
        .zip(sample.detail)
        .filter(|(_, time)| !time.is_zero())
        .map(|(name, time)| format!("{name} {:.2}", time.as_secs_f64() * 1e3))
        .collect::<Vec<_>>()
        .join(", ");
    let suffix = if details.is_empty() {
        String::new()
    } else {
        format!("; detail {details}")
    };
    let label = sample.label;
    let total = sample.total.as_secs_f64() * 1e3;
    if label != "submission" {
        return format!(
            "host: slow {label} {total:.2} ms{suffix}; {} more since the last line",
            sample.skipped
        );
    }
    format!(
        "host: slow {label} {total:.2} ms ({} lists, {}): {stages}{suffix}; {} more since the last line",
        sample.lists,
        if sample.late {
            "sent ahead"
        } else {
            "waited for"
        },
        sample.skipped,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn ms(amount: f64) -> Duration {
        Duration::from_secs_f64(amount / 1e3)
    }

    fn sample_ending(total: f64, ended: Instant) -> Sample {
        Sample {
            label: "submission",
            detail: [Duration::ZERO; DETAILS.len()],
            spent: [Duration::ZERO; STAGES],
            total: ms(total),
            ended,
            late: false,
            lists: 1,
            skipped: 0,
            warn: true,
        }
    }

    fn sample(total: f64) -> Sample {
        sample_ending(total, Instant::now())
    }

    #[test]
    fn unset_is_off_and_an_explicit_twelve_enables_the_breakdown() {
        assert_eq!(threshold_from(None), None);
        assert_eq!(threshold_from(Some(" ")), None);
        assert_eq!(threshold_from(Some("12")), Some(Duration::from_millis(12)));
        for raw_value in ["junk", "12.5", "15ms", "18446744073709551616"] {
            assert_eq!(threshold_from(Some(raw_value)), None);
            let opted_in = Settings::from_env(Some(raw_value), true);
            assert!(opted_in.info_phases);
            assert_eq!(opted_in.threshold, None);
        }
        assert_eq!(
            threshold_from(Some(" 20 ")),
            Some(Duration::from_millis(20))
        );
        assert_eq!(threshold_from(Some("0")), None);
        assert_eq!(threshold_from(Some("OFF")), None);
        for raw_value in [None, Some(" "), Some("junk"), Some("0"), Some("OFF")] {
            let settings = Settings::from_env(raw_value, false);
            assert!(!settings.info_phases);
            assert_eq!(settings.threshold, None);
        }
        let settings = Settings::from_env(Some(" 20 "), false);
        assert!(!settings.info_phases);
        assert_eq!(settings.threshold, Some(ms(20.0)));
    }

    #[test]
    fn phase_opt_in_uses_the_info_threshold_when_slow_submit_is_unset() {
        let (tx, _rx) = mpsc::sync_channel(1);
        let writer: &'static SyncSender<Sample> = Box::leak(Box::new(tx));
        let settings = Settings::from_env(None, true);
        let stages = Stages::begin_with(&settings, true, || Some(writer), Instant::now, false, 1);
        assert!(stages.info);
        assert!(!stages.warn);
        assert!(!stages.detailed);
        assert_eq!(
            stages.clock.as_ref().unwrap().1,
            Duration::from_millis(DEFAULT_MS)
        );
    }

    #[test]
    fn positive_slow_threshold_alone_enables_detailed_warnings_without_info_aggregation() {
        let (tx, _rx) = mpsc::sync_channel(1);
        let writer: &'static SyncSender<Sample> = Box::leak(Box::new(tx));
        let settings = Settings::from_env(Some("20"), false);
        let stages = Stages::begin_with(&settings, true, || Some(writer), Instant::now, false, 1);
        assert!(!stages.info);
        assert!(stages.warn);
        assert!(stages.detailed);
        assert_eq!(stages.clock.as_ref().unwrap().1, ms(20.0));
    }

    #[test]
    fn child_detail_is_not_double_counted_in_its_parent() {
        let begin = Instant::now();
        let mut detail = DetailClock {
            spent: [Duration::ZERO; DETAILS.len()],
            active: None,
        };
        assert!(detail.switch(Some(Detail::TexEventsDue), begin).is_none());
        let parent = detail.switch(Some(Detail::TexCreate), begin + ms(2.0));
        assert!(matches!(parent, Some(Detail::TexEventsDue)));
        detail.switch(parent, begin + ms(6.0));
        detail.switch(None, begin + ms(9.0));
        assert_eq!(detail.spent[Detail::TexCreate as usize], ms(4.0));
        assert_eq!(detail.spent[Detail::TexEventsDue as usize], ms(5.0));
        let mut incident = sample(25.0);
        incident.detail = detail.spent;
        assert!(line(&incident).contains("detail tex_create 4.00, texevents::due 5.00"));
    }

    #[test]
    fn every_submit_stage_has_its_own_name() {
        let places = [
            Place::Sweep,
            Place::Lock,
            Place::Plan,
            Place::Blocked,
            Place::Begin,
            Place::AskOnce,
            Place::Steps,
            Place::Preludes,
            Place::Flush,
            Place::Snapshots,
            Place::PiecesSend,
            Place::TextureSend,
            Place::SmallSend,
            Place::CardBefore,
            Place::Execute,
            Place::After,
            Place::Sync,
            Place::Most,
            Place::Reap,
            Place::ReapWait,
        ];
        let named: Vec<&str> = places.iter().map(|&place| NAMES[stage(place)]).collect();
        assert_eq!(named, NAMES[..STAGES - 1]);
        assert_eq!(NAMES[stage(Place::Present)], "other");
    }

    #[test]
    fn each_interval_goes_to_the_stage_it_was_spent_in_and_the_last_one_to_its_end() {
        let t0 = Instant::now();
        let location = |amount: f64| t0 + ms(amount);
        let mut clock = Clock::new(t0);
        clock.to_at(Place::Sweep, location(0.5));
        clock.to_at(Place::Lock, location(1.0));
        clock.to_at(Place::Blocked, location(4.0));
        clock.to_at(Place::Steps, location(14.0));
        clock.to_at(Place::Blocked, location(15.0));
        clock.to_at(Place::Sync, location(17.5));
        let total = clock.finish(location(20.0));

        let mut expected = [Duration::ZERO; STAGES];
        expected[stage(Place::Present)] = ms(0.5);
        expected[stage(Place::Sweep)] = ms(0.5);
        expected[stage(Place::Lock)] = ms(3.0);
        expected[stage(Place::Blocked)] = ms(10.0) + ms(2.5);
        expected[stage(Place::Steps)] = ms(1.0);
        expected[stage(Place::Sync)] = ms(2.5);
        assert_eq!(total, ms(20.0));
        for index in 0..STAGES {
            let off = clock.spent[index].abs_diff(expected[index]);
            assert!(
                off < Duration::from_nanos(10),
                "{}: {:?} vs {:?}",
                NAMES[index],
                clock.spent[index],
                expected[index]
            );
        }
        let summed: Duration = clock.spent.iter().sum();
        assert!(summed.abs_diff(total) < Duration::from_nanos(50));
    }

    #[test]
    fn one_line_per_gap_counted_when_written_and_the_next_says_how_many_it_left_out() {
        let t0 = Instant::now();
        let location = |millis: u64| t0 + Duration::from_millis(millis);
        let mut limiter = Limiter::new();
        let admitted: Vec<Option<u64>> = [0, 10, 100, 250, 260, 600, 1000, 1015, 1249, 1250]
            .map(|millis| {
                let admitted = limiter.admit(location(millis));
                if admitted.is_some() {
                    limiter.wrote(location(millis));
                }
                admitted
            })
            .into();
        assert_eq!(
            admitted,
            [
                Some(0),
                None,
                None,
                Some(2),
                None,
                Some(1),
                Some(0),
                None,
                None,
                Some(2)
            ]
        );
    }

    #[test]
    fn a_full_queue_never_blocks_the_submission_and_its_samples_are_counted_as_left_out() {
        let (tx, rx) = mpsc::sync_channel(1);
        let discarded = AtomicU64::new(0);
        hand_off(&tx, sample(20.0), &discarded);
        hand_off(&tx, sample(30.0), &discarded);
        hand_off(&tx, sample(40.0), &discarded);
        assert_eq!(discarded.load(Ordering::Relaxed), 2);
        drop(tx);
        let queued: Vec<Duration> = rx.iter().map(|item| item.total).collect();
        assert_eq!(queued, [ms(20.0)]);
    }

    #[test]
    fn the_writer_writes_one_line_per_gap_with_queue_drops_counted_as_left_out() {
        let (tx, rx) = mpsc::sync_channel(4);
        let discarded = AtomicU64::new(3);
        let t0 = Instant::now();
        tx.send(sample_ending(20.0, t0)).unwrap();
        tx.send(sample_ending(30.0, t0 + ms(249.0))).unwrap();
        drop(tx);
        let mut lines = Vec::new();
        write_lines(rx, &discarded, || t0, |contents| lines.push(contents));
        assert_eq!(
            lines,
            ["host: slow submission 20.00 ms (1 lists, waited for): ; 3 more since the last line"]
        );
        assert_eq!(discarded.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn present_and_held_release_cannot_rate_limit_a_submission() {
        let (tx, rx) = mpsc::sync_channel(4);
        let current_time = Instant::now();
        for label in ["present", "release_held helper", "submission"] {
            let mut sample = sample_ending(20.0, current_time);
            sample.label = label;
            tx.send(sample).unwrap();
        }
        drop(tx);
        let mut lines = Vec::new();
        write_lines(
            rx,
            &AtomicU64::new(0),
            || current_time,
            |contents| lines.push(contents),
        );
        assert_eq!(lines.len(), 3);
        assert!(lines[2].starts_with("host: slow submission "));
    }

    #[test]
    fn the_gap_runs_from_when_the_last_line_finished_writing_to_when_the_next_submission_ended() {
        let (tx, rx) = mpsc::sync_channel(4);
        let t0 = Instant::now();
        for (total, ended) in [(20.0, 0.0), (30.0, 290.0), (40.0, 550.0)] {
            tx.send(sample_ending(total, t0 + ms(ended))).unwrap();
        }
        drop(tx);
        let clock = std::cell::Cell::new(t0);
        let mut lines = Vec::new();
        write_lines(
            rx,
            &AtomicU64::new(0),
            || clock.get(),
            |contents| {
                lines.push(contents);
                clock.set(clock.get() + ms(300.0));
            },
        );
        assert_eq!(
            lines,
            [
                "host: slow submission 20.00 ms (1 lists, waited for): ; 0 more since the last line",
                "host: slow submission 40.00 ms (1 lists, waited for): ; 1 more since the last line",
            ]
        );
        assert_eq!(clock.get(), t0 + ms(600.0));
    }

    #[test]
    fn with_reporting_off_no_stage_reads_the_clock() {
        let reads = std::cell::Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Instant::now()
        };
        let settings = Settings::from_env(None, false);
        let mut stages =
            Stages::begin_with(&settings, true, || panic!("writer started"), read, false, 1);
        stages.to_with(Place::Lock, read);
        stages.to_with(Place::Execute, read);
        stages.finish_with(read);
        assert_eq!(reads.get(), 0);
    }

    #[test]
    fn with_no_writer_and_info_off_nothing_is_timed() {
        let started = std::cell::Cell::new(0);
        let settings = Settings::from_env(Some("12"), false);
        let stages = Stages::begin_with(
            &settings,
            false,
            || {
                started.set(started.get() + 1);
                None
            },
            || panic!("clock started without a writer"),
            false,
            1,
        );
        assert!(stages.clock.is_none());
        assert_eq!(started.get(), 1);
    }

    fn reporting(threshold: f64) -> (Stages, Instant, Receiver<Sample>) {
        let (tx, rx) = mpsc::sync_channel(4);
        let writer: &'static SyncSender<Sample> = Box::leak(Box::new(tx));
        let settings = Settings {
            info_phases: false,
            threshold: Some(ms(threshold)),
        };
        let stages = Stages::begin_with(&settings, false, || Some(writer), Instant::now, true, 3);
        let started = stages.clock.as_ref().expect("reporting is on").0.started;
        (stages, started, rx)
    }

    #[test]
    fn a_submission_at_the_threshold_hands_over_its_stages_once_and_one_under_it_hands_over_nothing()
     {
        let (mut under, t0, rx) = reporting(12.0);
        under.to_with(Place::Lock, || t0 + ms(2.0));
        under.finish_with(|| t0 + ms(11.9));
        drop(under);
        assert_eq!(rx.try_iter().count(), 0);

        let (mut location, t0, rx) = reporting(12.0);
        location.to_with(Place::Lock, || t0 + ms(2.0));
        location.to_with(Place::Execute, || t0 + ms(5.0));
        location.finish_with(|| t0 + ms(12.0));
        drop(location);
        let handed: Vec<Sample> = rx.try_iter().collect();
        assert_eq!(handed.len(), 1);
        let s = &handed[0];
        let mut expected = [Duration::ZERO; STAGES];
        expected[stage(Place::Present)] = ms(2.0);
        expected[stage(Place::Lock)] = ms(3.0);
        expected[stage(Place::Execute)] = ms(7.0);
        assert_eq!(
            (s.total, s.ended, s.late, s.lists, s.skipped),
            (ms(12.0), t0 + ms(12.0), true, 3, 0)
        );
        for index in 0..STAGES {
            assert!(
                s.spent[index].abs_diff(expected[index]) < Duration::from_nanos(10),
                "{}: {:?}",
                NAMES[index],
                s.spent[index]
            );
        }
    }

    #[test]
    fn line_lists_the_five_longest_stages_longest_first() {
        let mut sample_result = sample(20.21);
        for (i, v) in [
            (3, 15.2),
            (6, 1.1),
            (0, 0.4),
            (14, 2.5),
            (9, 0.05),
            (11, 0.9),
            (1, 0.01),
        ] {
            sample_result.spent[i] = ms(v);
        }
        sample_result.late = true;
        sample_result.lists = 7;
        sample_result.skipped = 3;
        assert_eq!(
            line(&sample_result),
            "host: slow submission 20.21 ms (7 lists, sent ahead): blocked 15.20, execute 2.50, steps 1.10, texture_send 0.90, sweep 0.40; 3 more since the last line"
        );
    }

    #[test]
    fn info_tail_includes_every_phase_with_time() {
        let mut sample = sample(20.0);
        sample.warn = false;
        sample.spent = [ms(1.0); STAGES];
        let text_line = line(&sample);
        for phase in NAMES {
            assert!(
                text_line.contains(&format!("{phase} 1.00")),
                "{phase}: {text_line}"
            );
        }
    }

    #[test]
    fn dropping_a_slow_submission_hands_over_its_stages_with_the_last_stage_running_to_the_drop() {
        let (mut stages, t0, rx) = reporting(0.0);
        stages.to_with(Place::Sync, || t0);
        drop(stages);
        let handed: Vec<Sample> = rx.try_iter().collect();
        assert_eq!(handed.len(), 1);
        let s = &handed[0];
        assert_eq!(s.spent[stage(Place::Sync)], s.total);
        assert_eq!(s.ended, t0 + s.total);
        assert_eq!(s.spent.iter().sum::<Duration>(), s.total);
    }
}
