//! Lock-free 2-level 64 KiB direct radix page table for [`super::BUFFERS`].
//!
//! Geometry:
//! - `GRANULE_LOG2 = 16` (`64 KiB` granule = `65,536` bytes)
//! - `LEAF_LOG2 = 16` (`65,536` `AtomicU64` slots per `4 GiB` leaf = `512 KiB`/leaf)
//! - `TOP_LEN = 256` (`256 * 4 GiB = 1 TiB = 1 << 40` byte direct aperture)
//!
//! Each `AtomicU64` leaf cell encodes one of:
//! - `EMPTY_CELL` (`0`): no registered entry overlaps this 64 KiB granule.
//! - `TAG_DIRECT` (`0b01` in bits `62..64`): exactly one registered entry overlaps
//!   this granule (`slot_id` in `0..24`, monotonic `slot_gen` in `24..60`,
//!   `fed_kept` at bit `60`, `materialized` at bit `61`).
//! - `TAG_SPLIT` (`0b10` in bits `62..64`): 2+ registered entries overlap this
//!   granule (`split_id` in `0..24`, monotonic `split_gen` in `24..62`), pointing
//!   to an inline 4-entry `SmallRuns` (spilled `Box<[SplitRun]>` above 4) sorted
//!   in exact reverse `(start, resource)` precedence order.
//!
//! Invalidation and snapshot consistency use a single monotonic even/odd
//! `epoch: AtomicU64` (even = quiescent, odd = writer active under `BUFFERS.write()`),
//! never a 256-slot leaf-count scan.

use std::mem;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock, Weak};

/// Log2 of the 64 KiB radix granule size.
pub(super) const GRANULE_LOG2: u32 = 16;
/// 64 KiB radix granule size in bytes.
#[allow(dead_code)]
pub(super) const GRANULE_SIZE: u64 = 1 << GRANULE_LOG2;
/// Log2 of entries per 4 GiB leaf (65,536 granules).
pub(super) const LEAF_LOG2: u32 = 16;
/// Number of 64 KiB granules in one 4 GiB leaf.
pub(super) const LEAF_LEN: usize = 1 << LEAF_LOG2;
/// Number of 4 GiB top-level entries covering the 1 TiB (40-bit) direct aperture.
pub(super) const TOP_LEN: usize = 256;
/// Exclusive upper bound of the 2-level direct radix aperture (`1 TiB`).
pub(super) const APERTURE_END: u64 = (TOP_LEN as u64) << (GRANULE_LOG2 + LEAF_LOG2);

/// Cap single-entry radix fan-out at `16 GiB` (`262,144` granules) so synthetic
/// huge spans (e.g. `u64::MAX`) fall back cleanly via `overflow_entries` instead
/// of allocating 128 MiB of leaves.
const MAX_RADIX_SPAN_GRANULES: u64 = 1 << 18;

const EMPTY_CELL: u64 = 0;
const TAG_SHIFT: u32 = 62;
const TAG_DIRECT: u64 = 1;
const TAG_SPLIT: u64 = 2;

const SLOT_ID_MASK: u64 = (1u64 << 24) - 1;
const MAX_SLOTS: u32 = 1 << 24;

const DIRECT_GEN_SHIFT: u32 = 24;
const DIRECT_GEN_MASK: u64 = (1u64 << 36) - 1;
const DIRECT_FED_KEPT_BIT: u64 = 1u64 << 60;
const DIRECT_MATERIALIZED_BIT: u64 = 1u64 << 61;

const SPLIT_GEN_SHIFT: u32 = 24;
const SPLIT_GEN_MASK: u64 = (1u64 << 38) - 1;

const SHARD_BITS: u32 = 6;
const NUM_SHARDS: usize = 1 << SHARD_BITS; // 64 cache-line-aligned shards

const TLS_SLOT_CAP: usize = 128;
const TLS_SPLIT_CAP: usize = 16;
const SPLIT_INLINE: usize = 4;

type Leaf = Box<[AtomicU64; LEAF_LEN]>;

#[inline]
fn pack_direct(slot_id: u32, generation: u64, materialized: bool, fed_kept: bool) -> u64 {
    debug_assert!(slot_id < MAX_SLOTS);
    debug_assert!(generation != 0 && generation <= DIRECT_GEN_MASK);
    (TAG_DIRECT << TAG_SHIFT)
        | if materialized {
            DIRECT_MATERIALIZED_BIT
        } else {
            0
        }
        | if fed_kept { DIRECT_FED_KEPT_BIT } else { 0 }
        | ((generation & DIRECT_GEN_MASK) << DIRECT_GEN_SHIFT)
        | u64::from(slot_id)
}

#[inline]
fn pack_split(split_id: u32, generation: u64) -> u64 {
    debug_assert!(split_id < MAX_SLOTS);
    debug_assert!(generation != 0 && generation <= SPLIT_GEN_MASK);
    (TAG_SPLIT << TAG_SHIFT)
        | ((generation & SPLIT_GEN_MASK) << SPLIT_GEN_SHIFT)
        | u64::from(split_id)
}

#[inline]
fn alloc_leaf() -> Leaf {
    let mut vec = Vec::with_capacity(LEAF_LEN);
    vec.resize_with(LEAF_LEN, || AtomicU64::new(EMPTY_CELL));
    vec.into_boxed_slice()
        .try_into()
        .unwrap_or_else(|_| unreachable!())
}

#[inline]
fn alloc_boxed_array<T, const N: usize>(mut initial: impl FnMut() -> T) -> Box<[T; N]> {
    let mut vec = Vec::with_capacity(N);
    vec.resize_with(N, &mut initial);
    vec.into_boxed_slice()
        .try_into()
        .unwrap_or_else(|_| unreachable!())
}

/// One registered buffer span overlapping a split 64 KiB granule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SplitRun {
    start: u64,
    end: u64,
    resource: usize,
    slot_word: u64,
}

impl SplitRun {
    const EMPTY: Self = Self {
        start: 0,
        end: 0,
        resource: 0,
        slot_word: 0,
    };

    #[inline]
    fn slot_id(self) -> u32 {
        (self.slot_word & SLOT_ID_MASK) as u32
    }

    #[inline]
    fn sort_key(self) -> (u64, usize) {
        (self.start, self.resource)
    }
}

/// `SmallVec`-style inline 4-run storage for split 64 KiB granules (zero heap
/// spill for `<= 4` overlapping buffers; spills to `Box<[SplitRun]>` above 4).
/// Always sorted strictly descending by `(start, resource)` to match
/// `BTreeMap::range(..=(address, usize::MAX)).rev()`.
#[derive(Clone, Debug)]
enum SmallRuns {
    Inline {
        len: u8,
        buf: [SplitRun; SPLIT_INLINE],
    },
    Spilled(Box<[SplitRun]>),
}

enum RemoveRunOutcome {
    Empty,
    Single(SplitRun),
    Split(SmallRuns),
}

impl SmallRuns {
    #[inline]
    fn as_slice(&self) -> &[SplitRun] {
        match self {
            Self::Inline {
                len: length,
                buf: buffer,
            } => &buffer[..usize::from(*length)],
            Self::Spilled(slice) => slice,
        }
    }

    fn from_pair_sorted(split_run: SplitRun, this_split_run: SplitRun) -> Self {
        let mut buffer = [SplitRun::EMPTY; SPLIT_INLINE];
        if split_run.sort_key() >= this_split_run.sort_key() {
            buffer[0] = split_run;
            buffer[1] = this_split_run;
        } else {
            buffer[0] = this_split_run;
            buffer[1] = split_run;
        }
        Self::Inline {
            len: 2,
            buf: buffer,
        }
    }

    fn with_inserted(&self, run: SplitRun) -> Self {
        let current = self.as_slice();
        let position = current.partition_point(|r| r.sort_key() > run.sort_key());
        if current.len() < SPLIT_INLINE {
            let mut buffer = [SplitRun::EMPTY; SPLIT_INLINE];
            buffer[..position].copy_from_slice(&current[..position]);
            buffer[position] = run;
            buffer[position + 1..=current.len()].copy_from_slice(&current[position..]);
            Self::Inline {
                len: (current.len() + 1) as u8,
                buf: buffer,
            }
        } else {
            let mut output = Vec::with_capacity(current.len() + 1);
            output.extend_from_slice(&current[..position]);
            output.push(run);
            output.extend_from_slice(&current[position..]);
            Self::Spilled(output.into_boxed_slice())
        }
    }

    fn with_removed(&self, slot_id: u32) -> RemoveRunOutcome {
        let current = self.as_slice();
        let Some(pos) = current
            .iter()
            .position(|this_current| this_current.slot_id() == slot_id)
        else {
            return match current.len() {
                0 => RemoveRunOutcome::Empty,
                1 => RemoveRunOutcome::Single(current[0]),
                _ => RemoveRunOutcome::Split(self.clone()),
            };
        };
        let new_length = current.len() - 1;
        match new_length {
            0 => RemoveRunOutcome::Empty,
            1 => RemoveRunOutcome::Single(current[1 - pos]),
            this_new_length if this_new_length <= SPLIT_INLINE => {
                let mut buffer = [SplitRun::EMPTY; SPLIT_INLINE];
                buffer[..pos].copy_from_slice(&current[..pos]);
                buffer[pos..this_new_length].copy_from_slice(&current[pos + 1..]);
                RemoveRunOutcome::Split(Self::Inline {
                    len: this_new_length as u8,
                    buf: buffer,
                })
            }
            this_new_length => {
                let mut output = Vec::with_capacity(this_new_length);
                output.extend_from_slice(&current[..pos]);
                output.extend_from_slice(&current[pos + 1..]);
                RemoveRunOutcome::Split(Self::Spilled(output.into_boxed_slice()))
            }
        }
    }

    fn with_updated_word(&self, slot_id: u32, new_word: u64) -> Self {
        match self {
            Self::Inline {
                len: length,
                buf: buffer,
            } => {
                let mut following = *buffer;
                for run in &mut following[..usize::from(*length)] {
                    if run.slot_id() == slot_id {
                        run.slot_word = new_word;
                        break;
                    }
                }
                Self::Inline {
                    len: *length,
                    buf: following,
                }
            }
            Self::Spilled(slice) => {
                let mut split_runs: Vec<SplitRun> = slice.to_vec();
                for run in &mut split_runs {
                    if run.slot_id() == slot_id {
                        run.slot_word = new_word;
                        break;
                    }
                }
                Self::Spilled(split_runs.into_boxed_slice())
            }
        }
    }
}

#[derive(Debug)]
struct SplitGranule {
    word: u64,
    runs: SmallRuns,
}

impl SplitGranule {
    #[inline]
    fn find_holder(&self, address: u64, finish: u64) -> Option<SplitRun> {
        self.runs
            .as_slice()
            .iter()
            .copied()
            .find(|run| run.start <= address && run.end >= finish)
    }
}

struct SlotRecord<T> {
    word: u64,
    start: u64,
    end: u64,
    resource: usize,
    has_object: bool,
    shadow: Option<Arc<T>>,
}

impl<T> SlotRecord<T> {
    fn empty() -> Self {
        Self {
            word: EMPTY_CELL,
            start: 0,
            end: 0,
            resource: 0,
            has_object: false,
            shadow: None,
        }
    }
}

#[repr(align(64))]
struct SlotShard<T> {
    entries: RwLock<Vec<SlotRecord<T>>>,
}

impl<T> SlotShard<T> {
    const fn new() -> Self {
        Self {
            entries: RwLock::new(Vec::new()),
        }
    }
}

