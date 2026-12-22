//! Dedicated Opus and convolution workers.
//! `VELO_AUDIO_LOGICAL_CAP` limits pool sizing; `VELO_AUDIO_TIMING=1` instruments queue/work latency.

use crate::modules::placement;
use std::env;
use std::mem;
use std::sync::MutexGuard;
use std::sync::mpsc::{Sender, SyncSender, channel, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};
use velo_core::thread_policy;

fn timing_flag(value: Option<&str>) -> bool {
    value.is_some_and(|this_value| this_value.trim() == "1")
}

pub(crate) fn timing_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| timing_flag(env::var("VELO_AUDIO_TIMING").ok().as_deref()))
}

#[derive(Clone, Copy)]
pub(crate) enum Pool {
    Apu,
    Dsp,
}

impl Pool {
    pub(crate) fn count(self, logical: usize) -> usize {
        match self {
            Self::Apu => (logical / 4).clamp(1, 4),
            Self::Dsp => (logical / 4).clamp(1, 2),
        }
    }
}

struct Config {
    logical: usize,
    timing: bool,
}

impl Config {
    fn parse(available: usize, limit: Option<&str>, timing: bool) -> Self {
        let limit = limit
            .and_then(|this_limit| this_limit.trim().parse::<usize>().ok())
            .filter(|&item| item > 0);
        Self {
            logical: available.min(limit.unwrap_or(available)),
            timing,
        }
    }

    fn get() -> &'static Self {
        static CONFIG: OnceLock<Config> = OnceLock::new();
        CONFIG.get_or_init(|| {
            let available = thread::available_parallelism().map_or(4, |value| value.get());
            let limit = env::var("VELO_AUDIO_LOGICAL_CAP").ok();
            let config = Self::parse(available, limit.as_deref(), timing_enabled());
            tracing::info!(
                available,
                logical = config.logical,
                apu = Pool::Apu.count(config.logical),
                dsp = Pool::Dsp.count(config.logical),
                timing = config.timing,
                "audio: worker pool sizing"
            );
            config
        })
    }
}

type Queues<J> = Vec<Mutex<Sender<J>>>;

pub(crate) enum Workers<J> {
    Plain(Queues<J>),
    Timed(Queues<(Instant, J)>),
}

impl<J: Send + 'static> Workers<J> {
    pub(crate) fn new(pool: Pool, run: impl Fn(J) + Copy + Send + 'static) -> Self {
        let config = Config::get();
        let total = pool.count(config.logical);
        let name = match pool {
            Pool::Apu => "apu",
            Pool::Dsp => "dsp",
        };
        if config.timing
            && let Some(tx) = reporter()
        {
            return Self::Timed(spawn(name, total, |worker_thread| {
                let mut window = Window::default();
                move |(dispatched, task)| {
                    let begin = Instant::now();
                    run(task);
                    if let Some(statistics) = window.record(dispatched, begin, Instant::now()) {
                        let _ = tx.try_send(Report::Worker(name, worker_thread, statistics));
                    }
                }
            }));
        }
        Self::Plain(spawn(name, total, |_| run))
    }

    /// Each stream maps consistently to one FIFO worker so its commands never reorder.
    pub(crate) fn send(&self, stream: usize, task: J) -> Result<(), J> {
        fn sender<J>(queues: &Queues<J>, stream: usize) -> Option<MutexGuard<'_, Sender<J>>> {
            let index = stream.checked_rem(queues.len())?;
            Some(
                queues[index]
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()),
            )
        }
        match self {
            Self::Plain(plain) => match sender(plain, stream) {
                Some(queue) => queue.send(task).map_err(|error| error.0),
                None => Err(task),
            },
            Self::Timed(timed) => {
                let Some(queue) = sender(timed, stream) else {
                    return Err(task);
                };
                let dispatched = Instant::now();
                queue.send((dispatched, task)).map_err(|error| error.0.1)
            }
        }
    }
}

