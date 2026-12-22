//! Boot-time expansion of the title's 48-byte render record pool
//! (`g_heap_events_pool` in GPU slab R3) and 32-byte GPU record pool
//! (`DAT_148f23608[9]`, stride 32, hash `0x037D22C8` in GPU slab R4).
//!
//! Fixes repeatable `0xC0000005` write `+0x10` crashes at `title+0x4F3FC13`
//! (`FUN_144f3fad0` dereferencing NULL after hitting the `0x1FFFF` empty
//! free-list sentinel when all 20,000 stock 48-byte render records or the
//! 32-byte GPU record pool are simultaneously live near dense NPC scenes).
//!
//! Configuration (`VELO_RECORD_POOL`):
//! - Unset / `1` / `on` / `true` / `auto`: enabled (default). Grows the 48-byte
//!   render record pool to 40,000 entries (2x stock, matching the 40,000-slot
//!   per-frame BSS deferred-free ring at `title+0x8F71F58`) and grows the
//!   32-byte GPU record pool (`pool[9]`, cap 40,000).
//! - `0` / `off` / `false` / `no`: disabled (leave stock capacities untouched).
//! - Explicit integer (e.g. `32000`): target count for both pools, clamped to
//!   `20_000..=40_000` (bounded by the 40,000-slot static BSS per-frame
//!   deferred-free ring, as well as strictly below `u16::MAX`, `0x1FFFF`, and
//!   `0x600000 / 48` checked in `FUN_140cc0f80`).

use std::env;
use std::mem;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use velo_game::hooks;

use velo_game::hooks::{Function, RecordPools};

/// Extra bytes added to GPU slabs R3 and R4 before `FUN_145c5ff00` allocates
/// them (4 MiB each, rounded to 64 KiB by the title).
const R3_EXTRA_BYTES: u64 = 4 * 1024 * 1024;
const R4_EXTRA_BYTES: u64 = 4 * 1024 * 1024;
/// Alignment and safety headroom reserved inside each extra slab allocation.
const SLAB_HEADROOM_BYTES: u64 = 1024 * 1024;

const RECORD48_STRIDE: u64 = 48;
const RECORD32_STRIDE: u64 = 32;

/// Stock 48-byte record pool count (20,000); we never shrink below stock.
const MIN_RECORD_COUNT: u32 = 20_000;
/// Default expanded count: 2x stock and equal to the 40,000-slot static BSS
/// per-frame deferred-free ring capacity (`0x27108 = 40_000 * 4 + 8`).
const DEFAULT_RECORD_COUNT: u32 = 40_000;
/// Hard ceiling matching the 40,000-slot static BSS per-frame deferred-free
/// ring (strictly below `u16::MAX`, `0x1FFFF` sentinel, and `0x60_0000 / 48`).
const MAX_RECORD_COUNT: u32 = 40_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolConfig {
    Default,
    Explicit(u32),
}

struct At {
    rp: RecordPools,
    base: usize,
    cfg: PoolConfig,
}

static AT: OnceLock<At> = OnceLock::new();
static SLABS_GROWN: AtomicBool = AtomicBool::new(false);
static LOGGED_RECORD32: AtomicBool = AtomicBool::new(false);

static ORIG_GPU_SLABS_INIT: AtomicUsize = AtomicUsize::new(0);
static ORIG_FRAMEHEAP_LAYOUT_INIT: AtomicUsize = AtomicUsize::new(0);
static ORIG_GPUPOOL_COUNT_LOOKUP: AtomicUsize = AtomicUsize::new(0);

fn at() -> &'static At {
    AT.get().expect("poolfix hooks installed before title runs")
}

/// Parses `VELO_RECORD_POOL`: unset/`1`/`on`/`true`/`auto` -> `Default`,
/// `0`/`off`/`false`/`no` -> `None`, integer -> clamped `Explicit(n)`.
fn parse_config(value: Option<&str>) -> Result<Option<PoolConfig>, String> {
    let Some(raw_value) = value else {
        return Ok(Some(PoolConfig::Default));
    };
    let trimmed = raw_value.trim();
    if trimmed.is_empty() {
        return Ok(Some(PoolConfig::Default));
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(None),
        "1" | "on" | "true" | "auto" | "yes" => Ok(Some(PoolConfig::Default)),
        _ => match trimmed.parse::<u32>() {
            Ok(0) => Ok(None),
            Ok(n) => Ok(Some(PoolConfig::Explicit(
                n.clamp(MIN_RECORD_COUNT, MAX_RECORD_COUNT),
            ))),
            Err(_) => Err(format!("invalid VELO_RECORD_POOL={raw_value:?}")),
        },
    }
}

