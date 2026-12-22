//! Which threads come first, and on which cores they run.
//!
//! `VELO_SMT_POLICY` decides about the two threads a frame waits for ([`critical`]): by default they
//! only get a higher priority, and if asked for, cores of their own too. Threads of the engine and
//! of audio are placed by the kinds of cores there are ([`place`]).
//!
//! Cores are chosen with CPU sets, never with a hard affinity, so Windows can still run a thread
//! elsewhere if it has to. [`topology`] finds out what cores there are from the lists [`records`]
//! reads, and [`cpu`] knows the processor itself.

mod cpu;
#[cfg(windows)]
mod critical;
#[cfg(windows)]
mod place;
// Only Windows gives out these lists and needs the plan, but their tests run everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
mod records;
#[cfg(windows)]
mod sys;
#[cfg_attr(not(windows), allow(dead_code))]
mod topology;

use crate::phase;
use std::env;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex, MutexGuard, Once, PoisonError};

pub use cpu::{
    CpuVendor, cpu_vendor, is_intel_long_pause_cpu, log_startup_cpu_topology,
    recommended_subrender_workers, recommended_subrender_workers_for_topology,
};
#[cfg(windows)]
pub(crate) use critical::{
    enter_critical_phases_thread, enter_critical_render_thread, exit_critical_phases_thread,
};
#[cfg(windows)]
pub use place::{place_audio_thread, start_audio_worker};
pub use topology::{HybridTier, HybridTopology};

use topology::{Division, Plan, processors};

/// What came of selecting CPU sets for a thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlacementOutcome {
    Applied,
    /// None of the processors is free for the thread now. That can change.
    TemporarilyIneligible,
    /// This machine will never support it.
    Unsupported,
    /// Windows refused, or did not answer.
    ApiError,
}

/// What an audio thread does.
#[derive(Clone, Copy, Debug)]
pub enum AudioThread {
    /// It decodes XMA.
    Xma,
    /// It decodes Opus or runs effects.
    OpusDsp,
    /// It mixes for the title.
    Mixer,
}

/// The values of `VELO_SMT_POLICY`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// The threads of a frame stay as the title made them.
    Off,
    /// They get a higher priority.
    Prio,
    /// On a hybrid they get the fast cores too. Elsewhere this is [`Self::Prio`].
    HybridAuto,
    /// They get cores of their own too, if the cores can be divided.
    Full,
}

impl Mode {
    /// Reads a value of the variable. `None` for one it does not know.
    fn parse(value: Option<&str>) -> Option<Self> {
        let Some(value) = value else {
            return Some(Self::Prio);
        };
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "off" | "false" | "no" => Self::Off,
            "prio" | "priority" => Self::Prio,
            "auto" | "hybrid" | "hybrid-auto" | "hybrid_auto" => Self::HybridAuto,
            "1" | "on" | "true" | "yes" | "full" => Self::Full,
            _ => return None,
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Prio => "prio",
            Self::HybridAuto => "hybrid-auto",
            Self::Full => "on",
        }
    }

    /// What the mode comes to on a machine with this division of its cores: `Off`, `Prio` or
    /// `Full`.
    fn on(self, division: impl Fn() -> Option<Division>) -> Self {
        match self {
            Self::Off | Self::Prio => self,
            Self::HybridAuto if division() == Some(Division::Hybrid) => Self::Full,
            Self::HybridAuto => Self::Prio,
            Self::Full if division().is_some() => Self::Full,
            Self::Full => Self::Off,
        }
    }
}

fn mode() -> Mode {
    static MODE: LazyLock<Mode> = LazyLock::new(|| {
        let value = env::var("VELO_SMT_POLICY").ok();
        Mode::parse(value.as_deref()).unwrap_or_else(|| {
            tracing::warn!(
                value = value.as_deref().unwrap_or_default(),
                "thread policy: unrecognized VELO_SMT_POLICY (expected 0/off, prio, hybrid-auto, 1/on); defaulting to off"
            );
            Mode::Off
        })
    });
    *MODE
}

fn effective_mode() -> Mode {
    mode().on(|| plan().map(|chosen_plan| chosen_plan.division))
}

#[cfg(windows)]
fn plan() -> Option<&'static Plan> {
    place::machine().ok()?.plan.as_ref()
}

#[cfg(not(windows))]
fn plan() -> Option<&'static Plan> {
    None
}

/// The kinds of cores of this machine, or `None` where Windows does not tell.
#[cfg(windows)]
#[must_use]
pub fn hybrid_topology() -> Option<&'static HybridTopology> {
    place::machine().ok()?.topology.as_ref()
}

#[cfg(not(windows))]
#[must_use]
pub fn hybrid_topology() -> Option<&'static HybridTopology> {
    None
}

#[cfg_attr(not(windows), allow(dead_code))]
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads `VELO_SMT_POLICY` and logs what it comes to, the first time it is called.
pub fn init() {
    static DONE: Once = Once::new();
    DONE.call_once(|| {
        let effective = effective_mode();
        if effective != Mode::Off {
            phase::enable_run_phases_tracking();
        }
        report(mode(), effective, plan(), hybrid_topology());
    });
}