#[repr(align(64))]
struct SplitShard {
    entries: RwLock<Vec<Option<Arc<SplitGranule>>>>,
}

impl SplitShard {
    const fn new() -> Self {
        Self {
            entries: RwLock::new(Vec::new()),
        }
    }
}

#[repr(align(64))]
struct RadixHeader {
    /// Single monotonic even/odd table epoch:
    /// - even = quiescent table state
    /// - odd  = `BUFFERS` write lock currently held
    epoch: AtomicU64,
    /// Number of entries overlapping `< APERTURE_END` that could not be indexed
    /// in radix leaves (e.g. single span `> 16 GiB` or `slot_id` exhaustion).
    /// Always `0` in normal gameplay.
    overflow_entries: AtomicU32,
}

impl RadixHeader {
    const fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            overflow_entries: AtomicU32::new(0),
        }
    }
}

/// Handle stored on each authoritative `BUFFERS` entry linking it to its
/// radix representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RadixHandle {
    /// Zero-length entry or `start >= APERTURE_END`: not placed in radix leaves.
    Unindexed,
    /// Giant span (`> MAX_RADIX_SPAN_GRANULES`) or slot exhaustion overlapping
    /// `< APERTURE_END`: increments `overflow_entries`.
    Overflow,
    /// Indexed across granules `g_lo..=g_hi` under `slot_id` with packed `word`.
    Indexed {
        slot_id: u32,
        word: u64,
        g_lo: u64,
        g_hi: u64,
    },
}

impl RadixHandle {
    #[inline]
    pub(super) fn has_shadow(&self) -> bool {
        matches!(self, Self::Indexed { .. })
    }
}

/// Writer-side slot/split allocators owned exclusively under `BUFFERS.write()`.
pub(super) struct RadixWriter {
    slot_free: Vec<u32>,
    next_slot: u32,
    split_free: Vec<u32>,
    next_split: u32,
    next_slot_gen: u64,
    next_split_gen: u64,
}

impl RadixWriter {
    pub(super) const fn new() -> Self {
        Self {
            slot_free: Vec::new(),
            next_slot: 0,
            split_free: Vec::new(),
            next_split: 0,
            next_slot_gen: 0,
            next_split_gen: 0,
        }
    }

    #[inline]
    fn alloc_slot_id(&mut self) -> Option<u32> {
        if let Some(identifier) = self.slot_free.pop() {
            return Some(identifier);
        }
        if self.next_slot >= MAX_SLOTS {
            return None;
        }
        let identifier = self.next_slot;
        self.next_slot += 1;
        Some(identifier)
    }

    #[inline]
    fn alloc_split_id(&mut self) -> Option<u32> {
        if let Some(identifier) = self.split_free.pop() {
            return Some(identifier);
        }
        if self.next_split >= MAX_SLOTS {
            return None;
        }
        let identifier = self.next_split;
        self.next_split += 1;
        Some(identifier)
    }

    #[inline]
    fn alloc_slot_gen(&mut self) -> u64 {
        self.next_slot_gen = (self.next_slot_gen % DIRECT_GEN_MASK) + 1;
        self.next_slot_gen
    }

    #[inline]
    fn alloc_split_gen(&mut self) -> u64 {
        self.next_split_gen = (self.next_split_gen % SPLIT_GEN_MASK) + 1;
        self.next_split_gen
    }

    /// Inserts a newly registered entry into `radix` while `BUFFERS.write()` is held.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert<T>(
        &mut self,
        radix: &BufferRadix<T>,
        begin: u64,
        finish: u64,
        resource: usize,
        has_object: bool,
        shadow: Option<Arc<T>>,
        fed_kept: bool,
    ) -> RadixHandle {
        if finish <= begin || begin >= APERTURE_END {
            return RadixHandle::Unindexed;
        }
        let radix_end = finish.min(APERTURE_END);
        let g_low = begin >> GRANULE_LOG2;
        let g_high = (radix_end - 1) >> GRANULE_LOG2;
        if g_high - g_low + 1 > MAX_RADIX_SPAN_GRANULES {
            radix
                .header
                .overflow_entries
                .fetch_add(1, Ordering::Release);
            return RadixHandle::Overflow;
        }
        let Some(slot_id) = self.alloc_slot_id() else {
            radix
                .header
                .overflow_entries
                .fetch_add(1, Ordering::Release);
            return RadixHandle::Overflow;
        };
        let slot_gen = self.alloc_slot_gen();
        let data_word = pack_direct(slot_id, slot_gen, shadow.is_some(), fed_kept);

        // Publish SlotRecord BEFORE storing `word` into any leaf cell.
        let shard_ix = (slot_id as usize) & (NUM_SHARDS - 1);
        let local_ix = (slot_id as usize) >> SHARD_BITS;
        {
            let mut lock_guard = radix.slot_shards[shard_ix]
                .entries
                .write()
                .unwrap_or_else(|error| error.into_inner());
            if lock_guard.len() <= local_ix {
                lock_guard.resize_with(local_ix + 1, SlotRecord::empty);
            }
            lock_guard[local_ix] = SlotRecord {
                word: data_word,
                start: begin,
                end: finish,
                resource,
                has_object,
                shadow,
            };
        }

        let new_run = SplitRun {
            start: begin,
            end: finish,
            resource,
            slot_word: data_word,
        };
        let mut this_g_low = g_low;
        while this_g_low <= g_high {
            let top_ix = (this_g_low >> LEAF_LOG2) as usize;
            let leaf_end_g = (((top_ix as u64) + 1) << LEAF_LOG2) - 1;
            let chunk_high = g_high.min(leaf_end_g);
            let leaf = radix.top[top_ix].get_or_init(alloc_leaf);

            for current_g in this_g_low..=chunk_high {
                let cell = &leaf[(current_g as usize) & (LEAF_LEN - 1)];
                let current = cell.load(Ordering::Relaxed);
                if current == EMPTY_CELL {
                    cell.store(data_word, Ordering::Release);
                    continue;
                }
                match current >> TAG_SHIFT {
                    TAG_DIRECT => {
                        let other_slot = (current & SLOT_ID_MASK) as u32;
                        let other_run = {
                            let s_ix = (other_slot as usize) & (NUM_SHARDS - 1);
                            let l_ix = (other_slot as usize) >> SHARD_BITS;
                            let lock_guard = radix.slot_shards[s_ix]
                                .entries
                                .read()
                                .unwrap_or_else(|error| error.into_inner());
                            let record = &lock_guard[l_ix];
                            debug_assert_eq!(record.word, current);
                            SplitRun {
                                start: record.start,
                                end: record.end,
                                resource: record.resource,
                                slot_word: current,
                            }
                        };
                        let split_id = self.alloc_split_id().expect("MAX_GRANULES == MAX_SLOTS");
                        let split_gen = self.alloc_split_gen();
                        let split_word = pack_split(split_id, split_gen);
                        let runs = SmallRuns::from_pair_sorted(new_run, other_run);
                        let granule = Arc::new(SplitGranule {
                            word: split_word,
                            runs,
                        });
                        {
                            let s_ix = (split_id as usize) & (NUM_SHARDS - 1);
                            let l_ix = (split_id as usize) >> SHARD_BITS;
                            let mut lock_guard = radix.split_shards[s_ix]
                                .entries
                                .write()
                                .unwrap_or_else(|error| error.into_inner());
                            if lock_guard.len() <= l_ix {
                                lock_guard.resize_with(l_ix + 1, || None);
                            }
                            lock_guard[l_ix] = Some(granule);
                        }
                        cell.store(split_word, Ordering::Release);
                    }
                    TAG_SPLIT => {
                        let split_id = (current & SLOT_ID_MASK) as u32;
                        let split_gen = self.alloc_split_gen();
                        let new_split_word = pack_split(split_id, split_gen);
                        {
                            let s_ix = (split_id as usize) & (NUM_SHARDS - 1);
                            let l_ix = (split_id as usize) >> SHARD_BITS;
                            let mut lock_guard = radix.split_shards[s_ix]
                                .entries
                                .write()
                                .unwrap_or_else(|error| error.into_inner());
                            let previous = lock_guard[l_ix].as_ref().expect("active split granule");
                            let runs = previous.runs.with_inserted(new_run);
                            lock_guard[l_ix] = Some(Arc::new(SplitGranule {
                                word: new_split_word,
                                runs,
                            }));
                        }
                        cell.store(new_split_word, Ordering::Release);
                    }
                    _ => unreachable!("invalid radix cell tag"),
                }
            }
            this_g_low = chunk_high + 1;
        }

        RadixHandle::Indexed {
            slot_id,
            word: data_word,
            g_lo: g_low,
            g_hi: g_high,
        }
    }

    /// Removes an entry from `radix` while `BUFFERS.write()` is held.
    /// Returns any `Arc<T>` held in the slot so the caller can drop it outside locks.
    pub(super) fn remove<T>(
        &mut self,
        radix: &BufferRadix<T>,
        raw_handle: RadixHandle,
    ) -> Option<Arc<T>> {
        match raw_handle {
            RadixHandle::Unindexed => None,
            RadixHandle::Overflow => {
                radix
                    .header
                    .overflow_entries
                    .fetch_sub(1, Ordering::Release);
                None
            }
            RadixHandle::Indexed {
                slot_id,
                g_lo: g_low,
                g_hi: g_high,
                ..
            } => {
                let mut this_g_low = g_low;
                while this_g_low <= g_high {
                    let top_ix = (this_g_low >> LEAF_LOG2) as usize;
                    let leaf_end_g = (((top_ix as u64) + 1) << LEAF_LOG2) - 1;
                    let chunk_high = g_high.min(leaf_end_g);
                    let leaf = radix.top[top_ix].get().expect("indexed leaf exists");

                    for current_g in this_g_low..=chunk_high {
                        let cell = &leaf[(current_g as usize) & (LEAF_LEN - 1)];
                        let current = cell.load(Ordering::Relaxed);
                        match current >> TAG_SHIFT {
                            TAG_DIRECT => {
                                debug_assert_eq!((current & SLOT_ID_MASK) as u32, slot_id);
                                cell.store(EMPTY_CELL, Ordering::Release);
                            }
                            TAG_SPLIT => {
                                let split_id = (current & SLOT_ID_MASK) as u32;
                                let s_ix = (split_id as usize) & (NUM_SHARDS - 1);
                                let l_ix = (split_id as usize) >> SHARD_BITS;
                                let outcome = {
                                    let lock_guard = radix.split_shards[s_ix]
                                        .entries
                                        .read()
                                        .unwrap_or_else(|error| error.into_inner());
                                    let previous =
                                        lock_guard[l_ix].as_ref().expect("active split granule");
                                    previous.runs.with_removed(slot_id)
                                };
                                match outcome {
                                    RemoveRunOutcome::Empty => {
                                        // Update leaf FIRST before clearing split slot.
                                        cell.store(EMPTY_CELL, Ordering::Release);
                                        let mut lock_guard = radix.split_shards[s_ix]
                                            .entries
                                            .write()
                                            .unwrap_or_else(|error| error.into_inner());
                                        lock_guard[l_ix] = None;
                                        self.split_free.push(split_id);
                                    }
                                    RemoveRunOutcome::Single(only) => {
                                        // Update leaf to DIRECT FIRST before clearing split slot.
                                        cell.store(only.slot_word, Ordering::Release);
                                        let mut lock_guard = radix.split_shards[s_ix]
                                            .entries
                                            .write()
                                            .unwrap_or_else(|error| error.into_inner());
                                        lock_guard[l_ix] = None;
                                        self.split_free.push(split_id);
                                    }
                                    RemoveRunOutcome::Split(runs) => {
                                        let new_split_gen = self.alloc_split_gen();
                                        let new_split_word = pack_split(split_id, new_split_gen);
                                        {
                                            let mut lock_guard = radix.split_shards[s_ix]
                                                .entries
                                                .write()
                                                .unwrap_or_else(|error| error.into_inner());
                                            lock_guard[l_ix] = Some(Arc::new(SplitGranule {
                                                word: new_split_word,
                                                runs,
                                            }));
                                        }
                                        cell.store(new_split_word, Ordering::Release);
                                    }
                                }
                            }
                            _ => unreachable!("indexed granule cannot be empty"),
                        }
                    }
                    this_g_low = chunk_high + 1;
                }

                // Clear SlotRecord AFTER all leaves stop referencing `slot_id`.
                let shard_ix = (slot_id as usize) & (NUM_SHARDS - 1);
                let local_ix = (slot_id as usize) >> SHARD_BITS;
                let old_shadow = {
                    let mut lock_guard = radix.slot_shards[shard_ix]
                        .entries
                        .write()
                        .unwrap_or_else(|error| error.into_inner());
                    mem::replace(&mut lock_guard[local_ix], SlotRecord::empty()).shadow
                };
                self.slot_free.push(slot_id);
                old_shadow
            }
        }
    }

    /// Publishes a newly materialized or replaced `Arc<T>` into `radix` while
    /// `BUFFERS.write()` is held. Returns any previous `Arc<T>` to drop outside locks.
    pub(super) fn set_shadow<T>(
        &mut self,
        radix: &BufferRadix<T>,
        raw_handle: &mut RadixHandle,
        duplicate: Arc<T>,
        fed_kept: bool,
    ) -> Option<Arc<T>> {
        let RadixHandle::Indexed {
            slot_id,
            word: data_word,
            g_lo: g_low,
            g_hi: g_high,
        } = *raw_handle
        else {
            return None;
        };
        let slot_gen = self.alloc_slot_gen();
        let new_word = pack_direct(slot_id, slot_gen, true, fed_kept);

        // Publish updated SlotRecord FIRST.
        let shard_ix = (slot_id as usize) & (NUM_SHARDS - 1);
        let local_ix = (slot_id as usize) >> SHARD_BITS;
        let old_shadow = {
            let mut lock_guard = radix.slot_shards[shard_ix]
                .entries
                .write()
                .unwrap_or_else(|error| error.into_inner());
            let record = &mut lock_guard[local_ix];
            debug_assert_eq!(record.word, data_word);
            record.word = new_word;
            record.shadow.replace(duplicate)
        };

        let mut this_g_low = g_low;
        while this_g_low <= g_high {
            let top_ix = (this_g_low >> LEAF_LOG2) as usize;
            let leaf_end_g = (((top_ix as u64) + 1) << LEAF_LOG2) - 1;
            let chunk_high = g_high.min(leaf_end_g);
            let leaf = radix.top[top_ix].get().expect("indexed leaf exists");

            for current_g in this_g_low..=chunk_high {
                let cell = &leaf[(current_g as usize) & (LEAF_LEN - 1)];
                let current = cell.load(Ordering::Relaxed);
                match current >> TAG_SHIFT {
                    TAG_DIRECT => {
                        debug_assert_eq!((current & SLOT_ID_MASK) as u32, slot_id);
                        cell.store(new_word, Ordering::Release);
                    }
                    TAG_SPLIT => {
                        let split_id = (current & SLOT_ID_MASK) as u32;
                        let s_ix = (split_id as usize) & (NUM_SHARDS - 1);
                        let l_ix = (split_id as usize) >> SHARD_BITS;
                        let new_split_gen = self.alloc_split_gen();
                        let new_split_word = pack_split(split_id, new_split_gen);
                        {
                            let mut lock_guard = radix.split_shards[s_ix]
                                .entries
                                .write()
                                .unwrap_or_else(|error| error.into_inner());
                            let previous = lock_guard[l_ix].as_ref().expect("active split granule");
                            let runs = previous.runs.with_updated_word(slot_id, new_word);
                            lock_guard[l_ix] = Some(Arc::new(SplitGranule {
                                word: new_split_word,
                                runs,
                            }));
                        }
                        cell.store(new_split_word, Ordering::Release);
                    }
                    _ => unreachable!("indexed granule cannot be empty"),
                }
            }
            this_g_low = chunk_high + 1;
        }

        *raw_handle = RadixHandle::Indexed {
            slot_id,
            word: new_word,
            g_lo: g_low,
            g_hi: g_high,
        };
        old_shadow
    }

    /// Clears the materialized `Arc<T>` from `radix` (leaving the buffer entry
    /// registered so the next lookup remakes it) while `BUFFERS.write()` is held.
    /// Returns the previous `Arc<T>` to drop strictly outside locks.
    pub(super) fn clear_shadow<T>(
        &mut self,
        radix: &BufferRadix<T>,
        raw_handle: &mut RadixHandle,
    ) -> Option<Arc<T>> {
        let RadixHandle::Indexed {
            slot_id,
            word: data_word,
            g_lo: g_low,
            g_hi: g_high,
        } = *raw_handle
        else {
            return None;
        };
        let slot_gen = self.alloc_slot_gen();
        let new_word = pack_direct(slot_id, slot_gen, false, false);

        // Publish cleared SlotRecord FIRST so readers see `materialized = false`.
        let shard_ix = (slot_id as usize) & (NUM_SHARDS - 1);
        let local_ix = (slot_id as usize) >> SHARD_BITS;
        let old_shadow = {
            let mut lock_guard = radix.slot_shards[shard_ix]
                .entries
                .write()
                .unwrap_or_else(|error| error.into_inner());
            let record = &mut lock_guard[local_ix];
            debug_assert_eq!(record.word, data_word);
            record.word = new_word;
            record.shadow.take()
        };

        let mut this_g_low = g_low;
        while this_g_low <= g_high {
            let top_ix = (this_g_low >> LEAF_LOG2) as usize;
            let leaf_end_g = (((top_ix as u64) + 1) << LEAF_LOG2) - 1;
            let chunk_high = g_high.min(leaf_end_g);
            let leaf = radix.top[top_ix].get().expect("indexed leaf exists");

            for current_g in this_g_low..=chunk_high {
                let cell = &leaf[(current_g as usize) & (LEAF_LEN - 1)];
                let current = cell.load(Ordering::Relaxed);
                match current >> TAG_SHIFT {
                    TAG_DIRECT => {
                        debug_assert_eq!((current & SLOT_ID_MASK) as u32, slot_id);
                        cell.store(new_word, Ordering::Release);
                    }
                    TAG_SPLIT => {
                        let split_id = (current & SLOT_ID_MASK) as u32;
                        let s_ix = (split_id as usize) & (NUM_SHARDS - 1);
                        let l_ix = (split_id as usize) >> SHARD_BITS;
                        let new_split_gen = self.alloc_split_gen();
                        let new_split_word = pack_split(split_id, new_split_gen);
                        {
                            let mut lock_guard = radix.split_shards[s_ix]
                                .entries
                                .write()
                                .unwrap_or_else(|error| error.into_inner());
                            let previous = lock_guard[l_ix].as_ref().expect("active split granule");
                            let runs = previous.runs.with_updated_word(slot_id, new_word);
                            lock_guard[l_ix] = Some(Arc::new(SplitGranule {
                                word: new_split_word,
                                runs,
                            }));
                        }
                        cell.store(new_split_word, Ordering::Release);
                    }
                    _ => unreachable!("indexed granule cannot be empty"),
                }
            }
            this_g_low = chunk_high + 1;
        }

        *raw_handle = RadixHandle::Indexed {
            slot_id,
            word: new_word,
            g_lo: g_low,
            g_hi: g_high,
        };
        old_shadow
    }
}

