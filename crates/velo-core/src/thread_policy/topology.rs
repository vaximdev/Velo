//! What kinds of cores the processor has, and which of them each kind of work should use.
//!
//! Sets of logical processors are masks with a bit for each. Only one processor group is
//! supported, so 64 bits are enough.

use std::cmp::Reverse;

/// Below this there are too few cores to divide.
const MIN_CORES: usize = 6;
/// With fewer E-cores than this, background work shares the P-cores.
const ENOUGH_RING_E: u32 = 4;
/// With this many logical processors, the P-cores have room for all threads of a frame.
const ENOUGH_P: u32 = 16;

/// The logical processors in `mask`, in order.
pub(super) fn processors(bit_mask: u64) -> impl Iterator<Item = u8> {
    (0..64).filter(move |index| bit_mask & (1 << index) != 0)
}

/// An L3 cache. No two overlap, so its processors identify it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cache {
    size: u64,
    lps: u64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Core {
    /// The efficiency class of Windows: the higher, the faster.
    class: u8,
    /// `None` for the cores of a low-power island, which are outside the L3.
    cache: Option<Cache>,
    lps: u64,
}

impl Core {
    fn first_lp(&self) -> u64 {
        self.lps & self.lps.wrapping_neg()
    }
}

/// Joins cores, as class and processors, with L3 caches, as size and processors. Returns them in
/// the order of their processors, or `None` if the two do not describe one possible machine.
pub(super) fn join(cores: &[(u8, u64)], caches: &[(u64, u64)]) -> Option<Vec<Core>> {
    let mut known: Vec<Cache> = Vec::new();
    for &(size, lps) in caches.iter().filter(|(size, lps)| *size > 0 && *lps != 0) {
        let cache = Cache { size, lps };
        if known.contains(&cache) {
            continue;
        }
        if known.iter().any(|another| another.lps & lps != 0) {
            return None;
        }
        known.push(cache);
    }
    if known.is_empty() || cores.is_empty() {
        return None;
    }

    let mut claimed = 0;
    let mut joined = Vec::with_capacity(cores.len());
    for &(class, lps) in cores {
        if lps == 0 || claimed & lps != 0 {
            return None;
        }
        claimed |= lps;
        let cache = known.iter().copied().find(|cache| cache.lps & lps != 0);
        if cache.is_some_and(|cache| cache.lps & lps != lps) {
            return None;
        }
        joined.push(Core { class, cache, lps });
    }
    joined.sort_unstable_by_key(Core::first_lp);
    Some(joined)
}

/// What is left of the cores with only the processors in `allowed`.
fn within(cores: &[Core], allowed: u64) -> Vec<Core> {
    let mut left: Vec<_> = cores
        .iter()
        .map(|core| Core {
            lps: core.lps & allowed,
            ..*core
        })
        .filter(|core| core.lps != 0)
        .collect();
    left.sort_unstable_by_key(Core::first_lp);
    left
}

fn all_lps<'a>(cores: impl IntoIterator<Item = &'a Core>) -> u64 {
    cores.into_iter().fold(0, |lps, core| lps | core.lps)
}

/// The class of the fastest cores, if there are slower ones too.
fn fastest_of_several(cores: &[Core]) -> Option<u8> {
    let classes = || cores.iter().map(|core| core.class);
    let fastest = classes().max()?;
    (classes().min()? != fastest).then_some(fastest)
}

/// The largest L3 that at least `min_cores` of the cores share. Among equals, the one of more
/// cores, then the one of the first cores.
fn best_cache(cores: &[Core], minimum_cores: usize) -> Option<Cache> {
    let shared_by = |cache| cores.iter().filter(move |core| core.cache == Some(cache));
    cores
        .iter()
        .filter_map(|core| core.cache)
        .filter(|&cache| shared_by(cache).count() >= minimum_cores)
        .max_by_key(|&cache| {
            let first = shared_by(cache).map(Core::first_lp).min();
            (cache.size, shared_by(cache).count(), Reverse(first))
        })
}

/// Which cores of a processor with P-cores and E-cores a thread may use. None of them has the
/// low-power cores outside the L3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HybridTier {
    /// The threads of a frame: the P-cores, or the E-cores too where those are few.
    TierA,
    /// Helpers of the title: P-cores and E-cores.
    TierB,
    /// Background work: the E-cores, or the P-cores too where those are few.
    TierC,
}

