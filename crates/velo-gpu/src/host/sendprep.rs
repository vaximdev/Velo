//! Group-wise submission pipelining (`sendprep`): splits a large title
//! submission's command lists at safe closed prefix boundaries so each group
//! goes to the host GPU queue as soon as it is prepared while the CPU prepares
//! the next group in parallel.
//!
//! Planning and all groups execute under a single `host.submitted` lock hold
//! so `LINE` snapshots stay consistent across groups (`host.rs:execute_late_locked`).
//!
//! Default is OFF (`VELO_SENDPREP=0`). Conservative admissibility gate:
//! refuses any split if the submission contains:
//! - `Step::Run` or `Step::CopyMem` (arbitrary title memory write);
//! - `Step::Host` (opaque host callback that may read/mutate unmodeled state);
//! - Open buffer-object uses (`d.open_uses` non-empty);
//! - Setup waits (`h.repeat().syncs`);
//! - Any GPU write, bottom-of-pipe write, or readback (`Step::GpuWrite`,
//!   `d.writes`, `d.backs`, `d.readbacks`, `d.texture_backs`,
//!   `d.readback_backs`, `d.wrote`);
//! - Any shadow (carded or non-carded) refreshed in both prefix and suffix;
//! - Any suffix `Step::Copy` title write overlapping a prefix read page.

use super::HostList;
use super::join_ranges;
use super::slow_submit::Stages;
use super::touches;
use super::touches_other;
use crate::list;
use crate::perf_flags;
use crate::submitzones;
use crate::submitzones::Place;
use crate::watch::PAGE;
use std::array;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::object::This;

/// Number of target groups for a large submission (2 groups -> single cut at 50%
/// weight, balancing CPU/GPU overlap against per-group pre-submission overhead).
const PARTS: usize = 2;
/// Minimum total submission weight before splitting is worthwhile.
const MIN_WEIGHT: u64 = 96;
/// Maximum failed cut checks before sending the remainder as one group.
const MAX_TRIES: usize = 4;

const K_REFRESH: u8 = 0;
const K_COPY: u8 = 1;
const K_FILL: u8 = 2;
const K_HOST: u8 = 3;

const S_CALLS: usize = 0;
const S_SKIP_SMALL_OR_DUP: usize = 1;
const S_SKIP_WEIGHT: usize = 2;
const S_SPLIT_SUBMISSIONS: usize = 3;
const S_CUTS_TAKEN: usize = 4;
const S_REFUSED_RUN: usize = 5;
const S_REFUSED_HOST: usize = 6;
const S_REFUSED_OPEN_USES: usize = 7;
const S_REFUSED_SETUP_WAIT: usize = 8;
const S_REFUSED_WRITE_OR_READBACK: usize = 9;
const S_REFUSED_SHARED_SHADOW: usize = 10;
const S_REFUSED_TITLE_WRITE: usize = 11;
const S_COUNT: usize = 12;

static STATS: [AtomicU64; S_COUNT] = [const { AtomicU64::new(0) }; S_COUNT];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefuseReason {
    Run,
    Host,
    OpenUses,
    SetupWait,
    WriteOrReadback,
    SharedShadow,
    TitleWrite,
}

impl RefuseReason {
    const fn stat_index(self) -> usize {
        match self {
            Self::Run => S_REFUSED_RUN,
            Self::Host => S_REFUSED_HOST,
            Self::OpenUses => S_REFUSED_OPEN_USES,
            Self::SetupWait => S_REFUSED_SETUP_WAIT,
            Self::WriteOrReadback => S_REFUSED_WRITE_OR_READBACK,
            Self::SharedShadow => S_REFUSED_SHARED_SHADOW,
            Self::TitleWrite => S_REFUSED_TITLE_WRITE,
        }
    }
}

pub(crate) fn report(frames: f64) {
    if !perf_flags::sendprep() {
        return;
    }
    let from_fn_result: [u64; S_COUNT] = array::from_fn(|i| STATS[i].swap(0, Relaxed));
    if from_fn_result[S_CALLS] == 0 {
        return;
    }
    let per = |index: usize| from_fn_result[index] as f64 / frames.max(1.0);
    tracing::info!(
        "sendprep per frame: calls {:.1}, split {:.1} (cuts {:.1}), skip(small/dup {:.1}, weight {:.1}), \
         refused(run {:.1}, host {:.1}, open_uses {:.1}, setup_wait {:.1}, write_readback {:.1}, shared_shadow {:.1}, title_write {:.1})",
        per(S_CALLS),
        per(S_SPLIT_SUBMISSIONS),
        per(S_CUTS_TAKEN),
        per(S_SKIP_SMALL_OR_DUP),
        per(S_SKIP_WEIGHT),
        per(S_REFUSED_RUN),
        per(S_REFUSED_HOST),
        per(S_REFUSED_OPEN_USES),
        per(S_REFUSED_SETUP_WAIT),
        per(S_REFUSED_WRITE_OR_READBACK),
        per(S_REFUSED_SHARED_SHADOW),
        per(S_REFUSED_TITLE_WRITE),
    );
}

