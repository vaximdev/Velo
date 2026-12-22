//! The order of the title's render-side water disturbers against their
//! per-frame rotation, build 1.0.2.1 only: `VELO_WATER_DISTURBER_ORDER`
//! (on by default, `=0` kill-switch, read once at start). With it on, foam and ripples on
//! small water bodies stop dropping out and doubling from frame to frame.
//! Any other build, or any checked byte that differs, places nothing.
//!
//! **What goes wrong.** The title keeps its water disturbers in two
//! managers (A at `0xA4DC080`, B `0x220760` above it), each with two
//! banks of records and a selector (a 0/1 toggle) naming the bank writers
//! append to; readers use the other one. Writers append through `0xED0890`,
//! reached from the router's tail jump at `0xED06AA`. Once a frame a job
//! worker rotates both managers (`0x395990`, through the thunk at
//! `0x395980`, some milliseconds after the engine's frame swap `0x8DE430`):
//! it flips both selectors and empties the new write banks, and returns
//! still holding both managers' locks, which the title releases later. The
//! render-side water pass (the call at `0xA8DE37` inside `0xA8DDE0`, which
//! submits through `0x8E0B50` at `0xAA453B`, `0xAA49ED` and `0xAA4B0A`) runs
//! on a recording thread before or after that rotation with nothing ordering
//! the two. Two things then break:
//!
//! 1. A pass that runs before its frame's rotation appends into the
//!    generation that is about to be published with the previous frame's
//!    records: that generation holds two frames, the next none.
//! 2. Inside one water pass the title reads the published bank's record
//!    count (`0x62B420`) once under the manager's lock (`0x62AEF0`) and then
//!    again at seven sites without it. A rotation between the reads hands
//!    the later ones another bank's count.
//!
//! **What this does.** (1) Records the water pass submits are copied (the
//! `0xB0` bytes `0xED0890` reads) into a per-thread set instead of being
//! appended. When the pass returns the set is committed under both
//! managers' locks, taken with the title's own lock routine in the order
//! the rotation takes them (A, then B): appended at once if its frame's
//! rotation has run and the current generation holds no other pass's set,
//! else kept (one set) and appended when the next rotation returns, while
//! it still holds both locks, so no newer set can overtake it. Every record
//! still goes through the title's own `0xED0890`, which accepts or refuses
//! it as it always does. (2) Inside `0xA8DDE0`, the count read under the
//! lock is kept per manager on the thread, and the unlocked reads after it
//! get that count. Outside the pass, or before its locked read, the title's
//! own count is returned.
//!
//! `VELO_WATER_DISTURBER_ORDER=probe` changes nothing: it places the same
//! hooks, lets every record and count take the title's path, and counts how
//! passes fall around rotations (generations closed with no pass or more
//! than one) and how often the unlocked count reads differ from the locked
//! one, so the race can be measured on any machine with the fix off.
//!
//! **Fallbacks, each counted on the `water order:` line (every 150 frame
//! swaps when a count changed).** The first record past `SET_CAP` (128) commits
//! the set as it stands (in order, under both locks) and leaves the rest of
//! the pass to the title. Sets before the first rotation, while rotations
//! have stopped (two swaps without one: loads, pauses), or while a set
//! already waits are appended at once, as the title would; a waiting set
//! found by a stall is appended first. A waiting set whose rotation came
//! late is still appended into the bank it opens, and one met by a rotation
//! that did not flip both selectors (something else rotated) is appended
//! there without claiming the generation. Lock ownership or reentry that
//! does not match the title's protocol, or a panic in a hook, turns the
//! switch off for the run, after which everything takes the title's path; a
//! set still waiting then is counted as dropped.
//!
//! Host-side ordering of the title's own code: no GDK counterpart.
//!
//! On by default for build 1.0.2.1; set `VELO_WATER_DISTURBER_ORDER=0` to
//! disable or `=probe` to measure the title's native ordering without modifying it.

use std::cell::Cell;
use std::env;
use std::marker::PhantomData;
use std::mem;
use std::ops::DerefMut;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::slice;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize};
use std::sync::{Mutex, MutexGuard, TryLockError};
use velo_loader::DetourError;

/// BLAKE3 of build 1.0.2.1's image, the only build the offsets below describe.
const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SWITCH: &str = "VELO_WATER_DISTURBER_ORDER";
/// The switch's words: the usual on and off words, and `probe`.
const WORDS: [&str; 9] = ["1", "on", "true", "yes", "0", "off", "false", "no", "probe"];

/// The two disturber managers, and offsets in each.
const MANAGERS: [usize; 2] = [0xa4dc080, 0xa6fc7e0];
/// The manager's guest lock: a 64-bit word whose high half is the owner's id.
const LOCK: usize = 0x40;
/// Which bank writers append to (0 or 1; readers use the other).
const SELECTOR: usize = 0x9d310;
/// Bank headers: capacity (u32) then count (u32), bank 0 and bank 1.
const BANKS: [usize; 2] = [0x2d2f0, 0x65300];
/// Bytes of a submitted record that `0xED0890` reads (its highest read is a
/// qword at `0xA0`).
const RECORD: usize = 0xb0;
/// Records one water pass may hold back; the first one past it commits the
/// set as it stands and the rest of the pass takes the title's path.
const SET_CAP: usize = 128;
/// In the title's thread-local block: the id its lock routine writes as the owner.
const GUEST_ID: usize = 0x1454;
/// Rotations are taken to have stopped once this many swaps pass without one.
const STALL_SWAPS: u64 = 2;
/// Frame swaps between two looks at the counts for the log line.
const LOG_EVERY_SWAPS: u64 = 150;

// The fields are read as atomics: each must sit at its size's alignment
// (the image base is page aligned, so the offsets carry it).
const _: () = {
    let mut i = 0;
    while i < MANAGERS.len() {
        assert!((MANAGERS[i] + LOCK).is_multiple_of(8));
        assert!((MANAGERS[i] + SELECTOR).is_multiple_of(4));
        assert!((MANAGERS[i] + BANKS[0] + 4).is_multiple_of(4));
        assert!((MANAGERS[i] + BANKS[1] + 4).is_multiple_of(4));
        i += 1;
    }
    assert!(GUEST_ID.is_multiple_of(4));
};

const PASS_FN: usize = 0x2623bd0;
const SUBMIT_FN: usize = 0x8e0b50;
const APPEND_FN: usize = 0xed0890;
const ROTATE_FN: usize = 0x395990;
const SWAP_FN: usize = 0x8de430;
const LOCK_FN: usize = 0x4b40;
const UNLOCK_FN: usize = 0x4d9dab0;
/// The water pass's caller, hooked whole: `push rbx; sub rsp, 20h`, no
/// RIP-relative operand. Its one argument is an integer in `ecx`.
const WATER_PASS_OUTER_FN: usize = 0xa8dde0;
const WATER_PASS_DISPLACED: [u8; 5] = [0x53, 0x48, 0x83, 0xec, 0x20];
/// The published bank's record count, `count(manager) -> i32`.
const COUNT_FN: usize = 0x62b420;
const COUNT_PROLOGUE: [u8; 9] = [0x56, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xce];

/// A five-byte direct call (`E8`) or jump (`E9`) of the title's that a hook
/// takes over: where it is, its bytes, and the function they reach.
#[derive(Clone, Copy, Debug)]
struct Site {
    at: usize,
    bytes: [u8; 5],
    to: usize,
}

impl Site {
    /// Where the branch's 32-bit displacement takes it.
    const fn decoded(&self) -> usize {
        let this_bytes = self.bytes;
        let relative =
            i32::from_le_bytes([this_bytes[1], this_bytes[2], this_bytes[3], this_bytes[4]]);
        (self.at as i64 + 5 + relative as i64) as usize
    }
}

const fn call(location: usize, raw_bytes: [u8; 5], destination: usize) -> Site {
    Site {
        at: location,
        bytes: raw_bytes,
        to: destination,
    }
}

/// The water pass.
const PASS_SITE: Site = call(0xa8de37, [0xe8, 0x94, 0x5d, 0xb9, 0x01], PASS_FN);
/// The pass's three submissions.
const SUBMIT_SITES: [Site; 3] = [
    call(0xaa453b, [0xe8, 0x10, 0xc6, 0xe3, 0xff], SUBMIT_FN),
    call(0xaa49ed, [0xe8, 0x5e, 0xc1, 0xe3, 0xff], SUBMIT_FN),
    call(0xaa4b0a, [0xe8, 0x41, 0xc0, 0xe3, 0xff], SUBMIT_FN),
];
/// The engine's frame swap.
const SWAP_SITE: Site = call(0x8de424, [0xe8, 0x07, 0x00, 0x00, 0x00], SWAP_FN);
/// Tail jumps: the router's into the append (`rcx` manager, `rdx` record),
/// the thunk's into the rotation (`rcx` manager A).
const ROUTE_TAIL: Site = call(0xed06aa, [0xe9, 0xe1, 0x01, 0x00, 0x00], APPEND_FN);
const ROTATE_TAIL: Site = call(0x395984, [0xe9, 0x07, 0x00, 0x00, 0x00], ROTATE_FN);
/// The count read under the manager's lock (in `0x62AE70`).
const COUNT_LOCKED_SITE: Site = call(0x62aef0, [0xe8, 0x2b, 0x05, 0x00, 0x00], COUNT_FN);
/// The count reads without it.
const COUNT_UNLOCKED_SITES: [Site; 7] = [
    call(0x62ad32, [0xe8, 0xe9, 0x06, 0x00, 0x00], COUNT_FN),
    call(0x88cf4a, [0xe8, 0xd1, 0xe4, 0xd9, 0xff], COUNT_FN),
    call(0x1534db0, [0xe8, 0x6b, 0x66, 0x0f, 0xff], COUNT_FN),
    call(0xaa3aaa, [0xe8, 0x71, 0x79, 0xb8, 0xff], COUNT_FN),
    call(0x1fe3b4e, [0xe8, 0xcd, 0x78, 0x64, 0xfe], COUNT_FN),
    call(0xd30f0e, [0xe8, 0x0d, 0xa5, 0x8f, 0xff], COUNT_FN),
    call(0xd30fcf, [0xe8, 0x4c, 0xa4, 0x8f, 0xff], COUNT_FN),
];

/// Every site a hook takes over.
fn sites() -> impl Iterator<Item = Site> {
    [
        PASS_SITE,
        SWAP_SITE,
        ROUTE_TAIL,
        ROTATE_TAIL,
        COUNT_LOCKED_SITE,
    ]
    .into_iter()
    .chain(SUBMIT_SITES)
    .chain(COUNT_UNLOCKED_SITES)
}

/// The lock routine's `mov rax, gs:[0x58]` at `0x4b52`, which
/// `velo_loader::tls::redirect` rewrites to `call thunk; nop4` whenever the
/// title image gets a nonzero TLS index.
const LOCK_TLS_LOAD_AT: usize = 0x4b52;
const LOCK_TLS_LOAD_RAW: [u8; 9] = [0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00];
const LOCK_TLS_LOAD_NOP4: [u8; 4] = [0x0f, 0x1f, 0x40, 0x00];

fn tls_load_matches(raw_bytes: &[u8], redirected: bool) -> bool {
    if redirected {
        raw_bytes.len() == LOCK_TLS_LOAD_RAW.len()
            && raw_bytes[0] == 0xe8
            && raw_bytes[5..9] == LOCK_TLS_LOAD_NOP4
    } else {
        raw_bytes == LOCK_TLS_LOAD_RAW
    }
}

/// The title's code that the offsets above describe, compared before
/// anything is written.
const VERIFY: [(usize, &[u8], &str); 16] = [
    (
        0x395980,
        &[0x48, 0x8b, 0x49, 0x38],
        "the rotation thunk's manager A",
    ),
    (
        ROTATE_FN,
        &[
            0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xce, 0x48, 0x83, 0xc1, 0x40,
        ],
        "the rotation's lock of A",
    ),
    (
        0x3959b2,
        &[0x48, 0x8d, 0xbe, 0x60, 0x07, 0x22, 0x00],
        "the rotation's B = A + 0x220760",
    ),
    (
        0x3959e0,
        &[0x8b, 0x81, 0x10, 0xd3, 0x09, 0x00],
        "the selector flip",
    ),
    (
        0x395a15,
        &[0x48, 0x69, 0xc0, 0x10, 0x80, 0x03, 0x00],
        "the bank stride",
    ),
    (
        0x395a1c,
        &[
            0x48, 0xc7, 0x84, 0x06, 0xf0, 0xd2, 0x02, 0x00, 0x00, 0x04, 0x00, 0x00,
        ],
        "the new write bank's reset",
    ),
    (
        0x395a30,
        &[
            0x89, 0xc8, 0xc1, 0xe9, 0x1f, 0x01, 0xc1, 0x83, 0xe1, 0xfe, 0x29, 0xc8, 0xc3,
        ],
        "the bank of a selector",
    ),
    (
        0xed08fb,
        &[0x48, 0x8d, 0x71, 0x40],
        "the append's lock at +0x40",
    ),
    (
        0xed0921,
        &[0x42, 0x8b, 0x84, 0x37, 0xf4, 0xd2, 0x02, 0x00],
        "the append's count at +4",
    ),
    (
        0xed0a40,
        &[
            0x8b, 0x48, 0x04, 0x8d, 0x51, 0x01, 0x48, 0x69, 0xc9, 0xe0, 0x00, 0x00, 0x00, 0x89,
            0x50, 0x04,
        ],
        "the append's count increment",
    ),
    (
        LOCK_FN,
        &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
        "the lock routine",
    ),
    (
        0x4b5b,
        &[
            0x48, 0x89, 0xce, 0x48, 0x8b, 0x00, 0x8b, 0xb8, 0x54, 0x14, 0x00, 0x00,
        ],
        "the lock's owner id at TLS +0x1454",
    ),
    (
        0x4b70,
        &[0x48, 0x89, 0xd8, 0x48, 0xc1, 0xe8, 0x20, 0x39, 0xc7],
        "the lock owner in the high half",
    ),
    (
        UNLOCK_FN,
        &[0x48, 0x8b, 0x01, 0xff, 0x49, 0x10, 0x75, 0x2a],
        "the unlock routine",
    ),
    (COUNT_FN, &COUNT_PROLOGUE, "the count routine"),
    (
        WATER_PASS_OUTER_FN,
        &WATER_PASS_DISPLACED,
        "the water pass's caller",
    ),
];