/// The kinds of cores this process may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HybridTopology {
    /// The processor has P-cores and E-cores, even if this process may use only one kind. If not,
    /// all its cores count as P-cores.
    pub is_hybrid: bool,
    /// The number of P-cores.
    pub p_cores: usize,
    pub p_mask: u64,
    /// The E-cores that share the L3 of the P-cores.
    pub ring_e_mask: u64,
    /// The E-cores outside it.
    pub lpe_mask: u64,
    /// The cores that share the L3 of the P-cores, both kinds.
    pub p_l3_mask: u64,
}

impl HybridTopology {
    /// Sorts cores, given as class and processors, by the L3 caches they share, given as size and
    /// processors. `None` if the two contradict each other or leave no core.
    #[must_use]
    pub fn from_masks(cores: &[(u8, u64)], caches: &[(u64, u64)], allowed: u64) -> Option<Self> {
        Self::of(&join(cores, caches)?, allowed)
    }

    /// The kinds are those of the whole processor. Otherwise a process that may use only E-cores
    /// would take them for P-cores.
    pub(super) fn of(cores: &[Core], allowed: u64) -> Option<Self> {
        let usable = within(cores, allowed);
        let Some(fastest) = fastest_of_several(cores) else {
            return (!usable.is_empty()).then(|| Self {
                is_hybrid: false,
                p_cores: usable.len(),
                p_mask: all_lps(&usable),
                ring_e_mask: 0,
                lpe_mask: 0,
                p_l3_mask: all_lps(usable.iter().filter(|core| core.cache.is_some())),
            });
        };

        let (fast, _): (Vec<Core>, Vec<Core>) = cores
            .iter()
            .copied()
            .partition(|core| core.class == fastest);
        // Fast cores with another L3, or none, count as nothing.
        let main = Some(best_cache(&fast, 2)?);
        let select = |is_fast: bool, is_main: bool| {
            usable.iter().filter(move |core| {
                (core.class == fastest) == is_fast && (core.cache == main) == is_main
            })
        };
        let (p_mask, ring_e_mask) = (all_lps(select(true, true)), all_lps(select(false, true)));
        let lpe_mask = all_lps(select(false, false));
        (p_mask | ring_e_mask | lpe_mask != 0).then(|| Self {
            is_hybrid: true,
            p_cores: select(true, true).count(),
            p_mask,
            ring_e_mask,
            lpe_mask,
            p_l3_mask: p_mask | ring_e_mask,
        })
    }

    #[must_use]
    pub fn tier_mask(&self, tier: HybridTier) -> u64 {
        match tier {
            HybridTier::TierA if self.p_mask.count_ones() >= ENOUGH_P => self.p_mask,
            HybridTier::TierC if self.ring_e_mask.count_ones() >= ENOUGH_RING_E => self.ring_e_mask,
            _ => self.p_mask | self.ring_e_mask,
        }
    }
}

/// How [`Plan`] divides the cores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Division {
    /// The frame on the P-cores, the rest on the E-cores.
    Hybrid,
    /// The frame on the cores of the best L3, the rest on the others.
    MultiCcd,
    /// The frame on the first threads of most cores, the rest on the second threads of the last
    /// two.
    SingleCcdSmt,
}

impl Division {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::MultiCcd => "multi-ccd",
            Self::SingleCcdSmt => "single-ccd-smt",
        }
    }
}

/// Processors for the two threads a frame waits for most, and those left for other work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Plan {
    pub(super) division: Division,
    pub(super) cores: usize,
    pub(super) lps: u32,
    /// For the thread that runs the render phases.
    pub(super) phases: u64,
    /// For the thread that submits to the GPU.
    pub(super) render: u64,
    pub(super) background: u64,
}

