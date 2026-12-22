//! Opt-in timing at guest payload boundaries. Tick durations are elapsed TSC time,
//! including preemption inside a callback. Known nested payloads and waits are
//! charged to their own rows. Phase rows are inclusive wall spans.

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::env;
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::io::{BufWriter, Write};
use std::mem;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::OnceLock;
use std::sync::atomic;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::thread;
use std::thread::Builder;
use std::thread::Thread;
use std::time::{Duration, Instant};
use velo_hle::joinwake;
use velo_hle::modules::lifecycle;
use velo_hle::modules::placement;
use velo_loader::DetourError;

use windows_sys::Win32::System::Threading::GetCurrentThreadId;

const HASH: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const THREADS: usize = 64;
const SLOTS: usize = 4096;
const RING_DEFAULT: usize = 8192;
const RING_MIN: usize = 1024;
const RING_MAX: usize = 524_288;
const WAIT: u32 = 1 << 31;
const PHASE: u32 = 1 << 30;
const SIGNAL: u32 = 1 << 29;
const DISPATCH: u32 = 1 << 28;
const EVENT_KIND: u32 = WAIT | PHASE | SIGNAL | DISPATCH;
const PERIOD: u64 = 300;
const TRAMPOLINE: u32 = 0x0512_9810;
const UNWRAPPED: u32 = 1 << 27;
const KEY_FLAGS: u32 = EVENT_KIND | UNWRAPPED;
const ANIM_TASK: u32 = 0x048b_4670;
const ANIM_PRE_JOB: u32 = 0x048b_4600;
const ANIM_POST_JOB: u32 = 0x048b_47c0;
const ANIM_SPAWN_JOB: u32 = 0x048b_4840;
const EVALUATES: u32 = 1 << 16;
const RESUMED: u32 = 1 << 17;
const PUSH_JOB: u32 = 0x04da_41a0;
const WAKE_WORKERS: u32 = 0x04da_4240;
static BASE: AtomicUsize = AtomicUsize::new(0);
static SIZE: AtomicUsize = AtomicUsize::new(0);
static MAIN_TID: AtomicU32 = AtomicU32::new(0);
static NEXT: AtomicUsize = AtomicUsize::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);
static REPORT_AT: AtomicU64 = AtomicU64::new(0);
static REPORT_THREAD: OnceLock<Thread> = OnceLock::new();
static EXITED: AtomicBool = AtomicBool::new(false);
static RING: AtomicUsize = AtomicUsize::new(0);
static MIN_TICKS: AtomicU64 = AtomicU64::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Default)]
struct Totals {
    ticks: u64,
    calls: u64,
    max: u64,
}

impl Totals {
    fn merge(&mut self, another: Self) {
        self.ticks += another.ticks;
        self.calls += another.calls;
        self.max = self.max.max(another.max);
    }
}

struct Entry {
    key: AtomicU32,
    version: AtomicU32,
    ticks: AtomicU64,
    calls: AtomicU64,
    max: AtomicU64,
}

impl Entry {
    const fn new() -> Self {
        Self {
            key: AtomicU32::new(0),
            version: AtomicU32::new(0),
            ticks: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            max: AtomicU64::new(0),
        }
    }

    fn add(&self, lookup_key: u32, ticks: u64) {
        // Only the shard's owning thread writes. x86 preserves store order.
        let load_result = self.version.load(Relaxed);
        self.version.store(load_result.wrapping_add(1), Relaxed);
        atomic::fence(Release);
        self.key.store(lookup_key, Relaxed);
        self.ticks.store(self.ticks.load(Relaxed) + ticks, Relaxed);
        self.calls.store(self.calls.load(Relaxed) + 1, Relaxed);
        self.max.store(self.max.load(Relaxed).max(ticks), Relaxed);
        self.version.store(load_result.wrapping_add(2), Release);
    }

    fn read(&self) -> Result<Option<(u32, Totals)>, ()> {
        for _ in 0..4 {
            let load_result = self.version.load(Acquire);
            if load_result & 1 != 0 {
                continue;
            }
            let lookup_key = self.key.load(Relaxed);
            if lookup_key == 0 {
                return Ok(None);
            }
            let totals = Totals {
                ticks: self.ticks.load(Relaxed),
                calls: self.calls.load(Relaxed),
                max: self.max.load(Relaxed),
            };
            atomic::fence(Acquire);
            if load_result == self.version.load(Relaxed) {
                return Ok(Some((lookup_key, totals)));
            }
        }
        Err(())
    }
}

// The writer clears the commit timestamp before changing a slot, then
// publishes its new timestamp. The reader validates the timestamp again
// after its loads. All accesses are atomic even if the snapshot races a wrap.
struct Event {
    end: AtomicU64,
    start: AtomicU64,
    subject: AtomicU64,
    tag: AtomicU64,
}

impl Event {
    const fn new() -> Self {
        Self {
            end: AtomicU64::new(0),
            start: AtomicU64::new(0),
            subject: AtomicU64::new(0),
            tag: AtomicU64::new(0),
        }
    }

    fn write(&self, begin: u64, finish: u64, subject: usize, lookup_key: u32, detail: u32) {
        self.end.store(0, Relaxed);
        atomic::fence(Release);
        self.start.store(begin, Relaxed);
        self.subject.store(subject as u64, Relaxed);
        self.tag
            .store((u64::from(lookup_key) << 32) | u64::from(detail), Relaxed);
        self.end.store(finish, Release);
    }

    fn read(&self) -> Option<(u64, u64, u64, u64)> {
        for _ in 0..4 {
            let finish = self.end.load(Acquire);
            if finish == 0 {
                // May be empty or in the process of wrapping.
                continue;
            }
            let begin = self.start.load(Relaxed);
            let subject = self.subject.load(Relaxed);
            let marker = self.tag.load(Relaxed);
            atomic::fence(Acquire);
            if finish == self.end.load(Relaxed) {
                return Some((begin, finish, subject, marker));
            }
        }
        None
    }
}

#[repr(align(64))]
struct Shard {
    tid: AtomicU32,
    entries: [Entry; SLOTS],
    ring: OnceLock<Box<[Event]>>,
    written: AtomicUsize,
    filtered: AtomicU64,
    min_ticks: AtomicU64,
}

impl Shard {
    const fn new() -> Self {
        Self {
            tid: AtomicU32::new(0),
            entries: [const { Entry::new() }; SLOTS],
            ring: OnceLock::new(),
            written: AtomicUsize::new(0),
            filtered: AtomicU64::new(0),
            min_ticks: AtomicU64::new(0),
        }
    }

    fn claim(&self, ring_length: usize, minimum_ticks: u64) {
        self.min_ticks.store(minimum_ticks, Relaxed);
        if ring_length != 0 {
            self.ring
                .get_or_init(|| (0..ring_length).map(|_| Event::new()).collect());
        }
    }

    fn event(&self, begin: u64, finish: u64, subject: usize, lookup_key: u32, detail: u32) {
        let Some(ring) = self.ring.get() else { return };
        let load_result = self.written.load(Relaxed);
        ring[load_result & (ring.len() - 1)].write(begin, finish, subject, lookup_key, detail);
        self.written.store(load_result.wrapping_add(1), Relaxed);
    }

    fn trace(
        &self,
        begin: u64,
        finish: u64,
        subject: usize,
        lookup_key: u32,
        detail: u32,
        ticks: u64,
    ) {
        if retains(
            lookup_key,
            finish.saturating_sub(begin),
            self.min_ticks.load(Relaxed),
        ) {
            self.event(begin, finish, subject, lookup_key, detail);
        } else {
            self.filtered
                .store(self.filtered.load(Relaxed) + 1, Relaxed);
        }
        self.record(lookup_key & !UNWRAPPED, ticks);
    }

    fn record(&self, lookup_key: u32, ticks: u64) {
        let begin = (lookup_key.wrapping_mul(0x9e37_79b9) >> 20) as usize;
        for probe in 0..SLOTS {
            let entry = &self.entries[(begin + probe) & (SLOTS - 1)];
            let current = entry.key.load(Relaxed);
            if current == 0 || current == lookup_key {
                entry.add(lookup_key, ticks);
                return;
            }
        }
        DROPPED.fetch_add(1, Relaxed);
    }
}

static TABLES: [Shard; THREADS] = [const { Shard::new() }; THREADS];

thread_local! {
    static SHARD: Cell<Option<usize>> = const { Cell::new(None) };
    static CHILD_TICKS: Cell<u64> = const { Cell::new(0) };
    static ACTIVE_PAYLOAD: Cell<u32> = const { Cell::new(0) };
}

