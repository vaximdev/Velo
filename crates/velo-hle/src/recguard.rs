//! `VELO_RECSET_GUARD=1|report|0` (default `1` on verified retail builds): a
//! guard on the title's own 16-bit record-set overflow.
//!
//! **The bug [exe].** A record set (container of 0x30 bytes: +8 base, +0x18
//! type mask, +0x20 id mask, +0x24 count, +0x26 used, +0x28 cap, +0x2a flags,
//! u16 each) grows in reserve/grow `0x144da2e30`: the new capacity is computed
//! in 32 bits but stored with `mov [r14+0x28],di` (`0x144da2eb0`), so a set
//! whose live records pass `0xffe0` bytes gets cap `0x00e0` and the next pushes
//! write ~64 KiB below its buffer. Type-0x1a records (48 bytes, pushed only by
//! `0x144e4e010`) are never dropped by compaction dedup, so long sessions hit
//! `0xfff0` at 1,365 records and corrupt memory.
//!
//! **The guard** verifies every instruction byte relied on against the mapped
//! image before placing an entry hook at `0x144e4e010`. When a push would take
//! live bytes past `0xff00`, the oldest live records are killed down to `0x8000`
//! via the title's own kill (`0x144e4e790`) and compacted (`0x145296600`).

use std::cell::Cell;
use std::env;
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::slice;
use std::sync::Mutex;
use std::sync::atomic::{
    AtomicBool, AtomicU16, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Relaxed},
};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};
use velo_gpu::frame;

use velo_loader::callhook::{self, Regs};

const PREFERRED: u64 = 0x1_4000_0000;
const PUSHER: usize = 0x04e4_e010;
const PUSHER_PROLOGUE: [u8; 9] = [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28];
const KILL: usize = 0x04e4_e790;
const COMPACT: usize = 0x0529_6600;
const WRAP_RET: usize = 0x04e4_df4e;

const CHECKS: &[(usize, &[u8], &str)] = &[
    (
        PUSHER,
        &[
            0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x4d, 0x89, 0xce, 0x4c, 0x89,
            0xc3, 0x41, 0xb0, 0x1a, 0x41, 0xb1, 0x20, 0x48, 0x89, 0xce, 0xe8, 0x63, 0x4d, 0xf5,
            0xff,
        ],
        "type-0x1a pusher 0x144e4e010",
    ),
    (
        KILL,
        &[
            0x56, 0x48, 0x83, 0xec, 0x20, 0x0f, 0xb7, 0x41, 0x0c, 0xa9, 0x00, 0x10, 0x00, 0x00,
            0x75, 0x1a, 0x25, 0xff, 0xef, 0x00, 0x00, 0xc7, 0x41, 0x08, 0x00, 0x00, 0x00, 0x00,
            0xc6, 0x41, 0x0f, 0x00, 0x66, 0x89, 0x41, 0x0c,
        ],
        "record kill 0x144e4e790",
    ),
    (
        0x04e4_e7ba,
        &[0x48, 0x89, 0xce, 0xe8, 0xde, 0x34, 0xf8, 0xff],
        "record kill's release call",
    ),
    (
        COMPACT,
        &[
            0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83,
            0xec, 0x18,
        ],
        "compact 0x145296600",
    ),
    (
        0x04da_2eac,
        &[0x49, 0x89, 0x5e, 0x08, 0x66, 0x41, 0x89, 0x7e, 0x28],
        "grow's 16-bit cap store 0x144da2eb0",
    ),
    (
        0x04e4_e59e,
        &[0x80, 0xfb, 0x1a, 0x74, 0xb8],
        "dedup's type-0x1a exemption 0x144e4e59e",
    ),
    (
        0x04e4_df49,
        &[0xe8, 0xc2, 0x00, 0x00, 0x00],
        "the pusher's call site 0x144e4df49",
    ),
];

const NEAR: u32 = 0xff00;
const KEEP: u32 = 0x8000;
const TRACK_FROM: u16 = 256;
const SLOTS: usize = 256;
const TOLD_MOST: u64 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Report,
    Act,
}

/// Default `Act` when unset; `0`/`off`/`false`/`no` disables; `report` observes only.
pub(crate) fn parse(contents: Option<&str>) -> Option<Mode> {
    match contents
        .map(|this_text| this_text.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("" | "1" | "on" | "true") => Some(Mode::Act),
        Some("report") => Some(Mode::Report),
        Some("0" | "off" | "false" | "no") => None,
        _ => Some(Mode::Act),
    }
}

