//! WDDM video-memory residency priorities (`ID3D12Device1::SetResidencyPriority`).
//!
//! By default every D3D12 heap and committed resource receives
//! `D3D12_RESIDENCY_PRIORITY_NORMAL`. On 6–12 GiB GPUs under memory pressure,
//! WDDM's video memory manager (`VidMm`) treats render targets, depth-stencil
//! buffers, frame-generation surfaces, and GPU work heaps the same as cold
//! streamed textures or system-memory staging buffers, causing eviction stalls
//! when hot frame resources are paged out across PCIe.
//!
//! This module assigns a four-tier priority hierarchy strictly within D3D12's
//! guaranteed non-privileged range (`LOW`..=`HIGH`; `MAXIMUM` is avoided per
//! Microsoft's D3D12 guidance because it is not guaranteed on all systems):
//!
//! - [`Priority::Critical`] (`D3D12_RESIDENCY_PRIORITY_HIGH`, `0xA001_0000`):
//!   committed render targets, depth-stencil textures and depth twins, frame
//!   generation and sharpening surfaces, and card-local buffer heaps (`heaps::Kind::Card`).
//! - [`Priority::Elevated`] (`0x9000_0000`, midpoint between `NORMAL` and `HIGH`):
//!   committed unordered-access textures, shader-writable card buffers, and
//!   CPU-visible VRAM (`GPU_UPLOAD` / NVAPI CVV) allocations.
//! - *(Untouched WDDM default `NORMAL`, `0x7800_0000`)*: read-only streamed and
//!   sampled textures, so WDDM trims cold streamed textures before hot targets.
//! - [`Priority::Low`] (`D3D12_RESIDENCY_PRIORITY_LOW`, `0x5000_0000`):
//!   system-memory upload, read-back, and shared staging heaps/buffers.
//!
//! Note: D3D12 requires `SetResidencyPriority` to be called on committed
//! resources or on the owning `ID3D12Heap` (never on placed resources).

use crate::cardmem;
use crate::cardmem::LEDGER_DEBT;
use crate::cardmem::LEDGER_DEBT_BYTES;
use crate::heaps;
use crate::host;
use crate::host::Host;
use crate::perf_flags;
use crate::stall;
use crate::stall::Doing;
use std::env;
use std::hint;
use std::sync::LazyLock;
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use velo_core::switch;

use windows::Win32::Foundation::{
    CloseHandle, E_NOINTERFACE, E_NOTIMPL, ERROR_TIMEOUT, HANDLE, WAIT_FAILED,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_RESIDENCY_FLAG_DENY_OVERBUDGET, D3D12_RESIDENCY_FLAGS,
    D3D12_RESIDENCY_PRIORITY, D3D12_RESIDENCY_PRIORITY_HIGH, D3D12_RESIDENCY_PRIORITY_LOW,
    ID3D12CommandList, ID3D12CommandQueue, ID3D12Device, ID3D12Device1, ID3D12Device3,
    ID3D12DeviceChild, ID3D12Fence, ID3D12Heap, ID3D12Pageable, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

/// Midpoint between `D3D12_RESIDENCY_PRIORITY_NORMAL` (`0x7800_0000`) and
/// `D3D12_RESIDENCY_PRIORITY_HIGH` (`0xA001_0000`).
const PRIORITY_ELEVATED: D3D12_RESIDENCY_PRIORITY =
    D3D12_RESIDENCY_PRIORITY(0x9000_0000_u32 as i32);

/// Residency tier for a committed resource or `ID3D12Heap`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Priority {
    /// Render targets, depth-stencil buffers, frame-gen/sharpening surfaces,
    /// and card-local buffer heaps (`D3D12_RESIDENCY_PRIORITY_HIGH`).
    Critical,
    /// Shader-writable UAV textures, card UAV buffers, and CPU-visible VRAM
    /// buffers (strictly above WDDM `NORMAL`, below `Critical`).
    Elevated,
    /// System-memory upload, read-back, and shared staging allocations
    /// (`D3D12_RESIDENCY_PRIORITY_LOW`).
    Low,
}

impl Priority {
    #[inline]
    pub(crate) const fn raw(self) -> D3D12_RESIDENCY_PRIORITY {
        match self {
            Self::Critical => D3D12_RESIDENCY_PRIORITY_HIGH,
            Self::Elevated => PRIORITY_ELEVATED,
            Self::Low => D3D12_RESIDENCY_PRIORITY_LOW,
        }
    }

    #[inline]
    const fn bucket(self) -> usize {
        match self {
            Self::Critical => 0,
            Self::Elevated => 1,
            Self::Low => 2,
        }
    }
}

/// Applied residency priority calls by tier (`[Critical, Elevated, Low]`) plus failures.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Cleared once if the runtime reports `ID3D12Device1` / `SetResidencyPriority` unsupported.
static SUPPORTED: AtomicBool = AtomicBool::new(true);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Auto,
    On,
    Off,
}

fn mode(value: Option<&std::ffi::OsStr>) -> Mode {
    const WORDS: [&str; 9] = ["auto", "1", "on", "true", "yes", "0", "off", "false", "no"];
    match switch::word_in("VELO_RESIDENCY_PRIORITY", value, &WORDS) {
        Some("1" | "on" | "true" | "yes") => Mode::On,
        Some("0" | "off" | "false" | "no") => Mode::Off,
        _ => Mode::Auto,
    }
}

