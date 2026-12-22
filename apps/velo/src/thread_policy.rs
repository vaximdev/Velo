//! Opt-in SMT policy setup and SysDependency render-half spin budget.

use std::env;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};
use velo_core::phase;
use velo_core::thread_policy;

const SYSDEP_SPIN_ITERS: u32 = 16;
const UPDATE_SPIN_ITERS: u32 = 128;
const MAX_EXACT_SLOTS: usize = 64;
const SLOT_POOL: usize = 0x08;
const POOL_QUEUES: usize = 0x08;
const POOL_TOP_PRIORITY: usize = 0x18;
const POOL_LINKED: usize = 0x30;
const QUEUE_STRIDE: usize = 0x6008;
const QUEUE_DEQUEUE: usize = 0x04;
const QUEUE_SEQS: usize = 0x08;
const QUEUE_MASK: u32 = 0x7FF;

fn parse_render_park(contents: Option<&str>) -> bool {
    contents.is_some_and(|value| {
        let value = value.trim();
        value == "1" || value.eq_ignore_ascii_case("on")
    })
}

fn parse_default_on(contents: Option<&str>) -> bool {
    !contents.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueueWake {
    Off,
    One,
    Cap2,
    Exact,
}

fn parse_queue_wake(contents: Option<&str>) -> QueueWake {
    match contents
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "1" | "true" | "on" | "yes" => QueueWake::One,
        "cap2" => QueueWake::Cap2,
        "exact" => QueueWake::Exact,
        _ => QueueWake::Off,
    }
}

fn render_park_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| parse_render_park(env::var("VELO_SYSDEP_RENDER_PARK").ok().as_deref()))
}

fn phase_aware_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| parse_default_on(env::var("VELO_PHASE_AWARE_SPIN").ok().as_deref()))
}

pub(crate) fn exact_wake_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| parse_default_on(env::var("VELO_SYSDEP_EXACT_WAKE").ok().as_deref()))
}

pub(crate) fn linked_recheck_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED
        .get_or_init(|| parse_default_on(env::var("VELO_SYSDEP_LINKED_RECHECK").ok().as_deref()))
}

pub(crate) fn queue_wake() -> QueueWake {
    static MODE: OnceLock<QueueWake> = OnceLock::new();
    *MODE.get_or_init(|| parse_queue_wake(env::var("VELO_SYSDEP_QUEUE_WAKE").ok().as_deref()))
}

unsafe fn queue_head_published(queue: usize) -> bool {
    let dequeue =
        unsafe { &*((queue + QUEUE_DEQUEUE) as *const AtomicU32) }.load(Ordering::Acquire);
    let sequence = unsafe {
        &*((queue + QUEUE_SEQS + 4 * (dequeue & QUEUE_MASK) as usize) as *const AtomicU32)
    };
    sequence.load(Ordering::Acquire) == dequeue.wrapping_add(1)
}

pub(crate) unsafe fn pool_has_published_job(pool: usize) -> bool {
    if pool == 0 {
        return false;
    }
    let top = unsafe { ((pool + POOL_TOP_PRIORITY) as *const i32).read_volatile() };
    let queues = unsafe { ((pool + POOL_QUEUES) as *const usize).read_volatile() };
    if top < 0 || queues == 0 {
        return false;
    }
    (0..=top as usize)
        .rev()
        .any(|priority| unsafe { queue_head_published(queues + priority * QUEUE_STRIDE) })
}

/// A reserved tail says nothing about how much work a consumer can take.
/// Count only a contiguous published prefix of each stable ring.
pub(crate) unsafe fn published_prefix(pool: usize, limit: usize) -> usize {
    if pool == 0 || limit == 0 {
        return 0;
    }
    let top = unsafe { ((pool + POOL_TOP_PRIORITY) as *const i32).read_volatile() };
    let queues = unsafe { ((pool + POOL_QUEUES) as *const usize).read_volatile() };
    if top < 0 || queues == 0 {
        return 0;
    }
    let mut total = 0;
    for level in (0..=top as usize).rev() {
        let q = queues + level * QUEUE_STRIDE;
        let d = unsafe { &*((q + QUEUE_DEQUEUE) as *const AtomicU32) };
        total += stable_prefix(d, limit - total, |position| {
            let displacement = QUEUE_SEQS + 4 * (position & QUEUE_MASK) as usize;
            unsafe { &*((q + displacement) as *const AtomicU32) }.load(Ordering::Acquire)
        });
        if total == limit {
            break;
        }
    }
    total
}

