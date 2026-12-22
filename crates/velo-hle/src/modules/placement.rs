//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache, or
//! cores of a faster class.
//!
//! `VELO_CORES` says what is done:
//! - `fast`, the default: when the host can supply a preferred subset of at
//!   least fourteen logical processors, the title's threads and the layer's
//!   frame threads are bound to it. The title's masks are not passed on: the
//!   host's scheduler spreads those threads over those cores. Every other
//!   thread runs on all the processors the process was started with, so
//!   that compiles and writes do not take processors from the title's
//!   threads while the others idle: the layer's pipeline workers, its
//!   writers and watchers, the emulated console units (storage, XMA), and
//!   the host libraries' threads (the host D3D12's, the card driver's, the
//!   host's thread pool). The process itself is not bound: a thread's mask
//!   must lie inside its process's. A new thread starts with its process's
//!   mask, not its creator's (on Windows; Wine's server does the same), so
//!   each thread is bound by itself, before it runs anything of its own:
//!   - the title's main thread first thing (`spawn_main`'s start, [`title_thread`]);
//!   - every thread a title image creates: the title's `CreateThread` is
//!     this module's, which creates it suspended and binds it ([`CreateThread`]);
//!   - the layer's threads that run title code (the task queues' workers,
//!     delayed deliveries and completions, input callbacks, suspend
//!     routines) as each starts ([`title_thread`]);
//!   - the layer's frame threads as each starts (`velo_gpu::on_frame_thread`).
//!
//!   With an active placement plan, the video library's
//!   [`SetThreadAffinityMask`] calls report the existing placement. Where
//!   fast mode leaves threads unbound, those calls reach Windows.
//!
//!   A thread the card driver starts from the host's own side under Proton
//!   is not a Windows thread: it takes its creator's mask (Linux), which is
//!   all of the process's processors unless a bound thread created it.
//! - `tiers`: opt in to soft CPU-set tiers on hybrid hosts. Frame-critical
//!   threads use Tier A, other title threads use Tier B, and Tier C leaves
//!   room for background work. The tier masks exclude L3-less LP-E cores.
//!   On homogeneous hosts, use the same placement as `fast`.
//! - `title`: the process is not bound, and a mask of console processors is
//!   translated: each console processor is one host core, taken in the
//!   host's order, and the thread may run on every hardware thread of the
//!   cores its mask names. (The call as it was put the five recording
//!   threads on two cores and a half on Windows, which numbers a core's two
//!   hardware threads next to each other: the other hardware thread of a
//!   recording thread's core busy for 76 to 84% of its running time, kernel
//!   traces.) A host that cannot give each console processor
//!   a core of its own gets no placement.
//! - `free`: nothing is bound and no mask is passed on.
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::runtime;
use std::array;
use std::collections::HashMap;
use std::env;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::Once;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};
use velo_core::thread_policy;

use velo_core::thread_policy::{
    CpuVendor, HybridTier, HybridTopology, PlacementOutcome, apply_soft_cpuset_mask_to_thread,
    cpu_vendor,
};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// Why the host has no core for each console processor.
#[derive(Clone, Copy)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut length = 0u32;
    describe(relation, ptr::null_mut(), &mut length);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut data_words = vec![0u64; (length as usize).div_ceil(8)];
    if length == 0 || describe(relation, data_words.as_mut_ptr().cast(), &mut length) == 0 {
        return None;
    }
    let raw_bytes: Vec<u8> = data_words
        .iter()
        .flat_map(|this_word| this_word.to_le_bytes())
        .take(length as usize)
        .collect();
    let mut entries = Vec::new();
    let mut location = 0;
    while location + 8 <= raw_bytes.len() {
        let size = word(&raw_bytes, location + 4, 4) as usize;
        if size < 8 || location + size > raw_bytes.len() {
            return None;
        }
        if word(&raw_bytes, location, 4) as u32 == relation {
            entries.push(raw_bytes[location..location + size].to_vec());
        }
        location += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(raw_bytes: &[u8], location: usize, number: usize) -> u64 {
    raw_bytes[location..location + number]
        .iter()
        .rev()
        .fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    let mut located = Vec::new();
    for record in described(CORE).ok_or(NoCores::NotTold)? {
        if record.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&record, 30, 2) != 1 || word(&record, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        located.push((record[9], word(&record, 32, 8)));
    }
    Ok(located)
}

/// The processors under the largest L3 cache(s), restricted to the fastest core class.
///
/// On symmetric multi-CCD CPUs, equally sized L3 domains would otherwise be
/// unioned and disable `fast` placement. Pick the lowest-numbered domain only
/// when it can provide all console processors; otherwise preserve the union.
fn largest_cache_mask(caches: &[(u64, u64)], fast: u64) -> u64 {
    let largest = caches
        .iter()
        .filter(|(_, bit_mask)| *bit_mask & fast != 0)
        .map(|(size, _)| *size)
        .max();
    let Some(largest) = largest else {
        return 0;
    };
    let mut masks: Vec<u64> = caches
        .iter()
        .filter(|(size, bit_mask)| *size == largest && *bit_mask & fast != 0)
        .map(|(_, bit_mask)| *bit_mask & fast)
        .collect();
    masks.sort_unstable();
    masks.dedup();
    masks.sort_unstable_by_key(|bit_mask| bit_mask.trailing_zeros());
    if masks.len() > 1
        && let Some(bit_mask) = masks
            .iter()
            .copied()
            .find(|bit_mask| bit_mask.count_ones() >= CONSOLE_PROCESSORS as u32)
    {
        return bit_mask;
    }
    masks
        .into_iter()
        .fold(0, |everything, bit_mask| everything | bit_mask)
}

/// The host's better cores, as a mask of their processors: of its cores of
/// the fastest class, those under the largest third-level cache where cache
/// sizes differ, or one sufficiently large domain when equal-sized L3 caches
/// span multiple CCDs; otherwise all of that class. `None` where the host
/// does not describe its cores or has several processor groups.
fn l3_caches() -> Vec<(u64, u64)> {
    /// A cache's entry: level at 8, size at 12, GroupCount at 38, mask at 40,
    /// and group at 48.
    const ENTRY: usize = 56;
    described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter_map(|record| {
            if record.len() < ENTRY || record[8] != 3 {
                return None;
            }
            let group_count = word(record, 38, 2) as usize;
            let needed = 40usize.checked_add(16usize.checked_mul(group_count.max(1))?)?;
            if record.len() < needed || group_count > 1 || word(record, 48, 2) != 0 {
                return None;
            }
            let bit_mask = word(record, 40, 8);
            (bit_mask != 0).then_some((word(record, 12, 4), bit_mask))
        })
        .collect()
}

fn better_from(cores: &[(u8, u64)], caches: &[(u64, u64)]) -> Option<u64> {
    let fastest = cores.iter().map(|core| core.0).max()?;
    let fast = cores
        .iter()
        .filter(|core| core.0 == fastest)
        .fold(0, |everything, core| everything | core.1);
    let fast_caches: Vec<(u64, u64)> = caches
        .iter()
        .copied()
        .filter(|cache| cache.1 & fast != 0)
        .collect();
    let under = largest_cache_mask(&fast_caches, fast);
    Some(if under & fast != 0 {
        under & fast
    } else {
        fast
    })
}

fn better() -> Option<u64> {
    let cores = classed_cores().ok()?;
    let caches = l3_caches();
    better_from(&cores, &caches)
}

/// Active thread placement strategy chosen once in [`Mode::Auto`], [`Mode::Fast`],
/// [`Mode::NoLpe`], or [`Mode::Tiers`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlacementPlan {
    /// Hard affinity via `SetThreadAffinityMask` when the preferred mask
    /// has at least fourteen allowed LPs and is a strict subset of `allowed`.
    HardAffinity(u64),
    /// Soft LP-E exclusion via `SetThreadSelectedCpuSets` on 3-tier hybrid CPUs
    /// (`Core Ultra 185H` / `285H` / Lunar Lake). Allows `P | RingE` and
    /// excludes L3-less SoC `lpe_mask` ONLY — never uses hard affinity.
    NoLpe {
        non_lpe_mask: u64,
        lpe_mask: u64,
        p_count: usize,
        ring_e_count: usize,
        lpe_count: usize,
    },
    /// Soft 3-tier `SetThreadSelectedCpuSets` on hybrid CPUs with a useful
    /// partition. Tier A = full P-cores when there are at least 16 P LPs,
    /// otherwise P + Ring E to leave room for the synchronous job pool.
    /// Tier B = P + Ring E, Tier C = Ring E (or P + Ring E when `< 4` Ring E).
    /// L3-less SoC LP-E cores are NEVER included in any tier.
    HybridSoft {
        tier_a: u64,
        tier_b: u64,
        tier_c: u64,
        ring_e_mask: u64,
        lpe_mask: u64,
        p_count: usize,
        ring_e_count: usize,
        lpe_count: usize,
    },
    /// Homogeneous single-domain CPU (e.g. Ryzen 7 9800X3D), 2-tier Intel
    /// hybrid default (`free`), or unsupported topology.
    None,
}