fn decide(chosen_mode: Mode, dedicated: u64) -> Option<bool> {
    match chosen_mode {
        Mode::On => Some(true),
        Mode::Off => Some(false),
        Mode::Auto if dedicated == 0 => None,
        Mode::Auto => Some(!heaps::low_end(dedicated)),
    }
}

#[inline]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    static MODE: LazyLock<Mode> =
        LazyLock::new(|| mode(env::var_os("VELO_RESIDENCY_PRIORITY").as_deref()));
    if let Some(&on) = ON.get() {
        return on;
    }
    let dedicated = match *MODE {
        Mode::Auto => host::host_if_initialized().map_or(0, Host::adapter_memory),
        Mode::On | Mode::Off => 0,
    };
    let Some(on) = decide(*MODE, dedicated) else {
        return true;
    };
    *ON.get_or_init(|| {
        tracing::info!(
            on,
            mode = ?*MODE,
            dedicated_mb = dedicated >> 20,
            "residency: WDDM tiered residency priorities (VELO_RESIDENCY_PRIORITY=0|1|auto; auto is off under 10 GiB)"
        );
        on
    })
}

/// Classifies a committed texture's `D3D12_RESOURCE_FLAGS` bitmask into a
/// residency tier, or `None` to leave read-only/streamed textures at WDDM's
/// default `NORMAL` priority.
///
/// Bit definitions match `D3D12_RESOURCE_FLAGS`:
/// `0x1` = `ALLOW_RENDER_TARGET`, `0x2` = `ALLOW_DEPTH_STENCIL`,
/// `0x4` = `ALLOW_UNORDERED_ACCESS`.
#[inline]
pub(crate) const fn for_texture_flags(flag_bits: u32) -> Option<Priority> {
    const ALLOW_RENDER_TARGET: u32 = 1;
    const ALLOW_DEPTH_STENCIL: u32 = 2;
    const ALLOW_UNORDERED_ACCESS: u32 = 4;
    if flag_bits & (ALLOW_RENDER_TARGET | ALLOW_DEPTH_STENCIL) != 0 {
        Some(Priority::Critical)
    } else if flag_bits & ALLOW_UNORDERED_ACCESS != 0 {
        Some(Priority::Elevated)
    } else {
        None
    }
}

/// Sets the WDDM residency priority of a **committed** `ID3D12Resource`.
///
/// Must not be called on placed resources (call [`set_heap`] on their owning
/// `ID3D12Heap` instead).
pub(crate) fn set_resource(device: &ID3D12Device, resource: &ID3D12Resource, priority: Priority) {
    if !enabled() || !SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(pageable) = resource.cast::<ID3D12Pageable>() {
        set_pageable(device, &pageable, priority);
    }
}

/// Sets the WDDM residency priority of an `ID3D12Heap` (covering all resources
/// placed inside it).
pub(crate) fn set_heap(device: &ID3D12Device, heap: &ID3D12Heap, priority: Priority) {
    if !enabled() || !SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(pageable) = heap.cast::<ID3D12Pageable>() {
        set_pageable(device, &pageable, priority);
    }
}

fn set_pageable(device: &ID3D12Device, pageable: &ID3D12Pageable, priority: Priority) {
    let Ok(device1) = device.cast::<ID3D12Device1>() else {
        if SUPPORTED.swap(false, Ordering::Relaxed) {
            tracing::info!(
                "residency: ID3D12Device1 unavailable; leaving default residency priorities"
            );
        }
        return;
    };
    let objects = [Some(pageable.clone())];
    let priorities = [priority.raw()];
    // SAFETY: `objects` and `priorities` are valid 1-element arrays backed by a live pageable.
    let result = unsafe { device1.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) };
    match result {
        Ok(()) => {
            COUNTS[priority.bucket()].fetch_add(1, Ordering::Relaxed);
        }
        Err(e) if e.code() == E_NOTIMPL || e.code() == E_NOINTERFACE => {
            if SUPPORTED.swap(false, Ordering::Relaxed) {
                tracing::info!(error = %e, "residency: SetResidencyPriority unsupported; leaving default priorities");
            }
        }
        Err(e) => {
            COUNTS[3].fetch_add(1, Ordering::Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::debug!(error = %e, ?priority, "residency: SetResidencyPriority failed (said once)");
            }
        }
    }
}

// Asynchronous paging for committed, read-only textures (`ID3D12Device3::EnqueueMakeResident`,
// fenced residency tracking). Submitted command lists wait on the GPU via
// `queue.Wait`; in-place descriptor writers wait on the CPU via `settle`. Placed resources
// stay under their owning heap's residency policy.

struct PagingFence {
    device: usize,
    fence: ID3D12Fence,
    value: u64,
}

struct Pending {
    device: usize,
    resource: ID3D12Resource,
    fence: ID3D12Fence,
    value: u64,
    waited: Vec<usize>,
}

struct Paging {
    free: Vec<PagingFence>,
    pending: Vec<Pending>,
}

// SAFETY: D3D12 fences and resources are free-threaded.
unsafe impl Send for Paging {}

static ASYNC_SUPPORTED: AtomicBool = AtomicBool::new(true);
static PAGING_BACKOFF: AtomicBool = AtomicBool::new(false);
const SETTLE_WAIT: Duration = Duration::from_millis(50);
const GATE_WAIT: Duration = Duration::from_secs(2);
const PAGING_FALLBACK_POLL: Duration = Duration::from_millis(1);
const MAX_FREE_FENCES: usize = 64;
static PAGING: Mutex<Paging> = Mutex::new(Paging {
    free: Vec::new(),
    pending: Vec::new(),
});

