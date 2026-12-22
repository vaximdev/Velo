//! Where threads run: the CPU sets selected for them.
//!
//! A selection is a wish. Windows may run a thread elsewhere, and what the user, the process or
//! the title has set for a thread still holds, since a selection only ever narrows it.

use std::cell::RefCell;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::SystemInformation::{RelationCache, RelationProcessorCore};
use windows_sys::Win32::System::Threading::THREAD_PRIORITY_ABOVE_NORMAL;

use super::records::{self, CpuSets};
use super::topology::{HybridTier, HybridTopology, Plan, join, processors};
use super::{AudioThread, PlacementOutcome, lock, sys};

/// How long a failure or a list of CPU sets is good for.
const REFRESH: Duration = Duration::from_secs(1);

/// The cores of this machine, as found the first time.
pub(super) struct Machine {
    group: u16,
    pub(super) topology: Option<HybridTopology>,
    pub(super) plan: Option<Plan>,
}

/// Why [`machine`] has none.
#[derive(Clone, Copy)]
pub(super) enum Missing {
    /// There will never be one.
    Unsupported,
    /// Windows did not answer. It is asked again after a while.
    Failed,
}

impl From<Missing> for PlacementOutcome {
    fn from(missing: Missing) -> Self {
        match missing {
            Missing::Unsupported => Self::Unsupported,
            Missing::Failed => Self::ApiError,
        }
    }
}

pub(super) fn machine() -> Result<&'static Machine, Missing> {
    static MACHINE: OnceLock<Option<Machine>> = OnceLock::new();
    static RETRY_AT: Mutex<Option<Instant>> = Mutex::new(None);

    let known = || {
        let machine = MACHINE.get()?;
        Some(machine.as_ref().ok_or(Missing::Unsupported))
    };
    if let Some(machine) = known() {
        return machine;
    }
    let mut retry_at = lock(&RETRY_AT);
    if let Some(machine) = known() {
        return machine;
    }
    if retry_at.is_some_and(|location| Instant::now() < location) {
        return Err(Missing::Failed);
    }
    let located = match discover() {
        Ok(machine) => Some(machine),
        Err(Missing::Unsupported) => None,
        Err(Missing::Failed) => {
            *retry_at = Some(Instant::now() + REFRESH);
            return Err(Missing::Failed);
        }
    };
    MACHINE
        .get_or_init(|| located)
        .as_ref()
        .ok_or(Missing::Unsupported)
}

/// The group of this process, which has to be the only one.
fn only_group() -> Result<u16, Missing> {
    match sys::process_group() {
        Some(sys::Group::One(group)) => Ok(group),
        Some(sys::Group::Several) => Err(Missing::Unsupported),
        None => Err(Missing::Failed),
    }
}

/// Describes the machine by its hardware and what this process may use of it. Which cores are
/// parked right now does not matter, since that changes.
fn discover() -> Result<Machine, Missing> {
    if sys::is_wine() || !sys::can_select() {
        return Err(Missing::Unsupported);
    }
    let group = only_group()?;
    let list = |category| sys::processors(category).ok_or(Missing::Failed);
    let cores = records::cores(list(RelationProcessorCore)?.as_bytes(), group)
        .ok_or(Missing::Unsupported)?;
    let caches =
        records::l3_caches(list(RelationCache)?.as_bytes(), group).ok_or(Missing::Unsupported)?;
    let cores = join(&cores, &caches).ok_or(Missing::Unsupported)?;
    let allowed = sys::process_affinity().ok_or(Missing::Failed)?;
    Ok(Machine {
        group,
        topology: HybridTopology::of(&cores, allowed),
        plan: Plan::of(&cores, allowed),
    })
}

impl Machine {
    pub(super) fn hybrid(&self) -> Option<&HybridTopology> {
        self.topology.as_ref().filter(|topology| topology.is_hybrid)
    }

    /// Selects those of the processors in `lps` a thread may use. `ours` is what this selected for
    /// the thread before, if anything. Parked processors count only with `parked_too`.
    pub(super) fn select(
        &self,
        thread: HANDLE,
        lps: u64,
        name: &str,
        ours: Option<&Selection>,
        parked_too: bool,
    ) -> Result<Selection, PlacementOutcome> {
        select(self.group, thread, lps, name, ours, parked_too)
    }
}