impl Plan {
    /// `None` if there are too few cores or nothing tells them apart.
    pub(super) fn of(cores: &[Core], allowed: u64) -> Option<Self> {
        let usable = within(cores, allowed);
        if usable.len() < MIN_CORES {
            return None;
        }
        let (division, critical, background) = if fastest_of_several(cores).is_some() {
            let topology = HybridTopology::of(cores, allowed)?;
            if topology.p_cores < 2 {
                return None;
            }
            let p_cores = within(&usable, topology.p_mask);
            let background = topology.tier_mask(HybridTier::TierC);
            (Division::Hybrid, p_cores, background)
        } else {
            let first = usable[0].cache?;
            if usable.iter().any(|core| core.cache.is_none()) {
                return None;
            }
            if usable.iter().any(|core| core.cache != Some(first)) {
                let best = Some(best_cache(&usable, 4)?);
                let (best, others): (Vec<Core>, Vec<Core>) =
                    usable.iter().copied().partition(|core| core.cache == best);
                (Division::MultiCcd, best, all_lps(&others))
            } else {
                let background = second_threads(&usable)?;
                let mut critical = usable.clone();
                critical.retain(|core| core.lps & background == 0);
                (Division::SingleCcdSmt, critical, background)
            }
        };
        // The two threads alternate, so that they never share a core.
        let every_other = |begin| {
            critical
                .iter()
                .skip(begin)
                .step_by(2)
                .fold(0, |lps, core| lps | core.first_lp())
        };
        Some(Self {
            division,
            cores: usable.len(),
            lps: all_lps(&usable).count_ones(),
            phases: every_other(0),
            render: every_other(1),
            background,
        })
    }
}