struct PagingEvent(Option<HANDLE>);

impl Drop for PagingEvent {
    fn drop(&mut self) {
        if let Some(raw_handle) = self.0.take() {
            // SAFETY: thread-owned event handle; closing it removes our handle
            // table entry while the kernel keeps the KEVENT alive if any fence
            // wait still references it.
            unsafe {
                let _ = CloseHandle(raw_handle);
            }
        }
    }
}

fn push_capped<T>(pool: &mut Vec<T>, item: T, limit: usize) -> Option<T> {
    if pool.len() < limit {
        pool.push(item);
        None
    } else {
        Some(item)
    }
}

thread_local! {
    static PAGING_EVENT: PagingEvent = PagingEvent(
        // SAFETY: unnamed auto-reset event closed on thread exit by `PagingEvent::drop`.
        unsafe { CreateEventW(None, false, false, None) }.ok(),
    );
}

/// Entries in [`Paging::pending`]: 0 lets [`gate`] and [`settle`] skip the lock.
static PENDING: AtomicU64 = AtomicU64::new(0);

/// Textures made resident asynchronously, enqueues refused, CPU waits in
/// [`settle`], queue waits put by [`gate`].
static ASYNC_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn paging() -> MutexGuard<'static, Paging> {
    PAGING.lock().unwrap_or_else(|error| error.into_inner())
}

fn may_page_async(space_left: Option<u64>, backing_off: bool) -> bool {
    !backing_off && space_left != Some(0)
}

fn admits_async_paging() -> bool {
    may_page_async(cardmem::room().1, PAGING_BACKOFF.load(Ordering::Acquire))
}

/// A resource created with `CREATE_NOT_RESIDENT` must be enqueued via [`enqueue`]
/// before publication. Older drivers keep the synchronous resident creation path.
pub(crate) fn texture_heap_flag(device: &ID3D12Device) -> D3D12_HEAP_FLAGS {
    if !perf_flags::async_resident()
        || !ASYNC_SUPPORTED.load(Ordering::Relaxed)
        || !admits_async_paging()
    {
        return D3D12_HEAP_FLAG_NONE;
    }
    if device.cast::<ID3D12Device3>().is_ok() {
        D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT
    } else {
        if ASYNC_SUPPORTED.swap(false, Ordering::Relaxed) {
            tracing::info!(
                "residency: ID3D12Device3 unavailable, using synchronous texture residency"
            );
        }
        D3D12_HEAP_FLAG_NONE
    }
}

/// Derives a consistent device identity key from any D3D12 device child
/// (`ID3D12Resource`, `ID3D12CommandQueue`, etc.) via `ID3D12DeviceChild::GetDevice`.
fn device_key_of(child: &ID3D12DeviceChild) -> Option<usize> {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: live D3D12 device child; out pointer receives an owning AddRef.
    unsafe { child.GetDevice(&mut device) }
        .ok()
        .and(device)
        .map(|item| item.as_raw() as usize)
}

/// Returns `true` only when the queue's owning device key matches the pending
/// residency entry's device key. Mismatch or missing key fails closed to CPU wait
/// so the GPU can never sample a non-resident texture.
#[inline]
fn gate_uses_queue_wait(queue_device_key: Option<usize>, pending_device: usize) -> bool {
    queue_device_key == Some(pending_device)
}

/// Enqueues a nonresident texture before the caller publishes it. On refusal
/// the caller drops it and retries normal resident creation.
pub(crate) fn enqueue(device: &ID3D12Device, resource: &ID3D12Resource) -> bool {
    let retries = retries_past_refusal(cardmem::ledger_mode(), cardmem::large_card_now());
    if !admits_async_paging() {
        ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
        if retries {
            cardmem::relieve();
        }
        return false;
    }
    let Ok(pageable) = resource.cast::<ID3D12Pageable>() else {
        return false;
    };
    let Ok(paging_device) = device.cast::<ID3D12Device3>() else {
        return false;
    };
    let device_key = device_key_of(resource).unwrap_or_else(|| device.as_raw() as usize);
    // Creation and enqueue can enter the driver; keep them outside `PAGING`.
    let free = {
        let mut paging_result = paging();
        paging_result
            .free
            .iter()
            .rposition(|this_free| this_free.device == device_key)
            .map(|item| paging_result.free.swap_remove(item))
    };
    let mut f = match free {
        Some(this_free) => this_free,
        // SAFETY: plain fence creation on the live device.
        None => match unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) } {
            Ok(fence) => PagingFence {
                device: device_key,
                fence,
                value: 0,
            },
            Err(_) => {
                ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
                return false;
            }
        },
    };
    let value = f.value + 1;
    // SAFETY: a live pageable of `device` and a fence of ours, used by this
    // enqueue alone; the paging queue signals `value` once resident.
    let make_resident = |flag_bits| unsafe {
        paging_device.EnqueueMakeResident(flag_bits, &[Some(pageable.clone())], &f.fence, value)
    };
    let (requested, owed) = resident_or_owed(retries, make_resident, cardmem::relieve);
    if owed {
        owe_residency(device, resource);
    }
    let mut paging_result = paging();
    if let Err(e) = requested {
        let excess = push_capped(&mut paging_result.free, f, MAX_FREE_FENCES);
        drop(paging_result);
        drop(excess);
        ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::info!(error = %e, "residency: EnqueueMakeResident refused; creating texture resident instead (said once)");
        }
        return false;
    }
    f.value = value;
    paging_result.pending.push(Pending {
        device: device_key,
        resource: resource.clone(),
        fence: f.fence,
        value,
        waited: Vec::new(),
    });
    PENDING.store(paging_result.pending.len() as u64, Ordering::Release);
    ASYNC_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    true
}

