//! Diagnostics: why the refreshes of host copies ask what was written
//! (`VELO_ASK_WHY=1`, diagnostics builds; off by default). Nothing here
//! changes what the layer does.
//!
//! The unit is one call of `Shadow::update` (or `Shadow::take_exact`, the
//! by-size path, which never asks) from the submission's batch
//! (`crate::host`'s `Batch::update`). The batch merges every refresh step
//! of one copy between two flushes into one span: those steps are the
//! unit's *members*. Each step carries who scheduled it and how many bytes
//! the title's call declares the reader may read ([`Ask`], given to
//! `Shadow::refresh` by every caller); a unit's tag is its first member's.
//!
//! Per unit: the reservation of its span (`crate::regions`), whether and how
//! often it asked (`watch::writes`, beside `regions::asked`), the ranges it
//! asked about and their time, the bytes said written (pages copied as never
//! copied or written since), or why it asked nothing; the bytes asked about
//! split by the members' declared bytes and by what the title's events say
//! about them (the write-combined heap's buffers, from a registry kept from
//! the hooks of `crate::wcheap`; the coherent heap's by the creation holding
//! them, `crate::bufobj::seen`), and the one reason. Per host copy the same classes, and the
//! creation at its start in either heap (bind, mem_flags with the GPU's kind
//! and the readback mark, a ring member, what became of it, the buffer
//! object there, its creator); every copy that asked about 0.1 MB a frame
//! or more is listed, and every copy that asked at all by the kind of
//! creation at its start. Logged in the frame lines ([`report`]).
//!
//! Outside diagnostics builds only [`Who`] and a zero-sized [`Ask`] exist,
//! so that the callers need no conditions.

#![cfg_attr(not(feature = "diagnostics"), allow(dead_code))]

/// Who scheduled a refresh of a host copy.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub(crate) enum Who {
    /// A root shader resource view the engine's setter gave a size.
    RootSrvSized,
    /// A root shader resource view without one.
    RootSrv,
    RootCbv,
    RootUav,
    Vertex,
    Index,
    /// A view in a descriptor table, by kind.
    TableSrv,
    TableUav,
    TableCbv,
    TableOther,
    /// The views of the view heap that shaders pick by index
    /// (`draw.rs` `heap_buffers`), per copy the span of its views.
    HeapViews,
    /// Indirect arguments (records and counts).
    Indirect,
    /// The source of a title copy.
    CopySource,
    /// The destination of a title copy (or of a read back).
    CopyDest,
    /// A fill of the list's upload memory or a copy taken to the card.
    Fill,
    /// A range of a call of the ray-tracing structure builder.
    RtRange,
    /// A whole copy of title memory a program reaches by address (`crate::memory`).
    RtWhole,
}

#[cfg(feature = "diagnostics")]
const WHOS: usize = 17;
#[cfg(feature = "diagnostics")]
const WHO_WORDS: [&str; WHOS] = [
    "root SRV with an engine size",
    "root SRV without a size",
    "root CBV",
    "root UAV",
    "vertex buffer",
    "index buffer",
    "table SRV",
    "table UAV",
    "table CBV",
    "table view of another kind",
    "view heap picked by index (declared: the span of the copy's views)",
    "indirect arguments",
    "title copy source",
    "title copy destination",
    "fill or copy on the card",
    "ray-tracing builder range",
    "ray-tracing whole copy",
];

/// What a refresh was scheduled for: who, and the bytes from its address
/// the title's call declares (`None`: no size is known). Zero-sized
/// outside diagnostics builds.
#[derive(Clone, Copy)]
pub(crate) struct Ask {
    #[cfg(feature = "diagnostics")]
    who: Who,
    /// `u64::MAX`: unknown.
    #[cfg(feature = "diagnostics")]
    declared: u64,
}

impl Ask {
    #[cfg(feature = "diagnostics")]
    #[inline]
    pub(crate) fn new(who: Who, declared: Option<u64>) -> Ask {
        Ask {
            who,
            declared: declared.unwrap_or(u64::MAX),
        }
    }

    #[cfg(not(feature = "diagnostics"))]
    #[inline]
    pub(crate) fn new(who: Who, declared: Option<u64>) -> Ask {
        let _ = (who, declared);
        Ask {}
    }

    /// Declaring `bytes`.
    #[inline]
    pub(crate) fn sized(who: Who, raw_bytes: u64) -> Ask {
        Ask::new(who, Some(raw_bytes))
    }

    /// With no size known.
    #[inline]
    pub(crate) fn sizeless(who: Who) -> Ask {
        Ask::new(who, None)
    }

    /// Who asked, in words.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn who_words(&self) -> &'static str {
        WHO_WORDS[self.who as usize]
    }

    /// Who asked.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn who(&self) -> Who {
        self.who
    }

    /// The bytes the title's call declares, if it declares any.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn declared(&self) -> Option<u64> {
        (self.declared != u64::MAX).then_some(self.declared)
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) use on::*;

#[cfg(feature = "diagnostics")]
mod on {
    use crate::bufobj;
    use crate::bufobj::seen;
    use crate::queue;
    use crate::regions;
    use crate::shadow::Shadow;
    use crate::wcheap;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::env;
    use std::mem;
    use std::sync::{Mutex, OnceLock};