struct TlsSlotEntry<T> {
    word: u64,
    start: u64,
    end: u64,
    has_object: bool,
    weak: Weak<T>,
}

impl<T> TlsSlotEntry<T> {
    fn empty() -> Self {
        Self {
            word: EMPTY_CELL,
            start: 0,
            end: 0,
            has_object: false,
            weak: Weak::new(),
        }
    }
}

struct TlsSplitEntry {
    word: u64,
    granule: Option<Arc<SplitGranule>>,
}

impl TlsSplitEntry {
    fn empty() -> Self {
        Self {
            word: EMPTY_CELL,
            granule: None,
        }
    }
}

/// Per-thread direct-mapped `Weak<T>` slot & split cache for lock-free radix reads.
/// Stores `Weak<T>` (never strong `Arc<T>`) so an idle thread can never pin a
/// retired buffer's VRAM or inflate `Arc::strong_count`.
pub(super) struct TlsCache<T> {
    epoch: u64,
    slot_mask: [u64; 2],
    slots: Option<Box<[TlsSlotEntry<T>; TLS_SLOT_CAP]>>,
    split_mask: u16,
    splits: Option<Box<[TlsSplitEntry; TLS_SPLIT_CAP]>>,
}

impl<T> TlsCache<T> {
    pub(super) const fn new() -> Self {
        Self {
            epoch: 0,
            slot_mask: [0; 2],
            slots: None,
            split_mask: 0,
            splits: None,
        }
    }

    #[cold]
    #[inline(never)]
    fn sweep_dead(&mut self, epoch: u64) {
        if let Some(slots) = self.slots.as_mut() {
            for word_ix in 0..2 {
                let mut bit_mask = self.slot_mask[word_ix];
                while bit_mask != 0 {
                    let bit = bit_mask.trailing_zeros() as usize;
                    bit_mask &= bit_mask - 1;
                    let index = word_ix * 64 + bit;
                    if slots[index].weak.strong_count() == 0 {
                        slots[index] = TlsSlotEntry::empty();
                        self.slot_mask[word_ix] &= !(1u64 << bit);
                    }
                }
            }
        }
        if let Some(splits) = self.splits.as_mut() {
            let mut bit_mask = self.split_mask;
            while bit_mask != 0 {
                let bit = bit_mask.trailing_zeros() as usize;
                bit_mask &= bit_mask - 1;
                splits[bit] = TlsSplitEntry::empty();
            }
            self.split_mask = 0;
        }
        if epoch & 1 == 0 {
            self.epoch = epoch;
        }
    }

    #[inline]
    fn probe_slot(
        &self,
        slot_id: u32,
        data_word: u64,
        address: u64,
        finish: u64,
    ) -> Option<FastLookup<T>> {
        let slots = self.slots.as_ref()?;
        let index = (slot_id as usize) & (TLS_SLOT_CAP - 1);
        let record = &slots[index];
        if record.word != data_word {
            return None;
        }
        if address < record.start || finish > record.end {
            return Some(FastLookup::Miss {
                empty_granule: false,
            });
        }
        let duplicate = record.weak.upgrade()?;
        Some(FastLookup::Hit {
            copy: duplicate,
            has_object: record.has_object,
        })
    }

    #[inline]
    fn probe_slot_bounds(
        &self,
        slot_id: u32,
        data_word: u64,
        base: u64,
        finish: u64,
    ) -> Option<bool> {
        let slots = self.slots.as_ref()?;
        let index = (slot_id as usize) & (TLS_SLOT_CAP - 1);
        let record = &slots[index];
        if record.word != data_word {
            return None;
        }
        Some(record.start <= base && finish <= record.end)
    }