fn cores_are_hybrid(cores: &[(u8, u64)]) -> bool {
    cores
        .first()
        .is_some_and(|first| cores.iter().any(|core| core.0 != first.0))
}

#[cfg(test)]
fn choose_placement_plan_for_vendor(
    mode: Mode,
    vendor: CpuVendor,
    cores: &[(u8, u64)],
    caches: &[(u64, u64)],
    allowed: u64,
) -> PlacementPlan {
    let topology = matches!(mode, Mode::Auto | Mode::NoLpe | Mode::Tiers)
        .then(|| HybridTopology::from_masks(cores, caches, allowed))
        .flatten();
    placement_for_topology(mode, vendor, topology.as_ref(), cores, caches, allowed)
}

#[cfg(test)]
fn choose_placement_plan(
    chosen_mode: Mode,
    cores: &[(u8, u64)],
    caches: &[(u64, u64)],
    allowed: u64,
) -> PlacementPlan {
    let vendor = if cores_are_hybrid(cores) {
        CpuVendor::Intel
    } else {
        CpuVendor::Amd
    };
    choose_placement_plan_for_vendor(chosen_mode, vendor, cores, caches, allowed)
}

fn no_lpe_plan(topo: &HybridTopology, allowed: u64) -> PlacementPlan {
    if topo.lpe_mask == 0 {
        return PlacementPlan::None;
    }
    let non_lpe_mask = topo.p_l3_mask & allowed;
    let lpe_mask = topo.lpe_mask & allowed;
    if non_lpe_mask != 0 && lpe_mask != 0 && non_lpe_mask != allowed {
        return PlacementPlan::NoLpe {
            non_lpe_mask,
            lpe_mask,
            p_count: topo.p_mask.count_ones() as usize,
            ring_e_count: topo.ring_e_mask.count_ones() as usize,
            lpe_count: topo.lpe_mask.count_ones() as usize,
        };
    }
    PlacementPlan::None
}

fn leaves_the_console_its_processors(topo: &HybridTopology, allowed: u64) -> bool {
    topo.ring_e_mask != 0 && (topo.p_l3_mask & allowed).count_ones() >= CONSOLE_PROCESSORS as u32
}

fn placement_for_topology(
    chosen_mode: Mode,
    vendor: CpuVendor,
    topology: Option<&HybridTopology>,
    cores: &[(u8, u64)],
    caches: &[(u64, u64)],
    allowed: u64,
) -> PlacementPlan {
    match chosen_mode {
        Mode::Free | Mode::Title | Mode::Spread => return PlacementPlan::None,
        Mode::NoLpe => {
            if let Some(topo) = topology.filter(|topo| topo.is_hybrid && topo.lpe_mask != 0) {
                return no_lpe_plan(topo, allowed);
            }
            return PlacementPlan::None;
        }
        Mode::Auto => {
            // Intel hybrid CPUs never default to HardAffinity (which starves
            // non-HT Arrow Lake and direct/3rd-party launches on 8P hybrids):
            // 3-tier Core Ultra (lpe_count > 0) defaults to soft `no-lpe`,
            // while 2-tier 12th-14th gen / Arrow Lake desktop defaults to `free`.
            // AMD Zen (uniform & dual-CCD X3D) and non-hybrid CPUs keep exact
            // `fast` placement unchanged.
            if vendor == CpuVendor::Intel && cores_are_hybrid(cores) {
                if let Some(topo) = topology.filter(|topo| {
                    topo.is_hybrid
                        && topo.lpe_mask != 0
                        && leaves_the_console_its_processors(topo, allowed)
                }) {
                    return no_lpe_plan(topo, allowed);
                }
                return PlacementPlan::None;
            }
        }
        Mode::Tiers => {
            if let Some(topo) = topology.filter(|topo| topo.is_hybrid) {
                return hybrid_plan(topo, allowed);
            }

            // Tiers requires a valid hybrid topology before placing hybrid threads.
            if cores_are_hybrid(cores) {
                return PlacementPlan::None;
            }
        }
        Mode::Fast => {}
    }

    let Some(better_mask) = better_from(cores, caches) else {
        return PlacementPlan::None;
    };
    let desired = better_mask & allowed;
    if desired != allowed && desired.count_ones() >= CONSOLE_PROCESSORS as u32 {
        return PlacementPlan::HardAffinity(desired);
    }
    PlacementPlan::None
}

fn hybrid_plan(topo: &HybridTopology, allowed: u64) -> PlacementPlan {
    let tier_a = topo.tier_mask(HybridTier::TierA);
    let tier_b = topo.tier_mask(HybridTier::TierB);
    let has_partition = tier_b != 0 && (tier_b != allowed || tier_a != tier_b);
    if has_partition {
        return PlacementPlan::HybridSoft {
            tier_a,
            tier_b,
            tier_c: topo.tier_mask(HybridTier::TierC),
            ring_e_mask: topo.ring_e_mask,
            lpe_mask: topo.lpe_mask,
            p_count: topo.p_mask.count_ones() as usize,
            ring_e_count: topo.ring_e_mask.count_ones() as usize,
            lpe_count: topo.lpe_mask.count_ones() as usize,
        };
    }
    PlacementPlan::None
}

/// What `VELO_CORES` asks for (the module's text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Unset `VELO_CORES`: Intel hybrids default to `no-lpe` (when `lpe_count > 0`)
    /// or `free` (2-tier); AMD Zen and non-hybrid CPUs use `fast`.
    Auto,
    Fast,
    NoLpe,
    Tiers,
    Title,
    Spread,
    Free,
}

fn parse_mode(contents: Option<&str>) -> Mode {
    match contents.map(str::trim) {
        None | Some("") => Mode::Auto,
        Some("fast") => Mode::Fast,
        Some("no-lpe" | "nolpe" | "no_lpe") => Mode::NoLpe,
        Some("tiers") => Mode::Tiers,
        Some("title") => Mode::Title,
        Some("spread") => Mode::Spread,
        Some("free") => Mode::Free,
        Some(other) => {
            tracing::warn!(
                "thread placement: unknown VELO_CORES={other}; expected fast, no-lpe, tiers, title, spread or free; using auto"
            );
            Mode::Auto
        }
    }
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let chosen_mode = parse_mode(env::var("VELO_CORES").ok().as_deref());
        if chosen_mode == Mode::Free {
            tracing::info!("thread placement: VELO_CORES=free; nothing is bound");
        }
        chosen_mode
    })
}

/// Reads the mode and registers placement for the layer's frame threads.
/// Called once, before any title code runs.
pub fn start() {
    velo_gpu::on_frame_thread(frame_thread);
    #[cfg(feature = "diagnostics")]
    if binds_frame_threads() {
        velo_gpu::on_report(report);
    }
    boost_start();
}

fn binds_frame_threads() -> bool {
    placement_plan() != PlacementPlan::None || dpc_shield_mask().is_some()
}

const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;
const RAISED_FRAME_THREADS: [&str; 2] = ["velo-relay", "velo-land"];

fn raised_frame_thread_priority(name: Option<&str>, current: i32) -> Option<i32> {
    let named = name.is_some_and(|name| RAISED_FRAME_THREADS.contains(&name));
    (named && current != THREAD_PRIORITY_ERROR_RETURN && current < THREAD_PRIORITY_ABOVE_NORMAL)
        .then_some(THREAD_PRIORITY_ABOVE_NORMAL)
}

fn raise_relay_and_land(thread: *mut c_void) {
    let get = host!("kernel32.dll", "GetThreadPriority": extern "system" fn(*mut c_void) -> i32);
    let Some(priority) = raised_frame_thread_priority(std::thread::current().name(), get(thread))
    else {
        return;
    };
    let set =
        host!("kernel32.dll", "SetThreadPriority": extern "system" fn(*mut c_void, i32) -> i32);
    if set(thread, priority) == 0 {
        tracing::warn!(
            thread = std::thread::current().name(),
            error = %std::io::Error::last_os_error(),
            "thread placement: could not raise a submission thread to ABOVE_NORMAL"
        );
    }
}

/// Active placement plan for [`Mode::Auto`], [`Mode::Fast`], [`Mode::NoLpe`],
/// or [`Mode::Tiers`].
fn placement_plan() -> PlacementPlan {
    static PLAN: OnceLock<PlacementPlan> = OnceLock::new();
    *PLAN.get_or_init(|| match mode() {
        chosen_mode @ (Mode::Auto | Mode::Fast | Mode::NoLpe | Mode::Tiers) => {
            chosen_plan(chosen_mode)
        }
        Mode::Title | Mode::Spread | Mode::Free => PlacementPlan::None,
    })
}

