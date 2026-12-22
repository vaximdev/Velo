//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: heaps of [`BLOCK`]
//! bytes in two pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than a heap
//! has a heap of its own, counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).

use crate::cardmem;
use crate::cardmem::Need;
use crate::cardmem::OWN_HEAP;
use crate::cardmem::PAST_TARGET;
use crate::cardmem::PLACED;
use crate::cardmem::PLACED_SMALL;
use crate::cardmem::PLACED_SMALL_SAVED;
use crate::cardmem::REUSED_ALLOCATION_INFO;
use crate::cardmem::REUSED_HEAP;
use crate::cardmem::Reservation;
use crate::cardmem::commit;
use crate::heaps::TINY_CARD;
use crate::host;
use crate::host::Host;
use crate::made;
use crate::mips;
use crate::perf_flags;
use crate::poolheap;
use std::env;
use std::ffi::c_void;
use std::ptr;
use std::sync::Once;
use std::sync::PoisonError;
use std::sync::TryLockError;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32;

use windows::Win32::Foundation::E_POINTER;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_LAYOUT_COMMON, D3D12_MIP_REGION, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DESC1,
    D3D12_RESOURCE_STATES, ID3D12Device, ID3D12Device10, ID3D12Heap, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4,
};
use windows::core::{HRESULT, Interface};

/// Sentinel state asking `shim.cpp` to place the texture via `CreatePlacedResource2`
/// in `D3D12_BARRIER_LAYOUT_COMMON` (Enhanced Barriers zero-transition COMMON layout).
pub(crate) const STATE_COMMON_LAYOUT: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(-1);

type PlaceCommonFn = unsafe extern "C" fn(
    *mut c_void,
    *mut c_void,
    u64,
    *const D3D12_RESOURCE_DESC,
    *mut *mut c_void,
) -> HRESULT;

unsafe extern "C" fn place_common(
    device: *mut c_void,
    heap: *mut c_void,
    displacement: u64,
    descriptor: *const D3D12_RESOURCE_DESC,
    output: *mut *mut c_void,
) -> HRESULT {
    if output.is_null() {
        return E_POINTER;
    }
    // SAFETY: `out`, `device`, `heap`, and `desc` are valid pointers supplied by `made_at`.
    unsafe {
        *output = ptr::null_mut();
        if device.is_null() || heap.is_null() || descriptor.is_null() {
            return E_POINTER;
        }
        let Some(device_ref) = ID3D12Device::from_raw_borrowed(&device) else {
            return E_POINTER;
        };
        let Some(heap) = ID3D12Heap::from_raw_borrowed(&heap) else {
            return E_POINTER;
        };
        let owned_d10;
        let device10: &ID3D12Device10 = if let Some(host) = host::host_if_initialized()
            && host.device.as_raw() == device
            && let Some(d10) = host.device10()
        {
            d10
        } else {
            let Ok(casted) = device_ref.cast::<ID3D12Device10>() else {
                return Win32::Foundation::E_NOINTERFACE;
            };
            owned_d10 = casted;
            &owned_d10
        };
        let this_descriptor = *descriptor;
        let desc1 = D3D12_RESOURCE_DESC1 {
            Dimension: this_descriptor.Dimension,
            Alignment: this_descriptor.Alignment,
            Width: this_descriptor.Width,
            Height: this_descriptor.Height,
            DepthOrArraySize: this_descriptor.DepthOrArraySize,
            MipLevels: this_descriptor.MipLevels,
            Format: this_descriptor.Format,
            SampleDesc: this_descriptor.SampleDesc,
            Layout: this_descriptor.Layout,
            Flags: this_descriptor.Flags,
            SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
        };
        let mut created: Option<ID3D12Resource> = None;
        match device10.CreatePlacedResource2(
            heap,
            displacement,
            &desc1,
            D3D12_BARRIER_LAYOUT_COMMON,
            None,
            None,
            &mut created,
        ) {
            Ok(()) => match created {
                Some(texture) => {
                    *output = texture.into_raw();
                    Win32::Foundation::S_OK
                }
                None => Win32::Foundation::E_FAIL,
            },
            Err(error) => error.code(),
        }
    }
}

unsafe extern "C" {
    fn velo_d3d12ma_set_narrow_search(enabled: i32);
    fn velo_d3d12ma_set_place_common(cb: PlaceCommonFn);
    #[cfg(test)]
    fn velo_d3d12ma_create(
        device: *mut c_void,
        adapter: *mut c_void,
        block: u64,
        track: i32,
        heaps: *mut *mut c_void,
    ) -> HRESULT;
    fn velo_d3d12ma_create_ramped(
        device: *mut c_void,
        adapter: *mut c_void,
        block: u64,
        track: i32,
        ramp: i32,
        heaps: *mut *mut c_void,
    ) -> HRESULT;
    fn velo_d3d12ma_set_credit(heaps: *mut c_void, credit: extern "C" fn(u64));
    fn velo_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        persistent: i32,
        ledger: *const VeloLedger,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn velo_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn velo_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64, spare: *mut u64);
    fn velo_d3d12ma_empty_bytes(heaps: *mut c_void) -> u64;
    fn velo_d3d12ma_oldest_empty_ms(heaps: *mut c_void) -> u64;
    fn velo_d3d12ma_keep_empty(heaps: *mut c_void, max_bytes: u64, idle_ms: u64) -> u64;
    fn velo_d3d12ma_best_fit() -> i32;
    fn velo_d3d12ma_where(
        heaps: *mut c_void,
        texture: *mut c_void,
        heap: *mut u64,
        taken: *mut u64,
        size: *mut u64,
    );
    fn velo_d3d12ma_sparse(
        heaps: *mut c_void,
        most: u64,
        sparse: *mut u64,
        cap: u64,
        count: *mut u64,
        free: *mut u64,
    );
    fn velo_d3d12ma_relocate(
        heaps: *mut c_void,
        device: *mut c_void,
        old: *mut c_void,
        state: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
    ) -> HRESULT;
}

/// The size of a heap of the pools': textures of up to this are cut from
/// such heaps (the allocator's own default size for its heaps).
pub(crate) const BLOCK: u64 = 64 << 20;
pub(crate) const SMALL_CARD_BLOCK: u64 = 32 << 20;
pub(crate) const TINY_CARD_BLOCK: u64 = 16 << 20;
const SMALL_CARD: u64 = 10 << 30;

const MID_CARD: u64 = 16 << 30;
const RAMP_CARD: u64 = 6656 << 20;
const OVER_BUDGET_IDLE_MS: u64 = 1_000;

pub(crate) fn block_for(dedicated: u64) -> u64 {
    block_for_with(dedicated, cardmem::mid_tier())
}

fn block_for_with(dedicated: u64, mid: bool) -> u64 {
    match dedicated {
        0 => BLOCK,
        this_dedicated if this_dedicated < TINY_CARD => TINY_CARD_BLOCK,
        this_dedicated if this_dedicated < SMALL_CARD => SMALL_CARD_BLOCK,
        this_dedicated if mid && this_dedicated < MID_CARD => SMALL_CARD_BLOCK,
        _ => BLOCK,
    }
}

pub(crate) fn compacting_card(dedicated: u64) -> bool {
    compacting_card_with(dedicated, false)
}

fn compacting_tier(dedicated: u64) -> bool {
    compacting_card_with(dedicated, cardmem::mid_tier())
}

fn compacting_card_with(dedicated: u64, mid: bool) -> bool {
    dedicated != 0 && dedicated < if mid { MID_CARD } else { SMALL_CARD }
}

fn ramping_card(dedicated: u64) -> bool {
    dedicated != 0 && dedicated <= RAMP_CARD
}

pub(crate) fn card_vram() -> Option<u64> {
    host::host_if_initialized()
        .map(|item| item.adapter_memory())
        .filter(|&item| item > 0)
}

pub(crate) fn compacting() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&enabled) = ON.get() {
        return enabled;
    }
    card_vram().is_some_and(|dedicated| *ON.get_or_init(|| compacting_tier(dedicated)))
}

static CHOSEN: AtomicU64 = AtomicU64::new(BLOCK);

pub(crate) fn block() -> u64 {
    CHOSEN.load(Ordering::Relaxed)
}

#[repr(C)]
struct VeloLedger {
    ctx: *mut c_void,
    reserve: extern "C" fn(*mut c_void, u64) -> i32,
    settle: extern "C" fn(*mut c_void, u64),
}

const LEDGER_WITHIN: i32 = 1;
const LEDGER_PAST: i32 = 2;
const LEDGER_TRACKED: i32 = 4;
const HOW_REFUSED: u32 = 32;

struct Growth {
    need: Need,
    held: Option<Reservation>,
    refused: bool,
    trim_wanted: bool,
}

impl Growth {
    fn new(need: Need) -> Self {
        Self {
            need,
            held: None,
            refused: false,
            trim_wanted: false,
        }
    }

    fn ledger(&mut self) -> VeloLedger {
        VeloLedger {
            ctx: (self as *mut Self).cast(),
            reserve: growth_reserve,
            settle: growth_settle,
        }
    }
}

const PRESSURE_TRIM_COOLDOWN_MS: u64 = 500;
static LAST_PRESSURE_TRIM_MS: AtomicU64 = AtomicU64::new(0);

fn should_trim_for_pressure(
    now_millis: u64,
    last_trim_millis: &AtomicU64,
    alias_draining: bool,
) -> bool {
    if alias_draining {
        return false;
    }
    let current_time = now_millis.max(1);
    loop {
        let previous = last_trim_millis.load(Ordering::Relaxed);
        if previous != 0 && current_time.saturating_sub(previous) < PRESSURE_TRIM_COOLDOWN_MS {
            return false;
        }
        if last_trim_millis
            .compare_exchange_weak(previous, current_time, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return true;
        }
    }
}