/// Aligns `[from, to)` outward to `crate::watch::PAGE` (64 KiB) boundaries so
/// overlap checks match the page granularity of `watch` / `Shadow::copy_stale`.
#[inline]
fn page_align(origin: usize, destination: usize) -> (usize, usize) {
    let page = PAGE;
    let bit_mask = page - 1;
    let first = origin & !bit_mask;
    let second = destination.saturating_add(bit_mask) & !bit_mask;
    (first, second.max(first))
}

#[derive(Default)]
struct Summary {
    weight: u64,
    /// Arbitrary title-memory write (`Step::Run` / `Step::CopyMem`).
    run: bool,
    /// Opaque host callback (`Step::Host`).
    host: bool,
    /// List references a buffer object under an open write lock (`d.open_uses`).
    open_uses: bool,
    /// Setup command list requiring cross-queue synchronization (`h.repeat().syncs`).
    setup_wait: bool,
    /// Any GPU write, bottom-of-pipe write, or readback (`Step::GpuWrite`,
    /// `d.writes`, `d.backs`, `d.readbacks`, `d.texture_backs`,
    /// `d.readback_backs`, `d.wrote`, or in-flight card copy dependency).
    write_or_readback: bool,
    /// What its steps read: `(copy_ptr for Refresh/Exact else 0, from, to, kind)` (page-aligned).
    reads: Vec<(usize, usize, usize, u8)>,
    /// Title memory ranges its buffer copies write: `(from, to)` (page-aligned).
    title_writes: Vec<(usize, usize)>,
    /// Every `Shadow` pointer (carded or non-carded) refreshed in this list.
    refreshed_shadows: Vec<usize>,
}

fn summary(
    hosts: &[&HostList],
    text_line: Option<(&[(usize, usize)], &[(usize, usize, usize)])>,
) -> Summary {
    use super::Step;
    let mut this_summary = Summary::default();
    for this_host in hosts {
        if this_host.repeat().syncs {
            this_summary.setup_wait = true;
        }
        let deferred_result = this_host.deferred();
        if !deferred_result.open_uses.is_empty() {
            this_summary.open_uses = true;
        }
        if !deferred_result.writes.is_empty()
            || !deferred_result.backs.is_empty()
            || !deferred_result.readbacks.is_empty()
            || !deferred_result.texture_backs.is_empty()
            || !deferred_result.readback_backs.is_empty()
            || !deferred_result.wrote.is_empty()
        {
            this_summary.write_or_readback = true;
        }
        this_summary.weight += 1;
        for step in &deferred_result.copies {
            this_summary.weight += 1;
            match step {
                &Step::Copy(target, source, length, _) => {
                    this_summary.weight += (length >> 16) as u64;
                    let source_end = source.saturating_add(length);
                    let target_end = target.saturating_add(length);
                    let (sa, sb) = page_align(source, source_end);
                    let (da, db) = page_align(target, target_end);
                    this_summary.reads.push((0, sa, sb, K_COPY));
                    this_summary.reads.push((0, da, db, K_COPY));
                    this_summary.title_writes.push((da, db));
                    if let Some((w, _)) = text_line
                        && (touches(w, source, source_end) || touches(w, target, target_end))
                    {
                        this_summary.write_or_readback = true;
                    }
                }
                &Step::Fill(_, source, length, _) => {
                    this_summary.weight += (length >> 16) as u64;
                    let (sa, sb) = page_align(source, source.saturating_add(length));
                    this_summary.reads.push((0, sa, sb, K_FILL));
                }
                &Step::HostRead(source, length, _) => {
                    let (sa, sb) = page_align(source, source.saturating_add(length));
                    this_summary.reads.push((0, sa, sb, K_HOST));
                }
                Step::Refresh(duplicate, address, length, _)
                | Step::Exact(duplicate, address, length, _) => {
                    let (origin, destination) = (*address, address.saturating_add(*length));
                    let (pa, pb) = page_align(origin, destination);
                    let mine = Arc::as_ptr(duplicate) as usize;
                    this_summary.reads.push((mine, pa, pb, K_REFRESH));
                    if !this_summary.refreshed_shadows.contains(&mine) {
                        this_summary.refreshed_shadows.push(mine);
                    }
                    if matches!(step, Step::Refresh(..))
                        && let Some((w, by)) = text_line
                        && touches_other(w, by, mine, origin, destination)
                    {
                        this_summary.write_or_readback = true;
                    }
                }
                Step::GpuWrite(..) => {
                    this_summary.write_or_readback = true;
                }
                Step::Run(_) | Step::CopyMem(..) => this_summary.run = true,
                Step::Host(_) => this_summary.host = true,
            }
        }
    }
    this_summary
}

