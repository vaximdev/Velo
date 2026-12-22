//! Diagnostics: every buffer creation seen in the two heaps, with what
//! became of it (registered, or why not), and the asks that find no
//! registered object named by the creation they fall in (the miss count).
//!
//! The creations are kept from their creation to their release
//! (`gbuf_release_parts` for memory the buffer owned, `gbuf_release` for
//! borrowed memory); one that allocated memory takes the place of every
//! record over it. Records on borrowed memory may lie over another's. In
//! diagnostics builds each miss is counted by the innermost
//! creation holding its address (what became of it, borrowed or not, its
//! creation chain), or, inside none, by its 64 KiB page and the ask's title
//! return chain.

use crate::wcheap;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::rings::chain_words;
use super::{Heap, OUT_WORDS, Object, Out};
use crate::writers::{DEPTH, title_chain, title_chain_within};

/// What became of a creation.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Verdict {
    /// An object of the class, in this heap.
    Registered(Heap),
    /// Left out of the class.
    Out(Out),
    /// No class: a texture.
    Texture,
    /// No class: not decided (an empty buffer).
    Undecided,
}

impl Verdict {
    pub(crate) fn words(self, borrowed: bool) -> String {
        let subject = match self {
            Verdict::Registered(Heap::WcHeap) => "registered (write-combined heap)",
            Verdict::Registered(Heap::Coherent) => "registered (coherent heap)",
            Verdict::Out(reason) => OUT_WORDS[reason as usize],
            Verdict::Texture => "no class (a texture)",
            Verdict::Undecided => "no class (not decided)",
        };
        if borrowed {
            format!("borrowed memory, {subject}")
        } else {
            subject.to_owned()
        }
    }
}

struct Creation {
    len: usize,
    borrowed: bool,
    verdict: Verdict,
    chain: [u64; DEPTH],
    /// The creator's bind flags and mem_flags, and whether it ran inside
    /// `gbuf_ring_fill` (a ring member), as the creation hook read them
    /// (`crate::wcheap::creation_under_way`); `None`: not under way.
    flags: Option<(u16, u16, bool)>,
}

/// A creation seen in the two heaps, as the finders (`crate::askwhy`,
/// `crate::writers`) name it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Desc {
    pub(crate) start: usize,
    pub(crate) len: usize,
    pub(crate) borrowed: bool,
    pub(crate) verdict: Verdict,
    /// Bind flags, mem_flags, a ring member (`None`: not read).
    pub(crate) flags: Option<(u16, u16, bool)>,
    pub(crate) chain: [u64; DEPTH],
}

/// What names a group of creations: everything but the start and size.
pub(crate) type Kind = (bool, Verdict, Option<(u16, u16, bool)>, [u64; DEPTH]);

impl Desc {
    fn of(begin: usize, creation: &Creation) -> Desc {
        Desc {
            start: begin,
            len: creation.len,
            borrowed: creation.borrowed,
            verdict: creation.verdict,
            flags: creation.flags,
            chain: creation.chain,
        }
    }

    pub(crate) fn kind(&self) -> Kind {
        (self.borrowed, self.verdict, self.flags, self.chain)
    }

    /// Its bind, mem_flags with the GPU's kind and the readback mark (bit 2
    /// of the GPU's kind, `(mem_flags >> 3) & 3`), a ring member, what
    /// became of it, its creator.
    pub(crate) fn kind_words(category: &Kind) -> String {
        let (borrowed, verdict, flag_bits, chain) = category;
        let flag_bits = match flag_bits {
            Some((bind, memory_flags, ring)) => format!(
                "bind {bind:#x}, mem_flags {memory_flags:#x} (CPU's kind {}, GPU's kind {}{}){}",
                memory_flags & 3,
                (memory_flags >> 3) & 3,
                if (memory_flags >> 3) & 2 != 0 {
                    ", the readback mark"
                } else {
                    ""
                },
                if *ring { ", a ring member" } else { "" },
            ),
            None => "flags not read".to_owned(),
        };
        format!(
            "{flag_bits}, {}, created by {}",
            verdict.words(*borrowed),
            chain_words(chain)
        )
    }

