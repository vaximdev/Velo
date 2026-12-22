//! `VELO_VIEW_FINISH_GUARD=report|1` (off by default; read at start): a
//! bound on the title's view-finish fill of one item (`title+0x50EB750`,
//! called from the view finish job's fill `title+0x31890`, which the
//! `view_finished` hook of this module's parent wraps).
//!
//! **The bug [exe, 7 Dec].** The fill builds the key of its object (pool,
//! index in the pool, the slot's generation), hashes it and probes the
//! frame's instance map (u32 group count at `+0x876FC48`, groups at the
//! pointer `+0x876FC50`, 0x90 bytes a group: 16 control bytes, then 16
//! slots of 8 bytes, key u32 first). A match goes on to the draw-bin
//! appends; no match goes to the next group, with no test for an empty
//! byte and no bound: a key the map does not hold keeps the job worker
//! turning for ever, everything else waits behind it and the title's
//! watchdog ends the game at 30 s (twice in 19 flights).
//!
//! **The guard.** A detour on the fill itself: before the title's probe,
//! the same key is looked up in the same map, the same way, but over at
//! most every group once (so "absent" here means the title's probe would
//! never end, as long as the map does not change meanwhile). Held: the
//! title's function runs as ever. Absent (twice, the map read again for
//! the second look): with `1` the title's function is not entered for this
//! entry (the entry is left out) and a line names it; with `report` the
//! line is written and the title's function runs as today (the stall then
//! follows; if it returns, the title found what the guard called absent:
//! the must-be-zero counter).
//!
//! **What leaving out does to the picture.** The fill only appends this one
//! instance (one object of one entity) to the draw bins of that entity's
//! item for this one view (main view, a shadow cascade, a reflection:
//! whichever view the finish job is for), for this one frame; the title
//! itself skips the appends when the item's bin is not there. The map is
//! rebuilt every frame; nothing is counted, held or released inside the
//! fill (the job's counts and events are released after the whole fill
//! returns, by `title+0x317F0`). An object the map does not hold has no
//! slot in this frame's instance data, so there is nothing right it could
//! have drawn. So: one instance missing from one view for one frame.
//!
//! Only for the one build whose hash is known; refused with a line for any
//! other.

use std::cell::Cell;
use std::env;
use std::mem;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// The build these places are for.
const KNOWN_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The fill of one view item, and its first instructions (push r15, r14,
/// r13; nothing RIP-relative).
const FILL: usize = 0x50E_B750;
const FILL_ENTRY: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];

/// The frame's instance map: the u32 count of groups (a power of two, used
/// as `count - 1` mask), the u32 after it (its entries, per the newer
/// tree; only logged), the groups' address.
const MAP_COUNT: usize = 0x876_FC48;
const MAP_ENTRIES: usize = 0x876_FC4C;
const MAP_GROUPS: usize = 0x876_FC50;
const GROUP: usize = 0x90;
/// A count the title could not have built; the guard does not check then.
const MAP_MOST: u32 = 1 << 20;

/// The pools' descriptors (u64 each, by the object's pool byte), the pool
/// byte in the object, a descriptor's stride (u32) and its generation
/// words (u64 address).
const POOLS: usize = 0xABB_E7C0;
const POOL_AT: usize = 0x30;
const STRIDE_AT: usize = 8;
const GENERATIONS_AT: usize = 0x28;
/// The key of no object.
const NO_OBJECT: u32 = 0x1FFFF;

const OFF: usize = 0;
const REPORT: usize = 1;
const ACT: usize = 2;
static MODE: AtomicUsize = AtomicUsize::new(OFF);
static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static TSC_PER_US: AtomicU64 = AtomicU64::new(1);

/// Since the start: frames (flips), lookups, their cost in TSC ticks
/// (summed over the job workers), keys absent (left out with `1`, would be
/// with `report`), keys absent at the first look and held at the second,
/// calls the guard could not check (no pool descriptor, no map: passed on
/// as they are), and the must-be-zero: keys called absent that the title's
/// own probe then found (only `report` can see it).
static FRAMES: AtomicU64 = AtomicU64::new(0);
static LOOKUPS: AtomicU64 = AtomicU64::new(0);
static TICKS: AtomicU64 = AtomicU64::new(0);
static ABSENT: AtomicU64 = AtomicU64::new(0);
static SECOND_LOOK: AtomicU64 = AtomicU64::new(0);
static UNCHECKED: AtomicU64 = AtomicU64::new(0);
static FOUND_AFTER_ABSENT: AtomicU64 = AtomicU64::new(0);