    #[inline]
    fn insert_slot(
        &mut self,
        slot_id: u32,
        data_word: u64,
        begin: u64,
        finish: u64,
        has_object: bool,
        weak: Weak<T>,
    ) {
        let slots = self
            .slots
            .get_or_insert_with(|| alloc_boxed_array(TlsSlotEntry::empty));
        let index = (slot_id as usize) & (TLS_SLOT_CAP - 1);
        slots[index] = TlsSlotEntry {
            word: data_word,
            start: begin,
            end: finish,
            has_object,
            weak,
        };
        self.slot_mask[index >> 6] |= 1u64 << (index & 63);
    }

    #[inline]
    fn probe_split_holder(
        &self,
        split_id: u32,
        data_word: u64,
        address: u64,
        finish: u64,
    ) -> Option<Option<SplitRun>> {
        let splits = self.splits.as_ref()?;
        let index = (split_id as usize) & (TLS_SPLIT_CAP - 1);
        let record = &splits[index];
        if record.word != data_word {
            return None;
        }
        Some(record.granule.as_ref()?.find_holder(address, finish))
    }

    #[inline]
    fn probe_split_ref(&self, split_id: u32, data_word: u64) -> Option<&SplitGranule> {
        let splits = self.splits.as_ref()?;
        let index = (split_id as usize) & (TLS_SPLIT_CAP - 1);
        let record = &splits[index];
        if record.word != data_word {
            return None;
        }
        record.granule.as_deref()
    }

    #[inline]
    fn insert_split(&mut self, split_id: u32, data_word: u64, granule: Arc<SplitGranule>) {
        let splits = self
            .splits
            .get_or_insert_with(|| alloc_boxed_array(TlsSplitEntry::empty));
        let index = (split_id as usize) & (TLS_SPLIT_CAP - 1);
        splits[index] = TlsSplitEntry {
            word: data_word,
            granule: Some(granule),
        };
        self.split_mask |= 1u16 << index;
    }
}

/// Outcome of a lock-free radix lookup for `[address, end)`.
pub(super) enum FastLookup<T> {
    /// Materialized, non-`fed_kept` holder found lock-free.
    Hit { copy: Arc<T>, has_object: bool },
    /// Guaranteed miss: no registered entry holds `[address, end)`.
    Miss { empty_granule: bool },
    /// Fall back to the authoritative `BUFFERS` read/write lock path
    /// (unmaterialized entry, `fed_kept` TLS-span install, `>= 1 TiB`, overflow,
    /// or concurrent mutation).
    SlowPath,
}

/// Outcome of a lock-free `view_extent` membership probe.
pub(super) enum FastViewExtent {
    /// A registered buffer holds `[base, end)` -> return `width`.
    Held,
    /// Granule `base >> 16` is completely empty -> no non-empty buffer starts at `base`.
    EmptyGranule,
    /// Fall back to `BUFFERS.read()`.
    SlowPath,
}

/// Authoritative holder resolved directly from [`BufferRadix`] while `BUFFERS`
/// (read or write lock) is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LockedHolder {
    pub(super) key: (u64, usize),
    /// Sound lower bound for TLS `Kept` spans (`>= g_start`, `>= key.0`, and
    /// `>= end` of every higher-precedence run overlapping granule `g` that
    /// starts `<= address` and ends `< end`).
    pub(super) min_from: u64,
}

/// Lock-free 2-level 64 KiB direct radix page table (`TOP_LEN = 256` x `65,536`
/// `AtomicU64` leaves) paired with a single monotonic `epoch: AtomicU64`.
pub(super) struct BufferRadix<T> {
    header: RadixHeader,
    top: [OnceLock<Leaf>; TOP_LEN],
    slot_shards: [SlotShard<T>; NUM_SHARDS],
    split_shards: [SplitShard; NUM_SHARDS],
}

impl<T> BufferRadix<T> {
    pub(super) const fn new() -> Self {
        Self {
            header: RadixHeader::new(),
            top: [const { OnceLock::new() }; TOP_LEN],
            slot_shards: [const { SlotShard::new() }; NUM_SHARDS],
            split_shards: [const { SplitShard::new() }; NUM_SHARDS],
        }
    }

    /// Current monotonic epoch (`Acquire`). Even = quiescent, odd = writer active.
    #[inline]
    pub(super) fn epoch(&self) -> u64 {
        self.header.epoch.load(Ordering::Acquire)
    }

    /// Current monotonic epoch (`Relaxed`, for diagnostics reporting).
    #[cfg(feature = "diagnostics")]
    #[inline]
    pub(super) fn epoch_relaxed(&self) -> u64 {
        self.header.epoch.load(Ordering::Relaxed)
    }

    /// Marks the start of a `BUFFERS.write()` mutation (even -> odd).
    #[inline]
    pub(super) fn begin_write(&self) {
        let previous = self.header.epoch.fetch_add(1, Ordering::AcqRel);
        debug_assert_eq!(previous & 1, 0, "radix begin_write while epoch already odd");
    }

    /// Marks the end of a `BUFFERS.write()` mutation (odd -> even), publishing
    /// all leaf/shard stores before `BUFFERS.write()` is released.
    #[inline]
    pub(super) fn end_write(&self) {
        let previous = self.header.epoch.fetch_add(1, Ordering::Release);
        debug_assert_eq!(previous & 1, 1, "radix end_write while epoch already even");
    }

    /// Permanently forces lock-free readers onto the `BUFFERS` fallback path if a
    /// writer ever panics mid-mutation (leaving radix leaves partially updated).
    #[cold]
    pub(super) fn mark_poisoned(&self) {
        self.header.overflow_entries.fetch_add(1, Ordering::Release);
    }

    /// Resolves the innermost entry holding `[address, end)` directly from the
    /// radix table while `BUFFERS` (read or write lock) is held.
    ///
    /// Returns `Ok(Some(holder))` / `Ok(None)` when answered authoritatively by
    /// the radix (`address < APERTURE_END && overflow_entries == 0`), or `Err(())`
    /// when the caller must fall back to an unbounded `BTreeMap` reverse scan.
    pub(super) fn holding_locked(
        &self,
        address: u64,
        finish: u64,
    ) -> Result<Option<LockedHolder>, ()> {
        if address >= APERTURE_END || self.header.overflow_entries.load(Ordering::Relaxed) != 0 {
            return Err(());
        }
        let g = address >> GRANULE_LOG2;
        let g_start = g << GRANULE_LOG2;
        let top_ix = (g >> LEAF_LOG2) as usize;
        let Some(leaf) = self.top[top_ix].get() else {
            return Ok(None);
        };
        let data_word = leaf[(g as usize) & (LEAF_LEN - 1)].load(Ordering::Relaxed);
        if data_word == EMPTY_CELL {
            return Ok(None);
        }
        match data_word >> TAG_SHIFT {
            TAG_DIRECT => {
                let slot_id = (data_word & SLOT_ID_MASK) as u32;
                let shard_ix = (slot_id as usize) & (NUM_SHARDS - 1);
                let local_ix = (slot_id as usize) >> SHARD_BITS;
                let lock_guard = self.slot_shards[shard_ix]
                    .entries
                    .read()
                    .unwrap_or_else(|error| error.into_inner());
                let record = &lock_guard[local_ix];
                debug_assert_eq!(record.word, data_word);
                if record.start <= address && finish <= record.end {
                    Ok(Some(LockedHolder {
                        key: (record.start, record.resource),
                        min_from: g_start.max(record.start),
                    }))
                } else {
                    Ok(None)
                }
            }
            TAG_SPLIT => {
                let split_id = (data_word & SLOT_ID_MASK) as u32;
                let shard_ix = (split_id as usize) & (NUM_SHARDS - 1);
                let local_ix = (split_id as usize) >> SHARD_BITS;
                let lock_guard = self.split_shards[shard_ix]
                    .entries
                    .read()
                    .unwrap_or_else(|error| error.into_inner());
                let granule = lock_guard[local_ix].as_ref().expect("active split granule");
                debug_assert_eq!(granule.word, data_word);
                let mut passed = g_start;
                for &run in granule.runs.as_slice() {
                    if run.start > address {
                        continue;
                    }
                    if run.end >= finish {
                        return Ok(Some(LockedHolder {
                            key: (run.start, run.resource),
                            min_from: passed.max(run.start),
                        }));
                    }
                    passed = passed.max(run.end);
                }
                Ok(None)
            }
            _ => unreachable!("invalid radix cell tag"),
        }
    }

    /// Lock-free lookup of `[address, end)` (`address < end`) using caller-supplied
    /// `epoch` (`self.epoch()`) and per-thread `tls` cache.
    #[inline]
    pub(super) fn lookup_with_tls(
        &self,
        tls: &mut TlsCache<T>,
        epoch: u64,
        address: u64,
        finish: u64,
    ) -> FastLookup<T> {
        if (epoch & 1) != 0
            || address >= APERTURE_END
            || self.header.overflow_entries.load(Ordering::Acquire) != 0
        {
            return FastLookup::SlowPath;
        }
        if tls.epoch != epoch {
            tls.sweep_dead(epoch);
        }
        let g = address >> GRANULE_LOG2;
        let top_ix = (g >> LEAF_LOG2) as usize;
        let Some(leaf) = self.top[top_ix].get() else {
            return if self.header.epoch.load(Ordering::Acquire) == epoch {
                FastLookup::Miss {
                    empty_granule: true,
                }
            } else {
                FastLookup::SlowPath
            };
        };
        let cell = &leaf[(g as usize) & (LEAF_LEN - 1)];

        for _ in 0..4 {
            let data_word = cell.load(Ordering::Acquire);
            let resource = if data_word == EMPTY_CELL {
                Some(FastLookup::Miss {
                    empty_granule: true,
                })
            } else {
                match data_word >> TAG_SHIFT {
                    TAG_DIRECT => self.resolve_direct(tls, data_word, address, finish),
                    TAG_SPLIT => self.resolve_split(tls, data_word, address, finish),
                    _ => Some(FastLookup::SlowPath),
                }
            };
            if let Some(outcome) = resource {
                // Verify no writer mutated the table while we read `cell` and shards
                // so multi-step mutations (e.g. remove+insert) never expose transient misses.
                if self.header.epoch.load(Ordering::Acquire) == epoch {
                    return outcome;
                }
                return FastLookup::SlowPath;
            }
            if self.header.epoch.load(Ordering::Acquire) != epoch {
                return FastLookup::SlowPath;
            }
        }
        FastLookup::SlowPath
    }

    #[inline]
    fn resolve_direct(
        &self,
        tls: &mut TlsCache<T>,
        data_word: u64,
        address: u64,
        finish: u64,
    ) -> Option<FastLookup<T>> {
        if (data_word & DIRECT_FED_KEPT_BIT) != 0 {
            return Some(FastLookup::SlowPath);
        }
        let materialized = (data_word & DIRECT_MATERIALIZED_BIT) != 0;
        let slot_id = (data_word & SLOT_ID_MASK) as u32;
        if materialized && let Some(hit) = tls.probe_slot(slot_id, data_word, address, finish) {
            return Some(hit);
        }
        let shard_ix = (slot_id as usize) & (NUM_SHARDS - 1);
        let local_ix = (slot_id as usize) >> SHARD_BITS;
        let lock_guard = self.slot_shards[shard_ix]
            .entries
            .read()
            .unwrap_or_else(|error| error.into_inner());
        let record = lock_guard.get(local_ix)?;
        if record.word != data_word {
            return None;
        }
        if address < record.start || finish > record.end {
            return Some(FastLookup::Miss {
                empty_granule: false,
            });
        }
        let Some(duplicate) = record.shadow.as_ref().cloned() else {
            return Some(FastLookup::SlowPath);
        };
        let (begin, rec_end, has_object) = (record.start, record.end, record.has_object);
        drop(lock_guard);
        if materialized {
            tls.insert_slot(
                slot_id,
                data_word,
                begin,
                rec_end,
                has_object,
                Arc::downgrade(&duplicate),
            );
        }
        Some(FastLookup::Hit {
            copy: duplicate,
            has_object,
        })
    }