/// Computes a safe grown count strictly bounded by `MAX_RECORD_COUNT` and the
/// extra slab bytes available for `stride`-byte entries. Never shrinks `stock`
/// and leaves `stock == 0` untouched.
fn bounded_target(stock: u32, desired: u32, stride: u64, extra_slab_bytes: u64) -> u32 {
    if stock == 0 {
        return 0;
    }
    let usable = extra_slab_bytes.saturating_sub(SLAB_HEADROOM_BYTES);
    let maximum_delta = (usable / stride).min(u64::from(u32::MAX)) as u32;
    let budget_cap = stock.saturating_add(maximum_delta).min(MAX_RECORD_COUNT);
    desired.min(budget_cap).max(stock)
}

fn record48_target_count(stock: u32, config: PoolConfig) -> u32 {
    let desired = match config {
        PoolConfig::Default => DEFAULT_RECORD_COUNT,
        PoolConfig::Explicit(explicit) => explicit,
    };
    bounded_target(stock, desired, RECORD48_STRIDE, R3_EXTRA_BYTES)
}

fn record32_target_count(stock: u32, config: PoolConfig) -> u32 {
    let desired = match config {
        // Double stock (floor 40,000) so `pool[9]` always gains real headroom even
        // if gameconfig already configured >20,000 entries.
        PoolConfig::Default => DEFAULT_RECORD_COUNT.max(stock.saturating_mul(2)),
        PoolConfig::Explicit(explicit) => explicit,
    };
    bounded_target(stock, desired, RECORD32_STRIDE, R4_EXTRA_BYTES)
}

/// Hook 1 (`0x5C5FF00`): expands the R3 and R4 slab sizes by +4 MiB each before
/// the title allocates its unified GPU slabs. If allocation fails on a tight-RAM
/// host, restores the original sizes, leaves `SLABS_GROWN = false`, and retries.
extern "system" fn hook_gpu_slabs_init() -> u64 {
    let at_result = at();
    let initial: extern "system" fn() -> u64 =
        unsafe { mem::transmute(ORIG_GPU_SLABS_INIT.load(Ordering::Acquire)) };
    let r3_pointer = (at_result.base + at_result.rp.r3_slab_size) as *mut u64;
    let r4_pointer = (at_result.base + at_result.rp.r4_slab_size) as *mut u64;

    // SAFETY: `r3_slab_size` and `r4_slab_size` are the title's own u64 slab size
    // globals read exclusively by `FUN_145c5ff00` once during boot.
    let (old_r3, old_r4) = unsafe { (r3_pointer.read_unaligned(), r4_pointer.read_unaligned()) };
    if old_r3 == 0 || old_r4 == 0 {
        return initial();
    }

    let new_r3 = old_r3.saturating_add(R3_EXTRA_BYTES);
    let new_r4 = old_r4.saturating_add(R4_EXTRA_BYTES);
    unsafe {
        r3_pointer.write_unaligned(new_r3);
        r4_pointer.write_unaligned(new_r4);
    }

    let result = initial();
    if (result as u8) != 0 {
        SLABS_GROWN.store(true, Ordering::Release);
        tracing::info!(
            "poolfix: grew GPU slabs R3 {} -> {} MiB, R4 {} -> {} MiB",
            old_r3 >> 20,
            new_r3 >> 20,
            old_r4 >> 20,
            new_r4 >> 20
        );
        return result;
    }

    // `FUN_145c5ff00` already tore down and zeroed its partial allocation via
    // `FUN_142481c30`; restore stock slab sizes and retry cleanly.
    SLABS_GROWN.store(false, Ordering::Release);
    unsafe {
        r3_pointer.write_unaligned(old_r3);
        r4_pointer.write_unaligned(old_r4);
    }
    tracing::warn!(
        "poolfix: expanded R3/R4 slab allocation failed; retrying with stock slab sizes"
    );
    initial()
}

