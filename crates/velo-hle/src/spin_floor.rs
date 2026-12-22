//! Optional spin before a title critical section's normal blocking enter.
//! The process keeps the title's requested initialization count and flags.

use crate::modules::placement;
use std::env;
use std::hint;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicPtr;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use velo_core::phase;
use velo_pe::ImportSymbol;
use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::System::Threading::{
    CRITICAL_SECTION, EnterCriticalSection, GetCurrentProcess, GetProcessAffinityMask,
    TryEnterCriticalSection,
};

// The eight busy SysDependency workers, title-main, and one render or
// housekeeping thread. Reserve the current recorder count during overlap.
const UPDATE_RESERVE: u32 = 10;
const MAX_FLOOR: u32 = 16_384;
static FLOOR: AtomicU32 = AtomicU32::new(0);
static AVAILABLE: AtomicU32 = AtomicU32::new(0);
static RECORDERS: AtomicU32 = AtomicU32::new(8);
static TRACKING: AtomicBool = AtomicBool::new(false);

pub fn configure() {
    let Some(raw) = env::var_os("VELO_CS_SPIN_FLOOR") else {
        return;
    };
    let Some(floor) = raw
        .to_str()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|&value| value <= MAX_FLOOR)
    else {
        tracing::warn!(value = %raw.to_string_lossy(), "VELO_CS_SPIN_FLOOR requires an integer from 0 through {MAX_FLOOR}");
        return;
    };
    if floor == 0 {
        return;
    }
    let (mut bit_mask, mut system) = (0, 0);
    if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut bit_mask, &mut system) } == 0 {
        return;
    }
    let logical = placement::critical_title_mask(bit_mask).count_ones();
    AVAILABLE.store(logical, Relaxed);
    FLOOR.store(floor, Relaxed);
    phase::enable_run_phases_tracking();
    tracing::info!(
        floor,
        logical_processors = logical,
        "title critical-section spin floor configured"
    );
}

pub fn enabled() -> bool {
    FLOOR.load(Relaxed) != 0
}

pub fn set_recorders(recorders: u32, tracking: bool) {
    RECORDERS.store(recorders, Relaxed);
    TRACKING.store(tracking, Relaxed);
}

fn allowed(floor: u32, initial: u32, available: u32, recorders: u32, render_active: bool) -> u32 {
    if initial <= 1 && available > UPDATE_RESERVE + if render_active { recorders } else { 0 } {
        floor
    } else {
        0
    }
}

/// Extra probes for a guest lock with an original spin setting of zero or one.
pub fn budget(initial: u32) -> u32 {
    let floor = FLOOR.load(Relaxed);
    if floor == 0 || initial > 1 {
        return 0;
    }
    allowed(
        floor,
        initial,
        AVAILABLE.load(Relaxed),
        RECORDERS.load(Relaxed),
        !TRACKING.load(Relaxed) || phase::in_run_phases(),
    )
}

pub(crate) fn enter_override(dll: &str, symbol: &ImportSymbol) -> Option<usize> {
    if FLOOR.load(Relaxed) == 0 {
        return None;
    }
    let ImportSymbol::Name { name, .. } = symbol else {
        return None;
    };
    let dll = dll.to_ascii_lowercase();
    (name == "EnterCriticalSection"
        && (matches!(dll.as_str(), "kernel32.dll" | "kernelbase.dll")
            || dll.starts_with("api-ms-win-core-synch-")))
    .then_some(enter as *const () as usize)
}

unsafe extern "system" fn enter(lock: *mut CRITICAL_SECTION) {
    // Windows publishes SpinCount in the CRITICAL_SECTION layout. Only use
    // raw zero and one, leaving platform-specific flags and dynamic counts
    // to Windows. TryEnterCriticalSection preserves recursive acquisition.
    let spin_count = unsafe {
        (&raw const (*lock).SpinCount)
            .cast::<AtomicUsize>()
            .as_ref()
    };
    let initial = spin_count.map_or(usize::MAX, |value| value.load(Relaxed));
    let probes = budget(u32::try_from(initial).unwrap_or(u32::MAX));
    if probes != 0 {
        let last_error = unsafe { GetLastError() };
        // One initial try catches uncontended and recursive entry. Only
        // poll the Windows owner field after contention, leaving the owner
        // free to write its cache line and release the section.
        let holder = unsafe { AtomicPtr::from_ptr(&raw mut (*lock).OwningThread) };
        if unsafe { TryEnterCriticalSection(lock) } != 0 {
            unsafe { SetLastError(last_error) };
            return;
        }
        for _ in 0..probes {
            if holder.load(Relaxed).is_null() && unsafe { TryEnterCriticalSection(lock) } != 0 {
                unsafe { SetLastError(last_error) };
                return;
            }
            hint::spin_loop();
        }
        unsafe { SetLastError(last_error) };
    }
    unsafe { EnterCriticalSection(lock) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floor_respects_guest_setting_and_recorder_headroom() {
        assert_eq!(allowed(1500, 0, 16, 8, false), 1500);
        assert_eq!(allowed(1500, 1, 16, 5, true), 1500);
        assert_eq!(allowed(1500, 0, 16, 6, true), 0);
        assert_eq!(allowed(1500, 0, 10, 1, false), 0);
        assert_eq!(allowed(1500, 2, 24, 8, false), 0);
        assert_eq!(allowed(0, 0, 16, 1, true), 0);
    }
}
