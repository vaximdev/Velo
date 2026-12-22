//! Diagnostics: the textures behind two picture faults, named where the
//! other lines only total them. Counts
//! only; nothing here changes what is drawn.
//!
//! - Texture views stages bind (the table and list entries a stage names,
//!   `crate::draw` `readable`) whose host texture lacks the bytes of a
//!   level inside the view's level range: for a texture of
//!   `crate::texevents`' registry, its levels from the one its last read
//!   found all there ([`bound`]); for a texture object whose host copy
//!   the title's events feed, whether pages were missing at its last fill.
//!   By texture, most bound first. Programs that pick textures by an
//!   index they compute read the heap without a bind: they are not seen
//!   here.
//! - Host slots made at once to show a registry texture while a list that
//!   may run before its first copy was unfinished (what the hold of
//!   `crate::texevents::hold` does not cover), by what the slot showed, and
//!   of them those a list of a submission not finished then had bound
//!   through a table entry ([`bind`], [`submitted`], [`in_flight`]): a
//!   draw that read the new texture before its copy.

use crate::host;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// How a bound texture view stands. Registry textures: every viewed level's
/// bytes there at its last read; its first copy not drained at the bind
/// (its bytes read at the drain, which runs before the list); no read of
/// it ever had bytes (its uploads dropped); pages of a viewed level not
/// there at its last read (zeros shown). Texture objects the title's
/// events feed: fed; fed, with pages not there at its last fill.
pub(crate) const FULL: usize = 0;
pub(crate) const NOT_DRAINED: usize = 1;
pub(crate) const NEVER: usize = 2;
pub(crate) const MISSING: usize = 3;
pub(crate) const OBJ_FED: usize = 4;
pub(crate) const OBJ_MISSING: usize = 5;
/// (Defined there: `VELO_FILLED_LEVELS` reads them in every build.)
pub(crate) use crate::texevents::{NEVER_READ, NONE_THERE};

/// Not a kind of its own: a registry view whose first level is finer than
/// the host texture holds (the view is clamped to the levels held, so the
/// texture is drawn coarser than the title shows it).
const CLAMPED: usize = 6;
const KINDS: usize = 7;
const KIND_NAMES: [&str; KINDS] = [
    "all there",
    "first copy not drained",
    "no bytes ever copied",
    "pages of a viewed level not there at its read",
    "fed",
    "fed, pages not there at its last fill",
    "viewed finer than held",
];

/// Whether a bind of this kind names its texture in the line's table.
fn lacking(kind: usize) -> bool {
    matches!(kind, NEVER | MISSING | OBJ_MISSING)
}

/// A texture as the line names it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Tex {
    pub(crate) address: u64,
    pub(crate) bytes: u64,
    pub(crate) width: u64,
    pub(crate) height: u32,
    pub(crate) slices: u32,
    pub(crate) mips: u32,
    pub(crate) format: u32,
    /// A registry texture (else a texture object).
    pub(crate) registry: bool,
}

/// What the binds of one texture found, since the last line.
#[derive(Default)]
struct Row {
    binds: [u64; KINDS],
    /// The last bind's viewed levels (first, end), the first level the
    /// host texture holds, and the first whose bytes were there (registry;
    /// [`NEVER_READ`], [`NONE_THERE`]).
    viewed: (u32, u32),
    held: u32,
    present: u32,
}

static BOUND: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static ROWS: Mutex<Option<HashMap<Tex, Row>>> = Mutex::new(None);

