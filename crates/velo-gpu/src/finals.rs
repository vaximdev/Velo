//! Final ranges of title memory: bytes the title said, through one of its
//! own calls, it will not write until a later call of its own says
//! otherwise. Host copies take them once per generation and then neither
//! ask the write watch or the guards about them nor copy them again.
//!
//! Each class of final range has its own title events (the front end's
//! detours) and its own counts; the mechanism is this one:
//!
//! - [`Class::Streamed`] (`crate::streamed`): a streamed resource's
//!   physical chunks, from their placement to their release.
//! - [`Class::WcHeap`] (`crate::wcheap`): a buffer of the title's
//!   write-combined heap, from the end of a write lock (or
//!   its creation with initial data) to the next lock, its release, or a
//!   fresh allocation over it.
//!
//! A final range has a generation no other range has had. A new event over
//! a final range replaces it; the class's own ends end it. A host copy of
//! title memory (`crate::shadow::Shadow`) takes the bytes of a final range
//! from title memory once per generation, and from then on neither asks the
//! write watch or the guards about them nor copies them again
//! ([`refresh`]). Outside final ranges, and for a range that stopped being
//! final, everything is as before.
//!
//! **The layer's own writes.** The title's statements are about its CPU.
//! The layer writes title memory too: a storage read it performs, a title
//! copy it carries out in title memory, what shaders wrote put back after a
//! submission. A final range such a write touches stops being final before
//! the write ([`written`]), and the write watch and the guards cover it as
//! before.
//!
//! Diagnostics builds count all of it per class in the frame lines
//! ([`report`]) and, with the class's check switch, check the title's
//! statement: a checksum of each final range's title bytes is taken at its
//! first copy, and each time a copy of it is passed over (once a frame per
//! range), and when a lock of the title's opens over it, the title's bytes
//! are checksummed again; a difference is counted and said once per range,
//! with the title's callers of the event that made the range final.

use crate::streamed;
use std::collections::BTreeMap;
use std::sync::MutexGuard;
use std::sync::RwLockReadGuard;
use std::sync::RwLockWriteGuard;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};

/// The classes of final ranges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Class {
    /// A streamed resource's physical chunk (`crate::streamed`).
    Streamed = 0,
    /// A buffer of the write-combined heap (`crate::wcheap`).
    WcHeap = 1,
}

#[cfg(feature = "diagnostics")]
pub(crate) const CLASSES: usize = 2;

/// A final range: title addresses `[start, end)` (for a streamed chunk the
/// address the GPU is given).
pub(crate) struct Final {
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// No other range has had it.
    pub(crate) generation: u64,
    pub(crate) class: Class,
    /// Where the class's title calls name it: a streamed chunk's address in
    /// window A; a write-combined buffer's memory (its allocation, which a
    /// release names).
    pub(crate) origin: usize,
    /// Which title event made it final (diagnostics: the check says it).
    #[cfg(feature = "diagnostics")]
    pub(crate) how: &'static str,
    /// The title's frames above that event (diagnostics, with the class's
    /// check switch: the check says them).
    #[cfg(feature = "diagnostics")]
    chain: [u64; crate::writers::DEPTH],
    #[cfg(feature = "diagnostics")]
    check: check::State,
}

/// Final ranges by start; they never overlap.
static FINALS: RwLock<BTreeMap<usize, Arc<Final>>> = RwLock::new(BTreeMap::new());
/// The lowest start and highest end any final range had (never narrowed):
/// most ranges asked about lie outside, and are answered without a lock.
static SPAN: [AtomicUsize; 2] = [AtomicUsize::new(usize::MAX), AtomicUsize::new(0)];
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn finals() -> RwLockReadGuard<'static, BTreeMap<usize, Arc<Final>>> {
    FINALS.read().unwrap_or_else(|error| error.into_inner())
}

fn finals_mut() -> RwLockWriteGuard<'static, BTreeMap<usize, Arc<Final>>> {
    FINALS.write().unwrap_or_else(|error| error.into_inner())
}

/// Whether `[from, to)` may share a byte with a final range. No lock.
#[inline]
pub(crate) fn touches(origin: usize, destination: usize) -> bool {
    origin < destination && origin < SPAN[1].load(Relaxed) && destination > SPAN[0].load(Relaxed)
}

