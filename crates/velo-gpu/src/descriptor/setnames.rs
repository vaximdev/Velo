//! `VELO_VIEW_SHAPES` (on by default; `0` turns it off): views of per-frame
//! memory named for their frame, not by a shape kept for the run.
//!
//! Descriptor set naming helpers (GPL-3.0-or-later,
//! GPL-3.0-or-later), its `descriptor/setnames.rs`, the live mode only.
//!
//! A placed buffer view's record names it by its address and the number of
//! its shape (`super::Views::shape`), and the shapes are kept for the run:
//! a drive makes 200-420 never-seen shapes a frame, nearly all of views of
//! per-frame memory (memory the title hands out anew every frame), and the
//! table is full at about frame 16,000 (minute 8). Past the cap, records fall
//! back to a view table that grows without bound: in their four-lap flights
//! the worst 1 % went 42.7 -> 74.2 ms, 15 ms+ jumps 13.8 -> 182.4 a minute,
//! and memory grew about 0.4 GB a minute.
//!
//! Here such a view, whose shape has no number and has not been seen in
//! [`frames_to_number`] distinct frames, is named instead by a slot of a ring
//! of views and that slot's epoch: its record is of the placed kind with the
//! reserved shape number [`FRAMED_SHAPE`], and the 40 bits of the address
//! hold the slot and the epoch. The slot holds the whole view. A slot is
//! taken again only when no write or read of its view has used it for
//! [`AGE`] frames, under a new epoch: a record of the old epoch names no view
//! from then on, never another, and two records with the same words always
//! name the same view. Views outside the per-frame memory, textures and mip
//! handles keep their shapes.

use super::PLACED_ADDRESS_BITS;
use super::SHAPES;
use crate::frame;
use std::array;
use std::env;
use std::sync::OnceLock;
use std::sync::atomic;
use std::sync::atomic::{
    AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire,
    Ordering::Relaxed, Ordering::Release,
};

use super::View;

static ON_STATE: AtomicU8 = AtomicU8::new(0);

/// Whether the ring names views (`VELO_VIEW_SHAPES`, on unless `0`, `off`,
/// `false` or `no`).
#[inline(always)]
pub(super) fn on() -> bool {
    match ON_STATE.load(Relaxed) {
        1 => false,
        2 => true,
        _ => init_on(),
    }
}

#[cold]
#[inline(never)]
fn init_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let or_initial = *ON.get_or_init(|| {
        let on = !env::var("VELO_VIEW_SHAPES")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        tracing::info!(
            on,
            "views: placed buffer views of per-frame memory named by a ring of up to {RING} views (a slot taken \
             again after {AGE} idle frames) instead of a shape kept for the run (VELO_VIEW_SHAPES)"
        );
        on
    });
    ON_STATE.store(if or_initial { 2 } else { 1 }, Relaxed);
    or_initial
}

/// The shape number reserved for records named by the ring (never given to
/// a shape while the ring is on, `super::Views::shape`).
pub(super) const FRAMED_SHAPE: u32 = (SHAPES - 1) as u32;
const RING_BITS: u32 = 20;
/// Views the ring can hold (about 147 MB at most); it uses [`LIMIT`] of
/// them, from 262,144 (about 37 MB), doubled when no slot near the cursor is
/// idle long enough.
const RING: usize = 1 << RING_BITS;
static LIMIT: AtomicUsize = AtomicUsize::new(1 << 18);
const EPOCH_BITS: u32 = PLACED_ADDRESS_BITS - RING_BITS;
/// Frames a slot's view must be unused before the slot is taken again.
const AGE: u64 = 300;
const PAGE: usize = 1 << 10;
/// A placed view as words: whether unordered, the resource description,
/// the view's description.
const WORDS: usize = 31;

struct Slot {
    /// The epoch times two, plus one while its view is written.
    seq: AtomicU64,
    /// The frame of the last use plus one.
    used: AtomicU64,
    words: [AtomicU32; WORDS],
}