fn retries_past_refusal(chosen_mode: crate::cardmem::LedgerMode, large_card: bool) -> bool {
    chosen_mode != crate::cardmem::LedgerMode::Off && !large_card
}

fn resident_or_owed<T, E>(
    retries: bool,
    mut make_resident: impl FnMut(D3D12_RESIDENCY_FLAGS) -> Result<T, E>,
    relieve: impl FnOnce(),
) -> (Result<T, E>, bool) {
    let requested = make_resident(D3D12_RESIDENCY_FLAG_DENY_OVERBUDGET);
    if requested.is_ok() || !retries {
        return (requested, false);
    }
    relieve();
    let requested = make_resident(D3D12_RESIDENCY_FLAG_DENY_OVERBUDGET);
    let owed = requested.is_err();
    (requested, owed)
}

fn owe_residency(device: &ID3D12Device, resource: &ID3D12Resource) {
    let raw_bytes = unsafe {
        device
            .GetResourceAllocationInfo(0, &[resource.GetDesc()])
            .SizeInBytes
    };
    cardmem::add(LEDGER_DEBT, 1);
    cardmem::add(LEDGER_DEBT_BYTES, raw_bytes);
}

fn prune(
    paging: &mut Paging,
    retired: &mut Vec<ID3D12Resource>,
    excess_fences: &mut Vec<PagingFence>,
) {
    let mut i = 0;
    while i < paging.pending.len() {
        // SAFETY: plain fence query (`u64::MAX` once device is removed).
        let completed = unsafe { paging.pending[i].fence.GetCompletedValue() };
        if completed >= paging.pending[i].value {
            let finished = paging.pending.swap_remove(i);
            retired.push(finished.resource);
            if completed != u64::MAX {
                let paging_fence = PagingFence {
                    device: finished.device,
                    fence: finished.fence,
                    value: finished.value,
                };
                if let Some(excess) = push_capped(&mut paging.free, paging_fence, MAX_FREE_FENCES) {
                    excess_fences.push(excess);
                }
            }
        } else {
            i += 1;
        }
    }
    if paging.pending.is_empty() {
        PAGING_BACKOFF.store(false, Ordering::Release);
    }
    PENDING.store(paging.pending.len() as u64, Ordering::Release);
}

#[cfg(test)]
#[inline(never)]
pub(crate) fn delay_for_test(device: &ID3D12Device, resource: &ID3D12Resource) -> ID3D12Fence {
    let fence = unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    let mut paging_result = paging();
    paging_result.pending.push(Pending {
        device: device_key_of(resource).unwrap(),
        fence: fence.clone(),
        value: 1,
        resource: resource.clone(),
        waited: Vec::new(),
    });
    PENDING.store(paging_result.pending.len() as u64, Ordering::Release);
    PAGING_BACKOFF.store(true, Ordering::Release);
    fence
}

/// Inserts GPU fence waits on `queue` for any pending asynchronous texture
/// residency operations not yet waited on by this queue. If it cannot do
/// that and the bounded CPU fallback fails, the caller must stop submission.
#[inline]
pub(crate) fn gate(queue: &ID3D12CommandQueue) -> windows::core::Result<()> {
    if PENDING.load(Ordering::Acquire) == 0 {
        return Ok(());
    }
    gate_pending(queue)
}

#[inline(never)]
fn gate_pending(queue: &ID3D12CommandQueue) -> windows::core::Result<()> {
    let mut retired = Vec::new();
    let mut excess_fences = Vec::new();
    let lookup_key = queue.as_raw() as usize;
    // Derive the queue's owning device key identically via ID3D12DeviceChild::GetDevice.
    let queue_dev_key = device_key_of(queue);
    let mut paging_result = paging();
    prune(&mut paging_result, &mut retired, &mut excess_fences);
    let mut fallback = Vec::new();
    for e in &mut paging_result.pending {
        if e.waited.contains(&lookup_key) {
            continue;
        }
        if !gate_uses_queue_wait(queue_dev_key, e.device) {
            // Fail closed on device-key mismatch or GetDevice failure: wait on the CPU
            // so the GPU can never sample a non-resident texture while avoiding a
            // cross-device queue.Wait.
            fallback.push((e.fence.clone(), e.value));
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    queue_device = ?queue_dev_key,
                    pending_device = e.device,
                    "residency: device key mismatch in gate; falling back to CPU wait (said once)"
                );
            }
            continue;
        }
        // SAFETY: live queue and fence.
        match unsafe { queue.Wait(&e.fence, e.value) } {
            Ok(()) => {
                e.waited.push(lookup_key);
                ASYNC_COUNTS[3].fetch_add(1, Ordering::Relaxed);
            }
            Err(err) => {
                fallback.push((e.fence.clone(), e.value));
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    tracing::warn!(error = %err, "residency: queue.Wait failed for async texture residency (said once)");
                }
            }
        }
    }
    drop(paging_result);
    if !retired.is_empty() {
        host::retire_release(0, retired);
    }
    if !excess_fences.is_empty() {
        host::retire_release(0, excess_fences);
    }
    if !fallback.is_empty() {
        let deadline = Instant::now() + GATE_WAIT;
        for (fence, value) in fallback {
            wait_for(&fence, value, deadline)?;
        }
    }
    Ok(())
}