/// The final ranges sharing a byte with `[from, to)`, in address order.
fn overlapping(
    b_tree_map: &BTreeMap<usize, Arc<Final>>,
    origin: usize,
    destination: usize,
) -> Vec<Arc<Final>> {
    // Ranges do not overlap, so their ends rise with their starts.
    let mut v: Vec<Arc<Final>> = b_tree_map
        .range(..destination)
        .rev()
        .take_while(|(_, f)| f.end > origin)
        .map(|(_, f)| f.clone())
        .collect();
    v.reverse();
    v
}

/// Whether the byte at `at` lies in a final range of `class`.
pub(crate) fn in_class(class: Class, location: usize) -> bool {
    touches(location, location + 1)
        && overlapping(&finals(), location, location + 1)
            .iter()
            .any(|item| item.class == class)
}

/// The final ranges sharing a byte with `[from, to)`, in address order
/// (diagnostics: the write-combined heap's refreshes are classified by
/// them).
#[cfg(feature = "diagnostics")]
pub(crate) fn meeting(origin: usize, destination: usize) -> Vec<Arc<Final>> {
    if !touches(origin, destination) {
        return Vec::new();
    }
    overlapping(&finals(), origin, destination)
}

/// Why final ranges stopped being final.
#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Ended {
    /// An event of the title's over them (counted only).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    Replaced,
    /// `xmem_stream_free_single_chunk_q`.
    Released,
    /// `xmem_resource_map_release_q`: a tiny chunk, or a map going back
    /// whole.
    ReleasedInMap,
    /// A write of ours that puts what shaders wrote back into title memory.
    CopiedBack,
    /// Any other write of ours: a storage read, a title copy carried out
    /// in title memory.
    Written,
    /// A write lock of the title's opened over them (`tex_lock`).
    LockOpened,
    /// The buffer's memory went back to the heap (`gbuf_release_parts`).
    BufferReleased,
    /// A buffer's fresh allocation over them (`gbuf_create_resource`
    /// without initial data).
    Allocated,
}

#[cfg(feature = "diagnostics")]
pub(crate) const ENDS: usize = 8;

/// Takes the final ranges sharing a byte with `[from, to)` out of the
/// registry and counts them under `why`.
fn end_in(
    b_tree_map: &mut BTreeMap<usize, Arc<Final>>,
    origin: usize,
    destination: usize,
    reason: Ended,
) {
    let missing = overlapping(b_tree_map, origin, destination);
    for item in &missing {
        b_tree_map.remove(&item.start);
    }
    gone_for(&missing, reason);
}

