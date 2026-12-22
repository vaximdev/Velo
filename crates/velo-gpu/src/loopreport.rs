//! The loop report (diagnostics builds, `VELO_LOOP_REPORT=1`): which
//! translated loops end at the translator's iteration limit and not by
//! their own test (`velo_shader::emit::loop_report`).
//!
//! A translation made with the switch stores, where the limit stops a
//! lane, its program's hash and the loop header's console offset into a
//! buffer every view heap shows at one slot
//! (`velo_shader::emit::loop_report_slot`, [`show`]). The buffer lies in
//! memory the CPU maps: [`report`], with the diagnostics report, says each
//! loop the first time its entry is found, and clears what it read, so an
//! entry two loops share shows both in turn.

use crate::descriptor::host::HostHeap;
use std::array;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};
use velo_shader::emit;
use velo_shader::emit::LOOP_REPORT_ENTRIES;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::host;
use crate::hostmem::Pool;

/// The buffer's dwords: four an entry.
const DWORDS: usize = LOOP_REPORT_ENTRIES as usize * 4;

struct Made {
    buffer: ID3D12Resource,
    data: usize,
}

// SAFETY: D3D12 objects are free-threaded; `data` is a persistent mapping.
unsafe impl Send for Made {}
// SAFETY: as above.
unsafe impl Sync for Made {}

static MADE: OnceLock<Option<Made>> = OnceLock::new();

fn made() -> Option<&'static Made> {
    MADE.get_or_init(|| {
        let (buffer, payload) = host()?.shared_buffer(Pool::Diagnostics, DWORDS as u64 * 4)?;
        crate::host::name(&buffer, || "loop report".into());
        tracing::debug!(
            slot = velo_shader::emit::loop_report_slot(),
            "loop report: translated loops stopped by the iteration limit are named (VELO_LOOP_REPORT)"
        );
        Some(Made { buffer, data: payload as usize })
    })
    .as_ref()
}

/// Shows the report's buffer in view heap `heap` at the slot shaders store
/// through, if the switch is on and `first_dynamic`, the heap's first
/// dynamic slot, puts that slot where shaders know it.
pub(crate) fn show(heap: &HostHeap, first_dynamic: u32) {
    if !emit::loop_report() {
        return;
    }
    let slot = emit::loop_report_slot();
    if first_dynamic + 1 != slot {
        tracing::warn!(
            first_dynamic,
            slot,
            "loop report: not shown in a view heap whose slots lie elsewhere"
        );
        return;
    }
    if let Some(created) = made() {
        heap.raw_uav_at(slot, &created.buffer, 0, DWORDS as u64 * 4);
    }
}

/// The loops found so far, by program and loop offset: the reports that
/// found each.
static FOUND: Mutex<BTreeMap<(u64, u32), u64>> = Mutex::new(BTreeMap::new());

/// Says the loops stopped by the limit since the last report.
pub(crate) fn report() {
    let Some(Some(created)) = MADE.get() else {
        return;
    };
    let payload = created.data as *mut u32;
    let mut found = FOUND.lock().unwrap_or_else(|error| error.into_inner());
    let (mut again, mut torn) = (0u64, 0u64);
    for record in 0..DWORDS / 4 {
        // SAFETY: the mapping of DWORDS dwords. Shaders store into it while it is read and
        // cleared: an entry read or cleared in the middle of a store is told by its mark, and
        // its loop stores again on its next stop.
        let from_fn_result: [u32; 4] =
            array::from_fn(|i| unsafe { payload.add(record * 4 + i).read_volatile() });
        if from_fn_result == [0; 4] {
            continue;
        }
        for index in 0..4 {
            // SAFETY: as above.
            unsafe { payload.add(record * 4 + index).write_volatile(0) };
        }
        let Some((hash, offset)) = emit::loop_report_read(from_fn_result) else {
            torn += 1;
            continue;
        };
        let reports = found.entry((hash, offset)).or_insert(0);
        *reports += 1;
        if *reports == 1 {
            tracing::warn!(
                hash = format_args!("{hash:016x}"),
                loop_at = format_args!("{offset:#x}"),
                "loop report: a translated loop was stopped by the iteration limit (said once per loop)"
            );
        } else {
            again += 1;
        }
    }
    let programs = found
        .keys()
        .map(|lookup_key| lookup_key.0)
        .collect::<BTreeSet<_>>()
        .len();
    tracing::debug!(
        loops = found.len(),
        programs,
        stopped_again = again,
        torn_entries = torn,
        "  loop report: loops stopped by the iteration limit since the start, their programs, those found again \
         since the last report, entries read in the middle of a store"
    );
}