fn shard() -> Option<&'static Shard> {
    SHARD.with(|slot| {
        let index = slot.get().unwrap_or_else(|| {
            let index = NEXT.fetch_add(1, Relaxed);
            if let Some(shard) = TABLES.get(index) {
                shard.claim(RING.load(Relaxed), MIN_TICKS.load(Relaxed));
                shard.tid.store(unsafe { GetCurrentThreadId() }, Release);
            }
            slot.set(Some(index));
            index
        });
        TABLES.get(index)
    })
}

pub(crate) fn start_main() {
    MAIN_TID.store(unsafe { GetCurrentThreadId() }, Relaxed);
    placement::title_thread();
}

#[inline]
fn tsc() -> u64 {
    // Fence both sides so the read brackets the callback's instructions.
    unsafe {
        core::arch::x86_64::_mm_lfence();
        let tick = core::arch::x86_64::_rdtsc();
        core::arch::x86_64::_mm_lfence();
        tick
    }
}

fn timed<T>(lookup_key: u32, subject: usize, detail: u32, callback: impl FnOnce() -> T) -> T {
    let shard = shard();
    let parent = CHILD_TICKS.with(|ticks| ticks.replace(0));
    let payload = (lookup_key & EVENT_KIND == 0)
        .then(|| ACTIVE_PAYLOAD.with(|active| active.replace(lookup_key & !KEY_FLAGS)));
    let begin = tsc();
    let result = callback();
    let finish = tsc();
    let elapsed = finish.saturating_sub(begin);
    let children = CHILD_TICKS.with(|ticks| ticks.replace(parent.saturating_add(elapsed)));
    if let Some(previous) = payload {
        ACTIVE_PAYLOAD.with(|active| active.set(previous));
    }
    if let Some(shard) = shard {
        let lookup_key = if lookup_key == 0 {
            DISPATCH
        } else {
            lookup_key
        };
        let ticks = if lookup_key & PHASE != 0 {
            elapsed
        } else {
            elapsed.saturating_sub(children)
        };
        shard.trace(begin, finish, subject, lookup_key, detail, ticks);
    } else {
        DROPPED.fetch_add(1, Relaxed);
    }
    result
}

fn retains(lookup_key: u32, ticks: u64, minimum_ticks: u64) -> bool {
    ticks >= minimum_ticks || lookup_key & (WAIT | PHASE | SIGNAL) != 0
}

fn ring_len(value: Option<&str>) -> usize {
    value
        .and_then(|value| value.trim().parse::<usize>().ok())
        .map_or(RING_DEFAULT, |length| {
            length.clamp(RING_MIN, RING_MAX).next_power_of_two()
        })
}

fn min_us(value: Option<&str>) -> u64 {
    value
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0)
}

fn us_to_ticks(micros: u64, ticks: u64, elapsed: Duration) -> u64 {
    let scaled = u128::from(micros)
        .saturating_mul(u128::from(ticks))
        .saturating_mul(1_000)
        / elapsed.as_nanos().max(1);
    u64::try_from(scaled).unwrap_or(u64::MAX)
}

fn calibrated_ticks(micros: u64) -> u64 {
    if micros == 0 {
        return 0;
    }
    let start = Instant::now();
    let begin = tsc();
    thread::sleep(Duration::from_millis(20));
    us_to_ticks(micros, tsc().saturating_sub(begin), start.elapsed())
}

#[derive(Clone, Copy)]
struct Image {
    base: usize,
    size: usize,
}

impl Image {
    fn current() -> Self {
        Self {
            base: BASE.load(Relaxed),
            size: SIZE.load(Relaxed),
        }
    }

    fn rva(self, target: usize) -> u32 {
        let image_offset = target.wrapping_sub(self.base);
        if image_offset < self.size && image_offset < UNWRAPPED as usize {
            image_offset as u32
        } else {
            0
        }
    }

    fn follow_jmp(self, target: usize) -> usize {
        let image_offset = self.rva(target) as usize;
        let code = target as *const u8;
        if image_offset == 0 || image_offset + 5 > self.size || unsafe { code.read() } != 0xe9 {
            return target;
        }
        let relative = unsafe { code.add(1).cast::<i32>().read_unaligned() };
        target
            .wrapping_add(5)
            .wrapping_add(relative as isize as usize)
    }
}

fn payload_rva(target: usize) -> u32 {
    Image::current().rva(target)
}

fn unwrap_trampoline(picture: Image, context: usize, node: usize) -> (u32, usize, u32) {
    if context == 0 || node == 0 {
        return (TRAMPOLINE, node, 0);
    }
    let object = unsafe { (context as *const usize).read_unaligned() };
    let nested = unsafe { ((context + 8) as *const usize).read_unaligned() };
    let index = unsafe { ((node + 0x20) as *const u32).read_unaligned() };
    let lookup_key = match picture.rva(picture.follow_jmp(nested)) {
        0 => TRAMPOLINE,
        inner_image_offset => UNWRAPPED | inner_image_offset,
    };
    let subject = if object == 0 { context } else { object };
    (lookup_key, subject, index)
}

fn anim_subject(image_offset: u32, task: usize, detail: u32) -> (usize, u32) {
    let object = || unsafe { ((task + 0x20) as *const usize).read_unaligned() };
    match image_offset {
        ANIM_TASK => {
            let evaluates = unsafe { ((task + 0x30) as *const u8).read() } != 0;
            let resumed = unsafe { ((task + 0x50) as *const usize).read_unaligned() } != 0;
            let flag_bits = (u32::from(evaluates) * EVALUATES) | (u32::from(resumed) * RESUMED);
            (object(), detail | flag_bits)
        }
        ANIM_PRE_JOB | ANIM_POST_JOB | ANIM_SPAWN_JOB => (object(), detail),
        _ => (task, detail),
    }
}

extern "win64" fn dispatch(
    task: usize,
    number: usize,
    this_number: usize,
    inner_number: usize,
) -> u64 {
    // SysDependency passes exactly one pointer. In particular the low byte
    // of the result controls whether the job yielded and should be queued again.
    let target = unsafe { (task as *const usize).read_unaligned() };
    let run: extern "win64" fn(usize, usize, usize, usize) -> u64 =
        unsafe { mem::transmute(target) };
    let pool = unsafe { ((task + 0xb) as *const u8).read() };
    let priority = unsafe { ((task + 0xc) as *const u8).read() };
    let detail = (u32::from(pool) << 8) | u32::from(priority);
    let image_offset = payload_rva(target);
    let lookup_key = match image_offset {
        0 | 0x0257_0310 | 0x0256_fa70 | 0x04ea_a040 | 0x0257_05c0 => DISPATCH | image_offset,
        _ => image_offset,
    };
    let (subject, detail) = anim_subject(image_offset, task, detail);
    timed(lookup_key, subject, detail, || {
        run(task, number, this_number, inner_number)
    })
}

// The verified payload sites set at most two integer arguments. Preserve
// the first three argument registers and all of RAX on return.
extern "win64" fn node(context: usize, node: usize, guest_r8: usize, target: usize) -> u64 {
    let run: extern "win64" fn(usize, usize, usize) -> u64 = unsafe { mem::transmute(target) };
    let image_offset = payload_rva(target);
    let (lookup_key, subject, detail) = if image_offset == TRAMPOLINE {
        unwrap_trampoline(Image::current(), context, node)
    } else {
        (image_offset, node, 0)
    };
    timed(lookup_key, subject, detail, || run(context, node, guest_r8))
}

extern "win64" fn closure(context: usize, guest_rdx: usize, guest_r8: usize, target: usize) -> u64 {
    let run: extern "win64" fn(usize, usize, usize) -> u64 = unsafe { mem::transmute(target) };
    timed(payload_rva(target), context, 0, || {
        run(context, guest_rdx, guest_r8)
    })
}

extern "win64" fn anim_callback(context: usize, _rdx: usize, _r8: usize, target: usize) {
    let run: extern "win64" fn(usize) = unsafe { mem::transmute(target) };
    timed(payload_rva(target), context, 0, || run(context));
}

fn instant_on(shard: Option<&Shard>, lookup_key: u32, subject: usize, detail: u32) {
    let current_time = tsc();
    if let Some(shard) = shard {
        shard.trace(current_time, current_time, subject, lookup_key, detail, 0);
    } else {
        DROPPED.fetch_add(1, Relaxed);
    }
}

fn instant(lookup_key: u32, subject: usize, detail: u32) {
    instant_on(shard(), lookup_key, subject, detail);
}

pub(crate) fn active() -> bool {
    ACTIVE.load(Relaxed)
}

