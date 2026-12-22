//! Incremental cold driver-cache working-set trimmer (`VELO_RAM_TRIM`).
//!
//! NVIDIA's D3D12 shader cache (`*.nvph` / `DXCache` / `GLCache` / `D3DSCache`)
//! stays mapped as multi-GB clean read-only file views (`MEM_MAPPED`) long after
//! shader warmup, pushing Windows to page out private game/layer pages on 16 GB
//! RAM systems.
//!
//! On a low-priority background thread poked from `host::sweep()`, this module
//! walks `MEM_MAPPED` read-only views and calls `VirtualUnlock` in bounded
//! `4 MiB` / `<= 2 ms` slices — **strictly gated off whenever pipeline workers
//! are compiling (`crate::pipeline::make::busy()`)** to avoid `NvMemMapStoragex`
//! lock stalls.

use crate::pipeline::make;
use std::env;
use std::mem;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread::Builder;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY,
    VirtualQuery, VirtualUnlock,
};
use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
};

const SLICE_BYTES: usize = 4 << 20; // 4 MiB per VirtualUnlock slice
const BUDGET_MS: u64 = 2; // <= 2 ms per sweep pass
const MIN_VIEW_BYTES: usize = 16 << 20; // ignore small mapped views (< 16 MiB)
const PASS_INTERVAL_S: u64 = 15; // full address-space sweep cadence

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_enabled(env::var("VELO_RAM_TRIM").ok().as_deref()))
}

fn parse_enabled(contents: Option<&str>) -> bool {
    contents.map(str::trim).is_some_and(|value| {
        ["1", "on", "true", "yes"]
            .iter()
            .any(|enabled| value.eq_ignore_ascii_case(enabled))
    })
}

fn is_driver_cache_path(file_path: &str) -> bool {
    let lower = file_path.to_ascii_lowercase();
    lower.ends_with(".nvph")
        || lower.contains("\\nvidia\\dxcache\\")
        || lower.contains("\\nvidia\\glcache\\")
        || lower.contains("\\d3dscache\\")
        || lower.contains("\\amd\\dxcache\\")
}

fn available_ram_mb() -> u64 {
    let mut memory = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..unsafe { mem::zeroed() }
    };
    // SAFETY: `dwLength` initialized to exact struct size.
    if unsafe { GlobalMemoryStatusEx(&mut memory) } != 0 {
        memory.ullAvailPhys >> 20
    } else {
        u64::MAX
    }
}

static POKE: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);

/// Wakes the background driver-cache trimmer (called at most once/second from `host::sweep`).
pub(crate) fn poke() {
    if !enabled() {
        return;
    }
    let pair = POKE.get_or_init(|| (Mutex::new(false), Condvar::new()));
    if !STARTED.swap(true, Ordering::AcqRel) {
        let _ = Builder::new()
            .name("velo-ramtrim".into())
            .spawn(worker_loop);
    }
    if let Ok(mut waiting) = pair.0.try_lock() {
        *waiting = true;
        pair.1.notify_one();
    }
}