/// The lookups and ticks of this thread not yet added to the totals (added
/// every [`FLUSH`] lookups, so the job workers do not fight over one line).
const FLUSH: u64 = 64;
thread_local! {
    static PENDING: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// The 5 s line's window, on the flip's thread.
struct Window {
    at: Instant,
    frames: u64,
    lookups: u64,
    ticks: u64,
    absent: u64,
}
static WINDOW: Mutex<Option<Window>> = Mutex::new(None);
const LINE_EVERY: Duration = Duration::from_secs(5);

fn tsc() -> u64 {
    // SAFETY: RDTSC has no preconditions on x86_64.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// # Safety
/// `address` is readable for a `T`.
unsafe fn load<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_unaligned() }
}

/// A title global, which other threads may store meanwhile.
///
/// # Safety
/// `address` is a global of the title's image, aligned for a `T`.
unsafe fn global<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_volatile() }
}

/// The object's key as the fill forms it, with what it is made of: pool
/// byte, index, generation word. `None` where the title's own code would
/// fault (no descriptor, a stride of 0, no generation words): the guard
/// passes such a call on unchecked.
///
/// # Safety
/// `object` is 0 or the object the title passed to the fill, in the image
/// at `base`.
unsafe fn key_of(base: usize, object: usize) -> Option<(u32, u8, u32, u32)> {
    if object == 0 {
        return Some((NO_OBJECT, 0, 0, 0));
    }
    // SAFETY: by the contract; each descriptor field read only when the
    // descriptor is not 0, the generation word only when its array is not 0.
    unsafe {
        let pool: u8 = load(object + POOL_AT);
        let descriptor: usize = global(base + POOLS + size_of::<u64>() * pool as usize);
        if descriptor == 0 {
            return None;
        }
        let first: usize = load(descriptor);
        let stride = load::<u32>(descriptor + STRIDE_AT) as u64;
        let generations: usize = load(descriptor + GENERATIONS_AT);
        if stride == 0 || generations == 0 {
            return None;
        }
        let index = (object.wrapping_sub(first) as u64 / stride) as u32 & 0x1FFFF;
        let data_word: u32 = load(generations + size_of::<u32>() * index as usize);
        Some((
            index | (pool as u32 & 0x1F) << 17 | (data_word & 0x7FE_0000) << 5,
            pool,
            index,
            data_word,
        ))
    }
}

/// The map's hash of a key.
fn hash(lookup_key: u32) -> u32 {
    let mut wrapping_mul_result = (lookup_key ^ lookup_key >> 16).wrapping_mul(0x85EB_CA6B);
    wrapping_mul_result =
        (wrapping_mul_result ^ wrapping_mul_result >> 13).wrapping_mul(0xC2B2_AE35);
    wrapping_mul_result ^ wrapping_mul_result >> 16
}

/// Whether the map holds `key`: `None` when there is no map to ask.
/// Probed as the fill probes it (tag = the hash's low 7 bits against the
/// 16 control bytes, the slot's key on a tag match, then the next group),
/// but over every group at most once.
///
/// # Safety
/// The map's globals are the title's, in the image at `base`.
unsafe fn held(base: usize, lookup_key: u32) -> Option<bool> {
    use core::arch::x86_64::{_mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8};
    // SAFETY: by the contract: the map's count and groups; each group read
    // only inside the count; SSE2 is in every x86_64.
    unsafe {
        let total: u32 = global(base + MAP_COUNT);
        let groups: usize = global(base + MAP_GROUPS);
        if total == 0 || total > MAP_MOST || groups == 0 {
            return None;
        }
        let bit_mask = total - 1;
        let hash_result = hash(lookup_key);
        let marker = _mm_set1_epi8((hash_result & 0x7F) as i8);
        let mut group = hash_result >> 7;
        // Every group the masked walk can reach, once.
        for _ in 0..total.next_power_of_two() {
            group &= bit_mask;
            let location = groups + GROUP * group as usize;
            let mut hits = _mm_movemask_epi8(_mm_cmpeq_epi8(
                marker,
                _mm_loadu_si128(location as *const _),
            )) as u32;
            while hits != 0 {
                let i = hits.trailing_zeros() as usize;
                if load::<u32>(location + 0x10 + 8 * i) == lookup_key {
                    return Some(true);
                }
                hits &= hits - 1;
            }
            group = group.wrapping_add(1);
        }
        Some(false)
    }
}

