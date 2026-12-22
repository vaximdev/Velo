//! `VELO_BUFFER_AHEAD=0|report|1` (default `1` ON; `0`/`off` disables).
//!
//! A buffer's host copy is normally created lazily on its first draw-time
//! fetch (`crate::shadow::find` / `found`), which can stall recording threads.
//! The title writes the buffer view's record before drawing with it
//! (`descriptor::host::HostHeap::make_from`, `By::Write`). When `VELO_BUFFER_AHEAD=1`,
//! the written buffer range is handed to a below-normal-priority background
//! worker (`velo-bufahead`) that pre-creates the host copy via
//! `crate::shadow::find` ahead of the draw, bounded per-frame (`VELO_BUFFER_AHEAD_FRAME_MB`,
//! `VELO_BUFFER_AHEAD_FRAME_N`) and by idle budget (`VELO_BUFFER_AHEAD_IDLE_MB`).

use crate::frame;
use crate::shadow;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::env;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::Builder;
use std::time::{Duration, Instant};

use crate::shadow::Shadow;

/// 0 off (`0`/`off`), 1 report, 2 on (`1`, default ON).
fn mode() -> u8 {
    static M: OnceLock<u8> = OnceLock::new();
    *M.get_or_init(|| {
        let variable_result = env::var("VELO_BUFFER_AHEAD").unwrap_or_default();
        let m = match variable_result.trim() {
            "0" | "off" => 0,
            "report" => 1,
            "" | "1" | "on" => 2,
            other => {
                tracing::warn!(value = other, "VELO_BUFFER_AHEAD: 0, report, or 1; anything else is off");
                0
            }
        };
        if m != 0 {
            tracing::info!(
                "VELO_BUFFER_AHEAD={}: buffer view writes pre-create host copies on background worker (frame cap {} MB / {}, idle cap {} MB)",
                if m == 2 { "1" } else { "report" },
                frame_mb(),
                frame_n(),
                idle_mb()
            );
        }
        m
    })
}

#[inline]
pub(crate) fn on() -> bool {
    mode() != 0
}

fn env_u64(variable: &str, default: u64) -> u64 {
    env::var(variable)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(default)
}
fn lead_ms() -> u64 {
    static V: OnceLock<u64> = OnceLock::new();
    *V.get_or_init(|| env_u64("VELO_BUFFER_AHEAD_LEAD_MS", 5))
}
fn frame_mb() -> u64 {
    static V: OnceLock<u64> = OnceLock::new();
    *V.get_or_init(|| env_u64("VELO_BUFFER_AHEAD_FRAME_MB", 32))
}
fn frame_n() -> u64 {
    static V: OnceLock<u64> = OnceLock::new();
    *V.get_or_init(|| env_u64("VELO_BUFFER_AHEAD_FRAME_N", 32))
}
fn idle_mb() -> u64 {
    static V: OnceLock<u64> = OnceLock::new();
    *V.get_or_init(|| env_u64("VELO_BUFFER_AHEAD_IDLE_MB", 128))
}

const REHAND_MS: u64 = 2_000;
const MOST_NOTED: usize = 32_768;
const MOST_QUEUED: usize = 4_096;
const AGE_FRAMES: u64 = 300;

#[derive(Clone, Copy)]
enum C {
    Handed,
    HandedMb,
    QueueDrops,
    NotedCleared,
    Made,
    MadeBytes,
    MadeNs,
    FoundMade,
    FoundNs,
    NoCopy,
    SkipFrame,
    SkipIdle,
    Used,
    NeverAged,
    NeverLetGo,
    SlowFetch,
    SlowFetchNs,
    Covered,
    SlowNotFinished,
    SlowSkipped,
    SlowOtherRange,
    SlowOtherCopy,
    SlowNotHanded,
    OtherCopyAlive,
}
const N: usize = C::OtherCopyAlive as usize + 1;
static CN: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
static LEAD: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static MADE_LONGEST: AtomicU64 = AtomicU64::new(0);

#[inline]
fn add(c: C, number: u64) {
    CN[c as usize].fetch_add(number, Relaxed);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Queued,
    Making,
    Made(usize),
    Found(usize),
    NoCopy,
    Skipped,
}