// ---------------------------------------------------------------------------
// The switch.

/// What the switch asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Mode {
    Off = 0,
    /// Order the writes and hold the counts steady.
    On = 1,
    /// Change nothing; count how the race falls.
    Probe = 2,
}

/// The mode a switch word names: an off word is [`Mode::Off`], `probe` is
/// [`Mode::Probe`], anything else (unset, empty, or an on word) is [`Mode::On`].
fn mode_of(data_word: Option<&str>) -> Mode {
    let Some(data_word) = data_word.map(str::trim) else {
        return Mode::On;
    };
    if data_word.eq_ignore_ascii_case("probe") {
        Mode::Probe
    } else if ["0", "off", "false", "no"]
        .iter()
        .any(|off| data_word.eq_ignore_ascii_case(off))
    {
        Mode::Off
    } else {
        Mode::On
    }
}

/// The mode the environment asks for (warns on a value none of [`WORDS`]).
fn asked_mode() -> Mode {
    let Some(value) = env::var_os(SWITCH) else {
        return Mode::On;
    };
    let data_word = value.to_str().map(str::trim);
    if !data_word
        .is_some_and(|w| w.is_empty() || WORDS.iter().any(|valid| w.eq_ignore_ascii_case(valid)))
    {
        tracing::warn!(
            "water order: unrecognized value for {SWITCH}; expected 1, on, true, yes, 0, off, false, no, or probe (defaulting to on)"
        );
    }
    mode_of(data_word)
}

// ---------------------------------------------------------------------------
// The writers' order, free of guest memory (unit-tested below).

/// What a pass's set does when the pass returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// Append now: the current generation is this pass's.
    Now,
    /// Keep it; append when the next rotation returns.
    Defer,
    /// Append now, as the title would.
    Native(Why),
    /// Rotations have stopped: append now, as the title would, after the
    /// waiting set when there was one (`flush_waiting`).
    Stalled { flush_waiting: bool },
}

/// Why a set takes the title's own order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// Before the first rotation.
    Unsynced,
    /// The set passed [`SET_CAP`] and was committed during the pass.
    Overflow,
    /// Another pass's set is already waiting.
    Extra,
    /// The switch went off while the pass ran.
    Off,
}

/// What a rotation's return does with the waiting set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rotated {
    Idle,
    /// Append the waiting set: it owns the generation this rotation opened.
    Replay,
    /// As [`Rotated::Replay`], for a rotation that came more than one swap
    /// after the set's pass began.
    ReplayStale,
    /// The selectors did not both flip (something else rotated): append the
    /// waiting set into the bank now open, without claiming the generation.
    FlushForeign,
}

/// What an overflow write inside a pass does under both managers' locks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OverflowWrite {
    /// The rotation count (generation) receiving this write.
    generation: u64,
    /// Rotations had stopped while an older set waited: append that
    /// waiting set before this pass's records.
    flush_waiting: bool,
}

/// The set that waits for the next rotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Waiting {
    pass: u64,
    /// Swap count when its pass began.
    began: u64,
}

/// One generation per rotation; at most one pass's set in each; at most
/// one set waiting.
#[derive(Debug)]
struct Ledger {
    rotations: u64,
    /// Swap count at the last rotation.
    rotated_at: u64,
    /// The pass that owns the current generation (0: none).
    owner: u64,
    waiting: Option<Waiting>,
    selectors: [u32; 2],
}

impl Ledger {
    const fn new() -> Self {
        Self {
            rotations: 0,
            rotated_at: 0,
            owner: 0,
            waiting: None,
            selectors: [0; 2],
        }
    }

    /// An overflowing pass is about to append directly into the bank now
    /// open at swap count `swaps`. If rotations have stopped while an older
    /// set waits, drains that waiter so it is appended before the new pass's
    /// records. Claims ownership of the current generation when it is live
    /// and unowned, and reports the generation that receives the write.
    fn overflow_write(&mut self, pass: u64, swaps: u64) -> OverflowWrite {
        if self.rotations == 0 {
            return OverflowWrite {
                generation: 0,
                flush_waiting: false,
            };
        }
        if swaps >= self.rotated_at.saturating_add(STALL_SWAPS) {
            self.owner = 0;
            return OverflowWrite {
                generation: self.rotations,
                flush_waiting: self.waiting.take().is_some(),
            };
        }
        if self.owner == 0 {
            self.owner = pass;
        }
        OverflowWrite {
            generation: self.rotations,
            flush_waiting: false,
        }
    }

    /// Pass `pass`, begun at swap count `began`, has returned at swap count
    /// `swaps` with a set (`overflow_gen`: when the pass overflowed and
    /// committed during the pass, the last generation that received a write).
    fn pass_end(&mut self, pass: u64, began: u64, swaps: u64, overflow_gen: Option<u64>) -> End {
        if self.rotations == 0 {
            return End::Native(Why::Unsynced);
        }
        if swaps >= self.rotated_at.saturating_add(STALL_SWAPS) {
            self.owner = 0;
            return End::Stalled {
                flush_waiting: self.waiting.take().is_some(),
            };
        }
        if let Some(stored) = overflow_gen {
            if stored == self.rotations && self.owner == 0 {
                self.owner = pass;
            }
            return End::Native(Why::Overflow);
        }
        // A pass that began before its swap interval's rotation belongs to
        // the generation that rotation opens, never to the one still
        // current, even when that one is empty (else an early pass followed
        // by a late one leaves a generation empty).
        let early = self.rotated_at < began;
        if !early && (self.owner == 0 || self.owner == pass) {
            self.owner = pass;
            return End::Now;
        }
        if self.waiting.is_none() {
            self.waiting = Some(Waiting { pass, began });
            return End::Defer;
        }
        End::Native(Why::Extra)
    }

    /// The rotation has run at swap count `swaps`, leaving `selectors`.
    fn rotated(&mut self, swaps: u64, selectors: [u32; 2]) -> Rotated {
        let first = self.rotations == 0;
        let flipped =
            selectors[0] == self.selectors[0] ^ 1 && selectors[1] == self.selectors[1] ^ 1;
        self.rotations = self.rotations.saturating_add(1);
        self.rotated_at = swaps;
        self.selectors = selectors;
        self.owner = 0;
        let Some(waiting) = self.waiting.take() else {
            return Rotated::Idle;
        };
        if !first && !flipped {
            return Rotated::FlushForeign;
        }
        self.owner = waiting.pass;
        if swaps > waiting.began.saturating_add(1) {
            Rotated::ReplayStale
        } else {
            Rotated::Replay
        }
    }
}

// ---------------------------------------------------------------------------
// The probe's measure of the title's own order (unit-tested below).

/// Snapshot captured when a probed water pass begins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ProbeOpen {
    /// Generation (`ProbeLedger::rotations`) active when the pass began; `0`
    /// means before the first rotation.
    generation: u64,
    /// Whether the pass began before its swap's rotation (`rotated_at < began`).
    early: bool,
}

/// How the passes fell around the rotations, in the title's own order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ProbeLedger {
    rotations: u64,
    rotated_at: u64,
    /// Passes that began in the current generation.
    passes_here: u64,
    passes: u64,
    records: u64,
    /// Non-split passes after their frame's rotation (the fix appends these at once).
    late: u64,
    /// Non-split passes before it (the fix holds these back).
    early: u64,
    /// Passes a rotation ran in the middle of.
    split: u64,
    /// Generations closed by a rotation one swap after the last.
    closed: u64,
    /// Of those, the ones where no pass or more than one began.
    anomalous: u64,
}

impl ProbeLedger {
    const fn new() -> Self {
        Self {
            rotations: 0,
            rotated_at: 0,
            passes_here: 0,
            passes: 0,
            records: 0,
            late: 0,
            early: 0,
            split: 0,
            closed: 0,
            anomalous: 0,
        }
    }

    /// A pass has begun at swap count `began`: counts it once in the
    /// generation it opened in so a rotation mid-pass does not leave that
    /// generation empty and double-count the next one, and records whether it
    /// began before its swap's rotation.
    fn pass_begin(&mut self, began: u64) -> ProbeOpen {
        if self.rotations == 0 {
            return ProbeOpen::default();
        }
        self.passes_here = self.passes_here.saturating_add(1);
        ProbeOpen {
            generation: self.rotations,
            early: self.rotated_at < began,
        }
    }

    /// The pass described by `opened` has returned after submitting `records`.
    fn pass_end(&mut self, opened: ProbeOpen, records: u64) {
        self.passes = self.passes.saturating_add(1);
        self.records = self.records.saturating_add(records);
        if opened.generation == 0 {
            return;
        }
        if opened.generation != self.rotations {
            self.split = self.split.saturating_add(1);
        } else if opened.early {
            self.early = self.early.saturating_add(1);
        } else {
            self.late = self.late.saturating_add(1);
        }
    }

    /// The rotation has run at swap count `swaps`.
    fn rotated(&mut self, swaps: u64) {
        if self.rotations != 0 && swaps == self.rotated_at.saturating_add(1) {
            self.closed = self.closed.saturating_add(1);
            if self.passes_here != 1 {
                self.anomalous = self.anomalous.saturating_add(1);
            }
        }
        self.rotations = self.rotations.saturating_add(1);
        self.rotated_at = swaps;
        self.passes_here = 0;
    }
}

// ---------------------------------------------------------------------------
// The readers' counts, free of guest memory (unit-tested below).

/// One of the two disturber managers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Manager {
    A = 0,
    B = 1,
}

impl Manager {
    const BOTH: [Manager; 2] = [Manager::A, Manager::B];

    fn index(self) -> usize {
        self as usize
    }
}

/// The counts one thread's water pass has read under each manager's lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReaderCache {
    /// A water pass is running on this thread.
    active: bool,
    staged: [Option<i32>; 2],
}

/// What an unlocked count read gives back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Read {
    value: i32,
    /// The pass had read this manager's count under its lock.
    hit: bool,
    /// ... and the title's count has changed since.
    tear: bool,
}

impl ReaderCache {
    const IDLE: Self = Self {
        active: false,
        staged: [None; 2],
    };
    const ENTERED: Self = Self {
        active: true,
        staged: [None; 2],
    };

    /// The count read under `manager`'s lock; a later one replaces it.
    fn record(&mut self, manager: Manager, total: i32) {
        if self.active {
            self.staged[manager.index()] = Some(total);
        }
    }