#[inline]
fn stable_prefix(atomic_u32: &AtomicU32, limit: usize, sequence: impl Fn(u32) -> u32) -> usize {
    let begin = atomic_u32.load(Ordering::Acquire);
    let mut k = 0;
    while k < limit {
        let position = begin.wrapping_add(k as u32);
        if sequence(position) != position.wrapping_add(1) {
            break;
        }
        k += 1;
    }
    if atomic_u32.load(Ordering::Acquire) == begin {
        k
    } else {
        0
    }
}

pub(crate) unsafe fn linked_job_waiting(slot: usize) -> bool {
    fence(Ordering::SeqCst);
    let pool = unsafe { ((slot + SLOT_POOL) as *const usize).read_volatile() };
    if pool == 0 {
        return false;
    }
    let linked = unsafe { &*((pool + POOL_LINKED) as *const AtomicUsize) }.load(Ordering::Acquire);
    unsafe { pool_has_published_job(linked) }
}

pub(crate) fn note_linked_recheck_hit() -> u64 {
    static HITS: AtomicU64 = AtomicU64::new(0);
    let hits = HITS.fetch_add(1, Ordering::Relaxed) + 1;
    if hits.is_power_of_two() {
        tracing::info!(
            hits,
            "SysDependency linked-pool recheck kept a worker awake for a queued linked-pool job"
        );
    }
    hits
}

fn spin_iters(phase_aware: bool, render_park: bool, in_run_phases: bool) -> u32 {
    match (phase_aware, in_run_phases) {
        (true, true) => 0,
        (true, false) => UPDATE_SPIN_ITERS,
        (false, true) if render_park => 0,
        _ => SYSDEP_SPIN_ITERS,
    }
}

#[inline]
pub(crate) fn sysdep_spin_iters() -> u32 {
    let phase_aware = phase_aware_enabled();
    let render_park = render_park_enabled();
    spin_iters(
        phase_aware,
        render_park,
        (phase_aware || render_park) && phase::in_run_phases(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WakeStats {
    pub(crate) woken: u32,
    pub(crate) awake: usize,
    pub(crate) sleepers: usize,
    pub(crate) published: usize,
    pub(crate) extra: u32,
    pub(crate) failed: u32,
}

#[cfg(test)]
pub(crate) fn wake_exact<'a>(
    number: usize,
    ask: i32,
    slot: impl Fn(usize) -> &'a AtomicU32,
    wake: impl FnMut(usize),
) -> Option<u32> {
    wake_exact_with_stats(
        number,
        ask,
        QueueWake::Off,
        false,
        slot,
        wake,
        |_| unreachable!(),
    )
    .map(|statistics| statistics.woken)
}

pub(crate) fn wake_exact_with_stats<'a>(
    number: usize,
    ask: i32,
    policy: QueueWake,
    traced: bool,
    slot: impl Fn(usize) -> &'a AtomicU32,
    mut wake: impl FnMut(usize),
    snapshot: impl FnOnce(usize) -> usize,
) -> Option<WakeStats> {
    if number > MAX_EXACT_SLOTS {
        return None;
    }
    fence(Ordering::SeqCst);
    let mut need = i64::from(ask).min(number as i64);
    let mut asleep = [0u8; MAX_EXACT_SLOTS];
    let mut sleepers = 0;
    for index in 0..number {
        if slot(index).load(Ordering::SeqCst) != 0 {
            need -= 1;
        } else {
            asleep[sleepers] = index as u8;
            sleepers += 1;
        }
    }
    // A notified worker can consume the last job before the producer logs it.
    let covered = need <= 0;
    let limit = match policy {
        QueueWake::Cap2 if covered => sleepers.min(2),
        QueueWake::Exact if covered => sleepers,
        QueueWake::Off if !traced => 0,
        _ => sleepers.min(1),
    };
    let published = if limit == 0 {
        0
    } else {
        snapshot(limit).min(limit)
    };
    let mut failed = 0;
    let mut claim = |this_number: u8| {
        let i = usize::from(this_number);
        let claimed = slot(i)
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::Relaxed)
            .is_ok();
        if claimed {
            wake(i);
        } else {
            failed += 1;
        }
        claimed
    };
    let mut woken = 0u32;
    for &item in &asleep[..sleepers] {
        if need <= 0 {
            break;
        }
        if claim(item) {
            woken += 1;
        }
        need -= 1;
    }
    let extra = match policy {
        // The one-worker policy skips contested slots until one claim wins.
        QueueWake::One if covered && woken == 0 && published != 0 => {
            u32::from(asleep[..sleepers].iter().any(|&item| claim(item)))
        }
        // Here another producer's claim spends one unit of the budget.
        QueueWake::Cap2 | QueueWake::Exact if covered => asleep[..published]
            .iter()
            .filter(|&&item| claim(item))
            .count() as u32,
        _ => 0,
    };
    Some(WakeStats {
        woken: woken + extra,
        awake: number - sleepers,
        sleepers,
        published,
        extra,
        failed,
    })
}