fn spawn<J, F>(name: &'static str, total: usize, initial: impl Fn(usize) -> F) -> Queues<J>
where
    J: Send + 'static,
    F: FnMut(J) + Send + 'static,
{
    (0..total)
        .filter_map(|i| {
            // Opus admission caps outstanding commands per stream. DSP permits one
            // pending block per stream. A blocking send could stall the mixer.
            let (tx, rx) = channel();
            let mut run = initial(i);
            let result = Builder::new()
                .name(format!("velo-{name}-{i}"))
                .spawn(move || {
                    placement::console_float_mode();
                    thread_policy::start_audio_worker(name);
                    while let Ok(task) = rx.recv() {
                        run(task);
                    }
                });
            match result {
                Ok(_) => Some(Mutex::new(tx)),
                Err(error) => {
                    tracing::warn!(pool = name, worker = i, %error, "audio worker could not start");
                    None
                }
            }
        })
        .collect()
}

const INTERVAL: Duration = Duration::from_secs(5);
const REPORTS_PER_WORKER: usize = 60;
const SLOW: Duration = Duration::from_millis(5);

#[derive(Default)]
struct Stats {
    jobs: u64,
    elapsed: Duration,
    max_queue: Duration,
    max_work: Duration,
    max_total: Duration,
    slow_queue: u64,
    slow_work: u64,
}

#[derive(Default)]
struct Window {
    since: Option<Instant>,
    reports: usize,
    stats: Stats,
}

impl Window {
    fn record(&mut self, dispatched: Instant, begin: Instant, finished: Instant) -> Option<Stats> {
        if self.reports >= REPORTS_PER_WORKER {
            return None;
        }
        let queue = begin.duration_since(dispatched);
        let workload = finished.duration_since(begin);
        let this_statistics = &mut self.stats;
        this_statistics.jobs += 1;
        this_statistics.max_queue = this_statistics.max_queue.max(queue);
        this_statistics.max_work = this_statistics.max_work.max(workload);
        this_statistics.max_total = this_statistics
            .max_total
            .max(finished.duration_since(dispatched));
        this_statistics.slow_queue += u64::from(queue >= SLOW);
        this_statistics.slow_work += u64::from(workload >= SLOW);
        let elapsed = finished.duration_since(*self.since.get_or_insert(dispatched));
        if elapsed < INTERVAL {
            return None;
        }
        this_statistics.elapsed = elapsed;
        self.since = Some(finished);
        self.reports += 1;
        Some(mem::take(this_statistics))
    }
}

enum Report {
    Worker(&'static str, usize, Stats),
}

fn reporter() -> Option<&'static SyncSender<Report>> {
    static REPORTER: OnceLock<Option<SyncSender<Report>>> = OnceLock::new();
    REPORTER
        .get_or_init(|| {
            let (tx, rx) = sync_channel::<Report>(4 * REPORTS_PER_WORKER);
            let started = Builder::new()
                .name("velo-audio-timing".into())
                .spawn(move || {
                    while let Ok(Report::Worker(pool, worker, s)) = rx.recv() {
                        tracing::info!(
                            pool,
                            worker,
                            window_ms = s.elapsed.as_millis() as u64,
                            jobs = s.jobs,
                            max_queue_us = s.max_queue.as_micros() as u64,
                            max_work_us = s.max_work.as_micros() as u64,
                            max_total_us = s.max_total.as_micros() as u64,
                            queue_ge_5ms = s.slow_queue,
                            work_ge_5ms = s.slow_work,
                            "audio: worker timing since last report"
                        );
                    }
                });
            if let Err(error) = started {
                tracing::warn!(%error, "audio: timing reporter unavailable");
                return None;
            }
            Some(tx)
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_sizes_follow_host_unless_capped() {
        let sizes = |available, limit| {
            let this_logical = Config::parse(available, limit, false).logical;
            (Pool::Apu.count(this_logical), Pool::Dsp.count(this_logical))
        };
        for (logical, expected) in [
            (1, (1, 1)),
            (6, (1, 1)),
            (7, (1, 1)),
            (8, (2, 2)),
            (12, (3, 2)),
            (15, (3, 2)),
            (16, (4, 2)),
            (22, (4, 2)),
            (64, (4, 2)),
        ] {
            assert_eq!(sizes(logical, None), expected);
        }
        assert_eq!(sizes(22, Some(" 8 ")), (2, 2));
        assert_eq!(sizes(8, Some("16")), (2, 2));
        for invalid in ["", "0", "-1", "bad"] {
            assert_eq!(sizes(16, Some(invalid)), (4, 2));
        }
    }

    #[test]
    fn both_modes_route_by_stream_and_return_unsent_job() {
        let (a, first) = channel();
        let (b, second) = channel();
        let plain = Workers::Plain(vec![Mutex::new(a), Mutex::new(b)]);
        let (a, timed_first) = channel();
        let (b, timed_second) = channel();
        let timed = Workers::Timed(vec![Mutex::new(a), Mutex::new(b)]);
        for pool in [&plain, &timed] {
            pool.send(3, 1).unwrap();
            pool.send(2, 2).unwrap();
            pool.send(3, 3).unwrap();
        }
        assert_eq!(first.try_recv().unwrap(), 2);
        assert_eq!(timed_first.try_recv().unwrap().1, 2);
        for expected in [1, 3] {
            assert_eq!(second.try_recv().unwrap(), expected);
            assert_eq!(timed_second.try_recv().unwrap().1, expected);
        }
        drop((first, timed_first));
        assert_eq!(plain.send(2, 4), Err(4));
        assert_eq!(timed.send(2, 4), Err(4));
    }
}