    /// An unlocked read of `manager`'s count that found `live`: the count
    /// read under the lock when there is one and `substitute` asks for it,
    /// else `live`.
    fn resolve(&self, manager: Manager, alive: i32, substitute: bool) -> Read {
        match self.staged[manager.index()] {
            Some(staged) if self.active => Read {
                value: if substitute { staged } else { alive },
                hit: true,
                tear: alive != staged,
            },
            _ => Read {
                value: alive,
                hit: false,
                tear: false,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Counters (read by the log line).

#[derive(Clone, Copy, Debug)]
#[repr(usize)]
enum Count {
    /// Pass sets ended under the locks.
    Sets,
    /// Records committed through the title's append.
    Records,
    /// Records the title's append refused (its bank was full).
    Rejected,
    Now,
    Deferred,
    /// Waiting sets appended at their rotation.
    Replayed,
    /// Waiting sets appended early: before a stalled pass's or by a foreign rotation.
    Recovered,
    Unsynced,
    Stalled,
    Overflow,
    Extra,
    /// Sets ended after the switch went off.
    AfterOff,
    Stale,
    Foreign,
    /// Waiting sets left when the switch went off (at most one).
    Dropped,
    ReaderHits,
    ReaderTears,
    /// Probe hook events skipped because `PROBE` was held on another thread.
    ProbeSkipped,
    Len,
}

/// A counter on a cache line of its own: they are written from several threads.
#[repr(align(64))]
struct Slot(AtomicU64);

static COUNTS: [Slot; Count::Len as usize] =
    [const { Slot(AtomicU64::new(0)) }; Count::Len as usize];

fn bump(total: Count) {
    bump_by(total, 1);
}

fn bump_by(total: Count, number: u64) {
    COUNTS[total as usize].0.fetch_add(number, Relaxed);
}

fn counted(total: Count) -> u64 {
    COUNTS[total as usize].0.load(Relaxed)
}

// ---------------------------------------------------------------------------
// Guest side.

/// The title image's base; stored before the first hook is placed.
static BASE: AtomicUsize = AtomicUsize::new(0);
static MODE: AtomicU8 = AtomicU8::new(Mode::Off as u8);
/// The water pass's caller as it was, for its detour.
static WATER_PASS_ORIG: AtomicUsize = AtomicUsize::new(0);
static PASSES: AtomicU64 = AtomicU64::new(0);
/// Frame swaps so far: a count compared between threads, which publishes
/// no data, so every access is `Relaxed`.
static SWAPS: AtomicU64 = AtomicU64::new(0);
static PROBE: Mutex<ProbeLedger> = Mutex::new(ProbeLedger::new());

/// A copy of one submitted record. The title's append reads it with
/// aligned 16-byte loads, so it is 16-byte aligned.
#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct Record([u8; RECORD]);

struct Entry {
    manager: Manager,
    record: Record,
}

const _: () = assert!(mem::align_of::<Record>() == 16);
const _: () = assert!(std::mem::offset_of!(Entry, record).is_multiple_of(16));

/// One pass's records, in submission order.
struct Set {
    pass: u64,
    began: u64,
    /// The set passed [`SET_CAP`] and was committed during the pass.
    overflow: bool,
    /// The last generation that received an overflow write during this pass.
    written_gen: Option<u64>,
    /// Never grows past [`SET_CAP`]: allocated once per buffer.
    entries: Vec<Entry>,
}

impl Set {
    fn new() -> Box<Self> {
        Box::new(Self {
            pass: 0,
            began: 0,
            overflow: false,
            written_gen: None,
            entries: Vec::with_capacity(SET_CAP),
        })
    }

    fn reset(&mut self, pass: u64, began: u64) {
        self.pass = pass;
        self.began = began;
        self.overflow = false;
        self.written_gen = None;
        self.entries.clear();
    }
}

thread_local! {
    /// The set of the pass open on this thread; taken out of the cell
    /// whenever it is worked on, so no reference into the cell lives across
    /// a call into the title.
    static STAGE: Cell<Option<Box<Set>>> = const { Cell::new(None) };
    /// A water pass is open on this thread.
    static OPEN: Cell<bool> = const { Cell::new(false) };
    /// The record the water pass is submitting on this thread right now.
    static INPUT: Cell<usize> = const { Cell::new(0) };
    /// Records the open pass submitted (the probe).
    static PROBE_RECORDS: Cell<u64> = const { Cell::new(0) };
    static READER_CACHE: Cell<ReaderCache> = const { Cell::new(ReaderCache::IDLE) };
}

/// The ledger and the buffer of the one waiting set, touched only by a
/// thread that owns both managers' guest locks.
struct State {
    ledger: Ledger,
    /// The waiting set while the ledger has one; otherwise an empty buffer.
    spare: Option<Box<Set>>,
}

/// Whether a guarded state currently holds a waiting pass set.
trait HasWaiting {
    fn has_waiting(&self) -> bool;
}

impl HasWaiting for State {
    fn has_waiting(&self) -> bool {
        self.ledger.waiting.is_some()
    }
}

/// Status bits in [`SharedGate::status`]: one byte gives `active`, `waiting`,
/// and `drop_counted` a single atomic modification order (no `SeqCst` Dekker
/// pair across separate flags).
const BIT_ACTIVE: u8 = 1 << 0;
const BIT_WAITING: u8 = 1 << 1;
const BIT_DROP_COUNTED: u8 = 1 << 2;

/// Atomic status word abstracted so `loom` can model the guard and latch-off
/// protocol against the exact code production runs.
trait GateStatus {
    fn load_acq(&self) -> u8;
    fn fetch_update_acqrel(&self, f: impl FnMut(u8) -> Option<u8>) -> Result<u8, u8>;
}

impl GateStatus for AtomicU8 {
    fn load_acq(&self) -> u8 {
        self.load(Acquire)
    }

    fn fetch_update_acqrel(&self, callback: impl FnMut(u8) -> Option<u8>) -> Result<u8, u8> {
        self.fetch_update(AcqRel, Acquire, callback)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LockFail {
    WouldBlock,
    Poisoned,
}

/// Non-blocking mutex operations abstracted so `loom` can model `try_lock`
/// exclusion, drop publication, and latch-off interleavings.
trait GateMutex<T> {
    type Guard<'a>: DerefMut<Target = T>
    where
        Self: 'a,
        T: 'a;

    fn try_acquire(&self) -> Result<Self::Guard<'_>, LockFail>;
}

impl<T> GateMutex<T> for Mutex<T> {
    type Guard<'a>
        = MutexGuard<'a, T>
    where
        T: 'a;

    fn try_acquire(&self) -> Result<Self::Guard<'_>, LockFail> {
        self.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => LockFail::WouldBlock,
            TryLockError::Poisoned(_) => LockFail::Poisoned,
        })
    }
}

/// Side effects fired at most once when the gate latches off or detects a
/// waiting set left behind after latch-off.
trait GateSink {
    fn on_latch_off(&self, why: &str);
    fn on_dropped(&self);
}

struct ProdSink;

impl GateSink for ProdSink {
    fn on_latch_off(&self, why: &str) {
        tracing::warn!(
            "water order: {why}; off for the rest of this run, every water disturber takes the title's own path (said once)"
        );
    }

    fn on_dropped(&self) {
        bump(Count::Dropped);
        tracing::warn!(
            "water order: one held set of water disturbers was dropped when the switch went off; that frame may miss its ripples (said once)"
        );
    }
}

/// Win32-free synchronization gate for the shared water-order state.
///
/// Exclusive access comes from `M::try_acquire` (non-blocking `Mutex::try_lock`,
/// never waiting and never aliasing, with no `unsafe`). Lock order is always
/// title manager locks (A, then B) -> `SHARED` (non-blocking), and callers
/// drop the guard before invoking any title append.
struct SharedGate<T: HasWaiting, W: GateStatus, M: GateMutex<T>, S: GateSink> {
    state: M,
    /// Bitmask of `BIT_ACTIVE`, `BIT_WAITING`, and `BIT_DROP_COUNTED`.
    status: W,
    sink: S,
    _marker: PhantomData<fn() -> T>,
}

impl SharedGate<State, AtomicU8, Mutex<State>, ProdSink> {
    const fn new_prod() -> Self {
        Self {
            state: Mutex::new(State {
                ledger: Ledger::new(),
                spare: None,
            }),
            status: AtomicU8::new(0),
            sink: ProdSink,
            _marker: PhantomData,
        }
    }

    /// Returns an emptied buffer to `spare` for reuse without blocking.
    fn try_return_spare(&self, spare: Box<Set>) {
        if let Ok(mut lock_guard) = self.state.try_acquire()
            && lock_guard.spare.is_none()
        {
            lock_guard.spare = Some(spare);
        }
    }
}

impl<T: HasWaiting, W: GateStatus, M: GateMutex<T>, S: GateSink> SharedGate<T, W, M, S> {
    #[cfg(test)]
    fn new(current_state: M, status: W, sink: S) -> Self {
        Self {
            state: current_state,
            status,
            sink,
            _marker: PhantomData,
        }
    }

    /// Acquire: pairs with `activate` and `latch_off`'s AcqRel RMWs on `status`.
    fn is_active(&self) -> bool {
        (self.status.load_acq() & BIT_ACTIVE) != 0
    }

    /// AcqRel: publishes `BASE`, `MODE`, and installed hooks to hook threads.
    fn activate(&self) {
        let _ = self
            .status
            .fetch_update_acqrel(|current| Some(current | BIT_ACTIVE));
    }

    /// Exclusive guard when the calling thread owns both managers' guest locks
    /// (`owns_locks`) and no other guard is out; otherwise turns the switch off
    /// for the run.
    fn enter(&self, owns_locks: bool) -> Option<SharedGuard<'_, T, W, M, S>> {
        if !owns_locks {
            self.latch_off("the title's manager locks are not held as verified");
            return None;
        }
        match self.state.try_acquire() {
            Ok(lock_guard) => Some(SharedGuard {
                gate: self,
                guard: lock_guard,
                _not_send: PhantomData,
            }),
            Err(LockFail::WouldBlock) => {
                self.latch_off("its shared state was entered twice");
                None
            }
            Err(LockFail::Poisoned) => {
                self.latch_off("its shared state was poisoned by a panicked hook");
                None
            }
        }
    }

    /// Turns the switch off for the rest of the run (said once) and counts a
    /// waiting set left behind (once), serialized with `SharedGuard::drop` in
    /// `status`'s single modification order.
    fn latch_off(&self, reason: &str) {
        let mut latched_now = false;
        let mut counted_now = false;
        // AcqRel: pairs with `SharedGuard::drop`'s `fetch_update_acqrel` on
        // the same `status` word so `on_latch_off` and `on_dropped` each fire
        // at most once and a waiting set left at latch-off is never missed.
        let _ = self.status.fetch_update_acqrel(|current| {
            latched_now = (current & BIT_ACTIVE) != 0;
            let mut following = current & !BIT_ACTIVE;
            counted_now = (following & BIT_WAITING) != 0 && (following & BIT_DROP_COUNTED) == 0;
            if counted_now {
                following |= BIT_DROP_COUNTED;
            }
            Some(following)
        });
        if latched_now {
            self.sink.on_latch_off(reason);
        }
        if counted_now {
            self.sink.on_dropped();
        }
    }
}

/// Exclusive access to a [`SharedGate`]'s state.
struct SharedGuard<'a, T: HasWaiting, W: GateStatus, M: GateMutex<T>, S: GateSink> {
    gate: &'a SharedGate<T, W, M, S>,
    guard: M::Guard<'a>,
    /// The guard stays on the thread that owns the locks.
    _not_send: PhantomData<*const ()>,
}

impl<T: HasWaiting, W: GateStatus, M: GateMutex<T>, S: GateSink> SharedGuard<'_, T, W, M, S> {
    fn state(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T: HasWaiting, W: GateStatus, M: GateMutex<T>, S: GateSink> Drop
    for SharedGuard<'_, T, W, M, S>
{
    fn drop(&mut self) {
        let waiting = self.guard.has_waiting();
        let mut counted_now = false;
        // AcqRel: pairs with `latch_off`'s `fetch_update_acqrel` on `status`
        // while `self.guard` is still held, so no other holder can overwrite
        // `BIT_WAITING` before the mutex releases.
        let _ = self.gate.status.fetch_update_acqrel(|current| {
            let mut following = if waiting {
                current | BIT_WAITING
            } else {
                current & !BIT_WAITING
            };
            counted_now =
                waiting && (following & BIT_ACTIVE) == 0 && (following & BIT_DROP_COUNTED) == 0;
            if counted_now {
                following |= BIT_DROP_COUNTED;
            }
            Some(following)
        });
        if counted_now {
            self.gate.sink.on_dropped();
        }
        // `self.guard` drops next (mutex Release), publishing every write to `T`
        // to any subsequent `enter`.
    }
}

static SHARED: SharedGate<State, AtomicU8, Mutex<State>, ProdSink> = SharedGate::new_prod();
type Shared = SharedGuard<'static, State, AtomicU8, Mutex<State>, ProdSink>;

fn enter_shared(identifier: u32) -> Option<Shared> {
    SHARED.enter(owns(Manager::A, identifier) && owns(Manager::B, identifier))
}

fn latch_off(reason: &str) {
    SHARED.latch_off(reason);
}

/// Runs a hook's own logic without letting a panic unwind into the
/// title's frames; a panic turns the switch off for the run.
fn guarded<R>(callback: impl FnOnce() -> R) -> Option<R> {
    match catch_unwind(AssertUnwindSafe(callback)) {
        Ok(r) => Some(r),
        Err(_) => {
            latch_off("a hook panicked");
            None
        }
    }
}

type Title1 = unsafe extern "system" fn(usize) -> usize;
type Title2 = unsafe extern "system" fn(usize, usize) -> usize;
type Title4 = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
type CountFn = unsafe extern "system" fn(usize) -> i32;

fn base() -> usize {
    // Acquire: pairs with the Release store in `install`, made before any hook could run.
    BASE.load(Acquire)
}

fn manager(this_manager: Manager) -> usize {
    base() + MANAGERS[this_manager.index()]
}

/// Which manager `addr` is, if either.
fn manager_at(address: usize) -> Option<Manager> {
    Manager::BOTH
        .into_iter()
        .find(|&both| manager(both) == address)
}

fn lock_of(this_manager: Manager) -> usize {
    manager(this_manager) + LOCK
}

/// Calls the title function at `rva` with the argument registers a hook received.
fn call4(
    image_offset: usize,
    number: usize,
    this_number: usize,
    inner_number: usize,
    d: usize,
) -> usize {
    // SAFETY: `rva` is one of the title functions `checks` verified before
    // BASE was stored, called on the thread that reached the hook with the
    // registers it passed; none of them takes a vector or stack argument.
    unsafe {
        mem::transmute::<usize, Title4>(base() + image_offset)(number, this_number, inner_number, d)
    }
}

fn call1(image_offset: usize, number: usize) -> usize {
    // SAFETY: as `call4`; the lock and unlock routines take one argument.
    unsafe { mem::transmute::<usize, Title1>(base() + image_offset)(number) }
}

/// The title's append of `record` to manager `m`'s write bank.
fn append(number: usize, record: usize) -> usize {
    // SAFETY: as `call4`; the append reads only `rcx` (manager) and `rdx`
    // (record), and `record` points at a whole, 16-byte aligned copy.
    unsafe { mem::transmute::<usize, Title2>(base() + APPEND_FN)(number, record) }
}

/// The title's count of manager `m`'s published bank.
fn count_of(number: usize) -> i32 {
    // SAFETY: as `call4`; the count reads only `rcx`.
    unsafe { mem::transmute::<usize, CountFn>(base() + COUNT_FN)(number) }
}

fn load_u32(address: usize) -> u32 {
    // SAFETY: a 4-aligned field of the mapped image or of the title's
    // thread-local block (checked in `checks`); the title writes it from
    // other threads, so it is read as an atomic.
    unsafe { AtomicU32::from_ptr(address as *mut u32) }.load(Relaxed)
}

fn load_u64(address: usize) -> u64 {
    // SAFETY: as `load_u32`, 8-aligned (asserted on the offsets).
    unsafe { AtomicU64::from_ptr(address as *mut u64) }.load(Relaxed)
}

fn selector(this_manager: Manager) -> u32 {
    load_u32(manager(this_manager) + SELECTOR)
}

/// How many records manager `m`'s write bank holds.
fn write_count(this_manager: Manager) -> u32 {
    load_u32(manager(this_manager) + BANKS[(selector(this_manager) & 1) as usize] + 4)
}

/// The guest owner id of this thread, as the title's lock routine writes
/// it; 0 when this thread has no title TLS block (never owns a lock).
fn guest_id() -> u32 {
    velo_loader::title_tls_block().map_or(0, |block| load_u32(block + GUEST_ID))
}

/// The calling thread (guest id `id`) owns `m`'s lock.
fn owns(manager: Manager, identifier: u32) -> bool {
    identifier != 0
        && identifier != u32::MAX
        && (load_u64(lock_of(manager)) >> 32) as u32 == identifier
}

/// Both managers' guest locks, taken A then B (the order the rotation takes
/// them) through the title's own lock routine, and released B then A, also
/// when a panic unwinds.
struct TitleLocks(());

impl TitleLocks {
    fn take() -> Self {
        call1(LOCK_FN, lock_of(Manager::A));
        call1(LOCK_FN, lock_of(Manager::B));
        Self(())
    }
}

impl Drop for TitleLocks {
    fn drop(&mut self) {
        call1(UNLOCK_FN, lock_of(Manager::B));
        call1(UNLOCK_FN, lock_of(Manager::A));
    }
}

/// Appends one record through the title's own append; counts if the title
/// refused it. The caller owns both managers' locks.
fn append_checked(this_manager: Manager, record: usize) {
    let earlier = write_count(this_manager);
    append(manager(this_manager), record);
    if write_count(this_manager) == earlier {
        bump(Count::Rejected);
    }
}

/// Appends one overflowing record and counts it. The caller owns both locks.
fn commit_one(manager: Manager, record: usize) {
    append_checked(manager, record);
    bump(Count::Records);
}

/// Appends a set, in order, through the title's own append; counts what it
/// refused. The caller owns both managers' locks.
fn commit(set: &Set) {
    for entry in &set.entries {
        append_checked(entry.manager, entry.record.0.as_ptr() as usize);
    }
    bump_by(Count::Records, set.entries.len() as u64);
}

/// Appends a waiting set taken out of [`SHARED`], then returns its emptied
/// buffer to `spare` for reuse. The caller owns both guest locks and does not
/// hold `SHARED`.
fn flush_waiting_set(mut waiting: Box<Set>) {
    commit(&waiting);
    waiting.entries.clear();
    SHARED.try_return_spare(waiting);
}

fn emptied(mut set: Box<Set>) -> Box<Set> {
    set.entries.clear();
    set.overflow = false;
    set.written_gen = None;
    set
}

/// What a water pass opened on this thread; closing it clears `OPEN`.
struct OpenPass {
    mode: Mode,
    /// The probe's snapshot when the pass began.
    opened: ProbeOpen,
}

impl Drop for OpenPass {
    fn drop(&mut self) {
        OPEN.set(false);
    }
}

fn open_pass() -> Option<OpenPass> {
    if !SHARED.is_active() || OPEN.get() {
        return None;
    }
    let chosen_mode = mode();
    let pass = PASSES.fetch_add(1, Relaxed) + 1;
    let began = SWAPS.load(Relaxed);
    let opened = match chosen_mode {
        Mode::On => {
            let mut set = STAGE.try_with(Cell::take).ok()?.unwrap_or_else(Set::new);
            set.reset(pass, began);
            STAGE.try_with(|s| s.set(Some(set))).ok()?;
            ProbeOpen::default()
        }
        Mode::Probe => {
            PROBE_RECORDS.set(0);
            try_probe()?.pass_begin(began)
        }
        Mode::Off => return None,
    };
    OPEN.set(true);
    Some(OpenPass {
        mode: chosen_mode,
        opened,
    })
}

fn close_pass(open: OpenPass) {
    let (chosen_mode, opened) = (open.mode, open.opened);
    // OPEN is false from here: appends, ours included, take the title's path.
    drop(open);
    match chosen_mode {
        Mode::On => {
            let Ok(Some(set)) = STAGE.try_with(Cell::take) else {
                return;
            };
            let keep = if set.entries.is_empty() && !set.overflow {
                Some(set)
            } else {
                end(set)
            };
            let _ = STAGE.try_with(|s| s.set(keep));
        }
        Mode::Probe => {
            if SHARED.is_active()
                && let Some(mut p) = try_probe()
            {
                p.pass_end(opened, PROBE_RECORDS.get());
            }
        }
        Mode::Off => {}
    }
}

fn mode() -> Mode {
    match MODE.load(Relaxed) {
        1 => Mode::On,
        2 => Mode::Probe,
        _ => Mode::Off,
    }
}

/// Non-blocking acquisition of a probe ledger mutex: skips on contention so a
/// title thread never stalls, and recovers on advisory poisoning.
fn try_lock_probe(mutex: &Mutex<ProbeLedger>) -> Option<MutexGuard<'_, ProbeLedger>> {
    match mutex.try_lock() {
        Ok(lock_guard) => Some(lock_guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

fn try_probe() -> Option<MutexGuard<'static, ProbeLedger>> {
    match try_lock_probe(&PROBE) {
        Some(lock_guard) => Some(lock_guard),
        None => {
            bump(Count::ProbeSkipped);
            None
        }
    }
}

/// Commits the closed pass's `set` under both managers' locks as the ledger
/// decides; returns the buffer this thread keeps for its next pass (its
/// own, emptied, or the spare one when its set now waits).
fn end(set: Box<Set>) -> Option<Box<Set>> {
    let _locks = TitleLocks::take();
    let swaps = SWAPS.load(Relaxed);
    bump(Count::Sets);
    if set.overflow {
        bump(Count::Overflow);
    }
    let Some(mut shared) = enter_shared(guest_id()) else {
        // The lock protocol is not as verified (the switch is now off): the title's own path.
        commit(&set);
        return Some(emptied(set));
    };
    let finish = if SHARED.is_active() {
        shared
            .state()
            .ledger
            .pass_end(set.pass, set.began, swaps, set.written_gen)
    } else {
        End::Native(Why::Off)
    };
    let (to_flush, to_commit, keep) = match finish {
        End::Defer => {
            bump(Count::Deferred);
            (None, None, shared.state().spare.replace(set).map(emptied))
        }
        End::Stalled { flush_waiting } => {
            let waiting = flush_waiting.then(|| shared.state().spare.take()).flatten();
            (waiting, Some(set), None)
        }
        End::Now | End::Native(_) => (None, Some(set), None),
    };
    // Release the host mutex before calling into the title; `_locks` keeps
    // both guest managers serialized until `commit` returns.
    drop(shared);
    if let Some(waiting) = to_flush {
        flush_waiting_set(waiting);
        bump(Count::Recovered);
    }
    if let Some(set) = to_commit {
        commit(&set);
        match finish {
            End::Stalled { .. } => bump(Count::Stalled),
            End::Now => bump(Count::Now),
            End::Native(Why::Unsynced) => bump(Count::Unsynced),
            End::Native(Why::Extra) => bump(Count::Extra),
            End::Native(Why::Off) => bump(Count::AfterOff),
            // Counted above, from the set.
            End::Native(Why::Overflow) | End::Defer => {}
        }
        Some(emptied(set))
    } else {
        keep
    }
}

/// One record arriving after [`SET_CAP`] at swap count `swaps`.
struct OverflowInput {
    manager: Manager,
    record: usize,
    swaps: u64,
}

/// Flushes an overflowing pass's stalled waiter (if any), its staged prefix
/// (if still present), and `input` in order, tracking the generation that
/// received them. Runs under both managers' locks so no rotation can
/// interleave with the writes.
fn flush_overflow<C>(
    context: &mut C,
    set: &mut Set,
    input: OverflowInput,
    enter_ledger: impl FnOnce(&mut C, u64, u64) -> OverflowWrite,
    flush_waiting: impl FnOnce(&mut C),
    flush_prefix: impl FnOnce(&mut C, &Set),
    flush_one: impl FnOnce(&mut C, Manager, usize),
) {
    let step = enter_ledger(context, set.pass, input.swaps);
    if step.flush_waiting {
        flush_waiting(context);
    }
    if !set.entries.is_empty() {
        flush_prefix(context, set);
        set.entries.clear();
    }
    flush_one(context, input.manager, input.record);
    set.overflow = true;
    set.written_gen = Some(step.generation);
}

/// Keeps a copy of `record` in the open pass's set. Past [`SET_CAP`], drains
/// any stalled waiting set first, commits the staged prefix (if any) and the
/// new record under both managers' locks, and records which generation
/// received the write.
fn keep(set: &mut Set, manager: Manager, record: usize) -> bool {
    if !set.overflow && set.entries.len() < SET_CAP {
        // SAFETY: `record` is the record the water pass is submitting on this
        // thread right now (INPUT matched it), which the router hands to the
        // append; RECORD covers every byte the append reads.
        let raw_bytes = unsafe { (record as *const [u8; RECORD]).read_unaligned() };
        set.entries.push(Entry {
            manager,
            record: Record(raw_bytes),
        });
        return true;
    }
    let _locks = TitleLocks::take();
    let swaps = SWAPS.load(Relaxed);
    let Some(mut shared) = enter_shared(guest_id()) else {
        if !set.entries.is_empty() {
            commit(set);
            set.entries.clear();
        }
        set.overflow = true;
        return false;
    };
    if !SHARED.is_active() {
        drop(shared);
        if !set.entries.is_empty() {
            commit(set);
            set.entries.clear();
        }
        set.overflow = true;
        return false;
    }
    let mut waiting: Option<Box<Set>> = None;
    flush_overflow(
        &mut waiting,
        set,
        OverflowInput {
            manager,
            record,
            swaps,
        },
        |w, pass, sw| {
            let step = shared.state().ledger.overflow_write(pass, sw);
            if step.flush_waiting {
                *w = shared.state().spare.take();
            }
            // Release the host mutex before calling into the title.
            drop(shared);
            step
        },
        |w| {
            if let Some(waiting) = w.take() {
                flush_waiting_set(waiting);
            }
            bump(Count::Recovered);
        },
        |_, prefix| commit(prefix),
        |_, m, r| commit_one(m, r),
    );
    true
}

/// Whether the record the router hands to the append was kept (`true`) or
/// is the title's to append (`false`).
fn stage(number: usize, record: usize) -> bool {
    if record == 0 || !OPEN.get() || INPUT.get() != record || !SHARED.is_active() {
        return false;
    }
    let Some(manager) = manager_at(number) else {
        return false;
    };
    match mode() {
        Mode::Probe => {
            PROBE_RECORDS.set(PROBE_RECORDS.get().saturating_add(1));
            false
        }
        Mode::On => {
            let Ok(Some(mut set)) = STAGE.try_with(Cell::take) else {
                return false;
            };
            let retained = keep(&mut set, manager, record);
            let _ = STAGE.try_with(|s| s.set(Some(set)));
            retained
        }
        Mode::Off => false,
    }
}

fn rotated(number: usize) {
    if !SHARED.is_active() || manager_at(number) != Some(Manager::A) {
        return;
    }
    let swaps = SWAPS.load(Relaxed);
    match mode() {
        Mode::Probe => {
            if let Some(mut p) = try_probe() {
                p.rotated(swaps);
            }
        }
        Mode::On => {
            let selectors = [selector(Manager::A), selector(Manager::B)];
            // The rotation returns holding both locks; `enter_shared` checks that.
            let Some(mut shared) = enter_shared(guest_id()) else {
                return;
            };
            let action = shared.state().ledger.rotated(swaps, selectors);
            let waiting = (action != Rotated::Idle)
                .then(|| shared.state().spare.take())
                .flatten();
            // Release the host mutex before calling into the title; the
            // rotation still holds both guest locks.
            drop(shared);
            if let Some(waiting) = waiting {
                flush_waiting_set(waiting);
            }
            match action {
                Rotated::Idle => {}
                Rotated::Replay => bump(Count::Replayed),
                Rotated::ReplayStale => {
                    bump(Count::Replayed);
                    bump(Count::Stale);
                }
                Rotated::FlushForeign => {
                    bump(Count::Recovered);
                    bump(Count::Foreign);
                }
            }
        }
        Mode::Off => {}
    }
}

/// Restores this thread's reader cache to what it was when the water pass's
/// caller was entered (nested calls included).
struct ReaderScope(ReaderCache);

impl ReaderScope {
    fn enter() -> Self {
        Self(READER_CACHE.replace(ReaderCache::ENTERED))
    }
}

impl Drop for ReaderScope {
    fn drop(&mut self) {
        READER_CACHE.set(self.0);
    }
}

/// Restores the record the outer submission was submitting.
struct InputScope(usize);

impl InputScope {
    fn enter(record: usize) -> Self {
        Self(INPUT.replace(record))
    }
}

impl Drop for InputScope {
    fn drop(&mut self) {
        INPUT.set(self.0);
    }
}

// ---------------------------------------------------------------------------
// The hooks. Each passes the title's call through whatever it decides; the
// title's function runs exactly once, outside any `catch_unwind`.

/// The water pass (replaces the call at `0xA8DE37`).
extern "system" fn pass(number: usize, this_number: usize, inner_number: usize, d: usize) -> usize {
    let open = guarded(open_pass).flatten();
    let call4_result = call4(PASS_FN, number, this_number, inner_number, d);
    if let Some(open) = open {
        guarded(move || close_pass(open));
    }
    call4_result
}

/// A submission from the water pass (replaces the three calls in `0xAA4300`).
extern "system" fn submit(
    record: usize,
    number: usize,
    this_number: usize,
    inner_number: usize,
) -> usize {
    let _input = InputScope::enter(record);
    call4(SUBMIT_FN, record, number, this_number, inner_number)
}

/// The router's tail jump into the append (replaces the jump at `0xED06AA`).
extern "system" fn route(number: usize, record: usize) -> usize {
    if guarded(|| stage(number, record)).unwrap_or(false) {
        return 0; // the water pass's submissions do not read the result
    }
    append(number, record)
}

/// The rotation (replaces the thunk's tail jump at `0x395984`); returns
/// holding both locks, as the title's rotation does.
extern "system" fn rotate(
    number: usize,
    this_number: usize,
    inner_number: usize,
    d: usize,
) -> usize {
    let call4_result = call4(ROTATE_FN, number, this_number, inner_number, d);
    guarded(|| rotated(number));
    call4_result
}

/// The engine's frame swap (replaces the call at `0x8DE424`).
extern "system" fn swap(number: usize, this_number: usize, inner_number: usize, d: usize) -> usize {
    let call4_result = call4(SWAP_FN, number, this_number, inner_number, d);
    let n = SWAPS.fetch_add(1, Relaxed) + 1;
    if n.is_multiple_of(LOG_EVERY_SWAPS) {
        guarded(log_counts);
    }
    call4_result
}

/// The water pass's caller (detoured at `0xA8DDE0`): the span the readers'
/// counts are held for.
extern "system" fn water_pass_outer(number: usize) -> usize {
    let scope = SHARED.is_active().then(ReaderScope::enter);
    // SAFETY: `detour` stored the original's entry (Release) before it
    // patched the function, so this Acquire load sees it whenever this hook
    // runs; the title caller passes one integer argument in `ecx`.
    let r = unsafe { mem::transmute::<usize, Title1>(WATER_PASS_ORIG.load(Acquire))(number) };
    drop(scope);
    r
}

/// The count read under the manager's lock (replaces the call at `0x62AEF0`):
/// kept on the thread, nothing else.
extern "system" fn count_locked(number: usize) -> i32 {
    let total = count_of(number);
    if SHARED.is_active()
        && let Some(manager) = manager_at(number)
    {
        let mut cache = READER_CACHE.get();
        cache.record(manager, total);
        READER_CACHE.set(cache);
    }
    total
}

/// A count read without the lock (replaces the seven unlocked calls).
extern "system" fn count_unlocked(number: usize) -> i32 {
    let alive = count_of(number);
    guarded(|| resolve_count(number, alive)).unwrap_or(alive)
}

fn resolve_count(number: usize, alive: i32) -> i32 {
    if !SHARED.is_active() {
        return alive;
    }
    let Some(manager) = manager_at(number) else {
        return alive;
    };
    let read = READER_CACHE
        .get()
        .resolve(manager, alive, mode() == Mode::On);
    if read.hit {
        bump(Count::ReaderHits);
    }
    if read.tear {
        bump(Count::ReaderTears);
    }
    read.value
}

/// The counts' sum when last logged.
static LOGGED: AtomicU64 = AtomicU64::new(u64::MAX);

fn log_counts() {
    let probed = if mode() == Mode::Probe {
        let Some(p) = try_probe() else {
            return;
        };
        Some(*p)
    } else {
        None
    };
    let running_sum =
        COUNTS
            .iter()
            .map(|this_count| this_count.0.load(Relaxed))
            .chain(probed.iter().flat_map(|this_probed| {
                [this_probed.passes, this_probed.records, this_probed.closed]
            }))
            .fold(0u64, u64::wrapping_add);
    if LOGGED.swap(running_sum, Relaxed) == running_sum {
        return;
    }
    let state = if SHARED.is_active() {
        "on"
    } else {
        "off for this run"
    };
    let (hits, tears) = (counted(Count::ReaderHits), counted(Count::ReaderTears));
    if let Some(p) = probed {
        tracing::info!(
            "water order (probe, {state}): {passes} water passes since start ({records} records, {skipped} lock-contended skips): {late} after their frame's rotation, {early} before it, {split} with a rotation inside\n  generations closed one swap apart: {closed}, {anomalous} where no pass or more than one began\n  unlocked count reads after the locked one: {hits}, {tears} found another count",
            passes = p.passes,
            records = p.records,
            skipped = counted(Count::ProbeSkipped),
            late = p.late,
            early = p.early,
            split = p.split,
            closed = p.closed,
            anomalous = p.anomalous,
        );
        return;
    }
    tracing::info!(
        "water order ({state}): {sets} pass sets since start ({records} records, {rejected} refused by the title): {now} appended at once, {deferred} held for their rotation, {replayed} replayed at it ({stale} of them late)\n  title's order kept: {unsynced} before the first rotation, {stalled} with rotations stopped, {overflow} past {SET_CAP} records, {extra} with a set already waiting, {after_off} after the switch went off\n  waiting sets: {recovered} appended early, {foreign} after another rotation (expected 0), {dropped} dropped (expected 0)\n  unlocked count reads held to the locked one: {hits}, {tears} of them would have read another count",
        sets = counted(Count::Sets),
        records = counted(Count::Records),
        rejected = counted(Count::Rejected),
        now = counted(Count::Now),
        deferred = counted(Count::Deferred),
        replayed = counted(Count::Replayed),
        stale = counted(Count::Stale),
        unsynced = counted(Count::Unsynced),
        stalled = counted(Count::Stalled),
        overflow = counted(Count::Overflow),
        extra = counted(Count::Extra),
        after_off = counted(Count::AfterOff),
        recovered = counted(Count::Recovered),
        foreign = counted(Count::Foreign),
        dropped = counted(Count::Dropped),
    );
}

// ---------------------------------------------------------------------------
// Installation.

/// `len` bytes of the image at `at`, if they lie inside its `size` bytes.
///
/// # Safety
/// `size` bytes are mapped and readable at `base`.
unsafe fn image_bytes<'a>(
    base: usize,
    size: usize,
    location: usize,
    length: usize,
) -> Option<&'a [u8]> {
    let finish = location.checked_add(length)?;
    // SAFETY: inside the mapped image (checked against its size above).
    (finish <= size)
        .then(|| unsafe { slice::from_raw_parts((base + location) as *const u8, length) })
}

/// Every byte, site and field above, checked against the image before
/// anything is written.
///
/// # Safety
/// `size` bytes are mapped and readable at `base`.
unsafe fn checks(base: usize, size: usize) -> Result<(), String> {
    let tls_redirected = velo_loader::title_tls_index().is_some_and(|value| value != 0);
    // SAFETY: the caller's image.
    checks_with(size, tls_redirected, |location, length| unsafe {
        image_bytes(base, size, location, length)
    })
}

fn checks_with<'a>(
    size: usize,
    tls_redirected: bool,
    mut raw_bytes: impl FnMut(usize, usize) -> Option<&'a [u8]>,
) -> Result<(), String> {
    for (location, expected, subject) in VERIFY {
        if raw_bytes(location, expected.len()) != Some(expected) {
            return Err(format!(
                "{subject} at title+{location:#x} is not as verified"
            ));
        }
    }
    if !raw_bytes(LOCK_TLS_LOAD_AT, LOCK_TLS_LOAD_RAW.len())
        .is_some_and(|actual| tls_load_matches(actual, tls_redirected))
    {
        return Err(format!(
            "the lock's TLS load at title+{LOCK_TLS_LOAD_AT:#x} is not as verified"
        ));
    }
    for site in sites() {
        if raw_bytes(site.at, 5) != Some(&site.bytes[..])
            || site.decoded() != site.to
            || site.to >= size
        {
            return Err(format!(
                "the branch at title+{:#x} is not the one to title+{:#x}",
                site.at, site.to
            ));
        }
    }
    for this_manager in MANAGERS {
        for (field, length) in [(LOCK, 8), (SELECTOR, 4), (BANKS[0], 8), (BANKS[1], 8)] {
            if this_manager
                .checked_add(field)
                .and_then(|value| value.checked_add(length))
                .is_none_or(|finish| finish > size)
            {
                return Err(format!(
                    "the manager at title+{this_manager:#x} lies past the image"
                ));
            }
        }
    }
    Ok(())
}

