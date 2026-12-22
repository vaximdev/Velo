//! 3-level 64 KiB page-indexed radix tables covering the full 47-bit Windows
//! x86-64 user virtual address space (`0..128 TiB`, page indices `0..2^31`).
//!
//! Geometry (`PAGE = 64 KiB`):
//! - L0 (root): 10 bits -> 1,024 slots (each covers 128 GiB = 2^21 pages)
//! - L1 (dir) : 10 bits -> 1,024 slots (each covers 128 MiB = 2^11 pages)
//! - L2 (leaf): 11 bits -> 2,048 pages (128 MiB per active slab)
//!
//! Provides:
//! - [`PageBits`]: single-writer bitset (`[u64; 32]` = 256 B per 128 MiB leaf)
//!   replacing `BTreeSet<usize>` in `watch::Guards` (`protected`, `clean`,
//!   `absent`, `views`) with 64-block-per-instruction range ops.
//! - [`AtomicPageBits`]: lock-free atomic bitset powering `titleviews::shown`
//!   in `safecopy::read` without taking the `VIEWS` mutex.
//! - [`PageU64`]: single-writer page-to-`u64` map with a `[u64; 32]` presence
//!   bitmask per leaf, replacing `BTreeMap<usize, u64>` in `watch::Journal`.
//!
//! Any synthetic page index `>= 2^31` falls back transparently to a sparse
//! `BTreeSet`/`BTreeMap` overflow so all `usize` indices remain valid.

use std::collections::{BTreeMap, BTreeSet};
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

const L0_BITS: usize = 10;
const L1_BITS: usize = 10;
const L2_BITS: usize = 11;

const L0_LEN: usize = 1 << L0_BITS; // 1024
const L1_LEN: usize = 1 << L1_BITS; // 1024
const L2_LEN: usize = 1 << L2_BITS; // 2048
const L2_WORDS: usize = L2_LEN / 64; // 32

const L1_SHIFT: usize = L2_BITS; // 11
const L0_SHIFT: usize = L1_BITS + L2_BITS; // 21
const MAX_PAGE: usize = 1usize << (L0_BITS + L1_BITS + L2_BITS); // 2^31 (128 TiB @ 64 KiB)

#[inline]
fn split(page: usize) -> (usize, usize, usize, usize) {
    let i0 = page >> L0_SHIFT;
    let i1 = (page >> L1_SHIFT) & (L1_LEN - 1);
    let i2 = page & (L2_LEN - 1);
    (i0, i1, i2 >> 6, i2 & 63)
}

/// Bitmask covering bits `[lo..hi)` inside a 64-bit word (`0 <= lo < hi <= 64`).
#[inline]
fn word_mask(low: usize, high: usize) -> u64 {
    let width = high - low;
    if width >= 64 {
        u64::MAX
    } else {
        ((1u64 << width) - 1) << low
    }
}

// ---------------------------------------------------------------------------
// PageBits (single-writer 64 KiB page bitset)
// ---------------------------------------------------------------------------

type BitLeaf = [u64; L2_WORDS];
type BitL1 = [Option<Box<BitLeaf>>; L1_LEN];
type BitL0 = [Option<Box<BitL1>>; L0_LEN];

pub(crate) struct PageBits {
    root: Option<Box<BitL0>>,
    overflow: BTreeSet<usize>,
    count: usize,
}