#[derive(Default)]
struct Prefix {
    has_run: bool,
    has_host: bool,
    has_open_uses: bool,
    has_setup_wait: bool,
    has_write_or_readback: bool,
    read: Vec<(usize, usize)>,
    refreshed_shadows: Vec<usize>,
}

impl Prefix {
    fn take(&mut self, summary: &Summary) {
        self.has_run |= summary.run;
        self.has_host |= summary.host;
        self.has_open_uses |= summary.open_uses;
        self.has_setup_wait |= summary.setup_wait;
        self.has_write_or_readback |= summary.write_or_readback;
        join_ranges(
            &mut self.read,
            summary
                .reads
                .iter()
                .map(|&(_, left, right, _)| (left, right)),
        );
        for &duplicate in &summary.refreshed_shadows {
            if !self.refreshed_shadows.contains(&duplicate) {
                self.refreshed_shadows.push(duplicate);
            }
        }
    }
}

/// Conservatively checks whether `rest` is closed against `p` (safe to cut before `rest`),
/// returning the exact blocking `RefuseReason` if unsafe.
fn check_cut_safe(prefix: &Prefix, summaries: &[Summary]) -> Result<(), RefuseReason> {
    if prefix.has_run || summaries.iter().any(|summary| summary.run) {
        return Err(RefuseReason::Run);
    }
    if prefix.has_host || summaries.iter().any(|summary| summary.host) {
        return Err(RefuseReason::Host);
    }
    if prefix.has_open_uses || summaries.iter().any(|summary| summary.open_uses) {
        return Err(RefuseReason::OpenUses);
    }
    if prefix.has_setup_wait || summaries.iter().any(|summary| summary.setup_wait) {
        return Err(RefuseReason::SetupWait);
    }
    if prefix.has_write_or_readback || summaries.iter().any(|summary| summary.write_or_readback) {
        return Err(RefuseReason::WriteOrReadback);
    }
    if !prefix.refreshed_shadows.is_empty()
        && summaries
            .iter()
            .flat_map(|summary| summary.refreshed_shadows.iter())
            .any(|duplicate| prefix.refreshed_shadows.contains(duplicate))
    {
        return Err(RefuseReason::SharedShadow);
    }
    if summaries
        .iter()
        .flat_map(|summary| summary.title_writes.iter())
        .any(|&(left, right)| touches(&prefix.read, left, right))
    {
        return Err(RefuseReason::TitleWrite);
    }
    Ok(())
}

/// Computes group boundaries `[0, ..., sums.len()]` for `sums`, optionally
/// updating global telemetry counters for cuts taken and refused by reason.
fn plan_bounds_counted(sums: &[Summary], record_statistics: bool) -> Vec<usize> {
    let sum_count = sums.len();
    if sum_count < 2 {
        return vec![0, sum_count];
    }
    let total: u64 = sums.iter().map(|this_sum| this_sum.weight).sum();
    if total < MIN_WEIGHT {
        return vec![0, sum_count];
    }
    let targets: [u64; PARTS - 1] = [total >> 1];
    let mut bounds = vec![0];
    let mut t = 0;
    let mut weight = 0u64;
    let mut prefix = Prefix::default();
    let mut tries = 0;
    for index in 1..sum_count {
        if t >= targets.len() {
            break;
        }
        weight += sums[index - 1].weight;
        prefix.take(&sums[index - 1]);
        if weight < targets[t] {
            continue;
        }
        match check_cut_safe(&prefix, &sums[index..]) {
            Ok(()) => {
                bounds.push(index);
                if record_statistics {
                    STATS[S_CUTS_TAKEN].fetch_add(1, Relaxed);
                }
                while t < targets.len() && weight >= targets[t] {
                    t += 1;
                }
            }
            Err(reason) => {
                if record_statistics {
                    STATS[reason.stat_index()].fetch_add(1, Relaxed);
                }
                tries += 1;
                if tries >= MAX_TRIES {
                    break;
                }
            }
        }
    }
    bounds.push(sum_count);
    if record_statistics && bounds.len() > 2 {
        STATS[S_SPLIT_SUBMISSIONS].fetch_add(1, Relaxed);
    }
    bounds
}