fn wake_event(
    pool_id: u32,
    ask: i32,
    awake: usize,
    sleepers: usize,
    weight: u32,
    has_published: bool,
    woken: u32,
) -> (usize, u32) {
    let subject = ((weight as usize) << 32)
        | (((pool_id & 0xff) as usize) << 24)
        | ((ask.clamp(0, 255) as usize) << 16)
        | (awake.min(255) << 8)
        | (woken.min(255) as usize);
    let detail = (u32::from(has_published) << 31)
        | ((sleepers.min(255) as u32) << 23)
        | (weight & 0x007f_ffff);
    (subject, detail)
}

pub(crate) fn note_wake(
    pool_id: u32,
    ask: i32,
    awake: usize,
    sleepers: usize,
    weight: u32,
    has_published: bool,
    woken: u32,
) {
    let (subject, detail) = wake_event(pool_id, ask, awake, sleepers, weight, has_published, woken);
    instant(SIGNAL | WAKE_WORKERS, subject, detail);
}

fn anim_push(picture: Image, task: usize) -> Option<(usize, u32)> {
    if task == 0 || picture.rva(unsafe { (task as *const usize).read_unaligned() }) != ANIM_TASK {
        return None;
    }
    let byte =
        |displacement: usize| u32::from(unsafe { ((task + displacement) as *const u8).read() });
    let object = unsafe { ((task + 0x20) as *const usize).read_unaligned() };
    let resumed = unsafe { ((task + 0x50) as *const usize).read_unaligned() } != 0;
    let detail = (u32::from(resumed) << 24) | (byte(0xd) << 16) | (byte(0xb) << 8) | byte(0xc);
    Some((object, detail))
}

fn note_push(picture: Image, task: usize) {
    if let Some((object, detail)) = anim_push(picture, task) {
        instant(SIGNAL | PUSH_JOB, object, detail);
    }
}

extern "win64" fn push_job(queues: usize, task: usize) {
    note_push(Image::current(), task);
    let address = BASE.load(Relaxed) + PUSH_JOB as usize;
    let initial: extern "win64" fn(usize, usize) = unsafe { mem::transmute(address) };
    initial(queues, task);
}

pub(crate) fn park<T>(slot: usize, callback: impl FnOnce() -> T) -> T {
    timed(WAIT | 0x0221_c3bd, slot, 0, callback)
}

pub(crate) fn tick<T>(callback: impl FnOnce() -> T) -> T {
    timed(PHASE | 0x0081_2620, 0, 0, callback)
}

fn main_wait<T>(image_offset: u32, event: usize, callback: impl FnOnce() -> T) -> T {
    if unsafe { GetCurrentThreadId() } == MAIN_TID.load(Relaxed) {
        timed(WAIT | image_offset, event, 0, callback)
    } else {
        callback()
    }
}

pub(crate) unsafe extern "system" fn descriptor_wait(event: usize) -> u32 {
    main_wait(0x5df640, event, || unsafe { joinwake::desc_wait(event) })
}

pub(crate) fn install_descriptor_wait(base: usize, size: usize) {
    // Join wake may have declined the image before publishing its base.
    if !unsafe { joinwake::validate_descriptor_site(base, size) } {
        tracing::warn!("T_update trace: descriptor body or wait thunk differs");
        return;
    }
    const OLD: [u8; 5] = [0xe8, 0x8b, 0x8e, 0xb9, 0xff];
    let code = stub(&[], wait::<0x5df640> as *const () as usize);
    if let Err(error) = unsafe { velo_loader::call_stub(base + 0x5df640, &OLD, &code) } {
        tracing::warn!(%error, "T_update trace: descriptor wait unavailable");
    }
}

extern "win64" fn wait<const RVA: u32>(event: usize) -> u32 {
    // Original one-argument thunk sets timeout=INFINITE and forwards to
    // the same title IAT. Keep its return value and Win32 last error.
    let address = BASE.load(Relaxed) + 0x17_84d0;
    let initial: extern "win64" fn(usize) -> u32 = unsafe { mem::transmute(address) };
    main_wait(RVA, event, || initial(event))
}

extern "win64" fn signal<const RVA: u32>(event: usize) -> i32 {
    let address = BASE.load(Relaxed) + 0x5930;
    let set_event: extern "win64" fn(usize) -> i32 = unsafe { mem::transmute(address) };
    let payload = ACTIVE_PAYLOAD.with(Cell::get);
    timed(SIGNAL | RVA, event, payload, || set_event(event))
}

extern "win64" fn flip(number: usize, this_number: usize, inner_number: usize, d: usize) -> u64 {
    let address = BASE.load(Relaxed) + 0x26786c0;
    let initial: extern "win64" fn(usize, usize, usize, usize) -> u64 =
        unsafe { mem::transmute(address) };
    timed(PHASE | 0x26786c0, 0, 0, || {
        initial(number, this_number, inner_number, d)
    })
}

extern "win64" fn phase1<const RVA: u32>(
    number: usize,
    this_number: usize,
    inner_number: usize,
    d: usize,
) -> u64 {
    let address = BASE.load(Relaxed) + RVA as usize;
    let initial: extern "win64" fn(usize, usize, usize, usize) -> u64 =
        unsafe { mem::transmute(address) };
    timed(PHASE | RVA, number, 0, || {
        initial(number, this_number, inner_number, d)
    })
}

/// The prefix restores displaced argument setup and optionally loads the
/// indirect target into an otherwise unused argument register. The JMP adds
/// no frame: the Rust wrapper sees the original call's alignment and shadow
/// space. The payload wrappers preserve all of RAX. The verified sites
/// use integer arguments, and Win64 preserves the guest nonvolatiles.
fn stub(prefix: &[u8], target: usize) -> Vec<u8> {
    let mut raw_bytes = prefix.to_vec();
    raw_bytes.extend([0xff, 0x25, 0, 0, 0, 0]);
    raw_bytes.extend(target.to_le_bytes());
    raw_bytes
}

struct Place {
    rva: usize,
    old: &'static [u8],
    prefix: &'static [u8],
    target: usize,
}

const CORE_COUNT: usize = 22;
const PUSH_COUNT: usize = 5;
static CORE_INSTALLED: AtomicUsize = AtomicUsize::new(0);
static PUSH_MASK: AtomicU32 = AtomicU32::new(0);