/// Submits a host command list batch behind any pending texture paging work.
///
/// # Safety
/// The lists must be closed, valid for `queue`, and their resources kept alive
/// until the GPU completes the batch.
pub(crate) unsafe fn execute(
    queue: &ID3D12CommandQueue,
    lists: &[Option<ID3D12CommandList>],
) -> windows::core::Result<()> {
    let _note = stall::doing(Doing::CardSubmit, lists.len() as u64);
    gate(queue)?;
    // SAFETY: caller upholds `ExecuteCommandLists` requirements.
    unsafe { queue.ExecuteCommandLists(lists) };
    Ok(())
}

#[derive(Clone)]
pub(crate) struct PublicationFence {
    fence: ID3D12Fence,
    value: u64,
}

unsafe impl Send for PublicationFence {}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Publication {
    Ready,
    Waiting,
    Lost,
}

impl PublicationFence {
    #[inline(never)]
    pub(crate) fn status(&self) -> Publication {
        match unsafe { self.fence.GetCompletedValue() } {
            u64::MAX => Publication::Lost,
            value if value >= self.value => Publication::Ready,
            _ => Publication::Waiting,
        }
    }
}

#[inline]
pub(crate) fn settle(
    resource: &ID3D12Resource,
    nonblocking: bool,
) -> Result<(), Option<PublicationFence>> {
    if PENDING.load(Ordering::Acquire) == 0 {
        return Ok(());
    }
    settle_pending(resource, nonblocking)
}

#[inline(never)]
fn settle_pending(
    resource: &ID3D12Resource,
    nonblocking: bool,
) -> Result<(), Option<PublicationFence>> {
    let mut retired = Vec::new();
    let mut excess_fences = Vec::new();
    let lookup_key = resource.as_raw() as usize;
    let waits: Vec<_> = {
        let mut paging_result = paging();
        let waits = paging_result
            .pending
            .iter()
            .filter(|this_pending| this_pending.resource.as_raw() as usize == lookup_key)
            .map(|this_pending| PublicationFence {
                fence: this_pending.fence.clone(),
                value: this_pending.value,
            })
            .collect();
        prune(&mut paging_result, &mut retired, &mut excess_fences);
        waits
    };
    if !retired.is_empty() {
        host::retire_release(0, retired);
    }
    if !excess_fences.is_empty() {
        host::retire_release(0, excess_fences);
    }
    let mut deadline = None;
    for wait in waits {
        match wait.status() {
            Publication::Ready => continue,
            Publication::Lost => return Err(None),
            Publication::Waiting => {}
        }
        if !nonblocking && !PAGING_BACKOFF.load(Ordering::Acquire) {
            ASYNC_COUNTS[2].fetch_add(1, Ordering::Relaxed);
            let _zone = velo_tracy::zone!("residency: a view waits for its texture");
            let deadline = *deadline.get_or_insert_with(|| Instant::now() + SETTLE_WAIT);
            if wait_for(&wait.fence, wait.value, deadline).is_ok() {
                continue;
            }
            if wait.status() == Publication::Lost {
                return Err(None);
            }
        }
        return Err(Some(wait));
    }
    Ok(())
}

#[inline(never)]
fn wait_for(fence: &ID3D12Fence, value: u64, deadline: Instant) -> windows::core::Result<()> {
    let _note = stall::doing(Doing::CardWait, value);
    let result = wait_until(
        value,
        deadline,
        // SAFETY: Query a live fence.
        || unsafe { fence.GetCompletedValue() },
        // SAFETY: The fence is live and the event handle stays open after a timeout.
        |event| unsafe { fence.SetEventOnCompletion(value, event) },
    );
    if let Err(error) = &result
        && error.code() == ERROR_TIMEOUT.to_hresult()
    {
        let paging_result = paging();
        let first =
            !paging_result.pending.is_empty() && !PAGING_BACKOFF.swap(true, Ordering::AcqRel);
        drop(paging_result);
        if first {
            tracing::warn!(
                value,
                "residency: paging fence timed out; pausing async paging until the queue drains"
            );
        }
    }
    result
}

#[inline(never)]
fn wait_until(
    value: u64,
    deadline: Instant,
    mut completed: impl FnMut() -> u64,
    register: impl FnOnce(HANDLE) -> windows::core::Result<()>,
) -> windows::core::Result<()> {
    let mut finished = completed();
    if finished < value && Instant::now() < deadline {
        let mut event = PAGING_EVENT
            .with(|event| event.0)
            .filter(|&event| register(event).is_ok());
        let mut spins = 32;
        while finished < value {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            if let Some(raw_handle) = event {
                let rem_millis = left.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32;
                // SAFETY: The event handle stays open through this wait.
                if unsafe { WaitForSingleObject(raw_handle, rem_millis) } == WAIT_FAILED {
                    event = None;
                }
            } else if spins > 0 {
                spins -= 1;
                hint::spin_loop();
            } else {
                thread::sleep(left.min(PAGING_FALLBACK_POLL));
            }
            finished = completed();
        }
    }
    if finished < value {
        finished = completed();
    }
    match finished {
        u64::MAX => Err(DXGI_ERROR_DEVICE_REMOVED.into()),
        finished if finished >= value => Ok(()),
        _ => Err(ERROR_TIMEOUT.to_hresult().into()),
    }
}