/// Short human-readable label for the active placement mode (startup telemetry).
#[must_use]
pub fn active_placement_mode() -> &'static str {
    match (mode(), placement_plan()) {
        (Mode::Free, _) => "free",
        (Mode::Title, _) => "title",
        (Mode::Spread, _) => "spread",
        (Mode::Auto, PlacementPlan::NoLpe { .. }) => "auto(no-lpe)",
        (Mode::Auto, PlacementPlan::HardAffinity(_)) => "auto(hard-affinity)",
        (Mode::Auto, PlacementPlan::None) => "auto(free)",
        (Mode::Auto, PlacementPlan::HybridSoft { .. }) => "auto(tiers)",
        (Mode::Fast, PlacementPlan::HardAffinity(_)) => "fast(hard-affinity)",
        (Mode::Fast, _) => "fast(unbound)",
        (Mode::NoLpe, PlacementPlan::NoLpe { .. }) => "no-lpe",
        (Mode::NoLpe, _) => "no-lpe(unbound)",
        (Mode::Tiers, PlacementPlan::HybridSoft { .. }) => "tiers(hybrid-soft)",
        (Mode::Tiers, PlacementPlan::HardAffinity(_)) => "tiers(hard-affinity)",
        (Mode::Tiers, _) => "tiers(unbound)",
    }
}

/// The processor mask shared by title-main and recording threads. On a
/// 9950X3D the process mask can span both CCDs while these threads share
/// only the V-Cache CCD.
pub(crate) fn critical_title_mask(process_mask: usize) -> usize {
    let preferred = match placement_plan() {
        PlacementPlan::HardAffinity(bit_mask) => bit_mask,
        PlacementPlan::NoLpe { non_lpe_mask, .. } => non_lpe_mask,
        PlacementPlan::HybridSoft { tier_a, .. } => tier_a,
        PlacementPlan::None => process_mask as u64,
    };
    process_mask & preferred as usize
}

fn chosen_plan(mode: Mode) -> PlacementPlan {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!(
            "thread placement: the host would not say the process's processors; nothing is bound"
        );
        return PlacementPlan::None;
    }
    let Ok(cores) = classed_cores() else {
        tracing::info!(
            "thread placement: the host does not describe its cores in one group; nothing is bound"
        );
        return PlacementPlan::None;
    };
    let caches = l3_caches();
    let topology = if matches!(mode, Mode::Auto | Mode::NoLpe | Mode::Tiers) {
        thread_policy::hybrid_topology()
            .cloned()
            .or_else(|| HybridTopology::from_masks(&cores, &caches, allowed as u64))
    } else {
        None
    };
    let plan = placement_for_topology(
        mode,
        cpu_vendor(),
        topology.as_ref(),
        &cores,
        &caches,
        allowed as u64,
    );
    match plan {
        PlacementPlan::HardAffinity(wanted) => {
            tracing::info!(
                bound = listed(wanted),
                free = listed(allowed as u64),
                "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
                 as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the host \
                 libraries' threads) runs on all of the process's processors"
            );
        }
        PlacementPlan::NoLpe {
            non_lpe_mask,
            lpe_mask,
            p_count,
            ring_e_count,
            lpe_count,
        } => {
            tracing::info!(
                non_lpe = listed(non_lpe_mask),
                lpe_excluded = listed(lpe_mask),
                "thread placement: soft LP-E exclusion active (P={p_count}, RingE={ring_e_count}, LPE={lpe_count} excluded)"
            );
        }
        PlacementPlan::HybridSoft {
            tier_a,
            tier_b,
            tier_c,
            ring_e_mask,
            lpe_mask,
            p_count,
            ring_e_count,
            lpe_count,
        } => {
            tracing::info!(
                tier_a = listed(tier_a),
                tier_b = listed(tier_b),
                tier_c = listed(tier_c),
                ring_e = listed(ring_e_mask),
                lpe_excluded = listed(lpe_mask),
                "thread placement: hybrid CPU sets active (P={p_count}, RingE={ring_e_count}, LPE={lpe_count} excluded)"
            );
        }
        PlacementPlan::None => {
            tracing::info!(
                processors = listed(allowed as u64),
                "thread placement: no automatic binding on this topology"
            );
        }
    }
    plan
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
}

/// Threads bound so far: the title's, the layer's frame threads; and binds
/// the host refused.
static BOUND_THREADS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Binds `thread` according to [`placement_plan`] for the given [`HybridTier`].
fn bind_tier(thread: *mut c_void, side: Side, tier: HybridTier) {
    match placement_plan() {
        PlacementPlan::HardAffinity(bit_mask) => {
            let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
            if set(thread, bit_mask as usize) == 0 {
                if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
                    tracing::warn!(
                        error = %std::io::Error::last_os_error(),
                        "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
                    );
                }
                return;
            }
            BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
        }
        PlacementPlan::NoLpe { non_lpe_mask, .. } => {
            if non_lpe_mask == 0 {
                return;
            }
            let label = match side {
                Side::Title => "title-no-lpe",
                Side::Layer => "frame-no-lpe",
            };
            match apply_soft_cpuset_mask_to_thread(thread, label, non_lpe_mask, true) {
                PlacementOutcome::Applied => {
                    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
                }
                PlacementOutcome::TemporarilyIneligible => {}
                PlacementOutcome::Unsupported | PlacementOutcome::ApiError => {
                    if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
                        tracing::warn!(
                            error = %std::io::Error::last_os_error(),
                            "thread placement: SetThreadSelectedCpuSets unavailable for no-lpe; leaving OS default"
                        );
                    }
                }
            }
        }
        PlacementPlan::HybridSoft {
            tier_a,
            tier_b,
            tier_c,
            ..
        } => {
            let bit_mask = match tier {
                HybridTier::TierA => tier_a,
                HybridTier::TierB => tier_b,
                HybridTier::TierC => tier_c,
            };
            if bit_mask == 0 {
                return;
            }
            let label = match (side, tier) {
                (Side::Title, HybridTier::TierA) => "title-tier-a",
                (Side::Title, HybridTier::TierB) => "title-tier-b",
                (Side::Title, HybridTier::TierC) => "title-tier-c",
                (Side::Layer, HybridTier::TierA) => "frame-tier-a",
                (Side::Layer, HybridTier::TierB) => "frame-tier-b",
                (Side::Layer, HybridTier::TierC) => "frame-tier-c",
            };
            match apply_soft_cpuset_mask_to_thread(thread, label, bit_mask, true) {
                PlacementOutcome::Applied => {
                    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
                }
                PlacementOutcome::TemporarilyIneligible => {
                    // Existing process/thread affinity or CPU-set restriction left no overlap;
                    // respect the restriction silently instead of widening it.
                }
                PlacementOutcome::Unsupported | PlacementOutcome::ApiError => {
                    if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
                        tracing::warn!(
                            error = %std::io::Error::last_os_error(),
                            "thread placement: SetThreadSelectedCpuSets unavailable for hybrid tier; leaving OS default"
                        );
                    }
                }
            }
        }
        PlacementPlan::None => {}
    }
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

/// Binds the calling thread, one that runs title code, where the title's
/// threads run (the module's text), and gives it the console's floating
/// point mode ([`console_float_mode`]). Called first by such a thread.
pub fn title_thread() {
    console_float_mode();
    bind_tier(current_thread(), Side::Title, HybridTier::TierA);
}

/// MXCSR's flush-to-zero (results) and denormals-are-zero (inputs) bits.
const FTZ_DAZ: u32 = 0x8000 | 0x0040;

/// Whether title threads get [`FTZ_DAZ`] (`VELO_DENORMALS`): unset, `flush`,
/// or `1` flush (default ON); `keep`, `0`, or `off` leave the host's mode.
fn flush_denormals() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let flush = env::var("VELO_DENORMALS")
            .ok()
            .is_none_or(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "keep" | "0" | "off"));
        if flush {
            tracing::info!("title threads: denormal floats flushed to zero as on the console (VELO_DENORMALS=flush)");
        }
        flush
    })
}

/// Sets flush-to-zero and denormals-are-zero on the calling thread, as the
/// console runs title code. Prevents 10-100x x86 microcode denormal stalls
/// in decaying reverb/filter tails and audio/physics math.
pub fn console_float_mode() {
    if flush_denormals() {
        set_ftz_daz();
    }
}

/// [`FTZ_DAZ`] on for the calling thread.
fn set_ftz_daz() {
    #[cfg(target_arch = "x86_64")]
    {
        let mut csr = 0u32;
        // SAFETY: reads and writes this thread's SSE control word; only the
        // two denormal bits change.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack));
            csr |= FTZ_DAZ;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const csr, options(nostack));
        }
    }
}