/// The second threads of the last two cores that have any, other than the first two cores. If only
/// those two have any, the last two cores. `None` if no core has any.
fn second_threads(cores: &[Core]) -> Option<u64> {
    let has_second = |core: &&Core| core.lps.count_ones() >= 2;
    cores.iter().find(has_second)?;
    let others = &cores[2..];
    let second = others
        .iter()
        .rev()
        .filter(has_second)
        .take(2)
        .fold(0, |lps, core| lps | core.lps & !core.first_lp());
    Some(if second != 0 {
        second
    } else {
        all_lps(others.iter().rev().take(2))
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    fn mask(lps: impl IntoIterator<Item = u8>) -> u64 {
        lps.into_iter().fold(0, |bit_mask, lp| bit_mask | 1 << lp)
    }

    /// `count` cores of `threads` processors each, from processor `first` on.
    pub fn row(class: u8, first: u32, total: u32, threads: u32) -> Vec<(u8, u64)> {
        (0..total)
            .map(|index| (class, ((1 << threads) - 1) << (first + index * threads)))
            .collect()
    }

    /// The Core Ultra 9 185H: 6 P-cores with two threads at 0-1 and 10-19, 8 E-cores at 2-9, and
    /// 2 low-power cores at 20-21 outside the L3.
    pub fn ultra_185h() -> (Vec<(u8, u64)>, Vec<(u64, u64)>) {
        let cores = [
            row(1, 0, 1, 2),
            row(0, 2, 8, 1),
            row(1, 10, 5, 2),
            row(0, 20, 2, 1),
        ];
        (cores.concat(), vec![(24 * MIB, (1 << 20) - 1)])
    }

    fn plan(cores: &[(u8, u64)], caches: &[(u64, u64)], allowed: u64) -> Option<Plan> {
        Plan::of(&join(cores, caches)?, allowed)
    }

    fn check(
        chosen_plan: Option<Plan>,
        division: Division,
        phases: &[u8],
        render: &[u8],
        remainder: u64,
    ) {
        let chosen_plan = chosen_plan.unwrap();
        assert_eq!(chosen_plan.division, division);
        assert_eq!(chosen_plan.phases, mask(phases.iter().copied()));
        assert_eq!(chosen_plan.render, mask(render.iter().copied()));
        assert_eq!(chosen_plan.background, remainder);
    }

    #[test]
    fn one_ccd_keeps_the_last_second_threads_for_the_rest() {
        let eight = plan(&row(0, 0, 8, 2), &[(96 * MIB, 0xFFFF)], u64::MAX);
        assert_eq!(
            eight.map(|chosen_plan| (chosen_plan.cores, chosen_plan.lps)),
            Some((8, 16))
        );
        let remainder = mask([13, 15]);
        check(
            eight,
            Division::SingleCcdSmt,
            &[0, 4, 8],
            &[2, 6, 10],
            remainder,
        );
        let six = plan(&row(0, 0, 6, 2), &[(32 * MIB, 0xFFF)], u64::MAX);
        check(six, Division::SingleCcdSmt, &[0, 4], &[2, 6], mask([9, 11]));
        // Only the first two cores have both threads here.
        let single = plan(&row(0, 0, 6, 2), &[(32 * MIB, 0xFFF)], 0b0101_0101_1111);
        check(
            single,
            Division::SingleCcdSmt,
            &[0, 4],
            &[2, 6],
            mask([8, 10]),
        );
    }

    #[test]
    fn several_ccds_give_the_frame_the_one_with_the_best_cache() {
        const LOW: u64 = 0xFFFF;
        const HIGH: u64 = 0xFFFF_0000;
        let cores = row(0, 0, 16, 2);
        let equal = plan(&cores, &[(32 * MIB, LOW), (32 * MIB, HIGH)], u64::MAX);
        check(
            equal,
            Division::MultiCcd,
            &[0, 4, 8, 12],
            &[2, 6, 10, 14],
            HIGH,
        );
        let second = plan(&cores, &[(32 * MIB, LOW), (96 * MIB, HIGH)], u64::MAX);
        check(
            second,
            Division::MultiCcd,
            &[16, 20, 24, 28],
            &[18, 22, 26, 30],
            LOW,
        );

        // The better one has too few cores left for this process.
        let cores = row(0, 0, 12, 2);
        let caches = [(96 * MIB, 0xFFF), (32 * MIB, 0xFFF000)];
        let limited = plan(&cores, &caches, 0xFF_F003);
        check(
            limited,
            Division::MultiCcd,
            &[12, 16, 20],
            &[14, 18, 22],
            0b11,
        );
        assert_eq!(plan(&cores, &caches, 0x3_F03F), None);
    }

    #[test]
    fn hybrids_give_the_frame_the_p_cores_and_the_rest_the_e_cores() {
        let everything = (1 << 24) - 1;
        let raptor = [row(1, 0, 8, 2), row(0, 16, 8, 1)].concat();
        let caches = [(36 * MIB, everything)];
        let remainder = mask(16..24);
        let of_raptor = plan(&raptor, &caches, u64::MAX);
        check(
            of_raptor,
            Division::Hybrid,
            &[0, 4, 8, 12],
            &[2, 6, 10, 14],
            remainder,
        );
        let two_p = [&raptor[..2], &raptor[8..]].concat();
        check(
            plan(&two_p, &caches, u64::MAX),
            Division::Hybrid,
            &[0],
            &[2],
            remainder,
        );
        let arrow = [row(1, 0, 8, 1), row(0, 8, 16, 1)].concat();
        let of_arrow = plan(&arrow, &caches, u64::MAX);
        check(
            of_arrow,
            Division::Hybrid,
            &[0, 2, 4, 6],
            &[1, 3, 5, 7],
            mask(8..24),
        );

        // The larger L3 has only one P-core, so the other serves the frame.
        let split = [row(1, 0, 4, 2), row(0, 8, 2, 1)].concat();
        let caches = [(64 * MIB, 0b11), (32 * MIB, 0x3FC)];
        check(
            plan(&split, &caches, u64::MAX),
            Division::Hybrid,
            &[2, 6],
            &[4],
            mask(2..10),
        );
    }

    #[test]
    fn kinds_are_those_of_the_whole_processor() {
        let (cores, caches) = ultra_185h();
        let of = |allowed| HybridTopology::from_masks(&cores, &caches, allowed).unwrap();
        let everything = of(u64::MAX);
        let (p, ring, lpe) = (mask([0, 1]) | mask(10..20), mask(2..10), mask([20, 21]));
        assert_eq!(
            everything,
            HybridTopology {
                is_hybrid: true,
                p_cores: 6,
                p_mask: p,
                ring_e_mask: ring,
                lpe_mask: lpe,
                p_l3_mask: p | ring,
            }
        );
        assert_eq!(everything.tier_mask(HybridTier::TierA), p | ring);
        assert_eq!(everything.tier_mask(HybridTier::TierB), p | ring);
        assert_eq!(everything.tier_mask(HybridTier::TierC), ring);
        let entire = plan(&cores, &caches, u64::MAX);
        check(entire, Division::Hybrid, &[0, 12, 16], &[10, 14, 18], ring);

        for (allowed, left) in [(ring | lpe, ring), (lpe, 0)] {
            let limited = of(allowed);
            assert!(limited.is_hybrid);
            assert_eq!((limited.p_cores, limited.p_mask), (0, 0));
            assert_eq!((limited.ring_e_mask, limited.lpe_mask), (left, lpe));
            for tier in [HybridTier::TierA, HybridTier::TierB, HybridTier::TierC] {
                assert_eq!(limited.tier_mask(tier), left);
            }
            assert_eq!(plan(&cores, &caches, allowed), None);
        }
    }

    #[test]
    fn low_power_cores_are_in_no_tier() {
        let cores = [row(1, 0, 2, 2), row(0, 4, 4, 1)].concat();
        let caches = [(24 * MIB, 0xF)];
        let topology = HybridTopology::from_masks(&cores, &caches, 0xFF).unwrap();
        assert_eq!((topology.ring_e_mask, topology.lpe_mask), (0, 0xF0));
        for tier in [HybridTier::TierA, HybridTier::TierB, HybridTier::TierC] {
            assert_eq!(topology.tier_mask(tier), 0xF);
        }
        check(
            plan(&cores, &caches, 0xFF),
            Division::Hybrid,
            &[0],
            &[2],
            0xF,
        );
    }

    #[test]
    fn wide_hybrids_keep_the_frame_on_the_p_cores() {
        const ALL: u64 = 0xFF_FFFF;
        // 8 P-cores have 16 processors only with two threads each.
        for (threads, tier_a) in [(2, 0xFFFF), (1, ALL)] {
            let p = 8 * threads;
            let cores = [row(1, 0, 8, threads), row(0, p, 24 - p, 1)].concat();
            let topology = HybridTopology::from_masks(&cores, &[(36 * MIB, ALL)], ALL).unwrap();
            assert_eq!(topology.tier_mask(HybridTier::TierA), tier_a);
        }
    }

    #[test]
    fn uniform_processors_have_only_p_cores() {
        for (cores, caches) in [
            (row(0, 0, 8, 2), vec![(96 * MIB, 0xFFFF)]),
            (
                row(0, 0, 16, 2),
                vec![(96 * MIB, 0xFFFF), (32 * MIB, 0xFFFF_0000)],
            ),
        ] {
            let topology = HybridTopology::from_masks(&cores, &caches, u64::MAX).unwrap();
            let everything = all_lps(&join(&cores, &caches).unwrap());
            assert!(!topology.is_hybrid);
            assert_eq!(topology.p_cores, cores.len());
            assert_eq!(
                (topology.p_mask, topology.p_l3_mask),
                (everything, everything)
            );
            assert_eq!(topology.ring_e_mask | topology.lpe_mask, 0);
        }
    }

    #[test]
    fn small_and_flat_processors_are_not_divided() {
        assert_eq!(plan(&row(0, 0, 4, 1), &[(8 * MIB, 0xF)], u64::MAX), None);
        assert_eq!(plan(&row(0, 0, 4, 2), &[(16 * MIB, 0xFF)], u64::MAX), None);
        assert_eq!(plan(&row(0, 0, 8, 1), &[(32 * MIB, 0xFF)], u64::MAX), None);
        // Without any L3, or with one only some of the cores have.
        assert_eq!(plan(&row(0, 0, 8, 2), &[], u64::MAX), None);
        assert_eq!(plan(&row(0, 0, 8, 2), &[(0, 0xFFFF)], u64::MAX), None);
        assert_eq!(plan(&row(0, 0, 8, 2), &[(32 * MIB, 0xFF)], u64::MAX), None);
    }

    #[test]
    fn descriptions_that_contradict_themselves_are_refused() {
        let cores = row(0, 0, 16, 2);
        let rejected = |cores: &[(u8, u64)], caches: &[(u64, u64)]| join(cores, caches).is_none();
        assert!(!rejected(
            &cores,
            &[(96, 0xFFFF), (32, 0xFFFF_0000), (32, 0xFFFF_0000)]
        ));
        assert!(rejected(&cores, &[(96, 0x5555_5555)]), "half of each core");
        assert!(
            rejected(&cores, &[(96, 0x3_FFFF), (32, 0xFFFF_0000)]),
            "overlapping caches"
        );
        assert!(
            rejected(&cores, &[(96, 0xFFFF), (32, 0xFFFF)]),
            "one cache with two sizes"
        );
        assert!(
            rejected(&[(0, 0b0011), (0, 0b0110)], &[(32, 0xF)]),
            "overlapping cores"
        );
        assert!(
            rejected(&[(0, 0)], &[(32, 0xF)]),
            "a core without processors"
        );
        // P-cores have to share an L3.
        let no_l3 = [row(1, 0, 2, 2), row(0, 4, 2, 1)].concat();
        assert_eq!(HybridTopology::from_masks(&no_l3, &[(8, 0x30)], 0x3F), None);
    }
}