/// Hook 2 (`0x0CC8170`): deepens the 48-byte render record pool count inside the
/// stack config block passed by `FUN_140cba630` before `FUN_140cc8170` slices R3
/// and sets `DAT_1477ae300`.
extern "system" fn hook_frameheap_layout_init(
    config_pointer: usize,
    r4_bytes: usize,
    parameter_3: i32,
) {
    let at_result = at();
    let initial: extern "system" fn(usize, usize, i32) =
        unsafe { mem::transmute(ORIG_FRAMEHEAP_LAYOUT_INIT.load(Ordering::Acquire)) };

    if SLABS_GROWN.load(Ordering::Acquire) && config_pointer != 0 {
        let count_pointer = (config_pointer + at_result.rp.record48_count_offset) as *mut u32;
        // SAFETY: `cfg_ptr` is the live stack config block built by `FUN_140cba630`;
        // `+0x18` is the u32 48-byte render record pool entry count.
        let old_n = unsafe { count_pointer.read_unaligned() };
        let new_n = record48_target_count(old_n, at_result.cfg);
        if new_n > old_n {
            unsafe { count_pointer.write_unaligned(new_n) };
            let extra_kib = (u64::from(new_n - old_n) * RECORD48_STRIDE) >> 10;
            tracing::info!(
                "poolfix: 48-byte render record pool {old_n} -> {new_n} (+{extra_kib} KiB in R3)"
            );
        }
    }

    initial(config_pointer, r4_bytes, parameter_3);
}

/// Hook 3 (`0x50CEF10`): deepens the 32-byte GPU record pool (`pool[9]`) across
/// all four title consumers (R4 sizing, `atMemoryPool` setup, and gfx/compute
/// SRV binds).
extern "system" fn hook_gpupool_count_lookup(pool_idx: u32) -> u32 {
    let at_result = at();
    let initial: extern "system" fn(u32) -> u32 =
        unsafe { mem::transmute(ORIG_GPUPOOL_COUNT_LOOKUP.load(Ordering::Acquire)) };
    let stock = initial(pool_idx);

    if pool_idx == at_result.rp.record32_pool_index && SLABS_GROWN.load(Ordering::Acquire) {
        let grown = record32_target_count(stock, at_result.cfg);
        if grown > stock && !LOGGED_RECORD32.swap(true, Ordering::AcqRel) {
            let extra_kib = (u64::from(grown - stock) * RECORD32_STRIDE) >> 10;
            tracing::info!(
                "poolfix: 32-byte GPU record pool[{pool_idx}] {stock} -> {grown} (+{extra_kib} KiB in R4)"
            );
        }
        return grown;
    }

    stock
}

