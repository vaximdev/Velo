use std::env;
use std::hint;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::thread::Builder;
use std::thread::Thread;
use std::time::{Duration, Instant};

const DEFAULT_HELPERS: usize = 2;
const MOST_HELPERS: usize = 8;
const DEFAULT_MIN_BYTES: usize = 256 << 10;
const DEFAULT_SPIN_US: usize = 20;
const MOST_SPIN_US: usize = 1000;
const PAGE: usize = 4096;

pub(super) type Copier = fn(usize, *mut u8, usize) -> bool;

fn flag(name: &str) -> Option<String> {
    env::var(name).ok().map(|item| item.trim().to_owned())
}

fn parse_on(value: Option<&str>) -> bool {
    matches!(
        value.map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

fn parse_count(value: Option<&str>, default: usize, most: usize) -> usize {
    value
        .and_then(|this_value| this_value.parse::<usize>().ok())
        .unwrap_or(default)
        .min(most)
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_on(flag("VELO_HEAPFEED_FAST_COPY").as_deref()))
}

pub(super) fn min_bytes() -> usize {
    static MIN: OnceLock<usize> = OnceLock::new();
    *MIN.get_or_init(|| {
        parse_count(
            flag("VELO_HEAPFEED_FAST_COPY_MIN").as_deref(),
            DEFAULT_MIN_BYTES,
            usize::MAX,
        )
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Piece {
    pub(super) src: usize,
    pub(super) dst: usize,
    pub(super) len: usize,
}

pub(super) fn overlapping(pieces: &[Piece]) -> bool {
    let mut spans: Vec<(usize, usize)> = pieces
        .iter()
        .filter(|piece| piece.len > 0)
        .map(|piece| (piece.dst, piece.dst + piece.len))
        .collect();
    spans.sort_unstable();
    spans.windows(2).any(|pair| pair[1].0 < pair[0].1)
}

pub(super) fn sharing_a_page(pieces: &[Piece]) -> bool {
    let mut pages: Vec<(usize, usize)> = pieces
        .iter()
        .filter(|piece| piece.len > 0)
        .map(|piece| (piece.src / PAGE, (piece.src + piece.len - 1) / PAGE))
        .collect();
    pages.sort_unstable();
    pages.windows(2).any(|pair| pair[1].0 <= pair[0].1)
}

fn store_fence() {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(Ordering::SeqCst);
}

#[repr(align(64))]
struct Line<T>(T);

pub(super) struct Landed {
    pub(super) faulted: Vec<bool>,
    pub(super) helped: bool,
}

struct Job {
    pieces: Vec<Piece>,
    next: Line<AtomicUsize>,
    done: Line<AtomicUsize>,
    faulted: Vec<AtomicBool>,
    helped: AtomicBool,
    copy: Copier,
    lock: Mutex<()>,
    landed: Condvar,
}

impl Job {
    fn work(&self, helper: bool) -> bool {
        let mut copied = 0;
        loop {
            let add = self.next.0.fetch_add(1, Ordering::Relaxed);
            let Some(piece) = self.pieces.get(add) else {
                break;
            };
            if !(self.copy)(piece.src, piece.dst as *mut u8, piece.len) {
                self.faulted[add].store(true, Ordering::Relaxed);
            }
            copied += 1;
        }
        if copied == 0 {
            return false;
        }
        if helper {
            self.helped.store(true, Ordering::Relaxed);
        }
        store_fence();
        self.done.0.fetch_add(copied, Ordering::Release) + copied >= self.pieces.len()
    }

    fn finished(&self) -> bool {
        self.done.0.load(Ordering::Acquire) >= self.pieces.len()
    }

    fn tell_landed(&self) {
        let _held = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        self.landed.notify_all();
    }

    fn wait_landed(&self, spin: Duration) {
        let waiting = Instant::now();
        while !self.finished() {
            if waiting.elapsed() >= spin {
                let mut retained = self.lock.lock().unwrap_or_else(|error| error.into_inner());
                while !self.finished() {
                    retained = self
                        .landed
                        .wait_timeout(retained, Duration::from_millis(1))
                        .unwrap_or_else(|error| error.into_inner())
                        .0;
                }
                return;
            }
            hint::spin_loop();
        }
    }
}

pub(super) struct Pool {
    helpers: usize,
    spin: Duration,
    threads: OnceLock<Vec<Thread>>,
    job: Mutex<Option<Arc<Job>>>,
    generation: AtomicUsize,
    busy: AtomicBool,
}

impl Pool {
    pub(super) fn new(helpers: usize, spin: Duration) -> Self {
        Pool {
            helpers,
            spin,
            threads: OnceLock::new(),
            job: Mutex::new(None),
            generation: AtomicUsize::new(0),
            busy: AtomicBool::new(false),
        }
    }

    fn threads(&'static self) -> &'static [Thread] {
        self.threads.get_or_init(|| {
            let visited = self.generation.load(Ordering::Acquire);
            (0..self.helpers)
                .filter_map(|index| {
                    Builder::new()
                        .name(format!("velo-heapfeed-copy-{index}"))
                        .spawn(move || self.serve(visited))
                        .ok()
                        .map(|item| item.thread().clone())
                })
                .collect()
        })
    }

    fn serve(&'static self, mut visited: usize) {
        loop {
            let idle = Instant::now();
            while self.generation.load(Ordering::Acquire) == visited {
                if idle.elapsed() < self.spin {
                    hint::spin_loop();
                } else {
                    thread::park();
                }
            }
            visited = self.generation.load(Ordering::Acquire);
            let task = self
                .job
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            if let Some(task) = task
                && task.work(true)
            {
                task.tell_landed();
            }
        }
    }

    pub(super) fn has_helpers(&self) -> bool {
        self.helpers > 0
    }

    pub(super) fn run(&'static self, pieces: &[Piece], duplicate: Copier) -> Option<Landed> {
        let threads = self.threads();
        if threads.is_empty() || self.busy.swap(true, Ordering::Acquire) {
            return None;
        }
        let task = Arc::new(Job {
            pieces: pieces.to_vec(),
            next: Line(AtomicUsize::new(0)),
            done: Line(AtomicUsize::new(0)),
            faulted: pieces.iter().map(|_| AtomicBool::new(false)).collect(),
            helped: AtomicBool::new(false),
            copy: duplicate,
            lock: Mutex::new(()),
            landed: Condvar::new(),
        });
        *self.job.lock().unwrap_or_else(|error| error.into_inner()) = Some(task.clone());
        self.generation.fetch_add(1, Ordering::Release);
        for thread in threads {
            thread.unpark();
        }
        task.work(false);
        task.wait_landed(self.spin);
        *self.job.lock().unwrap_or_else(|error| error.into_inner()) = None;
        self.busy.store(false, Ordering::Release);
        Some(Landed {
            faulted: task
                .faulted
                .iter()
                .map(|this_faulted| this_faulted.load(Ordering::Relaxed))
                .collect(),
            helped: task.helped.load(Ordering::Relaxed),
        })
    }
}

#[cfg(feature = "diagnostics")]
static BATCHES: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[cfg(feature = "diagnostics")]
pub(super) fn tally(shared: bool, raw_bytes: usize) {
    let location = if shared { 0 } else { 2 };
    BATCHES[location].fetch_add(1, Ordering::Relaxed);
    BATCHES[location + 1].fetch_add(raw_bytes as u64, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let b: [u64; 4] = std::array::from_fn(|i| BATCHES[i].swap(0, Ordering::Relaxed));
    if b[0] + b[2] == 0 {
        return;
    }
    tracing::debug!(
        "the fed graphics heap's enqueue batches per frame (VELO_HEAPFEED_FAST_COPY): shared {:.1} ({:.2} MB), on this thread alone {:.1} ({:.2} MB)",
        b[0] as f64 / frames,
        b[1] as f64 / 1e6 / frames,
        b[2] as f64 / frames,
        b[3] as f64 / 1e6 / frames,
    );
}

pub(super) fn shared() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let helpers = parse_count(
            flag("VELO_HEAPFEED_FAST_COPY_THREADS").as_deref(),
            DEFAULT_HELPERS,
            MOST_HELPERS,
        );
        let spin = parse_count(
            flag("VELO_HEAPFEED_FAST_COPY_SPIN_US").as_deref(),
            DEFAULT_SPIN_US,
            MOST_SPIN_US,
        );
        Pool::new(helpers, Duration::from_micros(spin as u64))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint;
    use std::ptr;
    use std::thread;

    const UNIT: usize = 64 << 10;

    fn plain_copy(source: usize, target: *mut u8, length: usize) -> bool {
        unsafe { ptr::copy_nonoverlapping(source as *const u8, target, length) };
        true
    }

    fn on_helper() -> bool {
        thread::current()
            .name()
            .is_some_and(|value| value.starts_with("velo-heapfeed-copy"))
    }

    static HELPER_STARTED: AtomicUsize = AtomicUsize::new(0);
    static HELPER_LANDED: AtomicUsize = AtomicUsize::new(0);
    static RELEASED: AtomicBool = AtomicBool::new(false);

    fn until(contents: &str, finished: impl Fn() -> bool) {
        let waiting = Instant::now();
        while !finished() {
            assert!(waiting.elapsed() < Duration::from_secs(10), "{contents}");
            hint::spin_loop();
        }
    }

    fn helper_held_on_a_latch(source: usize, target: *mut u8, length: usize) -> bool {
        if on_helper() {
            HELPER_STARTED.fetch_add(1, Ordering::SeqCst);
            until("the latch was never released", || {
                RELEASED.load(Ordering::SeqCst)
            });
            plain_copy(source, target, length);
            HELPER_LANDED.fetch_add(1, Ordering::SeqCst);
            return true;
        }
        until("no helper took a piece", || {
            HELPER_STARTED.load(Ordering::SeqCst) > 0
        });
        plain_copy(source, target, length)
    }

    fn leaked(helpers: usize) -> &'static Pool {
        Box::leak(Box::new(Pool::new(helpers, Duration::from_micros(50))))
    }

    fn noise(length: usize, random_seed: u64) -> Vec<u8> {
        let mut x = random_seed | 1;
        (0..length)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    fn pieces_over(source: &[u8], target: &mut [u8], random_seed: u64) -> Vec<Piece> {
        let mut x = random_seed | 1;
        let mut following = |most: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x as usize) % most
        };
        let mut output = Vec::new();
        let mut location = 0;
        while location < source.len() {
            let gap = following(97);
            let length =
                (1 + following(3 * UNIT + 4099)).min(source.len().saturating_sub(location + gap));
            if length == 0 {
                break;
            }
            let origin = location + gap;
            output.push(Piece {
                src: source.as_ptr() as usize + origin,
                dst: target.as_mut_ptr() as usize + origin,
                len: length,
            });
            location = origin + length;
        }
        output
    }

    fn serial(pieces: &[Piece]) {
        for piece in pieces {
            plain_copy(piece.src, piece.dst as *mut u8, piece.len);
        }
    }

    static POISON: AtomicUsize = AtomicUsize::new(usize::MAX);

    fn poisoned_copy(source: usize, target: *mut u8, length: usize) -> bool {
        let poison = POISON.load(Ordering::SeqCst);
        plain_copy(source, target, length) && !(source..source + length).contains(&poison)
    }

    #[test]
    fn each_piece_that_faults_is_reported_and_only_that_one() {
        let source = noise(16 * UNIT, 11);
        for helpers in [1, 2, 4] {
            let pool = leaked(helpers);
            let mut target = vec![0u8; source.len()];
            let pieces: Vec<Piece> = (0..16)
                .map(|index| Piece {
                    src: source.as_ptr() as usize + index * UNIT,
                    dst: target.as_mut_ptr() as usize + index * UNIT,
                    len: UNIT,
                })
                .collect();
            for location in [0, 7 * UNIT + 1, 16 * UNIT - 1] {
                POISON.store(source.as_ptr() as usize + location, Ordering::SeqCst);
                let faulted = pool.run(&pieces, poisoned_copy).map(|item| item.faulted);
                POISON.store(usize::MAX, Ordering::SeqCst);
                let expected: Vec<bool> = (0..16).map(|index| index == location / UNIT).collect();
                assert_eq!(
                    faulted,
                    Some(expected),
                    "helpers {helpers}: fault at {location}"
                );
            }
            assert_eq!(
                pool.run(&pieces, poisoned_copy).map(|item| item.faulted),
                Some(vec![false; 16])
            );
        }
    }

    #[test]
    fn a_pool_without_helpers_shares_nothing_and_copies_nothing() {
        let source = noise(4 * UNIT, 3);
        let mut target = vec![0u8; source.len()];
        let pieces = pieces_over(&source, &mut target, 5);
        assert!(!leaked(0).has_helpers() && leaked(2).has_helpers());
        assert!(leaked(0).run(&pieces, plain_copy).is_none());
        assert!(target.iter().all(|&this_target| this_target == 0));
    }

    #[test]
    fn overlapping_finds_any_two_pieces_writing_one_byte() {
        let callback = |source: usize, target: usize, length: usize| Piece {
            src: source,
            dst: target,
            len: length,
        };
        assert!(!overlapping(&[]));
        assert!(!overlapping(&[
            callback(0, 5000, 100),
            callback(0, 4000, 1000),
            callback(9, 5100, 1)
        ]));
        assert!(!overlapping(&[
            callback(0, 5000, 100),
            callback(0, 5050, 0)
        ]));
        assert!(overlapping(&[
            callback(0, 5000, 100),
            callback(7, 4000, 1001)
        ]));
        assert!(overlapping(&[
            callback(0, 5000, 100),
            callback(0, 5000, 100)
        ]));
        assert!(overlapping(&[
            callback(0, 9000, 1),
            callback(0, 5000, 100),
            callback(100, 5099, 3)
        ]));
    }

    #[test]
    fn sharing_a_page_finds_any_two_pieces_reading_one_source_page() {
        let callback = |source: usize, length: usize| Piece {
            src: source,
            dst: 0,
            len: length,
        };
        assert!(!sharing_a_page(&[]));
        assert!(!sharing_a_page(&[
            callback(2 * PAGE, PAGE),
            callback(0, 2 * PAGE),
            callback(3 * PAGE, 1)
        ]));
        assert!(!sharing_a_page(&[callback(0, PAGE), callback(PAGE - 1, 0)]));
        assert!(sharing_a_page(&[
            callback(0, PAGE + 1),
            callback(2 * PAGE - 1, 1)
        ]));
        assert!(sharing_a_page(&[
            callback(5 * PAGE, 10),
            callback(0, 1),
            callback(5 * PAGE + 10, 1)
        ]));
        assert!(sharing_a_page(&[callback(7, 1), callback(7, 1)]));
    }

    #[test]
    fn pool_copy_is_byte_identical_to_serial_copy() {
        let source = noise(5 << 20, 0x5eed);
        for helpers in [1, 3] {
            let pool = leaked(helpers);
            for random_seed in 1..6u64 {
                let mut expected = vec![0xa5u8; source.len()];
                let mut actual = vec![0xa5u8; source.len()];
                serial(&pieces_over(&source, &mut expected, random_seed));
                let pieces = pieces_over(&source, &mut actual, random_seed);
                assert_eq!(
                    pool.run(&pieces, plain_copy).map(|item| item.faulted),
                    Some(vec![false; pieces.len()])
                );
                assert!(
                    expected == actual,
                    "helpers {helpers} seed {random_seed}: bytes differ from the serial copy"
                );
            }
        }
    }

    #[test]
    fn run_returns_only_after_helpers_land_their_pieces() {
        let pool = leaked(3);
        let source: &'static [u8] = noise(32 * UNIT, 7).leak();
        for round in 0..3 {
            HELPER_STARTED.store(0, Ordering::SeqCst);
            HELPER_LANDED.store(0, Ordering::SeqCst);
            RELEASED.store(false, Ordering::SeqCst);
            let target: &'static mut [u8] = vec![0u8; source.len()].leak();
            let pieces: Vec<Piece> = (0..32)
                .map(|index| Piece {
                    src: source.as_ptr() as usize + index * UNIT,
                    dst: target.as_mut_ptr() as usize + index * UNIT,
                    len: UNIT,
                })
                .collect();
            let returned = Arc::new(AtomicBool::new(false));
            let watcher = {
                let returned = returned.clone();
                thread::spawn(move || {
                    until("no helper took a piece", || {
                        HELPER_STARTED.load(Ordering::SeqCst) > 0
                    });
                    thread::sleep(Duration::from_millis(50));
                    let early = returned.load(Ordering::SeqCst);
                    RELEASED.store(true, Ordering::SeqCst);
                    early
                })
            };
            let landed = pool.run(&pieces, helper_held_on_a_latch);
            returned.store(true, Ordering::SeqCst);
            let early = watcher.join().expect("the watcher panicked");
            let started = HELPER_STARTED.load(Ordering::SeqCst);
            until("a held helper never landed", || {
                HELPER_LANDED.load(Ordering::SeqCst) == started
            });
            assert!(
                !early,
                "round {round}: run returned while a helper held a piece"
            );
            assert!(landed.is_some_and(|this_landed| this_landed.helped));
            assert!(target[..] == source[..], "round {round}: bytes differ");
        }
    }

    #[test]
    fn concurrent_batches_each_copy_all_their_bytes() {
        let pool = leaked(2);
        let source = Arc::new(noise(2 << 20, 99));
        let handles: Vec<_> = (0..6u64)
            .map(|random_seed| {
                let source = source.clone();
                thread::spawn(move || {
                    for round in 0..20u64 {
                        let mut expected = vec![0u8; source.len()];
                        let mut actual = vec![0u8; source.len()];
                        serial(&pieces_over(
                            &source,
                            &mut expected,
                            random_seed * 31 + round,
                        ));
                        let pieces = pieces_over(&source, &mut actual, random_seed * 31 + round);
                        match pool.run(&pieces, plain_copy) {
                            Some(landed) => {
                                assert!(landed.faulted.iter().all(|&this_faulted| !this_faulted))
                            }
                            None => serial(&pieces),
                        }
                        assert!(expected == actual, "batch {random_seed}/{round} differs");
                    }
                })
            })
            .collect();
        for raw_handle in handles {
            raw_handle.join().expect("a batch thread panicked");
        }
    }

    #[test]
    fn flag_parsing_defaults_off_and_accepts_case_insensitive_opt_in() {
        assert!(!parse_on(None));
        for enabled in ["1", "true", "on", "yes", "TRUE", "ON", "YES"] {
            assert!(parse_on(Some(enabled)), "value={enabled:?}");
        }
        for off in ["0", "false", "off", "no", "FALSE", "OFF", "NO", "", "bogus"] {
            assert!(!parse_on(Some(off)), "value={off:?}");
        }
        assert_eq!(parse_count(None, 2, 8), 2);
        assert_eq!(parse_count(Some("5"), 2, 8), 5);
        assert_eq!(parse_count(Some("99"), 2, 8), 8);
        assert_eq!(parse_count(Some("x"), 2, 8), 2);
    }
}
