//! The streaming pager asks while holding its allocator lock. Do not walk
//! thousands of queued reads under the storage scheduler's lock for each
//! block it tries to reuse. Overlaps, duplicates and adjacent requests are
//! distinct; a read remains indexed until its destination has actually landed.
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
pub(super) struct Destinations {
    // Source ABI: a destination has a u32 byte length. Within each size
    // class only starts within one maximum length of the query can meet it.
    ranges: [BTreeMap<(usize, usize), usize>; 32],
    nonempty: u32,
    // Shared with the scheduler for lock-free negative probes. Only the
    // index writes this count, under the lanes lock, including duplicates.
    pub(super) active: Arc<AtomicUsize>,
}

impl Destinations {
    fn key((location, length): (usize, usize)) -> (usize, (usize, usize)) {
        let length = length.max(1);
        (
            length.ilog2() as usize,
            (location, location.saturating_add(length)),
        )
    }

    pub(super) fn add(&mut self, destination: Option<(usize, usize)>) {
        let Some(destination) = destination else {
            return;
        };
        let (class, lookup_key) = Self::key(destination);
        // Publish before inserting. A positive probe waits for the lock.
        self.active.fetch_add(1, Ordering::Release);
        *self.ranges[class].entry(lookup_key).or_default() += 1;
        self.nonempty |= 1 << class;
    }

    pub(super) fn remove(&mut self, destination: Option<(usize, usize)>) {
        let Some(destination) = destination else {
            return;
        };
        let (class, lookup_key) = Self::key(destination);
        let span = &mut self.ranges[class];
        if let Entry::Occupied(mut occupied) = span.entry(lookup_key) {
            *occupied.get_mut() -= 1;
            if *occupied.get() == 0 {
                occupied.remove();
            }
            self.active.fetch_sub(1, Ordering::Release);
        }
        if span.is_empty() {
            self.nonempty &= !(1 << class);
        }
    }

    pub(super) fn meets(&self, location: usize, length: usize) -> bool {
        let finish = location.saturating_add(length.max(1));
        let mut active = self.nonempty;
        while active != 0 {
            let class = active.trailing_zeros() as usize;
            active &= active - 1;
            let maximum_length = (1usize << (class + 1)) - 1;
            let first = location.saturating_sub(maximum_length - 1);
            if self.ranges[class]
                .range((first, 0)..(finish, 0))
                .rev()
                .any(|(&(_, destination), _)| location < destination)
            {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(alive: &[(usize, usize)], location: usize, length: usize) -> bool {
        alive.iter().any(|&(item, this_item)| {
            item < location.saturating_add(length.max(1))
                && location < item.saturating_add(this_item.max(1))
        })
    }

    #[test]
    fn a_block_is_reusable_only_after_its_last_overlapping_read_lands_or_is_cancelled() {
        let mut index = Destinations::default();
        let mut alive = vec![
            (0x18000, 0x24000),
            (0x20000, 0x200),
            (0x20000, 0x200),
            (0x40000, 0),
        ];
        for &item in &alive {
            index.add(Some(item));
        }
        for _ in 0..=alive.len() {
            for location in [
                0x17fff, 0x18000, 0x20000, 0x201ff, 0x20200, 0x3bfff, 0x3c000, 0x40000, 0x40001,
            ] {
                for length in [0, 1, 0x10000] {
                    assert_eq!(
                        index.meets(location, length),
                        scan(&alive, location, length)
                    );
                }
            }
            if !alive.is_empty() {
                index.remove(Some(alive.remove(0)));
            }
        }
        assert_eq!(index.nonempty, 0);
        index.add(Some((usize::MAX - 5, u32::MAX as usize)));
        assert!(index.meets(usize::MAX - 1, 0));
        assert!(!index.meets(0, 1));
    }

    fn replay(total: usize, probes: usize, timing: bool) {
        use std::hint::black_box;
        use std::time::Instant;
        let mut random = 0x1254_ed99u32;
        let mut following = || {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            random as usize
        };
        let mut index = Destinations::default();
        let alive: Vec<_> = (0..total)
            .map(|_| (following() % (192 << 20), 4096 << (following() % 7)))
            .collect();
        for &destination in &alive {
            index.add(Some(destination));
        }
        let queries: Vec<_> = (0..probes)
            .map(|_| ((following() % 8192) << 16, 65536 << (following() % 3)))
            .collect();
        let run = |indexed: bool| {
            let begin = Instant::now();
            let results: Vec<_> = queries
                .iter()
                .map(|&(item, this_item)| {
                    if indexed {
                        black_box(&index).meets(item, this_item)
                    } else {
                        scan(black_box(&alive), item, this_item)
                    }
                })
                .collect();
            (results, begin.elapsed())
        };
        let (baseline, _) = run(false);
        for indexed in if timing {
            &[false, true, true, false][..]
        } else {
            &[true][..]
        } {
            let (result, elapsed) = run(*indexed);
            assert_eq!(baseline, result);
            if timing {
                println!(
                    "requests={total} probes={probes} indexed={indexed} intersect={} ms={:.3}",
                    result.iter().filter(|&&this_result| this_result).count(),
                    elapsed.as_secs_f64() * 1000.0
                );
            }
        }
    }

    #[test]
    fn indexed_pager_queries_match_scanning_a_mixed_storage_batch() {
        replay(500, 2048, false);
    }

    #[test]
    #[ignore = "single-thread CPU timing, no title or GPU"]
    fn compare_chase_sized_stream_batches() {
        for total in [64, 1024, 4095] {
            replay(total, 8192, true);
        }
    }
}