extern "C" fn growth_reserve(context: *mut c_void, raw_bytes: u64) -> i32 {
    let growth = unsafe { &mut *context.cast::<Growth>() };
    growth.held = None;
    let reserved = cardmem::reserve(raw_bytes, growth.need);
    if growth.need == Need::Required
        && reserved
            .as_ref()
            .is_none_or(|retained| retained.past_target())
        && should_trim_for_pressure(
            host::now_ms(),
            &LAST_PRESSURE_TRIM_MS,
            poolheap::has_replaced(),
        )
    {
        growth.trim_wanted = true;
    }
    match reserved {
        Some(retained) => {
            let bit_pattern = if retained.past_target() {
                LEDGER_PAST
            } else {
                LEDGER_WITHIN
            } | if retained.tracked() {
                LEDGER_TRACKED
            } else {
                0
            };
            growth.held = Some(retained);
            bit_pattern
        }
        None => {
            growth.refused = true;
            0
        }
    }
}

extern "C" fn growth_settle(context: *mut c_void, grown: u64) {
    let growth = unsafe { &mut *context.cast::<Growth>() };
    if let Some(retained) = growth.held.take() {
        retained.commit(grown);
    }
}

extern "C" fn credit_released(raw_bytes: u64) {
    cardmem::credit(raw_bytes);
}

const STREAMED: i32 = 0;

#[cfg(test)]
extern "C" fn test_within(_: *mut c_void, _: u64) -> i32 {
    LEDGER_WITHIN
}

#[cfg(test)]
extern "C" fn test_settle(_: *mut c_void, _: u64) {}