/// A title thread's start routine and its parameter, for [`title_start`].
struct Start {
    start: extern "system" fn(*mut c_void) -> u32,
    parameter: *mut c_void,
}

/// Where a title image's new thread starts: the console's floating point
/// mode first, then the title's own start routine.
extern "system" fn title_start(begin: *mut c_void) -> u32 {
    // SAFETY: made by `CreateThread` below with `Box::into_raw`, for this
    // thread alone.
    let Start {
        start: begin,
        parameter,
    } = *unsafe { Box::from_raw(begin.cast::<Start>()) };
    console_float_mode();
    begin(parameter)
}

/// [`title_thread`] for a thread of the layer's that does a frame's work
/// (`velo_gpu::on_frame_thread`).
fn frame_thread() {
    let thread = current_thread();
    raise_relay_and_land(thread);
    if !binds_frame_threads() {
        return;
    }
    bind_tier(thread, Side::Layer, HybridTier::TierA);
    if let Some(bit_mask) = dpc_shield_mask() {
        apply_dpc_shield(thread, bit_mask);
    }
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    let now: [u64; 3] = array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|error| error.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: bound to the better cores so far: {} title threads, {} of the layer's frame threads; \
         {} binds refused",
        now[0],
        now[1],
        now[2]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;

/// Maps `CreateThread` handle -> real guest engine thread entry RVA (when started
/// via the title's trampoline at `title+0x2215ea0`) so `SetThreadPriority`
/// can fix console-vs-PC priority inversions.
static THREAD_ENTRY_RVA: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

fn record_thread_entry(
    thread: *mut c_void,
    begin: *const c_void,
    parameter: *mut c_void,
) -> Option<usize> {
    if thread.is_null() || parameter.is_null() {
        return None;
    }
    let base = runtime::main_image()?;
    if (begin as usize).wrapping_sub(base) != 0x221_5ea0 {
        return None;
    }
    // SAFETY: title's thread-start wrapper block `[real_fn, real_arg, handle]`.
    let real_fn = unsafe { (parameter as *const usize).read_unaligned() };
    let image_offset = real_fn.wrapping_sub(base);
    let mut thread_entry_rva = THREAD_ENTRY_RVA
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    thread_entry_rva
        .get_or_insert_with(HashMap::new)
        .insert(thread as usize, image_offset);
    Some(image_offset)
}

/// Maps a known title entry RVA to its hybrid 3-tier execution class:
/// Render and Subrender use the frame CPU set. SysDependency and the mixer
/// share a start address and are classified by their priority request.
fn hybrid_tier_for_title_rva(image_offset: Option<usize>) -> HybridTier {
    match image_offset {
        Some(0x43c_4140 | 0x23c_efb0 | 0x23c_efe0) => HybridTier::TierA,
        _ => HybridTier::TierB,
    }
}

use super::audio::scheduling::{self, TITLE_MIX_WORKER};

/// Preserve the title mixer's deadline priority by default. Boost recording
/// and render workers, and keep SysDependency jobs below them.
pub extern "system" fn SetThreadPriority(thread: *mut c_void, mut priority: i32) -> i32 {
    let set =
        host!("kernel32.dll", "SetThreadPriority": extern "system" fn(*mut c_void, i32) -> i32);
    let rva = THREAD_ENTRY_RVA
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .and_then(|thread_entry_rva| thread_entry_rva.get(&(thread as usize)).copied());
    if let Some(rva) = rva {
        let orig = priority;
        match rva {
            // Subrender recording workers (0 -> +2 HIGHEST)
            0x43c_4140 if priority < 2 => priority = 2,
            // Render thread (+1 -> +2 HIGHEST); `0x23cefb0` tail-calls `0x23cefe0`.
            0x23c_efb0 | 0x23c_efe0 if priority < 2 => priority = 2,
            TITLE_MIX_WORKER if priority == 15 => {
                use velo_core::thread_policy::{AudioThread, place_audio_thread};
                if let Some(policy) = scheduling::title_policy(rva, priority) {
                    place_audio_thread(thread, AudioThread::Mixer, "title audio mixer");
                    let result = set(thread, policy.priority);
                    scheduling::note_mixer(thread, policy, result != 0);
                    return result;
                }
            }
            // SysDependency job workers (+2 -> 0 NORMAL by default,
            // overridable via `VELO_JOB_PRIO`) so wake-boosted job workers
            // (8+1=9) stay strictly below Render & Subrender (+2 HIGHEST = 10)
            // while remaining above dstorage/pipelines (7) and BVH (6).
            TITLE_MIX_WORKER if priority == 2 => {
                if matches!(placement_plan(), PlacementPlan::HybridSoft { .. }) {
                    bind_tier(thread, Side::Title, HybridTier::TierA);
                }
                priority = env::var("VELO_JOB_PRIO")
                    .ok()
                    .and_then(|value| value.trim().parse::<i32>().ok())
                    .unwrap_or(0);
            }
            _ => {}
        }
        if matches!(rva, 0x23c_efb0 | 0x23c_efe0)
            && let Some(bit_mask) = dpc_shield_mask()
        {
            apply_dpc_shield(thread, bit_mask);
        }
        if priority != orig {
            tracing::info!(
                entry = format_args!("title+{rva:#x}"),
                from = orig,
                to = priority,
                "thread priority adjusted for PC scheduling"
            );
        }
    }
    set(thread, priority)
}

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended.
pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    begin: *const c_void,
    parameter: *mut c_void,
    flag_bits: u32,
    identifier: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    let orig_start = begin;
    let orig_parameter = parameter;
    // Wrap the title's start routine so each thread sets FTZ|DAZ before running.
    let (begin, parameter, wrapped) = if !begin.is_null() && flush_denormals() {
        // SAFETY: the title passes a thread start routine.
        let routine = unsafe {
            mem::transmute::<*const c_void, extern "system" fn(*mut c_void) -> u32>(begin)
        };
        let wrapped = Box::into_raw(Box::new(Start {
            start: routine,
            parameter,
        }));
        (
            title_start as *const c_void,
            wrapped.cast::<c_void>(),
            Some(wrapped),
        )
    } else {
        (begin, parameter, None)
    };
    let free_if_not_made = |thread: *mut c_void| {
        if thread.is_null()
            && let Some(wrapped) = wrapped
        {
            // SAFETY: no thread was made to take it.
            drop(unsafe { Box::from_raw(wrapped) });
        }
        thread
    };
    if placement_plan() == PlacementPlan::None {
        let thread = free_if_not_made(create(
            attributes, stack, begin, parameter, flag_bits, identifier,
        ));
        let _ = record_thread_entry(thread, orig_start, orig_parameter);
        return thread;
    }
    let thread = free_if_not_made(create(
        attributes,
        stack,
        begin,
        parameter,
        flag_bits | CREATE_SUSPENDED,
        identifier,
    ));
    if thread.is_null() {
        return thread;
    }
    let image_offset = record_thread_entry(thread, orig_start, orig_parameter);
    // The mixer and SysDependency share a startup RVA. Their priority request
    // identifies the role before we narrow the thread's inherited CPU sets.
    if image_offset != Some(TITLE_MIX_WORKER)
        || !matches!(placement_plan(), PlacementPlan::HybridSoft { .. })
    {
        bind_tier(thread, Side::Title, hybrid_tier_for_title_rva(image_offset));
    }
    if flag_bits & CREATE_SUSPENDED == 0 {
        host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
    }
    thread
}

/// A title image's mask for a thread. An active placement plan reports the
/// existing placement. Without a plan, the call goes to the host.
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    static SAID: Once = Once::new();
    match placement_plan() {
        PlacementPlan::HardAffinity(bound) => {
            SAID.call_once(|| {
                tracing::debug!(
                    asked = listed(mask as u64),
                    "thread placement: a title image places a thread with SetThreadAffinityMask; not passed on"
                )
            });
            bound as usize
        }
        PlacementPlan::NoLpe { .. } | PlacementPlan::HybridSoft { .. } => {
            SAID.call_once(|| {
                tracing::debug!(
                    asked = listed(mask as u64),
                    "thread placement: soft hybrid CPU sets active; title SetThreadAffinityMask not passed on"
                )
            });
            // Preserve Windows' previous hard affinity mask contract (and return 0
            // on an invalid handle) instead of synthesizing a soft tier mask.
            thread_policy::query_thread_hard_affinity(thread)
                .map_or(0, |previous| previous as usize)
        }
        PlacementPlan::None => {
            host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize)(
                thread, mask,
            )
        }
    }
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // (efficiency class, the core's processors)
    let located = classed_cores()?;
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = located
        .iter()
        .map(|core| core.0)
        .max()
        .ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = located
        .iter()
        .filter(|core| core.0 == fastest && core.1 != 0)
        .map(|core| core.1)
        .collect();
    masks.sort_unstable_by_key(|bit_mask| bit_mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(array::from_fn(|k| masks[k]))
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(bit_mask: u64) -> String {
    let mut texts: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if bit_mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && bit_mask >> n & 1 == 1 {
            n += 1;
        }
        texts.push(if n - 1 == first {
            format!("{first}")
        } else {
            format!("{first}-{}", n - 1)
        });
    }
    texts.join(", ")
}