fn guard_run<T: Default>(where_at: &'static str, callback: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(callback)) {
        Ok(v) => v,
        Err(_) => {
            static LOGGED: AtomicU64 = AtomicU64::new(0);
            if LOGGED.fetch_add(1, Relaxed) < 8 {
                tracing::error!("recset guard: caught panic in {where_at}");
            }
            T::default()
        }
    }
}

static PLACED: AtomicBool = AtomicBool::new(false);
static ACT: AtomicBool = AtomicBool::new(false);
static BASE: AtomicU64 = AtomicU64::new(0);
static SIZE: AtomicU64 = AtomicU64::new(0);
static TSC_PER_US: AtomicU64 = AtomicU64::new(3000);
static T0: Mutex<Option<Instant>> = Mutex::new(None);

static PUSHES: AtomicU64 = AtomicU64::new(0);
static TICKS: AtomicU64 = AtomicU64::new(0);
static NEAR_SEEN: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static WOULD: AtomicU64 = AtomicU64::new(0);
static BROKEN: AtomicU64 = AtomicU64::new(0);
static AFTER_BAD: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static FULL_TABLE: AtomicU64 = AtomicU64::new(0);
static MAX_USED: AtomicU32 = AtomicU32::new(0);
static MAX_COUNT: AtomicU32 = AtomicU32::new(0);
static FIRST_NEAR_FRAME: AtomicU64 = AtomicU64::new(0);
static FIRST_NEAR_MS: AtomicU64 = AtomicU64::new(0);

fn frames_begun() -> u64 {
    frame::current()
}

#[inline]
fn tsc() -> u64 {
    // SAFETY: rdtsc has no safety preconditions on x86_64.
    unsafe { core::arch::x86_64::_rdtsc() }
}

fn secs() -> f64 {
    T0.lock()
        .ok()
        .and_then(|value| *value)
        .map_or(0.0, |value| value.elapsed().as_secs_f64())
}