struct Note {
    end: u64,
    first: Instant,
    state: State,
}

static NOTED: Mutex<BTreeMap<u64, Note>> = Mutex::new(BTreeMap::new());

struct Ahead {
    copy: Weak<Shadow>,
    bytes: u64,
    frame: u64,
}
static AHEAD: Mutex<Option<HashMap<usize, Ahead>>> = Mutex::new(None);
static IDLE_BYTES: AtomicU64 = AtomicU64::new(0);

static QUEUE: Mutex<VecDeque<(u64, u64)>> = Mutex::new(VecDeque::new());
static WAKE: Condvar = Condvar::new();

thread_local! {
    static DRAWING: Cell<bool> = const { Cell::new(false) };
    static CREATED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
pub(crate) fn creating() {
    CREATED.set(true);
}

pub(crate) struct Drawing;

#[inline]
pub(crate) fn drawing() -> Option<Drawing> {
    if !on() {
        return None;
    }
    DRAWING.set(true);
    Some(Drawing)
}

impl Drop for Drawing {
    fn drop(&mut self) {
        DRAWING.set(false);
    }
}

#[inline(never)]
pub(crate) fn written(address: u64, length: u64) {
    if address == 0 || length == 0 {
        return;
    }
    let current_time = Instant::now();
    {
        let mut noted = NOTED.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(n) = noted.get(&address)
            && n.end == address.saturating_add(length)
            && current_time.saturating_duration_since(n.first).as_millis() < u128::from(REHAND_MS)
        {
            return;
        }
        if noted.len() >= MOST_NOTED {
            noted.clear();
            add(C::NotedCleared, 1);
        }
        noted.insert(
            address,
            Note {
                end: address.saturating_add(length),
                first: current_time,
                state: State::Queued,
            },
        );
    }
    add(C::Handed, 1);
    add(C::HandedMb, length);
    if mode() != 2 {
        return;
    }
    start_worker();
    let mut queue = QUEUE.lock().unwrap_or_else(|error| error.into_inner());
    if queue.len() >= MOST_QUEUED {
        add(C::QueueDrops, 1);
        return;
    }
    queue.push_back((address, length));
    drop(queue);
    WAKE.notify_one();
}

fn set_state(address: u64, current_state: State) {
    if let Some(n) = NOTED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get_mut(&address)
    {
        n.state = current_state;
    }
}

fn start_worker() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let spawned = Builder::new().name("velo-bufahead".into()).spawn(worker);
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "VELO_BUFFER_AHEAD: worker failed to start");
        }
    });
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetThreadPriority(thread: *mut std::ffi::c_void, priority: i32) -> i32;
    fn GetCurrentThread() -> *mut std::ffi::c_void;
}

fn worker() {
    // THREAD_PRIORITY_BELOW_NORMAL: stay below recording threads.
    // SAFETY: current thread pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), -1) };
    let mut frame = 0u64;
    let (mut frame_bytes, mut frame_count) = (0u64, 0u64);
    loop {
        let (address, length) = {
            let mut queue = QUEUE.lock().unwrap_or_else(|error| error.into_inner());
            loop {
                if let Some(item) = queue.pop_front() {
                    break item;
                }
                queue = WAKE
                    .wait_timeout(queue, Duration::from_millis(500))
                    .map(|this_item| this_item.0)
                    .unwrap_or_else(|error| error.into_inner().0);
            }
        };
        let now_frame = frame::current();
        if now_frame != frame {
            (frame, frame_bytes, frame_count) = (now_frame, 0, 0);
        }
        age(now_frame);
        if frame_bytes.saturating_add(length) > frame_mb() << 20 || frame_count >= frame_n() {
            add(C::SkipFrame, 1);
            set_state(address, State::Skipped);
            continue;
        }
        if IDLE_BYTES.load(Relaxed) > idle_mb() << 20 {
            add(C::SkipIdle, 1);
            set_state(address, State::Skipped);
            continue;
        }
        set_state(address, State::Making);
        let began = Instant::now();
        CREATED.set(false);
        let duplicate = shadow::find_ahead(address, length);
        let created = CREATED.get();
        let ns = began.elapsed().as_nanos() as u64;
        let Some(duplicate) = duplicate else {
            add(C::NoCopy, 1);
            set_state(address, State::NoCopy);
            continue;
        };
        let identifier = Arc::as_ptr(&duplicate) as usize;
        if created {
            add(C::Made, 1);
            add(C::MadeBytes, length);
            add(C::MadeNs, ns);
            MADE_LONGEST.fetch_max(ns, Relaxed);
            frame_bytes = frame_bytes.saturating_add(length);
            frame_count += 1;
            IDLE_BYTES.fetch_add(length, Relaxed);
            AHEAD
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get_or_insert_with(HashMap::new)
                .insert(
                    identifier,
                    Ahead {
                        copy: Arc::downgrade(&duplicate),
                        bytes: length,
                        frame: now_frame,
                    },
                );
            set_state(address, State::Made(identifier));
        } else {
            add(C::FoundMade, 1);
            add(C::FoundNs, ns);
            set_state(address, State::Found(identifier));
        }
    }
}