/// What the layer does with a mask the title places a thread with, in
/// [`Mode::Title`].
enum Placed {
    /// A mask of console processors: these host processors.
    Host(u64),
    /// A mask of console processors on a host with no core for each: the
    /// thread is not placed.
    Dropped,
    /// Not console processors (no processor, or one past the console's:
    /// the title's mask of "all", which it makes from the host's own
    /// count): to the host as it is.
    AsItIs,
}

fn placed(bit_mask: u64) -> Placed {
    if bit_mask == 0 || bit_mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores() {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS)
                .filter(|index| bit_mask >> index & 1 == 1)
                .fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

/// Logical processors ordered fastest efficiency class first, taking each
/// physical core's first logical processor before any core's SMT sibling.
fn spread_logical_order(cores: &[(u8, u64)]) -> Vec<u8> {
    let mut sorted: Vec<(u8, u64)> = cores
        .iter()
        .copied()
        .filter(|&(_, bit_mask)| bit_mask != 0)
        .collect();
    sorted.sort_by(|first, second| {
        second
            .0
            .cmp(&first.0)
            .then_with(|| first.1.trailing_zeros().cmp(&second.1.trailing_zeros()))
    });

    let mut order = Vec::new();
    let mut remaining: Vec<u64> = sorted.into_iter().map(|(_, bit_mask)| bit_mask).collect();
    loop {
        let mut pushed = false;
        for bit_mask in &mut remaining {
            if *bit_mask != 0 {
                let bit = bit_mask.trailing_zeros() as u8;
                order.push(bit);
                *bit_mask &= *bit_mask - 1;
                pushed = true;
            }
        }
        if !pushed {
            break;
        }
    }
    order
}

fn remap_spread_mask(bit_mask: u64, order: &[u8]) -> u64 {
    let mut output = 0u64;
    for index in 0..u64::BITS as usize {
        if bit_mask & (1u64 << index) == 0 {
            continue;
        }
        let destination = order.get(index).map_or(index, |&value| value as usize);
        if destination < u64::BITS as usize {
            output |= 1u64 << destination;
        }
    }
    output
}

fn spread_order() -> Option<&'static [u8]> {
    static ORDER: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    ORDER
        .get_or_init(|| match classed_cores() {
            Ok(cores) => {
                let order = spread_logical_order(&cores);
                if order.is_empty() {
                    tracing::info!(
                        "thread placement: VELO_CORES=spread found no processors in group 0; \
                         the title's placement of its threads is not passed on"
                    );
                    return None;
                }
                tracing::info!(
                    order = ?order,
                    "thread placement: VELO_CORES=spread maps console processors across distinct physical cores first"
                );
                Some(order)
            }
            Err(why) => {
                tracing::info!(
                    "thread placement: VELO_CORES=spread could not read host cores ({}); \
                     the title's placement of its threads is not passed on",
                    match why {
                        NoCores::NotTold => "it would not describe its cores".to_owned(),
                        NoCores::Groups => "its processors are in more than one group".to_owned(),
                        NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                    }
                );
                None
            }
        })
        .as_deref()
}

fn placed_spread(bit_mask: u64) -> Placed {
    if bit_mask == 0 || bit_mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match spread_order() {
        Some(order) => {
            let mapped = remap_spread_mask(bit_mask, order);
            if mapped != 0 {
                Placed::Host(mapped)
            } else {
                Placed::Dropped
            }
        }
        None => Placed::Dropped,
    }
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|error| error.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(
            console = listed(mask),
            "thread placement: the title places a thread on console processors; not passed on"
        ),
    }
}

/// The title's placement of a thread: not passed on, or translated from the
/// console's processors to the host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let requested = unsafe { affinity.read_unaligned() };
    let positioned = match mode() {
        Mode::Title => placed(requested.mask as u64),
        Mode::Spread => placed_spread(requested.mask as u64),
        _ => Placed::Dropped,
    };
    match positioned {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(bit_mask) => {
            // (The group as the title has it: it reads the thread's own
            // first, and the cores are all of group 0.)
            let host = GroupAffinity {
                mask: bit_mask as usize,
                ..requested
            };
            let finished = set(thread, &host, previous);
            said(requested.mask as u64, Some(bit_mask), finished != 0);
            finished
        }
        Placed::Dropped => {
            said(requested.mask as u64, None, true);
            if previous.is_null() {
                return 1;
            }
            // What the thread has, as the call would have told it.
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            get(thread, previous)
        }
    }
}

/// What `VELO_PRIORITY_BOOST` asks for about the title's
/// `SetProcessPriorityBoost` (the title disables Windows wake boost for the
/// whole process at startup, which hurts layer threads too): `keep`/`1`/unset
/// (default ON) ignores disable requests so wake boost stays active; `report`
/// logs and passes through; `0`/`off` passes through silently.
#[derive(Clone, Copy, PartialEq)]
enum Boost {
    Off,
    Report,
    Keep,
}

fn boost_mode() -> Boost {
    static MODE: OnceLock<Boost> = OnceLock::new();
    *MODE.get_or_init(
        || match env::var("VELO_PRIORITY_BOOST").as_deref().map(str::trim) {
            Err(_) | Ok("1") | Ok("keep") => Boost::Keep,
            Ok("") | Ok("0") | Ok("off") => Boost::Off,
            Ok("report") => Boost::Report,
            Ok(other) => {
                tracing::warn!(
                    "priority boost: VELO_PRIORITY_BOOST={other} is not keep/report/off; off"
                );
                Boost::Off
            }
        },
    )
}

fn boost_text() -> &'static str {
    match boost_mode() {
        Boost::Off => "off",
        Boost::Report => "report",
        Boost::Keep => "keep",
    }
}

/// The title's `SetProcessPriorityBoost` calls: all, asking boost off, held.
static BOOST_CALLS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn boost_now() -> Option<bool> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessPriorityBoost": extern "system" fn(*mut c_void, *mut i32) -> i32);
    let mut disabled = 0i32;
    (get(process, &mut disabled) != 0).then_some(disabled != 0)
}

fn boost_now_text() -> &'static str {
    match boost_now() {
        Some(true) => "off",
        Some(false) => "on",
        None => "not told",
    }
}

/// The title's `SetProcessPriorityBoost` (`VELO_PRIORITY_BOOST`).
pub extern "system" fn SetProcessPriorityBoost(process: *mut c_void, disable: i32) -> i32 {
    let set = host!("kernel32.dll", "SetProcessPriorityBoost": extern "system" fn(*mut c_void, i32) -> i32);
    let chosen_mode = boost_mode();
    if chosen_mode == Boost::Off {
        return set(process, disable);
    }
    BOOST_CALLS[0].fetch_add(1, Relaxed);
    if disable != 0 {
        BOOST_CALLS[1].fetch_add(1, Relaxed);
    }
    let own = {
        let identifier =
            host!("kernel32.dll", "GetProcessId": extern "system" fn(*mut c_void) -> u32)(process);
        identifier != 0
            && identifier
                == host!("kernel32.dll", "GetCurrentProcessId": extern "system" fn() -> u32)()
    };
    if disable != 0 && chosen_mode == Boost::Keep {
        BOOST_CALLS[2].fetch_add(1, Relaxed);
        tracing::info!(
            disable,
            own_process = own,
            calls = BOOST_CALLS[0].load(Relaxed),
            boost_now = boost_now_text(),
            "priority boost (VELO_PRIORITY_BOOST=keep): title SetProcessPriorityBoost(disable=1) answered done, not passed on"
        );
        return 1;
    }
    let done = set(process, disable);
    tracing::info!(
        disable,
        own_process = own,
        done,
        calls = BOOST_CALLS[0].load(Relaxed),
        boost_now = boost_now_text(),
        "priority boost (VELO_PRIORITY_BOOST={}): title SetProcessPriorityBoost passed on",
        boost_text()
    );
    done
}