/// A stage bound a view of `tex` (made only if it is named) of the title
/// levels `viewed` (first, end), found as `kind`; `clamped`: the view's
/// first level is finer than `held`, the first the host texture holds.
/// `present`: the first level whose bytes were all there at the texture's
/// last read (registry; [`NEVER_READ`], [`NONE_THERE`]; 0 for objects).
pub(crate) fn bound(
    category: usize,
    clamped: bool,
    texture: impl FnOnce() -> Tex,
    viewed: (u32, u32),
    retained: u32,
    present: u32,
) {
    BOUND[category.min(KINDS - 1)].fetch_add(1, Relaxed);
    if clamped {
        BOUND[CLAMPED].fetch_add(1, Relaxed);
    }
    if !lacking(category) && !clamped {
        return;
    }
    let texture = texture();
    let mut table_rows = ROWS.lock().unwrap_or_else(|error| error.into_inner());
    let table_row = table_rows
        .get_or_insert_with(HashMap::new)
        .entry(texture)
        .or_default();
    table_row.binds[category.min(KINDS - 1)] += 1;
    if clamped {
        table_row.binds[CLAMPED] += 1;
    }
    (table_row.viewed, table_row.held, table_row.present) = (viewed, retained, present);
}

/// What the slot showed when it was made at once from a registry record
/// while a list that may run before the new texture's copy was unfinished
/// (as `crate::texevents`' `SHOWED_` classes): the same texture, nothing,
/// a texture with the record copied into the slot, another texture, the
/// same texture at other levels in place, at another address (the last two
/// are held, not made at once).
const CLASSES: usize = 6;
const CLASS_NAMES: [&str; CLASSES] = [
    "the same texture",
    "nothing",
    "a texture, the record copied",
    "another texture",
    "the same texture at other levels in place",
    "at another address",
];
/// For a slot that showed nothing of the registry: whether the record is
/// the slot's own (the title's view slot a texture event wrote: a first
/// appearance, or the slot again after its texture was released) or a
/// record copied into it.
pub(crate) const BEFORE_OWN: u8 = 0;
pub(crate) const BEFORE_COPIED: u8 = 1;
const BEFORES: usize = 2;
const BEFORE_NAMES: [&str; BEFORES] = [
    "the slot's own record (an event's)",
    "a record copied into it",
];

/// Since the last line: makings at once while exposed, by class, and of
/// them bound by a list in flight ([0], [1]); holds begun while exposed,
/// and of them bound in flight (the reads the hold kept on the old
/// texture); of "another texture", those whose view is the slot's old one
/// but for its address (the same description and first level: a fresh
/// range's swap-in or drop as the title writes it), and of those the ones
/// whose old texture is still in the registry (it could have stood in);
/// of "nothing", by what the slot was made from before.
static AT_ONCE: [[AtomicU64; 2]; CLASSES] = [const { [const { AtomicU64::new(0) }; 2] }; CLASSES];
static HELD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of the holds begun so exposed, those of a slot whose old view is the new
/// one but for its address (a fresh range's swap-in), and of them bound in
/// flight.
static HELD_SAME_LEVELS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static MOVED: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];
static NOTHING_BEFORE: [[AtomicU64; 2]; BEFORES] =
    [const { [const { AtomicU64::new(0) }; 2] }; BEFORES];
/// Since the start: makings at once bound in flight, for the first named.
static NAMED: AtomicU64 = AtomicU64::new(0);