#[cfg(test)]
const TEST_LEDGER: VeloLedger = VeloLedger {
    ctx: ptr::null_mut(),
    reserve: test_within,
    settle: test_settle,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Graphics::{
        Direct3D::D3D_FEATURE_LEVEL_11_0, Direct3D12::*, Dxgi::Common::*,
    };

    unsafe extern "C" {
        fn velo_d3d12ma_test_tlsf_best_fit() -> HRESULT;
    }

    #[test]
    fn tlsf_checks_the_request_bucket_when_the_larger_bucket_misses() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::tlsf_checks_the_request_bucket_when_the_larger_bucket_misses"
            ),
            None,
            || {
                for narrow in [0, 1] {
                    // SAFETY: this child owns the switch, and the case uses only virtual allocations.
                    unsafe {
                        velo_d3d12ma_set_narrow_search(narrow);
                        velo_d3d12ma_test_tlsf_best_fit().ok().unwrap();
                    }
                }
            },
        );
    }

    fn device_and_adapter() -> windows::core::Result<(ID3D12Device, IDXGIAdapter)> {
        // SAFETY: each call receives a valid output pointer or a live COM handle.
        unsafe {
            let factory = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let mut device: Option<ID3D12Device> = None;
            let adapter: IDXGIAdapter =
                match D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) {
                    Ok(()) => factory.EnumAdapterByLuid(
                        device
                            .as_ref()
                            .expect("default D3D12 device")
                            .GetAdapterLuid(),
                    )?,
                    Err(_) => {
                        let warp: IDXGIAdapter = factory.EnumWarpAdapter()?;
                        D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_11_0, &mut device)?;
                        warp
                    }
                };
            Ok((device.expect("D3D12 device"), adapter))
        }
    }

    #[test]
    fn texture_heap_reuse_skips_budget_query() -> windows::core::Result<()> {
        static QUERIES: AtomicU32 = AtomicU32::new(0);
        extern "C" fn count_growth(_: *mut c_void, _: u64) -> i32 {
            QUERIES.fetch_add(1, Relaxed);
            LEDGER_WITHIN
        }
        let count_growth = VeloLedger {
            ctx: ptr::null_mut(),
            reserve: count_growth,
            settle: test_settle,
        };

        // SAFETY: each call receives valid COM handles, descriptions and out pointers.
        unsafe {
            let (device, adapter) = device_and_adapter()?;
            let mut heaps = ptr::null_mut();
            velo_d3d12ma_create(device.as_raw(), adapter.as_raw(), BLOCK, 0, &mut heaps).ok()?;
            let descriptor = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 512,
                Height: 512,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                ..Default::default()
            };
            let make = |descriptor: &D3D12_RESOURCE_DESC| -> windows::core::Result<(ID3D12Resource, u32, u64)> {
                let (mut texture, mut raw_bytes, mut how, mut stored) = (ptr::null_mut(), 0, 0, 0);
                velo_d3d12ma_texture(heaps, device.as_raw(), descriptor, D3D12_RESOURCE_STATE_COMMON.0, 0,
                    &count_growth, &mut texture, &mut raw_bytes, &mut how, &mut stored).ok()?;
                assert!(!texture.is_null());
                Ok((ID3D12Resource::from_raw(texture), how, raw_bytes))
            };
            let (_first, first_flags, first_bytes) = make(&descriptor)?;
            assert_eq!(first_flags & (8 | 16), 0);
            assert_eq!(QUERIES.load(Relaxed), 1);
            let (_second, second_flags, second_bytes) = make(&descriptor)?;
            assert_eq!(second_flags & (8 | 16), 8 | 16);
            assert_eq!(QUERIES.load(Relaxed), 1);
            assert_eq!(first_bytes, second_bytes);
            let d3_d12_resource_desc = D3D12_RESOURCE_DESC {
                MipLevels: 2,
                ..descriptor
            };
            let (_third, third_flags, third_bytes) = make(&d3_d12_resource_desc)?;
            assert_eq!(third_flags & 16, 0);
            assert!(third_bytes > first_bytes);
            let small = D3D12_RESOURCE_DESC {
                Width: 32,
                Height: 32,
                ..descriptor
            };
            let (_small, small_flags, small_bytes) = make(&small)?;
            let (_same, hit_flags, hit_bytes) = make(&small)?;
            assert_ne!(hit_flags & 16, 0);
            assert_eq!(small_flags & 4, hit_flags & 4);
            assert_eq!(small_bytes, hit_bytes);
        }
        Ok(())
    }

    #[test]
    fn tlsf_refuses_fragmented_fullest_heaps_and_reuses_room_in_the_next_heap()
    -> windows::core::Result<()> {
        const HEAPS: u64 = 8;

        let (device, adapter) = device_and_adapter()?;
        let mut heaps = ptr::null_mut();
        // SAFETY: live device and adapter, with a valid output pointer.
        unsafe {
            velo_d3d12ma_create(
                device.as_raw(),
                adapter.as_raw(),
                TINY_CARD_BLOCK,
                0,
                &mut heaps,
            )
        }
        .ok()?;
        let small = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        };
        let large = D3D12_RESOURCE_DESC {
            Width: 1024,
            ..small
        };
        let create = |descriptor| -> windows::core::Result<(ID3D12Resource, u32, u64)> {
            let (mut texture, mut raw_bytes, mut how, mut stored) = (ptr::null_mut(), 0, 0, 0);
            // SAFETY: the allocator and device are live, with a valid description and outputs.
            unsafe {
                velo_d3d12ma_texture(
                    heaps,
                    device.as_raw(),
                    descriptor,
                    D3D12_RESOURCE_STATE_COMMON.0,
                    0,
                    &TEST_LEDGER,
                    &mut texture,
                    &mut raw_bytes,
                    &mut how,
                    &mut stored,
                )
                .ok()?;
                assert!(!texture.is_null());
                Ok((ID3D12Resource::from_raw(texture), how, raw_bytes))
            }
        };
        let block_count = || {
            let (mut total, mut raw_bytes, mut spare) = (0, 0, 0);
            // SAFETY: the allocator is live and the outputs are ours.
            unsafe { velo_d3d12ma_blocks(heaps, &mut total, &mut raw_bytes, &mut spare) };
            total
        };
        // SAFETY: a plain query of a valid description.
        let large_bytes = unsafe { device.GetResourceAllocationInfo(0, &[large]) }.SizeInBytes;
        let (first, _, small_bytes) = create(&small)?;
        let slots = TINY_CARD_BLOCK / small_bytes;
        assert!(
            slots >= 8 && small_bytes < large_bytes && (slots / 2 - 1) * small_bytes >= large_bytes
        );
        let mut textures = vec![first];
        for _ in 1..HEAPS * slots {
            textures.push(create(&small)?.0);
        }
        assert_eq!(block_count(), HEAPS);

        // Every original heap has enough total space but only isolated holes
        // smaller than the large texture. Keep the last slot next to the tail.
        let retained = textures
            .into_iter()
            .enumerate()
            .filter_map(|(index, texture)| {
                let slot = index as u64 % slots;
                (slot % 2 != 0 || slot == slots - 1).then_some(texture)
            })
            .collect::<Vec<_>>();
        let (first_large, how, _) = create(&large)?;
        assert_eq!(how & 8, 0, "all fragmented heaps refuse the large texture");
        assert_eq!(block_count(), HEAPS + 1);
        drop(first_large);
        for _ in 0..64 {
            let (_, how, _) = create(&large)?;
            assert_ne!(how & 8, 0, "a later heap has room");
        }
        assert_eq!(block_count(), HEAPS + 1);
        drop(retained);
        // SAFETY: all test resources have been released and the allocator is live.
        unsafe { velo_d3d12ma_keep_empty(heaps, 0, u64::MAX) };
        assert_eq!(block_count(), 0);
        Ok(())
    }

    struct Recorded {
        answer: i32,
        asked: Vec<u64>,
        settled: Vec<u64>,
    }

    impl Recorded {
        fn answering(answer: i32) -> Self {
            Self {
                answer,
                asked: Vec::new(),
                settled: Vec::new(),
            }
        }

        fn ledger(&mut self) -> VeloLedger {
            VeloLedger {
                ctx: (self as *mut Self).cast(),
                reserve: recorded_reserve,
                settle: recorded_settle,
            }
        }
    }

    extern "C" fn recorded_reserve(context: *mut c_void, raw_bytes: u64) -> i32 {
        let recorded = unsafe { &mut *context.cast::<Recorded>() };
        recorded.asked.push(raw_bytes);
        recorded.answer
    }

    extern "C" fn recorded_settle(context: *mut c_void, grown: u64) {
        let recorded = unsafe { &mut *context.cast::<Recorded>() };
        recorded.settled.push(grown);
    }

    fn texture_desc(side: u32) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(side),
            Height: side,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        }
    }

    fn place_recorded(
        heaps: *mut c_void,
        device: &ID3D12Device,
        descriptor: &D3D12_RESOURCE_DESC,
        persistent: i32,
        recorded: &mut Recorded,
    ) -> (HRESULT, Option<ID3D12Resource>, u32) {
        let ledger = recorded.ledger();
        let (mut texture, mut raw_bytes, mut how, mut stored) = (ptr::null_mut(), 0, 0, 0);
        let created = unsafe {
            velo_d3d12ma_texture(
                heaps,
                device.as_raw(),
                descriptor,
                D3D12_RESOURCE_STATE_COMMON.0,
                persistent,
                &ledger,
                &mut texture,
                &mut raw_bytes,
                &mut how,
                &mut stored,
            )
        };
        let texture = (!texture.is_null()).then(|| unsafe { ID3D12Resource::from_raw(texture) });
        (created, texture, how)
    }

    fn blocks_of(heaps: *mut c_void) -> [u64; 3] {
        let (mut total, mut raw_bytes, mut spare) = (0, 0, 0);
        unsafe { velo_d3d12ma_blocks(heaps, &mut total, &mut raw_bytes, &mut spare) };
        [total, raw_bytes, spare]
    }

    #[test]
    fn a_refused_growth_makes_nothing_and_an_admitted_one_settles_the_heap_it_made()
    -> windows::core::Result<()> {
        let (device, adapter) = device_and_adapter()?;
        let mut heaps = ptr::null_mut();
        unsafe {
            velo_d3d12ma_create(
                device.as_raw(),
                adapter.as_raw(),
                TINY_CARD_BLOCK,
                0,
                &mut heaps,
            )
        }
        .ok()?;
        let descriptor = texture_desc(512);
        let mut rejected = Recorded::answering(0);
        let (created, texture, how) = place_recorded(heaps, &device, &descriptor, 0, &mut rejected);
        assert!(created.is_err() && texture.is_none());
        assert_ne!(how & HOW_REFUSED, 0);
        assert_eq!(
            (rejected.asked, rejected.settled),
            (vec![TINY_CARD_BLOCK], vec![])
        );
        assert_eq!(blocks_of(heaps)[0], 0, "a refused growth makes no heap");

        let mut admitted = Recorded::answering(LEDGER_WITHIN | LEDGER_TRACKED);
        let (created, first, how) = place_recorded(heaps, &device, &descriptor, 0, &mut admitted);
        created.ok()?;
        assert!(first.is_some());
        assert_eq!(how & (HOW_REFUSED | 8 | 1), 0);
        assert_eq!(
            (admitted.asked, admitted.settled),
            (vec![TINY_CARD_BLOCK], vec![TINY_CARD_BLOCK])
        );

        let mut reused = Recorded::answering(0);
        let (created, second, how) = place_recorded(heaps, &device, &descriptor, 0, &mut reused);
        created.ok()?;
        assert!(second.is_some());
        assert_ne!(how & 8, 0);
        assert!(
            reused.asked.is_empty() && reused.settled.is_empty(),
            "room in a heap asks the ledger nothing"
        );

        let mut past = Recorded::answering(LEDGER_PAST);
        let big = texture_desc(2048);
        let (created, _third, how) = place_recorded(heaps, &device, &big, 0, &mut past);
        created.ok()?;
        assert_eq!(how & 3, 1, "admitted past the target");
        Ok(())
    }

    #[test]
    fn a_texture_larger_than_a_heap_is_ledgered_and_credited_when_it_goes()
    -> windows::core::Result<()> {
        static CREDITED: AtomicU64 = AtomicU64::new(0);
        extern "C" fn credited(raw_bytes: u64) {
            CREDITED.fetch_add(raw_bytes, Ordering::Relaxed);
        }
        let (device, adapter) = device_and_adapter()?;
        let mut heaps = ptr::null_mut();
        unsafe {
            velo_d3d12ma_create(
                device.as_raw(),
                adapter.as_raw(),
                TINY_CARD_BLOCK,
                0,
                &mut heaps,
            )
            .ok()?;
            velo_d3d12ma_set_credit(heaps, credited);
        }
        let descriptor = texture_desc(4096);
        let mut rejected = Recorded::answering(0);
        let (created, texture, how) = place_recorded(heaps, &device, &descriptor, 0, &mut rejected);
        assert!(created.is_err() && texture.is_none() && how & HOW_REFUSED != 0);
        assert!(rejected.settled.is_empty());

        let mut tracked = Recorded::answering(LEDGER_WITHIN | LEDGER_TRACKED);
        let (created, texture, how) = place_recorded(heaps, &device, &descriptor, 0, &mut tracked);
        created.ok()?;
        assert_eq!(how & 3, 2, "a heap of its own");
        let size = tracked.asked[0];
        assert!(size > TINY_CARD_BLOCK);
        assert_eq!(tracked.settled, vec![size]);
        assert_eq!(CREDITED.load(Ordering::Relaxed), 0);
        drop(texture);
        assert_eq!(
            CREDITED.load(Ordering::Relaxed),
            size,
            "credited when its heap goes"
        );

        let mut untracked = Recorded::answering(LEDGER_WITHIN);
        let (created, texture, _) = place_recorded(heaps, &device, &descriptor, 0, &mut untracked);
        created.ok()?;
        drop(texture);
        assert_eq!(
            CREDITED.load(Ordering::Relaxed),
            size,
            "an untracked heap credits nothing"
        );
        Ok(())
    }

    #[test]
    fn a_ramped_allocator_grows_an_eighth_a_quarter_a_half_then_whole_heaps()
    -> windows::core::Result<()> {
        const MIB: u64 = 1 << 20;
        let (device, adapter) = device_and_adapter()?;
        let mut heaps = ptr::null_mut();
        unsafe {
            velo_d3d12ma_create_ramped(
                device.as_raw(),
                adapter.as_raw(),
                TINY_CARD_BLOCK,
                0,
                1,
                &mut heaps,
            )
        }
        .ok()?;
        let descriptor = texture_desc(512);
        let mut recorded = Recorded::answering(LEDGER_WITHIN | LEDGER_TRACKED);
        let mut textures = Vec::new();
        while recorded.settled.len() < 5 {
            let (created, texture, _) =
                place_recorded(heaps, &device, &descriptor, 0, &mut recorded);
            created.ok()?;
            textures.push(texture.expect("a placed texture"));
            assert!(textures.len() < 256, "the ramp never reached whole heaps");
        }
        assert_eq!(
            recorded.settled,
            vec![2 * MIB, 4 * MIB, 8 * MIB, 16 * MIB, 16 * MIB]
        );
        assert_eq!(recorded.asked, recorded.settled);
        assert_eq!(blocks_of(heaps)[..2], [5, 46 * MIB]);
        drop(textures);
        assert_eq!(unsafe { velo_d3d12ma_empty_bytes(heaps) }, 46 * MIB);
        assert_eq!(
            unsafe { velo_d3d12ma_keep_empty(heaps, 0, u64::MAX) },
            46 * MIB
        );
        assert_eq!(blocks_of(heaps), [0, 0, 0]);
        Ok(())
    }

    #[test]
    fn idle_empty_heaps_go_back_whatever_the_ceiling_and_are_counted() -> windows::core::Result<()>
    {
        let (device, adapter) = device_and_adapter()?;
        let mut heaps = ptr::null_mut();
        unsafe {
            velo_d3d12ma_create(
                device.as_raw(),
                adapter.as_raw(),
                TINY_CARD_BLOCK,
                0,
                &mut heaps,
            )
        }
        .ok()?;
        let mut recorded = Recorded::answering(LEDGER_WITHIN | LEDGER_TRACKED);
        let (created, texture, _) =
            place_recorded(heaps, &device, &texture_desc(512), 0, &mut recorded);
        created.ok()?;
        drop(texture);
        assert_eq!(blocks_of(heaps), [1, TINY_CARD_BLOCK, 1]);
        assert_eq!(
            unsafe { velo_d3d12ma_keep_empty(heaps, u64::MAX, u64::MAX) },
            0,
            "under the ceiling and never idle enough"
        );
        assert_eq!(blocks_of(heaps)[0], 1);
        assert_eq!(
            unsafe { velo_d3d12ma_keep_empty(heaps, u64::MAX, 0) },
            TINY_CARD_BLOCK,
            "idle long enough"
        );
        assert_eq!(blocks_of(heaps), [0, 0, 0]);
        Ok(())
    }

    #[test]
    fn a_persistent_texture_has_heaps_of_its_own_and_is_never_moved() -> windows::core::Result<()> {
        let (device, adapter) = device_and_adapter()?;
        let mut heaps = ptr::null_mut();
        unsafe {
            velo_d3d12ma_create(
                device.as_raw(),
                adapter.as_raw(),
                TINY_CARD_BLOCK,
                1,
                &mut heaps,
            )
        }
        .ok()?;
        let descriptor = texture_desc(512);
        let mut recorded = Recorded::answering(LEDGER_WITHIN | LEDGER_TRACKED);
        let (created, streamed, _) = place_recorded(heaps, &device, &descriptor, 0, &mut recorded);
        created.ok()?;
        let (created, stays, _) = place_recorded(heaps, &device, &descriptor, 1, &mut recorded);
        created.ok()?;
        let (streamed, stays) = (streamed.expect("streamed"), stays.expect("persistent"));
        let heap_of = |texture: &ID3D12Resource| {
            let (mut heap, mut claimed, mut size) = (0, 0, 0);
            unsafe {
                velo_d3d12ma_where(heaps, texture.as_raw(), &mut heap, &mut claimed, &mut size)
            };
            assert_eq!(size, TINY_CARD_BLOCK);
            heap
        };
        assert_ne!(
            heap_of(&streamed),
            heap_of(&stays),
            "a heap of each lifetime"
        );
        assert_eq!(recorded.settled, vec![TINY_CARD_BLOCK, TINY_CARD_BLOCK]);
        let (mut moved, mut raw_bytes) = (ptr::null_mut(), 0);
        let rejected = unsafe {
            velo_d3d12ma_relocate(
                heaps,
                device.as_raw(),
                stays.as_raw(),
                D3D12_RESOURCE_STATE_COMMON.0,
                &mut moved,
                &mut raw_bytes,
            )
        };
        assert!(
            rejected.is_err() && moved.is_null(),
            "a persistent texture is not moved"
        );
        let mut sparse = [0u64; 8];
        let (mut total, mut free) = (0, 0);
        unsafe { velo_d3d12ma_sparse(heaps, 1000, sparse.as_mut_ptr(), 8, &mut total, &mut free) };
        assert!(
            !sparse[..total as usize].contains(&heap_of(&stays)),
            "never a heap to move from"
        );
        Ok(())
    }

    #[test]
    fn allocator_retries_after_a_full_cooldown_and_publishes_success() {
        let allocator = OnceLock::new();
        let failure = Mutex::new(None);
        let begin = Instant::now();
        let delay = retry_delay(None);
        assert_eq!(delay, Duration::from_secs(5));
        assert_eq!(retry_delay(Some("invalid")), delay);
        assert_eq!(retry_delay(Some(" 50 ")), Duration::from_millis(50));

        let attempt = |current_time, create: fn() -> windows::core::Result<Allocator>| {
            allocator_with(&allocator, &failure, || delay, || current_time, create)
        };
        assert!(attempt(begin, || Err(E_FAIL.into())).is_none());
        assert!(allocator.get().is_none());
        assert!(
            attempt(begin + delay - Duration::from_millis(1), || panic!(
                "still cooling down"
            ))
            .is_none()
        );
        assert!(attempt(begin + delay, || Err(E_FAIL.into())).is_none());
        assert!(
            attempt(begin + delay * 2 - Duration::from_millis(1), || panic!(
                "still cooling down"
            ))
            .is_none()
        );

        // The test only publishes the value. No allocator operation dereferences it.
        let published = attempt(begin + delay * 2, || Ok(Allocator(ptr::null_mut()))).unwrap();
        assert!(ptr::eq(published, allocator.get().unwrap()));
        assert!(failure.lock().unwrap().is_none());
        let again = attempt(begin + delay * 2, || panic!("already initialized")).unwrap();
        assert!(ptr::eq(published, again));
    }

    #[test]
    fn zero_retry_delay_keeps_the_first_failure_sticky() {
        let allocator = OnceLock::new();
        let failure = Mutex::new(None);
        let begin = Instant::now();
        let delay = || retry_delay(Some("0"));
        assert!(
            allocator_with(&allocator, &failure, delay, || begin, || Err(E_FAIL.into())).is_none()
        );
        let later = || begin + Duration::from_secs(3600);
        assert!(
            allocator_with(&allocator, &failure, delay, later, || panic!(
                "retry disabled"
            ))
            .is_none()
        );
        assert!(allocator.get().is_none());
        assert_eq!(*failure.lock().unwrap(), Some(begin));
    }

    #[test]
    fn a_texture_caller_can_fall_back_while_another_caller_creates_the_allocator() {
        let allocator = OnceLock::new();
        let failure = Mutex::new(None);
        let initial_in_flight = failure.lock().unwrap();
        let (dispatched, received) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let actual = allocator_with(
                    &allocator,
                    &failure,
                    || retry_delay(None),
                    Instant::now,
                    || panic!("a caller must not attempt a second initialization"),
                );
                dispatched.send(actual.is_none()).unwrap();
            });
            let result = received.recv_timeout(Duration::from_secs(5));
            drop(initial_in_flight);
            assert_eq!(result, Ok(true));
        });
    }
}