fn core_sites() -> [Place; CORE_COUNT] {
    [
        // 0x63cd0's loop can run several nodes and skip some entirely. Time
        // the payload call itself, after the gate and begin hook.
        Place {
            rva: 0x63e71,
            old: &[0x48, 0x83, 0xe1, 0xf0, 0xff, 0x53, 0x50],
            prefix: &[0x48, 0x83, 0xe1, 0xf0, 0x4c, 0x8b, 0x4b, 0x50],
            target: node as *const () as usize,
        },
        Place {
            rva: 0x2570357,
            old: &[0x48, 0x83, 0xe1, 0xf0, 0xff, 0x56, 0x30],
            prefix: &[0x48, 0x83, 0xe1, 0xf0, 0x4c, 0x8b, 0x4e, 0x30],
            target: node as *const () as usize,
        },
        Place {
            rva: 0x256fb79,
            old: &[0x48, 0x83, 0xe1, 0xf0, 0xff, 0x96, 0xb0, 0, 0, 0],
            prefix: &[0x48, 0x83, 0xe1, 0xf0, 0x4c, 0x8b, 0x8e, 0xb0, 0, 0, 0],
            target: closure as *const () as usize,
        },
        Place {
            rva: 0x256fbd5,
            old: &[0x48, 0x83, 0xe1, 0xf0, 0xff, 0x96, 0xb0, 0, 0, 0],
            prefix: &[0x48, 0x83, 0xe1, 0xf0, 0x4c, 0x8b, 0x8e, 0xb0, 0, 0, 0],
            target: closure as *const () as usize,
        },
        // 0x25705c0 delegates to 0x2570630. Preserve its TLS tag store.
        Place {
            rva: 0x2570651,
            old: &[0x48, 0x89, 0x87, 0, 0x14, 0, 0, 0xff, 0x52, 0x50],
            prefix: &[0x48, 0x89, 0x87, 0, 0x14, 0, 0, 0x4c, 0x8b, 0x4a, 0x50],
            target: closure as *const () as usize,
        },
        // Inline main-thread render graph nodes have a one-argument callback.
        Place {
            rva: 0x258dc16,
            old: &[0x48, 0x83, 0xe1, 0xf0, 0xff, 0x53, 0x50],
            prefix: &[0x48, 0x83, 0xe1, 0xf0, 0x4c, 0x8b, 0x4b, 0x50],
            target: closure as *const () as usize,
        },
        Place {
            rva: 0x48b46b9,
            old: &[0x48, 0x89, 0xd9, 0xff, 0xd0],
            prefix: &[0x48, 0x89, 0xd9, 0x49, 0x89, 0xc1],
            target: anim_callback as *const () as usize,
        },
        Place {
            rva: 0x48b471d,
            old: &[0x48, 0x89, 0xd9, 0xff, 0xd0],
            prefix: &[0x48, 0x89, 0xd9, 0x49, 0x89, 0xc1],
            target: anim_callback as *const () as usize,
        },
        Place {
            rva: 0x5098988,
            old: &[0xe8, 0x43, 0xfb, 0x0d, 0xfb],
            prefix: &[],
            target: wait::<0x5098988> as *const () as usize,
        },
        Place {
            rva: 0x2064e5a,
            old: &[0xe8, 0x71, 0x36, 0x11, 0xfe],
            prefix: &[],
            target: wait::<0x2064e5a> as *const () as usize,
        },
        Place {
            rva: 0x5180d5e,
            old: &[0xe8, 0x6d, 0x77, 0xff, 0xfa],
            prefix: &[],
            target: wait::<0x5180d5e> as *const () as usize,
        },
        Place {
            rva: 0x258dba1,
            old: &[0xe8, 0x2a, 0xa9, 0xbe, 0xfd],
            prefix: &[],
            target: wait::<0x258dba1> as *const () as usize,
        },
        Place {
            rva: 0x3d9739a,
            old: &[0xe8, 0x31, 0x11, 0x3e, 0xfc],
            prefix: &[],
            target: wait::<0x3d9739a> as *const () as usize,
        },
        Place {
            rva: 0x4e53aac,
            old: &[0xe8, 0x7f, 0x1e, 0x1b, 0xfb],
            prefix: &[],
            target: signal::<0x4e53aac> as *const () as usize,
        },
        Place {
            rva: 0x1f6587d,
            old: &[0xe8, 0xae, 0x0, 0xa, 0xfe],
            prefix: &[],
            target: signal::<0x1f6587d> as *const () as usize,
        },
        Place {
            rva: 0x3921c1c,
            old: &[0xe8, 0xf, 0x3d, 0x6e, 0xfc],
            prefix: &[],
            target: signal::<0x3921c1c> as *const () as usize,
        },
        Place {
            rva: 0x21c3b7d,
            old: &[0xe8, 0xae, 0x1d, 0xe4, 0xfd],
            prefix: &[],
            target: signal::<0x21c3b7d> as *const () as usize,
        },
        Place {
            rva: 0x3d97304,
            old: &[0xe8, 0xb7, 0x13, 0x8e, 0xfe],
            prefix: &[],
            target: flip as *const () as usize,
        },
        Place {
            rva: 0x3d97310,
            old: &[0xe8, 0xab, 0x7, 0x30, 0xfe],
            prefix: &[],
            target: phase1::<0x2097ac0> as *const () as usize,
        },
        Place {
            rva: 0x3d9731c,
            old: &[0xe8, 0x2f, 0x0, 0x0, 0x0],
            prefix: &[],
            target: phase1::<0x3d97350> as *const () as usize,
        },
        Place {
            rva: 0x511a91,
            old: &[0xe8, 0x7a, 0x0, 0x0, 0x0],
            prefix: &[],
            target: phase1::<0x511b10> as *const () as usize,
        },
        // Keep dispatch last. It suppresses wrappers with nested payload sites.
        // 0x221c29a: call [rbx]. Include mov rcx,rbx for a five-byte replacement.
        Place {
            rva: 0x221c297,
            old: &[0x48, 0x89, 0xd9, 0xff, 0x13],
            prefix: &[0x48, 0x89, 0xd9],
            target: dispatch as *const () as usize,
        },
    ]
}

fn push_sites() -> [Place; PUSH_COUNT] {
    [
        Place {
            rva: 0x221c315,
            old: &[0xe8, 0x86, 0x7e, 0xb8, 0x02],
            prefix: &[],
            target: push_job as *const () as usize,
        },
        Place {
            rva: 0x221c34a,
            old: &[0xe8, 0x51, 0x7e, 0xb8, 0x02],
            prefix: &[],
            target: push_job as *const () as usize,
        },
        Place {
            rva: 0x4da415c,
            old: &[0xe8, 0x3f, 0x00, 0x00, 0x00],
            prefix: &[],
            target: push_job as *const () as usize,
        },
        Place {
            rva: 0x50f6be1,
            old: &[0xe8, 0xba, 0xd5, 0xca, 0xff],
            prefix: &[],
            target: push_job as *const () as usize,
        },
        Place {
            rva: 0x5271933,
            old: &[0xe8, 0x68, 0x28, 0xb3, 0xff],
            prefix: &[],
            target: push_job as *const () as usize,
        },
    ]
}

#[cfg(test)]
pub(crate) fn patch_ranges() -> impl Iterator<Item = (usize, usize)> {
    core_sites()
        .into_iter()
        .chain(push_sites())
        .map(|item| (item.rva, item.old.len()))
}

fn matches_site(site: &Place, base: usize, size: usize) -> bool {
    site.rva + site.old.len() <= size
        && unsafe { slice::from_raw_parts((base + site.rva) as *const u8, site.old.len()) }
            == site.old
}

fn place(base: usize, site: &Place) -> Result<(), DetourError> {
    unsafe { velo_loader::call_stub(base + site.rva, site.old, &stub(site.prefix, site.target)) }
}

fn install_optional(
    check: impl Fn(&Place) -> bool,
    mut patch: impl FnMut(&Place) -> Result<(), DetourError>,
) -> u32 {
    let mut mask = 0;
    for (index, site) in push_sites().iter().enumerate() {
        let result = if check(site) {
            patch(site)
        } else {
            Err(DetourError::OtherCode(site.rva))
        };
        match result {
            Ok(()) => mask |= 1 << index,
            Err(error) => tracing::warn!(
                rva = format_args!("{:#x}", site.rva), %error, mask,
                "T_update trace: push observer unavailable"
            ),
        }
    }
    mask
}

pub(crate) fn push_sites_installed() -> u32 {
    PUSH_MASK.load(Acquire)
}

/// Only called after the core has initialized the trace image and callbacks.
pub(crate) fn install_push_observers(base: usize, size: usize) {
    if !active() || BASE.load(Relaxed) != base || SIZE.load(Relaxed) != size {
        return;
    }
    let mask = install_optional(
        |site| matches_site(site, base, size),
        |site| place(base, site),
    );
    PUSH_MASK.store(mask, Release);
    tracing::info!(
        installed = mask.count_ones(),
        expected = PUSH_COUNT,
        mask = push_sites_installed(),
        "T_update trace push coverage"
    );
}

pub(crate) fn install(digest: &str, base: usize, size: usize, trace_path: PathBuf) -> bool {
    if env::var_os("VELO_TUPDATE_JOB_TRACE").as_deref() != Some(OsStr::new("1")) {
        return false;
    }
    if digest != HASH {
        tracing::warn!("T_update trace: title build has no verified sites");
        return false;
    }

    let sites = core_sites();
    for site in &sites {
        if !matches_site(site, base, size) {
            tracing::warn!(
                rva = format_args!("{:#x}", site.rva),
                "T_update trace: core site differs"
            );
            return false;
        }
    }

    // Cumulative timing and counts have the same origin.
    let _ = REPORT.set(Report {
        start: Instant::now(),
        tsc: tsc(),
        trace_path,
    });
    BASE.store(base, Relaxed);
    SIZE.store(size, Relaxed);
    let ring = ring_len(env::var("VELO_TUPDATE_RING").ok().as_deref());
    let min_ticks = calibrated_ticks(min_us(env::var("VELO_TUPDATE_MIN_US").ok().as_deref()));
    RING.store(ring, Relaxed);
    MIN_TICKS.store(min_ticks, Relaxed);
    let mut installed = 0;
    for site in &sites {
        if let Err(error) = place(base, site) {
            tracing::warn!(
                rva = format_args!("{:#x}", site.rva), %error, installed, expected = CORE_COUNT,
                "T_update trace: incomplete core instrumentation"
            );
            break;
        }
        installed += 1;
    }
    CORE_INSTALLED.store(installed, Release);
    if installed == 0 {
        return false;
    }
    match Builder::new()
        .name("velo-tupdate-report".into())
        .spawn(report_worker)
    {
        Ok(worker_thread) => {
            let _ = REPORT_THREAD.set(worker_thread.thread().clone());
        }
        Err(error) => tracing::warn!(%error, "T_update periodic reporter could not start"),
    }
    lifecycle::before_exit(exit);
    unsafe extern "C" {
        fn atexit(callback: extern "C" fn()) -> i32;
    }
    if unsafe { atexit(exit) } != 0 {
        tracing::warn!("T_update trace: could not register CRT exit callback");
    }
    tracing::info!(
        installed,
        expected = sites.len(),
        ring,
        min_ticks,
        "T_update trace core coverage"
    );
    ACTIVE.store(true, Release);
    true
}