/// Diagnostics: `gone` stopped being final for `why`.
fn gone_for(missing: &[Arc<Final>], why: Ended) {
    #[cfg(feature = "diagnostics")]
    for item in missing {
        counts::gone(item.class, item.end - item.start);
        counts::ended(item.class, why);
        if item.class == Class::WcHeap && matches!(why, Ended::CopiedBack | Ended::Written) {
            crate::wcheap::ended_by_us(item);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (missing, why);
}

/// Ends the final ranges sharing a byte with `[from, to)`, counted under
/// `why`; the write lock only if there are any.
pub(crate) fn end(origin: usize, destination: usize, why: Ended) {
    if !touches(origin, destination) {
        return;
    }
    let over = overlapping(&finals(), origin, destination);
    if over.is_empty() {
        return;
    }
    // A lock of the title's is open and its pointer not yet back with the
    // title: the last moment the range's bytes are as its event left them.
    #[cfg(feature = "diagnostics")]
    if matches!(why, Ended::LockOpened) {
        for item in &over {
            check::again(item, "the next lock");
        }
    }
    drop(over);
    end_in(&mut finals_mut(), origin, destination, why);
}

/// Ends the final ranges of `class` whose origin is `origin`, from `origin`
/// on in address order (a buffer's: they lie in its allocation, which
/// starts at its origin and holds no other buffer's).
pub(crate) fn end_origin(class: Class, origin: usize, reason: Ended) {
    if !touches(origin, usize::MAX) {
        return;
    }
    let mine = |b_tree_map: &BTreeMap<usize, Arc<Final>>| -> Vec<usize> {
        b_tree_map
            .range(origin..)
            .take_while(|(_, f)| f.class == class && f.origin == origin)
            .map(|(&begin, _)| begin)
            .collect()
    };
    if mine(&*finals()).is_empty() {
        return;
    }
    let mut mapping = finals_mut();
    let starts = mine(&*mapping);
    let missing: Vec<Arc<Final>> = starts
        .iter()
        .filter_map(|start| mapping.remove(start))
        .collect();
    drop(mapping);
    gone_for(&missing, reason);
}

/// `[start, end)` is final from now on, of `class`, with a new generation,
/// in place of any final range it overlaps. `how` names the title event
/// (diagnostics). Returns the range's generation.
pub(crate) fn make(
    class: Class,
    begin: usize,
    finish: usize,
    origin: usize,
    how: &'static str,
) -> u64 {
    let generation = GENERATION.fetch_add(1, Relaxed);
    #[cfg(feature = "diagnostics")]
    let chain = if check::on(class) {
        crate::writers::title_chain()
    } else {
        Default::default()
    };
    let mut mapping = finals_mut();
    end_in(&mut mapping, begin, finish, Ended::Replaced);
    #[cfg(feature = "diagnostics")]
    counts::made(class, finish - begin);
    #[cfg(not(feature = "diagnostics"))]
    let _ = how;
    mapping.insert(
        begin,
        Arc::new(Final {
            start: begin,
            end: finish,
            generation,
            class,
            origin,
            #[cfg(feature = "diagnostics")]
            how,
            #[cfg(feature = "diagnostics")]
            chain,
            #[cfg(feature = "diagnostics")]
            check: Default::default(),
        }),
    );
    SPAN[0].fetch_min(begin, Relaxed);
    SPAN[1].fetch_max(finish, Relaxed);
    generation
}

/// A write of ours into title memory `[at, at + len)` is about to be made
/// (`crate::watch`: `writing`, `our_write`, `opening`; `crate::host`'s
/// title copies); `copy_back`: it puts what shaders wrote back. What is
/// final there stops being so: the write watch and the guards see the
/// write, as everywhere else. Addresses in the streaming pager's window A
/// are found at their window-B address too.
pub(crate) fn written(location: usize, length: usize, copy_back: bool) {
    if length == 0 {
        return;
    }
    let reason = if copy_back {
        Ended::CopiedBack
    } else {
        Ended::Written
    };
    let destination = location.saturating_add(length);
    end(location, destination, reason);
    if let Some(bound) = streamed::alias(location) {
        end(bound, bound.saturating_add(length), reason);
    }
}

/// The runtime changed what title memory `[at, at + len)` shows. The pager
/// unmaps a chunk's pages only after its release, and the runtime's own
/// remapping of a view maps the same pages again at the same addresses:
/// nothing final changes. Counted where it meets a final range (the
/// premise is that no new bytes come of it; the check would see them).
pub(crate) fn remapped(location: usize, length: usize) {
    #[cfg(feature = "diagnostics")]
    if touches(location, location.saturating_add(length)) {
        for item in overlapping(&finals(), location, location.saturating_add(length)) {
            counts::add(item.class, counts::REMAPS, 1);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (location, length);
}

/// What a host copy holds of final ranges: per range (by start), its
/// generation and the parts of it copied at that generation, in order and
/// apart.
#[derive(Default)]
pub(crate) struct Held(Mutex<BTreeMap<usize, (u64, Vec<(usize, usize)>)>>);

impl Held {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<usize, (u64, Vec<(usize, usize)>)>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// `[a, b)` of `f` is in the copy now, at `f`'s generation.
    fn mark(&self, f: &Final, number: usize, this_number: usize) {
        let mut retained = self.lock();
        let record = retained
            .entry(f.start)
            .or_insert_with(|| (f.generation, Vec::new()));
        if record.0 != f.generation {
            // Another generation took the entry meanwhile: what was copied
            // here is not its bytes.
            return;
        }
        let pieces = &mut record.1;
        pieces.push((number, this_number));
        pieces.sort_unstable();
        let mut joined: Vec<(usize, usize)> = Vec::with_capacity(pieces.len());
        for &(item, this_item) in pieces.iter() {
            match joined.last_mut() {
                Some(latest) if item <= latest.1 => latest.1 = latest.1.max(this_item),
                _ => joined.push((item, this_item)),
            }
        }
        *pieces = joined;
    }

    /// Diagnostics: how many bytes of `[a, b)` of `f` the copy holds at
    /// `f`'s generation.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn holds(&self, f: &Final, number: usize, this_number: usize) -> usize {
        let retained = self.lock();
        match retained.get(&f.start) {
            Some((generation, pieces)) if *generation == f.generation => {
                (this_number - number)
                    - missing(pieces, number, this_number)
                        .iter()
                        .map(|item| item.1 - item.0)
                        .sum::<usize>()
            }
            _ => 0,
        }
    }
}

/// `[a, b)` without `parts` (in order, apart).
fn missing(pieces: &[(usize, usize)], number: usize, this_number: usize) -> Vec<(usize, usize)> {
    let mut output = Vec::new();
    let mut location = number;
    for &(item, this_item) in pieces {
        if this_item <= location {
            continue;
        }
        if item >= this_number {
            break;
        }
        if item > location {
            output.push((location, item));
        }
        location = location.max(this_item);
        if location >= this_number {
            break;
        }
    }
    if location < this_number {
        output.push((location, this_number));
    }
    output
}

/// Which reader brings a host copy up to date ([`refresh`]).
#[derive(Clone, Copy)]
pub(crate) enum Path {
    /// A refresh of a buffer's host copy at submission
    /// (`crate::shadow::Shadow::update`).
    Refresh,
    /// A root view taken by the engine's size
    /// (`crate::shadow::Shadow::take_exact`).
    BySize,
}

/// Brings `[from, to)` of a host copy up to date as far as final ranges
/// go: the parts of final ranges the copy does not hold at their current
/// generation are copied with `copy` (from title memory into the copy,
/// returning the bytes it counts) and noted in `held`; the parts it holds
/// are left alone, nothing asked. Returns the parts outside final ranges,
/// in order, for the caller to bring up to date as before, and what `copy`
/// returned in all. `None` if no final range meets `[from, to)`: nothing
/// was done.
pub(crate) fn refresh(
    retained: &Held,
    origin: usize,
    destination: usize,
    file_path: Path,
    mut duplicate: impl FnMut(usize, usize) -> usize,
) -> Option<(Vec<(usize, usize)>, usize)> {
    if !touches(origin, destination) {
        return None;
    }
    let finals = overlapping(&finals(), origin, destination);
    if finals.is_empty() {
        return None;
    }
    let mut plain = Vec::new();
    let mut upload: Vec<(usize, usize, &Arc<Final>)> = Vec::new();
    #[cfg(feature = "diagnostics")]
    let mut passed: Vec<&Arc<Final>> = Vec::new();
    #[cfg(feature = "diagnostics")]
    let mut skipped = [0usize; CLASSES];
    {
        let mut this_retained = retained.lock();
        // Entries of ranges no longer final, inside what is asked: gone.
        this_retained.retain(|&begin, (generation, _)| {
            !(origin <= begin && begin < destination)
                || finals.iter().any(|this_finals| {
                    this_finals.start == begin && this_finals.generation == *generation
                })
        });
        let mut location = origin;
        for item in &finals {
            let (left, right) = (item.start.max(origin), item.end.min(destination));
            if location < left {
                plain.push((location, left));
            }
            let record = this_retained
                .entry(item.start)
                .or_insert_with(|| (item.generation, Vec::new()));
            if record.0 != item.generation {
                *record = (item.generation, Vec::new());
            }
            let desired = missing(&record.1, left, right);
            #[cfg(feature = "diagnostics")]
            {
                let taking: usize = desired
                    .iter()
                    .map(|this_desired| this_desired.1 - this_desired.0)
                    .sum();
                if taking < right - left {
                    skipped[item.class as usize] += right - left - taking;
                    passed.push(item);
                }
            }
            upload.extend(desired.into_iter().map(|(x, y)| (x, y, item)));
            location = right;
        }
        if location < destination {
            plain.push((location, destination));
        }
    }
    let mut copied = 0;
    for &(left, right, item) in &upload {
        copied += duplicate(left, right);
        retained.mark(item, left, right);
        #[cfg(feature = "diagnostics")]
        {
            counts::uploaded(item.class, file_path, right - left);
            check::taken(item);
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let nothing_else = upload.is_empty() && plain.is_empty();
        let mut met = [false; CLASSES];
        for item in &finals {
            met[item.class as usize] = true;
        }
        for class in [Class::Streamed, Class::WcHeap] {
            if met[class as usize] {
                counts::skipped(class, file_path, skipped[class as usize], nothing_else);
            }
        }
        for item in passed {
            check::passed(item);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = file_path;
    Some((plain, copied))
}

/// Diagnostics: a root view bound with the engine's size, `[at, at +
/// len)`: counted as lying in one streamed chunk's final range, partly in
/// such ranges, or in none.
#[cfg(feature = "diagnostics")]
pub(crate) fn view_bound(location: usize, length: usize) {
    let finish = location.saturating_add(length.max(1));
    let over: Vec<Arc<Final>> = if touches(location, finish) {
        overlapping(&finals(), location, finish)
            .into_iter()
            .filter(|item| item.class == Class::Streamed)
            .collect()
    } else {
        Vec::new()
    };
    let which = match over.as_slice() {
        [] => counts::VIEWS_OUTSIDE,
        [f] if f.start <= location && finish <= f.end => counts::VIEWS_INSIDE,
        _ => counts::VIEWS_PARTLY,
    };
    counts::add(Class::Streamed, which, 1);
}

/// Diagnostics: who reads title memory, as the reader says just before the
/// read ([`reading`]); the reads inside final ranges are counted by it
/// ([`read`]).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Reader {
    /// Nothing said: fills of list memory, descriptors, compares and
    /// checks of ours.
    Other = 0,
    /// A buffer's refresh as before (pages never copied, said written, not
    /// watched).
    Refresh,
    /// A root view taken by the engine's size.
    BySize,
    /// A final range's one copy.
    Once,
    /// The check's checksums.
    Check,
}

#[cfg(feature = "diagnostics")]
pub(crate) const READERS: usize = 5;

#[cfg(feature = "diagnostics")]
thread_local! {
    static READING: std::cell::Cell<Reader> = const { std::cell::Cell::new(Reader::Other) };
}

/// Diagnostics: the next read of title memory on this thread is made by
/// `reader`.
#[cfg(feature = "diagnostics")]
pub(crate) fn reading(reader: Reader) {
    READING.set(reader);
}

/// Diagnostics: title memory `[from, from + len)` was read (the regions'
/// `read_any`, which every read goes through): the bytes of it inside
/// final ranges are counted by the reader, per class.
#[cfg(feature = "diagnostics")]
pub(crate) fn read(origin: usize, length: usize) {
    let reader = READING.replace(Reader::Other);
    let destination = origin.saturating_add(length);
    if !touches(origin, destination) {
        return;
    }
    for item in overlapping(&finals(), origin, destination) {
        counts::add(
            item.class,
            counts::READ_INSIDE + reader as usize,
            (item.end.min(destination) - item.start.max(origin)) as u64,
        );
    }
}

/// The counts per class, taken by the classes' reports.
#[cfg(feature = "diagnostics")]
pub(crate) mod counts {
    use std::array;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::{CLASSES, Class, ENDS, Ended, Path, READERS};

    /// Final ranges now and their bytes.
    static NOW: [[AtomicU64; 2]; CLASSES] = [const { [const { AtomicU64::new(0) }; 2] }; CLASSES];

    /// Ranges made final, and their bytes.
    pub(crate) const MADE: usize = 0;
    pub(crate) const MADE_BYTES: usize = 1;
    /// By [`Ended`] ([`ENDS`]).
    pub(crate) const ENDED: usize = 2;
    pub(crate) const REMAPS: usize = ENDED + ENDS;
    /// By [`Path`] (two): pieces passed over, their bytes, refreshes
    /// passed over whole (nothing asked, nothing copied); uploads and
    /// their bytes.
    pub(crate) const SKIPS: usize = REMAPS + 1;
    pub(crate) const SKIP_BYTES: usize = SKIPS + 2;
    pub(crate) const SKIPPED_WHOLE: usize = SKIP_BYTES + 2;
    pub(crate) const UPLOADS: usize = SKIPPED_WHOLE + 2;
    pub(crate) const UPLOAD_BYTES: usize = UPLOADS + 2;
    pub(crate) const VIEWS_INSIDE: usize = UPLOAD_BYTES + 2;
    pub(crate) const VIEWS_PARTLY: usize = VIEWS_INSIDE + 1;
    pub(crate) const VIEWS_OUTSIDE: usize = VIEWS_PARTLY + 1;
    /// Bytes read inside final ranges, by `Reader` ([`READERS`]).
    pub(crate) const READ_INSIDE: usize = VIEWS_OUTSIDE + 1;
    pub(crate) const CHECKS: usize = READ_INSIDE + READERS;
    pub(crate) const CHECK_BYTES: usize = CHECKS + 1;
    pub(crate) const N: usize = CHECK_BYTES + 1;

    /// Per frame (taken at each report).
    static FRAME: [[AtomicU64; N]; CLASSES] = [const { [const { AtomicU64::new(0) }; N] }; CLASSES];
    /// Since the start: ranges ended by copy-backs (final ranges shaders
    /// wrote), checked ranges whose title bytes differed, ranges whose
    /// bytes could not be read for a checksum.
    static EVER: [[AtomicU64; 3]; CLASSES] = [const { [const { AtomicU64::new(0) }; 3] }; CLASSES];
    pub(crate) const EVER_COPIED_BACK: usize = 0;
    pub(crate) const EVER_CHANGED: usize = 1;
    pub(crate) const EVER_UNREADABLE: usize = 2;

    pub(crate) fn add(class: Class, subject: usize, number: u64) {
        FRAME[class as usize][subject].fetch_add(number, Relaxed);
    }

    /// The counts since the last take.
    pub(crate) fn take(class: Class) -> [u64; N] {
        array::from_fn(|i| FRAME[class as usize][i].swap(0, Relaxed))
    }

    /// Final ranges now and their bytes.
    pub(crate) fn now(class: Class) -> (u64, u64) {
        (
            NOW[class as usize][0].load(Relaxed),
            NOW[class as usize][1].load(Relaxed),
        )
    }

    pub(crate) fn ever(class: Class, subject: usize) -> u64 {
        EVER[class as usize][subject].load(Relaxed)
    }

    pub(super) fn ever_add(class: Class, subject: usize) -> u64 {
        EVER[class as usize][subject].fetch_add(1, Relaxed) + 1
    }

    pub(super) fn made(class: Class, size: usize) {
        add(class, MADE, 1);
        add(class, MADE_BYTES, size as u64);
        NOW[class as usize][0].fetch_add(1, Relaxed);
        NOW[class as usize][1].fetch_add(size as u64, Relaxed);
    }

    pub(super) fn gone(class: Class, size: usize) {
        NOW[class as usize][0].fetch_sub(1, Relaxed);
        NOW[class as usize][1].fetch_sub(size as u64, Relaxed);
    }

    pub(super) fn ended(class: Class, why: Ended) {
        add(class, ENDED + why as usize, 1);
        if matches!(why, Ended::CopiedBack) {
            ever_add(class, EVER_COPIED_BACK);
        }
    }

    pub(super) fn skipped(class: Class, file_path: Path, raw_bytes: usize, entire: bool) {
        if raw_bytes > 0 {
            add(class, SKIPS + file_path as usize, 1);
            add(class, SKIP_BYTES + file_path as usize, raw_bytes as u64);
        }
        if entire {
            add(class, SKIPPED_WHOLE + file_path as usize, 1);
        }
    }

    pub(super) fn uploaded(class: Class, file_path: Path, raw_bytes: usize) {
        add(class, UPLOADS + file_path as usize, 1);
        add(class, UPLOAD_BYTES + file_path as usize, raw_bytes as u64);
    }
}

/// The class's check switch (`VELO_STREAMED_FINAL_CHECK=1`,
/// `VELO_WCHEAP_FINAL_CHECK=1`): whether the title's bytes of final
/// ranges stay what their first copy took.
#[cfg(feature = "diagnostics")]
pub(crate) mod check {
    use crate::frame;
    use crate::host;
    use std::env;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use std::sync::{Mutex, OnceLock};

    use super::{CLASSES, Class, Final, Reader, counts};

    pub(crate) fn on(class: Class) -> bool {
        static ON: [OnceLock<bool>; CLASSES] = [const { OnceLock::new() }; CLASSES];
        *ON[class as usize].get_or_init(|| {
            let (variable, words) = match class {
                Class::Streamed => (
                    "VELO_STREAMED_FINAL_CHECK",
                    "streamed chunks checked (VELO_STREAMED_FINAL_CHECK=1): each final range's title bytes are \
                     checksummed at its first copy and again, once a frame, whenever a copy of it is passed over",
                ),
                Class::WcHeap => (
                    "VELO_WCHEAP_FINAL_CHECK",
                    "write-combined heap checked (VELO_WCHEAP_FINAL_CHECK=1): each final range's title bytes are \
                     checksummed at its first copy and again, once a frame, whenever a copy of it is passed over; no \
                     lock of the title's is open on a final range, so a change is a write outside every lock seen",
                ),
            };
            let enabled = env::var_os(variable).is_some_and(|value| value == "1");
            if enabled {
                tracing::debug!("{words}");
            }
            enabled
        })
    }

    /// A final range's checksum and what the check did with it.
    #[derive(Default)]
    pub(super) struct State {
        /// Taken at the range's first copy: `None` not yet, `Some(None)` its
        /// bytes could not be read.
        sum: Mutex<Option<Option<u64>>>,
        /// The frame (plus one) it was last checksummed again in.
        frame: AtomicU64,
        /// Its difference was said.
        said: AtomicBool,
    }

    /// The checksum of title memory `[start, end)`, read as a copy reads
    /// it; `None` if a page of it cannot be read.
    fn sum(class: Class, begin: usize, finish: usize) -> Option<u64> {
        thread_local! {
            static SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        SCRATCH.with(|s| {
            let mut s = s.borrow_mut();
            s.clear();
            s.resize(finish - begin, 0);
            super::reading(Reader::Check);
            if !host::read_into(begin as *const u8, &mut s) {
                return None;
            }
            counts::add(class, counts::CHECK_BYTES, (finish - begin) as u64);
            let digest = blake3::hash(&s);
            let mut first = [0u8; 8];
            first.copy_from_slice(&digest.as_bytes()[..8]);
            Some(u64::from_le_bytes(first))
        })
    }

    /// A copy took part of `f` from title memory: its checksum is taken
    /// if it has none.
    pub(super) fn taken(f: &Final) {
        if !on(f.class) {
            return;
        }
        let mut retained = f
            .check
            .sum
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if retained.is_none() {
            let current_time = sum(f.class, f.start, f.end);
            if current_time.is_none() {
                counts::ever_add(f.class, counts::EVER_UNREADABLE);
            }
            *retained = Some(current_time);
        }
    }

    /// A copy passed over part of `f`: once a frame, its title bytes are
    /// checksummed again and held against the first.
    pub(super) fn passed(f: &Final) {
        if !on(f.class) {
            return;
        }
        let frame = frame::current() + 1;
        if f.check.frame.swap(frame, Relaxed) == frame {
            return;
        }
        again(f, "a copy passing over it");
    }

    /// `f`'s title bytes are checksummed again and held against the first
    /// (`found`: at what).
    pub(super) fn again(f: &Final, found: &'static str) {
        if !on(f.class) {
            return;
        }
        let Some(Some(first)) = *f
            .check
            .sum
            .lock()
            .unwrap_or_else(|error| error.into_inner())
        else {
            return;
        };
        counts::add(f.class, counts::CHECKS, 1);
        let Some(current_time) = sum(f.class, f.start, f.end) else {
            return;
        };
        // The range ended while its bytes were read (a lock of the title's
        // opened, a release, a placement): what was read may be the next
        // write, which says nothing about this range.
        if current_time != first
            && !super::finals()
                .get(&f.start)
                .is_some_and(|value| value.generation == f.generation)
        {
            return;
        }
        // A write of ours ends the range before it is made
        // (`super::written`): a range still final whose bytes differ was
        // written by something else.
        if current_time != first && !f.check.said.swap(true, Relaxed) {
            let n = counts::ever_add(f.class, counts::EVER_CHANGED);
            match f.class {
                Class::Streamed => tracing::warn!(
                    address = format_args!("{:#x}", f.start),
                    title_address = format_args!("{:#x}", f.origin),
                    size = f.end - f.start,
                    generation = f.generation,
                    ranges_so_far = n,
                    "streamed chunks: a final range's title bytes changed after its placement \
                     (VELO_STREAMED_FINAL_CHECK; said once per range)"
                ),
                Class::WcHeap => tracing::warn!(
                    address = format_args!("{:#x}", f.start),
                    buffer = format_args!("{:#x}", f.origin),
                    size = f.end - f.start,
                    generation = f.generation,
                    made_final_by = f.how,
                    its_callers = crate::writers::chain_text(&f.chain),
                    found_at = found,
                    ranges_so_far = n,
                    "write-combined heap: a final range's title bytes changed with no lock of the title's open on it \
                     (VELO_WCHEAP_FINAL_CHECK; said once per range)"
                ),
            }
        }
    }
}

/// The frame lines of each class, with the regions' (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    streamed::report(frames);
    crate::wcheap::report(frames);
}