pub(crate) fn start() {
    thread_policy::init();
    let phase_aware = phase_aware_enabled();
    let render_park = render_park_enabled();
    if phase_aware || render_park {
        phase::enable_run_phases_tracking();
    }
    if phase_aware {
        tracing::info!(
            update = UPDATE_SPIN_ITERS,
            render = 0,
            "VELO_PHASE_AWARE_SPIN=1: SysDependency spin before futex wait depends on run_phases"
        );
    } else if render_park {
        tracing::info!("VELO_SYSDEP_RENDER_PARK requested for SysDependency futex waits");
    }
    tracing::info!(
        enabled = linked_recheck_enabled(),
        "VELO_SYSDEP_LINKED_RECHECK: SysDependency workers recheck the linked pool before sleeping"
    );
    tracing::info!(
        mode = ?queue_wake(),
        "VELO_SYSDEP_QUEUE_WAKE: pool 0 published-work policy"
    );
}

#[cfg(test)]
pub(crate) mod sysdep_fake {
    use std::cell::UnsafeCell;

    const SLOT_POOL: usize = 0x08;
    const SLOT_AWAKE: usize = 0x10;
    const POOL_QUEUES: usize = 0x08;
    const POOL_TOP_PRIORITY: usize = 0x18;
    const POOL_LINKED: usize = 0x30;
    const QUEUE_STRIDE: usize = 0x6008;
    const QUEUE_DEQUEUE: usize = 0x04;
    const QUEUE_SEQS: usize = 0x08;
    const QUEUE_ITEMS: usize = 0x2008;
    pub(crate) const QUEUE_SLOTS: u32 = 2048;

    struct Words(Box<[UnsafeCell<u64>]>);

    impl Words {
        fn new(total: usize) -> Self {
            Self((0..total).map(|_| UnsafeCell::new(0)).collect())
        }

        fn at(&self) -> usize {
            UnsafeCell::raw_get(self.0.as_ptr()) as usize
        }
    }

    fn read_u32(location: usize) -> u32 {
        unsafe { (location as *const u32).read_volatile() }
    }

    fn write_u32(location: usize, value: u32) {
        unsafe { (location as *mut u32).write_volatile(value) }
    }

    fn write_u64(location: usize, value: u64) {
        unsafe { (location as *mut u64).write_volatile(value) }
    }

    fn seq_at(queue: usize, position: u32) -> usize {
        queue + QUEUE_SEQS + 4 * (position % QUEUE_SLOTS) as usize
    }

    fn item_at(queue: usize, position: u32) -> usize {
        queue + QUEUE_ITEMS + 8 * (position % QUEUE_SLOTS) as usize
    }

    pub(crate) struct Pool {
        words: Words,
        queues: Words,
    }

    impl Pool {
        pub(crate) fn new(top: i32) -> Self {
            let total = usize::try_from(top + 1).unwrap_or(0).max(1);
            let pool = Self {
                words: Words::new(8),
                queues: Words::new(total * QUEUE_STRIDE / 8),
            };
            for queue in 0..total {
                for index in 0..QUEUE_SLOTS {
                    write_u32(seq_at(pool.queue(queue), index), index);
                }
            }
            write_u64(pool.at() + POOL_QUEUES, pool.queues.at() as u64);
            pool.set_top(top);
            pool
        }

        pub(crate) fn at(&self) -> usize {
            self.words.at()
        }

        fn queue(&self, priority: usize) -> usize {
            self.queues.at() + priority * QUEUE_STRIDE
        }

        pub(crate) fn set_top(&self, top: i32) {
            write_u32(self.at() + POOL_TOP_PRIORITY, top as u32);
        }

        pub(crate) fn clear_queues(&self) {
            write_u64(self.at() + POOL_QUEUES, 0);
        }

        pub(crate) fn link_to(&self, pool: Option<&Pool>) {
            write_u64(
                self.at() + POOL_LINKED,
                pool.map_or(0, |this_pool| this_pool.at() as u64),
            );
        }

        pub(crate) fn reserve(&self, priority: usize) -> u32 {
            let queue = self.queue(priority);
            let position = read_u32(queue);
            assert_eq!(read_u32(seq_at(queue, position)), position);
            write_u32(queue, position.wrapping_add(1));
            position
        }