/// Takes over `site` (a call or a tail jump, by its opcode) for `hook`.
///
/// # Safety
/// As `velo_loader::call_site` and `velo_loader::jmp_site`; `hook` has the
/// signature of `site.to`.
unsafe fn take_over(base: usize, site: Site, hook: usize) -> Result<(), DetourError> {
    // SAFETY: the caller's promise.
    unsafe {
        if site.bytes[0] == 0xe9 {
            velo_loader::jmp_site(base + site.at, &site.bytes, hook)
        } else {
            velo_loader::call_site(base + site.at, &site.bytes, hook)
        }
    }
}

/// Places every hook, readers first; stops at the first failure.
///
/// # Safety
/// `base` is the image `checks` passed; no title thread runs yet.
unsafe fn place(base: usize) -> Result<(), DetourError> {
    // SAFETY: verified sites of the image (`checks`), each replacement with
    // the replaced callee's signature; no title thread runs yet.
    unsafe {
        velo_loader::detour(
            base + WATER_PASS_OUTER_FN,
            &WATER_PASS_DISPLACED,
            &[],
            water_pass_outer as *const () as usize,
            &WATER_PASS_ORIG,
        )?;
        take_over(base, COUNT_LOCKED_SITE, count_locked as *const () as usize)?;
        for site in COUNT_UNLOCKED_SITES {
            take_over(base, site, count_unlocked as *const () as usize)?;
        }
        take_over(base, PASS_SITE, pass as *const () as usize)?;
        for site in SUBMIT_SITES {
            take_over(base, site, submit as *const () as usize)?;
        }
        take_over(base, SWAP_SITE, swap as *const () as usize)?;
        take_over(base, ROUTE_TAIL, route as *const () as usize)?;
        take_over(base, ROTATE_TAIL, rotate as *const () as usize)
    }
}

