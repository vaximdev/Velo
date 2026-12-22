//! Diagnostics: whether the constants a list reads in the heap view hold
//! from its submission until the card has run it.
//!
//! A table's constant view in the title's graphics heap is read by the card
//! in the heap view, the fed heap's card buffer (`crate::draw`'s
//! `table_constants`, `HostHeap::heap_view`, `crate::heapfeed`), when the
//! card runs the draw. A fill of the list's scratch memory reads the same
//! bytes from title memory on the CPU when the list is submitted. What the
//! title writes reaches the card buffer by the feed's copies, which the
//! copy queue runs without waiting for lists sent before them. The two give
//! a draw the same constants only if nothing writes the bytes in between.
//!
//! Each range a list names so is kept once. Its bytes are copied when the
//! list is submitted, where a fill reads them, and compared with the
//! title's memory when the list has run, before the title is told so (the
//! fence signals and bottom-of-pipe writes behind it follow). A range that
//! differs then was written, by the title or by a shader, while a list that
//! reads it was not yet reported run: the card may have read the bytes of
//! the submission, the later ones, or some of each.
//!
//! And whether a stage reads such a view past its size
//! ([`read_past`]): the console's view carries its size, and the host's
//! constant buffer view that read it before had room up to the next 256
//! bytes; the heap view has no size, and a read past it gets the title's
//! bytes that follow.

use crate::frame;
use crate::regions;
use crate::titleviews;
use crate::watch;
use crate::watch::Reading;
use std::cmp::Reverse;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use crate::host::{FastSet, Reuse};

/// Since the last report: ranges compared; ranges whose span of title
/// memory could not be read in place (not compared); ranges that differ in
/// the transient pool and elsewhere, of all of them those off 256 bytes,
/// and their bytes that differ; lists with a range that differs; frames in
/// which such a list was found.
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

mod at {
    pub(super) const COMPARED: usize = 0;
    pub(super) const NOT_READ: usize = 1;
    pub(super) const DIFFERENT_TRANSIENT: usize = 2;
    pub(super) const DIFFERENT_ELSEWHERE: usize = 3;
    pub(super) const DIFFERENT_OFF_256: usize = 4;
    pub(super) const DIFFERENT_BYTES: usize = 5;
    pub(super) const LISTS: usize = 6;
    pub(super) const FRAMES: usize = 7;
}

/// Since the last report, of a bind's constant views in the heap view
/// that its stage reads ([`read_past`]): views; those read at fixed
/// offsets past their size, and of them past their room on 256 bytes;
/// those read at offsets the code computes.
static PAST: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The (stage, root parameter, dword) of the views said by [`read_past`]:
/// read at fixed offsets past their size; read at computed offsets only.
static PAST_SAID: [Mutex<Vec<(usize, u8, u32)>>; 2] = [const { Mutex::new(Vec::new()) }; 2];

/// The most views [`read_past`] says, of each of the two.
const PAST_SAID_MOST: [usize; 2] = [64, 32];

/// The frame in which a list with a range that differs was last found.
static LAST_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

/// Since the start: the ranges that differ, counted by their size and by
/// whether they lie in the transient pool (the size names the title's
/// allocation site), and the lines said about them.
static SIZES: Mutex<Vec<(u32, bool, u64, u32)>> = Mutex::new(Vec::new());

/// The most lines said for one size, and for all of them.
const SAID_PER_SIZE: u32 = 6;
const SAID_IN_ALL: u32 = 96;

fn add(number: usize, this_number: u64) {
    COUNTS[number].fetch_add(this_number, Relaxed);
}

/// The ranges of constants a list reads in the heap view since its reset,
/// and what they held when it was submitted.
#[derive(Default)]
pub(crate) struct Held {
    /// Address, bytes, and the pipeline of the bind that named it first.
    ranges: Vec<(u64, u32, usize)>,
    seen: FastSet<(u64, u32)>,
    /// The ranges' bytes at the submission, one after the other in the
    /// order of `ranges`; empty if they were not read.
    bytes: Vec<u8>,
    /// The frame and the time of the submission.
    taken: Option<(u64, Instant)>,
}

/// Title memory `[from, to)` read on the CPU: what holds its mapping still,
/// if views the runtime mapped show every byte of it now.
fn readable(origin: u64, destination: u64) -> Option<Reading> {
    let (location, length) = (origin as usize, (destination - origin) as usize);
    let retained = watch::title_memory_reading_now(location, length)?;
    titleviews::shown(location, length).then_some(retained)
}

/// Appends the `len` bytes of title memory at `address` to `to`.
///
/// # Safety
/// The bytes are mapped and stay so for the call ([`readable`]).
unsafe fn append(raw_bytes: &mut Vec<u8>, address: u64, length: usize) {
    raw_bytes.reserve(length);
    // SAFETY: `len` bytes of room were reserved; the source is the
    // caller's. (A copy, not a slice: the title may write the bytes.)
    unsafe {
        ptr::copy_nonoverlapping(
            address as *const u8,
            raw_bytes.as_mut_ptr().add(raw_bytes.len()),
            length,
        );
        raw_bytes.set_len(raw_bytes.len() + length);
    }
}

