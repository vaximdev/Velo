//! Per-thread scratch vector reuse for `rt::record_jobs` (`VELO_RT_RECORD_SCRATCH`,
//! on by default; `0` disables).
//!
//! Lifetimes: every vector is cleared (in reverse declaration order, matching local
//! drop order) before being returned to TLS so no `ID3D12Resource`, `Arc<Holds>`,
//! `Arc<Range>`, or `Arc<Span>` lives past the call. The TLS slot is only borrowed
//! during `take()` and `give()`, so re-entrant calls on the same thread cleanly
//! allocate fresh lists without panicking.

use super::LiveRanges;
use std::cell::RefCell;
use std::env;
use std::mem;
use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use super::{Holds, Range, Span};

/// Whether `VELO_RT_RECORD_SCRATCH` is enabled (on by default; `0`/`off`/`false`/`no` disables).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !env::var("VELO_RT_RECORD_SCRATCH").is_ok_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
    })
}

/// An instance table of `record_jobs` (job index, (instances GPU VA, holds, ranges)).
pub(super) type Table = (usize, (u64, Arc<Holds>, Arc<LiveRanges>));
/// A build of `record_jobs` (description, job index, compacted size qword slot).
pub(super) type Desc = (
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    usize,
    Option<u32>,
);
/// Per-build scratch location, scratch byte size, and result byte size (`BuildBatch`).
pub(super) type BuildMem = (Result<u64, u64>, u64, u64);
/// A top level built (dest, buffer, address, span, holds, build_gen).
pub(super) type Top = (
    u64,
    ID3D12Resource,
    u64,
    Option<Arc<Span>>,
    Option<Arc<Holds>>,
    u64,
);

/// `record_jobs`' reusable lists.
#[derive(Default)]
pub(super) struct Lists {
    pub(super) written: Vec<ID3D12Resource>,
    pub(super) tables: Vec<Table>,
    pub(super) barriers: Vec<D3D12_RESOURCE_BARRIER>,
    pub(super) descs: Vec<Desc>,
    pub(super) scratch_at: Vec<BuildMem>,
    pub(super) writes: Vec<(usize, Arc<Range>)>,
    pub(super) tops: Vec<Top>,
    pub(super) rt_ranges: Vec<(u64, u64)>,
}

thread_local! {
    static KEPT: RefCell<Lists> = RefCell::new(Lists::default());
}

/// Takes this thread's cached lists from its last call (or fresh ones if off / re-entrant).
pub(super) fn take() -> Lists {
    if !on() {
        return Lists::default();
    }
    KEPT.try_with(|k| {
        k.try_borrow_mut()
            .map(|mut item| mem::take(&mut *item))
            .unwrap_or_default()
    })
    .unwrap_or_default()
}

impl Lists {
    /// Clears all lists in reverse declaration order so no GPU resources or `Arc`s
    /// outlive the call, then returns their heap allocations to TLS.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn give(
        mut self,
        stored: Vec<ID3D12Resource>,
        tables: Vec<Table>,
        barriers: Vec<D3D12_RESOURCE_BARRIER>,
        descriptors: Vec<Desc>,
        scratch_at: Vec<BuildMem>,
        writes: Vec<(usize, Arc<Range>)>,
        tops: Vec<Top>,
        rt_ranges: Vec<(u64, u64)>,
    ) {
        (self.written, self.tables, self.barriers, self.descs) =
            (stored, tables, barriers, descriptors);
        (self.scratch_at, self.writes, self.tops, self.rt_ranges) =
            (scratch_at, writes, tops, rt_ranges);
        self.rt_ranges.clear();
        self.tops.clear();
        self.writes.clear();
        self.scratch_at.clear();
        self.descs.clear();
        self.barriers.clear();
        self.tables.clear();
        self.written.clear();
        if on() {
            let _ = KEPT.try_with(|k| {
                if let Ok(mut g) = k.try_borrow_mut() {
                    *g = self;
                }
            });
        }
    }
}