fn boost_start() {
    if boost_mode() == Boost::Off {
        return;
    }
    tracing::info!(
        "priority boost (VELO_PRIORITY_BOOST={}): {}; process wake boost is {} now",
        boost_text(),
        if boost_mode() == Boost::Keep {
            "keeping Windows wake boost enabled"
        } else {
            "counting and passing through title calls"
        },
        boost_now_text()
    );
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports: vec![
            hle_export!(SetThreadGroupAffinity),
            hle_export!(SetThreadAffinityMask),
            hle_export!(CreateThread),
            hle_export!(SetThreadPriority),
            hle_export!(SetProcessPriorityBoost),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::{CONSOLE_PROCESSORS, largest_cache_mask};

    #[test]
    fn symmetric_l3_domains_choose_one_console_sized_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, second), (32, first)], first | second),
            first
        );
    }

    #[test]
    fn symmetric_l3_domains_smaller_than_console_keep_the_union() {
        let first = 0x0fff;
        let second = 0x0fff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (32, second)], first | second),
            first | second
        );
    }

    #[test]
    fn symmetric_l3_tie_uses_the_exact_console_processor_threshold() {
        let fourteen = (1u64 << CONSOLE_PROCESSORS) - 1;
        let second_fourteen = fourteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_fourteen), (32, fourteen)],
                fourteen | second_fourteen
            ),
            fourteen
        );

        let thirteen = (1u64 << (CONSOLE_PROCESSORS - 1)) - 1;
        let second_thirteen = thirteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_thirteen), (32, thirteen)],
                thirteen | second_thirteen
            ),
            thirteen | second_thirteen
        );
    }

    #[test]
    fn unequal_l3_sizes_keep_the_largest_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (96, second)], first | second),
            second
        );
    }

    #[test]
    fn a_single_largest_l3_domain_keeps_existing_selection() {
        let larger_cache = 0x0fff;
        let smaller_cache = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(
                &[(96, larger_cache), (32, smaller_cache)],
                larger_cache | smaller_cache
            ),
            larger_cache
        );
    }

    #[test]
    fn selected_l3_mask_is_limited_to_the_fastest_class() {
        let first = 0xffff;
        let fastest = 0x00ff;
        assert_eq!(largest_cache_mask(&[(96, first)], fastest), fastest);
    }

    #[test]
    fn no_l3_cache_data_returns_an_empty_mask() {
        assert_eq!(largest_cache_mask(&[], u64::MAX), 0);
    }

    #[cfg(target_arch = "x86_64")]
    fn mxcsr() -> u32 {
        let mut csr = 0u32;
        // SAFETY: reads this thread's SSE control word.
        unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack)) };
        csr
    }

    #[cfg(target_arch = "x86_64")]
    extern "system" fn report_mxcsr(output: *mut std::ffi::c_void) -> u32 {
        let tiny = std::hint::black_box(f32::from_bits(1));
        // SAFETY: test passes a `[u32; 2]` that outlives the thread.
        unsafe {
            output
                .cast::<[u32; 2]>()
                .write([mxcsr(), (tiny * std::hint::black_box(1.0f32)).to_bits()])
        };
        7
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn ftz_daz_flushes_denormals() {
        let visited = std::thread::spawn(|| {
            super::set_ftz_daz();
            let mut visited = [0u32; 2];
            report_mxcsr((&raw mut visited).cast());
            visited
        })
        .join()
        .unwrap();
        assert_eq!(
            visited[0] & super::FTZ_DAZ,
            super::FTZ_DAZ,
            "mxcsr {:#x}",
            visited[0]
        );
        assert_eq!(visited[1], 0, "the denormal was kept");
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn title_threads_start_with_ftz_daz() {
        let mut visited = [0u32; 2];
        let thread = super::CreateThread(
            std::ptr::null(),
            0,
            report_mxcsr as *const std::ffi::c_void,
            (&raw mut visited).cast(),
            0,
            std::ptr::null_mut(),
        );
        assert!(!thread.is_null());
        let wait = super::host!("kernel32.dll", "WaitForSingleObject": extern "system" fn(*mut std::ffi::c_void, u32) -> u32);
        let code = super::host!("kernel32.dll", "GetExitCodeThread": extern "system" fn(*mut std::ffi::c_void, *mut u32) -> i32);
        assert_eq!(wait(thread, 10_000), 0);
        let mut exit = 0;
        assert!(code(thread, &mut exit) != 0);
        assert_eq!(exit, 7);
        if super::flush_denormals() {
            assert_eq!(
                visited[0] & super::FTZ_DAZ,
                super::FTZ_DAZ,
                "mxcsr {:#x}",
                visited[0]
            );
        }
        super::host!("kernel32.dll", "CloseHandle": extern "system" fn(*mut std::ffi::c_void) -> i32)(
            thread,
        );
    }
}

/// Parses `VELO_DPC_SHIELD` (default OFF; `1`/`on`/`true`/`yes` enables decoupled
/// core-0 exclusion for render/submit/frame-critical threads without requiring `VELO_PLACEMENT=1`).
fn parse_dpc_shield(contents: Option<&str>) -> bool {
    contents.map(str::trim).is_some_and(|value| {
        value == "1"
            || value.eq_ignore_ascii_case("on")
            || value.eq_ignore_ascii_case("true")
            || value.eq_ignore_ascii_case("yes")
    })
}

fn dpc_shield_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let dpc_shield = parse_dpc_shield(env::var("VELO_DPC_SHIELD").ok().as_deref());
        if !dpc_shield {
            tracing::info!(
                enabled = false,
                "thread placement: VELO_DPC_SHIELD off (default)"
            );
        }
        dpc_shield
    })
}

/// Computes the core-0-excluded bitmask from per-core `(efficiency_class, lp_mask)`
/// entries, `better_mask` (subset of `allowed`), and `allowed`.
/// Returns `Some(shielded_mask)` iff there are `>= 4` better physical cores,
/// core 0 is among them, and removing core 0 leaves a non-empty mask.
fn compute_dpc_shield_mask(
    cores: &[(u8, u64)],
    better_mask: u64,
    allowed: u64,
) -> Option<(u64, u64)> {
    let effective = better_mask & allowed;
    let core0_mask = cores
        .iter()
        .find(|&&(_, item)| (item & 1) != 0)
        .map(|&(_, item)| item)
        .unwrap_or(1);
    if (effective & core0_mask) == 0 {
        return None;
    }
    let better_phys_cores = cores
        .iter()
        .filter(|&&(_, item)| (item & effective) != 0)
        .count();
    if better_phys_cores < 4 {
        return None;
    }
    let shielded = effective & !core0_mask;
    (shielded != 0).then_some((core0_mask, shielded))
}

/// Decoupled `VELO_DPC_SHIELD=1` core-0-excluded mask for frame-critical threads
/// (works independently without requiring `VELO_PLACEMENT=1`).
fn dpc_shield_mask() -> Option<usize> {
    static MASK: OnceLock<Option<usize>> = OnceLock::new();
    *MASK.get_or_init(|| {
        if !dpc_shield_enabled() {
            return None;
        }
        let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
        let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
        let (mut allowed, mut system) = (0usize, 0usize);
        if get(process, &mut allowed, &mut system) == 0 {
            tracing::warn!("thread placement: VELO_DPC_SHIELD=1 could not query process affinity; skipped");
            return None;
        }
        let Ok(cores) = classed_cores() else {
            tracing::info!(
                "thread placement: VELO_DPC_SHIELD on but not applied (host core topology unavailable); every thread stays where the OS puts it"
            );
            return None;
        };
        let better_mask = better().unwrap_or(allowed as u64);
        let Some((core0, shielded)) = compute_dpc_shield_mask(&cores, better_mask, allowed as u64) else {
            tracing::info!(
                "thread placement: VELO_DPC_SHIELD on but not applied (fewer than 4 better cores, or core 0 is none of them); every thread stays where the OS puts it"
            );
            return None;
        };
        tracing::info!(
            core0 = listed(core0),
            shielded = listed(shielded),
            "thread placement: VELO_DPC_SHIELD=1 active (decoupled); only render, submit and frame-critical threads leave core 0"
        );
        Some(shielded as usize)
    })
}