/// For the line of an absent key: the generation (10 bits) of the first
/// live slot holding the same pool and index, if any (reading 1 of the
/// study: the slot was reused; reading 2: none at all).
///
/// # Safety
/// As [`held`].
unsafe fn same_slot_generation(base: usize, lookup_key: u32) -> Option<u32> {
    // SAFETY: as in `held`.
    unsafe {
        let total: u32 = global(base + MAP_COUNT);
        let groups: usize = global(base + MAP_GROUPS);
        if total == 0 || total > MAP_MOST || groups == 0 {
            return None;
        }
        for group in 0..total as usize {
            let location = groups + GROUP * group;
            for index in 0..16 {
                if load::<u8>(location + index) & 0x80 == 0 {
                    let another: u32 = load(location + 0x10 + 8 * index);
                    if another & 0x3F_FFFF == lookup_key & 0x3F_FFFF && another != lookup_key {
                        return Some(another >> 22);
                    }
                }
            }
        }
        None
    }
}

/// Adds one lookup of `ticks` to this thread's pending sums.
fn count(ticks: u64) {
    PENDING.with(|p| {
        let (n, t) = p.get();
        let (n, t) = (n + 1, t + ticks);
        if n >= FLUSH {
            LOOKUPS.fetch_add(n, Ordering::Relaxed);
            TICKS.fetch_add(t, Ordering::Relaxed);
            p.set((0, 0));
        } else {
            p.set((n, t));
        }
    });
}

/// In place of the fill (`ecx` the entity's u32, `rdx` the object, `r8` the
/// entity's item for the view, `r9w` a mask, then an i16, a u8 and a u8 on
/// the stack).
extern "system" fn fill(
    entity: u32,
    object: usize,
    item: usize,
    bit_mask: u16,
    shade: i16,
    enabled: u8,
    bins: u8,
) {
    let location = ORIGINAL.load(Ordering::Acquire);
    // SAFETY: the function as it was, stored by the detour before the hook
    // could be reached.
    let initial: extern "system" fn(u32, usize, usize, u16, i16, u8, u8) =
        unsafe { mem::transmute_copy(&location) };
    let base = BASE.load(Ordering::Relaxed);
    let t0 = tsc();
    // SAFETY: the object the title passed, in the image at `base`; the map
    // the title is about to probe.
    let first =
        unsafe { key_of(base, object).map(|this_item| (this_item, held(base, this_item.0))) };
    count(tsc().wrapping_sub(t0));
    let (key, pool, index, word) = match first {
        Some((k, Some(false))) => k,
        Some((_, Some(true))) => {
            return initial(entity, object, item, bit_mask, shade, enabled, bins);
        }
        Some((_, None)) | None => {
            UNCHECKED.fetch_add(1, Ordering::Relaxed);
            return initial(entity, object, item, bit_mask, shade, enabled, bins);
        }
    };
    // A second look, the map read anew: a key inserted meanwhile is not
    // left out.
    // SAFETY: as above.
    if unsafe { held(base, key) } != Some(false) {
        SECOND_LOOK.fetch_add(1, Ordering::Relaxed);
        return initial(entity, object, item, bit_mask, shade, enabled, bins);
    }
    let act = MODE.load(Ordering::Relaxed) == ACT;
    let n = ABSENT.fetch_add(1, Ordering::Relaxed);
    if n < 32 || n.is_power_of_two() {
        let generation = word >> 17 & 0x3FF;
        let with = |number: u32| (key & 0x3F_FFFF) | (number & 0x3FF) << 22;
        // SAFETY: as above.
        let (lower, higher, another, groups, entries) = unsafe {
            (
                held(base, with(generation.wrapping_sub(1))) == Some(true),
                held(base, with(generation + 1)) == Some(true),
                same_slot_generation(base, key),
                global::<u32>(base + MAP_COUNT),
                global::<u32>(base + MAP_ENTRIES),
            )
        };
        let verdict = match another {
            Some(this_other) => format!(
                "generation differs: the map holds this pool and index under generation {this_other}"
            ),
            None => "not held at all: no slot of the map holds this pool and index".to_owned(),
        };
        tracing::warn!(
            "view finish guard: frame {}: the frame's instance map does not hold key {key:#010x} (object {object:#x}, \
             pool {pool}, index {index}, generation word {word:#010x} = generation {generation}, entity {entity:#x}, \
             item {item:#x}); {verdict}; held with generation one lower: {lower}, one higher: {higher}; map {groups} \
             groups, {entries} entries; {} (case {})",
            FRAMES.load(Ordering::Relaxed),
            if act {
                "left out: the fill is not entered for it"
            } else {
                "report: the title's fill runs as ever (its probe has no end)"
            },
            n + 1,
        );
    }
    if act {
        return;
    }
    initial(entity, object, item, bit_mask, shade, enabled, bins);
    // The title's probe returns only on a match.
    let m = FOUND_AFTER_ABSENT.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::error!(
        "view finish guard: the title's fill found key {key:#010x} that the guard called absent (must be zero: {m}); \
         the guard's lookup is not the title's"
    );
}