/// The allocator and its pools (the shim's `Heaps`), kept for the run.
struct Allocator(*mut c_void);
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

static ALLOCATOR: OnceLock<Allocator> = OnceLock::new();
static LAST_INIT_FAILURE: Mutex<Option<Instant>> = Mutex::new(None);

fn retry_delay(contents: Option<&str>) -> Duration {
    // Zero preserves the single-attempt behavior.
    Duration::from_millis(
        contents
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(5000),
    )
}

/// The most bytes of empty heaps a look found since the last line
/// ([`empty_bytes`], [`empty_since_line`]).
static EMPTY_MOST: AtomicU64 = AtomicU64::new(0);
/// The ceiling last said to [`keep_empty`].
static EMPTY_CEILING: AtomicU64 = AtomicU64::new(0);

fn allocator(host: &Host) -> Option<&'static Allocator> {
    static RETRY_DELAY: OnceLock<Duration> = OnceLock::new();
    allocator_with(
        &ALLOCATOR,
        &LAST_INIT_FAILURE,
        || {
            *RETRY_DELAY
                .get_or_init(|| retry_delay(env::var("VELO_TEXHEAP_RETRY_MS").ok().as_deref()))
        },
        Instant::now,
        || create_allocator(host),
    )
}

fn allocator_with<'a>(
    allocator: &'a OnceLock<Allocator>,
    last_failure: &Mutex<Option<Instant>>,
    retry_delay: impl FnOnce() -> Duration,
    current_time: impl Fn() -> Instant,
    create: impl FnOnce() -> windows::core::Result<Allocator>,
) -> Option<&'a Allocator> {
    if let Some(allocator) = allocator.get() {
        return Some(allocator);
    }
    // Only one caller tries creation. Other texture callers can fall back
    // while the device calls are in flight.
    let mut last_failure = match last_failure.try_lock() {
        Ok(lock_guard) => lock_guard,
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
        Err(TryLockError::WouldBlock) => return allocator.get(),
    };
    if let Some(allocator) = allocator.get() {
        return Some(allocator);
    }
    if let Some(failed_at) = *last_failure {
        let delay = retry_delay();
        if delay.is_zero() || current_time().saturating_duration_since(failed_at) < delay {
            return None;
        }
    }
    match create() {
        Ok(created) => {
            *last_failure = None;
            Some(allocator.get_or_init(|| created))
        }
        Err(error) => {
            let first = last_failure.is_none();
            *last_failure = Some(current_time());
            drop(last_failure);
            if first {
                tracing::error!(%error, "placed textures: could not create the host texture allocator");
            } else {
                tracing::debug!(%error, "placed textures: retry to create the host texture allocator failed");
            }
            None
        }
    }
}