/// Atomically installs all three detours; if any fails, rolls back every
/// previously placed detour and clears its trampoline pointer.
fn install_all_atomic<FDetour, FRestore>(
    base: usize,
    detours: &[(&str, Function, usize, &AtomicUsize); 3],
    mut apply_detour: FDetour,
    mut restore_bytes: FRestore,
) -> Result<usize, String>
where
    FDetour: FnMut(usize, &[u8], &[usize], usize, &AtomicUsize) -> Result<(), String>,
    FRestore: FnMut(usize, &[u8]),
{
    let mut positioned: Vec<(usize, &'static [u8], &AtomicUsize)> =
        Vec::with_capacity(detours.len());
    for &(name, item, hook, initial) in detours {
        if let Err(error) = apply_detour(
            base + item.rva,
            item.entry,
            item.rip_relative,
            hook,
            initial,
        ) {
            for (address, orig_bytes, orig_tramp) in positioned.into_iter().rev() {
                restore_bytes(address, orig_bytes);
                orig_tramp.store(0, Ordering::Release);
            }
            return Err(format!(
                "{name} at title+{:#x} not detoured: {error}; rolled back all poolfix hooks",
                item.rva
            ));
        }
        positioned.push((base + item.rva, item.entry, initial));
    }
    Ok(positioned.len())
}

unsafe fn restore_code_bytes(target: usize, initial: &[u8]) {
    let mut current = vec![0u8; initial.len()];
    // SAFETY: mapped code verified readable at `target`.
    unsafe {
        core::ptr::copy_nonoverlapping(target as *const u8, current.as_mut_ptr(), initial.len())
    };
    if current != initial {
        if let Err(e) = unsafe { velo_loader::patch(target, &current, initial) } {
            tracing::error!("poolfix: rollback at {target:#x} failed: {e}");
        }
    }
}

/// Installs the render record pool and 32-byte GPU record pool expansion hooks
/// before title code runs.
pub fn install(blake3_hex: &str, base: usize) {
    let raw_value = env::var("VELO_RECORD_POOL").ok();
    let cfg = match parse_config(raw_value.as_deref()) {
        Ok(Some(config)) => config,
        Ok(None) => {
            tracing::info!("poolfix: disabled (VELO_RECORD_POOL=0/off)");
            return;
        }
        Err(why) => {
            tracing::warn!("poolfix: {why}; using default expansion");
            PoolConfig::Default
        }
    };

    let Some(rp) = hooks::hooks(blake3_hex).and_then(|value| value.record_pools) else {
        tracing::debug!("poolfix: no hook table for this build");
        return;
    };

    let expected: [(&str, usize, &[u8]); 3] = [
        (
            "gpu_slabs_init",
            rp.gpu_slabs_init.rva,
            rp.gpu_slabs_init.entry,
        ),
        (
            "frameheap_layout_init",
            rp.frameheap_layout_init.rva,
            rp.frameheap_layout_init.entry,
        ),
        (
            "gpupool_count_lookup",
            rp.gpupool_count_lookup.rva,
            rp.gpupool_count_lookup.entry,
        ),
    ];
    for (name, rva, want) in expected {
        // SAFETY: mapped title image before any title thread runs.
        let actual = unsafe { core::slice::from_raw_parts((base + rva) as *const u8, want.len()) };
        if actual != want {
            tracing::warn!(
                "poolfix: title+{rva:#x} ({name}) bytes do not match this build; left out"
            );
            return;
        }
    }

    let detours: [(&str, Function, usize, &AtomicUsize); 3] = [
        (
            "gpu_slabs_init",
            rp.gpu_slabs_init,
            hook_gpu_slabs_init as *const () as usize,
            &ORIG_GPU_SLABS_INIT,
        ),
        (
            "frameheap_layout_init",
            rp.frameheap_layout_init,
            hook_frameheap_layout_init as *const () as usize,
            &ORIG_FRAMEHEAP_LAYOUT_INIT,
        ),
        (
            "gpupool_count_lookup",
            rp.gpupool_count_lookup,
            hook_gpupool_count_lookup as *const () as usize,
            &ORIG_GPUPOOL_COUNT_LOOKUP,
        ),
    ];

    match install_all_atomic(
        base,
        &detours,
        |address, record, rip_relative, hook, initial| {
            // SAFETY: all 3 sites verified above before any title thread runs.
            unsafe { velo_loader::detour(address, record, rip_relative, hook, initial) }
                .map_err(|error| error.to_string())
        },
        |address, initial| unsafe { restore_code_bytes(address, initial) },
    ) {
        Ok(placed) => {
            let _ = AT.set(At { rp, base, cfg });
            tracing::info!(
                "poolfix: record48 + 32-byte GPU pool expansion installed ({placed}/3 hooks)"
            );
        }
        Err(why) => {
            tracing::warn!("poolfix: {why}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_config_parses_default_disable_and_clamped_explicit() {
        assert_eq!(parse_config(None), Ok(Some(PoolConfig::Default)));
        assert_eq!(parse_config(Some("")), Ok(Some(PoolConfig::Default)));
        assert_eq!(parse_config(Some("1")), Ok(Some(PoolConfig::Default)));
        assert_eq!(parse_config(Some("auto")), Ok(Some(PoolConfig::Default)));
        assert_eq!(parse_config(Some("0")), Ok(None));
        assert_eq!(parse_config(Some("off")), Ok(None));
        assert_eq!(parse_config(Some("FALSE")), Ok(None));
        assert_eq!(
            parse_config(Some("32000")),
            Ok(Some(PoolConfig::Explicit(32_000)))
        );
        assert_eq!(
            parse_config(Some("50000")),
            Ok(Some(PoolConfig::Explicit(40_000)))
        );
        assert_eq!(
            parse_config(Some("500")),
            Ok(Some(PoolConfig::Explicit(MIN_RECORD_COUNT)))
        );
        assert_eq!(
            parse_config(Some("999999")),
            Ok(Some(PoolConfig::Explicit(MAX_RECORD_COUNT)))
        );
        assert!(parse_config(Some("bogus")).is_err());
    }

    #[test]
    fn targets_respect_u16_sentinel_and_slab_budgets() {
        // Hard invariants from the target title image:
        // 1. Sub-pool indices stored in u16 by gpupool_record48_rebuild_q (< 65,535).
        assert!(MAX_RECORD_COUNT < u32::from(u16::MAX));
        // 2. Free-list empty sentinel is 0x1FFFF.
        assert!(MAX_RECORD_COUNT < 0x1_FFFF);
        // 3. FUN_140cc0f80 checks byte_size < 0x60_0000 for g_heap_events_pool.
        assert!(u64::from(MAX_RECORD_COUNT) * RECORD48_STRIDE < 0x60_0000);

        // Zero stock stays zero.
        assert_eq!(record48_target_count(0, PoolConfig::Default), 0);
        assert_eq!(record32_target_count(0, PoolConfig::Default), 0);

        // Default expansion grows 20,000 -> 40,000 (matching the 40,000-slot BSS free ring).
        assert_eq!(MAX_RECORD_COUNT, 40_000);
        assert_eq!(record48_target_count(20_000, PoolConfig::Default), 40_000);
        assert_eq!(record32_target_count(20_000, PoolConfig::Default), 40_000);
        // Cap stays strictly at 40,000 (matching the 40,000-slot per-frame deferred-free ring).
        assert_eq!(record32_target_count(40_000, PoolConfig::Default), 40_000);
        // Never shrinks if stock already exceeds target.
        assert_eq!(record48_target_count(50_000, PoolConfig::Default), 50_000);
        // Explicit counts above 40,000 clamp to 40,000 and fit inside the 4 MiB R3/R4 slab growth budget.
        let r48 = record48_target_count(20_000, PoolConfig::Explicit(60_000));
        assert_eq!(r48, 40_000);
        assert!(u64::from(r48 - 20_000) * RECORD48_STRIDE <= R3_EXTRA_BYTES - SLAB_HEADROOM_BYTES);
        let r32 = record32_target_count(16_384, PoolConfig::Explicit(65_000));
        assert_eq!(r32, 40_000);
        assert!(u64::from(r32 - 16_384) * RECORD32_STRIDE <= R4_EXTRA_BYTES - SLAB_HEADROOM_BYTES);
    }

    #[test]
    fn partial_detour_failure_rolls_back_all_three_sites() {
        let rp = velo_game::hooks::hooks(
            "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
        )
        .and_then(|value| value.record_pools)
        .expect("1.0.2.1 record_pools table");
        let origs: [AtomicUsize; 3] = std::array::from_fn(|_| AtomicUsize::new(0));
        let detours = [
            ("gpu_slabs_init", rp.gpu_slabs_init, 1, &origs[0]),
            (
                "frameheap_layout_init",
                rp.frameheap_layout_init,
                2,
                &origs[1],
            ),
            (
                "gpupool_count_lookup",
                rp.gpupool_count_lookup,
                3,
                &origs[2],
            ),
        ];
        let patched: std::cell::RefCell<std::collections::BTreeMap<usize, Vec<u8>>> =
            std::cell::RefCell::new(std::collections::BTreeMap::new());
        let mut calls = 0usize;
        let resource = install_all_atomic(
            0x2000_0000,
            &detours,
            |address, record, _rip, _hook, initial| {
                calls += 1;
                if calls == 3 {
                    return Err("injected failure on detour #3".to_owned());
                }
                patched
                    .borrow_mut()
                    .insert(address, vec![0xE9; record.len()]);
                initial.store(0xBEEF_0000 + calls, Ordering::Release);
                Ok(())
            },
            |address, orig_bytes| {
                patched.borrow_mut().insert(address, orig_bytes.to_vec());
            },
        );
        assert!(resource.is_err());
        assert!(AT.get().is_none());
        let patched = patched.borrow();
        assert_eq!(
            patched
                .get(&(0x2000_0000 + rp.gpu_slabs_init.rva))
                .map(Vec::as_slice),
            Some(rp.gpu_slabs_init.entry)
        );
        assert_eq!(
            patched
                .get(&(0x2000_0000 + rp.frameheap_layout_init.rva))
                .map(Vec::as_slice),
            Some(rp.frameheap_layout_init.entry)
        );
        for initial in &origs {
            assert_eq!(initial.load(Ordering::Acquire), 0);
        }
    }
}