/// Applies `shielded_mask` to a frame-critical thread (`Render`, submit, present).
/// Uses `velo_core`'s validated live CPU-set path, intersecting with any active
/// hybrid Tier A mask and existing thread/process restrictions so the shield
/// never widens a tier or overrides user affinity. Falls back to hard affinity
/// only on non-hybrid pre-Win10 hosts where CPU-set APIs are unsupported.
fn apply_dpc_shield(thread: *mut c_void, shielded_mask: usize) {
    let plan = placement_plan();
    let target = match plan {
        PlacementPlan::HybridSoft { tier_a, .. } if tier_a != 0 => (shielded_mask as u64) & tier_a,
        PlacementPlan::NoLpe { non_lpe_mask, .. } if non_lpe_mask != 0 => {
            (shielded_mask as u64) & non_lpe_mask
        }
        _ => shielded_mask as u64,
    };
    if target == 0 {
        return;
    }
    // The hybrid frame set keeps parked siblings eligible for later work.
    let hybrid = matches!(
        plan,
        PlacementPlan::HybridSoft { .. } | PlacementPlan::NoLpe { .. }
    );
    match apply_soft_cpuset_mask_to_thread(thread, "dpc-shield", target, hybrid) {
        PlacementOutcome::Applied | PlacementOutcome::TemporarilyIneligible => {}
        PlacementOutcome::Unsupported | PlacementOutcome::ApiError => {
            if !hybrid {
                let effective = thread_policy::query_thread_hard_affinity(thread)
                    .map_or(target, |current| current & target);
                if effective != 0 {
                    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
                    let _ = set(thread, effective as usize);
                }
            }
        }
    }
}

#[cfg(test)]
mod relay_priority_tests {
    use super::*;