fn create_allocator(host: &Host) -> windows::core::Result<Allocator> {
    // SAFETY: plain queries and object creation. The allocator holds the
    // device and adapter it is given.
    let dedicated = host.adapter_memory();
    let block = block_for(dedicated);
    let track = i32::from(compacting_tier(dedicated));
    let ramp = i32::from(ramping_card(dedicated));
    let allocator = unsafe {
        let adapter: IDXGIAdapter =
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
        velo_d3d12ma_set_narrow_search(i32::from(perf_flags::texheap_fast_search()));
        velo_d3d12ma_set_place_common(place_common);
        let mut allocator = ptr::null_mut();
        velo_d3d12ma_create_ramped(
            host.device.as_raw(),
            adapter.as_raw(),
            block,
            track,
            ramp,
            &mut allocator,
        )
        .ok()?;
        velo_d3d12ma_set_credit(allocator, credit_released);
        Allocator(allocator)
    };
    CHOSEN.store(block, Ordering::Relaxed);
    tracing::info!(
        // SAFETY: a plain query of the shim's packing choice.
        best_fit = unsafe { velo_d3d12ma_best_fit() } != 0,
        vram_mb = dedicated >> 20,
        "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
         layer's pools, a heap made while the card's budget allows",
        block >> 20
    );
    Ok(allocator)
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it). `None`, said once, if the allocator or the host refuses
/// it.
#[track_caller]
pub(crate) fn texture(
    host: &Host,
    descriptor: *const D3D12_RESOURCE_DESC,
    current_state: D3D12_RESOURCE_STATES,
) -> Option<(ID3D12Resource, u64)> {
    let allocator = allocator(host)?;
    let place = |need| {
        let mut growth = Growth::new(need);
        let ledger = growth.ledger();
        let mut texture = ptr::null_mut();
        let (mut raw_bytes, mut how, mut stored) = (0u64, 0u32, 0u64);
        // SAFETY: the allocator and the device are live; `desc` is a whole
        // description the caller holds; the out pointers are ours.
        let created = unsafe {
            velo_d3d12ma_texture(
                allocator.0,
                host.device.as_raw(),
                descriptor,
                current_state.0,
                STREAMED,
                &ledger,
                &mut texture,
                &mut raw_bytes,
                &mut how,
                &mut stored,
            )
        };
        (
            created,
            texture,
            raw_bytes,
            how,
            stored,
            growth.refused,
            growth.trim_wanted,
        )
    };
    let (mut made, mut texture, mut bytes, mut how, mut stored, mut rejected, trim_wanted) =
        place(Need::Required);
    if trim_wanted {
        mips::try_trim_for_pressure();
        if rejected && how & HOW_REFUSED != 0 {
            (made, texture, bytes, how, stored, rejected, _) = place(Need::Required);
        }
    }
    if rejected && how & HOW_REFUSED != 0 {
        cardmem::relieve();
        (made, texture, bytes, how, stored, _, _) = place(Need::Emergency);
    } else if (made.is_err() || texture.is_null()) && commit::is_oom_hresult(made) {
        let mut first = Some(made);
        let retry = commit::retry_once_with(
            commit::give_back_on(),
            "streamed texture heap",
            bytes,
            |hresult: &HRESULT| commit::is_oom_hresult(*hresult),
            commit::reclaim_emergency,
            || {
                if let Some(status_code) = first.take() {
                    return Err(status_code);
                }
                let (status_code, tex, b, h, sv, _, _) = place(Need::Emergency);
                if status_code.is_ok() && !tex.is_null() {
                    Ok((status_code, tex, b, h, sv))
                } else {
                    Err(if status_code.is_err() {
                        status_code
                    } else {
                        Win32::Foundation::E_OUTOFMEMORY
                    })
                }
            },
        );
        if let Ok((status_code, tex, b, h, sv)) = retry {
            (made, texture, bytes, how, stored) = (status_code, tex, b, h, sv);
        }
    }
    if made.is_err() || texture.is_null() {
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
    match how & 3 {
        1 => cardmem::add(PAST_TARGET, 1),
        2 => cardmem::add(OWN_HEAP, 1),
        _ => {}
    }
    cardmem::add(PLACED, 1);
    if how & 8 != 0 {
        cardmem::add(REUSED_HEAP, 1);
    }
    if how & 16 != 0 {
        cardmem::add(REUSED_ALLOCATION_INFO, 1);
    }
    if how & 4 != 0 {
        cardmem::add(PLACED_SMALL, 1);
        cardmem::add(PLACED_SMALL_SAVED, stored);
    }
    made::at("texture placed in a heap", bytes);
    // SAFETY: a reference the call gave us.
    Some((unsafe { ID3D12Resource::from_raw(texture) }, bytes))
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?;
    let (mut heaps, mut claimed) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { velo_d3d12ma_bytes(allocator.0, &mut heaps, &mut claimed) };
    Some([heaps, claimed])
}

/// The pools' heaps, their count and bytes, the bytes of all the
/// allocator's heaps (the rest are heaps of one texture), and how many of
/// the pools' heaps are empty and kept; `None` before the first texture. A
/// pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 4]> {
    let allocator = ALLOCATOR.get()?;
    let (mut total, mut pooled, mut spare, mut everything, mut claimed) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        velo_d3d12ma_blocks(allocator.0, &mut total, &mut pooled, &mut spare);
        velo_d3d12ma_bytes(allocator.0, &mut everything, &mut claimed);
    }
    Some([total, pooled, everything, spare])
}

#[derive(Default)]
pub(crate) struct VramSnapshot {
    pub(crate) blocks: u64,
    pub(crate) pooled_bytes: u64,
    pub(crate) backing_bytes: u64,
    pub(crate) taken: u64,
    pub(crate) empty: u64,
    pub(crate) oldest_empty_ms: u64,
}

pub(crate) fn vram_snapshot() -> VramSnapshot {
    let Some(allocator) = ALLOCATOR.get() else {
        return VramSnapshot::default();
    };
    let mut snapshot = VramSnapshot::default();
    // SAFETY: the allocator is live for the run. Each query releases its locks.
    unsafe {
        velo_d3d12ma_bytes(
            allocator.0,
            &mut snapshot.backing_bytes,
            &mut snapshot.taken,
        );
        velo_d3d12ma_blocks(
            allocator.0,
            &mut snapshot.blocks,
            &mut snapshot.pooled_bytes,
            &mut snapshot.empty,
        );
        snapshot.oldest_empty_ms = velo_d3d12ma_oldest_empty_ms(allocator.0);
    }
    snapshot
}

/// The bytes of the pools' empty heaps together, 0 before the first
/// texture. A count the pools keep as heaps empty and fill, not a pass over
/// the heaps: said once a frame.
pub(crate) fn empty_bytes() -> u64 {
    let Some(allocator) = ALLOCATOR.get() else {
        return 0;
    };
    // SAFETY: the allocator is live for the run.
    let empty = unsafe { velo_d3d12ma_empty_bytes(allocator.0) };
    EMPTY_MOST.fetch_max(empty, Ordering::Relaxed);
    empty
}

/// Gives the pools' empty heaps back to the driver until they hold `most`
/// bytes or fewer together, the heap empty the longest first, whichever
/// pool holds it. The ceiling is `crate::cardmem::spare_bytes`'s, said once
/// a frame. Trims are serialized so two callers cannot both release heaps
/// counted in the same empty reserve.
pub(crate) fn keep_empty(most: u64) {
    EMPTY_CEILING.store(most, Ordering::Relaxed);
    let current_state = cardmem::look_state();
    if holds_empty_heaps(current_state, cardmem::large_card_now()) {
        return;
    }
    release_empty(
        most,
        idle_release_ms(current_state, cardmem::large_card_now()),
    );
}

fn idle_release_ms(current_state: crate::cardmem::LookState, large: bool) -> u64 {
    if !large && current_state == crate::cardmem::LookState::PastBudget {
        OVER_BUDGET_IDLE_MS
    } else {
        u64::MAX
    }
}

pub(crate) fn drain_spare(most: u64) -> u64 {
    release_empty(most, u64::MAX)
}

fn holds_empty_heaps(current_state: crate::cardmem::LookState, large: bool) -> bool {
    !large && current_state == crate::cardmem::LookState::UnderTarget
}

fn release_empty(most: u64, idle_millis: u64) -> u64 {
    static TRIM: Mutex<()> = Mutex::new(());
    let Some(allocator) = ALLOCATOR.get() else {
        return 0;
    };
    let _trim = TRIM.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: the allocator is live for the run.
    let released = unsafe { velo_d3d12ma_keep_empty(allocator.0, most, idle_millis) };
    cardmem::credit(released);
    released
}

/// For the budget's line: the most bytes of empty heaps a look found since
/// the last line, the ceiling said last, and how long the heap empty the
/// longest has been empty, in ms; `None` before the first texture.
pub(crate) fn empty_since_line() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?;
    // SAFETY: the allocator is live for the run.
    let oldest = unsafe { velo_d3d12ma_oldest_empty_ms(allocator.0) };
    Some([
        EMPTY_MOST.swap(0, Ordering::Relaxed),
        EMPTY_CEILING.load(Ordering::Relaxed),
        oldest,
    ])
}

pub(crate) fn heap_of(texture: &ID3D12Resource) -> Option<u64> {
    if !compacting() {
        return None;
    }
    let allocator = ALLOCATOR.get()?;
    let (mut heap, mut claimed, mut size) = (0u64, 0u64, 0u64);
    unsafe {
        velo_d3d12ma_where(
            allocator.0,
            texture.as_raw(),
            &mut heap,
            &mut claimed,
            &mut size,
        )
    };
    (heap != 0).then_some(heap)
}

pub(crate) fn sparse(most_milli: u64, limit: usize) -> Option<(Vec<u64>, u64)> {
    if !compacting() {
        return None;
    }
    let allocator = ALLOCATOR.get()?;
    let mut heaps = vec![0u64; limit];
    let (mut total, mut free) = (0u64, 0u64);
    unsafe {
        velo_d3d12ma_sparse(
            allocator.0,
            most_milli,
            heaps.as_mut_ptr(),
            limit as u64,
            &mut total,
            &mut free,
        )
    };
    heaps.truncate(total as usize);
    Some((heaps, free))
}

pub(crate) fn relocate(
    host: &Host,
    resource: &ID3D12Resource,
    common_layout: bool,
) -> Option<(ID3D12Resource, u64)> {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COPY_DEST;
    if !compacting() {
        return None;
    }
    let allocator = ALLOCATOR.get()?;
    let mut texture = ptr::null_mut();
    let mut raw_bytes = 0u64;
    let current_state = if common_layout {
        STATE_COMMON_LAYOUT.0
    } else {
        D3D12_RESOURCE_STATE_COPY_DEST.0
    };
    let created = unsafe {
        velo_d3d12ma_relocate(
            allocator.0,
            host.device.as_raw(),
            resource.as_raw(),
            current_state,
            &mut texture,
            &mut raw_bytes,
        )
    };
    if created.is_err() || texture.is_null() {
        return None;
    }
    made::at("texture moved to a fuller heap", raw_bytes);
    Some((unsafe { ID3D12Resource::from_raw(texture) }, raw_bytes))
}