/// Telemetry for `crate::made`: `[paged, refused, views_waited, queue_waits]`.
pub(crate) fn async_counts() -> [u64; 4] {
    ASYNC_COUNTS
        .each_ref()
        .map(|item| item.load(Ordering::Relaxed))
}

#[cfg(test)]
pub(crate) fn counts() -> [u64; 4] {
    [
        COUNTS[0].load(Ordering::Relaxed),
        COUNTS[1].load(Ordering::Relaxed),
        COUNTS[2].load(Ordering::Relaxed),
        COUNTS[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use crate::cardmem;
    use crate::host;
    use std::cell::Cell;
    use std::cell::RefCell;

    #[test]
    fn free_fence_pool_caps_at_max_and_returns_overflow() {
        let mut pool = Vec::new();
        for index in 0..super::MAX_FREE_FENCES {
            assert_eq!(
                super::push_capped(&mut pool, index, super::MAX_FREE_FENCES),
                None
            );
        }
        assert_eq!(pool.len(), super::MAX_FREE_FENCES);
        assert_eq!(
            super::push_capped(&mut pool, 999, super::MAX_FREE_FENCES),
            Some(999)
        );
        assert_eq!(pool.len(), super::MAX_FREE_FENCES);
    }
    use std::ffi::OsStr;
    use std::os::windows::io::{AsRawHandle, BorrowedHandle};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{E_NOTIMPL, ERROR_TIMEOUT, HANDLE, WAIT_TIMEOUT};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_FLAG_NONE,
        D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESIDENCY_PRIORITY_HIGH, D3D12_RESIDENCY_PRIORITY_LOW,
        D3D12_RESIDENCY_PRIORITY_MAXIMUM, D3D12_RESIDENCY_PRIORITY_MINIMUM,
        D3D12_RESIDENCY_PRIORITY_NORMAL, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12CreateDevice,
        ID3D12Device, ID3D12Heap, ID3D12Resource,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
    use windows::Win32::System::Threading::{SetEvent, WaitForSingleObject};

    use super::{
        Mode, Priority, counts, decide, for_texture_flags, gate_uses_queue_wait, may_page_async,
        mode, set_heap, set_resource, wait_until,
    };

    #[test]
    fn a_refused_residency_retries_unless_the_ledger_is_off_or_the_card_is_large() {
        use crate::cardmem::LedgerMode;
        assert!(!super::retries_past_refusal(LedgerMode::Off, false));
        assert!(super::retries_past_refusal(LedgerMode::Warn, false));
        assert!(super::retries_past_refusal(LedgerMode::Enforce, false));
        for chosen_mode in [LedgerMode::Off, LedgerMode::Warn, LedgerMode::Enforce] {
            assert!(!super::retries_past_refusal(chosen_mode, true));
        }
    }

    fn ladder(retries: bool, answers: &[bool]) -> (Vec<&'static str>, bool, bool) {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESIDENCY_FLAG_DENY_OVERBUDGET, D3D12_RESIDENCY_FLAG_NONE,
        };
        let calls = RefCell::new(Vec::new());
        let mut answers = answers.iter().copied();
        let (requested, owed) = super::resident_or_owed(
            retries,
            |flag_bits| {
                calls.borrow_mut().push(match flag_bits {
                    D3D12_RESIDENCY_FLAG_DENY_OVERBUDGET => "deny",
                    D3D12_RESIDENCY_FLAG_NONE => "none",
                    _ => "other",
                });
                if answers.next().expect("an answer per call") {
                    Ok(())
                } else {
                    Err(())
                }
            },
            || calls.borrow_mut().push("relieve"),
        );
        (calls.into_inner(), requested.is_ok(), owed)
    }

    #[test]
    fn a_residency_refused_after_relief_is_never_paged_past_the_budget_asynchronously() {
        assert_eq!(ladder(true, &[true]), (vec!["deny"], true, false));
        assert_eq!(
            ladder(true, &[false, true]),
            (vec!["deny", "relieve", "deny"], true, false)
        );
        assert_eq!(
            ladder(true, &[false, false]),
            (vec!["deny", "relieve", "deny"], false, true)
        );
        assert_eq!(ladder(false, &[false]), (vec!["deny"], false, false));
        assert_eq!(ladder(false, &[true]), (vec!["deny"], true, false));
    }

    #[test]
    fn env_mode_defaults_to_auto_and_reads_on_off_words() {
        assert_eq!(mode(None), Mode::Auto);
        assert_eq!(mode(Some(OsStr::new(""))), Mode::Auto);
        assert_eq!(mode(Some(OsStr::new("auto"))), Mode::Auto);
        assert_eq!(mode(Some(OsStr::new(" AUTO "))), Mode::Auto);
        assert_eq!(mode(Some(OsStr::new("maybe"))), Mode::Auto);
        for enabled in [
            "1", "on", "ON", "true", "TRUE", "yes", "YES", " 1 ", "on\r\n",
        ] {
            assert_eq!(
                mode(Some(OsStr::new(enabled))),
                Mode::On,
                "{enabled:?} should force residency priorities on"
            );
        }
        for off in [
            "0", "off", "OFF", "false", "FALSE", "no", "NO", " 0 ", "off\r\n", "\tfalse ",
        ] {
            assert_eq!(
                mode(Some(OsStr::new(off))),
                Mode::Off,
                "{off:?} should disable residency priorities"
            );
        }
    }

    #[test]
    fn auto_mode_tags_from_10_gib_and_overrides_win_on_every_card() {
        let gib = |number: u64| number << 30;
        for (dedicated, auto) in [
            (gib(6), false),
            (gib(8), false),
            (gib(10) - 1, false),
            (gib(10), true),
            (gib(12), true),
            (gib(16), true),
            (gib(32), true),
        ] {
            assert_eq!(
                decide(Mode::Auto, dedicated),
                Some(auto),
                "auto at {dedicated}"
            );
            assert_eq!(
                decide(Mode::On, dedicated),
                Some(true),
                "forced on at {dedicated}"
            );
            assert_eq!(
                decide(Mode::Off, dedicated),
                Some(false),
                "forced off at {dedicated}"
            );
        }
        assert_eq!(decide(Mode::Auto, 0), None);
        assert_eq!(decide(Mode::On, 0), Some(true));
        assert_eq!(decide(Mode::Off, 0), Some(false));
    }

    fn enabled_on_card(name: &str, simulated_mb: &str, requested: Option<&str>, expected: bool) {
        cardmem::isolated_gpu_test_env(
            name,
            Some(simulated_mb),
            &[("VELO_RESIDENCY_PRIORITY", requested)],
            || {
                let host = host::host().expect("D3D12 host");
                assert_eq!(
                    host.adapter_memory(),
                    simulated_mb.parse::<u64>().unwrap() << 20
                );
                assert_eq!(super::enabled(), expected);
                assert_eq!(super::enabled(), expected);
            },
        );
    }

    #[test]
    fn auto_leaves_a_6_gib_card_to_wddm() {
        enabled_on_card(
            concat!(module_path!(), "::auto_leaves_a_6_gib_card_to_wddm"),
            "6144",
            None,
            false,
        );
    }

    #[test]
    fn auto_tags_a_32_gib_card() {
        enabled_on_card(
            concat!(module_path!(), "::auto_tags_a_32_gib_card"),
            "32768",
            Some("auto"),
            true,
        );
    }

    #[test]
    fn forced_on_tags_an_8_gib_card() {
        enabled_on_card(
            concat!(module_path!(), "::forced_on_tags_an_8_gib_card"),
            "8192",
            Some("1"),
            true,
        );
    }

    #[test]
    fn forced_off_leaves_a_12_gib_card_to_wddm() {
        enabled_on_card(
            concat!(module_path!(), "::forced_off_leaves_a_12_gib_card_to_wddm"),
            "12288",
            Some("0"),
            false,
        );
    }

    #[test]
    fn priority_ordering_stays_within_d3d12_guaranteed_range() {
        let minimum = D3D12_RESIDENCY_PRIORITY_MINIMUM.0 as u32;
        let low = Priority::Low.raw().0 as u32;
        let normal = D3D12_RESIDENCY_PRIORITY_NORMAL.0 as u32;
        let elevated = Priority::Elevated.raw().0 as u32;
        let critical = Priority::Critical.raw().0 as u32;
        let maximum = D3D12_RESIDENCY_PRIORITY_MAXIMUM.0 as u32;

        assert_eq!(low, D3D12_RESIDENCY_PRIORITY_LOW.0 as u32);
        assert_eq!(critical, D3D12_RESIDENCY_PRIORITY_HIGH.0 as u32);
        assert!(minimum < low);
        assert!(low < normal);
        assert!(normal < elevated);
        assert!(elevated < critical);
        assert!(critical < maximum);
    }

    #[test]
    fn texture_flags_classify_targets_uavs_and_read_only_textures() {
        // Plain read-only / streamed texture -> untouched WDDM NORMAL.
        assert_eq!(for_texture_flags(0), None);
        // Deny-shader-resource (0x8) without RT/DS/UAV -> untouched NORMAL.
        assert_eq!(for_texture_flags(0x8), None);
        // Render target, depth-stencil, or combined with UAV -> Critical.
        assert_eq!(for_texture_flags(0x1), Some(Priority::Critical));
        assert_eq!(for_texture_flags(0x2), Some(Priority::Critical));
        assert_eq!(for_texture_flags(0x1 | 0x4), Some(Priority::Critical));
        assert_eq!(for_texture_flags(0x2 | 0x4), Some(Priority::Critical));
        // Compute UAV-only texture -> Elevated.
        assert_eq!(for_texture_flags(0x4), Some(Priority::Elevated));
    }

    #[test]
    fn gate_fails_closed_on_device_key_mismatch_or_missing_device() {
        assert!(gate_uses_queue_wait(Some(0x1000), 0x1000));
        assert!(!gate_uses_queue_wait(Some(0x2000), 0x1000));
        assert!(!gate_uses_queue_wait(None, 0x1000));
    }

    #[test]
    fn paging_admission_preserves_async_when_there_is_room() {
        assert!(may_page_async(Some(256 << 20), false));
        assert!(may_page_async(None, false));
        assert!(!may_page_async(Some(0), false));
        assert!(!may_page_async(Some(256 << 20), true));
        assert!(!may_page_async(None, true));
    }

    #[test]
    fn completed_paging_fence_skips_event_registration() {
        let deadline = Instant::now() + Duration::from_secs(2);
        wait_until(
            7,
            deadline,
            || 7,
            |_| panic!("completed fence must not register"),
        )
        .unwrap();
    }

    #[test]
    fn cpu_residency_wait_wakes_when_another_thread_signals_completion() {
        let completed = AtomicU64::new(0);
        let mut queries = 0;
        let deadline = Instant::now() + Duration::from_secs(2);
        std::thread::scope(|scope| {
            wait_until(
                7,
                deadline,
                || {
                    queries += 1;
                    completed.load(Ordering::Acquire)
                },
                |event| {
                    // SAFETY: The event handle stays open through the scoped thread.
                    let event = unsafe { BorrowedHandle::borrow_raw(event.0) };
                    let completed = &completed;
                    scope.spawn(move || {
                        std::thread::sleep(Duration::from_millis(10));
                        completed.store(7, Ordering::Release);
                        // SAFETY: The event handle is still open.
                        unsafe { SetEvent(HANDLE(event.as_raw_handle())) }.unwrap();
                    });
                    Ok(())
                },
            )
            .unwrap();
        });
        assert_eq!(queries, 2);
        assert!(Instant::now() < deadline);
    }

    #[test]
    fn cpu_residency_wait_wakes_on_completion_after_a_stale_signal() {
        let event = Cell::new(None::<HANDLE>);
        let mut reports = [0, 0, 7].into_iter();
        let began = Instant::now();
        let deadline = began + Duration::from_secs(2);
        wait_until(
            7,
            deadline,
            || {
                let finished = reports.next().unwrap();
                if finished == 0
                    && let Some(raw_handle) = event.get()
                {
                    // SAFETY: The event handle is still open.
                    unsafe { SetEvent(raw_handle) }.unwrap();
                }
                finished
            },
            |raw_handle| {
                event.set(Some(raw_handle));
                // SAFETY: The event handle is still open.
                unsafe { SetEvent(raw_handle) }
            },
        )
        .unwrap();
        assert!(Instant::now() < deadline);
        assert!(reports.next().is_none());
        // SAFETY: The event handle is still open.
        assert_eq!(
            unsafe { WaitForSingleObject(event.get().unwrap(), 0) },
            WAIT_TIMEOUT
        );
    }

    #[test]
    fn cpu_residency_wait_rejects_device_removal() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let error = wait_until(
            1,
            deadline,
            || u64::MAX,
            |_| panic!("removed device must not register"),
        )
        .unwrap_err();
        assert_eq!(error.code(), DXGI_ERROR_DEVICE_REMOVED);
    }

    #[test]
    fn cpu_residency_wait_rechecks_completion_at_the_deadline() {
        let mut reports = [0, 1].into_iter();
        wait_until(
            1,
            Instant::now(),
            || reports.next().unwrap(),
            |_| panic!("expired deadline must not register"),
        )
        .unwrap();
        assert!(reports.next().is_none());
    }

    #[test]
    fn stalled_paging_obeys_the_cpu_deadline() {
        for registration in [Ok(()), Err(E_NOTIMPL.into())] {
            let began = Instant::now();
            let limit = Duration::from_millis(5);
            let error = wait_until(1, began + limit, || 0, |_| registration).unwrap_err();
            assert_eq!(error.code(), ERROR_TIMEOUT.to_hresult());
            assert!(began.elapsed() >= limit);
            assert!(began.elapsed() < Duration::from_secs(2));
        }
    }

    #[test]
    #[ignore = "requires a D3D12 device"]
    fn set_residency_priority_succeeds_for_all_tiers_on_hardware() {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("D3D12CreateDevice failed");
        let device = device.expect("D3D12 device missing");

        let earlier = counts();

        // 1. Committed DEFAULT UAV buffer -> Elevated.
        let default_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let uav_descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 65536,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut uav_buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain committed buffer creation.
        unsafe {
            device.CreateCommittedResource(
                &default_heap,
                D3D12_HEAP_FLAG_NONE,
                &uav_descriptor,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut uav_buffer,
            )
        }
        .expect("CreateCommittedResource (default) failed");
        set_resource(&device, uav_buffer.as_ref().unwrap(), Priority::Elevated);

        // 2. Committed UPLOAD buffer -> Low.
        let upload_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let upload_descriptor = D3D12_RESOURCE_DESC {
            Flags: Default::default(),
            ..uav_descriptor
        };
        let mut upload_buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain committed upload buffer creation.
        unsafe {
            device.CreateCommittedResource(
                &upload_heap,
                D3D12_HEAP_FLAG_NONE,
                &upload_descriptor,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut upload_buffer,
            )
        }
        .expect("CreateCommittedResource (upload) failed");
        set_resource(&device, upload_buffer.as_ref().unwrap(), Priority::Low);

        // 3. Card ID3D12Heap -> Critical.
        let heap_descriptor = D3D12_HEAP_DESC {
            SizeInBytes: 65536,
            Properties: default_heap,
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut card_heap: Option<ID3D12Heap> = None;
        // SAFETY: plain heap creation.
        unsafe { device.CreateHeap(&heap_descriptor, &mut card_heap) }.expect("CreateHeap failed");
        set_heap(&device, card_heap.as_ref().unwrap(), Priority::Critical);

        let later = counts();
        assert_eq!(
            later[0] - earlier[0],
            1,
            "Critical heap priority should succeed"
        );
        assert_eq!(
            later[1] - earlier[1],
            1,
            "Elevated resource priority should succeed"
        );
        assert_eq!(
            later[2] - earlier[2],
            1,
            "Low resource priority should succeed"
        );
        assert_eq!(
            later[3] - earlier[3],
            0,
            "no SetResidencyPriority errors expected"
        );
    }
}
