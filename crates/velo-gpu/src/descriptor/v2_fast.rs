#![deny(unsafe_code)]

use std::env;
use std::sync::{
    Mutex, OnceLock,
    atomic::{
        AtomicU8, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
        fence,
    },
};

static ENV_STATE: AtomicU8 = AtomicU8::new(0);

#[inline(always)]
pub(crate) fn env_enabled() -> bool {
    match ENV_STATE.load(Relaxed) {
        1 => false,
        2 => true,
        _ => init_env_enabled(),
    }
}

#[cold]
#[inline(never)]
fn init_env_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    let enabled = *ENABLED.get_or_init(|| {
        let enabled = !env::var("VELO_V2_DESC_FAST").is_ok_and(|value| {
            let value = value.trim();
            ["0", "false", "off", "no"]
                .iter()
                .any(|off| value.eq_ignore_ascii_case(off))
        });
        tracing::info!(
            enabled,
            "descriptors: v2 fast descriptor copy path (VELO_V2_DESC_FAST)"
        );
        enabled
    });
    ENV_STATE.store(if enabled { 2 } else { 1 }, Relaxed);
    enabled
}

#[inline(always)]
pub(crate) fn enabled() -> bool {
    #[cfg(test)]
    match TEST_DESC_FAST_OVERRIDE.load(Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    env_enabled()
}

#[cfg(test)]
pub(crate) static TEST_DESC_FAST_OVERRIDE: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
pub(crate) struct DescFastOverride {
    previous: u8,
    _guard: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl DescFastOverride {
    pub(crate) fn new(enabled: bool) -> Self {
        Self::set(if enabled { 2 } else { 1 })
    }

    pub(crate) fn use_env() -> Self {
        Self::set(0)
    }

    fn set(chosen_mode: u8) -> Self {
        static LOCK: Mutex<()> = Mutex::new(());
        let lock_guard = LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let previous = TEST_DESC_FAST_OVERRIDE.swap(chosen_mode, Relaxed);
        Self {
            previous,
            _guard: lock_guard,
        }
    }
}

#[cfg(test)]
impl Drop for DescFastOverride {
    fn drop(&mut self) {
        TEST_DESC_FAST_OVERRIDE.store(self.previous, Relaxed);
    }
}

#[repr(align(64))]
struct CachePaddedCursor(AtomicU32);

/// Each claimed bit belongs to its allocator until that owner gives it back.
/// Bits acquired during a multiword claim stay private until the claim succeeds.
pub(crate) struct AtomicSlotPool {
    total: u32,
    bits: Box<[AtomicU64]>,
    kept_mask: Box<[AtomicU64]>,
    cursor: CachePaddedCursor,
    free: AtomicU32,
}

fn low_bits(length: u32) -> u64 {
    if length == 64 {
        u64::MAX
    } else {
        (1 << length) - 1
    }
}

/// The mask of a nonempty interval within word `w`.
fn word_mask(w: usize, begin: u32, finish: u32) -> u64 {
    let base = w as u32 * 64;
    let first = begin.saturating_sub(base);
    let latest = (finish - base).min(64);
    low_bits(latest) & !low_bits(first)
}

impl AtomicSlotPool {
    pub(crate) fn new(total: u32) -> Self {
        let data_words = total.div_ceil(64) as usize;
        let padding = if total.is_multiple_of(64) {
            0
        } else {
            !low_bits(total % 64)
        };
        Self {
            total,
            bits: (0..data_words)
                .map(|index| AtomicU64::new(if index + 1 == data_words { padding } else { 0 }))
                .collect(),
            kept_mask: (0..data_words).map(|_| AtomicU64::new(0)).collect(),
            cursor: CachePaddedCursor(AtomicU32::new(0)),
            free: AtomicU32::new(total),
        }
    }

    /// Includes in-flight allocations and releases until their accounting is
    /// complete. Callers use the bitmap itself to decide slot ownership.
    #[cfg(any(test, feature = "diagnostics"))]
    pub(crate) fn free(&self) -> u32 {
        let free = self.free.load(Relaxed);
        // A taker can debit a slot before its releaser credits it.
        if free <= self.total { free } else { 0 }
    }

    pub(crate) fn alloc(&self, number: u32) -> Option<u32> {
        if number == 0 || number > self.total {
            return None;
        }
        let data_words = self.bits.len();
        let cursor = self.cursor.0.load(Relaxed) as usize % data_words;
        for displacement in 0..data_words {
            let w = (cursor + displacement) % data_words;
            let data_word = &self.bits[w];
            let mut bit_pattern = data_word.load(Relaxed);
            match number {
                1 => {
                    while bit_pattern != u64::MAX {
                        let bit = (!bit_pattern).trailing_zeros();
                        let bit_mask = 1 << bit;
                        let previous = data_word.fetch_or(bit_mask, Acquire);
                        bit_pattern = previous | bit_mask;
                        if previous & bit_mask == 0 {
                            self.claimed(number, w, bit_pattern == u64::MAX);
                            return Some(w as u32 * 64 + bit);
                        }
                    }
                }
                64 => {
                    if bit_pattern == 0
                        && data_word
                            .compare_exchange(0, u64::MAX, Acquire, Relaxed)
                            .is_ok()
                    {
                        self.claimed(number, w, true);
                        return Some(w as u32 * 64);
                    }
                }
                _ if number < 64 => {
                    while let Some(bit) = zero_run(bit_pattern, number) {
                        let claimed = bit_pattern | (low_bits(number) << bit);
                        match data_word.compare_exchange_weak(
                            bit_pattern,
                            claimed,
                            Acquire,
                            Relaxed,
                        ) {
                            Ok(_) => {
                                self.claimed(number, w, claimed == u64::MAX);
                                return Some(w as u32 * 64 + bit);
                            }
                            Err(current) => bit_pattern = current,
                        }
                    }
                }
                _ => break,
            }
        }
        if number == 1 {
            return None;
        }

        // Search from the physical start so a run through the cursor is seen.
        let mut origin = 0;
        while let Some(begin) = self.find_run(origin, number) {
            let finish = begin + number;
            let first = (begin / 64) as usize;
            let latest = ((finish - 1) / 64) as usize;
            let mut w = first;
            while w <= latest {
                let bit_mask = word_mask(w, begin, finish);
                let previous = self.bits[w].load(Relaxed);
                if previous & bit_mask != 0
                    || self.bits[w]
                        .compare_exchange(previous, previous | bit_mask, Acquire, Relaxed)
                        .is_err()
                {
                    break;
                }
                w += 1;
            }
            if w > latest {
                self.claimed(number, latest, self.bits[latest].load(Relaxed) == u64::MAX);
                return Some(begin);
            }
            for claimed in first..w {
                self.bits[claimed].fetch_and(!word_mask(claimed, begin, finish), Release);
            }
            origin = begin + 1;
        }
        None
    }

    fn claimed(&self, number: u32, data_word: usize, full: bool) {
        self.free.fetch_sub(number, Relaxed);
        if full {
            self.cursor
                .0
                .store(((data_word + 1) % self.bits.len()) as u32, Relaxed);
        }
    }

    fn find_run(&self, mut location: u32, number: u32) -> Option<u32> {
        let mut length = 0;
        while location < self.total {
            let displacement = location % 64;
            let bit_pattern = self.bits[(location / 64) as usize].load(Relaxed) >> displacement;
            if bit_pattern & 1 != 0 {
                location += bit_pattern.trailing_ones().min(self.total - location);
                length = 0;
            } else {
                let clear = bit_pattern.trailing_zeros().min(64 - displacement);
                let begin = location - length;
                length += clear;
                if length >= number {
                    return Some(begin);
                }
                location += clear;
            }
        }
        None
    }

    pub(crate) fn mark_kept(&self, relative_slot: u32) {
        if relative_slot < self.total {
            self.kept_mask[(relative_slot / 64) as usize]
                .fetch_or(1 << (relative_slot % 64), Release);
        }
    }

    pub(crate) fn clear_kept(&self, relative_slot: u32) {
        if relative_slot < self.total {
            self.kept_mask[(relative_slot / 64) as usize]
                .fetch_and(!(1 << (relative_slot % 64)), Release);
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_kept(&self, relative_slot: u32) -> bool {
        relative_slot < self.total
            && self.kept_mask[(relative_slot / 64) as usize].load(Acquire)
                & (1 << (relative_slot % 64))
                != 0
    }

    /// Gives back slots from an owned allocation. The callback runs before
    /// the slot can be claimed again, so it can take the old resource safely.
    pub(crate) fn release_with(
        &self,
        location: u32,
        number: u32,
        mut on_taken_kept: impl FnMut(u32),
    ) -> u32 {
        let finish = location.saturating_add(number).min(self.total);
        if location >= finish {
            return 0;
        }
        let first = (location / 64) as usize;
        let mut freed = 0;
        for index in first..=((finish - 1) / 64) as usize {
            let claimed = self.bits[index].load(Acquire) & word_mask(index, location, finish);
            if claimed == 0 {
                continue;
            }
            let retained = self.kept_mask[index].load(Acquire) & claimed;
            let mut waiting = retained;
            while waiting != 0 {
                let bit = waiting.trailing_zeros();
                on_taken_kept(index as u32 * 64 + bit);
                waiting &= waiting - 1;
            }
            if retained != 0 {
                self.kept_mask[index].fetch_and(!retained, Release);
            }
            let previous = self.bits[index].fetch_and(!claimed, Release);
            freed += (previous & claimed).count_ones();
        }
        if freed != 0 && self.free.fetch_add(freed, Relaxed) == 0 {
            self.cursor.0.store(first as u32, Relaxed);
        }
        freed
    }
}

fn zero_run(mut bit_pattern: u64, number: u32) -> Option<u32> {
    let mut displacement = 0;
    while displacement <= 64 - number {
        let clear = bit_pattern.trailing_zeros().min(64 - displacement);
        if clear >= number {
            return Some(displacement);
        }
        bit_pattern >>= clear;
        let claimed = bit_pattern.trailing_ones();
        displacement += clear + claimed;
        if claimed == 64 {
            break;
        }
        bit_pattern >>= claimed;
    }
    None
}

const CHANGE_RING_CAP: usize = 4096;

#[derive(Default)]
struct ChangeSlot {
    seq_before: AtomicU64,
    start: AtomicU64,
    end: AtomicU64,
    seq_after: AtomicU64,
}

pub(crate) struct AtomicChangeRing {
    slots: Box<[ChangeSlot]>,
    mask: usize,
    write_lock: Mutex<()>,
    head_seq: AtomicU64,
}

impl AtomicChangeRing {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new() -> Self {
        Self::with_capacity(CHANGE_RING_CAP)
    }

    pub(crate) fn with_capacity(minimum_cap: usize) -> Self {
        let limit = minimum_cap.max(CHANGE_RING_CAP).next_power_of_two();
        Self {
            slots: (0..limit).map(|_| ChangeSlot::default()).collect(),
            mask: limit - 1,
            write_lock: Mutex::new(()),
            head_seq: AtomicU64::new(0),
        }
    }

    pub(crate) fn push(&self, begin: u64, finish: u64) -> u64 {
        self.publish(begin, finish, None)
    }

    /// Publishes the legacy sequence under the same writer lock as the head.
    pub(crate) fn push_with_seq(&self, begin: u64, finish: u64, published: &AtomicU64) {
        self.publish(begin, finish, Some(published));
    }

    fn publish(&self, begin: u64, finish: u64, published: Option<&AtomicU64>) -> u64 {
        let _writer = self
            .write_lock
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let sequence = self.head_seq.load(Relaxed) + 1;
        let slot = &self.slots[sequence as usize & self.mask];
        slot.seq_before.store(sequence, Relaxed);
        fence(Release);
        slot.start.store(begin, Relaxed);
        slot.end.store(finish, Relaxed);
        slot.seq_after.store(sequence, Release);
        self.head_seq.store(sequence, SeqCst);
        if let Some(published) = published {
            published.store(sequence, SeqCst);
        }
        sequence
    }

    pub(crate) fn seq(&self) -> u64 {
        self.head_seq.load(SeqCst)
    }

    fn read(&self, sequence: u64) -> Option<(u64, u64)> {
        let slot = &self.slots[sequence as usize & self.mask];
        if slot.seq_after.load(Acquire) != sequence {
            return None;
        }
        let begin = slot.start.load(Relaxed);
        let finish = slot.end.load(Relaxed);
        // If either payload load saw a newer write, these fences synchronize
        // through that atomic and make the newer seq_before visible here.
        fence(Acquire);
        (slot.seq_before.load(Relaxed) == sequence).then_some((begin, finish))
    }

    pub(crate) fn met_since(&self, timestamp: u64, span: (u64, u64)) -> bool {
        let head = self.head_seq.load(Acquire);
        if head <= timestamp {
            return false;
        }
        let limit = self.slots.len() as u64;
        head - timestamp >= limit
            || (timestamp + 1..=head).rev().any(|sequence| {
                self.read(sequence)
                    .is_none_or(|(begin, finish)| begin < span.1 && span.0 < finish)
            })
    }

    pub(crate) fn changes_in(&self, later: u64, upto: u64) -> Option<Vec<(u64, u64)>> {
        if upto <= later {
            return Some(Vec::new());
        }
        let limit = self.slots.len() as u64;
        if upto - later >= limit || upto > self.head_seq.load(Acquire) {
            return None;
        }
        (later + 1..=upto)
            .rev()
            .map(|sequence| self.read(sequence))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Barrier,
        atomic::{AtomicBool, Ordering::AcqRel},
    };

    #[test]
    fn atomic_slot_pool_8thread_no_duplicates_and_exact_reclaim() {
        let total = 2048 + 13;
        let pool = AtomicSlotPool::new(total);
        let alive: Vec<_> = (0..total).map(|_| AtomicBool::new(false)).collect();
        let barrier = Barrier::new(8);
        std::thread::scope(|scope| {
            for worker_thread in 0..8 {
                let (pool, alive, barrier) = (&pool, &alive, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for turn in 0..512 {
                        let n = [1, 16, 64, 128][(turn + worker_thread) % 4];
                        let location = (0..1000)
                            .find_map(|_| {
                                let located = pool.alloc(n);
                                if located.is_none() {
                                    std::thread::yield_now();
                                }
                                located
                            })
                            .expect("room for all eight owners");
                        assert!(location + n <= total);
                        let mark =
                            |slot: u32| (slot as usize + worker_thread + turn).is_multiple_of(3);
                        for slot in location..location + n {
                            assert!(
                                !alive[slot as usize].swap(true, AcqRel),
                                "overlap at {slot}"
                            );
                            assert!(!pool.is_kept(slot));
                            if mark(slot) {
                                pool.mark_kept(slot);
                            }
                        }

                        let mut following = (location..location + n).filter(|&slot| mark(slot));
                        for slot in location..location + n {
                            assert!(alive[slot as usize].swap(false, AcqRel));
                        }
                        let freed = pool.release_with(location, n, |slot| {
                            assert_eq!(following.next(), Some(slot));
                            assert!(pool.is_kept(slot));
                            assert_ne!(
                                pool.bits[(slot / 64) as usize].load(Acquire) & (1 << (slot % 64)),
                                0
                            );
                        });
                        assert_eq!(freed, n);
                        assert_eq!(following.next(), None);
                    }
                });
            }
        });
        assert!(alive.iter().all(|slot| !slot.load(Relaxed)));
        assert_eq!(pool.free(), total);
        assert_eq!(pool.alloc(total), Some(0));
        assert_eq!(pool.alloc(1), None);
        assert_eq!(
            pool.release_with(0, u32::MAX, |_| panic!("stale kept bit")),
            total
        );
        assert_eq!(pool.release_with(0, total, |_| panic!("already free")), 0);
        assert_eq!(pool.free(), total);

        let short = AtomicSlotPool::new(70);
        assert_eq!(short.alloc(1), Some(0));
        assert_eq!(
            short.alloc(64),
            Some(1),
            "64 slots across the word boundary"
        );
        assert_eq!(short.alloc(16), None, "the last word is padded");
        short.mark_kept(2);
        short.clear_kept(2);
        assert_eq!(
            short.release_with(1, 64, |_| panic!("cleared kept bit")),
            64
        );
    }

    #[test]
    fn atomic_change_ring_8thread_no_missed_overlap_and_wrap_conservative() {
        let ring = AtomicChangeRing::new();
        let timestamp = ring.seq();
        assert!(!ring.met_since(timestamp, (0, 8)));
        assert_eq!(ring.push(0, 8), timestamp + 1);
        assert_eq!(ring.push(16, 24), timestamp + 2);
        assert!(!ring.met_since(timestamp, (8, 16)));
        assert_eq!(
            ring.changes_in(timestamp, timestamp + 2),
            Some(vec![(16, 24), (0, 8)])
        );

        let barrier = Barrier::new(10);
        std::thread::scope(|scope| {
            for writer in 0..2 {
                let (ring, barrier) = (&ring, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for index in 0..CHANGE_RING_CAP as u64 {
                        let begin = (index * 2 + writer + 2) * 16;
                        ring.push(begin, begin + 8);
                    }
                });
            }
            for _ in 0..8 {
                let (ring, barrier) = (&ring, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..2048 {
                        assert!(ring.met_since(timestamp, (1, 2)));
                        let head = ring.seq();
                        if let Some(changes) = ring.changes_in(head - 1, head) {
                            let [(begin, finish)] = changes[..] else {
                                panic!("one change per sequence")
                            };
                            assert_eq!(begin % 16, 0);
                            assert_eq!(finish, begin + 8);
                            assert!(ring.met_since(head - 1, (begin, finish)));
                        }
                    }
                });
            }
        });
        assert!(ring.met_since(timestamp, (u64::MAX - 1, u64::MAX)));
        assert_eq!(ring.changes_in(timestamp, ring.seq()), None);
        assert_eq!(ring.changes_in(timestamp, timestamp + 1), None);
    }

    #[test]
    fn atomic_change_ring_with_capacity_retains_streaming_bursts() {
        let ring = AtomicChangeRing::with_capacity(1 << 14);
        let earlier = ring.seq();
        for index in 0..8192u64 {
            let begin = (index + 1) * 64;
            ring.push(begin, begin + 32);
        }
        let later = ring.seq();
        let changes = ring
            .changes_in(earlier, later)
            .expect("burst within configured capacity must not overflow");
        assert_eq!(changes.len(), 8192);
        assert!(!ring.met_since(earlier, (0, 64)));
        assert!(ring.met_since(earlier, (64 * 4000, 64 * 4000 + 4)));
    }
}