static COMPACT_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(crate) fn compaction_hysteresis(
    heaps: u64,
    claimed: u64,
    block: u64,
    over_target: bool,
) -> bool {
    let following = compaction_step_with(
        COMPACT_ACTIVE.load(Ordering::Relaxed),
        heaps,
        claimed,
        block,
        over_target,
        || {
            cardmem::look_state() == crate::cardmem::LookState::PastBudget
                || cardmem::figures_readonly(false).is_some_and(|value| value.over_budget())
        },
    );
    COMPACT_ACTIVE.store(following, Ordering::Relaxed);
    following
}

pub(crate) fn compaction_cool_down() {
    COMPACT_ACTIVE.store(false, Ordering::Relaxed);
}

#[cfg(test)]
fn compaction_step(active: bool, heaps: u64, claimed: u64, block: u64, over_target: bool) -> bool {
    compaction_step_with(active, heaps, claimed, block, over_target, || false)
}

/// Hysteresis gate for texture-heap compaction. Normally waits for 3 blocks of
/// slack (`COMPACT_SLACK_BLOCKS`) to enter and stops below 2 blocks
/// (`COMPACT_STOP_BLOCKS`). Past the VRAM budget (`over_target && over_budget`),
/// allow 2 blocks of slack to enter compaction so a stranded block can be
/// reclaimed while keeping one spare block (`7132b81`).
fn compaction_step_with(
    active: bool,
    heaps: u64,
    claimed: u64,
    block: u64,
    over_target: bool,
    over_budget: impl FnOnce() -> bool,
) -> bool {
    if block == 0 || heaps == 0 {
        return false;
    }
    let free = heaps.saturating_sub(claimed);
    if active {
        return free >= block * COMPACT_STOP_BLOCKS && (over_target || free * 8 >= heaps);
    }
    if free < block * COMPACT_STOP_BLOCKS {
        return false;
    }
    if free >= block * COMPACT_SLACK_BLOCKS {
        return over_target || free * 5 >= heaps;
    }
    // Narrow [2*block, 3*block) band: query budget only when over_target.
    over_target && over_budget()
}

const COMPACT_SLACK_BLOCKS: u64 = 3;
const COMPACT_STOP_BLOCKS: u64 = 2;

#[cfg(test)]
mod compaction_tests {
    use super::*;

    const B: u64 = 32 << 20;

    #[test]
    fn hysteresis_enters_at_a_fifth_and_three_heaps_and_leaves_under_an_eighth_or_two_heaps() {
        let cases: [(bool, u64, u64, bool, bool); 14] = [
            (false, 20 * B, 20 * B, false, false),
            (false, 20 * B, 19 * B, false, false),
            (false, 15 * B, 12 * B, false, true),
            (false, 16 * B, 13 * B, false, false),
            (false, 15 * B, 13 * B, false, false),
            (false, 37 * B, 16 * B, false, true),
            (false, 40 * B, 37 * B, false, false),
            (false, 40 * B, 37 * B, true, true),
            (false, 40 * B, 38 * B, true, false),
            (true, 16 * B, 14 * B, false, true),
            (true, 17 * B, 15 * B, false, false),
            (true, 40 * B, 38 * B, true, true),
            (true, 40 * B, 39 * B, true, false),
            (true, 40 * B, 35 * B, false, true),
        ];
        for (index, (active, heaps, claimed, over, expected)) in cases.into_iter().enumerate() {
            assert_eq!(
                compaction_step(active, heaps, claimed, B, over),
                expected,
                "case {index}"
            );
        }
        assert!(!compaction_step(false, 0, 0, B, true));
        assert!(!compaction_step(true, 10 * B, 0, 0, true));
    }

    #[test]
    fn two_blocks_of_slack_enter_compaction_only_when_over_budget() {
        let enter = |free, over_budget| {
            compaction_step_with(false, 40 * B, 40 * B - free, B, true, || over_budget)
        };
        assert!(!enter(2 * B - 1, true));
        assert!(enter(2 * B, true));
        assert!(!enter(2 * B, false));
        assert!(!enter(3 * B - 1, false));
        assert!(enter(3 * B - 1, true));
        assert!(enter(3 * B, false));
        // Outside the [2*B, 3*B) + over_target band, over_budget is not queried.
        assert!(!compaction_step_with(
            false,
            8 * B,
            6 * B,
            B,
            false,
            || unreachable!()
        ));
        assert!(compaction_step_with(
            false,
            12 * B,
            9 * B,
            B,
            false,
            || unreachable!()
        ));
        assert!(!compaction_step_with(
            false,
            40 * B,
            39 * B,
            B,
            true,
            || unreachable!()
        ));
        assert!(compaction_step_with(
            true,
            40 * B,
            38 * B,
            B,
            true,
            || unreachable!()
        ));
    }

    #[test]
    fn the_stateful_hysteresis_holds_between_the_bars_and_cools_down() {
        compaction_cool_down();
        assert!(!compaction_hysteresis(16 * B, 14 * B, B, false));
        assert!(compaction_hysteresis(15 * B, 12 * B, B, false));
        assert!(compaction_hysteresis(16 * B, 14 * B, B, false));
        compaction_cool_down();
        assert!(!compaction_hysteresis(16 * B, 14 * B, B, false));
        assert!(compaction_hysteresis(15 * B, 12 * B, B, false));
        assert!(!compaction_hysteresis(17 * B, 15 * B, B, false));
        assert!(!compaction_hysteresis(16 * B, 14 * B, B, false));
        compaction_cool_down();
    }

    #[test]
    fn only_a_card_under_ten_gib_tracks_pieces_and_compacts_with_the_mid_tier_off() {
        let block_for = |d| block_for_with(d, false);
        assert!(!compacting_card(0));
        assert!(!compacting_card(32 << 30));
        assert!(!compacting_card(16 << 30));
        assert!(!compacting_card(10 << 30));
        assert!(compacting_card((10 << 30) - 1));
        assert!(compacting_card(8 << 30));
        assert!(compacting_card(6 << 30));
        for dedicated in [
            0,
            6 << 30,
            8 << 30,
            (10 << 30) - 1,
            10 << 30,
            16 << 30,
            32 << 30,
        ] {
            assert_eq!(
                compacting_card(dedicated),
                block_for(dedicated) < BLOCK,
                "{dedicated}"
            );
        }
    }

    #[test]
    fn the_mid_tier_compacts_with_32_mib_heaps_below_16_gib_only() {
        const MIB: u64 = 1 << 20;
        for dedicated in [
            10 << 30,
            12 << 30,
            16_048 * MIB,
            16_376 * MIB,
            (16 << 30) - 1,
        ] {
            assert!(compacting_card_with(dedicated, true), "{dedicated}");
            assert_eq!(
                block_for_with(dedicated, true),
                SMALL_CARD_BLOCK,
                "{dedicated}"
            );
            assert!(!compacting_card_with(dedicated, false), "{dedicated}");
            assert_eq!(block_for_with(dedicated, false), BLOCK, "{dedicated}");
        }
        for dedicated in [0, 16 << 30, 19_968 * MIB, 24 << 30, 32 << 30, 96 << 30] {
            assert!(!compacting_card_with(dedicated, true), "{dedicated}");
            assert_eq!(block_for_with(dedicated, true), BLOCK, "{dedicated}");
        }
        for dedicated in [6 << 30, 8 << 30, (10 << 30) - 1] {
            for mid in [false, true] {
                assert!(compacting_card_with(dedicated, mid));
                assert_eq!(
                    block_for_with(dedicated, mid),
                    block_for_with(dedicated, !mid)
                );
            }
        }
    }

    #[test]
    fn only_a_card_of_six_and_a_half_gib_or_less_ramps_its_heaps() {
        const MIB: u64 = 1 << 20;
        assert!(!ramping_card(0));
        assert!(ramping_card(4 << 30));
        assert!(ramping_card(6 << 30));
        assert!(ramping_card(6656 * MIB));
        assert!(!ramping_card(6656 * MIB + 1));
        assert!(!ramping_card(8 << 30));
        assert!(!ramping_card(32 << 30));
    }

    #[test]
    fn the_anti_thrash_law_holds_empty_heaps_only_under_the_target_on_a_smaller_card() {
        use crate::cardmem::LookState;
        assert!(holds_empty_heaps(LookState::UnderTarget, false));
        for current_state in [
            LookState::Unknown,
            LookState::PastTarget,
            LookState::PastBudget,
        ] {
            assert!(
                !holds_empty_heaps(current_state, false),
                "{current_state:?}"
            );
        }
        for current_state in [
            LookState::Unknown,
            LookState::UnderTarget,
            LookState::PastTarget,
            LookState::PastBudget,
        ] {
            assert!(!holds_empty_heaps(current_state, true), "{current_state:?}");
        }
    }

    #[test]
    fn only_a_smaller_card_past_its_budget_releases_blocks_idle_for_a_second() {
        use crate::cardmem::LookState;
        assert_eq!(
            idle_release_ms(LookState::PastBudget, false),
            OVER_BUDGET_IDLE_MS
        );
        for current_state in [
            LookState::Unknown,
            LookState::UnderTarget,
            LookState::PastTarget,
        ] {
            assert_eq!(
                idle_release_ms(current_state, false),
                u64::MAX,
                "{current_state:?}"
            );
        }
        for current_state in [
            LookState::Unknown,
            LookState::UnderTarget,
            LookState::PastTarget,
            LookState::PastBudget,
        ] {
            assert_eq!(
                idle_release_ms(current_state, true),
                u64::MAX,
                "{current_state:?}"
            );
        }
    }