static PAGES: [OnceLock<Box<[Slot]>>; RING / PAGE] = [const { OnceLock::new() }; RING / PAGE];
static CURSOR: AtomicU64 = AtomicU64::new(0);
/// Ring slots given since the start; namings that found no idle slot;
/// records whose slot was taken again when read.
static GIVEN: AtomicU64 = AtomicU64::new(0);
static FULL: AtomicU64 = AtomicU64::new(0);
static GONE: AtomicU64 = AtomicU64::new(0);

#[inline]
fn page(number: usize) -> &'static [Slot] {
    if let Some(p) = PAGES[number].get() {
        return p;
    }
    page_init(number)
}

#[cold]
#[inline(never)]
fn page_init(number: usize) -> &'static [Slot] {
    PAGES[number].get_or_init(|| {
        (0..PAGE)
            .map(|_| Slot {
                seq: AtomicU64::new(0),
                used: AtomicU64::new(0),
                words: [const { AtomicU32::new(0) }; WORDS],
            })
            .collect()
    })
}

fn encode(resource_view: &View) -> Option<[u32; WORDS]> {
    let View::Placed(unordered, resource, descriptor) = resource_view else {
        return None;
    };
    let mut w = [0u32; WORDS];
    w[0] = u32::from(*unordered);
    w[1..15].copy_from_slice(resource.as_slice());
    w[15..].copy_from_slice(descriptor.as_slice());
    Some(w)
}

fn decode(w: &[u32; WORDS]) -> View {
    let mut resource = [0u32; 14];
    let mut descriptor = [0u32; 16];
    resource.copy_from_slice(&w[1..15]);
    descriptor.copy_from_slice(&w[15..]);
    View::placed(w[0] != 0, resource, descriptor)
}

fn now() -> u64 {
    frame::current() + 1
}

/// A ring name for `view`: the 40 bits a record holds in the place of the
/// address. None if no slot near the cursor is idle long enough.
pub(super) fn name(resource_view: &View) -> Option<u64> {
    let data_words = encode(resource_view)?;
    let current_time = now();
    for tries in 0..192 {
        // (No idle slot in 64 looks: the ring grows, while it can.)
        if tries > 0 && tries % 64 == 0 {
            let limit = LIMIT.load(Relaxed);
            if limit >= RING {
                break;
            }
            let _ = LIMIT.compare_exchange(limit, limit * 2, Relaxed, Relaxed);
        }
        let index = CURSOR.fetch_add(1, Relaxed) as usize % LIMIT.load(Relaxed);
        let s = &page(index / PAGE)[index % PAGE];
        let sequence = s.seq.load(Acquire);
        if sequence & 1 != 0 {
            continue;
        }
        let consumed = s.used.load(Relaxed);
        if consumed != 0 && consumed + AGE > current_time {
            continue;
        }
        let epoch = match ((sequence >> 1) + 1) & ((1 << EPOCH_BITS) - 1) {
            0 => 1,
            e => e,
        };
        if s.seq
            .compare_exchange(sequence, epoch << 1 | 1, AcqRel, Relaxed)
            .is_err()
        {
            continue;
        }
        for (data_word, w) in s.words.iter().zip(data_words) {
            data_word.store(w, Relaxed);
        }
        s.used.store(current_time, Relaxed);
        s.seq.store(epoch << 1, Release);
        if (GIVEN.fetch_add(1, Relaxed) + 1).is_multiple_of(1 << 20)
            && let Some(line) = summary()
        {
            tracing::info!("{line}");
        }
        return Some(epoch << RING_BITS | index as u64);
    }
    FULL.fetch_add(1, Relaxed);
    None
}