        pub(crate) fn publish(&self, priority: usize, position: u32, task: u64) {
            let queue = self.queue(priority);
            write_u64(item_at(queue, position), task);
            write_u32(seq_at(queue, position), position.wrapping_add(1));
        }

        pub(crate) fn push(&self, priority: usize, task: u64) {
            let position = self.reserve(priority);
            self.publish(priority, position, task);
        }

        pub(crate) fn pop(&self, priority: usize) -> Option<u64> {
            let queue = self.queue(priority);
            let position = read_u32(queue + QUEUE_DEQUEUE);
            if read_u32(seq_at(queue, position)) != position.wrapping_add(1) {
                return None;
            }
            write_u32(queue + QUEUE_DEQUEUE, position.wrapping_add(1));
            let task = unsafe { (item_at(queue, position) as *const u64).read_volatile() };
            write_u32(seq_at(queue, position), position.wrapping_add(QUEUE_SLOTS));
            Some(task)
        }
    }

    pub(crate) struct Worker {
        words: Words,
    }

    impl Worker {
        pub(crate) fn of(pool: Option<&Pool>) -> Self {
            let worker_thread = Self {
                words: Words::new(8),
            };
            write_u64(
                worker_thread.at() + SLOT_POOL,
                pool.map_or(0, |this_pool| this_pool.at() as u64),
            );
            worker_thread
        }

        pub(crate) fn at(&self) -> usize {
            self.words.at()
        }

        pub(crate) fn awake(&self) -> u32 {
            read_u32(self.at() + SLOT_AWAKE)
        }