impl Held {
    /// A bind of `pipeline` names `size` bytes of constants at `address` in
    /// the heap view.
    pub(crate) fn note(&mut self, address: u64, size: u32, pipeline: usize) {
        if size != 0 && self.taken.is_none() && self.seen.insert((address, size)) {
            self.ranges.push((address, size, pipeline));
        }
    }

    /// The first address and the end of the ranges together.
    fn span(&self) -> (u64, u64) {
        self.ranges.iter().fold(
            (u64::MAX, 0),
            |(origin, destination), &(address, size, _)| {
                (
                    origin.min(address),
                    destination.max(address + u64::from(size)),
                )
            },
        )
    }

    /// At the list's submission: the ranges' bytes as they are now.
    pub(crate) fn take(&mut self) {
        if self.ranges.is_empty() || self.taken.is_some() {
            return;
        }
        self.taken = Some((frame::current(), Instant::now()));
        self.bytes.clear();
        let (origin, destination) = self.span();
        let Some(_held) = readable(origin, destination) else {
            return;
        };
        for &(address, size, _) in &self.ranges {
            // SAFETY: title memory that views show whole and that stays
            // mapped while `_held` lives.
            unsafe { append(&mut self.bytes, address, size as usize) };
        }
    }

    /// Once the list has run: each range's bytes now against those of the
    /// submission.
    pub(crate) fn compare(&mut self) {
        let Some((frame, when)) = self.taken.take() else {
            return;
        };
        let (origin, destination) = self.span();
        let retained = if self.bytes.is_empty() {
            None
        } else {
            readable(origin, destination)
        };
        if retained.is_none() {
            add(at::NOT_READ, self.ranges.len() as u64);
        } else {
            add(at::COMPARED, self.ranges.len() as u64);
            let mut displacement = 0;
            let mut any = false;
            let mut current_time = Vec::new();
            for &(address, size, pipeline) in &self.ranges {
                let then = &self.bytes[displacement..displacement + size as usize];
                displacement += size as usize;
                current_time.clear();
                // SAFETY: as in `take`, while `held` lives.
                unsafe { append(&mut current_time, address, size as usize) };
                if then == current_time.as_slice() {
                    continue;
                }
                any = true;
                differs(address, size, pipeline, then, &current_time, frame, when);
            }
            if any {
                add(at::LISTS, 1);
                if LAST_FRAME.swap(frame, Relaxed) != frame {
                    add(at::FRAMES, 1);
                }
            }
        }
        drop(retained);
        self.ranges.clear();
        self.seen.clear();
        self.bytes.clear();
    }

    /// At the list's reset.
    pub(crate) fn reuse(&mut self) {
        self.ranges.reuse();
        self.seen.reuse();
        self.bytes.reuse();
        self.taken = None;
    }
}