    use super::{Ask, WHO_WORDS, WHOS, Who};

    /// Whether the table is kept (`VELO_ASK_WHY=1`). Off, nothing here
    /// is reached past this test.
    #[inline]
    pub(crate) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let enabled = env::var_os("VELO_ASK_WHY").is_some_and(|value| value == "1");
            if enabled {
                tracing::debug!(
                    "why refreshes ask (VELO_ASK_WHY=1): every refresh of a host copy is classified by who asked \
                     for it, its declared bytes and the title's events over the bytes it asks about (diagnostics)"
                );
            }
            enabled
        })
    }

    // ----- The unit in progress, per thread -----

    /// What one unit did, noted while it runs on this thread.
    #[derive(Default)]
    struct Record {
        open: bool,
        /// The ranges passed to `watch::writes`.
        asked: Vec<(usize, usize)>,
        ask_us: u64,
        /// Bytes copied as never copied or said written.
        said: u64,
        /// Bytes copied whole with nothing asked (not watched).
        whole: u64,
        /// Bytes left alone under shader writes.
        busy: u64,
        /// Bytes in final ranges (held or copied once).
        finals: u64,
    }

    thread_local! {
        static RECORD: RefCell<Record> = RefCell::new(Record::default());
    }

    fn note(callback: impl FnOnce(&mut Record)) {
        RECORD.with(|r| {
            let mut r = r.borrow_mut();
            if r.open {
                callback(&mut r);
            }
        });
    }

    /// A unit begins on this thread (`Batch::update`, with [`on`]).
    pub(crate) fn begin() {
        RECORD.with(|r| {
            let mut r = r.borrow_mut();
            r.asked.clear();
            (r.ask_us, r.said, r.whole, r.busy, r.finals) = (0, 0, 0, 0, 0);
            r.open = true;
        });
    }

    /// The unit asked which pages of `[first, last)` were written, in `us`.
    pub(crate) fn asked(first: usize, latest: usize, micros: u64) {
        if on() {
            note(|r| {
                r.asked.push((first, latest));
                r.ask_us += micros;
            });
        }
    }

    /// The unit copied `bytes` as never copied before or said written.
    pub(crate) fn said(raw_bytes: usize) {
        if on() {
            note(|r| r.said += raw_bytes as u64);
        }
    }

    /// The unit copied `bytes` whole, asking nothing.
    pub(crate) fn whole(raw_bytes: usize) {
        if on() {
            note(|r| r.whole += raw_bytes as u64);
        }
    }

    /// The unit left `bytes` alone under shader writes.
    pub(crate) fn busy(raw_bytes: usize) {
        if on() {
            note(|r| r.busy += raw_bytes as u64);
        }
    }

    /// The unit met `bytes` in final ranges.
    pub(crate) fn finals(raw_bytes: usize) {
        if on() {
            note(|r| r.finals += raw_bytes as u64);
        }
    }

    // ----- Intervals -----

    /// Sorted, joined.
    fn union(mut v: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
        v.retain(|item| item.0 < item.1);
        v.sort_unstable();
        let mut output: Vec<(usize, usize)> = Vec::with_capacity(v.len());
        for (left, right) in v {
            match output.last_mut() {
                Some(latest) if left <= latest.1 => latest.1 = latest.1.max(right),
                _ => output.push((left, right)),
            }
        }
        output
    }

    /// `a` without `b` (both sorted and joined).
    fn minus(first: &[(usize, usize)], second: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut output = Vec::new();
        for &(item, this_item) in first {
            let mut location = item;
            for &(p, q) in second
                .iter()
                .skip_while(|inner_item| inner_item.1 <= item)
                .take_while(|inner_item| inner_item.0 < this_item)
            {
                if p > location {
                    output.push((location, p));
                }
                location = location.max(q);
            }
            if location < this_item {
                output.push((location, this_item));
            }
        }
        output
    }

    /// Bytes of `[a, b)` inside `v` (sorted and joined).
    fn over(v: &[(usize, usize)], number: usize, this_number: usize) -> u64 {
        let first = v.partition_point(|r| r.1 <= number);
        v[first..]
            .iter()
            .take_while(|item| item.0 < this_number)
            .map(|item| (item.1.min(this_number) - item.0.max(number)) as u64)
            .sum()
    }

    // ----- The write-combined heap's buffers -----
    //
    // Their registry is kept by `crate::wcheap` (`registry`, from the
    // creation, lock and release hooks).

    use crate::wcheap::{meeting, registry as buffers};

    // ----- Classes -----

    /// What the title's events say about bytes asked about.
    const EVENTS: usize = 17;
    const E_NEVER_UAV: usize = 0;
    const E_NEVER: usize = 1;
    const E_INIT: usize = 2;
    const E_INIT_OURS: usize = 3;
    const E_OPEN: usize = 4;
    const E_FINAL: usize = 5;
    const E_LOCKED_OURS: usize = 6;
    const E_LOCKED_OTHER: usize = 7;
    const E_NO_BUFFER: usize = 8;
    const E_ELSEWHERE: usize = 9;
    /// The coherent heap, by the innermost creation holding the bytes
    /// (`crate::bufobj::seen`): a buffer object in the class, one that left
    /// it, a creation left out for a GPU-write bind or for the readback
    /// mark, another creation (textures, other reasons), none.
    const E_COH_OBJECT: usize = 10;
    const E_COH_LEFT: usize = 11;
    const E_COH_GPU: usize = 12;
    const E_COH_READBACK: usize = 13;
    const E_COH_OTHER: usize = 14;
    const E_COH_NONE: usize = 15;
    /// The coherent heap, in a readback object (`crate::copyback::readbacks`):
    /// the GPU's, so asked only through another copy over it.
    const E_COH_RB_OBJECT: usize = 16;
    /// The classes in a few words, for the lines per copy.
    const EVENT_WORDS: [&str; EVENTS] = [
        "no CPU write since creation, GPU-write bind",
        "no CPU write since creation",
        "initial data only",
        "initial data only, ended by a write of ours",
        "inside an open lock",
        "final",
        "write-locked, ended by a write of ours",
        "write-locked, other",
        "in no heap buffer the creation hook saw",
        "elsewhere",
        "coherent heap, in a buffer object of the class",
        "coherent heap, in a buffer object that left the class",
        "coherent heap, in a creation left out for a GPU-write bind",
        "coherent heap, in a creation left out for the readback mark",
        "coherent heap, in another creation",
        "coherent heap, in no creation seen",
        "coherent heap, in a readback object",
    ];

    /// The class in the coherent heap of bytes the creation `d` holds.
    fn coherent_class(descriptor: Option<&crate::bufobj::seen::Desc>) -> usize {
        use crate::bufobj::Out;
        use crate::bufobj::seen::Verdict;
        match descriptor.map(|this_descriptor| {
            (
                this_descriptor.verdict,
                this_descriptor.start,
                this_descriptor.len,
            )
        }) {
            None => E_COH_NONE,
            Some((Verdict::Registered(_), begin, length)) => {
                match bufobj::at(begin).filter(|item| item.len == length) {
                    Some(o) if o.in_class() => E_COH_OBJECT,
                    Some(_) => E_COH_LEFT,
                    None => E_COH_OTHER,
                }
            }
            Some((Verdict::Out(Out::GpuWrite), ..)) => E_COH_GPU,
            Some((Verdict::Out(Out::Readback), ..)) => E_COH_READBACK,
            Some((Verdict::Out(Out::ReadbackObject), ..)) => E_COH_RB_OBJECT,
            Some(_) => E_COH_OTHER,
        }
    }

    /// Bytes of `[a, b)` by [`EVENTS`].
    fn events(number: usize, this_number: usize, output: &mut [u64; EVENTS]) {
        let wc = regions::wc_heap_parts(number, this_number);
        let in_wc: usize = wc.iter().map(|item| item.1 - item.0).sum();
        let remainder = (this_number - number - in_wc) as u64;
        if remainder > 0 {
            let others = minus(&[(number, this_number)], &wc);
            let coherent: Vec<(usize, usize)> = others
                .into_iter()
                .filter(|&(item, this_item)| regions::in_coherent(item, this_item - item))
                .collect();
            if !coherent.is_empty() {
                let mut in_coherent = 0;
                for &(item, this_item) in &coherent {
                    for (x, y, d) in seen::pieces(item, this_item) {
                        output[coherent_class(d.as_ref())] += (y - x) as u64;
                        in_coherent += (y - x) as u64;
                    }
                }
                output[E_ELSEWHERE] += remainder - in_coherent.min(remainder);
            } else {
                output[E_ELSEWHERE] += remainder;
            }
        }
        if wc.is_empty() {
            return;
        }
        // The pieces of the heap's parts, each with its buffer's class: 0
        // none seen, 1 never written (GPU-write bind), 2 never written, 3
        // initial data only, 4 write-locked.
        let mut pieces: Vec<(usize, usize)> = Vec::new();
        let mut kinds: Vec<u8> = Vec::new();
        {
            let mapping = buffers();
            for &(item, this_item) in &wc {
                let mut location = item;
                for (m, buffer) in meeting(&mapping, item, this_item) {
                    let (p, q) = (m.max(item), (m + buffer.len).min(this_item));
                    if p > location {
                        pieces.push((location, p));
                        kinds.push(0);
                    }
                    pieces.push((p, q));
                    kinds.push(match (buffer.write_locks, buffer.initial_data) {
                        (0, false) if buffer.bind & 0x80 != 0 => 1,
                        (0, false) => 2,
                        (0, true) => 3,
                        _ => 4,
                    });
                    location = q;
                }
                if location < this_item {
                    pieces.push((location, this_item));
                    kinds.push(0);
                }
            }
        }
        let states = wcheap::states(&pieces);
        for ((&(p, q), category), [fin, open, ours]) in pieces.iter().zip(kinds).zip(states) {
            let n = (q - p) as u64;
            let (fin, open, ours) = (fin as u64, open as u64, ours as u64);
            match category {
                0 => output[E_NO_BUFFER] += n,
                1 => output[E_NEVER_UAV] += n,
                2 => output[E_NEVER] += n,
                3 => {
                    let ours = ours.min(n);
                    output[E_INIT_OURS] += ours;
                    output[E_INIT] += n - ours;
                }
                _ => {
                    let open = open.min(n);
                    let fin = fin.min(n - open);
                    let ours = ours.min(n - open - fin);
                    output[E_OPEN] += open;
                    output[E_FINAL] += fin;
                    output[E_LOCKED_OURS] += ours;
                    output[E_LOCKED_OTHER] += n - open - fin - ours;
                }
            }
        }
    }

    /// Why a unit asked nothing.
    const NONES: usize = 8;
    const NONE_WORDS: [&str; NONES] = [
        "owned by the GPU",
        "by size (copied whole)",
        "nothing of the copy",
        "not watched (copied whole)",
        "wholly final",
        "wholly under shader writes",
        "final and under shader writes",
        "other",
    ];

    /// The one reason of a unit that asked.
    const REASONS: usize = 6;
    const REASON_WORDS: [&str; REASONS] = [
        "only beyond its declared bytes",
        "only buffers with no CPU write seen since creation",
        "only bytes ended by a write of ours",
        "only bytes in no known buffer or chunk",
        "only inside an open lock",
        "mixed",
    ];
    /// What a mixed one holds.
    const MIX: usize = 6;
    const MIX_WORDS: [&str; MIX] = [
        "beyond declared",
        "no CPU write",
        "ended by ours",
        "no buffer or chunk",
        "open lock",
        "other",
    ];

    // ----- Counts -----

    /// Per (reservation, who).
    #[derive(Default)]
    struct Row {
        units: u64,
        asking: u64,
        askings: u64,
        ask_us: u64,
        refreshed: u64,
        declared: u64,
        unknown_units: u64,
        /// Asked bytes: inside the declared, size unknown, beyond the
        /// declared inside a member, between the members.
        asked: [u64; 4],
        repeats: u64,
        repeats_asked: u64,
        repeats_nothing: u64,
        merged: u64,
        merged_mixed: u64,
    }

    /// Per reservation.
    #[derive(Default)]
    struct Res {
        units: u64,
        /// Distinct copies per frame, summed over frames.
        copies: u64,
        nones: [u64; NONES],
        events: [u64; EVENTS],
        reasons: [u64; REASONS],
        mix: [u64; MIX],
    }

    /// Per host copy.
    #[derive(Default)]
    struct CopyRow {
        start: u64,
        len: u64,
        window: bool,
        base: usize,
        units: u64,
        askings: u64,
        /// Distinct ranges per frame, summed over frames.
        ranges: u64,
        asked: u64,
        said: u64,
        who: [u64; WHOS],
        /// Bytes asked about by [`EVENTS`].
        events: [u64; EVENTS],
        /// The creation at its start when first seen in the report's
        /// span (`crate::bufobj::seen`), and the creations meeting it.
        at_start: Option<Option<crate::bufobj::seen::Desc>>,
        creations: usize,
    }

    #[derive(Default)]
    struct Stats {
        rows: HashMap<(usize, Who), Row>,
        res: HashMap<usize, Res>,
        copies: HashMap<u64, CopyRow>,
        /// The frame the sets are of, and (copy, from, to) and (reservation,
        /// copy) seen in it.
        frame: u64,
        ranges: HashSet<(u64, usize, usize)>,
        seen: HashSet<(usize, u64)>,
        /// Since the start: units, units that asked, askings, asking µs,
        /// bytes asked, repeats that asked for nothing.
        ever: [u64; 6],
    }

    static STATS: Mutex<Option<Stats>> = Mutex::new(None);

    /// Which path a unit took.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Unit {
        Update,
        Exact,
    }

    /// A unit of `shadow` over `[from, to)` ended (`Batch::update`), its
    /// `members` the refresh steps it merged, in order. For
    /// [`Unit::Update`] what [`begin`] opened on this thread is closed.
    pub(crate) fn end(
        shadow: &Shadow,
        origin: usize,
        destination: usize,
        members: &[(usize, usize, Ask)],
        unit: Unit,
    ) {
        let record = if unit == Unit::Update {
            RECORD.with(|r| {
                let mut r = r.borrow_mut();
                r.open = false;
                mem::take(&mut *r)
            })
        } else {
            Record::default()
        };
        let (begin, length) = shadow.span();
        let (origin, destination) = (
            origin.max(begin as usize),
            destination.min((begin + length) as usize),
        );
        let Some(first) = members.first() else { return };
        let who = first.2.who;
        let base = regions::base_of(origin);
        // The members' declared bytes, the bytes of those without a size,
        // and all their bytes.
        let known: Vec<(usize, usize)> = union(
            members
                .iter()
                .filter(|member| member.2.declared != u64::MAX)
                .map(|member| {
                    (
                        member.0,
                        member
                            .0
                            .saturating_add(member.2.declared.min(usize::MAX as u64) as usize),
                    )
                })
                .collect(),
        );
        let unknown: Vec<(usize, usize)> = union(
            members
                .iter()
                .filter(|member| member.2.declared == u64::MAX)
                .map(|member| (member.0, member.0 + member.1))
                .collect(),
        );
        let unknown = minus(&unknown, &known);
        let everything = union(
            members
                .iter()
                .map(|member| (member.0, member.0 + member.1))
                .chain(known.iter().copied())
                .collect(),
        );
        let mut split = [0u64; 4];
        let mut by_event = [0u64; EVENTS];
        let mut asked_bytes = 0u64;
        for &(left, right) in &record.asked {
            let n = (right - left) as u64;
            asked_bytes += n;
            let inside = over(&known, left, right);
            let sizeless = over(&unknown, left, right);
            let between = n - over(&everything, left, right).min(n);
            split[0] += inside;
            split[1] += sizeless;
            split[3] += between;
            split[2] += n.saturating_sub(inside + sizeless + between);
            events(left, right, &mut by_event);
        }
        let requested = !record.asked.is_empty();
        let none = (!requested).then(|| {
            if shadow.owned() {
                0
            } else if unit == Unit::Exact {
                1
            } else if origin >= destination {
                2
            } else if record.whole > 0 {
                3
            } else if record.finals > 0 && record.busy > 0 {
                6
            } else if record.finals > 0 {
                4
            } else if record.busy > 0 {
                5
            } else {
                7
            }
        });
        let reason = requested.then(|| {
            let beyond = split[2] + split[3];
            let never = by_event[E_NEVER_UAV] + by_event[E_NEVER];
            let ours = by_event[E_INIT_OURS] + by_event[E_LOCKED_OURS];
            let nothing = by_event[E_NO_BUFFER] + by_event[E_COH_NONE];
            let open = by_event[E_OPEN];
            let another = asked_bytes.saturating_sub(never + ours + nothing + open);
            let everything = asked_bytes;
            let only = [beyond, never, ours, nothing, open]
                .iter()
                .position(|&item| item >= everything && everything > 0);
            (
                only.unwrap_or(5),
                [beyond, never, ours, nothing, open, another].map(|item| item > 0),
            )
        });
        let merged = members.len() > 1;
        let mixed = members.iter().any(|member| member.2.who != who);
        let declared = over(&known, origin, destination);
        let unknown_size = members.iter().any(|member| member.2.declared == u64::MAX);
        let frame = queue::presented();
        let mut statistics = STATS.lock().unwrap_or_else(|error| error.into_inner());
        let or_insert_with = statistics.get_or_insert_with(Stats::default);
        if or_insert_with.frame != frame {
            or_insert_with.frame = frame;
            or_insert_with.ranges.clear();
            or_insert_with.seen.clear();
        }
        let repeat = !or_insert_with
            .ranges
            .insert((shadow.id(), origin, destination));
        let new_copy = or_insert_with.seen.insert((base, shadow.id()));
        let table_row = or_insert_with.rows.entry((base, who)).or_default();
        table_row.units += 1;
        table_row.asking += u64::from(requested);
        table_row.askings += record.asked.len() as u64;
        table_row.ask_us += record.ask_us;
        table_row.refreshed += destination.saturating_sub(origin) as u64;
        table_row.declared += declared;
        table_row.unknown_units += u64::from(unknown_size);
        for (r, v) in table_row.asked.iter_mut().zip(split) {
            *r += v;
        }
        if repeat {
            table_row.repeats += 1;
            if requested {
                table_row.repeats_asked += 1;
                if record.said == 0 {
                    table_row.repeats_nothing += 1;
                    or_insert_with.ever[5] += 1;
                }
            }
        }
        table_row.merged += u64::from(merged);
        table_row.merged_mixed += u64::from(mixed);
        let resource = or_insert_with.res.entry(base).or_default();
        resource.units += 1;
        resource.copies += u64::from(new_copy);
        if let Some(this_none) = none {
            resource.nones[this_none] += 1;
        }
        for (event, v) in resource.events.iter_mut().zip(by_event) {
            *event += v;
        }
        if let Some((reason, mix)) = reason {
            resource.reasons[reason] += 1;
            if reason == 5 {
                for (r, m) in resource.mix.iter_mut().zip(mix) {
                    *r += u64::from(m);
                }
            }
        }
        let or_default_result = or_insert_with.copies.entry(shadow.id()).or_default();
        (
            or_default_result.start,
            or_default_result.len,
            or_default_result.window,
            or_default_result.base,
        ) = (begin, length, shadow.window(), base);
        if or_default_result.at_start.is_none() {
            let (s0, e0) = (begin as usize, (begin + length) as usize);
            or_default_result.at_start = Some(seen::holding(s0));
            or_default_result.creations = seen::meeting(s0, e0, 0).1;
        }
        for (event, v) in or_default_result.events.iter_mut().zip(by_event) {
            *event += v;
        }
        or_default_result.units += 1;
        or_default_result.askings += record.asked.len() as u64;
        or_default_result.ranges += u64::from(!repeat);
        or_default_result.asked += asked_bytes;
        or_default_result.said += record.said;
        or_default_result.who[who as usize] += 1;
        for (e, v) in or_insert_with.ever.iter_mut().zip([
            1,
            u64::from(requested),
            record.asked.len() as u64,
            record.ask_us,
            asked_bytes,
        ]) {
            *e += v;
        }
    }

    // ----- The report -----

    fn mb(raw_bytes: u64, frames: f64) -> f64 {
        raw_bytes as f64 / 1e6 / frames
    }

    /// The frame lines (from `crate::copystat`, after the final ranges').
    pub(crate) fn report(frames: f64) {
        if !on() {
            return;
        }
        let claimed = {
            let mut statistics = STATS.lock().unwrap_or_else(|error| error.into_inner());
            let this_or_insert_with = statistics.get_or_insert_with(Stats::default);
            (
                mem::take(&mut this_or_insert_with.rows),
                mem::take(&mut this_or_insert_with.res),
                mem::take(&mut this_or_insert_with.copies),
                this_or_insert_with.ever,
            )
        };
        let (table_rows, resource, copies, ever) = claimed;
        let per = |number: u64| number as f64 / frames;
        let units: u64 = resource.values().map(|r| r.units).sum();
        let distinct: u64 = resource.values().map(|r| r.copies).sum();
        let sum = |f: fn(&Row) -> u64| table_rows.values().map(f).sum::<u64>();
        tracing::debug!(
            "  why refreshes ask (VELO_ASK_WHY), per frame: {:.0} refreshes (calls of Shadow::update and take_exact, \
             each the merged steps of one copy) of {:.0} distinct host copies ({:.1} a copy), {:.0} asked what was \
             written in {:.0} askings, {:.1} ms, about {:.1} MB; {:.0} repeat a (copy, range) refreshed earlier in the \
             frame, {:.0} of those asked, {:.0} of those found nothing written (asked for nothing); since the start \
             {} refreshes, {} that asked, {} askings in {:.0} ms about {:.0} MB, {} repeats asked for nothing",
            per(units),
            per(distinct),
            if distinct > 0 {
                units as f64 / distinct as f64
            } else {
                0.0
            },
            per(sum(|r| r.asking)),
            per(sum(|r| r.askings)),
            sum(|r| r.ask_us) as f64 / 1e3 / frames,
            mb(sum(|r| r.asked.iter().sum()), frames),
            per(sum(|r| r.repeats)),
            per(sum(|r| r.repeats_asked)),
            per(sum(|r| r.repeats_nothing)),
            ever[0],
            ever[1],
            ever[2],
            ever[3] as f64 / 1e3,
            ever[4] as f64 / 1e6,
            ever[5],
        );
        if !wcheap::any_buffer() {
            tracing::debug!(
                "  why refreshes ask: no creation of a write-combined heap buffer was seen (the hooks may not be placed \
                 for this build): its bytes count as in no buffer"
            );
        }
        // Rows by (reservation, who), most asking time first.
        let mut table_rows: Vec<((usize, Who), Row)> = table_rows.into_iter().collect();
        table_rows.sort_by(|a, b| b.1.ask_us.cmp(&a.1.ask_us).then(b.1.units.cmp(&a.1.units)));
        let mut names: HashMap<usize, String> = HashMap::new();
        let mut name = |base: usize| {
            names
                .entry(base)
                .or_insert_with(|| regions::describe(base))
                .clone()
        };
        for ((base, who), r) in &table_rows {
            tracing::debug!(
                "  ask-why {} | {}: {:.1} refreshes, {:.1} asking ({:.1} askings, {:.2} ms); {:.2} MB refreshed, {:.2} MB \
                 declared, {:.1} with a size unknown; asked about {:.2} MB inside the declared, {:.2} MB beyond it in \
                 its refreshes, {:.2} MB between merged refreshes, {:.2} MB with the size unknown; {:.1} repeats in the \
                 frame ({:.1} asked, {:.1} for nothing); {:.1} merged from several refreshes ({:.1} with other askers)",
                name(*base),
                WHO_WORDS[*who as usize],
                per(r.units),
                per(r.asking),
                per(r.askings),
                r.ask_us as f64 / 1e3 / frames,
                mb(r.refreshed, frames),
                mb(r.declared, frames),
                per(r.unknown_units),
                mb(r.asked[0], frames),
                mb(r.asked[2], frames),
                mb(r.asked[3], frames),
                mb(r.asked[1], frames),
                per(r.repeats),
                per(r.repeats_asked),
                per(r.repeats_nothing),
                per(r.merged),
                per(r.merged_mixed),
            );
        }
        // Per reservation, most refreshes first.
        let mut resource: Vec<(usize, Res)> = resource.into_iter().collect();
        resource.sort_by(|a, b| b.1.units.cmp(&a.1.units));
        let list = |data_words: &[&str], v: &[u64]| -> String {
            let pieces: Vec<String> = data_words
                .iter()
                .zip(v)
                .filter(|(_, n)| **n > 0)
                .map(|(data_word, n)| format!("{data_word} {:.1}", per(*n)))
                .collect();
            if pieces.is_empty() {
                "none".to_owned()
            } else {
                pieces.join(", ")
            }
        };
        for (base, r) in &resource {
            let e = |number: usize| mb(r.events[number], frames);
            tracing::debug!(
                "  ask-why {}: {:.1} refreshes of {:.1} distinct copies a frame; asked nothing: {}; the one reason of \
                 those that asked: {}{}",
                name(*base),
                per(r.units),
                per(r.copies),
                list(&NONE_WORDS, &r.nones),
                list(&REASON_WORDS, &r.reasons),
                if r.reasons[5] > 0 {
                    format!(" (mixed holding: {})", list(&MIX_WORDS, &r.mix))
                } else {
                    String::new()
                },
            );
            if r.events.iter().any(|&event| event > 0) {
                tracing::debug!(
                    "  ask-why {}: MB asked about by the title's events: write-combined heap: no CPU write since \
                     creation, GPU-write bind {:.2}, without it {:.2}; initial data only, never locked {:.2} (and ended \
                     by a write of ours {:.2}); write-locked: inside an open lock {:.2}, final {:.2}, ended by a write \
                     of ours {:.2}, other {:.2}; in no buffer the creation hook saw {:.2}; coherent heap: in a buffer \
                     object of the class {:.2}, in one that \
                     left it {:.2}, in a creation left out for a GPU-write bind {:.2}, for the readback mark {:.2}, in a \
                     readback object {:.2}, in another creation {:.2}, in no creation seen {:.2}; elsewhere {:.2}",
                    name(*base),
                    e(E_NEVER_UAV),
                    e(E_NEVER),
                    e(E_INIT),
                    e(E_INIT_OURS),
                    e(E_OPEN),
                    e(E_FINAL),
                    e(E_LOCKED_OURS),
                    e(E_LOCKED_OTHER),
                    e(E_NO_BUFFER),
                    e(E_COH_OBJECT),
                    e(E_COH_LEFT),
                    e(E_COH_GPU),
                    e(E_COH_READBACK),
                    e(E_COH_RB_OBJECT),
                    e(E_COH_OTHER),
                    e(E_COH_NONE),
                    e(E_ELSEWHERE),
                );
            }
        }
        // Every copy that asked about 0.1 MB a frame or more, most bytes
        // first, with the creation at its start and its bytes by class.
        use crate::bufobj::seen::{Desc, Kind};
        let class_words = |v: &[u64; EVENTS]| -> String {
            let pieces: Vec<String> = EVENT_WORDS
                .iter()
                .zip(v)
                .filter(|(_, n)| **n > 0)
                .map(|(event_word, n)| format!("{event_word} {:.3}", mb(*n, frames)))
                .collect();
            if pieces.is_empty() {
                "none".to_owned()
            } else {
                pieces.join(", ")
            }
        };
        let object_words = |descriptor: &Desc| -> String {
            match bufobj::at(descriptor.start).filter(|item| item.len == descriptor.len) {
                None => String::new(),
                Some(o) => match o.left_words() {
                    None => "; a buffer object in the class".to_owned(),
                    Some(why) => format!("; a buffer object that left the class by {why}"),
                },
            }
        };
        let mut copies: Vec<(u64, CopyRow)> = copies
            .into_iter()
            .filter(|this_copy| this_copy.1.askings > 0)
            .collect();
        copies.sort_by(|a, b| {
            b.1.asked
                .cmp(&a.1.asked)
                .then(b.1.askings.cmp(&a.1.askings))
        });
        let listed = copies
            .iter()
            .filter(|this_copy| mb(this_copy.1.asked, frames) >= 0.1)
            .count();
        tracing::debug!(
            "  ask-why copies: {} host copies asked; the {listed} that asked about 0.1 MB a frame or more follow, then \
             every copy that asked by the creation at its start",
            copies.len()
        );
        let mapping = buffers();
        for (id, c) in copies.iter().take(listed) {
            let (top, n) = c
                .who
                .iter()
                .enumerate()
                .max_by_key(|(_, n)| **n)
                .map_or((0, 0), |(i, n)| (i, *n));
            let start = c.start as usize;
            let creation = match c.at_start.flatten() {
                Some(d) => format!(
                    "; the creation at its start: {}{}{}",
                    d.words(),
                    object_words(&d),
                    match meeting(&mapping, start, start + 1).next() {
                        Some((m, b)) if m == d.start => format!(
                            "; in the heap's registry: initial data {}, {} write locks{}",
                            if b.initial_data { "yes" } else { "no" },
                            b.write_locks,
                            if b.taken {
                                format!(", the GPU's ({} sent up at unlocks)", b.lock_uploads)
                            } else {
                                String::new()
                            },
                        ),
                        _ => String::new(),
                    },
                ),
                None => "; no creation seen at its start".to_owned(),
            };
            tracing::debug!(
                "  ask-why copy {id} {:#x}+{:#x} ({}, in {}): per frame {:.1} refreshes, {:.1} askings, {:.1} distinct \
                 ranges, {:.2} MB asked about, {:.3} MB said written; asked for most by {} ({:.0}%); MB asked about by \
                 class: {}{creation}; {} creations meet the copy",
                c.start,
                c.len,
                if c.window {
                    "a window outside buffers"
                } else {
                    "a buffer"
                },
                name(c.base),
                per(c.units),
                per(c.askings),
                per(c.ranges),
                mb(c.asked, frames),
                mb(c.said, frames),
                WHO_WORDS[top],
                if c.units > 0 {
                    n as f64 * 100.0 / c.units as f64
                } else {
                    0.0
                },
                class_words(&c.events),
                c.creations,
            );
        }
        drop(mapping);
        // Every copy that asked, by the kind of creation at its start
        // (alike but for start and size) and reservation.
        #[derive(Default)]
        struct Group {
            copies: u64,
            units: u64,
            askings: u64,
            asked: u64,
            said: u64,
            events: [u64; EVENTS],
            who: [u64; WHOS],
            len: (u64, u64),
            /// Copies whose span holds more than the creation at its start.
            wider: u64,
            in_class: u64,
            left: std::collections::BTreeMap<&'static str, u64>,
        }
        let mut groups: HashMap<(usize, Option<Kind>), Group> = HashMap::new();
        for (_, c) in &copies {
            let flatten_result = c.at_start.flatten();
            let g = groups
                .entry((c.base, flatten_result.map(|item| item.kind())))
                .or_default();
            if g.copies == 0 {
                g.len = (u64::MAX, 0);
            }
            g.copies += 1;
            g.units += c.units;
            g.askings += c.askings;
            g.asked += c.asked;
            g.said += c.said;
            for (event, this_event) in g.events.iter_mut().zip(c.events) {
                *event += this_event;
            }
            for (e, v) in g.who.iter_mut().zip(c.who) {
                *e += v;
            }
            g.len = (g.len.0.min(c.len), g.len.1.max(c.len));
            if let Some(this_flatten_result) = flatten_result {
                g.wider += u64::from(
                    c.start < this_flatten_result.start as u64
                        || c.start + c.len
                            > (this_flatten_result.start + this_flatten_result.len) as u64,
                );
                if let Some(o) = bufobj::at(this_flatten_result.start)
                    .filter(|item| item.len == this_flatten_result.len)
                {
                    match o.left_words() {
                        None => g.in_class += 1,
                        Some(why) => *g.left.entry(why).or_default() += 1,
                    }
                }
            }
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by(|a, b| {
            b.1.askings
                .cmp(&a.1.askings)
                .then(b.1.asked.cmp(&a.1.asked))
        });
        for ((base, kind), g) in &groups {
            let (top, n) = g
                .who
                .iter()
                .enumerate()
                .max_by_key(|(_, n)| **n)
                .map_or((0, 0), |(i, n)| (i, *n));
            let objects = if g.in_class + g.left.values().sum::<u64>() == 0 {
                String::new()
            } else {
                let left: Vec<String> = g
                    .left
                    .iter()
                    .map(|(w, n)| format!("{n} that left it by {w}"))
                    .collect();
                format!(
                    "; buffer objects: {} in the class{}{}",
                    g.in_class,
                    if left.is_empty() { "" } else { ", " },
                    left.join(", ")
                )
            };
            tracing::debug!(
                "  ask-why by creation, in {}: {} copies of {} asked, per frame {:.1} refreshes, {:.1} askings, {:.2} MB \
                 asked about, {:.3} MB said written; asked for most by {} ({:.0}%); MB asked about by class: {}; {}{} \
                 ({} copies span more than it)",
                name(*base),
                g.copies,
                if g.len.0 == g.len.1 {
                    format!("{} B", g.len.0)
                } else {
                    format!("{} to {} B", g.len.0, g.len.1)
                },
                per(g.units),
                per(g.askings),
                mb(g.asked, frames),
                mb(g.said, frames),
                WHO_WORDS[top],
                if g.units > 0 {
                    n as f64 * 100.0 / g.units as f64
                } else {
                    0.0
                },
                class_words(&g.events),
                match kind {
                    Some(kind) =>
                        format!("the creation at their start: {}", Desc::kind_words(kind)),
                    None => "no creation seen at their start".to_owned(),
                },
                objects,
                g.wider,
            );
        }
    }
}

impl Who {
    pub(crate) const fn short_name(self) -> &'static str {
        match self {
            Who::RootSrvSized => "root_srv_sized",
            Who::RootSrv => "root_srv",
            Who::RootCbv => "root_cbv",
            Who::RootUav => "root_uav",
            Who::Vertex => "vertex",
            Who::Index => "index",
            Who::TableSrv => "table_srv",
            Who::TableUav => "table_uav",
            Who::TableCbv => "table_cbv",
            Who::TableOther => "table_other",
            Who::HeapViews => "heap_views",
            Who::Indirect => "indirect",
            Who::CopySource => "copy_src",
            Who::CopyDest => "copy_dst",
            Who::Fill => "fill",
            Who::RtRange => "rt_range",
            Who::RtWhole => "rt_whole",
        }
    }
}

impl Ask {
    #[cfg(feature = "diagnostics")]
    pub(crate) const fn short_name(&self) -> &'static str {
        self.who.short_name()
    }

    #[cfg(not(feature = "diagnostics"))]
    pub(crate) const fn short_name(&self) -> &'static str {
        "refresh"
    }
}