/// Hooks the water disturbers' writers and readers of the image (BLAKE3
/// `blake3_hex`, `size` bytes at `base`) unless disabled via
/// `VELO_WATER_DISTURBER_ORDER=0` (supports `1`/default or `probe`), when
/// the image is build 1.0.2.1 with every checked
/// byte as expected. One line in the log either way; on another build
/// nothing is read or written.
///
/// # Safety
/// `base` is the mapped title image of `size` bytes; no title thread runs
/// yet.
pub unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    let chosen_mode = asked_mode();
    if chosen_mode == Mode::Off {
        tracing::info!("water order: off ({SWITCH}=0 kill-switch), nothing placed");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::info!("water order: not for this game build (1.0.2.1 only), {SWITCH} ignored");
        return;
    }
    // SAFETY: the caller's image.
    if let Err(why) = unsafe { checks(base, size) } {
        tracing::warn!("water order: left out, nothing placed: {why}");
        return;
    }
    // Published to the hooks by ACTIVE's Release store below.
    MODE.store(chosen_mode as u8, Relaxed);
    // Release: pairs with `base()`. Stored before the first hook is placed,
    // so if a later one fails, those already placed still reach the title.
    BASE.store(base, Release);
    // SAFETY: the image `checks` passed; no title thread runs yet.
    match unsafe { place(base) } {
        Ok(()) => {
            // Release: pairs with the hooks' Acquire loads; MODE and BASE are set.
            SHARED.activate();
            match chosen_mode {
                Mode::Probe => tracing::info!(
                    "water order: probe for build 1.0.2.1 ({SWITCH}=probe): measures how the water pass falls around its rotation, changes nothing"
                ),
                _ => tracing::info!(
                    "water order: on for build 1.0.2.1 (default; {SWITCH}=0 turns it off): water disturbers kept in the frame they were made for, the water pass's count reads held steady"
                ),
            }
        }
        Err(e) => tracing::warn!(
            "water order: a hook could not be placed ({e}); those placed pass straight through, {SWITCH} ignored"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn mode_said(value: &str) -> Mode {
        mode_of(Some(value))
    }

    #[test]
    fn the_switch_reads_off_on_and_probe() {
        for off in ["0", "off", "false", "no", " OFF "] {
            assert_eq!(mode_said(off), Mode::Off, "{off:?}");
        }
        for enabled in ["1", "on", "true", "yes", " On\t"] {
            assert_eq!(mode_said(enabled), Mode::On, "{enabled:?}");
        }
        for probe in ["probe", " PROBE ", "Probe"] {
            assert_eq!(mode_said(probe), Mode::Probe, "{probe:?}");
        }
        assert_eq!(mode_of(None), Mode::On, "unset defaults to on");
        assert_eq!(mode_said(""), Mode::On, "empty defaults to on");
        // Decoys: near misses of the words fall back to the default (on).
        assert_eq!(mode_said("probes"), Mode::On);
        assert_eq!(mode_said("2"), Mode::On);
    }

    #[test]
    fn a_branch_decodes_to_where_its_displacement_points() {
        // Worked by hand: a zero displacement reaches the next instruction,
        // -5 reaches the branch itself.
        let location = |raw_bytes: [u8; 5]| {
            Site {
                at: 0x1000,
                bytes: raw_bytes,
                to: 0,
            }
            .decoded()
        };
        assert_eq!(location([0xe8, 0x00, 0x00, 0x00, 0x00]), 0x1005);
        assert_eq!(location([0xe9, 0xfb, 0xff, 0xff, 0xff]), 0x1000);
        assert_eq!(location([0xe8, 0x00, 0x01, 0x00, 0x00]), 0x1105);
    }

    #[test]
    fn every_hooked_branch_reaches_the_function_it_is_said_to() {
        let calls = [PASS_SITE, SWAP_SITE, COUNT_LOCKED_SITE]
            .into_iter()
            .chain(SUBMIT_SITES)
            .chain(COUNT_UNLOCKED_SITES);
        for site in calls {
            assert_eq!(site.bytes[0], 0xe8, "{site:x?} must be a call");
            assert_eq!(site.decoded(), site.to, "{site:x?}");
        }
        for site in [ROUTE_TAIL, ROTATE_TAIL] {
            assert_eq!(site.bytes[0], 0xe9, "{site:x?} must be a jump");
            assert_eq!(site.decoded(), site.to, "{site:x?}");
        }
        assert_eq!(sites().count(), 15, "every site is placed and checked");
        // Control: one byte of displacement off reaches somewhere else.
        let mut off = PASS_SITE;
        off.bytes[1] ^= 1;
        assert_ne!(off.decoded(), off.to);
    }

    #[test]
    fn image_bytes_stay_inside_the_image() {
        let picture = [1u8, 2, 3, 4];
        let base = picture.as_ptr() as usize;
        // SAFETY: `image` is 4 readable bytes at `base`.
        unsafe {
            assert_eq!(image_bytes(base, 4, 1, 3), Some(&picture[1..]));
            assert_eq!(image_bytes(base, 4, 1, 4), None, "one past the end");
            assert_eq!(image_bytes(base, 4, usize::MAX, 2), None, "offset overflow");
        }
    }

    fn synced() -> Ledger {
        let mut ledger = Ledger::new();
        assert_eq!(ledger.rotated(1, [1, 1]), Rotated::Idle);
        ledger
    }

    #[test]
    fn before_the_first_rotation_the_title_order_is_kept() {
        let mut ledger = Ledger::new();
        assert_eq!(ledger.pass_end(1, 0, 0, None), End::Native(Why::Unsynced));
    }

    #[test]
    fn a_late_pass_appends_now_and_owns_the_generation() {
        let mut synced_result = synced();
        assert_eq!(synced_result.pass_end(1, 1, 1, None), End::Now);
        assert_eq!(
            synced_result.pass_end(1, 1, 1, None),
            End::Now,
            "the same pass keeps its generation"
        );
    }

    #[test]
    fn an_early_pass_waits_for_the_rotation_and_then_owns_it() {
        let mut synced_result = synced();
        assert_eq!(synced_result.pass_end(1, 1, 1, None), End::Now);
        assert_eq!(
            synced_result.pass_end(2, 2, 2, None),
            End::Defer,
            "generation already holds pass 1"
        );
        assert_eq!(synced_result.rotated(2, [0, 0]), Rotated::Replay);
        assert_eq!(
            synced_result.pass_end(3, 2, 2, None),
            End::Defer,
            "pass 2 owns the new generation"
        );
    }

    #[test]
    fn a_second_waiting_set_takes_the_title_order() {
        let mut synced_result = synced();
        assert_eq!(synced_result.pass_end(1, 1, 1, None), End::Now);
        assert_eq!(synced_result.pass_end(2, 1, 1, None), End::Defer);
        assert_eq!(
            synced_result.pass_end(3, 1, 1, None),
            End::Native(Why::Extra)
        );
        assert_eq!(
            synced_result.rotated(2, [0, 0]),
            Rotated::Replay,
            "the first waiting set still replays"
        );
    }

    #[test]
    fn a_late_rotation_replays_the_waiting_set_instead_of_dropping_it() {
        let mut synced_result = synced();
        assert_eq!(synced_result.pass_end(1, 1, 1, None), End::Now);
        assert_eq!(synced_result.pass_end(2, 1, 1, None), End::Defer);
        assert_eq!(synced_result.rotated(3, [0, 0]), Rotated::ReplayStale);
        assert_eq!(
            synced_result.pass_end(3, 3, 3, None),
            End::Defer,
            "the replayed pass 2 owns the generation"
        );
    }

    #[test]
    fn stopped_rotations_flush_the_waiting_set_before_the_new_one() {
        let mut synced_result = synced();
        assert_eq!(synced_result.pass_end(1, 1, 1, None), End::Now);
        assert_eq!(synced_result.pass_end(2, 1, 1, None), End::Defer);
        assert_eq!(
            synced_result.pass_end(3, 3, 3, None),
            End::Stalled {
                flush_waiting: true
            }
        );
        assert_eq!(
            synced_result.pass_end(4, 3, 3, None),
            End::Stalled {
                flush_waiting: false
            },
            "nothing waits any more"
        );
        assert_eq!(
            synced_result.rotated(3, [0, 0]),
            Rotated::Idle,
            "the stall already appended the waiting set"
        );
    }

    #[test]
    fn a_rotation_by_someone_else_flushes_the_waiting_set_without_owning_it() {
        let mut synced_result = synced();
        assert_eq!(synced_result.pass_end(1, 1, 1, None), End::Now);
        assert_eq!(synced_result.pass_end(2, 1, 1, None), End::Defer);
        assert_eq!(
            synced_result.rotated(2, [1, 1]),
            Rotated::FlushForeign,
            "the selectors did not flip"
        );
        assert_eq!(
            synced_result.pass_end(3, 2, 2, None),
            End::Now,
            "the generation is free for the next late pass"
        );
        // Control: with nothing waiting a foreign rotation does nothing.
        assert_eq!(synced_result.rotated(3, [1, 1]), Rotated::Idle);
    }

    #[test]
    fn an_overflowing_set_is_appended_at_once_and_owns_the_generation() {
        let mut synced_result = synced();
        let step = synced_result.overflow_write(1, 1);
        assert_eq!(
            step,
            OverflowWrite {
                generation: 1,
                flush_waiting: false
            }
        );
        assert_eq!(
            synced_result.pass_end(1, 1, 1, Some(step.generation)),
            End::Native(Why::Overflow)
        );
        assert_eq!(
            synced_result.pass_end(2, 1, 1, None),
            End::Defer,
            "the overflowed pass owns the generation"
        );
    }

    #[test]
    fn stalled_waiter_keeps_its_slot_on_both_sides_of_set_cap() {
        fn tagged(marker: u32) -> Record {
            let mut raw_bytes = [0u8; RECORD];
            raw_bytes[..4].copy_from_slice(&marker.to_le_bytes());
            Record(raw_bytes)
        }
        fn tag_of(rec: &Record) -> u32 {
            u32::from_le_bytes(rec.0[..4].try_into().expect("4 bytes"))
        }
        struct Sim {
            ledger: Ledger,
            spare: Option<Box<Set>>,
            attempted: Vec<u32>,
            rejected: Vec<u32>,
            recovered: u64,
            bank_free: usize,
        }
        impl Sim {
            fn append_tag(&mut self, marker: u32) {
                self.attempted.push(marker);
                if self.bank_free > 0 {
                    self.bank_free -= 1;
                } else {
                    self.rejected.push(marker);
                }
            }
            fn append_set(&mut self, set: &Set) {
                for entry in &set.entries {
                    self.append_tag(tag_of(&entry.record));
                }
            }
            fn drain_spare(&mut self) {
                if let Some(mut w) = self.spare.take() {
                    self.append_set(&w);
                    w.entries.clear();
                    self.spare = Some(w);
                }
                self.recovered += 1;
            }
        }

        // Test both 128 records (no overflow) and 129 records (overflow) with
        // a 129-slot bank: tag 1 (the stalled waiter) must always land first.
        for new_count in [SET_CAP, SET_CAP + 1] {
            let mut set = Set::new();
            set.reset(1, 2);
            set.entries.push(Entry {
                manager: Manager::B,
                record: tagged(1),
            });
            let mut sim = Sim {
                ledger: synced(), // rotate at swap 1
                spare: None,
                attempted: Vec::new(),
                rejected: Vec::new(),
                recovered: 0,
                bank_free: SET_CAP + 1, // 129 slots
            };
            // Pass 1 defers tag 1 at swap 2.
            assert_eq!(
                sim.ledger.pass_end(set.pass, set.began, 2, set.written_gen),
                End::Defer
            );
            sim.spare = Some(set);

            // Pass 2 submits tags 2..=(1 + new_count) at swap 3 with no further rotation.
            let mut p2 = Set::new();
            p2.reset(2, 3);
            for marker in 2..=(1 + new_count as u32) {
                let rec = tagged(marker);
                if !p2.overflow && p2.entries.len() < SET_CAP {
                    p2.entries.push(Entry {
                        manager: Manager::B,
                        record: rec,
                    });
                } else {
                    flush_overflow(
                        &mut sim,
                        &mut p2,
                        OverflowInput {
                            manager: Manager::B,
                            record: rec.0.as_ptr() as usize,
                            swaps: 3,
                        },
                        |s, pass, sw| s.ledger.overflow_write(pass, sw),
                        Sim::drain_spare,
                        Sim::append_set,
                        |s, _m, pointer| {
                            // SAFETY: `rec` is live on the stack for this call.
                            let r = unsafe { &*(pointer as *const Record) };
                            s.append_tag(tag_of(r));
                        },
                    );
                }
            }
            match sim.ledger.pass_end(p2.pass, p2.began, 3, p2.written_gen) {
                End::Stalled { flush_waiting } => {
                    if flush_waiting {
                        sim.drain_spare();
                    }
                    sim.append_set(&p2);
                }
                another => panic!("new_count={new_count}: expected Stalled, got {another:?}"),
            }

            let expected_order: Vec<u32> = (1..=(1 + new_count as u32)).collect();
            assert_eq!(
                sim.attempted, expected_order,
                "new_count={new_count}: waiter must precede new records"
            );
            assert_eq!(
                sim.recovered, 1,
                "new_count={new_count}: waiter recovered once"
            );
            if new_count == SET_CAP {
                assert_eq!(
                    sim.rejected,
                    Vec::<u32>::new(),
                    "128 new + 1 waiter fit in 129 slots"
                );
            } else {
                assert_eq!(
                    sim.rejected,
                    vec![(1 + new_count) as u32],
                    "newest record rejected, not waiter tag 1"
                );
            }
        }
    }

    #[test]
    fn overflow_followed_by_rotation_before_close_leaves_new_generation_open() {
        // Case A: all 129 records land in generation 1, rotation opens
        // generation 2 before close -> generation 2 stays unowned, so the
        // next three late passes land in generations 2, 3, 4.
        let mut synced_result = synced(); // gen 1 at swap 1
        let mut set = Set::new();
        set.reset(1, 1);
        for _ in 0..SET_CAP {
            set.entries.push(Entry {
                manager: Manager::B,
                record: Record([0; RECORD]),
            });
        }
        flush_overflow(
            &mut synced_result,
            &mut set,
            OverflowInput {
                manager: Manager::B,
                record: 0,
                swaps: 1,
            },
            |ledger, pass, sw| ledger.overflow_write(pass, sw),
            |_| panic!("nothing waiting"),
            |_, _| {},
            |_, _, _| {},
        );
        assert_eq!(set.written_gen, Some(1));
        assert_eq!(synced_result.rotated(2, [0, 0]), Rotated::Idle); // gen 2 at swap 2 before close
        assert_eq!(
            synced_result.pass_end(set.pass, set.began, 2, set.written_gen),
            End::Native(Why::Overflow)
        );

        let mut sel = 0u32;
        for (pass, swap, expected_gen) in [(2u64, 2u64, 2u64), (3, 3, 3), (4, 4, 4)] {
            if swap > 2 {
                sel ^= 1;
                assert_eq!(synced_result.rotated(swap, [sel, sel]), Rotated::Idle);
            }
            assert_eq!(synced_result.rotations, expected_gen);
            assert_eq!(
                synced_result.pass_end(pass, swap, swap, None),
                End::Now,
                "late pass {pass} must land directly in generation {expected_gen}"
            );
        }

        // Case B: a pass-through tail write after rotation 2 DOES land in
        // generation 2 and claims it; rotating to 3 before close leaves 3 open.
        let mut l2 = synced();
        let mut s2 = Set::new();
        s2.reset(1, 1);
        for _ in 0..SET_CAP {
            s2.entries.push(Entry {
                manager: Manager::B,
                record: Record([0; RECORD]),
            });
        }
        flush_overflow(
            &mut l2,
            &mut s2,
            OverflowInput {
                manager: Manager::B,
                record: 0,
                swaps: 1,
            },
            |l, p, sw| l.overflow_write(p, sw),
            |_| {},
            |_, _| {},
            |_, _, _| {},
        );
        assert_eq!(s2.written_gen, Some(1));
        assert_eq!(l2.rotated(2, [0, 0]), Rotated::Idle); // gen 2
        flush_overflow(
            &mut l2,
            &mut s2,
            OverflowInput {
                manager: Manager::B,
                record: 0,
                swaps: 2,
            },
            |l, p, sw| l.overflow_write(p, sw),
            |_| {},
            |_, _| {},
            |_, _, _| {},
        );
        assert_eq!(s2.written_gen, Some(2), "tail write landed in generation 2");
        assert_eq!(
            l2.pass_end(2, 2, 2, None),
            End::Defer,
            "generation 2 is owned by the tail write"
        );
        assert_eq!(l2.rotated(3, [1, 1]), Rotated::Replay); // pass 2 replays into gen 3
        assert_eq!(l2.rotated(4, [0, 0]), Rotated::Idle); // gen 4 opens before s2 closes
        assert_eq!(
            l2.pass_end(s2.pass, s2.began, 4, s2.written_gen),
            End::Native(Why::Overflow)
        );
        assert_eq!(
            l2.pass_end(3, 4, 4, None),
            End::Now,
            "generation 4 received no write and stays open"
        );
    }

    /// Every order of 12 passes that each run just before or just after
    /// their frame's rotation (one pass per frame, one rotation per swap)
    /// yields exactly one pass's set in every generation from the second on,
    /// and keeps pass order. The control below shows the title's own order
    /// failing it.
    #[test]
    fn every_early_late_history_gives_one_set_per_generation() {
        const FRAMES: u32 = 12;
        for history in 0u32..(1 << FRAMES) {
            let mut ledger = Ledger::new();
            let mut sel = 0u32;
            let mut gens: Vec<Vec<u64>> = vec![Vec::new()];
            let mut waiting: Option<u64> = None;
            for index in 0..u64::from(FRAMES) {
                let swaps = index + 1;
                let pass = index + 1;
                let early = history & (1 << index) != 0;
                let run_pass =
                    |ledger: &mut Ledger, gens: &mut Vec<Vec<u64>>, waiting: &mut Option<u64>| {
                        match ledger.pass_end(pass, swaps, swaps, None) {
                            End::Defer => *waiting = Some(pass),
                            End::Now | End::Native(Why::Unsynced) => {
                                gens.last_mut().expect("a generation").push(pass)
                            }
                            another => panic!("history {history:#b}: unexpected {another:?}"),
                        }
                    };
                if early {
                    run_pass(&mut ledger, &mut gens, &mut waiting);
                }
                sel ^= 1;
                gens.push(Vec::new());
                match ledger.rotated(swaps, [sel, sel]) {
                    Rotated::Replay => gens
                        .last_mut()
                        .expect("a generation")
                        .push(waiting.take().expect("a waiting set")),
                    Rotated::Idle => {}
                    another => panic!("history {history:#b}: unexpected {another:?}"),
                }
                if !early {
                    run_pass(&mut ledger, &mut gens, &mut waiting);
                }
            }
            // Generation 0 is before the first rotation (the title's order),
            // and generation 1 is empty when pass 1 went that way. From
            // generation 2 on, every closed generation holds exactly one
            // pass, in order.
            let closed = &gens[2..gens.len() - 1];
            let mut latest = 0;
            for (index, g) in closed.iter().enumerate() {
                assert_eq!(
                    g.len(),
                    1,
                    "history {history:#b}: generation {} holds {g:?}",
                    index + 2
                );
                assert!(g[0] > latest, "history {history:#b}: order broken at {g:?}");
                latest = g[0];
            }
        }
    }

    /// The title's own order: each pass lands in whatever generation is
    /// current. Closed generations (from the first rotation on) and the
    /// passes in each, for a 12-frame `history` (bit set: early).
    fn native_generations(history: u32, frames: u32) -> Vec<u64> {
        let mut gens = vec![0u64];
        for index in 0..frames {
            let early = history & (1 << index) != 0;
            if early {
                *gens.last_mut().expect("a generation") += 1;
            }
            gens.push(0);
            if !early {
                *gens.last_mut().expect("a generation") += 1;
            }
        }
        gens[1..gens.len() - 1].to_vec()
    }

    /// The control for the ledger's property: the title's own order breaks
    /// as soon as early and late passes mix, so the property is not
    /// trivially true.
    #[test]
    fn the_titles_own_order_breaks_mixed_histories() {
        assert_eq!(
            native_generations(0b0000, 4),
            vec![1, 1, 1],
            "all late: fine"
        );
        assert_eq!(
            native_generations(0b1111, 4),
            vec![1, 1, 1],
            "all early: fine"
        );
        assert_eq!(
            native_generations(0b0010, 4),
            vec![2, 0, 1],
            "late, early, late: a doubled and an empty generation"
        );
    }

    #[test]
    fn the_probe_counts_the_titles_own_doubled_and_empty_generations() {
        const FRAMES: u32 = 12;
        for history in 0u32..(1 << FRAMES) {
            let mut probe_ledger = ProbeLedger::new();
            for index in 0..u64::from(FRAMES) {
                let swaps = index + 1;
                let early = history & (1 << index) != 0;
                if early {
                    let opened = probe_ledger.pass_begin(swaps);
                    probe_ledger.pass_end(opened, 3);
                }
                probe_ledger.rotated(swaps);
                if !early {
                    let opened = probe_ledger.pass_begin(swaps);
                    probe_ledger.pass_end(opened, 3);
                }
            }
            let expected = native_generations(history, FRAMES)
                .iter()
                .filter(|&&item| item != 1)
                .count() as u64;
            assert_eq!(probe_ledger.anomalous, expected, "history {history:#b}");
            assert_eq!(
                probe_ledger.closed,
                u64::from(FRAMES) - 1,
                "history {history:#b}"
            );
            assert_eq!(probe_ledger.passes, u64::from(FRAMES));
            assert_eq!(probe_ledger.records, 3 * u64::from(FRAMES));
            // Frame 0's early pass comes before any rotation and is not judged.
            let judged_early = u64::from((history & !1).count_ones());
            assert_eq!(probe_ledger.early, judged_early, "history {history:#b}");
            assert_eq!(
                probe_ledger.late,
                u64::from(FRAMES - history.count_ones()),
                "history {history:#b}"
            );
            assert_eq!(probe_ledger.split, 0);
        }
        let mut all_late = ProbeLedger::new();
        let mut all_early = ProbeLedger::new();
        for index in 0..12 {
            let pass_begin_result = all_early.pass_begin(index + 1);
            all_early.pass_end(pass_begin_result, 1);
            all_early.rotated(index + 1);
            all_late.rotated(index + 1);
            let pass_begin_result = all_late.pass_begin(index + 1);
            all_late.pass_end(pass_begin_result, 1);
        }
        assert_eq!((all_late.anomalous, all_early.anomalous), (0, 0));
        let mut mixed = ProbeLedger::new();
        // late, early, late: generation 1 gets two passes, generation 2 none.
        mixed.rotated(1);
        let o1 = mixed.pass_begin(1);
        mixed.pass_end(o1, 1);
        let o2 = mixed.pass_begin(2);
        mixed.pass_end(o2, 1);
        mixed.rotated(2);
        mixed.rotated(3);
        let o3 = mixed.pass_begin(3);
        mixed.pass_end(o3, 1);
        mixed.rotated(4);
        assert_eq!((mixed.closed, mixed.anomalous), (3, 2), "{mixed:?}");
    }

    #[test]
    fn the_probe_counts_a_pass_a_rotation_ran_inside() {
        let mut probe_ledger = ProbeLedger::new();
        probe_ledger.rotated(1);
        let opened = probe_ledger.pass_begin(1);
        probe_ledger.rotated(2);
        probe_ledger.pass_end(opened, 1);
        assert_eq!(probe_ledger.split, 1);
        assert_eq!(
            (probe_ledger.early, probe_ledger.late),
            (0, 0),
            "a split pass is counted as split, not late"
        );
        // A stall (two swaps between rotations) closes no judged generation.
        probe_ledger.rotated(4);
        assert_eq!((probe_ledger.closed, probe_ledger.anomalous), (1, 0));
    }

    #[test]
    fn a_split_pass_does_not_skew_generation_anomalies() {
        // Case A: steady 1-pass-per-generation stream where pass 1 begins in
        // gen 1 before rotation 2 and finishes in gen 2. Both generations had
        // one pass begin, so anomalous stays 0 and split is disjoint from late.
        let mut probe_ledger = ProbeLedger::new();
        probe_ledger.rotated(1);
        let o1 = probe_ledger.pass_begin(2);
        probe_ledger.rotated(2);
        probe_ledger.pass_end(o1, 1);
        let o2 = probe_ledger.pass_begin(3);
        probe_ledger.pass_end(o2, 1);
        probe_ledger.rotated(3);
        assert_eq!(
            (
                probe_ledger.closed,
                probe_ledger.anomalous,
                probe_ledger.split,
                probe_ledger.early,
                probe_ledger.late
            ),
            (2, 0, 1, 1, 0),
            "{probe_ledger:?}"
        );

        // Case B: gen 1's pass splits into gen 2, and gen 2 genuinely has no
        // pass start in it -> gen 1 is normal (1 start), gen 2 is anomalous
        // (0 starts; not masked by gen 1's return).
        let mut missing = ProbeLedger::new();
        missing.rotated(1);
        let m1 = missing.pass_begin(2);
        missing.rotated(2);
        missing.pass_end(m1, 1);
        missing.rotated(3);
        assert_eq!(
            (missing.closed, missing.anomalous, missing.split),
            (2, 1, 1),
            "{missing:?}"
        );

        // Case C: a pass opened before the first rotation that returns after
        // rotation 1 is not judged and does not pollute gen 1.
        let mut pre = ProbeLedger::new();
        let p0 = pre.pass_begin(1);
        pre.rotated(1);
        pre.pass_end(p0, 1);
        let p1 = pre.pass_begin(1);
        pre.pass_end(p1, 1);
        pre.rotated(2);
        assert_eq!(
            (
                pre.passes,
                pre.records,
                pre.closed,
                pre.anomalous,
                pre.split,
                pre.early,
                pre.late
            ),
            (2, 2, 1, 0, 0, 0, 1),
            "{pre:?}"
        );
    }

    #[test]
    fn the_reader_cache_keeps_each_managers_count_apart() {
        let mut entered = ReaderCache::ENTERED;
        entered.record(Manager::A, 5);
        assert_eq!(
            entered.resolve(Manager::B, 7, true),
            Read {
                value: 7,
                hit: false,
                tear: false
            },
            "B was not read under its lock"
        );
        assert_eq!(
            entered.resolve(Manager::A, 5, true),
            Read {
                value: 5,
                hit: true,
                tear: false
            }
        );
        entered.record(Manager::B, 9);
        assert_eq!(
            entered.resolve(Manager::B, 9, true),
            Read {
                value: 9,
                hit: true,
                tear: false
            }
        );
        assert_eq!(
            entered.resolve(Manager::A, 5, true).value,
            5,
            "B's read leaves A's"
        );
    }

    #[test]
    fn a_second_locked_read_replaces_the_first() {
        let mut entered = ReaderCache::ENTERED;
        entered.record(Manager::A, 5);
        entered.record(Manager::A, 8);
        assert_eq!(
            entered.resolve(Manager::A, 8, true),
            Read {
                value: 8,
                hit: true,
                tear: false
            }
        );
    }

    #[test]
    fn a_torn_read_gets_the_locked_count_when_on_and_the_live_one_when_probing() {
        let mut entered = ReaderCache::ENTERED;
        entered.record(Manager::A, 5);
        assert_eq!(
            entered.resolve(Manager::A, 3, true),
            Read {
                value: 5,
                hit: true,
                tear: true
            }
        );
        assert_eq!(
            entered.resolve(Manager::A, 3, false),
            Read {
                value: 3,
                hit: true,
                tear: true
            }
        );
    }

    #[test]
    fn outside_a_pass_the_live_count_is_returned() {
        let mut idle = ReaderCache::IDLE;
        idle.record(Manager::A, 5);
        assert_eq!(idle, ReaderCache::IDLE, "no pass: nothing is kept");
        assert_eq!(
            idle.resolve(Manager::A, 3, true),
            Read {
                value: 3,
                hit: false,
                tear: false
            }
        );
        let entered = ReaderCache::ENTERED;
        assert_eq!(
            entered.resolve(Manager::A, 3, true),
            Read {
                value: 3,
                hit: false,
                tear: false
            },
            "before the locked read"
        );
    }

    #[test]
    fn the_reader_scope_clears_on_exit_and_restores_an_outer_pass() {
        assert_eq!(READER_CACHE.get(), ReaderCache::IDLE);
        {
            let _outer = ReaderScope::enter();
            let mut get_result = READER_CACHE.get();
            get_result.record(Manager::A, 5);
            READER_CACHE.set(get_result);
            {
                let _inner = ReaderScope::enter();
                assert_eq!(
                    READER_CACHE.get(),
                    ReaderCache::ENTERED,
                    "a nested pass starts clean"
                );
                let mut get_result = READER_CACHE.get();
                get_result.record(Manager::A, 8);
                READER_CACHE.set(get_result);
            }
            assert_eq!(
                READER_CACHE.get().resolve(Manager::A, 5, true).value,
                5,
                "the outer pass's count is back"
            );
        }
        assert_eq!(
            READER_CACHE.get(),
            ReaderCache::IDLE,
            "cleared when the pass returns"
        );
    }

    #[test]
    fn checks_accept_the_locks_tls_load_before_and_after_redirection() {
        const IMAGE_SIZE: usize = MANAGERS[1] + SELECTOR + 4;
        const REDIRECTED: [u8; 9] = [0xe8, 0x12, 0x34, 0x56, 0x00, 0x0f, 0x1f, 0x40, 0x00];
        const BAD_NOP: [u8; 9] = [0xe8, 0x12, 0x34, 0x56, 0x00, 0x90, 0x90, 0x90, 0x90];

        let all_sites: Vec<Site> = sites().collect();
        let run = |tls_bytes: &[u8], tls_redirected: bool| {
            checks_with(IMAGE_SIZE, tls_redirected, |location, length| {
                if location == LOCK_TLS_LOAD_AT && length == tls_bytes.len() {
                    return Some(tls_bytes);
                }
                if let Some((_, expected, _)) = VERIFY
                    .iter()
                    .find(|&&(v_at, item, _)| v_at == location && item.len() == length)
                {
                    return Some(expected);
                }
                (length == 5)
                    .then(|| {
                        all_sites
                            .iter()
                            .find(|all_site| all_site.at == location)
                            .map(|all_site| all_site.bytes.as_slice())
                    })
                    .flatten()
            })
        };

        assert_eq!(run(&LOCK_TLS_LOAD_RAW, false), Ok(()));
        assert_eq!(run(&REDIRECTED, true), Ok(()));
        assert!(
            run(&REDIRECTED, false).is_err(),
            "redirected bytes must fail when unredirected"
        );
        assert!(
            run(&LOCK_TLS_LOAD_RAW, true).is_err(),
            "raw bytes must fail when redirected"
        );
        assert!(
            run(&BAD_NOP, true).is_err(),
            "non-nop4 tail must fail when redirected"
        );
    }

    #[test]
    fn hooks_keep_their_title_target_signatures() {
        let _: extern "system" fn(usize) -> usize = water_pass_outer;
        let _: extern "system" fn(usize, usize) -> usize = route;
    }

    struct MockState {
        seq: u64,
        waiting: bool,
    }

    impl HasWaiting for MockState {
        fn has_waiting(&self) -> bool {
            self.waiting
        }
    }

    impl GateStatus for loom::sync::atomic::AtomicU8 {
        fn load_acq(&self) -> u8 {
            self.load(loom::sync::atomic::Ordering::Acquire)
        }

        fn fetch_update_acqrel(&self, callback: impl FnMut(u8) -> Option<u8>) -> Result<u8, u8> {
            self.fetch_update(
                loom::sync::atomic::Ordering::AcqRel,
                loom::sync::atomic::Ordering::Acquire,
                callback,
            )
        }
    }

    impl<T> GateMutex<T> for loom::sync::Mutex<T> {
        type Guard<'a>
            = loom::sync::MutexGuard<'a, T>
        where
            T: 'a;

        fn try_acquire(&self) -> Result<Self::Guard<'_>, LockFail> {
            self.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => LockFail::WouldBlock,
                TryLockError::Poisoned(_) => LockFail::Poisoned,
            })
        }
    }

    struct LoomSink {
        latched: loom::sync::atomic::AtomicUsize,
        dropped: loom::sync::atomic::AtomicUsize,
    }

    impl LoomSink {
        fn new() -> Self {
            Self {
                latched: loom::sync::atomic::AtomicUsize::new(0),
                dropped: loom::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn latched(&self) -> usize {
            self.latched.load(loom::sync::atomic::Ordering::SeqCst)
        }

        fn dropped(&self) -> usize {
            self.dropped.load(loom::sync::atomic::Ordering::SeqCst)
        }
    }

    impl GateSink for LoomSink {
        fn on_latch_off(&self, _why: &str) {
            self.latched
                .fetch_add(1, loom::sync::atomic::Ordering::SeqCst);
        }

        fn on_dropped(&self) {
            self.dropped
                .fetch_add(1, loom::sync::atomic::Ordering::SeqCst);
        }
    }

    type LoomGate =
        SharedGate<MockState, loom::sync::atomic::AtomicU8, loom::sync::Mutex<MockState>, LoomSink>;

    fn loom_gate() -> LoomGate {
        let gate = SharedGate::new(
            loom::sync::Mutex::new(MockState {
                seq: 0,
                waiting: false,
            }),
            loom::sync::atomic::AtomicU8::new(0),
            LoomSink::new(),
        );
        gate.activate();
        gate
    }

    #[test]
    fn loom_shared_gate_forbids_concurrent_guards_and_latches_off() {
        loom::model(|| {
            use loom::cell::UnsafeCell;
            use loom::sync::Arc;
            use loom::sync::atomic::{AtomicUsize, Ordering};
            use loom::thread;

            let gate = Arc::new(loom_gate());
            let alive = Arc::new(AtomicUsize::new(0));
            let payload = Arc::new(UnsafeCell::new(0u64));

            let run =
                |gate: Arc<LoomGate>, alive: Arc<AtomicUsize>, payload: Arc<UnsafeCell<u64>>| {
                    thread::spawn(move || {
                        let Some(mut g) = gate.enter(true) else {
                            return false;
                        };
                        assert_eq!(
                            alive.fetch_add(1, Ordering::Relaxed),
                            0,
                            "at most one guard may exist"
                        );
                        let previous = payload.with_mut(|pointer| {
                            // SAFETY: `SharedGuard` guarantees exclusive access; Loom
                            // verifies no concurrent mutable access and causal visibility.
                            unsafe {
                                let this_pointer = *pointer;
                                *pointer = this_pointer + 1;
                                this_pointer
                            }
                        });
                        assert_eq!(
                            g.state().seq,
                            previous,
                            "must observe prior holder's writes"
                        );
                        g.state().seq = previous + 1;
                        assert_eq!(alive.fetch_sub(1, Ordering::Relaxed), 1);
                        true
                    })
                };

            let t1 = run(Arc::clone(&gate), Arc::clone(&alive), Arc::clone(&payload));
            let t2 = run(Arc::clone(&gate), Arc::clone(&alive), Arc::clone(&payload));
            let entered = usize::from(t1.join().expect("t1")) + usize::from(t2.join().expect("t2"));

            assert!(
                entered == 1 || entered == 2,
                "at least one contender enters: {entered}"
            );
            if entered == 2 {
                assert!(gate.is_active());
                assert_eq!(gate.sink.latched(), 0);
            } else {
                assert!(!gate.is_active());
                assert_eq!(gate.sink.latched(), 1);
            }
            let final_payload = payload.with(|pointer| {
                // SAFETY: both worker threads have joined.
                unsafe { *pointer }
            });
            assert_eq!(final_payload, entered as u64);
            assert_eq!(gate.state.lock().expect("state").seq, entered as u64);
        });
    }

    #[test]
    fn loom_shared_gate_handoff_under_guest_lock_publishes_state() {
        loom::model(|| {
            use loom::cell::UnsafeCell;
            use loom::sync::{Arc, Mutex as LoomMutex};
            use loom::thread;

            let guest_lock = Arc::new(LoomMutex::new(()));
            let gate = Arc::new(loom_gate());
            let payload = Arc::new(UnsafeCell::new(0u64));

            let run = |guest: Arc<LoomMutex<()>>,
                       gate: Arc<LoomGate>,
                       payload: Arc<UnsafeCell<u64>>| {
                thread::spawn(move || {
                    let _guest = guest.lock().expect("guest lock");
                    let mut enter_result = gate.enter(true).expect("guest lock serializes enter");
                    let previous = payload.with_mut(|pointer| {
                        // SAFETY: serialized by the modeled guest lock and `SharedGuard`.
                        unsafe {
                            let this_pointer = *pointer;
                            *pointer = this_pointer + 1;
                            this_pointer
                        }
                    });
                    assert_eq!(enter_result.state().seq, previous);
                    enter_result.state().seq = previous + 1;
                    enter_result.state().waiting = previous == 0;
                    drop(enter_result);
                })
            };

            let t1 = run(
                Arc::clone(&guest_lock),
                Arc::clone(&gate),
                Arc::clone(&payload),
            );
            let t2 = run(
                Arc::clone(&guest_lock),
                Arc::clone(&gate),
                Arc::clone(&payload),
            );
            t1.join().expect("t1");
            t2.join().expect("t2");

            assert!(gate.is_active());
            assert_eq!(gate.sink.latched(), 0);
            assert_eq!(gate.sink.dropped(), 0);
            let final_payload = payload.with(|pointer| {
                // SAFETY: both worker threads have joined.
                unsafe { *pointer }
            });
            assert_eq!(final_payload, 2);
            let final_state = gate.state.lock().expect("state");
            assert_eq!(final_state.seq, 2);
            assert!(!final_state.waiting);
        });
    }

    #[test]
    fn loom_shared_gate_drop_and_latch_off_counts_waiting_set_once() {
        loom::model(|| {
            use loom::sync::Arc;
            use loom::thread;

            // Waiting set installed while active: `SharedGuard::drop` and a
            // concurrent `latch_off` must together count the drop exactly once.
            let gate = Arc::new(loom_gate());
            let g1 = Arc::clone(&gate);
            let holder = thread::spawn(move || {
                let mut enter_result = g1.enter(true).expect("single holder");
                enter_result.state().waiting = true;
                drop(enter_result);
            });
            let g2 = Arc::clone(&gate);
            let latcher = thread::spawn(move || {
                g2.latch_off("concurrent fault");
            });
            holder.join().expect("holder");
            latcher.join().expect("latcher");

            assert!(!gate.is_active());
            assert_eq!(gate.sink.latched(), 1);
            assert_eq!(gate.sink.dropped(), 1);
        });
    }

    #[test]
    fn loom_shared_gate_active_check_and_latch_off_agree_on_drop_count() {
        loom::model(|| {
            use loom::sync::Arc;
            use loom::thread;

            // Mirrors `end()`: only installs a waiting set if `is_active()` is
            // still true under the guard. `dropped()` must equal `deferred`.
            let gate = Arc::new(loom_gate());
            let g1 = Arc::clone(&gate);
            let holder = thread::spawn(move || {
                let mut enter_result = g1.enter(true).expect("single holder");
                let deferred = g1.is_active();
                enter_result.state().waiting = deferred;
                drop(enter_result);
                deferred
            });
            let g2 = Arc::clone(&gate);
            let latcher = thread::spawn(move || {
                g2.latch_off("concurrent fault");
            });
            let deferred = holder.join().expect("holder");
            latcher.join().expect("latcher");

            assert!(!gate.is_active());
            assert_eq!(gate.sink.latched(), 1);
            assert_eq!(gate.sink.dropped(), usize::from(deferred));
        });
    }

    #[test]
    fn loom_shared_gate_unowned_lock_latches_off_and_counts_dropped_waiter() {
        loom::model(|| {
            use loom::sync::Arc;
            use loom::thread;

            let gate = Arc::new(loom_gate());
            let g1 = Arc::clone(&gate);
            let holder = thread::spawn(move || {
                let mut enter_result = g1.enter(true).expect("holder owns guest locks");
                enter_result.state().waiting = true;
                drop(enter_result);
            });
            let g2 = Arc::clone(&gate);
            let bad = thread::spawn(move || {
                assert!(
                    g2.enter(false).is_none(),
                    "missing guest lock ownership must fail"
                );
            });
            holder.join().expect("holder");
            bad.join().expect("bad");

            assert!(!gate.is_active());
            assert_eq!(gate.sink.latched(), 1);
            assert_eq!(gate.sink.dropped(), 1);
        });
    }

    #[test]
    fn shared_gate_poisoned_mutex_latches_off_and_rejects_reentry() {
        struct StdSink {
            latched: AtomicUsize,
            dropped: AtomicUsize,
        }
        impl GateSink for StdSink {
            fn on_latch_off(&self, _why: &str) {
                self.latched.fetch_add(1, Relaxed);
            }
            fn on_dropped(&self) {
                self.dropped.fetch_add(1, Relaxed);
            }
        }

        let gate = SharedGate::new(
            Mutex::new(MockState {
                seq: 0,
                waiting: false,
            }),
            AtomicU8::new(0),
            StdSink {
                latched: AtomicUsize::new(0),
                dropped: AtomicUsize::new(0),
            },
        );
        gate.activate();

        let panicked = catch_unwind(AssertUnwindSafe(|| {
            let mut enter_result = gate.enter(true).expect("initial enter");
            enter_result.state().waiting = true;
            panic!("simulated hook panic");
        }));
        assert!(panicked.is_err());
        // Mirrors `guarded()`: unwind calls `latch_off` after the guard dropped.
        gate.latch_off("a hook panicked");

        assert!(!gate.is_active());
        assert_eq!(gate.sink.latched.load(Relaxed), 1);
        assert_eq!(gate.sink.dropped.load(Relaxed), 1);
        // Subsequent enter observes `LockFail::Poisoned`, returns `None`, and
        // neither re-warns nor double-counts the dropped waiting set.
        assert!(gate.enter(true).is_none());
        assert_eq!(gate.sink.latched.load(Relaxed), 1);
        assert_eq!(gate.sink.dropped.load(Relaxed), 1);
    }

    #[test]
    fn try_lock_probe_skips_when_held_and_recovers_after_poison() {
        let mutex = Mutex::new(ProbeLedger::new());
        {
            let _held = mutex.lock().expect("initial lock");
            assert!(
                try_lock_probe(&mutex).is_none(),
                "contended probe mutex must skip instead of blocking a title thread"
            );
        }
        assert!(
            try_lock_probe(&mutex).is_some(),
            "uncontended probe mutex must acquire"
        );

        let panicked = catch_unwind(AssertUnwindSafe(|| {
            let mut this_mutex = mutex.lock().expect("lock before panic");
            this_mutex.rotated(1);
            panic!("simulated probe panic");
        }));
        assert!(panicked.is_err());
        let recovered =
            try_lock_probe(&mutex).expect("advisory poison must still allow non-blocking reads");
        assert_eq!(recovered.rotations, 1);
    }
}