fn age(frame: u64) {
    let mut ahead = AHEAD.lock().unwrap_or_else(|error| error.into_inner());
    let Some(mapping) = ahead.as_mut() else {
        return;
    };
    mapping.retain(|_, a| {
        let missing = a.copy.strong_count() == 0;
        let previous = frame.saturating_sub(a.frame) > AGE_FRAMES;
        if missing || previous {
            add(if missing { C::NeverLetGo } else { C::NeverAged }, 1);
            IDLE_BYTES.fetch_sub(a.bytes.min(IDLE_BYTES.load(Relaxed)), Relaxed);
            return false;
        }
        true
    });
}

#[inline]
pub(crate) fn fetch_begin() -> Option<Instant> {
    (on() && DRAWING.get()).then(Instant::now)
}

pub(crate) fn fetch_end(began: Option<Instant>, address: u64, length: u64, duplicate: usize) {
    let Some(began) = began else { return };
    let ns = began.elapsed().as_nanos() as u64;
    if duplicate != 0 {
        let mut ahead = AHEAD.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(a) = ahead
            .as_mut()
            .and_then(|this_ahead| this_ahead.remove(&duplicate))
        {
            add(C::Used, 1);
            IDLE_BYTES.fetch_sub(a.bytes.min(IDLE_BYTES.load(Relaxed)), Relaxed);
        }
    }
    if ns < 1_000_000 {
        return;
    }
    add(C::SlowFetch, 1);
    add(C::SlowFetchNs, ns);
    let noted = NOTED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .range(..=address)
        .next_back()
        .filter(|(_, n)| n.end > address)
        .map(|(&begin, n)| (begin, n.end, n.first, n.state));
    let Some((begin, finish, first, current_state)) = noted else {
        LEAD[0].fetch_add(1, Relaxed);
        add(C::SlowNotHanded, 1);
        return;
    };
    let lead = began.saturating_duration_since(first).as_secs_f64() * 1e3;
    let bucket = match lead {
        this_lead if this_lead < 1.0 => 1,
        this_lead if this_lead < 5.0 => 2,
        this_lead if this_lead < 20.0 => 3,
        this_lead if this_lead < 100.0 => 4,
        _ => 5,
    };
    LEAD[bucket].fetch_add(1, Relaxed);
    if lead >= lead_ms() as f64 {
        add(C::Covered, 1);
    }
    if mode() != 2 {
        return;
    }
    if (begin, finish) != (address, address.saturating_add(length)) {
        add(C::SlowOtherRange, 1);
        return;
    }
    match current_state {
        State::Queued | State::Making => add(C::SlowNotFinished, 1),
        State::Skipped => add(C::SlowSkipped, 1),
        State::Made(identifier) | State::Found(identifier) if identifier != duplicate => {
            add(C::SlowOtherCopy, 1);
            let alive = AHEAD
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
                .and_then(|ahead| ahead.get(&identifier))
                .is_some_and(|value| value.copy.strong_count() > 0);
            if alive {
                add(C::OtherCopyAlive, 1);
            }
        }
        _ => {}
    }
}