/// A host slot was made at once (`held` false) or held (`held` true) from
/// a registry record while a list that may run before the new texture's
/// copy was unfinished. `class`: what it showed; `moved`: the slot's old
/// view is the new one but for its address, and (the value) its old
/// texture is still in the registry; `before`: for
/// "nothing", what it was made from before; `in_flight`: a list of a
/// submission not finished at the write bound the slot ([`in_flight`]).
/// The first 16 made at once and bound in flight are named (`name`).
pub(crate) fn exposed(
    class: usize,
    retained: bool,
    moved: Option<bool>,
    earlier: u8,
    in_flight: bool,
    name: impl FnOnce() -> String,
) {
    let i = usize::from(in_flight);
    if retained {
        HELD[0].fetch_add(1, Relaxed);
        HELD[1].fetch_add(i as u64, Relaxed);
        if moved.is_some() {
            HELD_SAME_LEVELS[0].fetch_add(1, Relaxed);
            HELD_SAME_LEVELS[1].fetch_add(i as u64, Relaxed);
        }
        return;
    }
    let class = class.min(CLASSES - 1);
    AT_ONCE[class][0].fetch_add(1, Relaxed);
    AT_ONCE[class][1].fetch_add(i as u64, Relaxed);
    if let Some(alive) = moved {
        MOVED[0][0].fetch_add(1, Relaxed);
        MOVED[0][1].fetch_add(i as u64, Relaxed);
        if alive {
            MOVED[1][0].fetch_add(1, Relaxed);
            MOVED[1][1].fetch_add(i as u64, Relaxed);
        }
    }
    if class == 1 {
        let b = usize::from(earlier).min(BEFORES - 1);
        NOTHING_BEFORE[b][0].fetch_add(1, Relaxed);
        NOTHING_BEFORE[b][1].fetch_add(i as u64, Relaxed);
    }
    if in_flight && NAMED.fetch_add(1, Relaxed) < 16 {
        tracing::warn!(
            showed = CLASS_NAMES[class],
            texture = %name(),
            "texture events: a slot was made at once to show a texture whose copy had not run, and a list of a \
             submission not finished then had bound it (a draw read the texture before its bytes)"
        );
    }
}

/// By title slot (its record's handle): the last two submissions whose
/// lists bound it through a table entry, newest first.
static STAMPS: Mutex<Option<HashMap<u64, [u64; 2]>>> = Mutex::new(None);
/// By host list (its address): the title slots of texture views its
/// table entries bound since its reset.
static BINDS: Mutex<Option<HashMap<usize, Vec<u64>>>> = Mutex::new(None);

/// A draw of the list `list` bound the title slot `handle`, a texture
/// view, through a table entry: its host slot, which the list reads when it
/// runs. (A list entry is a slot of the list's own, made at the bind: a
/// later write to the title's slot does not reach it.)
pub(crate) fn bind(list: usize, raw_handle: u64) {
    let mut binds = BINDS.lock().unwrap_or_else(|error| error.into_inner());
    let or_default_result = binds
        .get_or_insert_with(HashMap::new)
        .entry(list)
        .or_default();
    if or_default_result.last() != Some(&raw_handle) {
        or_default_result.push(raw_handle);
    }
}

/// The list `list` was reset: its binds are forgotten.
pub(crate) fn reset(list: usize) {
    if let Some(binds) = BINDS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_mut()
    {
        binds.remove(&list);
    }
}

/// The list `list` runs in submission `number`: the slots its table entries
/// bound are stamped with it.
pub(crate) fn submitted(list: usize, number: u64) {
    let handles = BINDS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .and_then(|binds| binds.get(&list).cloned());
    let Some(handles) = handles.filter(|raw_handle| !raw_handle.is_empty()) else {
        return;
    };
    let mut stamps = STAMPS.lock().unwrap_or_else(|error| error.into_inner());
    let stamps = stamps.get_or_insert_with(HashMap::new);
    for raw_handle in handles {
        let or_default_result = stamps.entry(raw_handle).or_default();
        if or_default_result[0] != number {
            *or_default_result = [number, or_default_result[0]];
        }
    }
}

/// Whether a list of a submission after the last finished and before
/// `before` (the first submission whose lists the new texture's copy goes
/// ahead of) bound the title slot `handle`.
pub(crate) fn in_flight(raw_handle: u64, earlier: u64) -> bool {
    let finished = host::finished();
    let stamps = STAMPS.lock().unwrap_or_else(|error| error.into_inner());
    stamps
        .as_ref()
        .and_then(|this_stamps| this_stamps.get(&raw_handle))
        .is_some_and(|value| value.iter().any(|&item| item > finished && item < earlier))
}