/// At every flip (the update thread): counts the frame and every 5 s
/// writes the line. Nothing when the guard is off.
pub(super) fn flipped() {
    if MODE.load(Ordering::Relaxed) == OFF {
        return;
    }
    let frames = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    let Ok(mut window) = WINDOW.lock() else {
        return;
    };
    let current_time = Instant::now();
    let (lookups, ticks, absent) = (
        LOOKUPS.load(Ordering::Relaxed),
        TICKS.load(Ordering::Relaxed),
        ABSENT.load(Ordering::Relaxed),
    );
    let Some(w) = window.as_mut() else {
        *window = Some(Window {
            at: current_time,
            frames,
            lookups,
            ticks,
            absent,
        });
        return;
    };
    if current_time.duration_since(w.at) < LINE_EVERY {
        return;
    }
    let is_report = MODE.load(Ordering::Relaxed) == REPORT;
    if is_report || absent > w.absent {
        let n = (frames - w.frames).max(1);
        let us = (ticks - w.ticks) as f64 / TSC_PER_US.load(Ordering::Relaxed) as f64;
        tracing::info!(
            "view finish guard ({}): {n} frames: lookups a frame {:.0}, pre-check cost {:.1} us a frame (summed over the \
             job workers); absent {} in these 5 s, {absent} since the start ({}); absent once and held at a second look {}; \
             unchecked {}; found by the title after called absent {} (must be zero)",
            if MODE.load(Ordering::Relaxed) == ACT {
                "1"
            } else {
                "report"
            },
            (lookups - w.lookups) as f64 / n as f64,
            us / n as f64,
            absent - w.absent,
            if MODE.load(Ordering::Relaxed) == ACT {
                "left out"
            } else {
                "would be left out"
            },
            SECOND_LOOK.load(Ordering::Relaxed),
            UNCHECKED.load(Ordering::Relaxed),
            FOUND_AFTER_ABSENT.load(Ordering::Relaxed),
        );
    }
    *w = Window {
        at: current_time,
        frames,
        lookups,
        ticks,
        absent,
    };
}

/// Places the guard by default (`1`); `VELO_VIEW_FINISH_GUARD=0|off` disables,
/// `report` logs only. Only for the known build.
///
/// # Safety
/// `base` is the mapped title image and no title code runs yet.
pub(super) unsafe fn install(blake3_hex: &str, base: usize) {
    let mode = match env::var("VELO_VIEW_FINISH_GUARD")
        .ok()
        .as_deref()
        .map(str::trim)
    {
        None | Some("") | Some("1") | Some("on") | Some("true") => ACT,
        Some("0") | Some("off") | Some("false") => return,
        Some("report") => REPORT,
        Some(other) => {
            tracing::warn!(
                "view finish guard (VELO_VIEW_FINISH_GUARD={other}): not 0, report or 1; nothing placed"
            );
            return;
        }
    };
    let name = if mode == ACT { "1" } else { "report" };
    if !blake3_hex.eq_ignore_ascii_case(KNOWN_BLAKE3) {
        let text = format!(
            "view finish guard (VELO_VIEW_FINISH_GUARD={name}): refused: the image hash {blake3_hex} is not the known \
             build's; nothing placed"
        );
        eprintln!("{text}");
        tracing::error!("{text}");
        return;
    }
    let (t0, i0) = (tsc(), Instant::now());
    thread::sleep(Duration::from_millis(20));
    TSC_PER_US.store(
        (tsc().wrapping_sub(t0) / (i0.elapsed().as_micros() as u64).max(1)).max(1),
        Ordering::Relaxed,
    );
    BASE.store(base, Ordering::Relaxed);
    // SAFETY: the known build mapped at `base`, before the title runs; the
    // entry bytes are compared by the detour.
    match unsafe {
        velo_loader::detour(
            base + FILL,
            &FILL_ENTRY,
            &[],
            fill as *const () as usize,
            &ORIGINAL,
        )
    } {
        Ok(()) => {
            MODE.store(mode, Ordering::Relaxed);
            tracing::info!(
                "view finish guard (VELO_VIEW_FINISH_GUARD={name}): placed on the fill at title+{FILL:#x}; every \
                 lookup bounded to the map's groups; {}; a `view finish guard` line every 5 s",
                if mode == ACT {
                    "a key the map does not hold is left out (one instance, one view, one frame)"
                } else {
                    "report only: the title's fill runs as ever"
                }
            );
        }
        Err(e) => tracing::warn!(
            "view finish guard (VELO_VIEW_FINISH_GUARD={name}): the hook at title+{FILL:#x} was not placed: {e}; \
             nothing changed"
        ),
    }
}