    #[test]
    fn heap_size_steps_down_at_ten_and_seven_gib() {
        let block_for = |d| block_for_with(d, false);
        assert_eq!(block_for(0), BLOCK);
        assert_eq!(block_for(32 << 30), BLOCK);
        assert_eq!(block_for(10 << 30), BLOCK);
        assert_eq!(block_for((10 << 30) - 1), SMALL_CARD_BLOCK);
        assert_eq!(block_for(8 << 30), SMALL_CARD_BLOCK);
        assert_eq!(block_for(7 << 30), SMALL_CARD_BLOCK);
        assert_eq!(block_for((7 << 30) - 1), TINY_CARD_BLOCK);
        assert_eq!(block_for(6 << 30), TINY_CARD_BLOCK);
        assert_eq!(block_for(1), TINY_CARD_BLOCK);
        assert_eq!(
            (BLOCK, SMALL_CARD_BLOCK, TINY_CARD_BLOCK),
            (64 << 20, 32 << 20, 16 << 20)
        );
        assert_eq!(SMALL_CARD_BLOCK % (64 << 10), 0);
        assert_eq!(TINY_CARD_BLOCK % (64 << 10), 0);
    }
}

#[cfg(test)]
mod relocate_tests {
    use super::*;
    use crate::host;
    use crate::host::Host;
    use std::mem;
    use std::ptr;
    use std::slice;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    const SIDE: u32 = 1024;