struct Report {
    start: Instant,
    tsc: u64,
    trace_path: PathBuf,
}

static REPORT: OnceLock<Report> = OnceLock::new();

fn report_worker() {
    let Some(summary) = REPORT.get() else { return };
    let mut latest = 0;
    while !EXITED.load(Acquire) {
        let frames = REPORT_AT.load(Acquire);
        if frames != latest {
            summary.dump(frames, false);
            latest = frames;
        }
        thread::park();
    }
}

pub(crate) fn frame(interval_us: u32, total_draws: u64) {
    velo_loader::rea_profiler_frame(interval_us, total_draws);
    let frames = FRAMES.fetch_add(1, Relaxed) + 1;
    if frames.is_multiple_of(PERIOD)
        && let Some(worker_thread) = REPORT_THREAD.get()
    {
        REPORT_AT.fetch_max(frames, Release);
        worker_thread.unpark();
    }
}

pub(crate) extern "C" fn exit() {
    if let Some(report) = REPORT.get()
        && !EXITED.swap(true, AcqRel)
    {
        if let Some(worker_thread) = REPORT_THREAD.get() {
            worker_thread.unpark();
        }
        report.dump(FRAMES.load(Relaxed), true);
        match dump_ring(&report.trace_path) {
            Ok(()) => {
                tracing::info!(path = %report.trace_path.display(), "T_update rolling trace saved")
            }
            Err(error) => tracing::warn!(%error, "T_update rolling trace could not be saved"),
        }
    }
}

fn dump_ring(file_path: &Path) -> io::Result<()> {
    let mut buffer_writer = BufWriter::new(File::create(file_path)?);
    write_ring(
        &TABLES,
        MAIN_TID.load(Relaxed),
        DROPPED.load(Relaxed),
        &mut buffer_writer,
    )?;
    buffer_writer.flush()
}

fn write_ring<'a>(
    shards: impl IntoIterator<Item = &'a Shard>,
    main_thread_id: u32,
    discarded: u64,
    output: &mut impl Write,
) -> io::Result<()> {
    let mut events = Vec::new();
    let mut overwritten = 0usize;
    let mut filtered = 0u64;
    let mut ring_length = 0usize;
    for shard in shards {
        let thread_id = shard.tid.load(Acquire);
        if thread_id == 0 {
            continue;
        }
        filtered += shard.filtered.load(Relaxed);
        if let Some(ring) = shard.ring.get() {
            ring_length = ring_length.max(ring.len());
            overwritten += shard.written.load(Relaxed).saturating_sub(ring.len());
            events.extend(ring.iter().filter_map(Event::read).map(
                |(begin, finish, subject, marker)| (begin, finish, thread_id, subject, marker),
            ));
        }
    }
    events.sort_unstable();
    writeln!(
        output,
        "# main_tid={main_thread_id} overwritten={overwritten} dropped={discarded} ring_len={ring_length} filtered={filtered} core={}/{CORE_COUNT} push_mask={:#x}",
        CORE_INSTALLED.load(Acquire),
        push_sites_installed()
    )?;
    writeln!(
        output,
        "start_tsc\tend_tsc\ttid\tkind\trva\tsubject\tdetail"
    )?;
    for (begin, finish, thread_id, subject, marker) in events {
        let lookup_key = (marker >> 32) as u32;
        let category = match lookup_key & EVENT_KIND {
            WAIT => "wait",
            PHASE => "phase",
            SIGNAL => "signal",
            DISPATCH => "dispatch",
            _ if lookup_key & UNWRAPPED != 0 => "unwrapped",
            _ => "payload",
        };
        writeln!(
            output,
            "{begin}\t{finish}\t{thread_id}\t{category}\t{:#x}\t{subject:#x}\t{:#x}",
            lookup_key & !KEY_FLAGS,
            marker as u32
        )?;
    }
    Ok(())
}