    fn resolve_split(
        &self,
        tls: &mut TlsCache<T>,
        data_word: u64,
        address: u64,
        finish: u64,
    ) -> Option<FastLookup<T>> {
        let split_id = (data_word & SLOT_ID_MASK) as u32;
        let holder =
            if let Some(located) = tls.probe_split_holder(split_id, data_word, address, finish) {
                located
            } else {
                let shard_ix = (split_id as usize) & (NUM_SHARDS - 1);
                let local_ix = (split_id as usize) >> SHARD_BITS;
                let lock_guard = self.split_shards[shard_ix]
                    .entries
                    .read()
                    .unwrap_or_else(|error| error.into_inner());
                let get_result = lock_guard.get(local_ix)?.as_ref()?;
                if get_result.word != data_word {
                    return None;
                }
                let located = get_result.find_holder(address, finish);
                let cloned = Arc::clone(get_result);
                drop(lock_guard);
                tls.insert_split(split_id, data_word, cloned);
                located
            };
        let Some(run) = holder else {
            return Some(FastLookup::Miss {
                empty_granule: false,
            });
        };
        let slot_word = run.slot_word;
        if (slot_word & DIRECT_FED_KEPT_BIT) != 0 || (slot_word & DIRECT_MATERIALIZED_BIT) == 0 {
            return Some(FastLookup::SlowPath);
        }
        self.resolve_direct(tls, slot_word, address, finish)
    }

    /// Lock-free check for [`super::view_extent`]: whether any registered entry
    /// holds `[base, end)`, or granule `base >> 16` is completely empty.
    #[inline]
    pub(super) fn check_held_with_tls(
        &self,
        tls: &mut TlsCache<T>,
        epoch: u64,
        base: u64,
        finish: u64,
    ) -> FastViewExtent {
        if (epoch & 1) != 0
            || base >= APERTURE_END
            || self.header.overflow_entries.load(Ordering::Acquire) != 0
        {
            return FastViewExtent::SlowPath;
        }
        if tls.epoch != epoch {
            tls.sweep_dead(epoch);
        }
        let g = base >> GRANULE_LOG2;
        let top_ix = (g >> LEAF_LOG2) as usize;
        let Some(leaf) = self.top[top_ix].get() else {
            return if self.header.epoch.load(Ordering::Acquire) == epoch {
                FastViewExtent::EmptyGranule
            } else {
                FastViewExtent::SlowPath
            };
        };
        let cell = &leaf[(g as usize) & (LEAF_LEN - 1)];

        for _ in 0..4 {
            let data_word = cell.load(Ordering::Acquire);
            let resource = if data_word == EMPTY_CELL {
                Some(FastViewExtent::EmptyGranule)
            } else {
                match data_word >> TAG_SHIFT {
                    TAG_DIRECT => {
                        let slot_id = (data_word & SLOT_ID_MASK) as u32;
                        if let Some(retained) =
                            tls.probe_slot_bounds(slot_id, data_word, base, finish)
                        {
                            Some(if retained {
                                FastViewExtent::Held
                            } else {
                                FastViewExtent::SlowPath
                            })
                        } else {
                            let shard_ix = (slot_id as usize) & (NUM_SHARDS - 1);
                            let local_ix = (slot_id as usize) >> SHARD_BITS;
                            let lock_guard = self.slot_shards[shard_ix]
                                .entries
                                .read()
                                .unwrap_or_else(|error| error.into_inner());
                            lock_guard
                                .get(local_ix)
                                .filter(|record| record.word == data_word)
                                .map(|record| {
                                    if record.start <= base && finish <= record.end {
                                        FastViewExtent::Held
                                    } else {
                                        FastViewExtent::SlowPath
                                    }
                                })
                        }
                    }
                    TAG_SPLIT => {
                        let split_id = (data_word & SLOT_ID_MASK) as u32;
                        let holder = if let Some(located) =
                            tls.probe_split_holder(split_id, data_word, base, finish)
                        {
                            Some(located)
                        } else {
                            let shard_ix = (split_id as usize) & (NUM_SHARDS - 1);
                            let local_ix = (split_id as usize) >> SHARD_BITS;
                            let loaded = {
                                let lock_guard = self.split_shards[shard_ix]
                                    .entries
                                    .read()
                                    .unwrap_or_else(|error| error.into_inner());
                                lock_guard
                                    .get(local_ix)
                                    .and_then(|option| option.as_ref())
                                    .filter(|item| item.word == data_word)
                                    .map(|item| (item.find_holder(base, finish), Arc::clone(item)))
                            };
                            loaded.map(|(located, cloned)| {
                                tls.insert_split(split_id, data_word, cloned);
                                located
                            })
                        };
                        holder.map(|option| {
                            if option.is_some() {
                                FastViewExtent::Held
                            } else {
                                FastViewExtent::SlowPath
                            }
                        })
                    }
                    _ => Some(FastViewExtent::SlowPath),
                }
            };
            if let Some(outcome) = resource {
                if self.header.epoch.load(Ordering::Acquire) == epoch {
                    return outcome;
                }
                return FastViewExtent::SlowPath;
            }
            if self.header.epoch.load(Ordering::Acquire) != epoch {
                return FastViewExtent::SlowPath;
            }
        }
        FastViewExtent::SlowPath
    }

    /// Lock-free check for [`super::copies`]: whether any registered entry
    /// containing `address` has a materialized copy satisfying `matches`.
    /// Returns `None` if the caller should fall back to `BUFFERS.read()`.
    pub(super) fn any_copy_at_with_tls(
        &self,
        tls: &mut TlsCache<T>,
        epoch: u64,
        address: u64,
        mut matches: impl FnMut(&T) -> bool,
    ) -> Option<bool> {
        if (epoch & 1) != 0
            || address >= APERTURE_END
            || self.header.overflow_entries.load(Ordering::Acquire) != 0
        {
            return None;
        }
        if tls.epoch != epoch {
            tls.sweep_dead(epoch);
        }
        let g = address >> GRANULE_LOG2;
        let top_ix = (g >> LEAF_LOG2) as usize;
        let Some(leaf) = self.top[top_ix].get() else {
            return (self.header.epoch.load(Ordering::Acquire) == epoch).then_some(false);
        };
        let cell = &leaf[(g as usize) & (LEAF_LEN - 1)];

        for _ in 0..4 {
            let data_word = cell.load(Ordering::Acquire);
            let resource = if data_word == EMPTY_CELL {
                Some(false)
            } else {
                match data_word >> TAG_SHIFT {
                    TAG_DIRECT => self.match_slot_at(tls, data_word, address, &mut matches),
                    TAG_SPLIT => {
                        let split_id = (data_word & SLOT_ID_MASK) as u32;
                        let mut matched_words = [0u64; SPLIT_INLINE];
                        let mut matched_inline = 0usize;
                        let mut matched_spilled: Vec<u64> = Vec::new();
                        let collect_runs =
                            |split_granule: &SplitGranule,
                             inline: &mut [u64; SPLIT_INLINE],
                             number: &mut usize,
                             spilled: &mut Vec<u64>| {
                                for &run in split_granule.runs.as_slice() {
                                    if run.start <= address
                                        && run.end > address
                                        && (run.slot_word & DIRECT_MATERIALIZED_BIT) != 0
                                    {
                                        if *number < SPLIT_INLINE {
                                            inline[*number] = run.slot_word;
                                            *number += 1;
                                        } else {
                                            spilled.push(run.slot_word);
                                        }
                                    }
                                }
                            };
                        let found_split = if let Some(g) = tls.probe_split_ref(split_id, data_word)
                        {
                            collect_runs(
                                g,
                                &mut matched_words,
                                &mut matched_inline,
                                &mut matched_spilled,
                            );
                            true
                        } else {
                            let shard_ix = (split_id as usize) & (NUM_SHARDS - 1);
                            let local_ix = (split_id as usize) >> SHARD_BITS;
                            let loaded = {
                                let lock_guard = self.split_shards[shard_ix]
                                    .entries
                                    .read()
                                    .unwrap_or_else(|error| error.into_inner());
                                lock_guard
                                    .get(local_ix)
                                    .and_then(|value| value.as_ref())
                                    .filter(|item| item.word == data_word)
                                    .map(Arc::clone)
                            };
                            if let Some(this_loaded) = loaded {
                                collect_runs(
                                    &this_loaded,
                                    &mut matched_words,
                                    &mut matched_inline,
                                    &mut matched_spilled,
                                );
                                tls.insert_split(split_id, data_word, this_loaded);
                                true
                            } else {
                                false
                            }
                        };
                        if !found_split {
                            None
                        } else {
                            let mut hit = Some(false);
                            for &sw in matched_words[..matched_inline]
                                .iter()
                                .chain(matched_spilled.iter())
                            {
                                match self.match_slot_at(tls, sw, address, &mut matches) {
                                    Some(true) => {
                                        hit = Some(true);
                                        break;
                                    }
                                    Some(false) => {}
                                    None => {
                                        hit = None;
                                        break;
                                    }
                                }
                            }
                            hit
                        }
                    }
                    _ => return None,
                }
            };
            if let Some(ans) = resource {
                return (self.header.epoch.load(Ordering::Acquire) == epoch).then_some(ans);
            }
            if self.header.epoch.load(Ordering::Acquire) != epoch {
                return None;
            }
        }
        None
    }