/// CPU sets selected for a thread.
#[derive(Clone, Debug)]
pub(super) struct Selection {
    /// Those it had before. Empty if it used the ones of the process.
    before: Vec<u32>,
    ids: Vec<u32>,
}

fn same_ids(first: &[u32], second: &[u32]) -> bool {
    first.len() == second.len() && first.iter().all(|identifier| second.contains(identifier))
}

impl Selection {
    /// Undoes the selection, unless the thread got another one since.
    pub(super) fn undo(&self, thread: HANDLE) -> bool {
        sys::thread_ids(thread).is_some_and(|current_time| {
            !same_ids(&current_time, &self.ids) || sys::select(thread, &self.before)
        })
    }
}

/// The CPU sets of a group. Every frame may ask for them, so they are kept for a while.
fn cpu_sets(group: u16) -> Option<CpuSets> {
    static KEPT: Mutex<Option<(Instant, Option<CpuSets>)>> = Mutex::new(None);
    let mut retained = lock(&KEPT);
    let current_time = Instant::now();
    match *retained {
        Some((until, sets)) if current_time < until => sets,
        _ => {
            let sets = sys::cpu_sets().and_then(|list| CpuSets::parse(list.as_bytes(), group));
            *retained = Some((current_time + REFRESH, sets));
            sets
        }
    }
}

fn select(
    group: u16,
    thread: HANDLE,
    lps: u64,
    name: &str,
    ours: Option<&Selection>,
    parked_too: bool,
) -> Result<Selection, PlacementOutcome> {
    if !sys::can_select() {
        return Err(PlacementOutcome::Unsupported);
    }
    let failed = PlacementOutcome::ApiError;
    let of_process = sys::process_affinity().ok_or(failed)?;
    let (thread_group, of_thread) = sys::thread_affinity(thread).ok_or(failed)?;
    let sets = cpu_sets(group).ok_or(failed)?;
    if thread_group != group {
        return Err(PlacementOutcome::TemporarilyIneligible);
    }

    let current_time = sys::thread_ids(thread).ok_or(failed)?;
    // If the title has selected something since, that is what to go back to.
    let earlier = match ours {
        Some(ours) if same_ids(&ours.ids, &current_time) => ours.before.clone(),
        _ => current_time.clone(),
    };
    let limit = if earlier.is_empty() {
        sys::process_ids().ok_or(failed)?
    } else {
        earlier.clone()
    };
    let within_limit = if limit.is_empty() {
        u64::MAX
    } else {
        sets.processors_of(&limit)
    };

    let lps = lps & of_process & of_thread & within_limit & sets.selectable(parked_too);
    if lps == 0 {
        return Err(PlacementOutcome::TemporarilyIneligible);
    }
    let ids = sets.ids_of(lps);
    let ok = same_ids(&ids, &current_time) || sys::select(thread, &ids);
    tracing::debug!(
        thread = name,
        lps = ?processors(lps).collect::<Vec<_>>(),
        cpuset_ok = ok,
        "thread CPU-set placement applied"
    );
    if ok {
        Ok(Selection {
            before: earlier,
            ids,
        })
    } else {
        Err(failed)
    }
}

fn outcome(result: Result<Selection, PlacementOutcome>) -> PlacementOutcome {
    result.err().unwrap_or(PlacementOutcome::Applied)
}

/// Selects the processors in `target` for a thread of the title, for as long as it lives.
pub(super) fn thread_on(thread: HANDLE, name: &str, target: u64, parked: bool) -> PlacementOutcome {
    if target == 0 {
        return PlacementOutcome::TemporarilyIneligible;
    }
    // This needs no plan, only a single group.
    let group = match machine() {
        Ok(machine) => Ok(machine.group),
        Err(Missing::Unsupported) => only_group(),
        Err(failed) => Err(failed),
    };
    match group {
        Ok(group) => outcome(select(group, thread, target, name, None, parked)),
        Err(missing) => missing.into(),
    }
}

/// Selects the processors of a tier for the calling thread. It may do so again later.
pub(super) fn this_thread_on_tier(name: &str, tier: HybridTier) -> PlacementOutcome {
    thread_local! {
        static OURS: RefCell<Option<Selection>> = const { RefCell::new(None) };
    }
    let machine = match machine() {
        Ok(machine) => machine,
        Err(missing) => return missing.into(),
    };
    let Some(topology) = machine.hybrid() else {
        return PlacementOutcome::Unsupported;
    };
    OURS.with_borrow_mut(|ours| {
        let lps = topology.tier_mask(tier);
        let selected = machine.select(sys::current_thread(), lps, name, ours.as_ref(), false);
        if let Ok(selection) = &selected {
            *ours = Some(selection.clone());
        }
        outcome(selected)
    })
}