    /// As [`Desc::kind_words`], with its start and size first.
    pub(crate) fn words(&self) -> String {
        format!(
            "{} B at {:#x}, {}",
            self.len,
            self.start,
            Desc::kind_words(&self.kind())
        )
    }
}

/// By start and order of creation.
static CREATIONS: Mutex<BTreeMap<(usize, u64), Creation>> = Mutex::new(BTreeMap::new());
static SEQ: AtomicU64 = AtomicU64::new(0);

fn creations() -> MutexGuard<'static, BTreeMap<(usize, u64), Creation>> {
    CREATIONS.lock().unwrap_or_else(|error| error.into_inner())
}

/// A creation of `[start, start + len)` in the two heaps returned true;
/// `object`: the object of the class it made (its chain is taken from it).
pub(crate) fn seen(
    begin: usize,
    length: usize,
    borrowed: bool,
    verdict: Verdict,
    object: Option<&Object>,
) {
    if length == 0 {
        return;
    }
    let chain = object.map_or_else(title_chain, |this_object| this_object.chain);
    let flag_bits = wcheap::creation_under_way();
    let sequence = SEQ.fetch_add(1, Relaxed);
    let finish = begin.saturating_add(length);
    let mut mapping = creations();
    if !borrowed {
        // Memory just allocated: what was recorded over it is gone.
        let missing: Vec<(usize, u64)> = mapping
            .range(..(finish, 0))
            .rev()
            .take(64)
            .filter(|(k, c)| k.0 + c.len > begin)
            .map(|(k, _)| *k)
            .collect();
        for item in missing {
            mapping.remove(&item);
        }
    }
    mapping.insert(
        (begin, sequence),
        Creation {
            len: length,
            borrowed,
            verdict,
            chain,
            flags: flag_bits,
        },
    );
}

/// Records looked at back from an address (a creation starting before it
/// that holds it lies among them: records over one another are few).
const BACK: usize = 64;

/// The innermost creation holding `address` (the smallest), if any.
pub(crate) fn holding(address: usize) -> Option<Desc> {
    let mapping = creations();
    innermost(&mapping, address)
}

fn innermost(b_tree_map: &BTreeMap<(usize, u64), Creation>, address: usize) -> Option<Desc> {
    b_tree_map
        .range(..=(address, u64::MAX))
        .rev()
        .take(BACK)
        .filter(|(k, c)| address < k.0 + c.len)
        .min_by_key(|(_, c)| c.len)
        .map(|(k, c)| Desc::of(k.0, c))
}

/// The creations sharing a byte with `[from, to)`, by start (at most
/// `most`; the count of all of them).
pub(crate) fn meeting(origin: usize, destination: usize, most: usize) -> (Vec<Desc>, usize) {
    let mapping = creations();
    let mut descriptors: Vec<Desc> = Vec::new();
    let mut n = 0;
    let mut earlier = 0;
    for (k, c) in mapping.range(..(destination, 0)).rev() {
        if k.0 < origin {
            earlier += 1;
            if earlier > BACK {
                break;
            }
            if k.0 + c.len <= origin {
                continue;
            }
        }
        n += 1;
        if descriptors.len() < most {
            descriptors.push(Desc::of(k.0, c));
        }
    }
    descriptors.reverse();
    (descriptors, n)
}