    #[test]
    fn only_relay_and_land_are_raised_and_never_lowered() {
        for name in ["velo-relay", "velo-land"] {
            assert_eq!(
                raised_frame_thread_priority(Some(name), 0),
                Some(THREAD_PRIORITY_ABOVE_NORMAL)
            );
            assert_eq!(
                raised_frame_thread_priority(Some(name), -2),
                Some(THREAD_PRIORITY_ABOVE_NORMAL)
            );
            assert_eq!(raised_frame_thread_priority(Some(name), 1), None);
            assert_eq!(raised_frame_thread_priority(Some(name), 2), None);
            assert_eq!(raised_frame_thread_priority(Some(name), 15), None);
            assert_eq!(
                raised_frame_thread_priority(Some(name), THREAD_PRIORITY_ERROR_RETURN),
                None
            );
        }
        for name in [
            None,
            Some("velo-late-wait"),
            Some("velo-relayx"),
            Some("velo-mip-sent"),
            Some(""),
        ] {
            assert_eq!(raised_frame_thread_priority(name, 0), None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn named_submission_threads_run_above_normal_without_mmcss() {
        let priority_after_start = |name: &str| {
            std::thread::Builder::new()
                .name(name.into())
                .spawn(|| {
                    let thread = current_thread();
                    raise_relay_and_land(thread);
                    host!("kernel32.dll", "GetThreadPriority": extern "system" fn(*mut c_void) -> i32)(thread)
                })
                .unwrap()
                .join()
                .unwrap()
        };
        assert_eq!(
            priority_after_start("velo-relay"),
            THREAD_PRIORITY_ABOVE_NORMAL
        );
        assert_eq!(
            priority_after_start("velo-land"),
            THREAD_PRIORITY_ABOVE_NORMAL
        );
        assert_eq!(priority_after_start("velo-late-wait"), 0);
    }
}

#[cfg(test)]
mod dpc_shield_tests {
    use super::*;

    #[test]
    fn dpc_shield_defaults_off_and_parses_values() {
        assert!(!parse_dpc_shield(None));
        for off in ["", "0", "off", "false", "no"] {
            assert!(!parse_dpc_shield(Some(off)), "{off}");
        }
        for enabled in ["1", " 1 ", "on", "true", "YES"] {
            assert!(parse_dpc_shield(Some(enabled)), "{enabled}");
        }
    }

    #[test]
    fn dpc_shield_excludes_core0_smt_pair_on_8c16t_zen5() {
        // 8 physical cores x 2 SMT threads = 16 LPs (0xFFFF), core 0 = LP 0 & LP 1 (0x0003).
        let cores: Vec<(u8, u64)> = (0..8).map(|index| (0u8, 0b11u64 << (index * 2))).collect();
        let (core0, shielded) = compute_dpc_shield_mask(&cores, 0xFFFF, 0xFFFF).unwrap();
        assert_eq!(core0, 0x0003);
        assert_eq!(shielded, 0xFFFC);
    }

    #[test]
    fn dpc_shield_refuses_fewer_than_4_cores_or_core0_outside_better() {
        let small: Vec<(u8, u64)> = (0..3).map(|index| (0u8, 0b11u64 << (index * 2))).collect();
        assert_eq!(compute_dpc_shield_mask(&small, 0x3F, 0x3F), None);

        // Dual-CCD where better mask is CCD1 (bits 16..31) — core 0 is already excluded!
        let dual: Vec<(u8, u64)> = (0..16).map(|index| (0u8, 0b11u64 << (index * 2))).collect();
        assert_eq!(
            compute_dpc_shield_mask(&dual, 0xFFFF_0000, 0xFFFF_FFFF),
            None
        );
    }

    #[test]
    fn cores_mode_defaults_to_auto_and_parses_no_lpe_and_explicit_modes() {
        assert_eq!(parse_mode(None), Mode::Auto);
        assert_eq!(parse_mode(Some("")), Mode::Auto);
        assert_eq!(parse_mode(Some("fast")), Mode::Fast);
        assert_eq!(parse_mode(Some("no-lpe")), Mode::NoLpe);
        assert_eq!(parse_mode(Some(" nolpe ")), Mode::NoLpe);
        assert_eq!(parse_mode(Some("no_lpe")), Mode::NoLpe);
        assert_eq!(parse_mode(Some("hybrid")), Mode::Auto);
        assert_eq!(parse_mode(Some(" tiers ")), Mode::Tiers);
        assert_eq!(parse_mode(Some("title")), Mode::Title);
        assert_eq!(parse_mode(Some("spread")), Mode::Spread);
        assert_eq!(parse_mode(Some("free")), Mode::Free);
    }

    #[test]
    fn fast_placement_matches_shipping_cpu_topologies() {
        // name, P or CCD0 physical cores, threads per core, E cores,
        // second CCD cores, first L3 MiB, expected hard mask (0 for none), workers.
        let cases = [
            ("12600KF", 6, 2, 4, 0, 20, 0, 8),
            ("13600K / 14600KF", 6, 2, 8, 0, 24, 0, 8),
            ("13900K / 14900K", 8, 2, 16, 0, 36, 0x0000_ffff, 8),
            ("285K", 8, 1, 16, 0, 36, 0, 8),
            ("5800X", 8, 2, 0, 0, 32, 0, 8),
            (
                "5700X3D / 7800X3D / 9800X3D / 9850X3D",
                8,
                2,
                0,
                0,
                96,
                0,
                8,
            ),
            ("5900X / 7900X / 9900X", 6, 2, 0, 6, 32, 0, 8),
            ("7900X3D / 9900X3D", 6, 2, 0, 6, 96, 0, 8),
            ("7950X3D / 9950X3D", 8, 2, 0, 8, 96, 0x0000_ffff, 8),
            ("5600X / 7600X / 12400F", 6, 2, 0, 0, 32, 0, 5),
        ];
        for (name, first, smt, e_cores, second, l3, hard_mask, workers) in cases {
            let first_lps = first * smt;
            let total = first_lps + e_cores + second * smt;
            let allowed = (1u64 << total) - 1;
            let first_mask = (1u64 << first_lps) - 1;
            let mut cores: Vec<_> = (0..first + second)
                .map(|index| (u8::from(e_cores != 0), ((1u64 << smt) - 1) << (index * smt)))
                .collect();
            cores.extend((first_lps..first_lps + e_cores).map(|index| (0, 1u64 << index)));
            let caches = if second == 0 {
                vec![(l3 << 20, allowed)]
            } else {
                vec![(l3 << 20, first_mask), (32 << 20, allowed & !first_mask)]
            };
            let topology = HybridTopology::from_masks(&cores, &caches, allowed).unwrap();
            let expected_plan = if hard_mask == 0 {
                PlacementPlan::None
            } else {
                PlacementPlan::HardAffinity(hard_mask)
            };
            assert_eq!(
                choose_placement_plan(Mode::Fast, &cores, &caches, allowed),
                expected_plan,
                "{name}"
            );
            assert_eq!(
                velo_core::thread_policy::recommended_subrender_workers(total),
                workers,
                "{name}"
            );
            let expected_tiers = match (hard_mask != 0, e_cores) {
                (_, 0) => expected_plan,
                (false, _) => PlacementPlan::None,
                (true, _) => PlacementPlan::HybridSoft {
                    tier_a: first_mask,
                    tier_b: allowed,
                    tier_c: allowed & !first_mask,
                    ring_e_mask: allowed & !first_mask,
                    lpe_mask: 0,
                    p_count: first_lps,
                    ring_e_count: e_cores,
                    lpe_count: 0,
                },
            };
            assert_eq!(
                choose_placement_plan(Mode::Tiers, &cores, &caches, allowed),
                expected_tiers,
                "{name}"
            );
            if e_cores != 0 {
                assert_eq!(topology.p_mask, first_mask, "{name}");
                assert_eq!(
                    topology.tier_mask(HybridTier::TierA),
                    if hard_mask == 0 { allowed } else { first_mask },
                    "{name}"
                );
                assert_eq!(topology.tier_mask(HybridTier::TierB), allowed, "{name}");
                assert_eq!(
                    topology.tier_mask(HybridTier::TierC),
                    allowed & !first_mask,
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn fast_hybrid_placement_counts_only_allowed_processors() {
        let p_mask = 0xffff;
        let mut cores: Vec<_> = (0..8).map(|index| (1, 0b11u64 << (2 * index))).collect();
        cores.push((0, 1 << 16));
        let allowed = p_mask | (1 << 16);
        assert_eq!(
            choose_placement_plan(Mode::Fast, &cores, &[], allowed & !0b11),
            PlacementPlan::HardAffinity(p_mask & !0b11)
        );
        assert_eq!(
            choose_placement_plan(Mode::Fast, &cores, &[], allowed & !0b111),
            PlacementPlan::None
        );
        assert_eq!(
            choose_placement_plan(Mode::Fast, &cores, &[], p_mask),
            PlacementPlan::None
        );
    }

    #[test]
    fn only_tiers_excludes_lpe_on_an_undersized_hybrid() {
        // 185H: 6P/12T, 8 ring E and two L3-less LP-E.
        let mut cores: Vec<_> = (0..6).map(|index| (1, 0b11u64 << (2 * index))).collect();
        cores.extend((12..22).map(|index| (0, 1u64 << index)));
        let ring_e = 0x000f_f000;
        let lpe = 0x0030_0000;
        let caches = [(24 << 20, 0x000f_ffff)];
        for p_mask in [0x0fff, 0] {
            let frame = p_mask | ring_e;
            assert_eq!(
                choose_placement_plan(Mode::Fast, &cores, &caches, frame | lpe),
                PlacementPlan::None
            );
            assert_eq!(
                choose_placement_plan(Mode::Tiers, &cores, &caches, frame | lpe),
                PlacementPlan::HybridSoft {
                    tier_a: frame,
                    tier_b: frame,
                    tier_c: ring_e,
                    ring_e_mask: ring_e,
                    lpe_mask: lpe,
                    p_count: p_mask.count_ones() as usize,
                    ring_e_count: 8,
                    lpe_count: 2,
                }
            );
        }
        assert_eq!(
            choose_placement_plan(Mode::Tiers, &cores, &caches, lpe),
            PlacementPlan::None
        );
    }

    #[test]
    fn render_and_recorders_use_the_frame_cpu_set() {
        assert_eq!(
            hybrid_tier_for_title_rva(Some(0x43c_4140)),
            HybridTier::TierA
        );
        assert_eq!(
            hybrid_tier_for_title_rva(Some(0x23c_efb0)),
            HybridTier::TierA
        );
        assert_eq!(
            hybrid_tier_for_title_rva(Some(0x23c_efe0)),
            HybridTier::TierA
        );
        assert_eq!(hybrid_tier_for_title_rva(None), HybridTier::TierB);
    }

    #[test]
    fn auto_mode_protects_intel_hybrids_and_preserves_amd_zen() {
        // 1. 2-tier Intel hybrids (lpe_count == 0) default to `None` (free) under Mode::Auto,
        //    including 8P/16T 14900K (never HardAffinity on direct/3rd-party launches)
        //    and 8P no-HT Arrow Lake 285K/275HX.
        for (name, p_cores, smt, e_cores) in [
            ("i5-12600K", 6, 2, 4),
            ("i5-14600KF", 6, 2, 8),
            ("Core Ultra 9 285K/275HX", 8, 1, 16),
            ("i9-14900K", 8, 2, 16),
        ] {
            let p_lps = p_cores * smt;
            let total = p_lps + e_cores;
            let allowed = (1u64 << total) - 1;
            let mut cores: Vec<_> = (0..p_cores)
                .map(|index| (1u8, ((1u64 << smt) - 1) << (index * smt)))
                .collect();
            cores.extend((p_lps..total).map(|index| (0u8, 1u64 << index)));
            let caches = [(36u64 << 20, allowed)];
            assert_eq!(
                choose_placement_plan_for_vendor(
                    Mode::Auto,
                    CpuVendor::Intel,
                    &cores,
                    &caches,
                    allowed
                ),
                PlacementPlan::None,
                "{name}: 2-tier Intel hybrid must default to free"
            );
            assert_eq!(
                choose_placement_plan_for_vendor(
                    Mode::NoLpe,
                    CpuVendor::Intel,
                    &cores,
                    &caches,
                    allowed
                ),
                PlacementPlan::None,
                "{name}: no-lpe without LP-E cores is a no-op"
            );
        }

        for (name, p_cores, smt, ring_e, lpe, auto_excludes_lpe) in [
            ("Core Ultra 9 185H", 6, 2, 8, 2, true),
            ("Core Ultra 9 285H", 6, 1, 8, 2, true),
            ("Core Ultra 7 155U", 2, 2, 8, 2, false),
            ("Core Ultra Lunar Lake", 4, 1, 0, 4, false),
        ] {
            let p_lps = p_cores * smt;
            let non_lpe_count = p_lps + ring_e;
            let total = non_lpe_count + lpe;
            let allowed = (1u64 << total) - 1;
            let non_lpe_mask = (1u64 << non_lpe_count) - 1;
            let lpe_mask = allowed & !non_lpe_mask;
            let mut cores: Vec<_> = (0..p_cores)
                .map(|index| (1u8, ((1u64 << smt) - 1) << (index * smt)))
                .collect();
            cores.extend((p_lps..total).map(|index| (0u8, 1u64 << index)));
            let caches = [(24u64 << 20, non_lpe_mask)];
            let expected = PlacementPlan::NoLpe {
                non_lpe_mask,
                lpe_mask,
                p_count: p_lps,
                ring_e_count: ring_e,
                lpe_count: lpe,
            };
            let auto = choose_placement_plan_for_vendor(
                Mode::Auto,
                CpuVendor::Intel,
                &cores,
                &caches,
                allowed,
            );
            if auto_excludes_lpe {
                assert_eq!(
                    auto, expected,
                    "{name}: 3-tier Core Ultra must default to soft NoLpe"
                );
            } else {
                assert_eq!(
                    auto,
                    PlacementPlan::None,
                    "{name}: too few non-LP-E processors to confine by default"
                );
            }
            assert_eq!(
                choose_placement_plan_for_vendor(
                    Mode::NoLpe,
                    CpuVendor::Intel,
                    &cores,
                    &caches,
                    allowed
                ),
                expected,
                "{name}: explicit no-lpe matches"
            );
            assert_eq!(
                choose_placement_plan_for_vendor(
                    Mode::Free,
                    CpuVendor::Intel,
                    &cores,
                    &caches,
                    allowed
                ),
                PlacementPlan::None,
                "{name}: explicit free disables NoLpe"
            );
        }

        let mut meteor_lake_h: Vec<_> = (0..6).map(|index| (1u8, 0b11u64 << (index * 2))).collect();
        meteor_lake_h.extend((12..22).map(|index| (0u8, 1u64 << index)));
        let meteor_lake_l3 = [(24u64 << 20, 0x000F_FFFF)];
        let narrowed = 0x0030_F0FF;
        assert_eq!(
            choose_placement_plan_for_vendor(
                Mode::Auto,
                CpuVendor::Intel,
                &meteor_lake_h,
                &meteor_lake_l3,
                narrowed
            ),
            PlacementPlan::None,
            "185H narrowed to 12 non-LP-E processors must stay unbound by default"
        );

        // 3. AMD Zen (uniform 9800X3D & dual-CCD 9950X3D) behavior is 100% unchanged!
        let zen_9800x3d: Vec<_> = (0..8).map(|index| (0u8, 0b11u64 << (index * 2))).collect();
        assert_eq!(
            choose_placement_plan_for_vendor(
                Mode::Auto,
                CpuVendor::Amd,
                &zen_9800x3d,
                &[(96 << 20, 0xFFFF)],
                0xFFFF
            ),
            PlacementPlan::None,
            "9800X3D must remain unbound"
        );
        let zen_9950x3d: Vec<_> = (0..16).map(|index| (0u8, 0b11u64 << (index * 2))).collect();
        let caches_9950 = [(96u64 << 20, 0x0000_FFFF), (32u64 << 20, 0xFFFF_0000)];
        assert_eq!(
            choose_placement_plan_for_vendor(
                Mode::Auto,
                CpuVendor::Amd,
                &zen_9950x3d,
                &caches_9950,
                0xFFFF_FFFF
            ),
            PlacementPlan::HardAffinity(0x0000_FFFF),
            "9950X3D must retain V-Cache CCD HardAffinity"
        );
    }
}
