use crate::texheap;
use std::array;
use std::collections::HashMap;
use std::env;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use std::time::Instant;

pub(crate) type Key = (u32, u32, u32);

const AGAIN_MS: u64 = 60_000;
const PROTECT_MS: u64 = 300_000;
pub(crate) const PROTECTED_SHARE: (usize, usize) = (3, 4);
const MOST_NAMES: usize = 65_536;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&enabled) = ON.get() {
        return enabled;
    }
    let Some(dedicated) = texheap::card_vram() else {
        return false;
    };
    *ON.get_or_init(|| {
        let enabled = wanted(env::var("VELO_KEPT_AGAIN").ok().as_deref(), dedicated);
        if enabled {
            tracing::info!(
                "VELO_KEPT_AGAIN=1: a kept texture asked for again within {} s of its drop is protected while it is used \
                 at least every {} s (at most {} of {} of the kept textures): when it comes up to be dropped it is kept \
                 as if new and the next one goes",
                AGAIN_MS / 1000,
                PROTECT_MS / 1000,
                PROTECTED_SHARE.0,
                PROTECTED_SHARE.1
            );
        } else if texheap::compacting_card(dedicated) {
            tracing::info!("VELO_KEPT_AGAIN=0: SLRU/2Q kept-mip protection disabled (FIFO/LRU)");
        }
        enabled
    })
}

fn wanted(variable: Option<&str>, dedicated: u64) -> bool {
    texheap::compacting_card(dedicated)
        && !variable.is_some_and(|this_variable| this_variable.trim() == "0")
}

