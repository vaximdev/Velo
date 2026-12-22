//! OS / D3D12 commit-refusal & `E_OUTOFMEMORY` emergency reclaim + single retry
//! (`VELO_COMMIT_GIVE_BACK`, default ON).
//!
//! When D3D12 refuses a heap or committed resource allocation due to VRAM or
//! Windows process commit exhaustion (`E_OUTOFMEMORY` / commitment limit),
//! this module runs a single lock-free/re-entrancy-safe synchronous reclaim
//! pass (draining completed retirements, relieving spill/kept caches, running
//! an urgent trim pass, and releasing idle host mip-read pool pages) and
//! retries the allocation strictly **once**.

use super::relieve;
use super::trim;
use super::trim_spill_caches;
use crate::card_pool;
use crate::heaps;
use crate::host;
use crate::mips;
use crate::rt;
use crate::texheap;
use std::cell::Cell;
use std::env;
use std::ffi::OsStr;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::HRESULT;

/// `E_OUTOFMEMORY` (`0x8007000E`).
const HR_E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_NOT_ENOUGH_MEMORY = 8)` (`0x80070008`).
const HR_NOT_ENOUGH_MEMORY: i32 = 0x8007_0008_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_COMMITMENT_LIMIT = 1455)` (`0x800705AF`).
const HR_COMMITMENT_LIMIT: i32 = 0x8007_05AF_u32 as i32;

pub(crate) fn parse_give_back_enabled(value: Option<&OsStr>) -> bool {
    !matches!(
        velo_core::switch::word_in(
            "VELO_COMMIT_GIVE_BACK",
            value,
            &["0", "off", "false", "no", "1", "on", "true", "yes"],
        ),
        Some("0" | "off" | "false" | "no")
    )
}

/// Whether D3D12/OS commit-refusal trim + single retry is enabled
/// (`VELO_COMMIT_GIVE_BACK`, default ON; `0|off|false|no` disables).
pub(crate) fn give_back_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_give_back_enabled(env::var_os("VELO_COMMIT_GIVE_BACK").as_deref());
        tracing::info!(
            on,
            "card memory: OS/D3D12 commit-refusal reclaim + single retry {} (VELO_COMMIT_GIVE_BACK)",
            if on { "on" } else { "off" }
        );
        on
    })
}

/// Returns whether `hr` indicates an OS/D3D12 out-of-memory or commit-limit
/// refusal (never true for `DXGI_ERROR_DEVICE_REMOVED`, `E_INVALIDARG`, etc.).
#[inline]
pub(crate) fn is_oom_hresult(hr: HRESULT) -> bool {
    matches!(
        hr.0,
        HR_E_OUTOFMEMORY | HR_NOT_ENOUGH_MEMORY | HR_COMMITMENT_LIMIT
    )
}

thread_local! {
    static GIVING: Cell<bool> = const { Cell::new(false) };
}

struct GivingGuard;

impl GivingGuard {
    fn try_enter() -> Option<Self> {
        GIVING.with(|g| {
            if g.get() {
                None
            } else {
                g.set(true);
                Some(Self)
            }
        })
    }
}

impl Drop for GivingGuard {
    fn drop(&mut self) {
        GIVING.with(|g| g.set(false));
    }
}

static COMMIT_REFUSED: AtomicU64 = AtomicU64::new(0);
static COMMIT_RECOVERED: AtomicU64 = AtomicU64::new(0);
static COMMIT_REFUSED_AGAIN: AtomicU64 = AtomicU64::new(0);
static COMMIT_RECLAIMED_BYTES: AtomicU64 = AtomicU64::new(0);

/// Snapshot of commit-refusal recovery counters for diagnostics & tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CommitStats {
    pub(crate) refused: u64,
    pub(crate) recovered: u64,
    pub(crate) refused_again: u64,
    pub(crate) reclaimed_bytes: u64,
}

pub(crate) fn stats() -> CommitStats {
    CommitStats {
        refused: COMMIT_REFUSED.load(Ordering::Relaxed),
        recovered: COMMIT_RECOVERED.load(Ordering::Relaxed),
        refused_again: COMMIT_REFUSED_AGAIN.load(Ordering::Relaxed),
        reclaimed_bytes: COMMIT_RECLAIMED_BYTES.load(Ordering::Relaxed),
    }
}