impl Report {
    fn dump(&self, frame_count: u64, exit: bool) {
        let elapsed_s = self.start.elapsed().as_secs_f64();
        let elapsed_ticks = tsc().saturating_sub(self.tsc);
        let us_per_tick = elapsed_s * 1_000_000.0 / elapsed_ticks.max(1) as f64;
        let frames = frame_count.max(1) as f64;
        let main_thread_id = MAIN_TID.load(Relaxed);
        let mut table_rows: HashMap<u32, (Totals, Totals)> = HashMap::new();
        let mut busy_rows = 0usize;
        for shard in &TABLES {
            let thread_id = shard.tid.load(Acquire);
            if thread_id == 0 {
                continue;
            }
            for record in &shard.entries {
                match record.read() {
                    Ok(Some((lookup_key, totals))) => {
                        let (everything, main) =
                            table_rows.entry(lookup_key & !UNWRAPPED).or_default();
                        everything.merge(totals);
                        if thread_id == main_thread_id {
                            main.merge(totals);
                        }
                    }
                    Ok(None) => {}
                    Err(()) => busy_rows += 1,
                }
            }
        }
        tracing::info!(
            frames = frame_count,
            exit,
            dropped = DROPPED.load(Relaxed),
            busy_rows,
            "T_update cumulative elapsed TSC profile"
        );
        let mut tasks = Vec::new();
        for (key, (all, main)) in table_rows {
            if key & EVENT_KIND == 0 {
                tasks.push((key, all, main));
            } else {
                let rva = key & !EVENT_KIND;
                tracing::info!(
                    rva = format_args!("{rva:#x}"),
                    calls_per_frame = all.calls as f64 / frames,
                    worker_ms_per_frame = all.ticks.saturating_sub(main.ticks) as f64 * us_per_tick
                        / (1_000.0 * frames),
                    main_thread_ms_per_frame = main.ticks as f64 * us_per_tick / (1_000.0 * frames),
                    max_us = all.max as f64 * us_per_tick,
                    kind = key & EVENT_KIND,
                    "T_update scheduler or phase"
                );
            }
        }
        tasks.sort_unstable_by_key(|(lookup_key, everything, _)| {
            (Reverse(everything.ticks), *lookup_key)
        });
        for (rva, all, main) in tasks.into_iter().take(50) {
            tracing::info!(
                rva = format_args!("{rva:#x}"),
                core_ms_per_frame = all.ticks as f64 * us_per_tick / (1_000.0 * frames),
                main_thread_ms_per_frame = main.ticks as f64 * us_per_tick / (1_000.0 * frames),
                calls_per_frame = all.calls as f64 / frames,
                max_us = all.max as f64 * us_per_tick,
                "T_update payload"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_push_failures_preserve_dispatch_and_other_observers() {
        let core = core_sites();
        assert_eq!(core.last().unwrap().rva, 0x221c297);
        let pushes = push_sites();
        for (index, bad) in pushes.iter().enumerate() {
            assert!(!core.iter().any(|this_core| this_core.rva == bad.rva));
            let relative = i32::from_le_bytes(bad.old[1..].try_into().unwrap());
            assert_eq!(
                bad.rva as i64 + 5 + i64::from(relative),
                i64::from(PUSH_JOB)
            );
            for failure in 0..3 {
                let mut installed = vec![];
                let bit_mask = install_optional(
                    |s| failure != 0 || s.rva != bad.rva,
                    |s| {
                        if s.rva == bad.rva {
                            return Err(match failure {
                                1 => velo_loader::DetourError::Reach(s.rva),
                                2 => velo_loader::DetourError::NoRoom(s.rva),
                                _ => panic!("failed preflight reached installer"),
                            });
                        }
                        installed.push(s.rva);
                        Ok(())
                    },
                );
                assert_eq!(bit_mask, 0b11111 ^ (1 << index));
                assert_eq!(
                    installed,
                    pushes
                        .iter()
                        .filter(|pushe| pushe.rva != bad.rva)
                        .map(|pushe| pushe.rva)
                        .collect::<Vec<_>>()
                );
            }
        }
        assert_eq!(install_optional(|_| true, |_| Ok(())), 0b11111);
    }

    #[test]
    fn recording_handles_hash_collisions_and_keeps_maximum() {
        let shard = Box::new(Shard::new());
        // Consecutive low buckets collide when only these high bits differ.
        let first = 0x1234;
        let second = (1..u32::MAX)
            .find(|&lookup_key| {
                lookup_key != first
                    && (lookup_key.wrapping_mul(0x9e37_79b9) >> 20)
                        == (first.wrapping_mul(0x9e37_79b9) >> 20)
            })
            .unwrap();
        shard.record(first, 10);
        shard.record(second, 24);
        shard.record(first, 11);
        let table_rows: HashMap<_, _> = shard
            .entries
            .iter()
            .filter_map(|entry| entry.read().unwrap())
            .collect();
        assert_eq!(
            (
                table_rows[&first].ticks,
                table_rows[&first].calls,
                table_rows[&first].max
            ),
            (21, 2, 11)
        );
        assert_eq!(
            (
                table_rows[&second].ticks,
                table_rows[&second].calls,
                table_rows[&second].max
            ),
            (24, 1, 24)
        );
    }

    #[test]
    fn ring_wrap_retains_complete_records() {
        let shard = Box::new(Shard::new());
        shard.claim(RING_DEFAULT, 0);
        for this_index in 1..=RING_DEFAULT + 3 {
            shard.event(
                this_index as u64,
                this_index as u64 + 1,
                this_index,
                WAIT | 0x5098988,
                this_index as u32,
            );
        }
        let ring = shard.ring.get().unwrap();
        let mut events: Vec<_> = ring.iter().filter_map(Event::read).collect();
        events.sort_unstable();
        assert_eq!(events.len(), RING_DEFAULT);
        for (index, (begin, finish, subject, marker)) in events.into_iter().enumerate() {
            assert_eq!(begin, index as u64 + 4);
            assert_eq!(finish, begin + 1);
            assert_eq!(subject, begin);
            assert_eq!(marker, (u64::from(WAIT | 0x5098988) << 32) | begin);
        }
    }

    fn image(code: &[u8]) -> Image {
        Image {
            base: code.as_ptr() as usize,
            size: code.len(),
        }
    }

    fn jmp(code: &mut [u8], location: usize, destination: usize) {
        let relative = destination as i64 - (location as i64 + 5);
        code[location] = 0xe9;
        code[location + 1..location + 5]
            .copy_from_slice(&i32::try_from(relative).unwrap().to_le_bytes());
    }

    #[test]
    fn follow_jmp_resolves_one_rel32_hop_inside_the_image() {
        let mut code = vec![0xccu8; 64];
        jmp(&mut code, 16, 40);
        jmp(&mut code, 48, 4);
        code[8] = 0x89;
        let picture = image(&code);
        let base = picture.base;
        assert_eq!(picture.follow_jmp(base + 16), base + 40);
        assert_eq!(picture.follow_jmp(base + 48), base + 4);
        assert_eq!(picture.follow_jmp(base + 8), base + 8);
        assert_eq!(picture.follow_jmp(base + 40), base + 40);
    }

    #[test]
    fn follow_jmp_never_reads_past_the_image() {
        let mut code = vec![0xccu8; 40];
        jmp(&mut code, 30, 3);
        let exact = image(&code[..35]);
        let base = exact.base;
        assert_eq!(exact.follow_jmp(base + 30), base + 3);
        let short = image(&code[..34]);
        assert_eq!(short.follow_jmp(base + 30), base + 30);
        assert_eq!(short.follow_jmp(base + 34), base + 34);
        assert_eq!(short.follow_jmp(base), base);
        assert_eq!(short.follow_jmp(0), 0);
        assert_eq!(short.follow_jmp(usize::MAX), usize::MAX);
    }

    #[test]
    fn image_rvas_stay_below_the_key_flag_bits() {
        let picture = Image {
            base: 0x1000,
            size: usize::MAX,
        };
        assert_eq!(picture.rva(0x1000 + TRAMPOLINE as usize), TRAMPOLINE);
        assert_eq!(picture.rva(0x1000 + UNWRAPPED as usize - 1), UNWRAPPED - 1);
        assert_eq!(picture.rva(0x1000 + UNWRAPPED as usize), 0);
        assert_eq!(picture.rva(0x1000 + DISPATCH as usize), 0);
        assert_eq!(picture.rva(0xfff), 0);
    }

    #[test]
    fn trampoline_reads_unaligned_closures_and_jobs() {
        let mut code = vec![0xccu8; 64];
        jmp(&mut code, 16, 40);
        let picture = image(&code);
        let mut context = [0u8; 24];
        context[1..9].copy_from_slice(&0x7000_1230usize.to_le_bytes());
        context[9..17].copy_from_slice(&(picture.base + 16).to_le_bytes());
        let mut task = [0u8; 0x30];
        task[0x21..0x25].copy_from_slice(&0xab12_3456u32.to_le_bytes());
        let closure = context.as_ptr() as usize + 1;
        let node = task.as_ptr() as usize + 1;
        assert_eq!(
            unwrap_trampoline(picture, closure, node),
            (UNWRAPPED | 40, 0x7000_1230, 0xab12_3456)
        );
    }

    #[test]
    fn anim_task_reads_unaligned_jobs() {
        let mut task = [0u8; 0x60];
        task[0x21..0x29].copy_from_slice(&0x9abcusize.to_le_bytes());
        task[0x31] = 1;
        task[0x51..0x59].copy_from_slice(&0x4000usize.to_le_bytes());
        let address = task.as_ptr() as usize + 1;
        assert_eq!(
            anim_subject(ANIM_TASK, address, 0x0306),
            (0x9abc, 0x0306 | EVALUATES | RESUMED)
        );
        assert_eq!(
            anim_subject(ANIM_POST_JOB, address, 0x0306),
            (0x9abc, 0x0306)
        );
    }

    #[test]
    fn trampoline_unwraps_member_closures_to_the_resolved_inner_target() {
        let mut code = vec![0xccu8; 64];
        jmp(&mut code, 16, 40);
        let picture = image(&code);
        let context = [0x7000_1230usize, picture.base + 16, 0, 0];
        let mut task = [0u32; 16];
        task[8] = 0xab12_3456;
        let (lookup_key, subject, detail) =
            unwrap_trampoline(picture, context.as_ptr() as usize, task.as_ptr() as usize);
        assert_eq!(
            (lookup_key, subject, detail),
            (UNWRAPPED | 40, 0x7000_1230, 0xab12_3456)
        );
    }

    #[test]
    fn trampoline_unwraps_free_functions_to_the_closure_and_keeps_preamble_thunks() {
        let mut code = vec![0xccu8; 64];
        code[24] = 0x89;
        let picture = image(&code);
        let context = [0usize, picture.base + 24, 0, 0];
        let mut task = [0u32; 16];
        task[8] = 7;
        let closure = context.as_ptr() as usize;
        let (lookup_key, subject, detail) =
            unwrap_trampoline(picture, closure, task.as_ptr() as usize);
        assert_eq!((lookup_key, subject, detail), (UNWRAPPED | 24, closure, 7));
    }

    #[test]
    fn trampoline_keeps_its_own_key_when_the_inner_target_leaves_the_image() {
        let mut code = vec![0xccu8; 64];
        jmp(&mut code, 16, 0);
        let picture = image(&code);
        let mut task = [0u32; 16];
        task[8] = u32::MAX;
        for nested in [picture.base + 16, picture.base + 64, 0] {
            let context = [0x55usize, nested, 0, 0];
            let (lookup_key, subject, detail) =
                unwrap_trampoline(picture, context.as_ptr() as usize, task.as_ptr() as usize);
            assert_eq!((lookup_key, subject, detail), (TRAMPOLINE, 0x55, u32::MAX));
        }
        let node = task.as_ptr() as usize;
        assert_eq!(unwrap_trampoline(picture, 0, node), (TRAMPOLINE, node, 0));
        assert_eq!(unwrap_trampoline(picture, 8, 0), (TRAMPOLINE, 0, 0));
    }

    fn anim_job(object: usize, evaluate: u8, flag_31: u8, cursor: usize) -> [usize; 12] {
        let mut task = [0usize; 12];
        task[4] = object;
        task[6] = usize::from(evaluate) | (usize::from(flag_31) << 8) | (0xdead << 16);
        task[10] = cursor;
        task
    }

    #[test]
    fn anim_task_is_keyed_by_entity_with_path_flags() {
        let detail = 0x0306;
        for (evaluate, flag_31, cursor, flag_bits) in [
            (0, 0, 0, 0),
            (1, 0, 0, EVALUATES),
            (0, 1, 0, 0),
            (0, 0, 0x4000, RESUMED),
            (2, 1, 1, EVALUATES | RESUMED),
        ] {
            let task = anim_job(0x1234_5678, evaluate, flag_31, cursor);
            assert_eq!(
                anim_subject(ANIM_TASK, task.as_ptr() as usize, detail),
                (0x1234_5678, detail | flag_bits)
            );
        }
    }

    #[test]
    fn anim_sibling_jobs_take_the_entity_without_reading_flags() {
        let task = anim_job(0x9abc, 1, 1, 1);
        let address = task.as_ptr() as usize;
        for image_offset in [ANIM_PRE_JOB, ANIM_POST_JOB, ANIM_SPAWN_JOB] {
            assert_eq!(
                anim_subject(image_offset, address, 0x0102),
                (0x9abc, 0x0102)
            );
        }
        for image_offset in [0, 0x048b_4671, 0x0257_0310] {
            assert_eq!(
                anim_subject(image_offset, address, 0x0102),
                (address, 0x0102)
            );
        }
    }

    fn push_image() -> Image {
        Image {
            base: 0x1_4000_0000,
            size: 0x0800_0000,
        }
    }

    fn push_job_bytes(target: usize, cursor: usize) -> Vec<u8> {
        let mut task = vec![0u8; 0x60];
        task[1..9].copy_from_slice(&target.to_le_bytes());
        task[1 + 0xb] = 2;
        task[1 + 0xc] = 5;
        task[1 + 0xd] = 16;
        task[0x21..0x29].copy_from_slice(&0x9abc_def0usize.to_le_bytes());
        task[0x51..0x59].copy_from_slice(&cursor.to_le_bytes());
        task
    }

    #[test]
    fn wake_event_packs_every_field_and_saturates() {
        assert_eq!(
            wake_event(0, 3, 2, 5, 0x30, true, 1),
            (
                (0x30 << 32) | (3 << 16) | (2 << 8) | 1,
                (1 << 31) | (5 << 23) | 0x30
            )
        );
        assert_eq!(
            wake_event(0x1ff, 999, 300, 400, u32::MAX, false, 300),
            (
                (0xffff_ffff << 32) | (0xff << 24) | (0xff << 16) | (0xff << 8) | 0xff,
                (0xff << 23) | 0x007f_ffff
            )
        );
        assert_eq!(wake_event(1, -4, 0, 0, 0, false, 0), (1 << 24, 0));
    }

    #[test]
    fn push_events_pack_only_anim_task_jobs_from_unaligned_reads() {
        let picture = push_image();
        let anim = picture.base + ANIM_TASK as usize;
        let task = push_job_bytes(anim, 0x4000);
        let address = task.as_ptr() as usize + 1;
        assert_eq!(
            anim_push(picture, address),
            Some((0x9abc_def0, (1 << 24) | (16 << 16) | (2 << 8) | 5))
        );
        let task = push_job_bytes(anim, 0);
        assert_eq!(
            anim_push(picture, task.as_ptr() as usize + 1),
            Some((0x9abc_def0, (16 << 16) | (2 << 8) | 5))
        );
        for target in [
            picture.base + ANIM_PRE_JOB as usize,
            picture.base + ANIM_TASK as usize + 1,
            anim + picture.size,
            0,
        ] {
            let task = push_job_bytes(target, 0x4000);
            assert_eq!(anim_push(picture, task.as_ptr() as usize + 1), None);
        }
        assert_eq!(anim_push(picture, 0), None);
    }

    #[test]
    fn instant_events_survive_the_minimum_duration_filter() {
        let shard = Box::new(Shard::new());
        shard.claim(RING_MIN, u64::MAX);
        instant_on(Some(&*shard), SIGNAL | PUSH_JOB, 0x9abc, 0x0102_0304);
        let events: Vec<_> = shard
            .ring
            .get()
            .unwrap()
            .iter()
            .filter_map(Event::read)
            .collect();
        assert_eq!(events.len(), 1);
        let (begin, finish, subject, marker) = events[0];
        assert_eq!(begin, finish);
        assert_eq!(subject, 0x9abc);
        assert_eq!(marker, (u64::from(SIGNAL | PUSH_JOB) << 32) | 0x0102_0304);
        assert_eq!(shard.filtered.load(Relaxed), 0);
        assert_eq!(totals(&shard, SIGNAL | PUSH_JOB), (0, 1));
        let discarded = DROPPED.load(Relaxed);
        instant_on(None, SIGNAL | PUSH_JOB, 0x9abc, 0);
        assert!(DROPPED.load(Relaxed) > discarded);
    }

    #[test]
    fn wake_and_push_notes_record_instant_events_on_the_calling_thread() {
        RING.store(RING_MIN, Relaxed);
        let picture = push_image();
        let events = std::thread::spawn(move || {
            let anim = push_job_bytes(picture.base + ANIM_TASK as usize, 0);
            let another = push_job_bytes(picture.base + ANIM_POST_JOB as usize, 0);
            note_wake(0, 3, 2, 5, 0x30, true, 1);
            note_push(picture, another.as_ptr() as usize + 1);
            note_push(picture, anim.as_ptr() as usize + 1);
            let index = SHARD.with(Cell::get).unwrap();
            let mut events: Vec<_> = TABLES[index]
                .ring
                .get()
                .unwrap()
                .iter()
                .filter_map(Event::read)
                .collect();
            events.sort_unstable();
            events
        })
        .join()
        .unwrap();
        let visited: Vec<_> = events
            .iter()
            .map(|&(begin, finish, subject, marker)| (finish - begin, subject, marker))
            .collect();
        assert_eq!(
            visited,
            [
                (
                    0,
                    (0x30 << 32) | (3 << 16) | (2 << 8) | 1,
                    (u64::from(SIGNAL | WAKE_WORKERS) << 32) | (1 << 31) | (5 << 23) | 0x30
                ),
                (
                    0,
                    0x9abc_def0,
                    (u64::from(SIGNAL | PUSH_JOB) << 32) | (16 << 16) | (2 << 8) | 5
                ),
            ]
        );
        assert!(!active());
    }

    #[test]
    fn ring_length_is_a_clamped_power_of_two() {
        let maximum = usize::MAX.to_string();
        for (value, expected) in [
            (None, 8192),
            (Some(""), 8192),
            (Some("eight"), 8192),
            (Some("-4096"), 8192),
            (Some("0"), 1024),
            (Some("1000"), 1024),
            (Some("1024"), 1024),
            (Some("1025"), 2048),
            (Some(" 3000 "), 4096),
            (Some("262144"), 262_144),
            (Some("524288"), 524_288),
            (Some("524289"), 524_288),
            (Some(maximum.as_str()), 524_288),
        ] {
            assert_eq!(ring_len(value), expected, "{value:?}");
        }
    }

    #[test]
    fn minimum_duration_parses_and_converts_to_ticks() {
        assert_eq!(min_us(None), 0);
        assert_eq!(min_us(Some("")), 0);
        assert_eq!(min_us(Some("x")), 0);
        assert_eq!(min_us(Some(" 2 ")), 2);
        assert_eq!(us_to_ticks(2, 4_700_000, Duration::from_millis(1)), 9_400);
        assert_eq!(us_to_ticks(0, 4_700_000, Duration::from_millis(1)), 0);
        assert_eq!(
            us_to_ticks(u64::MAX, u64::MAX, Duration::from_nanos(1)),
            u64::MAX
        );
        assert_eq!(us_to_ticks(1, 1_000, Duration::ZERO), 1_000_000);
        assert_eq!(calibrated_ticks(0), 0);
    }

    fn keys(shard: &Shard) -> Vec<u32> {
        let mut events: Vec<_> = shard
            .ring
            .get()
            .unwrap()
            .iter()
            .filter_map(Event::read)
            .collect();
        events.sort_unstable();
        events
            .into_iter()
            .map(|(_, _, _, marker)| (marker >> 32) as u32)
            .collect()
    }

    fn totals(shard: &Shard, lookup_key: u32) -> (u64, u64) {
        shard
            .entries
            .iter()
            .filter_map(|record| record.read().unwrap())
            .find(|(located, _)| *located == lookup_key)
            .map(|(_, totals)| (totals.ticks, totals.calls))
            .unwrap()
    }

    #[test]
    fn minimum_duration_filters_short_payload_and_dispatch_ring_writes_only() {
        let shard = Box::new(Shard::new());
        shard.claim(RING_MIN, 100);
        let short = [
            0x1234,
            DISPATCH | 0x0257_0310,
            WAIT | 0x0221_c3bd,
            PHASE | 0x0081_2620,
            SIGNAL | 0x04e5_3aac,
        ];
        for (index, lookup_key) in short.into_iter().enumerate() {
            let begin = 1_000 * (index as u64 + 1);
            shard.trace(begin, begin + 99, 0, lookup_key, 0, 99);
        }
        shard.trace(9_000, 9_100, 0, 0x1234, 0, 100);
        assert_eq!(
            keys(&shard),
            [
                WAIT | 0x0221_c3bd,
                PHASE | 0x0081_2620,
                SIGNAL | 0x04e5_3aac,
                0x1234
            ]
        );
        assert_eq!(shard.filtered.load(Relaxed), 2);
        assert_eq!(totals(&shard, 0x1234), (199, 2));
        assert_eq!(totals(&shard, DISPATCH | 0x0257_0310), (99, 1));
    }

    #[test]
    fn zero_minimum_duration_keeps_every_event() {
        let shard = Box::new(Shard::new());
        shard.claim(RING_MIN, 0);
        shard.trace(5, 5, 0, 0x1234, 0, 0);
        shard.trace(6, 7, 0, DISPATCH, 0, 1);
        assert_eq!(keys(&shard), [0x1234, DISPATCH]);
        assert_eq!(shard.filtered.load(Relaxed), 0);
    }

    #[test]
    fn unwrapped_and_direct_calls_share_one_totals_slot() {
        let shard = Box::new(Shard::new());
        shard.claim(RING_MIN, 0);
        shard.trace(1, 6, 0, 0x40, 0, 5);
        shard.trace(7, 14, 0, UNWRAPPED | 0x40, 0, 7);
        assert_eq!(keys(&shard), [0x40, UNWRAPPED | 0x40]);
        let occupied: Vec<_> = shard
            .entries
            .iter()
            .filter_map(|record| record.read().unwrap())
            .collect();
        assert_eq!(occupied.len(), 1);
        assert_eq!(totals(&shard, 0x40), (12, 2));
    }

    #[test]
    fn unclaimed_shards_allocate_no_ring_and_ignore_events() {
        let shard = Box::new(Shard::new());
        shard.claim(0, 0);
        shard.trace(1, 2, 3, 0x1234, 0, 1);
        assert!(shard.ring.get().is_none());
        assert_eq!(shard.written.load(Relaxed), 0);
        assert_eq!(totals(&shard, 0x1234), (1, 1));
    }

    fn rows(contents: &str) -> Vec<Vec<&str>> {
        contents
            .lines()
            .skip(2)
            .map(|text_line| text_line.split('\t').collect())
            .collect()
    }

    #[test]
    fn ring_dump_reads_only_published_shards_and_reports_wraps() {
        let wrapped = Box::new(Shard::new());
        wrapped.claim(RING_MIN, 10);
        wrapped.tid.store(7, Release);
        for this_index in 1..=RING_MIN as u64 + 5 {
            wrapped.trace(
                this_index * 100,
                this_index * 100 + 50,
                this_index as usize,
                0x1234,
                0,
                50,
            );
        }
        for this_index in 1..=3u64 {
            wrapped.trace(this_index, this_index + 1, 0, 0x1234, 0, 1);
        }
        let ringless = Box::new(Shard::new());
        ringless.claim(0, 0);
        ringless.tid.store(8, Release);
        ringless.trace(1, 2, 0, 0x1234, 0, 1);
        let unpublished = Box::new(Shard::new());
        unpublished.claim(RING_MIN, 0);
        unpublished.trace(1, 2, 0, 0x1234, 0, 1);
        let larger = Box::new(Shard::new());
        larger.claim(2 * RING_MIN, 0);
        larger.tid.store(9, Release);
        larger.trace(1, 2, 0xff, WAIT | 0x5098988, 3, 1);
        larger.trace(3, 4, 0x77, UNWRAPPED | 0x3d96500, 0xab12_3456, 1);
        larger.trace(5, 6, 0x78, TRAMPOLINE, 0x10, 1);

        let mut output = Vec::new();
        write_ring(
            [&*wrapped, &*ringless, &*unpublished, &*larger],
            1,
            4,
            &mut output,
        )
        .unwrap();
        let contents = String::from_utf8(output).unwrap();
        assert_eq!(
            contents.lines().next().unwrap(),
            "# main_tid=1 overwritten=5 dropped=4 ring_len=2048 filtered=3 core=0/22 push_mask=0x0"
        );
        assert_eq!(
            contents.lines().nth(1).unwrap(),
            "start_tsc\tend_tsc\ttid\tkind\trva\tsubject\tdetail"
        );
        let table_rows = rows(&contents);
        assert_eq!(table_rows.len(), RING_MIN + 3);
        assert_eq!(
            table_rows[0],
            ["1", "2", "9", "wait", "0x5098988", "0xff", "0x3"]
        );
        assert_eq!(
            table_rows[1],
            [
                "3",
                "4",
                "9",
                "unwrapped",
                "0x3d96500",
                "0x77",
                "0xab123456"
            ]
        );
        assert_eq!(
            table_rows[2],
            ["5", "6", "9", "payload", "0x5129810", "0x78", "0x10"]
        );
        for (index, table_row) in table_rows[3..].iter().enumerate() {
            let n = index as u64 + 6;
            let expected = [
                (n * 100).to_string(),
                (n * 100 + 50).to_string(),
                "7".into(),
                "payload".into(),
                "0x1234".into(),
                format!("{n:#x}"),
                "0x0".into(),
            ];
            assert_eq!(table_row.as_slice(), expected.as_slice());
        }
    }

    struct Stop<'a>(&'a AtomicBool);

    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Release);
        }
    }

    #[test]
    fn ring_dump_never_sees_torn_events_while_the_writer_wraps() {
        let shard = Box::new(Shard::new());
        let prepared = std::sync::Barrier::new(2);
        let stop = AtomicBool::new(false);
        let mut scans = 0usize;
        let mut overlapped = 0usize;
        let mut visited = 0usize;
        let (first, latest) = std::thread::scope(|scope| {
            scope.spawn(|| {
                shard.claim(RING_MIN, 0);
                shard.tid.store(3, Release);
                prepared.wait();
                let mut n = 0u64;
                while !stop.load(Acquire) {
                    n += 1;
                    shard.trace(n, 2 * n, n as usize, 0x1234, n as u32, n);
                }
            });
            let stopping = Stop(&stop);
            prepared.wait();
            let first = shard.written.load(Relaxed);
            while scans < 16 || overlapped < 4 || shard.written.load(Relaxed) < first + 4 * RING_MIN
            {
                let mut output = Vec::new();
                let earlier = shard.written.load(Relaxed);
                write_ring([&*shard], 0, 0, &mut output).unwrap();
                if shard.written.load(Relaxed) > earlier {
                    overlapped += 1;
                }
                let contents = String::from_utf8(output).unwrap();
                let table_rows = rows(&contents);
                assert!(table_rows.len() <= RING_MIN);
                for table_row in table_rows {
                    let begin: u64 = table_row[0].parse().unwrap();
                    assert_eq!(table_row[1], (2 * begin).to_string());
                    assert_eq!(table_row[5], format!("{begin:#x}"));
                    assert_eq!(table_row[6], format!("{begin:#x}"));
                    visited += 1;
                }
                scans += 1;
            }
            let latest = shard.written.load(Relaxed);
            drop(stopping);
            (first, latest)
        });
        assert!(scans >= 16);
        assert!(overlapped >= 4);
        assert!(latest - first >= 4 * RING_MIN);
        assert!(visited > 0);
    }

    #[test]
    fn timed_claims_its_shard_before_starting_the_outer_timer() {
        RING.store(RING_MIN, Relaxed);
        let (index, outer, nested) = std::thread::spawn(|| {
            let mut probe = None;
            timed(0x0100, 0x11, 0, || {
                let index = SHARD
                    .with(Cell::get)
                    .expect("shard claimed before the timer");
                let shard = &TABLES[index];
                let ring = shard
                    .ring
                    .get()
                    .expect("ring allocated before the timer")
                    .as_ptr();
                let stored = shard.written.load(Relaxed);
                timed(UNWRAPPED | 0x0200, 0x22, 7, || {
                    assert_eq!(ACTIVE_PAYLOAD.with(Cell::get), 0x0200);
                });
                assert_eq!(ACTIVE_PAYLOAD.with(Cell::get), 0x0100);
                assert_eq!(shard.ring.get().unwrap().as_ptr(), ring);
                assert_eq!(shard.written.load(Relaxed), stored + 1);
                probe = Some(index);
            });
            let index = probe.unwrap();
            let mut events: Vec<_> = TABLES[index]
                .ring
                .get()
                .unwrap()
                .iter()
                .filter_map(Event::read)
                .collect();
            events.sort_unstable();
            assert_eq!(events.len(), 2);
            (index, events[0], events[1])
        })
        .join()
        .unwrap();
        let shard = &TABLES[index];
        let (outer_start, outer_end, outer_subject, outer_tag) = outer;
        let (inner_start, inner_end, inner_subject, inner_tag) = nested;
        assert!(outer_start <= inner_start && inner_end <= outer_end);
        assert_eq!((outer_subject, outer_tag), (0x11, 0x0100u64 << 32));
        assert_eq!(
            (inner_subject, inner_tag),
            (0x22, (u64::from(UNWRAPPED | 0x0200) << 32) | 7)
        );
        let inner_ticks = inner_end - inner_start;
        assert_eq!(totals(shard, 0x0200), (inner_ticks, 1));
        assert_eq!(
            totals(shard, 0x0100),
            (outer_end - outer_start - inner_ticks, 1)
        );
    }
}