pub(crate) fn now_ms() -> u64 {
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[derive(Default)]
pub(crate) struct Guard {
    dropped: HashMap<Key, u64>,
    protected: HashMap<Key, u64>,
    forced: Option<bool>,
}

impl Guard {
    #[cfg(test)]
    pub(crate) fn forced(enabled: bool) -> Self {
        Self {
            forced: Some(enabled),
            ..Self::default()
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.forced.unwrap_or_else(on)
    }

    pub(crate) fn hold_to(&mut self, limit: usize) {
        if self.protected.len() <= limit {
            return;
        }
        let mut by_use: Vec<(u64, Key)> = self
            .protected
            .iter()
            .map(|(&name, &latest)| (latest, name))
            .collect();
        by_use.sort_unstable();
        let over = by_use.len() - limit;
        for (_, name) in by_use.into_iter().take(over) {
            self.protected.remove(&name);
        }
    }

    pub(crate) fn dropped(&mut self, name: Key, current_time: u64) {
        add(DROPS, 1);
        self.protected.remove(&name);
        if self.dropped.len() >= MOST_NAMES {
            prune(&mut self.dropped, |&location| location);
        }
        self.dropped.insert(name, current_time);
    }

    pub(crate) fn asked(&mut self, name: Key, current_time: u64, limit: usize) {
        let Some(location) = self.dropped.remove(&name) else {
            return;
        };
        add(AGAIN, 1);
        if current_time.saturating_sub(location) > AGAIN_MS {
            return;
        }
        add(AGAIN_SOON, 1);
        if self.protected.len() >= limit {
            self.protected
                .retain(|_, &mut latest| current_time.saturating_sub(latest) <= PROTECT_MS);
        }
        if self.protected.len() < limit.min(MOST_NAMES) {
            self.protected.insert(name, current_time);
        }
    }

    pub(crate) fn found(&mut self, name: Key, current_time: u64) {
        if let Some(latest) = self.protected.get_mut(&name) {
            *latest = current_time;
        }
    }

    pub(crate) fn pass_over(&mut self, name: Key, raw_bytes: u64, current_time: u64) -> bool {
        let Some(&latest) = self.protected.get(&name) else {
            return false;
        };
        if current_time.saturating_sub(latest) > PROTECT_MS {
            self.protected.remove(&name);
            return false;
        }
        add(CHANCES, 1);
        add(CHANCE_BYTES, raw_bytes);
        true
    }

    pub(crate) fn holding(&self) -> usize {
        self.protected.len()
    }
}

pub(crate) fn limit(retained: usize) -> usize {
    retained * PROTECTED_SHARE.0 / PROTECTED_SHARE.1
}

fn prune<V>(hash_map: &mut HashMap<Key, V>, location: impl Fn(&V) -> u64) {
    let mut times: Vec<u64> = hash_map.values().map(&location).collect();
    let mid = times.len() / 2;
    let (_, &mut cut, _) = times.select_nth_unstable(mid);
    let earlier = hash_map.len();
    hash_map.retain(|_, v| location(v) >= cut);
    if hash_map.len() == earlier {
        hash_map.clear();
    }
}

const DROPS: usize = 0;
const AGAIN: usize = 1;
const AGAIN_SOON: usize = 2;
const CHANCES: usize = 3;
const CHANCE_BYTES: usize = 4;
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
pub(crate) static HOLDING: AtomicU64 = AtomicU64::new(0);

fn add(location: usize, number: u64) {
    COUNTS[location].fetch_add(number, Relaxed);
}

pub(crate) fn second() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    static WAS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    if !on() {
        return;
    }
    {
        let mut latest = LAST.lock().unwrap_or_else(|error| error.into_inner());
        let or_insert_with = latest.get_or_insert_with(Instant::now);
        if or_insert_with.elapsed() < Duration::from_secs(30) {
            return;
        }
        *or_insert_with = Instant::now();
    }
    let c: [u64; 5] = array::from_fn(|i| COUNTS[i].load(Relaxed));
    let d: [u64; 5] = array::from_fn(|i| c[i] - WAS[i].swap(c[i], Relaxed));
    if c[DROPS] == 0 {
        return;
    }
    tracing::info!("{}", line(&c, &d, HOLDING.load(Relaxed)));
}

fn per_1000(number: u64, of: u64) -> f64 {
    number as f64 * 1000.0 / of.max(1) as f64
}

fn line(c: &[u64; 5], d: &[u64; 5], holding: u64) -> String {
    format!(
        "kept textures asked again (VELO_KEPT_AGAIN=1): the last 30 s: drops {}, asked again {} ({:.1} per 1000 drops; \
         within {} s {}), drops passed over (protected) {} ({} MB kept); the run: drops {}, asked again {} ({:.1} per \
         1000), passed over {} ({} MB); textures protected now {holding}",
        d[DROPS],
        d[AGAIN],
        per_1000(d[AGAIN], d[DROPS]),
        AGAIN_MS / 1000,
        d[AGAIN_SOON],
        d[CHANCES],
        d[CHANCE_BYTES] >> 20,
        c[DROPS],
        c[AGAIN],
        per_1000(c[AGAIN], c[DROPS]),
        c[CHANCES],
        c[CHANCE_BYTES] >> 20,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Key = (1, 2, 0);
    const B: Key = (3, 4, 1);

    #[test]
    fn a_texture_asked_again_soon_is_protected_while_used() {
        let mut lock_guard = Guard::default();
        lock_guard.dropped(A, 1_000);
        lock_guard.asked(A, 5_000, 10);
        assert_eq!(lock_guard.holding(), 1);
        assert!(lock_guard.pass_over(A, 1 << 20, 6_000));
        assert!(
            lock_guard.pass_over(A, 1 << 20, 7_000),
            "protected, not a one-time chance"
        );
        lock_guard.found(A, 100_000);
        assert!(lock_guard.pass_over(A, 0, 100_000 + PROTECT_MS));
        assert!(!lock_guard.pass_over(A, 0, 100_001 + PROTECT_MS));
        assert_eq!(lock_guard.holding(), 0);
    }

    #[test]
    fn a_late_re_ask_or_one_never_dropped_earns_nothing() {
        let mut lock_guard = Guard::default();
        lock_guard.dropped(A, 0);
        lock_guard.asked(A, AGAIN_MS + 1, 10);
        assert!(!lock_guard.pass_over(A, 0, AGAIN_MS + 2));
        lock_guard.asked(B, 10, 10);
        assert!(!lock_guard.pass_over(B, 0, 11));
    }

    #[test]
    fn the_protected_names_are_bounded_and_a_drop_ends_protection() {
        let mut lock_guard = Guard::default();
        for index in 0..5u32 {
            lock_guard.dropped((index, 0, 0), 0);
            lock_guard.asked((index, 0, 0), 10, 3);
        }
        assert_eq!(lock_guard.holding(), 3);
        assert!(
            !lock_guard.pass_over((4, 0, 0), 0, 20),
            "past the limit: not protected"
        );
        lock_guard.dropped((0, 0, 0), 30);
        assert_eq!(lock_guard.holding(), 2);
        assert_eq!(limit(4), 3);
        assert_eq!(limit(1), 0);
    }

    #[test]
    fn a_cycle_larger_than_the_cache_keeps_its_protected_part() {
        fn run(protect: bool) -> (u64, u64) {
            let mut lock_guard = Guard::default();
            let mut retained: std::collections::VecDeque<Key> = std::collections::VecDeque::new();
            let (mut misses, mut asks) = (0u64, 0u64);
            let mut current_time = 0;
            for _round in 0..50 {
                for index in 0..6u32 {
                    current_time += 100;
                    let k = (index, 0, 0);
                    asks += 1;
                    if let Some(p) = retained
                        .iter()
                        .position(|&this_retained| this_retained == k)
                    {
                        retained.remove(p);
                        lock_guard.found(k, current_time);
                    } else {
                        misses += 1;
                        lock_guard.asked(k, current_time, limit(4));
                    }
                    retained.push_back(k);
                    let mut passes = 0;
                    while retained.len() > 4 {
                        let oldest = retained.pop_front().unwrap();
                        if protect
                            && passes < retained.len() + 1
                            && lock_guard.pass_over(oldest, 0, current_time)
                        {
                            retained.push_back(oldest);
                            passes += 1;
                            continue;
                        }
                        lock_guard.dropped(oldest, current_time);
                    }
                }
            }
            (misses, asks)
        }
        let (lru, asks) = run(false);
        let (guarded, _) = run(true);
        assert_eq!(
            lru, asks,
            "oldest first misses every ask of a cycle past the cache"
        );
        assert!(
            guarded * 10 < lru * 6,
            "protection keeps part of the cycle: {guarded} of {asks} missed"
        );
    }

    #[test]
    fn only_a_card_under_ten_gib_protects_and_zero_turns_it_off() {
        assert!(!wanted(None, 32 << 30));
        assert!(!wanted(None, 10 << 30));
        assert!(!wanted(Some("1"), 24 << 30));
        assert!(!wanted(None, 0));
        assert!(wanted(None, (10 << 30) - 1));
        assert!(wanted(Some("1"), 6 << 30));
        assert!(!wanted(Some("0"), 6 << 30));
        assert!(!wanted(Some(" 0 "), 8 << 30));
    }

    #[test]
    fn protections_past_the_share_of_a_shrunk_store_go_least_recently_used_first() {
        let mut forced_result = Guard::forced(true);
        for index in 0..6u32 {
            forced_result.dropped((index, 0, 0), 0);
            forced_result.asked((index, 0, 0), 10 + u64::from(index), limit(8));
        }
        assert_eq!(forced_result.holding(), 6);
        forced_result.found((0, 0, 0), 100);
        forced_result.hold_to(limit(4));
        assert_eq!(forced_result.holding(), 3);
        assert!(
            forced_result.pass_over((0, 0, 0), 0, 101),
            "the one found last stays"
        );
        assert!(forced_result.pass_over((5, 0, 0), 0, 101));
        assert!(forced_result.pass_over((4, 0, 0), 0, 101));
        assert!(!forced_result.pass_over((1, 0, 0), 0, 101));
        forced_result.hold_to(limit(1));
        assert_eq!(forced_result.holding(), 0);
        assert!(Guard::forced(true).active());
        assert!(!Guard::forced(false).active());
    }

    #[test]
    fn the_table_is_pruned_to_its_newer_half() {
        let mut hash_map: HashMap<Key, u64> = (0..10u32)
            .map(|index| ((index, 0, 0), u64::from(index)))
            .collect();
        prune(&mut hash_map, |&location| location);
        assert_eq!(hash_map.len(), 5);
        assert!(hash_map.values().all(|&location| location > 4));
    }

    #[test]
    fn the_line_gives_the_rate_per_1000_drops() {
        let c = [1000, 300, 250, 40, 80 << 20];
        let line_result = line(&c, &c, 12);
        assert!(
            line_result
                .contains("drops 1000, asked again 300 (300.0 per 1000 drops; within 60 s 250)"),
            "{line_result}"
        );
        assert!(
            line_result.contains("drops passed over (protected) 40 (80 MB kept)"),
            "{line_result}"
        );
        assert!(
            line_result.ends_with("textures protected now 12"),
            "{line_result}"
        );
    }
}