fn ex(number: u64) -> String {
    let (base, size) = (BASE.load(Relaxed), SIZE.load(Relaxed));
    if number >= base && number < base + size {
        format!("{:#x}", number - base + PREFERRED)
    } else {
        format!("{number:#x}")
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Head {
    pub base: u64,
    pub count: u16,
    pub used: u16,
    pub cap: u16,
    pub flags: u16,
}

pub(crate) fn head_from(raw_bytes: &[u8; 0x30]) -> Head {
    Head {
        base: u64::from_le_bytes(raw_bytes[8..16].try_into().unwrap_or([0; 8])),
        count: u16::from_le_bytes([raw_bytes[0x24], raw_bytes[0x25]]),
        used: u16::from_le_bytes([raw_bytes[0x26], raw_bytes[0x27]]),
        cap: u16::from_le_bytes([raw_bytes[0x28], raw_bytes[0x29]]),
        flags: u16::from_le_bytes([raw_bytes[0x2a], raw_bytes[0x2b]]),
    }
}

/// # Safety
/// `c` is a set the title is pushing into on this thread (mapped).
unsafe fn head(number: u64) -> Head {
    // SAFETY: the caller's promise.
    head_from(&unsafe { ptr::read_volatile(number as *const [u8; 0x30]) })
}

fn head_text(head: &Head) -> String {
    format!(
        "count {} used {:#x} ({}) cap {:#x} flags {:#x} base {:#x}",
        head.count, head.used, head.used, head.cap, head.flags, head.base
    )
}

/// Walks the records of `h` from newest to oldest: `(address, size, type)`.
pub(crate) fn records(head: &Head, rd: impl Fn(u64) -> [u8; 16]) -> Option<Vec<(u64, u8, u8)>> {
    if head.cap == 0
        || head.used > head.cap
        || head.base < 1 << 16
        || head.base >= 1 << 47
        || u32::from(head.count) * 0x10 > u32::from(head.used)
    {
        return None;
    }
    let finish = head.base + u64::from(head.cap);
    let mut position = finish - u64::from(head.used);
    let mut with_capacity_result = Vec::with_capacity(usize::from(head.count));
    for _ in 0..head.count {
        if position + 0x10 > finish {
            return None;
        }
        let rd_result = rd(position);
        let (size, type_id) = (rd_result[0xe], rd_result[0xf]);
        if size < 0x10 || type_id > 0x24 || position + u64::from(size) > finish {
            return None;
        }
        with_capacity_result.push((position, size, type_id));
        position += u64::from(size);
    }
    (position == finish).then_some(with_capacity_result)
}

/// Returns the oldest live records to kill so live bytes drop to `<= keep`.
pub(crate) fn oldest_to_kill(recs: &[(u64, u8, u8)], keep: u32) -> (Vec<u64>, u32) {
    let mut alive: u32 = recs
        .iter()
        .filter(|record| record.2 != 0)
        .map(|record| u32::from(record.1))
        .sum();
    let mut kill = Vec::new();
    for &(location, size, type_id) in recs.iter().rev() {
        if alive <= keep {
            break;
        }
        if type_id != 0 {
            kill.push(location);
            alive -= u32::from(size);
        }
    }
    (kill, alive)
}

struct Slot {
    c: AtomicU64,
    last_count: AtomicU16,
    since_reset: AtomicU64,
}

static TABLE: [Slot; SLOTS] = [const {
    Slot {
        c: AtomicU64::new(0),
        last_count: AtomicU16::new(0),
        since_reset: AtomicU64::new(0),
    }
}; SLOTS];

fn slot(number: u64, claim: bool) -> Option<&'static Slot> {
    let h = ((number >> 3).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize;
    for index in 0..16 {
        let s = &TABLE[(h + index) % SLOTS];
        let load_result = s.c.load(Relaxed);
        if load_result == number {
            return Some(s);
        }
        if load_result == 0 && claim && s.c.compare_exchange(0, number, AcqRel, Relaxed).is_ok() {
            return Some(s);
        }
    }
    if claim {
        FULL_TABLE.fetch_add(1, Relaxed);
    }
    None
}

fn push_site(result: u64, result_slot: u64) -> u64 {
    let base = BASE.load(Relaxed);
    if result != base + WRAP_RET as u64 {
        return 0;
    }
    // SAFETY: this thread's stack, inside the caller's frame (checked return above).
    unsafe { ((result_slot + 0x40) as *const u64).read_unaligned() }
}

fn observe(number: u64, head: &Head) {
    MAX_USED.fetch_max(u32::from(head.used), Relaxed);
    MAX_COUNT.fetch_max(u32::from(head.count), Relaxed);
    let Some(s) = slot(number, head.count >= TRACK_FROM) else {
        return;
    };
    let latest = s.last_count.swap(head.count, Relaxed);
    if head.count < latest {
        s.since_reset.store(0, Relaxed);
        if latest >= TRACK_FROM {
            RESETS.fetch_add(1, Relaxed);
        }
    }
    s.since_reset.fetch_add(1, Relaxed);
}

thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

type TitleFn = unsafe extern "C" fn(u64);

struct Plan {
    kill: Vec<u64>,
    before: Head,
    frame: u64,
    ms: u64,
    site: u64,
}

unsafe extern "C" fn e_pusher(registers: *mut Regs) {
    if BUSY.try_with(Cell::get).unwrap_or(true) {
        return;
    }
    let t0 = tsc();
    // SAFETY: the thunk's registers.
    let (c, result, result_slot) = unsafe {
        (
            (*registers).rcx,
            (*registers).ret,
            (&raw const (*registers).ret) as u64,
        )
    };
    let chosen_plan = guard_run("type-0x1a pusher entry", || {
        PUSHES.fetch_add(1, Relaxed);
        if c == 0 || c & 7 != 0 || c >= 1 << 47 {
            return None;
        }
        // SAFETY: the set the title is pushing into on this thread.
        let head_result = unsafe { head(c) };
        observe(c, &head_result);
        if u32::from(head_result.used) + 0x30 > NEAR {
            let site = push_site(result, result_slot);
            // SAFETY: as above; this thread's own push.
            unsafe { near(c, &head_result, site) }
        } else {
            None
        }
    });
    if let Some(chosen_plan) = chosen_plan {
        let _ = BUSY.try_with(|b| b.set(true));
        let base = BASE.load(Relaxed) as usize;
        // SAFETY: the title's own functions (bytes checked at install), on the pushing thread.
        let (kill_fn, compact_fn): (TitleFn, TitleFn) =
            unsafe { (mem::transmute(base + KILL), mem::transmute(base + COMPACT)) };
        for &location in &chosen_plan.kill {
            // SAFETY: live record of this set verified by `records`.
            unsafe { kill_fn(location) };
        }
        // SAFETY: as above.
        unsafe { compact_fn(c) };
        let _ = BUSY.try_with(|b| b.set(false));
        guard_run("after compact", || {
            // SAFETY: as above.
            unsafe { acted(c, &chosen_plan) }
        });
    }
    TICKS.fetch_add(tsc().wrapping_sub(t0), Relaxed);
}

unsafe fn near(c: u64, h: &Head, site: u64) -> Option<Plan> {
    NEAR_SEEN.fetch_add(1, Relaxed);
    let frame = frames_begun();
    let ms = (secs() * 1e3) as u64;
    if FIRST_NEAR_FRAME
        .compare_exchange(0, frame.max(1), Relaxed, Relaxed)
        .is_ok()
    {
        FIRST_NEAR_MS.store(ms, Relaxed);
    }
    // SAFETY: reads inside [base, base + cap) verified by `records`.
    let Some(recs) = records(h, |location| unsafe {
        ptr::read_volatile(location as *const [u8; 16])
    }) else {
        if BROKEN.fetch_add(1, Relaxed) < TOLD_MOST {
            tracing::warn!(
                "recset guard: set {c:#x} near 16-bit limit with broken walk (nothing done): {} frame {frame}",
                head_text(h)
            );
        }
        return None;
    };
    let live: u32 = recs
        .iter()
        .filter(|record| record.2 != 0)
        .map(|record| u32::from(record.1))
        .sum();
    if live + 0x30 <= NEAR {
        return None;
    }
    let (kill, left) = oldest_to_kill(&recs, KEEP);
    if !ACT.load(Relaxed) {
        let n = WOULD.fetch_add(1, Relaxed) + 1;
        if n <= TOLD_MOST {
            tracing::warn!(
                "recset guard: WOULD REFUSE {n} (report): set {c:#x} frame {frame} ({:.1} s): {}; live {live:#x}; would drop {} records (live left {left:#x}); site {}",
                ms as f64 / 1e3,
                head_text(h),
                kill.len(),
                if site == 0 {
                    "unknown".into()
                } else {
                    ex(site)
                }
            );
        }
        return None;
    }
    Some(Plan {
        kill,
        before: *h,
        frame,
        ms,
        site,
    })
}

unsafe fn acted(c: u64, plan: &Plan) {
    // SAFETY: caller's promise.
    let after = unsafe { head(c) };
    // SAFETY: as above.
    let ok = records(&after, |location| unsafe {
        ptr::read_volatile(location as *const [u8; 16])
    })
    .is_some()
        && u32::from(after.used) + 0x30 <= NEAR;
    if !ok {
        AFTER_BAD.fetch_add(1, Relaxed);
    }
    let n = REFUSED.fetch_add(1, Relaxed) + 1;
    DROPPED.fetch_add(plan.kill.len() as u64, Relaxed);
    if n <= TOLD_MOST || !ok {
        tracing::warn!(
            "recset guard: prevented 16-bit overflow #{n}: set {c:#x} frame {} ({:.1} s): before {}; dropped {} records and compacted: after {}{}; site {}",
            plan.frame,
            plan.ms as f64 / 1e3,
            head_text(&plan.before),
            plan.kill.len(),
            head_text(&after),
            if ok { "" } else { " (AFTER CHECK FAILED)" },
            if plan.site == 0 {
                "unknown".into()
            } else {
                ex(plan.site)
            }
        );
    }
}

fn differences(base: usize, size: usize, checks: &[(usize, &[u8], &str)]) -> Vec<String> {
    let mut bad = Vec::new();
    for &(image_offset, expected, subject) in checks {
        if image_offset + expected.len() > size {
            bad.push(format!(
                "{:#x} ({subject}): outside image",
                image_offset as u64 + PREFERRED
            ));
            continue;
        }
        // SAFETY: inside mapped image (size checked).
        let actual =
            unsafe { slice::from_raw_parts((base + image_offset) as *const u8, expected.len()) };
        if actual != expected {
            bad.push(format!(
                "{:#x} ({subject}): {actual:02x?}, wanted {expected:02x?}",
                image_offset as u64 + PREFERRED
            ));
        }
    }
    bad
}

/// Installs the 16-bit record-set overflow guard on verified retail builds.
///
/// # Safety
/// `base` is the mapped title image of `size` bytes and no title thread runs yet.
pub unsafe fn install(base: usize, size: usize, known_build: bool) {
    let Some(mode) = parse(env::var("VELO_RECSET_GUARD").ok().as_deref()) else {
        tracing::info!("recset guard (VELO_RECSET_GUARD=0): disabled");
        return;
    };
    if !known_build || size < COMPACT + 0x200 {
        return;
    }
    let bad = differences(base, size, CHECKS);
    if !bad.is_empty() {
        tracing::warn!(
            "recset guard (VELO_RECSET_GUARD): image bytes differ; skipped: {}",
            bad.join("; ")
        );
        return;
    }
    let (t0, i0) = (tsc(), Instant::now());
    thread::sleep(Duration::from_millis(5));
    TSC_PER_US.store(
        (tsc().wrapping_sub(t0) / (i0.elapsed().as_micros() as u64).max(1)).max(1),
        Relaxed,
    );
    BASE.store(base as u64, Relaxed);
    SIZE.store(size as u64, Relaxed);
    ACT.store(mode == Mode::Act, Relaxed);
    if let Ok(mut t) = T0.lock() {
        *t = Some(Instant::now());
    }
    // SAFETY: caller's promise; prologue checked again by `hook_entry`.
    if let Err(e) = unsafe { callhook::hook_entry(base + PUSHER, &PUSHER_PROLOGUE, e_pusher) } {
        tracing::warn!(error = %e, "recset guard: pusher hook not placed");
        return;
    }
    PLACED.store(true, Relaxed);
    tracing::info!(
        mode = if mode == Mode::Act { "1" } else { "report" },
        checks = CHECKS.len(),
        "recset guard (VELO_RECSET_GUARD): installed at type-0x1a pusher 0x144e4e010"
    );
    if mode == Mode::Report {
        let _ = Builder::new().name("velo-recguard".into()).spawn(line_loop);
    }
}

fn line_loop() {
    let (mut p0, mut k0, mut f0, mut t) = (
        PUSHES.load(Relaxed),
        TICKS.load(Relaxed),
        frames_begun(),
        Instant::now(),
    );
    loop {
        thread::sleep(Duration::from_secs(5));
        let (p1, k1, f1) = (PUSHES.load(Relaxed), TICKS.load(Relaxed), frames_begun());
        let s = t.elapsed().as_secs_f64().max(1e-3);
        t = Instant::now();
        let frames = f1.saturating_sub(f0).max(1) as f64;
        let ms = k1.wrapping_sub(k0) as f64 / TSC_PER_US.load(Relaxed).max(1) as f64 / 1e3 / frames;
        let pushes = p1.wrapping_sub(p0) as f64 / s;
        (p0, k0, f0) = (p1, k1, f1);
        tracing::info!(
            "recset guard: {s:.1} s: refused {} dropped {} would {} | 0x1a pushes/s {pushes:.0}, near {}, most used {:#x}, most count {}, resets {}, cost {ms:.4} ms/frame",
            REFUSED.load(Relaxed),
            DROPPED.load(Relaxed),
            WOULD.load(Relaxed),
            NEAR_SEEN.load(Relaxed),
            MAX_USED.load(Relaxed),
            MAX_COUNT.load(Relaxed),
            RESETS.load(Relaxed),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        assert_eq!(parse(None), Some(Mode::Act));
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some("off")), None);
        assert_eq!(parse(Some("report")), Some(Mode::Report));
        assert_eq!(parse(Some(" 1 ")), Some(Mode::Act));
    }

    fn set(number: usize, limit: u16) -> (Vec<u8>, Head) {
        let mut buffer = vec![0u8; usize::from(limit)];
        let consumed = number * 0x30;
        let begin = usize::from(limit) - consumed;
        for index in 0..number {
            let location = begin + index * 0x30;
            buffer[location + 0xe] = 0x30;
            buffer[location + 0xf] = 0x1a;
        }
        let base = 0x10_0000u64;
        (
            buffer,
            Head {
                base,
                count: number as u16,
                used: consumed as u16,
                cap: limit,
                flags: 0x5000,
            },
        )
    }

    fn rd(buffer: &[u8], base: u64) -> impl Fn(u64) -> [u8; 16] + '_ {
        move |location| {
            let o = (location - base) as usize;
            buffer[o..o + 16].try_into().unwrap()
        }
    }

    #[test]
    fn walk_and_oldest_half() {
        let (buffer, h) = set(1364, 0xffe0);
        let recs = records(&h, rd(&buffer, h.base)).unwrap();
        assert_eq!(recs.len(), 1364);
        let (kill, left) = oldest_to_kill(&recs, KEEP);
        assert!(left <= KEEP && left + 0x30 > KEEP);
        assert_eq!(kill[0], recs.last().unwrap().0);
        assert_eq!(kill.len() + (left / 0x30) as usize, 1364);
    }

    #[test]
    fn broken_walk_is_refused() {
        let (mut buffer, h) = set(10, 0x200);
        let begin = 0x200 - 10 * 0x30;
        buffer[begin + 0x30 + 0xe] = 0x08;
        assert!(records(&h, rd(&buffer, h.base)).is_none());
        let (buffer, mut h) = set(10, 0x200);
        h.count = 11;
        assert!(records(&h, rd(&buffer, h.base)).is_none());
    }
}