/// The view ring name `name` (40 bits) names; none if its slot was taken
/// again since.
pub(super) fn view(name: u64) -> Option<View> {
    let index = (name & (RING as u64 - 1)) as usize;
    let epoch = name >> RING_BITS;
    let missing = || {
        GONE.fetch_add(1, Relaxed);
        None
    };
    let Some(s) = PAGES[index / PAGE]
        .get()
        .and_then(|value| value.get(index % PAGE))
    else {
        return missing();
    };
    let sequence = s.seq.load(Acquire);
    if sequence != epoch << 1 {
        return missing();
    }
    let w: [u32; WORDS] = array::from_fn(|k| s.words[k].load(Relaxed));
    atomic::fence(Acquire);
    if s.seq.load(Relaxed) != sequence {
        return missing();
    }
    let current_time = now();
    if s.used.load(Relaxed) != current_time {
        s.used.store(current_time, Relaxed);
    }
    Some(decode(&w))
}

/// For the log (every 1,048,576 namings): slots given, the ring's size, namings that found
/// no slot, records read after their slot was taken again.
fn summary() -> Option<String> {
    on().then(|| {
        format!(
            "view ring (VELO_VIEW_SHAPES): {} named, {} slots, {} without a slot, {} read after reuse",
            GIVEN.load(Relaxed),
            LIMIT.load(Relaxed),
            FULL.load(Relaxed),
            GONE.load(Relaxed)
        )
    })
}

/// Of each shape hash's place, the top 32 bits of the hash, the number of
/// distinct frames it was seen in (8 bits, saturating) and the low 24 bits
/// of the frame it was last seen in, for [`recurring`].
const SEEN_BITS: u32 = 20;
static SEEN: [AtomicU64; 1 << SEEN_BITS] = [const { AtomicU64::new(0) }; 1 << SEEN_BITS];

/// Distinct frames a shape of per-frame memory must be seen in before it is
/// numbered (`VELO_VIEW_SHAPES_FRAMES`, default 8).
fn frames_to_number() -> u64 {
    static K: OnceLock<u64> = OnceLock::new();
    *K.get_or_init(|| {
        env::var("VELO_VIEW_SHAPES_FRAMES")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|&item| item >= 2)
            .map_or(8, |value| value.min(255))
    })
}

/// Whether the shape whose hash is `h` has been seen in [`frames_to_number`]
/// distinct frames, this one included (and so is numbered as before); notes
/// it seen in this one. A collision of hashes only numbers a shape, or names
/// one more view by the ring.
pub(super) fn recurring(number: u64) -> bool {
    let place = &SEEN[(number >> 8) as usize & ((1 << SEEN_BITS) - 1)];
    let frame = frame::current() & 0xFF_FFFF;
    let mine = number >> 32 << 32;
    let mut was = place.load(Relaxed);
    loop {
        let total = if was >> 32 << 32 != mine {
            1
        } else if was & 0xFF_FFFF == frame {
            (was >> 24) & 0xFF
        } else {
            (((was >> 24) & 0xFF) + 1).min(255)
        };
        match place.compare_exchange_weak(was, mine | total << 24 | frame, Relaxed, Relaxed) {
            Ok(_) => return total >= frames_to_number(),
            Err(current_time) => was = current_time,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placed(number: u32) -> View {
        let mut resource = [0u32; 14];
        resource[0] = 1;
        let mut descriptor = [0u32; 16];
        descriptor[10] = number;
        View::placed(false, resource, descriptor)
    }

    #[test]
    fn a_name_gives_back_its_view() {
        let placed_result = placed(0x1234);
        let name_result = name(&placed_result).expect("a slot");
        assert!(name_result >> RING_BITS != 0, "epoch 0 is never given");
        assert_eq!(view(name_result), Some(placed_result));
        assert_eq!(
            name_result >> super::super::PLACED_ADDRESS_BITS,
            0,
            "fits the address bits"
        );
    }

    #[test]
    fn a_stale_epoch_names_nothing() {
        let name_result = name(&placed(7)).expect("a slot");
        let stale = name_result ^ (1 << RING_BITS);
        assert_eq!(view(stale), None);
    }
}