/// The three lines, per frame.
pub(crate) fn report(frames: f64) {
    let per = |number: u64| number as f64 / frames;
    let b = BOUND.each_ref().map(|item| item.swap(0, Relaxed));
    let mut rows: Vec<(Tex, Row)> = ROWS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
        .map(|table_row| table_row.into_iter().collect())
        .unwrap_or_default();
    let total = |table_row: &Row| table_row.binds.iter().sum::<u64>();
    rows.sort_unstable_by(|a, second| {
        total(&second.1)
            .cmp(&total(&a.1))
            .then_with(|| a.0.address.cmp(&second.0.address))
    });
    let level = |number: u32| match number {
        NEVER_READ => "(no read copied)".to_owned(),
        NONE_THERE => "none".to_owned(),
        this_number => this_number.to_string(),
    };
    let top: Vec<String> = rows
        .iter()
        .take(16)
        .map(|(t, r)| {
            let reason: Vec<String> = (0..KINDS)
                .filter(|&this_index| r.binds[this_index] > 0 && (lacking(this_index) || this_index == CLAMPED))
                .map(|this_index| format!("{} {:.1}", KIND_NAMES[this_index], per(r.binds[this_index])))
                .collect();
            format!(
                "{} {:#x}+{:#x} {}x{}x{} format {} levels {}: viewed {}-{}, held from {}, bytes there from {}: {}",
                if t.registry { "placed" } else { "object" },
                t.address,
                t.bytes,
                t.width,
                t.height,
                t.slices,
                t.format,
                t.mips,
                r.viewed.0,
                r.viewed.1.saturating_sub(1),
                r.held,
                level(r.present),
                reason.join(", "),
            )
        })
        .collect();
    tracing::debug!(
        "  texture views stages bound lacking levels, per frame (table and list entries a stage names; programs \
         that pick textures by index are not seen): registry textures with every viewed level's bytes there {:.1}, \
         their first copy not drained at the bind (it runs before the list) {:.1}; lacking the bytes of a viewed \
         level: no bytes ever copied (uploads dropped) {:.2}, pages of a viewed level not there at the last read \
         (zeros) {:.2}; viewed from a level finer than the host texture holds (clamped, drawn coarser) {:.2}; texture \
         objects fed by the title's events {:.1}, fed with pages not there at the last fill {:.2}; by texture, most \
         bound first ({} textures) [{}]",
        per(b[FULL]),
        per(b[NOT_DRAINED]),
        per(b[NEVER]),
        per(b[MISSING]),
        per(b[CLAMPED]),
        per(b[OBJ_FED]),
        per(b[OBJ_MISSING]),
        rows.len(),
        top.join("; "),
    );
    let two = |atomic_u64s: &[AtomicU64; 2]| {
        let [n, f] = atomic_u64s.each_ref().map(|item| item.swap(0, Relaxed));
        format!("{:.2} ({:.2})", per(n), per(f))
    };
    let at_once: Vec<String> = (0..CLASSES)
        .map(|this_index| format!("{} {}", CLASS_NAMES[this_index], two(&AT_ONCE[this_index])))
        .collect();
    let before: Vec<String> = (0..BEFORES)
        .map(|this_index| {
            format!(
                "{} {}",
                BEFORE_NAMES[this_index],
                two(&NOTHING_BEFORE[this_index])
            )
        })
        .collect();
    tracing::debug!(
        "  texture events per frame, slots made at once to show a registry texture while a list that may run before \
         its copy was unfinished (what holds do not cover), and in brackets of them those a list of a submission not \
         finished at the write had bound through a table entry (a draw read the texture before its copy; \
         programs that pick by index are not seen), by what the slot showed: [{}]; of \"another texture\", the slot's \
         old view but for its address (same description and first level: a fresh range's swap-in, held now, so \
         0) {}, of them with the old texture still in the registry {}; of \"nothing\", by whose the record is: \
         [{}]; holds begun while so exposed {} (in brackets: reads the hold kept on the old texture), of them of \
         the slot's old view but for its address {}",
        at_once.join(", "),
        two(&MOVED[0]),
        two(&MOVED[1]),
        before.join(", "),
        two(&HELD),
        two(&HELD_SAME_LEVELS),
    );
}