        pub(crate) fn set_awake(&self, value: u32) {
            write_u32(self.at() + SLOT_AWAKE, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    fn linked_pair(top: i32) -> (sysdep_fake::Pool, sysdep_fake::Pool, sysdep_fake::Worker) {
        let local = sysdep_fake::Pool::new(top);
        let linked = sysdep_fake::Pool::new(top);
        local.link_to(Some(&linked));
        let worker_thread = sysdep_fake::Worker::of(Some(&local));
        (local, linked, worker_thread)
    }

    #[test]
    fn linked_recheck_sees_a_published_linked_job_at_every_priority() {
        for priority in 0..=3usize {
            let (_local, linked, worker_thread) = linked_pair(3);
            assert!(!unsafe { linked_job_waiting(worker_thread.at()) });
            linked.push(priority, 0x1000 + priority as u64);
            assert!(
                unsafe { linked_job_waiting(worker_thread.at()) },
                "priority {priority}"
            );
            assert_eq!(linked.pop(priority), Some(0x1000 + priority as u64));
            assert!(
                !unsafe { linked_job_waiting(worker_thread.at()) },
                "priority {priority} after pop"
            );
        }
    }

    #[test]
    fn linked_recheck_ignores_a_reserved_slot_the_guest_pop_cannot_take_yet() {
        let (_local, linked, worker_thread) = linked_pair(2);
        let position = linked.reserve(1);
        assert!(!unsafe { linked_job_waiting(worker_thread.at()) });
        assert_eq!(linked.pop(1), None);
        linked.publish(1, position, 7);
        assert!(unsafe { linked_job_waiting(worker_thread.at()) });
        assert_eq!(linked.pop(1), Some(7));
    }

    #[test]
    fn linked_recheck_looks_only_at_the_linked_pool_while_linked() {
        let (local, linked, worker_thread) = linked_pair(1);
        local.push(0, 1);
        assert!(!unsafe { linked_job_waiting(worker_thread.at()) });
        linked.push(0, 2);
        local.link_to(None);
        assert!(!unsafe { linked_job_waiting(worker_thread.at()) });
        local.link_to(Some(&linked));
        assert!(unsafe { linked_job_waiting(worker_thread.at()) });
        let orphan = sysdep_fake::Worker::of(None);
        assert!(!unsafe { linked_job_waiting(orphan.at()) });
    }

    #[test]
    fn linked_recheck_follows_the_queue_across_its_ring_wrap() {
        let (_local, linked, worker_thread) = linked_pair(0);
        for task in 0..(3 * u64::from(sysdep_fake::QUEUE_SLOTS) + 5) {
            linked.push(0, task);
            assert!(
                unsafe { linked_job_waiting(worker_thread.at()) },
                "job {task}"
            );
            assert_eq!(linked.pop(0), Some(task));
            assert!(
                !unsafe { linked_job_waiting(worker_thread.at()) },
                "job {task} after pop"
            );
        }
    }

    #[test]
    fn linked_recheck_scans_every_queue_up_to_the_pool_top_priority() {
        let (_local, linked, worker_thread) = linked_pair(19);
        linked.push(19, 5);
        assert!(unsafe { linked_job_waiting(worker_thread.at()) });
        assert_eq!(linked.pop(19), Some(5));
        assert!(!unsafe { linked_job_waiting(worker_thread.at()) });
    }

    #[test]
    fn linked_recheck_declines_a_pool_without_queues() {
        let (_local, linked, worker_thread) = linked_pair(1);
        linked.push(1, 9);
        linked.set_top(0);
        assert!(!unsafe { linked_job_waiting(worker_thread.at()) });
        linked.set_top(-1);
        assert!(!unsafe { linked_job_waiting(worker_thread.at()) });
        linked.set_top(1);
        assert!(unsafe { linked_job_waiting(worker_thread.at()) });
        linked.clear_queues();
        assert!(!unsafe { linked_job_waiting(worker_thread.at()) });
        assert!(!unsafe { pool_has_published_job(0) });
    }

    #[test]
    fn render_park_is_opt_in() {
        for value in [None, Some(""), Some("0"), Some("off"), Some("typo")] {
            assert!(!parse_render_park(value), "{value:?}");
        }
        for value in [Some("1"), Some("on"), Some(" ON ")] {
            assert!(parse_render_park(value), "{value:?}");
        }
    }

    #[test]
    fn phase_aware_and_exact_wake_default_on_with_zero_fallback() {
        for value in [None, Some(""), Some("1"), Some("on"), Some("typo")] {
            assert!(parse_default_on(value), "{value:?}");
        }
        for value in [Some("0"), Some(" OFF "), Some("false"), Some("no")] {
            assert!(!parse_default_on(value), "{value:?}");
        }
    }

    #[test]
    fn queue_wake_is_opt_in() {
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("no"),
            Some("typo"),
        ] {
            assert_eq!(parse_queue_wake(value), QueueWake::Off, "{value:?}");
        }
        for value in [Some("1"), Some("true"), Some(" ON "), Some("Yes")] {
            assert_eq!(parse_queue_wake(value), QueueWake::One, "{value:?}");
        }
        assert_eq!(parse_queue_wake(Some("cap2")), QueueWake::Cap2);
        assert_eq!(parse_queue_wake(Some("exact")), QueueWake::Exact);
    }

    #[test]
    fn legacy_spin_budget_changes_only_during_render_with_render_park() {
        for active in [false, true, false] {
            assert_eq!(spin_iters(false, false, active), 16);
            assert_eq!(spin_iters(false, true, active), if active { 0 } else { 16 });
        }
    }

    #[test]
    fn phase_aware_spin_is_long_in_update_and_zero_in_render() {
        for render_park in [false, true] {
            assert_eq!(spin_iters(true, render_park, false), UPDATE_SPIN_ITERS);
            assert_eq!(spin_iters(true, render_park, true), 0);
        }
        assert!((64..=128).contains(&UPDATE_SPIN_ITERS));
    }

    fn slots(awake: &[u32]) -> Vec<AtomicU32> {
        awake
            .iter()
            .map(|&this_awake| AtomicU32::new(this_awake))
            .collect()
    }

    fn woken_by(awake: &[u32], ask: i32) -> (Option<u32>, Vec<usize>, Vec<u32>) {
        let slots_result = slots(awake);
        let mut hit = Vec::new();
        let wake_exact_result = wake_exact(
            slots_result.len(),
            ask,
            |i| &slots_result[i],
            |i| hit.push(i),
        );
        (
            wake_exact_result,
            hit,
            slots_result
                .iter()
                .map(|item| item.load(Ordering::SeqCst))
                .collect(),
        )
    }

    #[test]
    fn exact_wake_claims_only_ask_minus_awake_sleepers() {
        assert_eq!(
            woken_by(&[1, 0, 0, 1, 0], 2),
            (Some(0), vec![], vec![1, 0, 0, 1, 0])
        );
        assert_eq!(
            woken_by(&[1, 0, 0, 1, 0], 4),
            (Some(2), vec![1, 2], vec![1, 1, 1, 1, 0])
        );
        assert_eq!(
            woken_by(&[1, 0, 0, 1, 0], 99),
            (Some(3), vec![1, 2, 4], vec![1; 5])
        );
        assert_eq!(woken_by(&[0, 0, 0], 0), (Some(0), vec![], vec![0, 0, 0]));
        assert_eq!(woken_by(&[0, 0, 0], -3), (Some(0), vec![], vec![0, 0, 0]));
        assert_eq!(woken_by(&[], 5), (Some(0), vec![], vec![]));
    }

    #[test]
    fn snapshot_precedes_claim_and_last_job_consumption() {
        let pool = sysdep_fake::Pool::new(0);
        pool.push(0, 123);
        let data_word = AtomicU32::new(0);
        let sampled = Cell::new(false);
        let statistics = wake_exact_with_stats(
            1,
            1,
            QueueWake::Off,
            true,
            |_| &data_word,
            |_| {
                assert!(sampled.get());
                assert_eq!(pool.pop(0), Some(123));
            },
            |limit| {
                assert_eq!(data_word.load(Ordering::SeqCst), 0);
                assert!(!sampled.replace(true));
                unsafe { published_prefix(pool.at(), limit) }
            },
        )
        .unwrap();
        assert_eq!(statistics.published, 1);
        assert_eq!(unsafe { published_prefix(pool.at(), 8) }, 0);
    }

    #[test]
    fn published_prefix_respects_holes_priorities_and_ring_wrap() {
        let pool = sysdep_fake::Pool::new(19);
        for index in 0..2047 {
            pool.push(19, index);
            assert_eq!(pool.pop(19), Some(index));
        }
        pool.push(19, 1);
        pool.push(19, 2);
        let hole = pool.reserve(19);
        pool.push(19, 4);
        pool.push(2, 5);
        assert_eq!(unsafe { published_prefix(pool.at(), 8) }, 3);
        pool.publish(19, hole, 3);
        assert_eq!(unsafe { published_prefix(pool.at(), 4) }, 4);
        assert_eq!(unsafe { published_prefix(pool.at(), 8) }, 5);
        let atomic_u32 = AtomicU32::new(u32::MAX);
        assert_eq!(stable_prefix(&atomic_u32, 3, |p| p.wrapping_add(1)), 3);
        assert_eq!(
            stable_prefix(&atomic_u32, 3, |p| {
                atomic_u32.store(1, Ordering::Release);
                p.wrapping_add(1)
            }),
            0
        );
    }

    #[test]
    fn covered_extras_are_bounded_even_under_contention() {
        for (policy, cap) in [
            (QueueWake::One, 1),
            (QueueWake::Cap2, 2),
            (QueueWake::Exact, 8),
        ] {
            for prepared in [0, 1, 5, 49] {
                let slots_result = slots(&[0; 8]);
                let mut hit = vec![];
                let statistics = wake_exact_with_stats(
                    8,
                    i32::MIN,
                    policy,
                    false,
                    |i| &slots_result[i],
                    |i| hit.push(i),
                    |limit| prepared.min(limit),
                )
                .unwrap();
                assert_eq!(hit, (0..prepared.min(cap)).collect::<Vec<_>>());
                assert_eq!(statistics.extra as usize, hit.len());
            }
            for ask in [0, 1] {
                let slots_result = slots(&[0; 8]);
                let mut hit = vec![];
                let statistics = wake_exact_with_stats(
                    8,
                    ask,
                    policy,
                    false,
                    |i| &slots_result[i],
                    |i| hit.push(i),
                    |limit| {
                        slots_result[0].store(1, Ordering::SeqCst);
                        limit
                    },
                )
                .unwrap();
                let expected = if ask > 0 {
                    0
                } else if policy == QueueWake::One {
                    1
                } else {
                    cap - 1
                };
                assert_eq!(hit, (1..=expected).collect::<Vec<_>>());
                assert_eq!(statistics.extra as usize, expected);
                assert!(statistics.failed >= 1);
            }
        }
    }

    fn queue_woken_by(
        awake: &[u32],
        ask: i32,
        queue_wake: bool,
        published: bool,
    ) -> (WakeStats, Vec<usize>, Vec<u32>, u32) {
        let slots_result = slots(awake);
        let mut hit = Vec::new();
        let requested = Cell::new(0);
        let statistics = wake_exact_with_stats(
            slots_result.len(),
            ask,
            if queue_wake {
                QueueWake::One
            } else {
                QueueWake::Off
            },
            false,
            |i| &slots_result[i],
            |i| hit.push(i),
            |_| {
                requested.set(requested.get() + 1);
                usize::from(published)
            },
        )
        .unwrap();
        let later = slots_result
            .iter()
            .map(|item| item.load(Ordering::SeqCst))
            .collect();
        (statistics, hit, later, requested.get())
    }

    fn stats(woken: u32, awake: usize, sleepers: usize, published: usize, extra: u32) -> WakeStats {
        WakeStats {
            woken,
            awake,
            sleepers,
            published,
            extra,
            failed: 0,
        }
    }

    #[test]
    fn queue_wake_off_never_wakes_when_the_ask_is_covered() {
        for ask in [-1, 0, 1, 2] {
            assert_eq!(
                queue_woken_by(&[1, 0, 0, 1, 0], ask, false, true),
                (stats(0, 2, 3, 0, 0), vec![], vec![1, 0, 0, 1, 0], 0)
            );
        }
    }

    #[test]
    fn queue_wake_wakes_exactly_the_lowest_sleeper_for_a_published_job() {
        for ask in [-1, 0, 1, 2] {
            assert_eq!(
                queue_woken_by(&[1, 0, 0, 1, 0], ask, true, true),
                (stats(1, 2, 3, 1, 1), vec![1], vec![1, 1, 0, 1, 0], 1)
            );
        }
        assert_eq!(
            queue_woken_by(&[0, 0, 1], 1, true, true),
            (stats(1, 1, 2, 1, 1), vec![0], vec![1, 0, 1], 1)
        );
    }

    #[test]
    fn queue_wake_wakes_nothing_without_a_published_job() {
        assert_eq!(
            queue_woken_by(&[1, 0, 0, 1, 0], 2, true, false),
            (stats(0, 2, 3, 0, 0), vec![], vec![1, 0, 0, 1, 0], 1)
        );
    }

    #[test]
    fn queue_wake_adds_nothing_once_the_exact_wake_woke_a_sleeper() {
        assert_eq!(
            queue_woken_by(&[1, 0, 0, 1, 0], 3, true, true),
            (stats(1, 2, 3, 1, 0), vec![1], vec![1, 1, 0, 1, 0], 1)
        );
        assert_eq!(
            queue_woken_by(&[1, 0, 0, 1, 0], 4, true, true),
            (stats(2, 2, 3, 1, 0), vec![1, 2], vec![1, 1, 1, 1, 0], 1)
        );
    }

    #[test]
    fn queue_wake_wakes_nothing_when_every_slot_is_awake() {
        for ask in [0, 1, 3, 9] {
            assert_eq!(
                queue_woken_by(&[1, 1, 1], ask, true, true),
                (stats(0, 3, 0, 0, 0), vec![], vec![1, 1, 1], 0)
            );
        }
        assert_eq!(
            queue_woken_by(&[], 1, true, true),
            (stats(0, 0, 0, 0, 0), vec![], vec![], 0)
        );
    }

    #[test]
    fn queue_wake_skips_a_sleeper_claimed_after_the_scan_and_stops_after_one() {
        let slots_result = slots(&[1, 0, 0, 0]);
        let mut hit = Vec::new();
        let woke = wake_exact_with_stats(
            slots_result.len(),
            1,
            QueueWake::One,
            false,
            |i| &slots_result[i],
            |i| hit.push(i),
            |_| {
                slots_result[1].store(1, Ordering::SeqCst);
                1
            },
        );
        assert_eq!(
            woke,
            Some(WakeStats {
                failed: 1,
                ..stats(1, 1, 3, 1, 1)
            })
        );
        assert_eq!(hit, [2]);
        assert_eq!(
            [1u32, 1, 1, 0],
            [0, 1, 2, 3].map(|item| slots_result[item].load(Ordering::SeqCst))
        );
    }

    #[test]
    fn exact_wake_counts_a_slot_that_woke_after_the_scan_toward_the_ask() {
        let slots_result = slots(&[0, 0, 0]);
        let calls = Cell::new(0);
        let mut hit = Vec::new();
        let woken = wake_exact(
            slots_result.len(),
            1,
            |i| {
                if calls.replace(calls.get() + 1) == slots_result.len() {
                    slots_result[i].store(1, Ordering::SeqCst);
                }
                &slots_result[i]
            },
            |i| hit.push(i),
        );
        assert_eq!(woken, Some(0));
        assert!(hit.is_empty());
        assert_eq!(
            [1u32, 0, 0],
            [0, 1, 2].map(|item| slots_result[item].load(Ordering::SeqCst))
        );
    }

    #[test]
    fn exact_wake_declines_pools_larger_than_its_table() {
        let slots_result = slots(&[0; MAX_EXACT_SLOTS + 1]);
        let mut calls = 0;
        assert_eq!(
            wake_exact(slots_result.len(), 1, |i| &slots_result[i], |_| calls += 1),
            None
        );
        assert_eq!(calls, 0);
        assert!(
            slots_result
                .iter()
                .all(|item| item.load(Ordering::SeqCst) == 0)
        );
    }

    #[test]
    fn exact_wake_with_dekker_fence_never_loses_a_wake_under_contention() {
        const WORKERS: usize = 12;
        const BATCHES: usize = 4000;
        let awake = Arc::new((0..WORKERS).map(|_| AtomicU32::new(1)).collect::<Vec<_>>());
        let signaled = Arc::new(
            (0..WORKERS)
                .map(|_| std::sync::atomic::AtomicBool::new(false))
                .collect::<Vec<_>>(),
        );
        let pushed = Arc::new(AtomicUsize::new(0));
        let claimed = Arc::new(AtomicUsize::new(0));
        let lost = Arc::new(AtomicUsize::new(0));
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let take = |pushed: &AtomicUsize, claimed: &AtomicUsize| loop {
            let load_result = claimed.load(Ordering::SeqCst);
            if load_result >= pushed.load(Ordering::SeqCst) {
                return false;
            }
            if claimed
                .compare_exchange(
                    load_result,
                    load_result + 1,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .is_ok()
            {
                return true;
            }
        };
        let signaled_before_done =
            |flag: &std::sync::atomic::AtomicBool, finished: &std::sync::atomic::AtomicBool| {
                while !flag.load(Ordering::SeqCst) && !finished.load(Ordering::SeqCst) {
                    std::thread::yield_now();
                }
                flag.load(Ordering::SeqCst)
            };
        let handles: Vec<_> = (0..WORKERS)
            .map(|index| {
                let (awake, signaled, pushed, claimed, lost, finished) = (
                    Arc::clone(&awake),
                    Arc::clone(&signaled),
                    Arc::clone(&pushed),
                    Arc::clone(&claimed),
                    Arc::clone(&lost),
                    Arc::clone(&finished),
                );
                std::thread::spawn(move || {
                    while !finished.load(Ordering::SeqCst) {
                        if take(&pushed, &claimed) {
                            continue;
                        }
                        signaled[index].store(false, Ordering::SeqCst);
                        awake[index].swap(0, Ordering::SeqCst);
                        if take(&pushed, &claimed) {
                            awake[index].store(1, Ordering::SeqCst);
                            continue;
                        }
                        let mut pushed_before = None;
                        let mut gave_up = false;
                        while awake[index].load(Ordering::SeqCst) == 0
                            && !finished.load(Ordering::SeqCst)
                        {
                            std::thread::park_timeout(Duration::from_millis(200));
                            if awake[index].load(Ordering::SeqCst) != 0 {
                                break;
                            }
                            if pushed_before.is_some_and(|this_pushed_before| {
                                claimed.load(Ordering::SeqCst) < this_pushed_before
                            }) {
                                lost.fetch_add(1, Ordering::SeqCst);
                                awake[index].store(1, Ordering::SeqCst);
                                gave_up = true;
                                break;
                            }
                            pushed_before = Some(pushed.load(Ordering::SeqCst));
                        }
                        if !gave_up
                            && awake[index].load(Ordering::SeqCst) != 0
                            && !signaled_before_done(&signaled[index], &finished)
                        {
                            lost.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                })
            })
            .collect();
        let threads: Vec<_> = handles
            .iter()
            .map(|raw_handle| raw_handle.thread().clone())
            .collect();
        let mut woken_total = 0u64;
        for batch in 0..BATCHES {
            let k = 1 + batch % 5;
            let load_result = pushed.load(Ordering::Relaxed);
            pushed.store(load_result + k, Ordering::Relaxed);
            let woken = wake_exact(
                WORKERS,
                k as i32,
                |i| &awake[i],
                |i| {
                    signaled[i].store(true, Ordering::SeqCst);
                    threads[i].unpark();
                },
            )
            .unwrap();
            assert!(woken as usize <= k);
            woken_total += u64::from(woken);
            if batch % 64 == 0 {
                std::thread::yield_now();
            }
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while claimed.load(Ordering::SeqCst) < pushed.load(Ordering::SeqCst)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        finished.store(true, Ordering::SeqCst);
        for this_thread in &threads {
            this_thread.unpark();
        }
        for raw_handle in handles {
            raw_handle.join().unwrap();
        }
        println!(
            "exact wake stress: pushed={} woken={woken_total} lost={}",
            pushed.load(Ordering::SeqCst),
            lost.load(Ordering::SeqCst)
        );
        assert_eq!(
            claimed.load(Ordering::SeqCst),
            pushed.load(Ordering::SeqCst)
        );
        assert_eq!(
            lost.load(Ordering::SeqCst),
            0,
            "a sleeping worker missed queued work"
        );
    }
}