/// The `size` bytes of constants at `address`, named by a bind of
/// `pipeline`, held `then` at their list's submission (in `frame`, at
/// `when`) and hold `now`, which differs: counted, and said for the first
/// of each size.
fn differs(
    address: u64,
    size: u32,
    pipeline: usize,
    then: &[u8],
    now: &[u8],
    frame: u64,
    when: Instant,
) {
    let differ = then
        .iter()
        .zip(now)
        .filter(|(left, right)| left != right)
        .count();
    let first = then
        .iter()
        .zip(now)
        .position(|(left, right)| left != right)
        .unwrap_or(0)
        & !3;
    let transient = regions::in_execute_read(address as usize, size as usize);
    add(
        if transient {
            at::DIFFERENT_TRANSIENT
        } else {
            at::DIFFERENT_ELSEWHERE
        },
        1,
    );
    add(
        at::DIFFERENT_OFF_256,
        u64::from(!address.is_multiple_of(256)),
    );
    add(at::DIFFERENT_BYTES, differ as u64);
    if !said(size, transient) {
        return;
    }
    let dwords = |raw_bytes: &[u8]| {
        raw_bytes[first..]
            .chunks_exact(4)
            .take(4)
            .map(|chunk| {
                format!(
                    "{:08x}",
                    u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    tracing::warn!(
        "table constants: those read in the heap view changed between their list's submission and its run: {address:#x}+{size:#x} \
         ({} 256 bytes; {}), named by a bind of pipeline {pipeline:#x}; {differ} bytes differ, from +{first:#x}: {} at \
         the submission, {} now; submitted in frame {frame}, {:.1} ms ago, now frame {}",
        if address.is_multiple_of(256) {
            "on"
        } else {
            "off"
        },
        crate::regions::describe(crate::regions::base_of(address as usize)),
        dwords(then),
        dwords(now),
        when.elapsed().as_secs_f64() * 1e3,
        crate::frame::current(),
    );
}

/// Counts a range of `size` bytes that differs; whether a line is said
/// about it.
fn said(size: u32, transient: bool) -> bool {
    let mut sizes = SIZES.lock().unwrap_or_else(|error| error.into_inner());
    let everything: u32 = sizes.iter().map(|this_size| this_size.3).sum();
    let location = match sizes
        .iter()
        .position(|this_size| this_size.0 == size && this_size.1 == transient)
    {
        Some(location) => location,
        None => {
            sizes.push((size, transient, 0, 0));
            sizes.len() - 1
        }
    };
    let record = &mut sizes[location];
    record.2 += 1;
    let say = record.3 < SAID_PER_SIZE && everything < SAID_IN_ALL;
    record.3 += u32::from(say);
    say
}

/// A bind's constant view in the heap view (`size` bytes at `address`)
/// that its stage reads (`place`: the stage, the table's root parameter,
/// the view's dword in the table) up to byte `end` at offsets fixed in its
/// code and `computed` times at offsets the code computes
/// (`velo_shader::emit::HostShader::constant_reads`): counted, and said
/// once per place if a read can pass the size. `program` names the stage.
pub(crate) fn read_past(
    place: (usize, u8, u32),
    address: u64,
    size: u32,
    end: u32,
    computed: u32,
    program: impl FnOnce() -> String,
) {
    PAST[0].fetch_add(1, Relaxed);
    let past = end > size;
    let past_room = end > size.next_multiple_of(256);
    PAST[1].fetch_add(u64::from(past), Relaxed);
    PAST[2].fetch_add(u64::from(past_room), Relaxed);
    PAST[3].fetch_add(u64::from(computed != 0), Relaxed);
    if !past && computed == 0 {
        return;
    }
    let which = usize::from(!past);
    {
        let mut said = PAST_SAID[which]
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if said.len() >= PAST_SAID_MOST[which] || said.contains(&place) {
            return;
        }
        said.push(place);
    }
    tracing::debug!(
        "table constants: a stage reads them in the heap view at offsets that can pass their size: program {} table \
         s{}+{}, {size} bytes at {address:#x} ({} 256 bytes), read to byte {end} at fixed offsets{}, {computed} reads \
         at offsets the code computes",
        program(),
        place.1,
        place.2,
        if address.is_multiple_of(256) {
            "on"
        } else {
            "off"
        },
        if past_room {
            " (past the room on 256 bytes)"
        } else if past {
            " (past the size)"
        } else {
            ""
        },
    );
}

/// The report's line, per frame.
pub(crate) fn line(frames: f64) {
    let c: Vec<u64> = COUNTS.iter().map(|total| total.swap(0, Relaxed)).collect();
    let f = |number: usize| c[number] as f64 / frames;
    let mut sizes = SIZES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    sizes.sort_unstable_by_key(|this_size| Reverse(this_size.2));
    let by_size: Vec<String> = sizes
        .iter()
        .take(16)
        .map(|&(size, transient, item, _)| {
            format!(
                "{item} of {size} bytes {}",
                if transient {
                    "in the transient pool"
                } else {
                    "elsewhere"
                }
            )
        })
        .collect();
    tracing::debug!(
        "  constants read in the heap view, their bytes at the list's submission against those when it has run, per \
         frame: {:.0} ranges compared, {:.0} not read; {:.2} differ in the transient pool, {:.2} elsewhere ({:.2} of \
         both off 256 bytes, {:.0} bytes); {:.2} lists with one; since the last line {} frames with such a list; \
         ranges that differ since the start, by size: {}",
        f(at::COMPARED),
        f(at::NOT_READ),
        f(at::DIFFERENT_TRANSIENT),
        f(at::DIFFERENT_ELSEWHERE),
        f(at::DIFFERENT_OFF_256),
        f(at::DIFFERENT_BYTES),
        f(at::LISTS),
        c[at::FRAMES],
        if by_size.is_empty() {
            "none".to_owned()
        } else {
            by_size.join(", ")
        },
    );
    let p: Vec<f64> = PAST
        .iter()
        .map(|this_past| this_past.swap(0, Relaxed) as f64 / frames)
        .collect();
    tracing::debug!(
        "  constant views in the heap view that binds' stages read, per frame: {:.0}; read at fixed offsets past \
         their size {:.1}, {:.1} of them past their room on 256 bytes; read at offsets the code computes {:.1}; \
         places said since the start: {} read past their size, {} read at computed offsets only",
        p[0],
        p[1],
        p[2],
        p[3],
        PAST_SAID[0].lock().unwrap_or_else(|e| e.into_inner()).len(),
        PAST_SAID[1].lock().unwrap_or_else(|e| e.into_inner()).len(),
    );
}