impl PageBits {
    pub(crate) const fn new() -> Self {
        Self {
            root: None,
            overflow: BTreeSet::new(),
            count: 0,
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    pub(crate) fn contains(&self, page: usize) -> bool {
        if page >= MAX_PAGE {
            return self.overflow.contains(&page);
        }
        let Some(root) = self.root.as_deref() else {
            return false;
        };
        let (i0, i1, w, b) = split(page);
        let Some(l1) = root[i0].as_deref() else {
            return false;
        };
        let Some(leaf) = l1[i1].as_deref() else {
            return false;
        };
        (leaf[w] & (1u64 << b)) != 0
    }

    #[inline]
    fn leaf_mut(&mut self, i0: usize, i1: usize) -> &mut BitLeaf {
        let root = self
            .root
            .get_or_insert_with(|| Box::new([const { None }; L0_LEN]));
        let or_insert_with = root[i0].get_or_insert_with(|| Box::new([const { None }; L1_LEN]));
        or_insert_with[i1].get_or_insert_with(|| Box::new([0u64; L2_WORDS]))
    }

    #[inline]
    pub(crate) fn insert(&mut self, page: usize) -> bool {
        if page >= MAX_PAGE {
            let added = self.overflow.insert(page);
            self.count += usize::from(added);
            return added;
        }
        let (i0, i1, w, b) = split(page);
        let leaf = self.leaf_mut(i0, i1);
        let bit_mask = 1u64 << b;
        if (leaf[w] & bit_mask) != 0 {
            return false;
        }
        leaf[w] |= bit_mask;
        self.count += 1;
        true
    }

    #[inline]
    pub(crate) fn remove(&mut self, page: usize) -> bool {
        if page >= MAX_PAGE {
            let missing = self.overflow.remove(&page);
            self.count -= usize::from(missing);
            return missing;
        }
        let Some(root) = self.root.as_deref_mut() else {
            return false;
        };
        let (i0, i1, w, b) = split(page);
        let Some(l1) = root[i0].as_deref_mut() else {
            return false;
        };
        let Some(leaf) = l1[i1].as_deref_mut() else {
            return false;
        };
        let bit_mask = 1u64 << b;
        if (leaf[w] & bit_mask) == 0 {
            return false;
        }
        leaf[w] &= !bit_mask;
        self.count -= 1;
        true
    }

    /// Inserts all pages in `[first, last)`.
    pub(crate) fn insert_range(&mut self, first: usize, latest: usize) {
        if first >= latest {
            return;
        }
        let mut this_first = first;
        let fast_end = latest.min(MAX_PAGE);
        while this_first < fast_end {
            let i0 = this_first >> L0_SHIFT;
            let i1 = (this_first >> L1_SHIFT) & (L1_LEN - 1);
            let leaf_end = (((this_first >> L1_SHIFT) + 1) << L1_SHIFT).min(fast_end);
            let leaf = self.leaf_mut(i0, i1);
            let mut added = 0usize;
            while this_first < leaf_end {
                let w = (this_first & (L2_LEN - 1)) >> 6;
                let low = this_first & 63;
                let high = (low + (leaf_end - this_first)).min(64);
                let bit_mask = word_mask(low, high);
                let earlier = leaf[w];
                let later = earlier | bit_mask;
                if later != earlier {
                    leaf[w] = later;
                    added += (later ^ earlier).count_ones() as usize;
                }
                this_first += high - low;
            }
            self.count += added;
        }
        while this_first < latest {
            self.insert(this_first);
            this_first += 1;
        }
    }

    /// Removes all pages in `[first, last)`.
    pub(crate) fn remove_range(&mut self, first: usize, latest: usize) {
        if first >= latest || self.count == 0 {
            return;
        }
        let mut this_first = first;
        let fast_end = latest.min(MAX_PAGE);
        if let Some(root) = self.root.as_deref_mut() {
            let mut removed = 0usize;
            while this_first < fast_end {
                let i0 = this_first >> L0_SHIFT;
                let Some(l1) = root[i0].as_deref_mut() else {
                    this_first = ((i0 + 1) << L0_SHIFT).min(fast_end);
                    continue;
                };
                let i1 = (this_first >> L1_SHIFT) & (L1_LEN - 1);
                let Some(leaf) = l1[i1].as_deref_mut() else {
                    this_first = (((this_first >> L1_SHIFT) + 1) << L1_SHIFT).min(fast_end);
                    continue;
                };
                let leaf_end = (((this_first >> L1_SHIFT) + 1) << L1_SHIFT).min(fast_end);
                while this_first < leaf_end {
                    let w = (this_first & (L2_LEN - 1)) >> 6;
                    let low = this_first & 63;
                    let high = (low + (leaf_end - this_first)).min(64);
                    let bit_mask = word_mask(low, high);
                    let earlier = leaf[w];
                    let later = earlier & !bit_mask;
                    if later != earlier {
                        leaf[w] = later;
                        removed += (earlier ^ later).count_ones() as usize;
                    }
                    this_first += high - low;
                }
            }
            self.count -= removed;
        } else {
            this_first = fast_end;
        }
        if this_first < latest && !self.overflow.is_empty() {
            let missing: Vec<usize> = self.overflow.range(this_first..latest).copied().collect();
            for page in missing {
                self.overflow.remove(&page);
                self.count -= 1;
            }
        }
    }

    /// Calls `f(page)` for every set page in `[first, last)` in ascending order.
    pub(crate) fn for_each_in_range(
        &self,
        first: usize,
        latest: usize,
        mut callback: impl FnMut(usize),
    ) {
        if first >= latest || self.count == 0 {
            return;
        }
        let mut this_first = first;
        let fast_end = latest.min(MAX_PAGE);
        if let Some(root) = self.root.as_deref() {
            while this_first < fast_end {
                let i0 = this_first >> L0_SHIFT;
                let Some(l1) = root[i0].as_deref() else {
                    this_first = ((i0 + 1) << L0_SHIFT).min(fast_end);
                    continue;
                };
                let i1 = (this_first >> L1_SHIFT) & (L1_LEN - 1);
                let Some(leaf) = l1[i1].as_deref() else {
                    this_first = (((this_first >> L1_SHIFT) + 1) << L1_SHIFT).min(fast_end);
                    continue;
                };
                let leaf_base = (this_first >> L1_SHIFT) << L1_SHIFT;
                let leaf_end = (leaf_base + L2_LEN).min(fast_end);
                while this_first < leaf_end {
                    let w = (this_first & (L2_LEN - 1)) >> 6;
                    let low = this_first & 63;
                    let high = (low + (leaf_end - this_first)).min(64);
                    let mut bit_pattern = leaf[w] & word_mask(low, high);
                    let word_base = leaf_base + (w << 6);
                    while bit_pattern != 0 {
                        let bit = bit_pattern.trailing_zeros() as usize;
                        callback(word_base + bit);
                        bit_pattern &= bit_pattern - 1;
                    }
                    this_first += high - low;
                }
            }
        } else {
            this_first = fast_end;
        }
        if this_first < latest && !self.overflow.is_empty() {
            for &page in self.overflow.range(this_first..latest) {
                callback(page);
            }
        }
    }

    /// The first page in `[first, last)` NOT present in `self`, or `last` if all are present.
    pub(crate) fn first_missing(&self, first: usize, latest: usize) -> usize {
        if first >= latest {
            return latest;
        }
        let mut this_first = first;
        let fast_end = latest.min(MAX_PAGE);
        if this_first < fast_end {
            let Some(root) = self.root.as_deref() else {
                return this_first;
            };
            while this_first < fast_end {
                let i0 = this_first >> L0_SHIFT;
                let Some(l1) = root[i0].as_deref() else {
                    return this_first;
                };
                let i1 = (this_first >> L1_SHIFT) & (L1_LEN - 1);
                let Some(leaf) = l1[i1].as_deref() else {
                    return this_first;
                };
                let leaf_base = (this_first >> L1_SHIFT) << L1_SHIFT;
                let leaf_end = (leaf_base + L2_LEN).min(fast_end);
                while this_first < leaf_end {
                    let w = (this_first & (L2_LEN - 1)) >> 6;
                    let low = this_first & 63;
                    let high = (low + (leaf_end - this_first)).min(64);
                    let bit_mask = word_mask(low, high);
                    let missing = (!leaf[w]) & bit_mask;
                    if missing != 0 {
                        return leaf_base + (w << 6) + missing.trailing_zeros() as usize;
                    }
                    this_first += high - low;
                }
            }
        }
        if this_first < latest {
            for &present in self.overflow.range(this_first..latest) {
                if present > this_first {
                    return this_first;
                }
                this_first = present + 1;
            }
            if this_first < latest {
                return this_first;
            }
        }
        latest
    }

    /// Maximal contiguous sub-ranges `[start, end)` of `[first, last)` whose
    /// pages are NOT present in `self`. Zero allocation when all pages are present.
    pub(crate) fn missing_runs(&self, first: usize, latest: usize) -> Vec<(usize, usize)> {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        if first >= latest {
            return runs;
        }
        let mut push_missing = |origin: usize, destination: usize| {
            if origin >= destination {
                return;
            }
            match runs.last_mut() {
                Some(last_run) if last_run.1 == origin => last_run.1 = destination,
                _ => runs.push((origin, destination)),
            }
        };
        let mut this_first = first;
        let fast_end = latest.min(MAX_PAGE);
        if this_first < fast_end {
            match self.root.as_deref() {
                None => {
                    push_missing(this_first, fast_end);
                    this_first = fast_end;
                }
                Some(root) => {
                    while this_first < fast_end {
                        let i0 = this_first >> L0_SHIFT;
                        let Some(l1) = root[i0].as_deref() else {
                            let following = ((i0 + 1) << L0_SHIFT).min(fast_end);
                            push_missing(this_first, following);
                            this_first = following;
                            continue;
                        };
                        let i1 = (this_first >> L1_SHIFT) & (L1_LEN - 1);
                        let Some(leaf) = l1[i1].as_deref() else {
                            let following =
                                (((this_first >> L1_SHIFT) + 1) << L1_SHIFT).min(fast_end);
                            push_missing(this_first, following);
                            this_first = following;
                            continue;
                        };
                        let leaf_base = (this_first >> L1_SHIFT) << L1_SHIFT;
                        let leaf_end = (leaf_base + L2_LEN).min(fast_end);
                        while this_first < leaf_end {
                            let w = (this_first & (L2_LEN - 1)) >> 6;
                            let low = this_first & 63;
                            let high = (low + (leaf_end - this_first)).min(64);
                            let bit_mask = word_mask(low, high);
                            let missing = (!leaf[w]) & bit_mask;
                            if missing == 0 {
                                this_first += high - low;
                                continue;
                            }
                            if missing == bit_mask {
                                push_missing(this_first, this_first + (high - low));
                                this_first += high - low;
                                continue;
                            }
                            // Split word into contiguous runs of 1-bits in `missing`.
                            let word_base = leaf_base + (w << 6);
                            let mut rem = missing;
                            while rem != 0 {
                                let start_bit = rem.trailing_zeros() as usize;
                                let shifted = rem >> start_bit;
                                let length = shifted.trailing_ones() as usize;
                                push_missing(word_base + start_bit, word_base + start_bit + length);
                                rem &= !word_mask(start_bit, start_bit + length);
                            }
                            this_first += high - low;
                        }
                    }
                }
            }
        }
        if this_first < latest {
            let mut current = this_first;
            for &present in self.overflow.range(this_first..latest) {
                if present > current {
                    push_missing(current, present);
                }
                current = present + 1;
            }
            if current < latest {
                push_missing(current, latest);
            }
        }
        runs
    }
}

// ---------------------------------------------------------------------------
// AtomicPageBits (lock-free 64 KiB bitset for `titleviews::shown`)
// ---------------------------------------------------------------------------

struct AtomicBitLeaf {
    words: [AtomicU64; L2_WORDS],
}

impl AtomicBitLeaf {
    fn new_boxed() -> *mut Self {
        Box::into_raw(Box::new(Self {
            words: [const { AtomicU64::new(0) }; L2_WORDS],
        }))
    }
}

struct AtomicBitL1 {
    leaves: [AtomicPtr<AtomicBitLeaf>; L1_LEN],
}

impl AtomicBitL1 {
    fn new_boxed() -> *mut Self {
        Box::into_raw(Box::new(Self {
            leaves: [const { AtomicPtr::new(ptr::null_mut()) }; L1_LEN],
        }))
    }
}

/// Lock-free 3-level 64 KiB atomic bitset covering `[0, 2^31)` pages (`0..128 TiB`).
/// L1/L2 slabs are allocated lazily via CAS and live for the process lifetime.
pub(crate) struct AtomicPageBits {
    root: [AtomicPtr<AtomicBitL1>; L0_LEN],
}

impl AtomicPageBits {
    pub(crate) const fn new() -> Self {
        Self {
            root: [const { AtomicPtr::new(ptr::null_mut()) }; L0_LEN],
        }
    }

    #[inline]
    pub(crate) fn covers(first: usize, latest: usize) -> bool {
        first <= latest && latest <= MAX_PAGE
    }

    fn get_or_alloc_leaf(&self, i0: usize, i1: usize) -> &AtomicBitLeaf {
        let mut l1_pointer = self.root[i0].load(Ordering::Acquire);
        if l1_pointer.is_null() {
            let renewed = AtomicBitL1::new_boxed();
            match self.root[i0].compare_exchange(
                ptr::null_mut(),
                renewed,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => l1_pointer = renewed,
                Err(existing) => {
                    // SAFETY: `fresh` was never published.
                    unsafe { drop(Box::from_raw(renewed)) };
                    l1_pointer = existing;
                }
            }
        }
        // SAFETY: `l1_ptr` is a valid leaked `Box<AtomicBitL1>`.
        let l1 = unsafe { &*l1_pointer };
        let mut leaf_pointer = l1.leaves[i1].load(Ordering::Acquire);
        if leaf_pointer.is_null() {
            let renewed = AtomicBitLeaf::new_boxed();
            match l1.leaves[i1].compare_exchange(
                ptr::null_mut(),
                renewed,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => leaf_pointer = renewed,
                Err(existing) => {
                    // SAFETY: `fresh` was never published.
                    unsafe { drop(Box::from_raw(renewed)) };
                    leaf_pointer = existing;
                }
            }
        }
        // SAFETY: `leaf_ptr` is a valid leaked `Box<AtomicBitLeaf>`.
        unsafe { &*leaf_pointer }
    }

    /// Sets all bits in `[first, last)` (caller must ensure `last <= MAX_PAGE`).
    pub(crate) fn set_range(&self, first: usize, latest: usize) {
        let mut this_first = first;
        let finish = latest.min(MAX_PAGE);
        while this_first < finish {
            let i0 = this_first >> L0_SHIFT;
            let i1 = (this_first >> L1_SHIFT) & (L1_LEN - 1);
            let leaf_end = (((this_first >> L1_SHIFT) + 1) << L1_SHIFT).min(finish);
            let leaf = self.get_or_alloc_leaf(i0, i1);
            while this_first < leaf_end {
                let w = (this_first & (L2_LEN - 1)) >> 6;
                let low = this_first & 63;
                let high = (low + (leaf_end - this_first)).min(64);
                leaf.words[w].fetch_or(word_mask(low, high), Ordering::Release);
                this_first += high - low;
            }
        }
    }

    /// Clears all bits in `[first, last)` (never allocates).
    pub(crate) fn clear_range(&self, first: usize, latest: usize) {
        let mut this_first = first;
        let finish = latest.min(MAX_PAGE);
        while this_first < finish {
            let i0 = this_first >> L0_SHIFT;
            let l1_pointer = self.root[i0].load(Ordering::Acquire);
            if l1_pointer.is_null() {
                this_first = ((i0 + 1) << L0_SHIFT).min(finish);
                continue;
            }
            // SAFETY: valid leaked `Box<AtomicBitL1>`.
            let l1 = unsafe { &*l1_pointer };
            let i1 = (this_first >> L1_SHIFT) & (L1_LEN - 1);
            let leaf_pointer = l1.leaves[i1].load(Ordering::Acquire);
            if leaf_pointer.is_null() {
                this_first = (((this_first >> L1_SHIFT) + 1) << L1_SHIFT).min(finish);
                continue;
            }
            // SAFETY: valid leaked `Box<AtomicBitLeaf>`.
            let leaf = unsafe { &*leaf_pointer };
            let leaf_end = (((this_first >> L1_SHIFT) + 1) << L1_SHIFT).min(finish);
            while this_first < leaf_end {
                let w = (this_first & (L2_LEN - 1)) >> 6;
                let low = this_first & 63;
                let high = (low + (leaf_end - this_first)).min(64);
                leaf.words[w].fetch_and(!word_mask(low, high), Ordering::Release);
                this_first += high - low;
            }
        }
    }

    /// Returns true iff every bit in `[first, last)` is set (100% lock-free).
    pub(crate) fn all_set(&self, first: usize, latest: usize) -> bool {
        if first >= latest {
            return true;
        }
        if latest > MAX_PAGE {
            return false;
        }
        let mut this_first = first;
        while this_first < latest {
            let i0 = this_first >> L0_SHIFT;
            let l1_pointer = self.root[i0].load(Ordering::Acquire);
            if l1_pointer.is_null() {
                return false;
            }
            // SAFETY: valid leaked `Box<AtomicBitL1>`.
            let l1 = unsafe { &*l1_pointer };
            let i1 = (this_first >> L1_SHIFT) & (L1_LEN - 1);
            let leaf_pointer = l1.leaves[i1].load(Ordering::Acquire);
            if leaf_pointer.is_null() {
                return false;
            }
            // SAFETY: valid leaked `Box<AtomicBitLeaf>`.
            let leaf = unsafe { &*leaf_pointer };
            let leaf_end = (((this_first >> L1_SHIFT) + 1) << L1_SHIFT).min(latest);
            while this_first < leaf_end {
                let w = (this_first & (L2_LEN - 1)) >> 6;
                let low = this_first & 63;
                let high = (low + (leaf_end - this_first)).min(64);
                let bit_mask = word_mask(low, high);
                if (leaf.words[w].load(Ordering::Acquire) & bit_mask) != bit_mask {
                    return false;
                }
                this_first += high - low;
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// PageU64 (single-writer 64 KiB page -> u64 map for `watch::Journal::written`)
// ---------------------------------------------------------------------------

struct U64Leaf {
    present: [u64; L2_WORDS],
    values: [u64; L2_LEN],
}

type U64L1 = [Option<Box<U64Leaf>>; L1_LEN];
type U64L0 = [Option<Box<U64L1>>; L0_LEN];

pub(crate) struct PageU64 {
    root: Option<Box<U64L0>>,
    overflow: BTreeMap<usize, u64>,
}

impl PageU64 {
    pub(crate) const fn new() -> Self {
        Self {
            root: None,
            overflow: BTreeMap::new(),
        }
    }

    #[inline]
    pub(crate) fn insert(&mut self, page: usize, value: u64) {
        if page >= MAX_PAGE {
            self.overflow.insert(page, value);
            return;
        }
        let (i0, i1, w, b) = split(page);
        let root = self
            .root
            .get_or_insert_with(|| Box::new([const { None }; L0_LEN]));
        let or_insert_with = root[i0].get_or_insert_with(|| Box::new([const { None }; L1_LEN]));
        let leaf = or_insert_with[i1].get_or_insert_with(|| {
            Box::new(U64Leaf {
                present: [0u64; L2_WORDS],
                values: [0u64; L2_LEN],
            })
        });
        leaf.present[w] |= 1u64 << b;
        leaf.values[page & (L2_LEN - 1)] = value;
    }

    /// Collects all `(page, value)` pairs in `[first, last)` in ascending page order.
    #[cfg(test)]
    pub(crate) fn collect_range(&self, first: usize, latest: usize) -> Vec<(usize, u64)> {
        let mut output = Vec::new();
        self.for_each_in_range(first, latest, |p, v| output.push((p, v)));
        output
    }

    /// Calls `f(page, value)` for every stored entry in `[first, last)` in ascending order.
    pub(crate) fn for_each_in_range(
        &self,
        first: usize,
        latest: usize,
        mut callback: impl FnMut(usize, u64),
    ) {
        if first >= latest {
            return;
        }
        let mut this_first = first;
        let fast_end = latest.min(MAX_PAGE);
        if let Some(root) = self.root.as_deref() {
            while this_first < fast_end {
                let i0 = this_first >> L0_SHIFT;
                let Some(l1) = root[i0].as_deref() else {
                    this_first = ((i0 + 1) << L0_SHIFT).min(fast_end);
                    continue;
                };
                let i1 = (this_first >> L1_SHIFT) & (L1_LEN - 1);
                let Some(leaf) = l1[i1].as_deref() else {
                    this_first = (((this_first >> L1_SHIFT) + 1) << L1_SHIFT).min(fast_end);
                    continue;
                };
                let leaf_base = (this_first >> L1_SHIFT) << L1_SHIFT;
                let leaf_end = (leaf_base + L2_LEN).min(fast_end);
                while this_first < leaf_end {
                    let w = (this_first & (L2_LEN - 1)) >> 6;
                    let low = this_first & 63;
                    let high = (low + (leaf_end - this_first)).min(64);
                    let mut bit_pattern = leaf.present[w] & word_mask(low, high);
                    let word_off = w << 6;
                    while bit_pattern != 0 {
                        let bit = bit_pattern.trailing_zeros() as usize;
                        let index = word_off + bit;
                        callback(leaf_base + index, leaf.values[index]);
                        bit_pattern &= bit_pattern - 1;
                    }
                    this_first += high - low;
                }
            }
        } else {
            this_first = fast_end;
        }
        if this_first < latest && !self.overflow.is_empty() {
            for (&page, &value) in self.overflow.range(this_first..latest) {
                callback(page, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;
    use std::sync::Mutex;
    use std::time::Instant;

    fn ref_first_missing(b_tree_set: &BTreeSet<usize>, first: usize, latest: usize) -> usize {
        let mut expected = first;
        for &item in b_tree_set.range(first..latest) {
            if item != expected {
                return expected;
            }
            expected += 1;
        }
        expected
    }

    fn ref_missing_runs(
        b_tree_set: &BTreeSet<usize>,
        first: usize,
        latest: usize,
    ) -> Vec<(usize, usize)> {
        let mut runs = Vec::new();
        let mut expected = first;
        for &item in b_tree_set.range(first..latest) {
            if item > expected {
                runs.push((expected, item));
            }
            expected = item + 1;
        }
        if expected < latest {
            runs.push((expected, latest));
        }
        runs
    }

    #[test]
    fn page_bits_matches_btreeset_across_47bit_and_overflow() {
        let mut page_bits = PageBits::new();
        let mut ref_set = BTreeSet::new();

        // Test low pages, 47-bit pages (0x7400_0000_0000 >> 16), leaf boundaries (2048), and overflow
        let bases = [0usize, 2040, 100_000, 0x7400_0000_0000 >> 16, MAX_PAGE - 8];
        for base in bases {
            page_bits.insert_range(base + 2, base + 135);
            ref_set.extend(base + 2..base + 135);

            page_bits.remove_range(base + 60, base + 70);
            for index in base + 60..base + 70 {
                ref_set.remove(&index);
            }

            assert!(page_bits.remove(base + 2));
            assert!(!page_bits.remove(base + 2));
            ref_set.remove(&(base + 2));

            assert!(page_bits.insert(base + 64));
            assert!(!page_bits.insert(base + 64));
            ref_set.insert(base + 64);

            for &(low, high) in &[
                (base, base + 150),
                (base + 3, base + 60),
                (base + 59, base + 72),
                (base + 70, base + 135),
                (base + 64, base + 65),
            ] {
                assert_eq!(
                    page_bits.first_missing(low, high),
                    ref_first_missing(&ref_set, low, high)
                );
                assert_eq!(
                    page_bits.missing_runs(low, high),
                    ref_missing_runs(&ref_set, low, high)
                );
                let mut actual = Vec::new();
                page_bits.for_each_in_range(low, high, |p| actual.push(p));
                let expected: Vec<usize> = ref_set.range(low..high).copied().collect();
                assert_eq!(actual, expected);
            }
        }
        assert_eq!(page_bits.is_empty(), ref_set.is_empty());
    }

    #[test]
    fn atomic_page_bits_set_clear_and_all_set() {
        let bit_pattern = AtomicPageBits::new();
        let base = 0x7400_0000_0000usize >> 16;
        assert!(!bit_pattern.all_set(base, base + 10));
        bit_pattern.set_range(base, base + 2100);
        assert!(bit_pattern.all_set(base, base + 2100));
        assert!(bit_pattern.all_set(base + 63, base + 2049));
        assert!(!bit_pattern.all_set(base - 1, base + 10));
        assert!(!bit_pattern.all_set(base, base + 2101));
        bit_pattern.clear_range(base + 1000, base + 1001);
        assert!(!bit_pattern.all_set(base, base + 2100));
        assert!(bit_pattern.all_set(base, base + 1000));
        assert!(bit_pattern.all_set(base + 1001, base + 2100));
    }

    #[test]
    fn page_u64_matches_btreemap() {
        let mut page_u64 = PageU64::new();
        let mut bm = BTreeMap::new();
        let base = 0x7400_0000_0000usize >> 16;
        for item in [0usize, 1, 63, 64, 2047, 2048, 4099] {
            page_u64.insert(base + item, (item as u64) * 7 + 1);
            bm.insert(base + item, (item as u64) * 7 + 1);
        }
        page_u64.insert(MAX_PAGE + 5, 999);
        bm.insert(MAX_PAGE + 5, 999);

        assert_eq!(
            page_u64.collect_range(base, base + 5000),
            bm.range(base..base + 5000)
                .map(|(&k, &v)| (k, v))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            page_u64.collect_range(base + 64, base + 2049),
            bm.range(base + 64..base + 2049)
                .map(|(&k, &v)| (k, v))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            page_u64.collect_range(MAX_PAGE, MAX_PAGE + 10),
            bm.range(MAX_PAGE..MAX_PAGE + 10)
                .map(|(&k, &v)| (k, v))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    #[ignore]
    fn benchmark_pagetable_vs_btrees() {
        let base = 0x1000_0000_0000usize >> 16;

        // 1. watch::Guards::missing_runs (150,000 blocks/frame, mostly clean)
        {
            const BLOCKS: usize = 150_000;
            const FRAMES: usize = 200;
            let mut bset = BTreeSet::new();
            let mut pbits = PageBits::new();
            bset.extend(base..base + BLOCKS);
            pbits.insert_range(base, base + BLOCKS);
            // Make 0.2% dirty (300 blocks)
            for index in (0..BLOCKS).step_by(500) {
                bset.remove(&(base + index));
                pbits.remove(base + index);
            }
            let t0 = Instant::now();
            let mut accumulated = 0usize;
            for _ in 0..FRAMES {
                accumulated += ref_missing_runs(&bset, base, base + BLOCKS).len();
            }
            let dt_bt = t0.elapsed();
            black_box(accumulated);

            let t0 = Instant::now();
            let mut acc2 = 0usize;
            for _ in 0..FRAMES {
                acc2 += pbits.missing_runs(base, base + BLOCKS).len();
            }
            let dt_pt = t0.elapsed();
            assert_eq!(accumulated, acc2);
            println!(
                "\n=== 1. Guards::missing_runs (150k blocks x {FRAMES} frames, 99.8% clean) ===\n  BTreeSet : {:7.2} ms ({:.2} us/frame)\n  PageBits : {:7.2} ms ({:.2} us/frame)  [{:.1}x]",
                dt_bt.as_secs_f64() * 1000.0,
                dt_bt.as_secs_f64() * 1e6 / FRAMES as f64,
                dt_pt.as_secs_f64() * 1000.0,
                dt_pt.as_secs_f64() * 1e6 / FRAMES as f64,
                dt_bt.as_secs_f64() / dt_pt.as_secs_f64()
            );
        }

        // 2. titleviews::shown (20,000 queries/frame x 4 threads = 80k queries/iter x 10 iters)
        {
            const VIEWS: usize = 28_000;
            const VIEW_BLOCKS: usize = 16;
            const QUERIES: usize = 200_000;
            let mut b_tree_map: BTreeMap<usize, usize> = BTreeMap::new();
            let apb = AtomicPageBits::new();
            let mut addresses = Vec::with_capacity(VIEWS);
            for index in 0..VIEWS {
                let first = base + index * (VIEW_BLOCKS + 1);
                b_tree_map.insert(first << 16, VIEW_BLOCKS << 16);
                apb.set_range(first, first + VIEW_BLOCKS);
                addresses.push(first << 16);
            }
            let bm_lock = Mutex::new(b_tree_map);

            let t0 = Instant::now();
            std::thread::scope(|s| {
                for thread_id in 0..4usize {
                    let bm_lock = &bm_lock;
                    let addresses = &addresses;
                    s.spawn(move || {
                        let mut hits = 0usize;
                        for index in 0..QUERIES {
                            let address = addresses[(index * 31 + thread_id * 97) % VIEWS];
                            let length = 64 << 10;
                            let finish = address + length;
                            let this_bm_lock = bm_lock.lock().unwrap();
                            let succeeded = this_bm_lock
                                .range(..=address)
                                .next_back()
                                .is_some_and(|(&b, &raw_bytes)| b + raw_bytes >= finish);
                            hits += usize::from(succeeded);
                        }
                        black_box(hits);
                    });
                }
            });
            let dt_bt = t0.elapsed();

            let t0 = Instant::now();
            std::thread::scope(|s| {
                for thread_id in 0..4usize {
                    let apb = &apb;
                    let addresses = &addresses;
                    s.spawn(move || {
                        let mut hits = 0usize;
                        for index in 0..QUERIES {
                            let address = addresses[(index * 31 + thread_id * 97) % VIEWS];
                            let first = address >> 16;
                            let latest = (address + (64 << 10)).div_ceil(64 << 10);
                            hits += usize::from(apb.all_set(first, latest));
                        }
                        black_box(hits);
                    });
                }
            });
            let dt_pt = t0.elapsed();
            println!(
                "\n=== 2. titleviews::shown (4 threads x 200k queries over 28k views) ===\n  Mutex<BTreeMap> : {:7.2} ms ({:.1} ns/query)\n  AtomicPageBits  : {:7.2} ms ({:.1} ns/query)  [{:.1}x]",
                dt_bt.as_secs_f64() * 1000.0,
                dt_bt.as_nanos() as f64 / (4 * QUERIES) as f64,
                dt_pt.as_secs_f64() * 1000.0,
                dt_pt.as_nanos() as f64 / (4 * QUERIES) as f64,
                dt_bt.as_secs_f64() / dt_pt.as_secs_f64()
            );
        }

        // 3. watch::Journal::written (65,536 written pages, 50,000 range scans of 32 pages + inserts)
        {
            const WRITTEN: usize = 65_536;
            const SCANS: usize = 50_000;
            let mut bm = BTreeMap::new();
            let mut page_u64 = PageU64::new();
            for index in (0..WRITTEN).step_by(4) {
                bm.insert(base + index, (index as u64) + 1);
                page_u64.insert(base + index, (index as u64) + 1);
            }

            let t0 = Instant::now();
            let mut running_sum = 0u64;
            for index in 0..SCANS {
                let low = base + ((index * 97) % (WRITTEN - 64));
                for (&p, &w) in bm.range(low..low + 32) {
                    running_sum = running_sum.wrapping_add(p as u64 ^ w);
                }
            }
            let dt_bt = t0.elapsed();

            let t0 = Instant::now();
            let mut sum2 = 0u64;
            for index in 0..SCANS {
                let low = base + ((index * 97) % (WRITTEN - 64));
                page_u64.for_each_in_range(low, low + 32, |p, w| {
                    sum2 = sum2.wrapping_add(p as u64 ^ w);
                });
            }
            let dt_pt = t0.elapsed();
            assert_eq!(running_sum, sum2);
            println!(
                "\n=== 3. Journal::written range scan (50k x 32-page scans over 64k pages) ===\n  BTreeMap : {:7.2} ms ({:.1} ns/scan)\n  PageU64  : {:7.2} ms ({:.1} ns/scan)  [{:.1}x]",
                dt_bt.as_secs_f64() * 1000.0,
                dt_bt.as_nanos() as f64 / SCANS as f64,
                dt_pt.as_secs_f64() * 1000.0,
                dt_pt.as_nanos() as f64 / SCANS as f64,
                dt_bt.as_secs_f64() / dt_pt.as_secs_f64()
            );
        }

        // 4. watch::unguarded (1,000 x 16-block range clears)
        {
            const BLOCKS: usize = 65_536;
            const REMAPS: usize = 5_000;
            let mut bset: BTreeSet<usize> = (base..base + BLOCKS).collect();
            let t0 = Instant::now();
            for index in 0..REMAPS {
                let low = base + ((index * 13) % (BLOCKS - 16));
                let missing: Vec<usize> = bset.range(low..low + 16).copied().collect();
                for item in missing {
                    bset.remove(&item);
                }
                bset.extend(low..low + 16);
            }
            let dt_bt = t0.elapsed();

            let mut pbits = PageBits::new();
            pbits.insert_range(base, base + BLOCKS);
            let t0 = Instant::now();
            for index in 0..REMAPS {
                let low = base + ((index * 13) % (BLOCKS - 16));
                pbits.remove_range(low, low + 16);
                pbits.insert_range(low, low + 16);
            }
            let dt_pt = t0.elapsed();
            println!(
                "\n=== 4. Guards::unguarded + re-insert (5k x 16-block remaps) ===\n  BTreeSet : {:7.2} ms ({:.1} ns/remap)\n  PageBits : {:7.2} ms ({:.1} ns/remap)  [{:.1}x]",
                dt_bt.as_secs_f64() * 1000.0,
                dt_bt.as_nanos() as f64 / REMAPS as f64,
                dt_pt.as_secs_f64() * 1000.0,
                dt_pt.as_nanos() as f64 / REMAPS as f64,
                dt_bt.as_secs_f64() / dt_pt.as_secs_f64()
            );
        }
    }
}