fn worker_loop() {
    // SAFETY: plain call on our own background thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
    let Some(pair) = POKE.get() else {
        return;
    };
    let mut cursor: usize = 0;
    let mut last_pass_finished = Instant::now() - Duration::from_secs(PASS_INTERVAL_S);
    let mut total_unlocked_mb: u64 = 0;

    loop {
        {
            let mut waiting = pair.0.lock().unwrap_or_else(|error| error.into_inner());
            while !*waiting {
                waiting = pair
                    .1
                    .wait(waiting)
                    .unwrap_or_else(|error| error.into_inner());
            }
            *waiting = false;
        }
        // Strictly pause whenever pipeline workers are actively compiling so
        // we never contend on NVIDIA's `NvMemMapStoragex.dll` cache locks.
        if make::busy() {
            continue;
        }
        // If we finished a full sweep recently and RAM is comfortable (> 4 GiB
        // available), wait for the next sweep interval.
        if cursor == 0
            && last_pass_finished.elapsed() < Duration::from_secs(PASS_INTERVAL_S)
            && available_ram_mb() > 4096
        {
            continue;
        }
        let proc_handle: HANDLE = unsafe { GetCurrentProcess() };
        let began = Instant::now();
        let mut unlocked_this_tick: usize = 0;
        let mut name_buffer = [0u16; 512];

        while began.elapsed() < Duration::from_millis(BUDGET_MS) {
            if make::busy() {
                break;
            }
            let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
            // SAFETY: querying our own process address space.
            let actual = unsafe {
                VirtualQuery(
                    cursor as *const _,
                    &mut mbi,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if actual == 0 || mbi.RegionSize == 0 {
                cursor = 0;
                last_pass_finished = Instant::now();
                break;
            }
            let base = mbi.BaseAddress as usize;
            let region_end = base.saturating_add(mbi.RegionSize);

            if mbi.State == MEM_COMMIT
                && mbi.Type == MEM_MAPPED
                && mbi.RegionSize >= MIN_VIEW_BYTES
                && (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) == 0
                && (mbi.Protect & 0xff) == PAGE_READONLY
            {
                let n = unsafe {
                    K32GetMappedFileNameW(
                        proc_handle,
                        mbi.AllocationBase,
                        name_buffer.as_mut_ptr(),
                        name_buffer.len() as u32,
                    )
                } as usize;
                if n > 0 && n <= name_buffer.len() {
                    let file_path = String::from_utf16_lossy(&name_buffer[..n]);
                    if is_driver_cache_path(&file_path) {
                        let mut off = cursor.max(base);
                        while off < region_end && began.elapsed() < Duration::from_millis(BUDGET_MS)
                        {
                            if make::busy() {
                                break;
                            }
                            let chunk = (region_end - off).min(SLICE_BYTES);
                            // SAFETY: verified committed read-only mapped file view;
                            // `VirtualUnlock` gently hints Windows to move clean
                            // pages to standby without unmapping or faulting.
                            unsafe {
                                let _ = VirtualUnlock(off as *const _, chunk);
                            }
                            off += chunk;
                            unlocked_this_tick += chunk;
                        }
                        if off < region_end {
                            cursor = off;
                            break;
                        }
                    }
                }
            }

            if region_end <= cursor {
                cursor = 0;
                last_pass_finished = Instant::now();
                break;
            }
            cursor = region_end;
        }

        if unlocked_this_tick > 0 {
            total_unlocked_mb += (unlocked_this_tick as u64) >> 20;
            tracing::debug!(
                slice_mib = unlocked_this_tick >> 20,
                total_mib = total_unlocked_mb,
                "ramtrim: softened cold driver shader-cache working set"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_driver_cache_path, parse_enabled};

    #[test]
    fn trimmer_is_off_unless_asked_for() {
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("no"),
            Some("2"),
        ] {
            assert!(!parse_enabled(off), "{off:?}");
        }
        for enabled in ["1", " 1 ", "on", "TRUE", "yes"] {
            assert!(parse_enabled(Some(enabled)), "{enabled:?}");
        }
    }

    #[test]
    fn identifies_driver_cache_paths_only() {
        assert!(is_driver_cache_path(
            r"\Device\HarddiskVolume3\Users\foo\AppData\LocalLow\NVIDIA\PerDriverVersion\DXCache\abc.nvph"
        ));
        assert!(is_driver_cache_path(
            r"\Device\HarddiskVolume3\Users\foo\AppData\Local\NVIDIA\GLCache\xyz.bin"
        ));
        assert!(is_driver_cache_path(
            r"\Device\HarddiskVolume3\Users\foo\AppData\Local\D3DSCache\foo.val"
        ));
        assert!(!is_driver_cache_path(
            r"\Device\HarddiskVolume3\game\title_app.exe"
        ));
        assert!(!is_driver_cache_path(
            r"\Device\HarddiskVolume3\Windows\System32\d3d12.dll"
        ));
    }
}