fn report(
    configured: Mode,
    effective: Mode,
    plan: Option<&Plan>,
    topology: Option<&HybridTopology>,
) {
    let mode = configured.as_str();
    let list = |lps: u64| processors(lps).collect::<Vec<_>>();
    match (effective, plan, topology) {
        (Mode::Off, ..) if configured == Mode::Off => {
            tracing::debug!("thread policy: VELO_SMT_POLICY=off");
        }
        (Mode::Prio, ..) => tracing::info!(
            mode,
            effective = effective.as_str(),
            "thread policy: VELO_SMT_POLICY=prio active (priority tiering only; CPU sets untouched)"
        ),
        (Mode::Full, Some(plan), Some(topology)) if configured == Mode::HybridAuto => {
            tracing::info!(
                mode,
                topology = plan.division.as_str(),
                p_lps = ?list(topology.p_mask),
                ring_e_lps = ?list(topology.ring_e_mask),
                lpe_lps = ?list(topology.lpe_mask),
                frame_lps = ?list(topology.tier_mask(HybridTier::TierA)),
                background_lps = ?list(plan.background),
                "thread policy: VELO_SMT_POLICY=hybrid-auto active on hybrid CPU (SetThreadSelectedCpuSets + priority tiering; LP-E excluded)"
            );
        }
        (Mode::Full, Some(plan), _) => tracing::info!(
            mode,
            topology = plan.division.as_str(),
            physical_cores = plan.cores,
            logical_processors = plan.lps,
            phases_lps = ?list(plan.phases),
            render_lps = ?list(plan.render),
            background_lps = ?list(plan.background),
            "thread policy: VELO_SMT_POLICY=on active (SetThreadSelectedCpuSets + priority tiering)"
        ),
        _ => tracing::info!(
            mode,
            "thread policy: VELO_SMT_POLICY=on unavailable on this topology or Windows runtime"
        ),
    }
}

/// Moves the calling thread, which works in the background, off the fast cores if it can. Works
/// like [`apply_hybrid_tier_thread`].
pub fn apply_ring_e_thread(name: &str) -> PlacementOutcome {
    apply_hybrid_tier_thread(name, HybridTier::TierC)
}

/// Selects the cores of a tier for the calling thread. Only on a hybrid, with a `VELO_SMT_POLICY`
/// that chooses cores, and not with `VELO_CORES=free`.
pub fn apply_hybrid_tier_thread(name: &str, tier: HybridTier) -> PlacementOutcome {
    let chooses_cores = matches!(mode(), Mode::HybridAuto | Mode::Full);
    if !chooses_cores || env::var("VELO_CORES").is_ok_and(|cores| cores.trim() == "free") {
        return PlacementOutcome::Unsupported;
    }
    #[cfg(windows)]
    return place::this_thread_on_tier(name, tier);
    #[cfg(not(windows))]
    {
        let _ = (name, tier);
        PlacementOutcome::Unsupported
    }
}

/// Selects the processors in `target_mask` for a thread, as far as it may use them. With
/// `include_parked`, Windows can wake those that rest now when there is more to do.
pub fn apply_soft_cpuset_mask_to_thread(
    thread: *mut c_void,
    name: &str,
    target_mask: u64,
    include_parked: bool,
) -> PlacementOutcome {
    #[cfg(windows)]
    return place::thread_on(thread, name, target_mask, include_parked);
    #[cfg(not(windows))]
    {
        let _ = (thread, name, target_mask, include_parked);
        PlacementOutcome::Unsupported
    }
}

/// The processors a thread may use at all.
pub fn query_thread_hard_affinity(thread: *mut c_void) -> Option<u64> {
    #[cfg(windows)]
    return sys::thread_affinity(thread).map(|(_, lps)| lps);
    #[cfg(not(windows))]
    {
        let _ = thread;
        None
    }
}

#[cfg(not(windows))]
pub(crate) fn enter_critical_phases_thread() {}
#[cfg(not(windows))]
pub(crate) fn exit_critical_phases_thread() {}
#[cfg(not(windows))]
pub(crate) fn enter_critical_render_thread() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_has_a_word_for_each_mode() {
        for (values, chosen_mode) in [
            (
                &["", "0", "off", "OFF", "false", "no", " 0 "][..],
                Mode::Off,
            ),
            (&["prio", "PRIO", "priority", " prio "], Mode::Prio),
            (
                &["auto", "hybrid", "hybrid-auto", "HYBRID_AUTO"],
                Mode::HybridAuto,
            ),
            (&["1", "on", "ON", "true", "yes", "full", " 1 "], Mode::Full),
        ] {
            for value in values {
                assert_eq!(Mode::parse(Some(value)), Some(chosen_mode), "{value:?}");
            }
            assert_eq!(Mode::parse(Some(chosen_mode.as_str())), Some(chosen_mode));
        }
        assert_eq!(Mode::parse(None), Some(Mode::Prio));
        for unknown in ["2", "bogus", "affinity"] {
            assert_eq!(Mode::parse(Some(unknown)), None, "{unknown:?}");
        }
    }

    #[test]
    fn cores_are_chosen_only_where_they_can_be_divided() {
        use Division::*;
        for (chosen_mode, division, effective) in [
            (Mode::Off, Some(Hybrid), Mode::Off),
            (Mode::Prio, Some(Hybrid), Mode::Prio),
            (Mode::HybridAuto, Some(Hybrid), Mode::Full),
            (Mode::HybridAuto, Some(MultiCcd), Mode::Prio),
            (Mode::HybridAuto, Some(SingleCcdSmt), Mode::Prio),
            (Mode::HybridAuto, None, Mode::Prio),
            (Mode::Full, Some(SingleCcdSmt), Mode::Full),
            (Mode::Full, None, Mode::Off),
        ] {
            assert_eq!(
                chosen_mode.on(|| division),
                effective,
                "{chosen_mode:?} {division:?}"
            );
        }
    }
}