/// The processors for an audio thread on a hybrid. The E-cores, if there are enough for its role,
/// and else the P-cores too.
fn for_audio(topology: &HybridTopology, role: AudioThread) -> u64 {
    let enough = match role {
        AudioThread::Xma => 4,
        AudioThread::OpusDsp => 1,
        AudioThread::Mixer => u32::MAX,
    };
    if topology.ring_e_mask.count_ones() >= enough {
        topology.ring_e_mask
    } else {
        topology.p_l3_mask
    }
}

/// Selects processors for an audio thread, for as long as it lives. Without different kinds of
/// cores it stays as it is.
pub fn place_audio_thread(thread: HANDLE, role: AudioThread, name: &str) {
    let Ok(machine) = machine() else {
        return;
    };
    let Some(topology) = machine.hybrid() else {
        return;
    };
    let desired = for_audio(topology, role);
    if desired == 0 {
        return;
    }
    let selected = machine.select(thread, desired, name, None, true);
    if selected.is_err_and(|error| error == PlacementOutcome::TemporarilyIneligible)
        && desired == topology.ring_e_mask
    {
        // None of the E-cores is free for it.
        let _ = machine.select(thread, topology.p_l3_mask, name, None, true);
    }
}

/// Gives the calling thread, which decodes or mixes audio, the priority and the processors for it.
pub fn start_audio_worker(name: &str) {
    // The threads that record a frame are at the highest priority, and may share its core.
    let priority = THREAD_PRIORITY_ABOVE_NORMAL;
    let thread = sys::current_thread();
    if !sys::set_priority(thread, priority) {
        tracing::warn!(
            thread = name,
            priority,
            "could not raise audio worker priority"
        );
    }
    place_audio_thread(thread, AudioThread::OpusDsp, name);
}

#[cfg(test)]
mod tests {
    use super::super::topology::tests::ultra_185h;
    use super::*;

    #[test]
    fn audio_threads_keep_off_the_low_power_cores() {
        const RING: u64 = 0xFF << 2;
        const LOW_POWER: u64 = 0b11 << 20;
        let (cores, caches) = ultra_185h();
        let of = |allowed, role| {
            for_audio(
                &HybridTopology::from_masks(&cores, &caches, allowed).unwrap(),
                role,
            )
        };
        let everything = (1 << 22) - 1;
        let main = everything & !LOW_POWER;
        assert_eq!(of(everything, AudioThread::OpusDsp), RING);
        assert_eq!(of(everything, AudioThread::Xma), RING);
        assert_eq!(of(everything, AudioThread::Mixer), main);
        // With three E-cores left, the larger work spreads out.
        let three = everything & !RING | 0b111 << 2;
        assert_eq!(of(three, AudioThread::OpusDsp), 0b111 << 2);
        assert_eq!(of(three, AudioThread::Xma), three & !LOW_POWER);
        assert_eq!(of(everything & !RING, AudioThread::OpusDsp), main & !RING);
        assert_eq!(of(LOW_POWER, AudioThread::Mixer), 0);
    }

    #[test]
    fn a_selection_is_undone_unless_it_was_replaced() {
        let thread = sys::current_thread();
        let Ok(machine) = machine() else {
            return;
        };
        let earlier = sys::thread_ids(thread).unwrap();
        let (_, allowed) = sys::thread_affinity(thread).unwrap();
        let Ok(selection) = machine.select(thread, allowed, "test", None, true) else {
            return;
        };
        assert!(same_ids(&sys::thread_ids(thread).unwrap(), &selection.ids));
        // Selecting again keeps what was there first.
        let again = machine
            .select(thread, allowed, "test", Some(&selection), true)
            .unwrap();
        assert_eq!(again.before, earlier);
        assert!(again.undo(thread));
        assert_eq!(sys::thread_ids(thread).unwrap(), earlier);

        let first = selection.ids[..1].to_vec();
        assert!(sys::select(thread, &first));
        if selection.ids.len() > 1 {
            assert!(selection.undo(thread));
            assert_eq!(sys::thread_ids(thread).unwrap(), first);
        }
    }
}