    #[inline]
    fn match_slot_at(
        &self,
        tls: &mut TlsCache<T>,
        data_word: u64,
        address: u64,
        matches: &mut impl FnMut(&T) -> bool,
    ) -> Option<bool> {
        if (data_word & DIRECT_MATERIALIZED_BIT) == 0 {
            return Some(false);
        }
        let slot_id = (data_word & SLOT_ID_MASK) as u32;
        if let Some(slots) = tls.slots.as_ref() {
            let index = (slot_id as usize) & (TLS_SLOT_CAP - 1);
            let record = &slots[index];
            if record.word == data_word {
                if address < record.start || address >= record.end {
                    return Some(false);
                }
                if let Some(duplicate) = record.weak.upgrade() {
                    return Some(matches(&duplicate));
                }
            }
        }
        let shard_ix = (slot_id as usize) & (NUM_SHARDS - 1);
        let local_ix = (slot_id as usize) >> SHARD_BITS;
        let lock_guard = self.slot_shards[shard_ix]
            .entries
            .read()
            .unwrap_or_else(|error| error.into_inner());
        let rec = lock_guard.get(local_ix)?;
        if rec.word != data_word {
            return None;
        }
        if address < rec.start || address >= rec.end {
            return Some(false);
        }
        let Some(duplicate) = rec.shadow.as_ref().cloned() else {
            return Some(false);
        };
        let (begin, rec_end, has_object) = (rec.start, rec.end, rec.has_object);
        drop(lock_guard);
        if (data_word & DIRECT_FED_KEPT_BIT) == 0 {
            tls.insert_slot(
                slot_id,
                data_word,
                begin,
                rec_end,
                has_object,
                Arc::downgrade(&duplicate),
            );
        }
        Some(matches(&duplicate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Barrier;

    #[derive(Debug, PartialEq, Eq)]
    struct TestPayload {
        id: u64,
        start: u64,
        end: u64,
    }

    struct Harness {
        radix: Box<BufferRadix<TestPayload>>,
        state: RwLock<(
            BTreeMap<(u64, usize), (u64, RadixHandle, Option<Arc<TestPayload>>, bool)>,
            RadixWriter,
        )>,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                radix: Box::new(BufferRadix::new()),
                state: RwLock::new((BTreeMap::new(), RadixWriter::new())),
            }
        }

        fn insert(
            &self,
            resource: usize,
            begin: u64,
            length: u64,
            payload: Option<Arc<TestPayload>>,
            fed_kept: bool,
        ) {
            let finish = begin.saturating_add(length);
            let mut old_shadows = Vec::new();
            {
                let mut lock_guard = self.state.write().unwrap();
                self.radix.begin_write();
                let (mapping, writer) = &mut *lock_guard;
                if let Some((_, old_handle, old_shadow, _)) = mapping.remove(&(begin, resource)) {
                    old_shadows.extend(writer.remove(&self.radix, old_handle));
                    old_shadows.extend(old_shadow);
                }
                let raw_handle = writer.insert(
                    &self.radix,
                    begin,
                    finish,
                    resource,
                    false,
                    payload.clone(),
                    fed_kept,
                );
                mapping.insert((begin, resource), (finish, raw_handle, payload, fed_kept));
                self.radix.end_write();
            }
            drop(old_shadows);
        }

        fn set_shadow(
            &self,
            resource: usize,
            begin: u64,
            payload: Arc<TestPayload>,
            fed_kept: bool,
        ) {
            let previous = {
                let mut lock_guard = self.state.write().unwrap();
                self.radix.begin_write();
                let (mapping, writer) = &mut *lock_guard;
                let mut previous = Vec::new();
                if let Some((_, raw_handle, slot, fk)) = mapping.get_mut(&(begin, resource)) {
                    previous.extend(writer.set_shadow(
                        &self.radix,
                        raw_handle,
                        payload.clone(),
                        fed_kept,
                    ));
                    previous.extend(slot.replace(payload));
                    *fk = fed_kept;
                }
                self.radix.end_write();
                previous
            };
            drop(previous);
        }

        fn remove(&self, resource: usize, begin: u64) -> Option<Arc<TestPayload>> {
            let (removed, slot_shadow) = {
                let mut lock_guard = self.state.write().unwrap();
                self.radix.begin_write();
                let (mapping, writer) = &mut *lock_guard;
                let res =
                    if let Some((_, raw_handle, shadow, _)) = mapping.remove(&(begin, resource)) {
                        let s2 = writer.remove(&self.radix, raw_handle);
                        (shadow, s2)
                    } else {
                        (None, None)
                    };
                self.radix.end_write();
                res
            };
            drop(slot_shadow);
            removed
        }

        /// Reference `BTreeMap` lookup matching `shadow::holding_entry` semantics.
        fn reference_lookup(&self, address: u64, finish: u64) -> Option<Option<Arc<TestPayload>>> {
            let lock_guard = self.state.read().unwrap();
            let (mapping, _) = &*lock_guard;
            mapping
                .range(..=(address, usize::MAX))
                .rev()
                .find(|(_, (e_end, ..))| *e_end >= finish)
                .map(|(_, (_, _, shadow, _))| shadow.clone())
        }

        fn lookup(
            &self,
            tls: &mut TlsCache<TestPayload>,
            address: u64,
            finish: u64,
        ) -> Option<Option<Arc<TestPayload>>> {
            let epoch = self.radix.epoch();
            match self.radix.lookup_with_tls(tls, epoch, address, finish) {
                FastLookup::Hit {
                    copy: duplicate, ..
                } => Some(Some(duplicate)),
                FastLookup::Miss { .. } => None,
                FastLookup::SlowPath => self.reference_lookup(address, finish),
            }
        }
    }

    #[test]
    fn multi_granule_spans_and_leaf_boundary_crossing() {
        let h = Harness::new();
        let mut tls = TlsCache::new();

        // Span crossing the 4 GiB leaf 0 -> leaf 1 boundary (`0xFFFF_0000 .. 0x1_0003_0000`).
        let start = (1u64 << 32) - GRANULE_SIZE;
        let length = 4 * GRANULE_SIZE;
        let p = Arc::new(TestPayload {
            id: 42,
            start,
            end: start + length,
        });
        h.insert(1, start, length, Some(p.clone()), false);

        for (address, qlen, expect_hit) in [
            (start - 1, 1, false),
            (start, 1, true),
            (start, length, true),
            (start + GRANULE_SIZE - 16, 64, true), // crosses 4 GiB leaf boundary
            (1u64 << 32, GRANULE_SIZE, true),      // inside leaf 1
            (start + length - 1, 1, true),
            (start + length - 1, 2, false), // extends 1 byte past end
            (start + length, 1, false),
        ] {
            let epoch = h.radix.epoch();
            let fast = h
                .radix
                .lookup_with_tls(&mut tls, epoch, address, address + qlen);
            if expect_hit {
                match fast {
                    FastLookup::Hit {
                        copy: duplicate, ..
                    } => assert!(Arc::ptr_eq(&duplicate, &p), "at {address:#x}+{qlen:#x}"),
                    _ => panic!("expected fast Hit at {address:#x}+{qlen:#x}"),
                }
            } else {
                assert!(
                    matches!(fast, FastLookup::Miss { .. }),
                    "expected fast Miss at {address:#x}+{qlen:#x}"
                );
            }
        }

        // Unregistering leaves all 4 granules across both leaves empty.
        h.remove(1, start);
        for off in [0, GRANULE_SIZE, 2 * GRANULE_SIZE, 3 * GRANULE_SIZE] {
            let epoch = h.radix.epoch();
            assert!(matches!(
                h.radix
                    .lookup_with_tls(&mut tls, epoch, start + off, start + off + 1),
                FastLookup::Miss {
                    empty_granule: true
                }
            ));
        }
    }

    #[test]
    fn sub_64k_split_overlap_nested_duplicate_start_and_spill_fallback() {
        let h = Harness::new();
        let mut tls = TlsCache::new();
        let base = 0x2000_0000u64;

        // Outer buffer [base, base + 256 KiB)
        let outer = Arc::new(TestPayload {
            id: 1,
            start: base,
            end: base + 4 * GRANULE_SIZE,
        });
        h.insert(1, base, 4 * GRANULE_SIZE, Some(outer.clone()), false);

        // Inner buffer 1: [base + 0x1000, base + 0x2000), resource = 2
        let inner1 = Arc::new(TestPayload {
            id: 2,
            start: base + 0x1000,
            end: base + 0x2000,
        });
        h.insert(2, base + 0x1000, 0x1000, Some(inner1.clone()), false);

        // Duplicate start at base + 0x1000 with higher resource = 5, SHORTER end, UNMATERIALIZED (`None`)!
        // Must mask `inner1` for asks ending <= base + 0x1800, while asks ending in (0x1800, 0x2000] fall through to `inner1`!
        h.insert(5, base + 0x1000, 0x0800, None, false);

        // Inner buffer 2 crossing granule 0 -> granule 1 boundary: [base + 0xFFE0, base + 0x1_0040)
        let cross = Arc::new(TestPayload {
            id: 3,
            start: base + 0xFFE0,
            end: base + 0x1_0040,
        });
        h.insert(3, base + 0xFFE0, 0x60, Some(cross.clone()), false);

        // Force spill beyond SPLIT_INLINE (4): add 6 more tiny buffers in granule 0.
        let mut extras = Vec::new();
        for index in 0..6u64 {
            let s = base + 0x4000 + index * 0x200;
            let p = Arc::new(TestPayload {
                id: 100 + index,
                start: s,
                end: s + 0x100,
            });
            h.insert(10 + index as usize, s, 0x100, Some(p.clone()), false);
            extras.push((s, p));
        }

        // Verify unmaterialized duplicate-start masking returns SlowPath (never leaks inner1!).
        let epoch = h.radix.epoch();
        assert!(matches!(
            h.radix
                .lookup_with_tls(&mut tls, epoch, base + 0x1000, base + 0x1400),
            FastLookup::SlowPath
        ));
        assert!(
            h.lookup(&mut tls, base + 0x1000, base + 0x1400)
                .unwrap()
                .is_none()
        );

        // Ask extending past unmaterialized shorter entry (0x1800) hits `inner1` (ends 0x2000) directly via fast path!
        match h
            .radix
            .lookup_with_tls(&mut tls, epoch, base + 0x1000, base + 0x1900)
        {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert!(Arc::ptr_eq(&duplicate, &inner1)),
            _ => panic!("expected fast Hit on inner1"),
        }

        // Ask extending past `inner1` (0x2000) falls through to `outer` directly via fast path!
        match h
            .radix
            .lookup_with_tls(&mut tls, epoch, base + 0x1000, base + 0x3000)
        {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert!(Arc::ptr_eq(&duplicate, &outer)),
            _ => panic!("expected fast Hit on outer"),
        }

        // Boundary-crossing tiny buffer in both granule 0 and granule 1.
        for (left, right) in [
            (base + 0xFFE0, base + 0x1_0020),
            (base + 0x1_0000, base + 0x1_0040),
        ] {
            match h.radix.lookup_with_tls(&mut tls, epoch, left, right) {
                FastLookup::Hit {
                    copy: duplicate, ..
                } => assert!(Arc::ptr_eq(&duplicate, &cross)),
                _ => {
                    panic!("expected fast Hit on boundary-crossing buffer at {left:#x}..{right:#x}")
                }
            }
        }
        // Extending 1 byte past `cross` falls back to `outer`.
        match h
            .radix
            .lookup_with_tls(&mut tls, epoch, base + 0x1_0000, base + 0x1_0041)
        {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert!(Arc::ptr_eq(&duplicate, &outer)),
            _ => panic!("expected fallback to outer past cross end"),
        }

        // Spilled (>4) split entries all resolve accurately; gaps between them hit `outer`.
        for (s, p) in &extras {
            match h.radix.lookup_with_tls(&mut tls, epoch, *s, *s + 0x100) {
                FastLookup::Hit {
                    copy: duplicate, ..
                } => assert!(Arc::ptr_eq(&duplicate, p)),
                _ => panic!("expected fast Hit on spilled entry at {s:#x}"),
            }
            match h
                .radix
                .lookup_with_tls(&mut tls, epoch, *s + 0x100, *s + 0x180)
            {
                FastLookup::Hit {
                    copy: duplicate, ..
                } => assert!(Arc::ptr_eq(&duplicate, &outer)),
                _ => panic!("expected outer in gap at {:#x}", *s + 0x100),
            }
        }

        // Remove all inner/spilled entries and verify split collapses cleanly back to DIRECT (`outer`) then EMPTY!
        h.remove(5, base + 0x1000);
        h.remove(2, base + 0x1000);
        h.remove(3, base + 0xFFE0);
        for (index, (s, _)) in extras.iter().enumerate() {
            h.remove(10 + index, *s);
        }
        let epoch2 = h.radix.epoch();
        match h
            .radix
            .lookup_with_tls(&mut tls, epoch2, base + 0x1000, base + 0x1400)
        {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert!(Arc::ptr_eq(&duplicate, &outer)),
            _ => panic!("expected outer after collapsing split back to direct"),
        }
        h.remove(1, base);
        let epoch3 = h.radix.epoch();
        assert!(matches!(
            h.radix
                .lookup_with_tls(&mut tls, epoch3, base + 0x1000, base + 0x1400),
            FastLookup::Miss {
                empty_granule: true
            }
        ));
    }

    #[test]
    fn unmap_reinsert_same_leaf_invalidates_epoch_and_does_not_pin_retired_arc() {
        let harness = Harness::new();
        let mut tls = TlsCache::new();
        let address = 0x5000_0000u64;

        let p1 = Arc::new(TestPayload {
            id: 1,
            start: address,
            end: address + GRANULE_SIZE,
        });
        let weak_p1 = Arc::downgrade(&p1);
        harness.insert(1, address, GRANULE_SIZE, Some(p1), false);
        let ep1 = harness.radix.epoch();

        // Prime TLS cache.
        match harness
            .radix
            .lookup_with_tls(&mut tls, ep1, address, address + 64)
        {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert_eq!(duplicate.id, 1),
            _ => panic!("expected Hit for p1"),
        }
        // TLS cache stores Weak<T> only, so strong count is solely owned by Harness.
        assert_eq!(weak_p1.strong_count(), 2); // map + slot_shards

        // Remove p1 -> strong count must drop to 0 IMMEDIATELY even while TLS still holds its Weak!
        let discarded = harness.remove(1, address);
        drop(discarded);
        assert_eq!(
            weak_p1.strong_count(),
            0,
            "TLS cache must never pin retired Arc<Shadow>"
        );
        let ep2 = harness.radix.epoch();
        assert!(
            ep2 > ep1,
            "unmap inside same allocated leaf must advance monotonic epoch"
        );

        // Reinsert a brand-new payload at the EXACT SAME address in the SAME leaf (the exact
        // scenario v2's buggy active_leaf_count() missed!).
        let p2 = Arc::new(TestPayload {
            id: 2,
            start: address,
            end: address + GRANULE_SIZE,
        });
        harness.insert(1, address, GRANULE_SIZE, Some(p2.clone()), false);
        let ep3 = harness.radix.epoch();
        assert!(
            ep3 > ep2,
            "reinsert inside same allocated leaf must advance monotonic epoch"
        );

        match harness
            .radix
            .lookup_with_tls(&mut tls, ep3, address, address + 64)
        {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert!(
                Arc::ptr_eq(&duplicate, &p2),
                "must observe p2, never stale p1"
            ),
            _ => panic!("expected Hit for p2"),
        }

        // Replace payload in-place via set_shadow -> epoch & slot_gen must both advance!
        let p3 = Arc::new(TestPayload {
            id: 3,
            start: address,
            end: address + GRANULE_SIZE,
        });
        harness.set_shadow(1, address, p3.clone(), false);
        let ep4 = harness.radix.epoch();
        assert!(ep4 > ep3);
        match harness
            .radix
            .lookup_with_tls(&mut tls, ep4, address, address + 64)
        {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert!(Arc::ptr_eq(&duplicate, &p3), "must observe replaced p3"),
            _ => panic!("expected Hit for p3"),
        }
    }

    #[test]
    fn boundary_vas_aperture_straddle_high_va_zero_len_and_giant_overflow() {
        let h = Harness::new();
        let mut tls = TlsCache::new();

        // 1. Address 0..0x10000 (first granule).
        let p_zero = Arc::new(TestPayload {
            id: 1,
            start: 0,
            end: 0x1000,
        });
        h.insert(1, 0, 0x1000, Some(p_zero.clone()), false);
        let ep = h.radix.epoch();
        match h.radix.lookup_with_tls(&mut tls, ep, 0, 1) {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert!(Arc::ptr_eq(&duplicate, &p_zero)),
            _ => panic!("expected Hit at VA 0"),
        }
        assert!(matches!(
            h.radix.lookup_with_tls(&mut tls, ep, 0x1000, 0x1001),
            FastLookup::Miss { .. }
        ));

        // 2. Last granule of leaf 255 straddling APERTURE_END (1 TiB).
        let straddle_start = APERTURE_END - GRANULE_SIZE;
        let straddle_length = 2 * GRANULE_SIZE;
        let p_straddle = Arc::new(TestPayload {
            id: 2,
            start: straddle_start,
            end: straddle_start + straddle_length,
        });
        h.insert(
            2,
            straddle_start,
            straddle_length,
            Some(p_straddle.clone()),
            false,
        );
        let ep = h.radix.epoch();
        // Ask starting below 1 TiB and extending above 1 TiB hits radix DIRECT cell!
        match h
            .radix
            .lookup_with_tls(&mut tls, ep, straddle_start + 0x8000, APERTURE_END + 0x8000)
        {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert!(Arc::ptr_eq(&duplicate, &p_straddle)),
            _ => panic!("expected Hit straddling APERTURE_END"),
        }
        // Ask starting >= 1 TiB falls back cleanly to SlowPath -> reference BTreeMap finds it.
        assert!(matches!(
            h.radix
                .lookup_with_tls(&mut tls, ep, APERTURE_END, APERTURE_END + 64),
            FastLookup::SlowPath
        ));
        assert!(Arc::ptr_eq(
            &h.lookup(&mut tls, APERTURE_END, APERTURE_END + 64)
                .unwrap()
                .unwrap(),
            &p_straddle
        ));

        // 3. Pure high VA >= 1 TiB (e.g. 47-bit Windows user space 0x7e00_0000_0000) does NOT disable radix for < 1 TiB!
        let high_va = 0x7e00_0000_0000u64;
        let p_high = Arc::new(TestPayload {
            id: 3,
            start: high_va,
            end: high_va + 0x4000,
        });
        h.insert(3, high_va, 0x4000, Some(p_high.clone()), false);
        assert_eq!(h.radix.header.overflow_entries.load(Ordering::Acquire), 0);
        let ep = h.radix.epoch();
        // Low VA still hits fast path while high VA is registered.
        assert!(matches!(
            h.radix.lookup_with_tls(&mut tls, ep, 0, 1),
            FastLookup::Hit { .. }
        ));
        assert!(Arc::ptr_eq(
            &h.lookup(&mut tls, high_va + 16, high_va + 32)
                .unwrap()
                .unwrap(),
            &p_high
        ));

        // 4. Zero-length entry is safely unindexed and never holds a non-empty ask.
        h.insert(4, 0x10_0000, 0, None, false);
        let ep = h.radix.epoch();
        assert!(matches!(
            h.radix.lookup_with_tls(&mut tls, ep, 0x10_0000, 0x10_0001),
            FastLookup::Miss {
                empty_granule: true
            }
        ));
        h.remove(4, 0x10_0000);

        // 5. Giant span (> 16 GiB) activates overflow_entries cleanly and restores fast path upon removal.
        let giant_length = (MAX_RADIX_SPAN_GRANULES + 16) * GRANULE_SIZE;
        let p_giant = Arc::new(TestPayload {
            id: 5,
            start: 0x1_0000_0000,
            end: 0x1_0000_0000 + giant_length,
        });
        h.insert(5, 0x1_0000_0000, giant_length, Some(p_giant.clone()), false);
        assert_eq!(h.radix.header.overflow_entries.load(Ordering::Acquire), 1);
        let ep = h.radix.epoch();
        assert!(matches!(
            h.radix.lookup_with_tls(&mut tls, ep, 0, 1),
            FastLookup::SlowPath
        ));
        assert!(Arc::ptr_eq(
            &h.lookup(&mut tls, 0x2_0000_0000, 0x2_0000_0100)
                .unwrap()
                .unwrap(),
            &p_giant
        ));
        h.remove(5, 0x1_0000_0000);
        assert_eq!(h.radix.header.overflow_entries.load(Ordering::Acquire), 0);
        let ep = h.radix.epoch();
        assert!(matches!(
            h.radix.lookup_with_tls(&mut tls, ep, 0, 1),
            FastLookup::Hit { .. }
        ));
    }

    #[test]
    fn concurrent_readers_and_writers_preserve_linearizable_invariants() {
        let h = Arc::new(Harness::new());
        let base = 0x3000_0000u64;
        // Pre-install a permanent outer buffer so split/direct transitions happen continuously.
        let outer = Arc::new(TestPayload {
            id: 999,
            start: base,
            end: base + 16 * GRANULE_SIZE,
        });
        h.insert(1, base, 16 * GRANULE_SIZE, Some(outer.clone()), false);

        const READERS: usize = 6;
        const WRITERS: usize = 2;
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let start_barrier = Arc::new(Barrier::new(READERS + WRITERS));

        std::thread::scope(|scope| {
            let mut readers = Vec::new();
            for thread_id in 0..READERS {
                let h = h.clone();
                let finished = finished.clone();
                let start_barrier = start_barrier.clone();
                readers.push(scope.spawn(move || {
                    let mut tls = TlsCache::new();
                    let mut random_seed = 0x9E37_79B9_7F4A_7C15u64
                        ^ (thread_id as u64 + 1).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    let mut following = || {
                        random_seed ^= random_seed << 13;
                        random_seed ^= random_seed >> 7;
                        random_seed ^= random_seed << 17;
                        random_seed
                    };
                    start_barrier.wait();
                    let mut checks = 0u64;
                    while !finished.load(Ordering::Acquire) || checks < 2_000 {
                        let off = (following() % (18 * GRANULE_SIZE)) & !15;
                        let length = 1 + (following() % 0x2000);
                        let address = base + off;
                        let finish = address + length;
                        if let Some(Some(duplicate)) = h.lookup(&mut tls, address, finish) {
                            assert!(
                                duplicate.start <= address && finish <= duplicate.end,
                                "torn/invalid payload {:?} for [{address:#x}, {finish:#x})",
                                duplicate
                            );
                        }
                        let ep = h.radix.epoch();
                        let _ = h.radix.check_held_with_tls(&mut tls, ep, address, finish);
                        let _ = h
                            .radix
                            .any_copy_at_with_tls(&mut tls, ep, address, |p| p.id == 999);
                        checks += 1;
                    }
                }));
            }

            let mut writers = Vec::new();
            for wid in 0..WRITERS {
                let h = h.clone();
                let start_barrier = start_barrier.clone();
                writers.push(scope.spawn(move || {
                    let mut random_seed = 0xD1B5_4A32_D192_ED03u64
                        ^ (wid as u64 + 1).wrapping_mul(0x94D0_49BB_1331_11EB);
                    let mut following = || {
                        random_seed ^= random_seed << 13;
                        random_seed ^= random_seed >> 7;
                        random_seed ^= random_seed << 17;
                        random_seed
                    };
                    let resource_base = 100 + wid * 64;
                    let mut alive: Vec<(usize, u64)> = Vec::new();
                    start_barrier.wait();
                    for step in 0..600u64 {
                        let operation = following() % 4;
                        if (operation == 0 || alive.is_empty()) && alive.len() < 16 {
                            let resource = resource_base + (following() as usize % 32);
                            let off = (following() % (17 * GRANULE_SIZE)) & !0xFF;
                            let length = 0x100 + (following() % (3 * GRANULE_SIZE));
                            let begin = base + off;
                            let mat = (following() & 1) == 0;
                            let payload = mat.then(|| {
                                Arc::new(TestPayload {
                                    id: step * 10 + wid as u64,
                                    start: begin,
                                    end: begin + length,
                                })
                            });
                            h.insert(resource, begin, length, payload, false);
                            if !alive.contains(&(resource, begin)) {
                                alive.push((resource, begin));
                            }
                        } else if operation == 1 {
                            let index = (following() as usize) % alive.len();
                            let (resource, begin) = alive[index];
                            // Read authoritative end so TestPayload.end matches stored end.
                            let finish = {
                                let this_state = h.state.read().unwrap();
                                this_state.0.get(&(begin, resource)).map(|(e, ..)| *e)
                            };
                            if let Some(finish) = finish {
                                let p = Arc::new(TestPayload {
                                    id: 100_000 + step,
                                    start: begin,
                                    end: finish,
                                });
                                h.set_shadow(resource, begin, p, false);
                            }
                        } else {
                            let index = (following() as usize) % alive.len();
                            let (resource, begin) = alive.swap_remove(index);
                            h.remove(resource, begin);
                        }
                    }
                    for (resource, begin) in alive {
                        h.remove(resource, begin);
                    }
                }));
            }

            for writer in writers {
                writer.join().unwrap();
            }
            finished.store(true, Ordering::Release);
            for reader in readers {
                reader.join().unwrap();
            }
        });

        // After all writers settle, only `outer` remains and matches reference everywhere.
        let mut tls = TlsCache::new();
        for index in 0..18u64 {
            let address = base + index * GRANULE_SIZE + 0x100;
            let actual = h.lookup(&mut tls, address, address + 0x200);
            let expected = h.reference_lookup(address, address + 0x200);
            assert_eq!(actual, expected, "post-stress mismatch at granule {index}");
        }
    }

    #[test]
    fn differential_fuzz_matches_btreemap_exactly() {
        let harness = Harness::new();
        let mut tls = TlsCache::new();
        let base = 0x8000_0000u64;
        let mut random_seed = 0x1234_5678_9ABC_DEF0u64;
        let mut following = || {
            random_seed ^= random_seed << 13;
            random_seed ^= random_seed >> 7;
            random_seed ^= random_seed << 17;
            random_seed
        };
        let mut alive: Vec<(usize, u64, u64)> = Vec::new();

        for step in 0..500u64 {
            match following() % 5 {
                0 | 1 if alive.len() < 40 => {
                    let resource = 1 + (following() as usize % 64);
                    let off = (following() % (8 * GRANULE_SIZE)) & !0xFF;
                    let length = if following() % 5 == 0 {
                        (1 + following() % 4) * GRANULE_SIZE
                    } else {
                        0x100 + (following() % 0x4000)
                    };
                    let begin = base + off;
                    let mat = following() % 3 != 0;
                    let payload = mat.then(|| {
                        Arc::new(TestPayload {
                            id: step,
                            start: begin,
                            end: begin + length,
                        })
                    });
                    harness.insert(resource, begin, length, payload, false);
                    alive.retain(|&(item, this_item, _)| !(item == resource && this_item == begin));
                    alive.push((resource, begin, begin + length));
                }
                2 if !alive.is_empty() => {
                    let index = (following() as usize) % alive.len();
                    let (resource, begin, finish) = alive[index];
                    harness.set_shadow(
                        resource,
                        begin,
                        Arc::new(TestPayload {
                            id: 10_000 + step,
                            start: begin,
                            end: finish,
                        }),
                        false,
                    );
                }
                3 if !alive.is_empty() => {
                    let index = (following() as usize) % alive.len();
                    let (resource, begin, _) = alive.swap_remove(index);
                    harness.remove(resource, begin);
                }
                _ => {}
            }

            // Probe 16 random addresses & ranges and assert exact parity with BTreeMap.
            let ep = harness.radix.epoch();
            for _ in 0..16 {
                let off = (following() % (10 * GRANULE_SIZE)) & !0xF;
                let length = 1 + (following() % 0x8000);
                let address = base + off;
                let finish = address + length;
                let actual = harness.lookup(&mut tls, address, finish);
                let expected = harness.reference_lookup(address, finish);
                assert_eq!(
                    actual, expected,
                    "step {step} addr={address:#x}..{finish:#x}"
                );

                let held_fast = harness
                    .radix
                    .check_held_with_tls(&mut tls, ep, address, finish);
                if matches!(held_fast, FastViewExtent::Held) {
                    assert!(
                        expected.is_some(),
                        "check_held_with_tls false positive at {address:#x}..{finish:#x}"
                    );
                }
                if matches!(held_fast, FastViewExtent::EmptyGranule) {
                    assert!(
                        expected.is_none(),
                        "check_held_with_tls EmptyGranule false negative at {address:#x}..{finish:#x}"
                    );
                }
            }
        }
    }

    #[test]
    fn fed_kept_routes_to_slow_path_and_copies_probe_handles_direct_and_split() {
        let h = Harness::new();
        let mut tls = TlsCache::new();
        let base = 0x4000_0000u64;

        let fed = Arc::new(TestPayload {
            id: 77,
            start: base,
            end: base + 2 * GRANULE_SIZE,
        });
        h.insert(1, base, 2 * GRANULE_SIZE, Some(fed.clone()), true);
        let ep = h.radix.epoch();
        // Direct fed_kept entry must route to SlowPath so KEPT_ANSWERS (Rc<Arc<Shadow>>) is populated.
        assert!(matches!(
            h.radix
                .lookup_with_tls(&mut tls, ep, base + 0x10, base + 0x20),
            FastLookup::SlowPath
        ));
        assert_eq!(
            h.radix
                .any_copy_at_with_tls(&mut tls, ep, base + 0x10, |p| p.id == 77),
            Some(true)
        );
        assert_eq!(
            h.radix
                .any_copy_at_with_tls(&mut tls, ep, base + 0x10, |p| p.id == 88),
            Some(false)
        );

        // Add non-fed inner buffer in granule 0 -> split cell.
        let nested = Arc::new(TestPayload {
            id: 88,
            start: base + 0x100,
            end: base + 0x200,
        });
        h.insert(2, base + 0x100, 0x100, Some(nested.clone()), false);
        let ep2 = h.radix.epoch();
        // Inside inner -> fast Hit on inner.
        match h
            .radix
            .lookup_with_tls(&mut tls, ep2, base + 0x100, base + 0x180)
        {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert!(Arc::ptr_eq(&duplicate, &nested)),
            _ => panic!("expected fast Hit on non-fed inner buffer inside fed split granule"),
        }
        // Outside inner -> fed_kept outer routes to SlowPath.
        assert!(matches!(
            h.radix
                .lookup_with_tls(&mut tls, ep2, base + 0x300, base + 0x320),
            FastLookup::SlowPath
        ));
        // Both copies exist at base + 0x110 in `any_copy_at_with_tls`.
        assert_eq!(
            h.radix
                .any_copy_at_with_tls(&mut tls, ep2, base + 0x110, |p| p.id == 77),
            Some(true)
        );
        assert_eq!(
            h.radix
                .any_copy_at_with_tls(&mut tls, ep2, base + 0x110, |p| p.id == 88),
            Some(true)
        );
        assert_eq!(
            h.radix
                .any_copy_at_with_tls(&mut tls, ep2, base + 0x300, |p| p.id == 88),
            Some(false)
        );
        assert_eq!(
            h.radix
                .any_copy_at_with_tls(&mut tls, ep2, base + 0x300, |p| p.id == 77),
            Some(true)
        );
    }

    #[test]
    fn outer_buffer_behind_more_than_64_inner_buffers_agrees_across_all_paths() {
        let h = Harness::new();
        let mut tls = TlsCache::new();
        let base = 0x6000_0000u64;
        let outer_length = 8 * GRANULE_SIZE;

        // Register outer buffer P initially UNMATERIALIZED, then 80 small inner buffers
        // between P.start and a gap X in granule 4 (`base + 4 * GRANULE_SIZE + 0x400`).
        h.insert(1, base, outer_length, None, false);
        for index in 0..80u64 {
            let s = base + 0x1000 + index * 0x800;
            let p = Arc::new(TestPayload {
                id: 1000 + index,
                start: s,
                end: s + 0x400,
            });
            h.insert(10 + index as usize, s, 0x400, Some(p), false);
        }
        let gap = base + 4 * GRANULE_SIZE + 0x400;
        let gap_end = gap + 0x100;

        // Before P is materialized: fast path routes to SlowPath, locked radix lookup
        // AND unbounded reference lookup BOTH find P (key = (base, 1)) — zero .take(64) drop!
        let ep1 = h.radix.epoch();
        assert!(matches!(
            h.radix.lookup_with_tls(&mut tls, ep1, gap, gap_end),
            FastLookup::SlowPath
        ));
        assert!(matches!(
            h.radix.check_held_with_tls(&mut tls, ep1, gap, gap_end),
            FastViewExtent::Held
        ));
        assert_eq!(
            h.radix.any_copy_at_with_tls(&mut tls, ep1, gap, |_| true),
            Some(false)
        );
        {
            let _g = h.state.read().unwrap();
            let locked = h
                .radix
                .holding_locked(gap, gap_end)
                .unwrap()
                .expect("outer P must be found");
            assert_eq!(locked.key, (base, 1));
            assert!(locked.min_from <= gap);
        }
        assert!(h.reference_lookup(gap, gap_end).unwrap().is_none());

        // Materialize P: fast lookup, locked lookup, check_held, and any_copy_at all agree on P.
        let outer = Arc::new(TestPayload {
            id: 42,
            start: base,
            end: base + outer_length,
        });
        h.set_shadow(1, base, outer.clone(), false);
        let ep2 = h.radix.epoch();
        match h.radix.lookup_with_tls(&mut tls, ep2, gap, gap_end) {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert!(Arc::ptr_eq(&duplicate, &outer)),
            _ => panic!("expected fast Hit on outer P behind >64 inner buffers"),
        }
        assert!(matches!(
            h.radix.check_held_with_tls(&mut tls, ep2, gap, gap_end),
            FastViewExtent::Held
        ));
        assert_eq!(
            h.radix
                .any_copy_at_with_tls(&mut tls, ep2, gap, |p| p.id == 42),
            Some(true)
        );
        {
            let _g = h.state.read().unwrap();
            let locked = h
                .radix
                .holding_locked(gap, gap_end)
                .unwrap()
                .expect("outer P must be found");
            assert_eq!(locked.key, (base, 1));
        }
        assert!(Arc::ptr_eq(
            &h.reference_lookup(gap, gap_end).unwrap().unwrap(),
            &outer
        ));
    }

    #[test]
    fn clear_shadow_drops_strong_ref_and_routes_readers_to_slow_path() {
        let h = Harness::new();
        let base = 0x0000_3000_0000u64;
        let length = 4 * GRANULE_SIZE;
        let payload = Arc::new(TestPayload {
            id: 77,
            start: base,
            end: base + length,
        });
        h.insert(1, base, base + length, Some(payload.clone()), false);

        let mut tls = TlsCache::new();
        let ep1 = h.radix.epoch();
        match h.radix.lookup_with_tls(&mut tls, ep1, base, base + 64) {
            FastLookup::Hit {
                copy: duplicate, ..
            } => assert!(Arc::ptr_eq(&duplicate, &payload)),
            _ => panic!("expected Hit before clear_shadow"),
        }

        // Clear materialized shadow while keeping entry registered.
        let (old_entry, old_radix) = {
            let mut lock_guard = h.state.write().unwrap();
            h.radix.begin_write();
            let (mapping, writer) = &mut *lock_guard;
            let record = mapping.get_mut(&(base, 1)).unwrap();
            assert!(record.1.has_shadow());
            let old_r = writer.clear_shadow(&h.radix, &mut record.1);
            let old_e = record.2.take();
            h.radix.end_write();
            (old_e, old_r)
        };
        assert!(old_entry.is_some() && old_radix.is_some());
        drop(old_entry);
        drop(old_radix);
        assert_eq!(
            Arc::strong_count(&payload),
            1,
            "only test local Arc remains after clear_shadow"
        );

        // Readers now route to SlowPath (remake) instead of returning stale Hit.
        let ep2 = h.radix.epoch();
        assert!(matches!(
            h.radix.lookup_with_tls(&mut tls, ep2, base, base + 64),
            FastLookup::SlowPath
        ));
    }
}