/// Bytes of `[from, to)` by the innermost creation holding each (`None`:
/// in none), in address order. Only the 64 creations meeting it that
/// start highest are looked at: bytes of any others count as in none.
pub(crate) fn pieces(origin: usize, destination: usize) -> Vec<(usize, usize, Option<Desc>)> {
    let (meet, _) = meeting(origin, destination, 64);
    if meet.is_empty() {
        return vec![(origin, destination, None)];
    }
    let mut cuts: Vec<usize> = vec![origin, destination];
    for item in &meet {
        cuts.push(item.start.clamp(origin, destination));
        cuts.push((item.start + item.len).clamp(origin, destination));
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut output: Vec<(usize, usize, Option<Desc>)> = Vec::new();
    for pair in cuts.windows(2) {
        let (left, right) = (pair[0], pair[1]);
        let minimum_by_key_result = meet
            .iter()
            .filter(|this_meet| this_meet.start <= left && right <= this_meet.start + this_meet.len)
            .min_by_key(|this_meet| this_meet.len)
            .copied();
        match output.last_mut() {
            Some(latest) if latest.1 == left && latest.2 == minimum_by_key_result => {
                latest.1 = right
            }
            _ => output.push((left, right, minimum_by_key_result)),
        }
    }
    output
}

/// The buffer at `start` was released (`borrowed`: its memory was the
/// caller's): its records go.
pub(crate) fn gone(begin: usize, borrowed: bool) {
    let mut mapping = creations();
    let missing: Vec<(usize, u64)> = mapping
        .range((begin, 0)..=(begin, u64::MAX))
        .filter(|(_, c)| c.borrowed == borrowed)
        .map(|(k, _)| *k)
        .collect();
    for item in missing {
        mapping.remove(&item);
    }
}

/// A miss inside a creation: (what became of it, borrowed, its chain).
type InKey = (Verdict, bool, [u64; DEPTH]);

#[derive(Default)]
struct InRow {
    asks: u64,
    /// Of them ending past the creation's end, and by how much at most.
    crossing: u64,
    over: usize,
    /// The last creation's start and bytes.
    start: usize,
    len: usize,
}

/// A miss inside no creation: (64 KiB page, the ask's title chain).
type PageKey = (usize, [u64; DEPTH]);

struct PageRow {
    asks: u64,
    min: usize,
    max: usize,
}

/// At most this many page rows; asks beyond them are counted only.
const PAGE_ROWS: usize = 4096;

static INSIDE: Mutex<Option<HashMap<InKey, InRow>>> = Mutex::new(None);
static OUTSIDE: Mutex<Option<HashMap<PageKey, PageRow>>> = Mutex::new(None);
/// Misses inside a creation, inside none, inside none past the page rows.
static NAMED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// An ask for `[address, end)` in the two heaps found no registered
/// object (with the check on): counted by the creation it falls in.
pub(crate) fn missed(address: usize, finish: usize) {
    let hit = {
        let mapping = creations();
        mapping
            .range(..=(address, u64::MAX))
            .rev()
            .take(64)
            .filter(|(k, c)| address < k.0 + c.len)
            .min_by_key(|(_, c)| c.len)
            .map(|(k, c)| (k.0, c.len, c.verdict, c.borrowed, c.chain))
    };
    match hit {
        Some((begin, length, verdict, borrowed, chain)) => {
            NAMED[0].fetch_add(1, Relaxed);
            let mut table_rows = INSIDE.lock().unwrap_or_else(|error| error.into_inner());
            let table_row = table_rows
                .get_or_insert_with(HashMap::new)
                .entry((verdict, borrowed, chain))
                .or_default();
            table_row.asks += 1;
            if finish > begin + length {
                table_row.crossing += 1;
                table_row.over = table_row.over.max(finish - (begin + length));
            }
            table_row.start = begin;
            table_row.len = length;
        }
        None => {
            let chain = title_chain_within::<48>();
            let size = finish - address;
            let mut table_rows = OUTSIDE.lock().unwrap_or_else(|error| error.into_inner());
            let table_rows = table_rows.get_or_insert_with(HashMap::new);
            let lookup_key = (address >> 16, chain);
            if let Some(table_row) = table_rows.get_mut(&lookup_key) {
                table_row.asks += 1;
                table_row.min = table_row.min.min(size);
                table_row.max = table_row.max.max(size);
                NAMED[1].fetch_add(1, Relaxed);
            } else if table_rows.len() < PAGE_ROWS {
                table_rows.insert(
                    lookup_key,
                    PageRow {
                        asks: 1,
                        min: size,
                        max: size,
                    },
                );
                NAMED[1].fetch_add(1, Relaxed);
            } else {
                NAMED[2].fetch_add(1, Relaxed);
            }
        }
    }
}

/// Rows printed per table.
const ROWS: usize = 12;

/// The report lines.
pub(crate) fn report() {
    let (now, by_verdict) = {
        let mapping = creations();
        let mut hash_map: HashMap<(Verdict, bool), (u64, u64)> = HashMap::new();
        for item in mapping.values() {
            let or_default_result = hash_map.entry((item.verdict, item.borrowed)).or_default();
            or_default_result.0 += 1;
            or_default_result.1 += item.len as u64;
        }
        (mapping.len(), hash_map)
    };
    let mut kinds: Vec<((Verdict, bool), (u64, u64))> = by_verdict.into_iter().collect();
    kinds.sort_by_key(|category| Reverse(category.1.0));
    let kinds: Vec<String> = kinds
        .iter()
        .map(|((v, second), (n, raw_bytes))| {
            format!(
                "{} {n} ({:.1} MB)",
                v.words(*second),
                *raw_bytes as f64 / 1e6
            )
        })
        .collect();
    tracing::debug!(
        "  buffer objects, creations seen in the two heaps and not released: {now}; by what became of them: {}",
        if kinds.is_empty() {
            "none".to_owned()
        } else {
            kinds.join(", ")
        },
    );
    let inside: Vec<String> = {
        let table_rows = INSIDE.lock().unwrap_or_else(|error| error.into_inner());
        let mut table_rows: Vec<(&InKey, &InRow)> = table_rows.iter().flatten().collect();
        table_rows.sort_by_key(|table_row| Reverse(table_row.1.asks));
        table_rows.iter()
            .take(ROWS)
            .map(|((verdict, borrowed, chain), r)| {
                format!(
                    "{} asks ({} ending past its end, by up to {} B): {}, {} B at {:#x}, created by {}",
                    r.asks,
                    r.crossing,
                    r.over,
                    verdict.words(*borrowed),
                    r.len,
                    r.start,
                    chain_words(chain)
                )
            })
            .collect()
    };
    let outside: Vec<String> = {
        let table_rows = OUTSIDE.lock().unwrap_or_else(|error| error.into_inner());
        let mut table_rows: Vec<(&PageKey, &PageRow)> = table_rows.iter().flatten().collect();
        table_rows.sort_by_key(|table_row| Reverse(table_row.1.asks));
        table_rows
            .iter()
            .take(ROWS)
            .map(|((page, chain), r)| {
                format!(
                    "page {:#x}: {} asks of {} to {} B, asked by {}",
                    page << 16,
                    r.asks,
                    r.min,
                    r.max,
                    chain_words(chain)
                )
            })
            .collect()
    };
    tracing::debug!(
        "  buffer objects, the misses named since the start: {} inside a creation seen \
         in the two heaps, {} inside none ({} more past {PAGE_ROWS} page rows, not named); by the creation they fall \
         in, the {ROWS} most: {}",
        NAMED[0].load(Relaxed),
        NAMED[1].load(Relaxed),
        NAMED[2].load(Relaxed),
        if inside.is_empty() {
            "none".to_owned()
        } else {
            inside.join("; ")
        },
    );
    tracing::debug!(
        "  buffer objects, the misses inside no creation since the start by 64 KiB page and the ask's title chain, the \
         {ROWS} most: {}",
        if outside.is_empty() {
            "none".to_owned()
        } else {
            outside.join("; ")
        },
    );
}