    fn side_desc() -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(SIDE),
            Height: SIDE,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        }
    }

    fn buffer(
        host: &Host,
        category: D3D12_HEAP_TYPE,
        length: u64,
        current_state: D3D12_RESOURCE_STATES,
    ) -> ID3D12Resource {
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: length,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut created: Option<ID3D12Resource> = None;
        unsafe {
            host.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: category,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &descriptor,
                    current_state,
                    None,
                    &mut created,
                )
                .expect("CreateCommittedResource");
        }
        created.expect("buffer")
    }

    fn mapped(buffer: &ID3D12Resource) -> *mut u8 {
        let mut location = ptr::null_mut();
        unsafe { buffer.Map(0, None, Some(&mut location)) }.expect("Map");
        location.cast()
    }

    fn footprint(
        host: &Host,
        texture: &ID3D12Resource,
    ) -> (D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u64) {
        let mut table_row = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        unsafe {
            host.device.GetCopyableFootprints(
                &texture.GetDesc(),
                0,
                1,
                0,
                Some(&mut table_row),
                None,
                None,
                Some(&mut total),
            );
        }
        (table_row, total)
    }

    fn placed(
        buffer: &ID3D12Resource,
        table_row: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    ) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: table_row,
            },
        }
    }

    fn whole(texture: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        }
    }

    fn on_own_queue(host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
        unsafe {
            let allocator: ID3D12CommandAllocator = host
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList = host
                .device
                .CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    &allocator,
                    None::<&ID3D12PipelineState>,
                )
                .expect("CreateCommandList");
            record(&list);
            list.Close().expect("close");
            let queue: ID3D12CommandQueue = host
                .device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("cast"))]);
            let finished: ID3D12Fence = host
                .device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .expect("CreateFence");
            queue.Signal(&finished, 1).expect("Signal");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            finished
                .SetEventOnCompletion(1, event)
                .expect("SetEventOnCompletion");
            let waited = WaitForSingleObject(event, 10_000);
            let _ = CloseHandle(event);
            assert_eq!(waited, WAIT_OBJECT_0, "the queue never finished");
            host.device
                .GetDeviceRemovedReason()
                .expect("device removed");
        }
    }

    fn rows_of(location: *const u8, table_row: D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> Vec<u8> {
        let tight = SIDE as usize * 4;
        let pitch = table_row.Footprint.RowPitch as usize;
        (0..SIDE as usize)
            .flat_map(|index| {
                unsafe {
                    slice::from_raw_parts(
                        location.add(table_row.Offset as usize + index * pitch),
                        tight,
                    )
                }
                .to_vec()
            })
            .collect()
    }

    fn fill(host: &Host, texture: &ID3D12Resource, pattern: &[u8]) {
        let (table_row, total) = footprint(host, texture);
        let upload = buffer(
            host,
            D3D12_HEAP_TYPE_UPLOAD,
            total,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        let location = mapped(&upload);
        let (tight, pitch) = (SIDE as usize * 4, table_row.Footprint.RowPitch as usize);
        for (index, text_line) in pattern.chunks_exact(tight).enumerate() {
            unsafe {
                ptr::copy_nonoverlapping(
                    text_line.as_ptr(),
                    location.add(table_row.Offset as usize + index * pitch),
                    tight,
                )
            };
        }
        unsafe { upload.Unmap(0, None) };
        on_own_queue(host, |l| unsafe {
            l.CopyTextureRegion(&whole(texture), 0, 0, 0, &placed(&upload, table_row), None);
            l.ResourceBarrier(&[host::transition(
                texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
        });
    }

    fn copied_and_read(host: &Host, resource: &ID3D12Resource, into: &ID3D12Resource) -> Vec<u8> {
        let (table_row, total) = footprint(host, into);
        let readback = buffer(
            host,
            D3D12_HEAP_TYPE_READBACK,
            total,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        on_own_queue(host, |l| unsafe {
            l.CopyResource(into, resource);
            l.ResourceBarrier(&[host::transition(
                into,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            l.CopyTextureRegion(&placed(&readback, table_row), 0, 0, 0, &whole(into), None);
        });
        let raw_bytes = rows_of(mapped(&readback), table_row);
        unsafe { readback.Unmap(0, None) };
        raw_bytes
    }

    struct Own(*mut c_void);

    impl Own {
        fn new(host: &Host, block: u64) -> Self {
            let adapter: IDXGIAdapter = unsafe {
                CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                    .and_then(|value| value.EnumAdapterByLuid(host.device.GetAdapterLuid()))
            }
            .expect("the host's adapter");
            let mut heaps = ptr::null_mut();
            unsafe {
                velo_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), block, 1, &mut heaps)
            }
            .ok()
            .expect("an allocator");
            Self(heaps)
        }

        fn place(&self, host: &Host, descriptor: &D3D12_RESOURCE_DESC) -> ID3D12Resource {
            self.placed(host, descriptor).0
        }

        fn placed(&self, host: &Host, descriptor: &D3D12_RESOURCE_DESC) -> (ID3D12Resource, u32) {
            self.placed_as(host, descriptor, 0)
        }

        fn placed_as(
            &self,
            host: &Host,
            descriptor: &D3D12_RESOURCE_DESC,
            persistent: i32,
        ) -> (ID3D12Resource, u32) {
            let (mut texture, mut raw_bytes, mut how, mut stored) =
                (ptr::null_mut(), 0u64, 0u32, 0u64);
            unsafe {
                velo_d3d12ma_texture(
                    self.0,
                    host.device.as_raw(),
                    descriptor,
                    D3D12_RESOURCE_STATE_COPY_DEST.0,
                    persistent,
                    &TEST_LEDGER,
                    &mut texture,
                    &mut raw_bytes,
                    &mut how,
                    &mut stored,
                )
            }
            .ok()
            .expect("a placed texture");
            assert_eq!(how & 3, 0, "pooled, within the budget");
            (unsafe { ID3D12Resource::from_raw(texture) }, how)
        }

        fn heap_of(&self, texture: &ID3D12Resource) -> u64 {
            let (mut heap, mut claimed, mut size) = (0u64, 0u64, 0u64);
            unsafe {
                velo_d3d12ma_where(self.0, texture.as_raw(), &mut heap, &mut claimed, &mut size)
            };
            assert_ne!(heap, 0, "a tracked piece");
            heap
        }

        fn blocks(&self) -> [u64; 3] {
            let (mut total, mut raw_bytes, mut spare) = (0u64, 0u64, 0u64);
            unsafe { velo_d3d12ma_blocks(self.0, &mut total, &mut raw_bytes, &mut spare) };
            [total, raw_bytes, spare]
        }

        fn card_bytes(&self) -> u64 {
            let (mut everything, mut claimed) = (0u64, 0u64);
            unsafe { velo_d3d12ma_bytes(self.0, &mut everything, &mut claimed) };
            everything
        }

        fn relocate(&self, host: &Host, resource: &ID3D12Resource) -> ID3D12Resource {
            self.try_relocate(host, resource)
                .expect("a piece in a fuller heap")
        }

        fn try_relocate(
            &self,
            host: &Host,
            resource: &ID3D12Resource,
        ) -> windows::core::Result<ID3D12Resource> {
            let (mut texture, mut raw_bytes) = (ptr::null_mut(), 0u64);
            unsafe {
                velo_d3d12ma_relocate(
                    self.0,
                    host.device.as_raw(),
                    resource.as_raw(),
                    D3D12_RESOURCE_STATE_COPY_DEST.0,
                    &mut texture,
                    &mut raw_bytes,
                )
            }
            .ok()?;
            assert!(raw_bytes > 0 && !texture.is_null());
            Ok(unsafe { ID3D12Resource::from_raw(texture) })
        }

        fn two_heaps(
            &self,
            host: &Host,
            descriptor: &D3D12_RESOURCE_DESC,
        ) -> (Vec<ID3D12Resource>, ID3D12Resource, u64, u64) {
            let mut ours: Vec<(ID3D12Resource, u64)> = Vec::new();
            let (lone, sparse_heap) = loop {
                let created = self.place(host, descriptor);
                let heap = self.heap_of(&created);
                if self.blocks()[0] == 2 {
                    break (created, heap);
                }
                ours.push((created, heap));
                assert!(ours.len() < 8192, "a second heap was never made");
            };
            assert!(ours.len() >= 3, "a heap holds at least three textures");
            let dense_heap = ours[0].1;
            assert!(
                ours.iter().all(|&(_, heap)| heap == dense_heap),
                "the first heap fills before the second is made"
            );
            assert_ne!(dense_heap, sparse_heap);
            drop(ours.pop());
            (
                ours.into_iter().map(|(t, _)| t).collect(),
                lone,
                dense_heap,
                sparse_heap,
            )
        }

        fn sparse(&self) -> Vec<u64> {
            let mut heaps = vec![0u64; 64];
            let (mut total, mut free) = (0u64, 0u64);
            unsafe {
                velo_d3d12ma_sparse(self.0, 500, heaps.as_mut_ptr(), 64, &mut total, &mut free)
            };
            heaps.truncate(total as usize);
            heaps
        }
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn d3d12_spill_trim_keeps_two_reusable_small_card_blocks() {
        let host = host::host().expect("a D3D12 device");
        let owned = Own::new(host, SMALL_CARD_BLOCK);
        let descriptor = D3D12_RESOURCE_DESC {
            Width: 2048,
            Height: 2048,
            ..side_desc()
        };
        let mut textures = Vec::new();
        while owned.blocks()[0] < 8 {
            textures.push(owned.place(host, &descriptor));
            assert!(textures.len() < 64, "eight small blocks were never made");
        }
        drop(textures);
        assert_eq!(owned.blocks(), [8, 8 * SMALL_CARD_BLOCK, 8]);

        let floor = crate::cardmem::spare_least_for(SMALL_CARD_BLOCK);
        for _ in 0..2 {
            unsafe { velo_d3d12ma_keep_empty(owned.0, floor, u64::MAX) };
            assert_eq!(owned.blocks(), [2, 2 * SMALL_CARD_BLOCK, 2]);
        }
        let (_texture, how) = owned.placed(host, &descriptor);
        assert_ne!(how & 8, 0, "the allocation reuses a kept block");
        assert_eq!(owned.blocks(), [2, 2 * SMALL_CARD_BLOCK, 1]);
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn d3d12_texheap_relocate_preserves_pixels_and_frees_sparse_block() {
        velo_core::logging::init();
        let host = host::host().expect("a D3D12 device");
        let owned = Own::new(host, TINY_CARD_BLOCK);
        let descriptor = side_desc();
        assert_eq!(owned.blocks(), [0, 0, 0], "an allocator of the test's own");
        let (ours, lone, dense_heap, sparse_heap) = owned.two_heaps(host, &descriptor);
        assert_eq!(owned.blocks(), [2, 2 * TINY_CARD_BLOCK, 0]);
        assert_eq!(
            owned.sparse(),
            vec![sparse_heap],
            "the lone texture's heap is the one sparse heap"
        );

        let pattern: Vec<u8> = (0..SIDE as usize * SIDE as usize * 4)
            .map(|index| (index as u8).wrapping_mul(29).wrapping_add(7))
            .collect();
        fill(host, &lone, &pattern);

        let moved = owned.relocate(host, &lone);
        assert_eq!(
            owned.heap_of(&moved),
            dense_heap,
            "moved into the dense heap, never the one it leaves"
        );
        assert_eq!(
            copied_and_read(host, &lone, &moved),
            pattern,
            "every pixel survives the move"
        );

        drop(lone);
        assert_eq!(
            owned.blocks(),
            [2, 2 * TINY_CARD_BLOCK, 1],
            "the sparse heap is empty and kept"
        );
        assert!(
            owned.sparse().is_empty(),
            "an empty heap is never a sparse one to move from"
        );
        let card = owned.card_bytes();
        unsafe { velo_d3d12ma_keep_empty(owned.0, 0, u64::MAX) };
        assert_eq!(
            owned.blocks(),
            [1, TINY_CARD_BLOCK, 0],
            "the empty heap goes back to the driver"
        );
        assert_eq!(
            owned.card_bytes(),
            card - TINY_CARD_BLOCK,
            "its memory leaves the card"
        );
        drop((moved, ours));
        unsafe { velo_d3d12ma_keep_empty(owned.0, 0, u64::MAX) };
        assert_eq!(owned.blocks(), [0, 0, 0]);
        assert_eq!(owned.card_bytes(), 0);
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn d3d12_texheap_relocates_a_4k_placed_texture_and_refuses_with_nowhere_denser() {
        velo_core::logging::init();
        let host = host::host().expect("a D3D12 device");
        let small = D3D12_RESOURCE_DESC {
            Width: 32,
            Height: 32,
            ..side_desc()
        };

        let owned = Own::new(host, TINY_CARD_BLOCK);
        let (first, how) = owned.placed(host, &small);
        assert_ne!(how & 4, 0, "placed on 4 KiB");
        let earlier = (owned.blocks(), owned.card_bytes());
        assert!(
            owned.try_relocate(host, &first).is_err(),
            "no other heap to move into"
        );
        assert_eq!(
            (owned.blocks(), owned.card_bytes()),
            earlier,
            "a refused move makes and frees nothing"
        );
        drop(first);

        let owned = Own::new(host, TINY_CARD_BLOCK);
        let (ours, lone, dense_heap, sparse_heap) = owned.two_heaps(host, &small);
        assert_eq!(owned.sparse(), vec![sparse_heap]);
        let moved = owned.relocate(host, &lone);
        assert_eq!(
            owned.heap_of(&moved),
            dense_heap,
            "a 4 KiB texture moves into its own pool's denser heap"
        );
        drop(lone);
        assert_eq!(owned.blocks(), [2, 2 * TINY_CARD_BLOCK, 1]);
        unsafe { velo_d3d12ma_keep_empty(owned.0, 0, u64::MAX) };
        assert_eq!(
            owned.blocks(),
            [1, TINY_CARD_BLOCK, 0],
            "the 4 KiB pool's sparse heap is released"
        );
        drop((moved, ours));
    }

    fn read_back(host: &Host, texture: &ID3D12Resource) -> Vec<u8> {
        let (table_row, total) = footprint(host, texture);
        let readback = buffer(
            host,
            D3D12_HEAP_TYPE_READBACK,
            total,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        on_own_queue(host, |l| unsafe {
            l.CopyTextureRegion(
                &placed(&readback, table_row),
                0,
                0,
                0,
                &whole(texture),
                None,
            )
        });
        let raw_bytes = rows_of(mapped(&readback), table_row);
        unsafe { readback.Unmap(0, None) };
        raw_bytes
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn d3d12_relocation_reads_back_byte_exact_while_the_old_piece_is_read_and_releases_its_block() {
        velo_core::logging::init();
        let host = host::host().expect("a D3D12 device");
        let owned = Own::new(host, TINY_CARD_BLOCK);
        let descriptor = side_desc();
        let (ours, lone, dense_heap, sparse_heap) = owned.two_heaps(host, &descriptor);
        assert_eq!(owned.sparse(), vec![sparse_heap]);
        let pattern: Vec<u8> = (0..SIDE as usize * SIDE as usize * 4)
            .map(|index| (index as u8).wrapping_mul(53).wrapping_add(11))
            .collect();
        fill(host, &lone, &pattern);

        let moved = owned.relocate(host, &lone);
        assert_eq!(owned.heap_of(&moved), dense_heap);
        let (from_old, into_new) = std::thread::scope(|scope| {
            let reader = scope.spawn(|| (0..4).map(|_| read_back(host, &lone)).collect::<Vec<_>>());
            let mover = scope.spawn(|| copied_and_read(host, &lone, &moved));
            (
                reader.join().expect("the old piece's readback"),
                mover.join().expect("the copy"),
            )
        });
        for (index, read) in from_old.iter().enumerate() {
            assert!(
                read == &pattern,
                "readback {index} of the relocated_from piece is byte-exact"
            );
        }
        assert!(into_new == pattern, "the moved texture is byte-exact");
        assert!(
            read_back(host, &moved) == pattern,
            "and reads back byte-exact on its own"
        );

        let card = owned.card_bytes();
        assert_eq!(
            owned.blocks()[0],
            2,
            "the old block stays while relocated_from holds it"
        );
        drop(lone);
        assert_eq!(owned.blocks(), [2, 2 * TINY_CARD_BLOCK, 1]);
        let released = unsafe { velo_d3d12ma_keep_empty(owned.0, 0, u64::MAX) };
        assert_eq!(
            released, TINY_CARD_BLOCK,
            "the old block is released and counted"
        );
        assert_eq!(owned.blocks(), [1, TINY_CARD_BLOCK, 0]);
        assert_eq!(owned.card_bytes(), card - TINY_CARD_BLOCK);
        assert!(
            read_back(host, &moved) == pattern,
            "the moved texture outlives the old block"
        );
        drop((moved, ours));
    }

    #[test]
    fn pressure_trim_respects_cooldown_and_alias_drain() {
        let latest = AtomicU64::new(0);
        // Suppressed while a replaced alias pool is draining; does not consume cooldown.
        assert!(!should_trim_for_pressure(1_000, &latest, true));
        assert_eq!(latest.load(Ordering::Relaxed), 0);

        // Fires once normal pressure is observed, then enforces the 500 ms cooldown.
        assert!(should_trim_for_pressure(1_000, &latest, false));
        assert!(!should_trim_for_pressure(1_000, &latest, false));
        assert!(!should_trim_for_pressure(1_499, &latest, false));

        // Fires again once the cooldown expires, unless an alias pool is draining.
        assert!(!should_trim_for_pressure(1_500, &latest, true));
        assert!(should_trim_for_pressure(1_500, &latest, false));
        assert!(!should_trim_for_pressure(1_999, &latest, false));
        assert!(should_trim_for_pressure(2_000, &latest, false));
    }
}