/// Computes group boundaries `[0, ..., sums.len()]` for `sums`.
#[cfg(test)]
fn plan_bounds(sums: &[Summary]) -> Vec<usize> {
    plan_bounds_counted(sums, false)
}

/// Cheap zero-allocation weight pre-check: returns `true` only if `hosts`
/// reaches `MIN_WEIGHT`, stopping as soon as the threshold is crossed so small
/// submissions skip cloning `line` and allocating per-list `Summary` vectors.
fn reaches_min_weight(hosts: &[Vec<&HostList>]) -> bool {
    let mut weight = 0u64;
    for group in hosts {
        for item in group {
            let deferred_result = item.deferred();
            weight += 1 + deferred_result.copies.len() as u64;
            if weight >= MIN_WEIGHT {
                return true;
            }
            for step in &deferred_result.copies {
                match step {
                    &super::Step::Copy(_, _, length, _) | &super::Step::Fill(_, _, length, _) => {
                        weight += (length >> 16) as u64;
                        if weight >= MIN_WEIGHT {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    false
}

/// Splits `lists` into safe closed groups when worthwhile and sends each group
/// atomically under a single `host.submitted` lock hold via `execute_late_locked`.
pub(super) fn execute_timed(host: &super::Host, lists: &[This], queue: usize, stages: &mut Stages) {
    host.send_late(stages, |submitted, stages| {
        execute_locked(host, submitted, stages, lists, queue)
    });
}

fn execute_locked(
    host: &super::Host,
    submitted: &mut [u64; 2],
    stages: &mut Stages,
    lists: &[This],
    queue: usize,
) {
    STATS[S_CALLS].fetch_add(1, Relaxed);
    let list_count = lists.len();
    if list_count < 2
        || (1..list_count)
            .any(|index| !lists[index].is_null() && lists[..index].contains(&lists[index]))
    {
        STATS[S_SKIP_SMALL_OR_DUP].fetch_add(1, Relaxed);
        let (claimed, order) = list::detach(lists);
        return host.execute_late_locked(submitted, stages, claimed, order, queue, [0; 2]);
    }
    let hosts: Vec<Vec<&HostList>> = lists
        .iter()
        .map(|&this_list| list::host_lists_of(this_list))
        .collect();
    if !reaches_min_weight(&hosts) {
        STATS[S_SKIP_WEIGHT].fetch_add(1, Relaxed);
        drop(hosts);
        let (claimed, order) = list::detach(lists);
        return host.execute_late_locked(submitted, stages, claimed, order, queue, [0; 2]);
    }
    let (stored, by_copy) = {
        let text_line = super::line();
        (text_line.written.clone(), text_line.by_copy.clone())
    };
    let sums: Vec<Summary> = hosts
        .iter()
        .map(|this_host| summary(this_host, Some((&stored, &by_copy))))
        .collect();
    let bounds = plan_bounds_counted(&sums, true);
    drop(hosts);
    for pair in bounds.windows(2) {
        submitzones::to(Place::Plan);
        stages.to(Place::Plan);
        let (claimed, order) = list::detach(&lists[pair[0]..pair[1]]);
        host.execute_late_locked(submitted, stages, claimed, order, queue, [0; 2]);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        K_COPY, K_FILL, K_HOST, K_REFRESH, Prefix, RefuseReason, S_CUTS_TAKEN, S_REFUSED_HOST,
        S_REFUSED_OPEN_USES, S_REFUSED_RUN, S_REFUSED_SETUP_WAIT, S_REFUSED_SHARED_SHADOW,
        S_REFUSED_TITLE_WRITE, S_REFUSED_WRITE_OR_READBACK, S_SPLIT_SUBMISSIONS, STATS, Summary,
        check_cut_safe, page_align, plan_bounds, plan_bounds_counted,
    };
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn splits_independent_heavy_lists_into_groups() {
        let sums: Vec<Summary> = (0..8)
            .map(|_| Summary {
                weight: 20,
                ..Default::default()
            })
            .collect();
        let bounds = plan_bounds(&sums);
        assert_eq!(bounds, vec![0, 4, 8]);
    }

    #[test]
    fn refuses_cut_for_every_conservative_hazard() {
        let mk = |n| {
            (0..n)
                .map(|_| Summary {
                    weight: 32,
                    ..Default::default()
                })
                .collect::<Vec<_>>()
        };

        // Step::Run in suffix or prefix blocks split.
        let mut mk_result = mk(4);
        mk_result[3].run = true;
        assert_eq!(plan_bounds(&mk_result), vec![0, 4]);
        let mut mk_result = mk(4);
        mk_result[0].run = true;
        assert_eq!(plan_bounds(&mk_result), vec![0, 4]);

        // Step::Host in suffix or prefix blocks split.
        let mut mk_result = mk(4);
        mk_result[3].host = true;
        let mut prefix = Prefix::default();
        prefix.take(&mk_result[0]);
        assert_eq!(
            check_cut_safe(&prefix, &mk_result[1..]),
            Err(RefuseReason::Host)
        );
        assert_eq!(plan_bounds(&mk_result), vec![0, 4]);
        let mut mk_result = mk(4);
        mk_result[0].host = true;
        assert_eq!(plan_bounds(&mk_result), vec![0, 4]);

        // Open buffer uses block split.
        let mut mk_result = mk(4);
        mk_result[2].open_uses = true;
        assert_eq!(plan_bounds(&mk_result), vec![0, 4]);

        // Setup wait blocks split.
        let mut mk_result = mk(4);
        mk_result[1].setup_wait = true;
        assert_eq!(plan_bounds(&mk_result), vec![0, 4]);

        // GPU writes / bottom-of-pipe writes / readbacks block split.
        let mut mk_result = mk(4);
        mk_result[0].write_or_readback = true;
        assert_eq!(plan_bounds(&mk_result), vec![0, 4]);

        // Repeated shadow (carded or non-carded) across groups blocks split.
        let mut mk_result = mk(4);
        mk_result[0].refreshed_shadows.push(0xAAA);
        mk_result[3].refreshed_shadows.push(0xAAA);
        assert_eq!(plan_bounds(&mk_result), vec![0, 4]);

        // Disjoint shadows allow split.
        let mut mk_result = mk(4);
        mk_result[0].refreshed_shadows.push(0xAAA);
        mk_result[3].refreshed_shadows.push(0xBBB);
        assert_eq!(plan_bounds(&mk_result), vec![0, 2, 4]);

        // Suffix title write overlapping prefix read page blocks split.
        let mut mk_result = mk(4);
        let (ra, rb) = page_align(0x10_0000, 0x10_0100);
        let (wa, wb) = page_align(0x10_8000, 0x10_8100);
        mk_result[0].reads.push((0, ra, rb, K_COPY));
        mk_result[3].title_writes.push((wa, wb));
        assert_eq!(plan_bounds(&mk_result), vec![0, 4]);
    }

    #[test]
    fn telemetry_counters_track_cuts_taken_and_every_refusal_reason() {
        let snapshot = |idx: usize| STATS[idx].load(Relaxed);

        let before_cuts = snapshot(S_CUTS_TAKEN);
        let before_splits = snapshot(S_SPLIT_SUBMISSIONS);
        let summaries: Vec<Summary> = (0..4)
            .map(|_| Summary {
                weight: 32,
                ..Default::default()
            })
            .collect();
        assert_eq!(plan_bounds_counted(&summaries, true), vec![0, 2, 4]);
        assert!(snapshot(S_CUTS_TAKEN) >= before_cuts + 1);
        assert!(snapshot(S_SPLIT_SUBMISSIONS) >= before_splits + 1);

        let cases: &[(usize, fn(&mut [Summary]))] = &[
            (S_REFUSED_RUN, |s| s[1].run = true),
            (S_REFUSED_HOST, |s| s[1].host = true),
            (S_REFUSED_OPEN_USES, |s| s[1].open_uses = true),
            (S_REFUSED_SETUP_WAIT, |s| s[0].setup_wait = true),
            (S_REFUSED_WRITE_OR_READBACK, |s| {
                s[0].write_or_readback = true
            }),
            (S_REFUSED_SHARED_SHADOW, |s| {
                s[0].refreshed_shadows.push(0x111);
                s[1].refreshed_shadows.push(0x111);
            }),
            (S_REFUSED_TITLE_WRITE, |s| {
                s[0].reads.push((0, 0x10000, 0x20000, K_FILL));
                s[1].title_writes.push((0x10000, 0x20000));
            }),
        ];
        for &(stat_index, mutate) in cases {
            let earlier = snapshot(stat_index);
            let mut this_summaries: Vec<Summary> = (0..2)
                .map(|_| Summary {
                    weight: 64,
                    ..Default::default()
                })
                .collect();
            mutate(&mut this_summaries);
            assert_eq!(plan_bounds_counted(&this_summaries, true), vec![0, 2]);
            assert!(
                snapshot(stat_index) >= earlier + 1,
                "stat index {stat_index} did not increment"
            );
        }
    }

    #[test]
    fn randomized_split_vs_unsplit_execution_order_and_visibility_equivalence() {
        const PAGES: usize = 6;
        const SHADOWS: usize = 4;
        const PAGE_BYTES: usize = crate::watch::PAGE;
        const BASE_ADDR: usize = 0x1000_0000;
        const SHADOW_PTRS: [usize; SHADOWS] = [0xA000, 0xB000, 0xC000, 0xD000];

        #[derive(Clone, Copy)]
        enum SimStep {
            Copy {
                dst: usize,
                src: usize,
            },
            Fill {
                src: usize,
            },
            HostRead {
                src: usize,
            },
            Refresh {
                shadow: usize,
                page: usize,
            },
            GpuWrite {
                shadow: usize,
                page: usize,
                val: u64,
            },
            Back {
                page: usize,
                val: u64,
            },
            Run {
                page: usize,
                val: u64,
            },
            Host {
                page: usize,
            },
        }

        fn summarize_list(steps: &[SimStep]) -> Summary {
            let mut summary = Summary {
                weight: 28,
                ..Default::default()
            };
            for &step in steps {
                match step {
                    SimStep::Copy {
                        dst: target,
                        src: source,
                    } => {
                        let (sa, sb) = (
                            BASE_ADDR + source * PAGE_BYTES,
                            BASE_ADDR + (source + 1) * PAGE_BYTES,
                        );
                        let (da, db) = (
                            BASE_ADDR + target * PAGE_BYTES,
                            BASE_ADDR + (target + 1) * PAGE_BYTES,
                        );
                        summary.reads.push((0, sa, sb, K_COPY));
                        summary.reads.push((0, da, db, K_COPY));
                        summary.title_writes.push((da, db));
                    }
                    SimStep::Fill { src: source } => {
                        let (sa, sb) = (
                            BASE_ADDR + source * PAGE_BYTES,
                            BASE_ADDR + (source + 1) * PAGE_BYTES,
                        );
                        summary.reads.push((0, sa, sb, K_FILL));
                    }
                    SimStep::HostRead { src: source } => {
                        let (sa, sb) = (
                            BASE_ADDR + source * PAGE_BYTES,
                            BASE_ADDR + (source + 1) * PAGE_BYTES,
                        );
                        summary.reads.push((0, sa, sb, K_HOST));
                    }
                    SimStep::Refresh { shadow, page } => {
                        let (pa, pb) = (
                            BASE_ADDR + page * PAGE_BYTES,
                            BASE_ADDR + (page + 1) * PAGE_BYTES,
                        );
                        summary.reads.push((SHADOW_PTRS[shadow], pa, pb, K_REFRESH));
                        if !summary.refreshed_shadows.contains(&SHADOW_PTRS[shadow]) {
                            summary.refreshed_shadows.push(SHADOW_PTRS[shadow]);
                        }
                    }
                    SimStep::GpuWrite { .. } | SimStep::Back { .. } => {
                        summary.write_or_readback = true
                    }
                    SimStep::Run { .. } => summary.run = true,
                    SimStep::Host { .. } => summary.host = true,
                }
            }
            summary
        }

        #[derive(Debug, PartialEq, Eq)]
        struct ExecResult {
            title: [u64; PAGES],
            shadows: [[u64; PAGES]; SHADOWS],
            cpu_observations: Vec<(u8, usize, u64)>,
            gpu_observations: Vec<(usize, usize, u64)>,
        }

        fn execute_groups(lists: &[Vec<SimStep>], bounds: &[usize]) -> ExecResult {
            let mut title = [10, 20, 30, 40, 50, 60];
            let mut shadows = [title; SHADOWS];
            let mut watch_dirty = [[false; PAGES]; SHADOWS];
            let mut cpu_observations = Vec::new();
            let mut gpu_observations = Vec::new();
            let mut seen_shadow_in_prior_group = [false; SHADOWS];

            for pair in bounds.windows(2) {
                enum GpuOp {
                    Read(usize, usize),
                    Write(usize, usize, u64),
                    Back(usize, u64),
                }
                let mut pending_refresh: [Option<(usize, usize)>; SHADOWS] = [None; SHADOWS];
                let mut gpu_operations: Vec<GpuOp> = Vec::new();

                let flush_shadow = |sh: usize,
                                    waiting: &mut [Option<(usize, usize)>; SHADOWS],
                                    title: &[u64; PAGES],
                                    shadows: &mut [[u64; PAGES]; SHADOWS],
                                    is_dirty: &mut [[bool; PAGES]; SHADOWS],
                                    prior: &[bool; SHADOWS]| {
                    if let Some((low, high)) = waiting[sh].take() {
                        assert!(
                            !prior[sh],
                            "hazard: shadow {sh} refreshed across multiple split groups"
                        );
                        for index in low..=high {
                            if is_dirty[sh][index] {
                                shadows[sh][index] = title[index];
                                is_dirty[sh][index] = false;
                            }
                        }
                    }
                };
                let flush_all = |waiting: &mut [Option<(usize, usize)>; SHADOWS],
                                 title: &[u64; PAGES],
                                 shadows: &mut [[u64; PAGES]; SHADOWS],
                                 is_dirty: &mut [[bool; PAGES]; SHADOWS],
                                 prior: &[bool; SHADOWS]| {
                    for index in 0..SHADOWS {
                        flush_shadow(index, waiting, title, shadows, is_dirty, prior);
                    }
                };

                for list in &lists[pair[0]..pair[1]] {
                    for &step in list {
                        match step {
                            SimStep::Copy {
                                dst: target,
                                src: source,
                            } => {
                                flush_all(
                                    &mut pending_refresh,
                                    &title,
                                    &mut shadows,
                                    &mut watch_dirty,
                                    &seen_shadow_in_prior_group,
                                );
                                title[target] = title[source];
                                for index in 0..SHADOWS {
                                    watch_dirty[index][target] = true;
                                }
                                cpu_observations.push((1, target, title[target]));
                            }
                            SimStep::Fill { src: source } => {
                                cpu_observations.push((2, source, title[source]))
                            }
                            SimStep::HostRead { src: source } => {
                                cpu_observations.push((3, source, title[source]))
                            }
                            SimStep::Host { page } => cpu_observations.push((4, page, title[page])),
                            SimStep::Run { page, val: value } => {
                                flush_all(
                                    &mut pending_refresh,
                                    &title,
                                    &mut shadows,
                                    &mut watch_dirty,
                                    &seen_shadow_in_prior_group,
                                );
                                title[page] = value;
                                for index in 0..SHADOWS {
                                    watch_dirty[index][page] = true;
                                }
                                cpu_observations.push((5, page, value));
                            }
                            SimStep::Refresh { shadow, page } => {
                                pending_refresh[shadow] = Some(match pending_refresh[shadow] {
                                    Some((low, high)) => (low.min(page), high.max(page)),
                                    None => (page, page),
                                });
                                gpu_operations.push(GpuOp::Read(shadow, page));
                            }
                            SimStep::GpuWrite {
                                shadow,
                                page,
                                val: value,
                            } => {
                                flush_shadow(
                                    shadow,
                                    &mut pending_refresh,
                                    &title,
                                    &mut shadows,
                                    &mut watch_dirty,
                                    &seen_shadow_in_prior_group,
                                );
                                gpu_operations.push(GpuOp::Write(shadow, page, value));
                            }
                            SimStep::Back { page, val: value } => {
                                gpu_operations.push(GpuOp::Back(page, value))
                            }
                        }
                    }
                }
                let group_refreshed: [bool; SHADOWS] =
                    std::array::from_fn(|sh| pending_refresh[sh].is_some());
                flush_all(
                    &mut pending_refresh,
                    &title,
                    &mut shadows,
                    &mut watch_dirty,
                    &seen_shadow_in_prior_group,
                );
                for gpu_operation in gpu_operations {
                    match gpu_operation {
                        GpuOp::Read(sh, page) => {
                            gpu_observations.push((sh, page, shadows[sh][page]))
                        }
                        GpuOp::Write(sh, page, value) => {
                            gpu_observations.push((sh + 16, page, shadows[sh][page]));
                            shadows[sh][page] = value;
                            title[page] = value;
                            for index in 0..SHADOWS {
                                watch_dirty[index][page] = index != sh;
                            }
                        }
                        GpuOp::Back(page, value) => {
                            title[page] = value;
                            for index in 0..SHADOWS {
                                watch_dirty[index][page] = true;
                            }
                        }
                    }
                }
                for index in 0..SHADOWS {
                    seen_shadow_in_prior_group[index] |= group_refreshed[index];
                }
            }
            for index in 0..SHADOWS {
                for this_index in 0..PAGES {
                    if watch_dirty[index][this_index] {
                        shadows[index][this_index] = title[this_index];
                    }
                }
            }
            ExecResult {
                title,
                shadows,
                cpu_observations,
                gpu_observations,
            }
        }

        // Verify C-5 counterexample: Back + suffix Step::Host diverges if split; planner refuses.
        let c5_lists = vec![
            vec![SimStep::Back { page: 2, val: 999 }],
            vec![SimStep::Fill { src: 0 }],
            vec![SimStep::Fill { src: 1 }],
            vec![SimStep::Host { page: 2 }],
        ];
        let c5_sums: Vec<Summary> = c5_lists
            .iter()
            .map(|c5_list| summarize_list(c5_list))
            .collect();
        assert_eq!(plan_bounds(&c5_sums), vec![0, 4]);
        assert_ne!(
            execute_groups(&c5_lists, &[0, 2, 4]).cpu_observations,
            execute_groups(&c5_lists, &[0, 4]).cpu_observations,
        );

        let mut random_seed: u64 = 0x5EED_C510_4509_0002;
        let mut following = || {
            random_seed ^= random_seed << 13;
            random_seed ^= random_seed >> 7;
            random_seed ^= random_seed << 17;
            random_seed
        };

        let mut splits_tested = 0usize;
        for case in 0..500u64 {
            let n_lists = 4 + (following() as usize % 5);
            // Half the cases omit stateful GPU writes/runs/hosts so real splits are heavily exercised.
            let stateful = (case % 2) == 0;
            let mut lists: Vec<Vec<SimStep>> = Vec::with_capacity(n_lists);
            for index in 0..n_lists {
                let n_steps = 1 + (following() as usize % 2);
                let mut steps = Vec::with_capacity(n_steps);
                for si in 0..n_steps {
                    let r = following() % 100;
                    let p0 = (following() as usize) % PAGES;
                    let p1 = (following() as usize) % PAGES;
                    // Partition shadows across first/second halves on clean cases to exercise real cuts.
                    let sh = if stateful {
                        (following() as usize) % SHADOWS
                    } else if index < n_lists / 2 {
                        (following() as usize) % 2
                    } else {
                        2 + ((following() as usize) % 2)
                    };
                    let value = 1000 + case * 100 + (index as u64) * 10 + si as u64;
                    let step = if stateful {
                        match r {
                            0..=29 => SimStep::Fill { src: p0 },
                            30..=49 => SimStep::HostRead { src: p0 },
                            50..=69 => SimStep::Refresh {
                                shadow: sh,
                                page: p0,
                            },
                            70..=79 => SimStep::Copy { dst: p0, src: p1 },
                            80..=85 => SimStep::GpuWrite {
                                shadow: sh,
                                page: p0,
                                val: value,
                            },
                            86..=90 => SimStep::Back {
                                page: p0,
                                val: value,
                            },
                            91..=95 => SimStep::Run {
                                page: p0,
                                val: value,
                            },
                            _ => SimStep::Host { page: p0 },
                        }
                    } else {
                        match r {
                            0..=39 => SimStep::Fill { src: p0 },
                            40..=64 => SimStep::HostRead { src: p0 },
                            65..=89 => SimStep::Refresh {
                                shadow: sh,
                                page: p0,
                            },
                            _ => SimStep::Copy { dst: p0, src: p1 },
                        }
                    };
                    steps.push(step);
                }
                lists.push(steps);
            }
            let sums: Vec<Summary> = lists
                .iter()
                .map(|this_list| summarize_list(this_list))
                .collect();
            let bounds = plan_bounds(&sums);
            if bounds.len() > 2 {
                splits_tested += 1;
            }
            let unsplit = execute_groups(&lists, &[0, n_lists]);
            let split = execute_groups(&lists, &bounds);
            assert_eq!(
                split, unsplit,
                "case {case} diverged under bounds {bounds:?}"
            );
        }
        assert!(
            splits_tested >= 100,
            "randomized equivalence test must exercise real splits (got {splits_tested})"
        );
    }
}