fn log_allowed() -> bool {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut latest = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if latest.is_some_and(|location| location.elapsed() < Duration::from_secs(5)) {
        return false;
    }
    *latest = Some(Instant::now());
    true
}

/// Runs one synchronous emergency reclaim pass across fence-completed
/// retirements, spill caches, proactive trim sources, empty heaps, and host
/// mip-read pool blocks.
///
/// **Callers MUST NOT hold internal pool mutexes (`POOLS`, `BUFFERS`,
/// `TEXTURES`, etc.) across this call.**
pub(crate) fn reclaim_emergency() -> u64 {
    let Some(_guard) = GivingGuard::try_enter() else {
        return 0;
    };
    let mut reclaimed = 0u64;
    host::drain_completed_retired();
    relieve();
    reclaimed = reclaimed.saturating_add(trim::trim_urgent());
    trim_spill_caches();
    reclaimed = reclaimed.saturating_add(texheap::drain_spare(0));
    reclaimed = reclaimed.saturating_add(heaps::drain_empty_card_heaps(0));
    rt::trim_spare_slabs();
    card_pool::trim(0);
    mips::trim_idle(Instant::now(), Duration::ZERO);
    host::drain_completed_retired();
    reclaimed
}

/// Runs `attempt` and, on an OOM/commit refusal when `enabled` is true, runs
/// `reclaim` once and retries `attempt` strictly **once**.
///
/// Exported as a pure generic seam so unit & mutation tests can verify exact
/// single-retry semantics, counter increments, and `VELO_COMMIT_GIVE_BACK=0`
/// bypass deterministically.
pub(crate) fn retry_once_with<T, E>(
    enabled: bool,
    what: &str,
    bytes: u64,
    is_oom: impl Fn(&E) -> bool,
    reclaim: impl FnOnce() -> u64,
    mut attempt: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let err = match attempt() {
        Ok(v) => return Ok(v),
        Err(error) => error,
    };
    if !is_oom(&err) {
        return Err(err);
    }
    COMMIT_REFUSED.fetch_add(1, Ordering::Relaxed);
    if !enabled || GIVING.with(Cell::get) {
        return Err(err);
    }
    trim::wake();
    let reclaimed = reclaim();
    match attempt() {
        Ok(v) => {
            COMMIT_RECOVERED.fetch_add(1, Ordering::Relaxed);
            COMMIT_RECLAIMED_BYTES.fetch_add(reclaimed, Ordering::Relaxed);
            if log_allowed() {
                tracing::warn!(
                    what,
                    requested_mb = bytes >> 20,
                    reclaimed_mb = reclaimed >> 20,
                    recovered_total = COMMIT_RECOVERED.load(Ordering::Relaxed),
                    "card memory: D3D12 allocation recovered on single retry after emergency reclaim"
                );
            }
            Ok(v)
        }
        Err(err2) => {
            COMMIT_REFUSED_AGAIN.fetch_add(1, Ordering::Relaxed);
            if log_allowed() {
                tracing::warn!(
                    what,
                    requested_mb = bytes >> 20,
                    reclaimed_mb = reclaimed >> 20,
                    refused_again_total = COMMIT_REFUSED_AGAIN.load(Ordering::Relaxed),
                    "card memory: D3D12 allocation still refused after emergency reclaim and single retry"
                );
            }
            Err(err2)
        }
    }
}

/// Production convenience wrapper around [`retry_once_with`] for D3D12
/// `windows::core::Result<T>` allocations.
pub(crate) fn retry_d3d12_oom<T>(
    contents: &str,
    raw_bytes: u64,
    attempt: impl FnMut() -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    retry_once_with(
        give_back_on(),
        contents,
        raw_bytes,
        |error: &windows::core::Error| is_oom_hresult(error.code()),
        reclaim_emergency,
        attempt,
    )
}

/// Compact summary appended to `cardmem::line()`.
pub(crate) fn summary_line() -> String {
    let statistics_result = stats();
    format!(
        "; commit give-back (VELO_COMMIT_GIVE_BACK={}): {} refused, {} recovered ({} MB reclaimed), {} refused again",
        if give_back_on() { "on" } else { "off" },
        statistics_result.refused,
        statistics_result.recovered,
        statistics_result.reclaimed_bytes >> 20,
        statistics_result.refused_again,
    )
}
