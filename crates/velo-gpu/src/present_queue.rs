//! Dedicated `DIRECT` queue for native swap chains. Defaults on for native
//! frame generation and Frame Warp only (leaving low-VRAM non-FG swap chains
//! on the primary graphics queue so capture hooks like NVIDIA ShadowPlay work
//! without a black screen and without an extra full-screen staging copy).
//! `VELO_PRESENT_QUEUE=0` disables it and `1` or `fallback` enables it.
//! Ported from AMER v5.2.5 (`43caa0d`) and extended for UAV-capable
//! Reflex 2 Frame Warp swap chains (`framewarp.rs`).
//!
//! A present runs on the queue its swap chain was made on, behind every list
//! submitted to that queue before it. On the title's `GRAPHICS` queue, native
//! `dlssfg` / `mvfg` / `fsr` and `framewarp` presents otherwise queue behind
//! 5,500+ draws of the next title frame (AMER #173). On a dedicated high-priority
//! `DIRECT` `PresentQueue`, each frame-gen + Frame Warp UAV compute + `Present()`
//! waits ONLY on the FG evaluation fence, never behind subsequent title draws.
//! For plain (non-FG) presents, `GRAPHICS` renders into a `staging` texture and
//! `PresentQueue` copies `staging -> backbuffer` before `Present()`.
//!
//! Ownership is bound to the swap chain instance (`Option<Arc<PresentQueue>>` on
//! `host::Presenter` and `dlssfg::Presenting`) rather than a process-global
//! singleton, so recreating a swap chain on a proxy backend never leaks a stale
//! dedicated queue.

use crate::host;
use crate::hostmem;
use crate::hostmem::Pool;
use crate::reflex;
use crate::reflex::AsyncKind;
use crate::slfg;
use std::env;
use std::ffi::c_void;
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

/// Explicit GPU queue drain outcome.
///
/// `GetCompletedValue() == u64::MAX` is D3D12's device-removal sentinel and is
/// NEVER treated as successful completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrainOutcome {
    Drained,
    TimedOut,
    DeviceRemoved,
}

impl DrainOutcome {
    pub(crate) fn combine(self, another: Self) -> Self {
        match (self, another) {
            (Self::DeviceRemoved, _) | (_, Self::DeviceRemoved) => Self::DeviceRemoved,
            (Self::TimedOut, _) | (_, Self::TimedOut) => Self::TimedOut,
            (Self::Drained, Self::Drained) => Self::Drained,
        }
    }
}

pub(crate) fn classify_drain(signalled: bool, completed: u64, target: u64) -> DrainOutcome {
    if completed == u64::MAX {
        return DrainOutcome::DeviceRemoved;
    }
    if !signalled {
        return DrainOutcome::TimedOut;
    }
    if completed >= target {
        DrainOutcome::Drained
    } else {
        DrainOutcome::TimedOut
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tried {
    Sent(u64),
    Unsent,
}

fn free_or_new<T>(
    lists: &mut Vec<T>,
    finished: u64,
    mut dispatched: impl FnMut(&mut T) -> &mut u64,
    updated: impl FnOnce() -> Option<T>,
) -> Option<usize> {
    if let Some(i) = lists
        .iter_mut()
        .position(|list| *dispatched(list) <= finished)
    {
        return Some(i);
    }
    let created = updated()?;
    lists.push(created);
    Some(lists.len() - 1)
}

fn settle<T>(
    lists: &mut Vec<T>,
    index: usize,
    tried: Tried,
    mut dispatched: impl FnMut(&mut T) -> &mut u64,
) {
    match tried {
        Tried::Sent(sent) => *dispatched(&mut lists[index]) = sent,
        Tried::Unsent => {
            lists.swap_remove(index);
        }
    }
}

pub(crate) struct PresentQueue {
    queue: ID3D12CommandQueue,
    /// Signalled on the graphics queue, waited for on this one.
    behind: ID3D12Fence,
    behind_sent: Signals,
    /// Signalled on this queue behind each present.
    after: ID3D12Fence,
    after_sent: Presents,
    /// Signalled on this queue for [`PresentQueue::idle`].
    idle: ID3D12Fence,
    idle_sent: AtomicU64,
    /// Auto-reset event for [`PresentQueue::idle`], as `usize`.
    event: usize,
    /// Set if `ExecuteCommandLists` ran and the post-present `Signal(&after)`
    /// failed; blocks further staging overwrites until a proven `idle()` drain.
    quarantined: AtomicBool,
    /// The title's plain present on this queue ([`PresentQueue::staging`]).
    plain: Mutex<Plain>,
}

impl Drop for PresentQueue {
    fn drop(&mut self) {
        if self.event != 0 {
            // SAFETY: event handle owned exclusively by this `PresentQueue`.
            let _ = unsafe { CloseHandle(HANDLE(self.event as *mut c_void)) };
        }
    }
}

/// On Windows a list that writes a swap chain's buffer may run only on the
/// swap chain's own queue: one on the graphics queue has the device removed
/// at the present (`DXGI_ERROR_ACCESS_DENIED`). So the title's plain present
/// draws into `staging` on the graphics queue, and a list here copies that
/// into the buffer ([`Present::copy_to_back`]).
#[derive(Default)]
struct Plain {
    /// The picture of the next plain present, matching the swap chain's buffers
    /// `(width, height, format)`.
    staging: Option<(ID3D12Resource, (u64, u32, i32))>,
    /// Stagings of an earlier size, until a proven [`PresentQueue::idle`].
    old: Vec<ID3D12Resource>,
    /// Copy lists on this queue, each with the value of `after` behind its present.
    lists: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u64)>,
    /// Submitted lists whose post-present `Signal(&after)` failed; held alive
    /// and never reused until a proven [`PresentQueue::idle`] drain.
    quarantined_lists: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)>,
    /// Staging surfaces associated with a failed post-present `Signal(&after)`;
    /// held alive and never overwritten until a proven [`PresentQueue::idle`] drain.
    quarantined_staging: Vec<ID3D12Resource>,
}

/// Values of a fence signalled on one queue and waited for on the other.
/// A value counts only once its signal was actually sent.
#[derive(Default)]
struct Signals(Mutex<u64>);

impl Signals {
    fn signal(
        &self,
        signal: impl FnOnce(u64) -> windows::core::Result<()>,
    ) -> windows::core::Result<u64> {
        let mut dispatched = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let value = *dispatched + 1;
        signal(value)?;
        *dispatched = value;
        Ok(value)
    }

    fn sent(&self) -> u64 {
        *self.0.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// Serializes presents on `PresentQueue` so the `after` fence value recorded on
/// each copy list strictly matches the value signalled behind its `Present()`.
#[derive(Default)]
struct Presents {
    sent: Signals,
    turn: Mutex<()>,
}

struct PresentTurn<'a> {
    presents: &'a Presents,
    _held: MutexGuard<'a, ()>,
}

impl Presents {
    fn turn(&self) -> PresentTurn<'_> {
        PresentTurn {
            presents: self,
            _held: self.turn.lock().unwrap_or_else(|error| error.into_inner()),
        }
    }

    fn sent(&self) -> u64 {
        self.sent.sent()
    }
}

impl PresentTurn<'_> {
    fn value(&self) -> u64 {
        self.presents.sent.sent() + 1
    }

    fn signal(
        self,
        signal: impl FnOnce(u64) -> windows::core::Result<()>,
    ) -> windows::core::Result<u64> {
        self.presents.sent.signal(signal)
    }
}

// SAFETY: D3D12 queues and fences are free-threaded; the event is a Win32 handle.
unsafe impl Send for PresentQueue {}
// SAFETY: as above.
unsafe impl Sync for PresentQueue {}

/// Whether a native swap chain goes on a dedicated `PresentQueue`:
/// - Unset / empty: enabled for native FG or Frame Warp only
/// - `0` / `off` / `false`: OFF
/// - Any other value (`1`, `on`, `fallback`): ON
fn wanted(value: Option<&str>, _dedicated: u64, frame_generation: bool, frame_warp: bool) -> bool {
    match value.map(str::trim) {
        None | Some("") => frame_generation || frame_warp,
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("no") =>
        {
            false
        }
        Some(_) => true,
    }
}

/// `VELO_PRESENT_QUEUE=fallback`: swap chain on `PresentQueue`, frame generation
/// renders strictly into `staging` on `GRAPHICS` (NEVER directly into a
/// `PresentQueue` back buffer) and copies `staging -> backbuffer` on `PresentQueue`.
pub(crate) fn fallback_forced() -> bool {
    static FORCED: OnceLock<bool> = OnceLock::new();
    *FORCED.get_or_init(|| {
        env::var("VELO_PRESENT_QUEUE")
            .is_ok_and(|value| value.trim().eq_ignore_ascii_case("fallback"))
    })
}

fn render_present_fallback(render_present: Option<i32>) -> Option<crate::nvapi::OutOfBandQueue> {
    use crate::nvapi::OutOfBandQueue;
    match render_present {
        None | Some(0) => None,
        Some(_) => Some(OutOfBandQueue::Present),
    }
}

static OUT_OF_BAND_STATUS: OnceLock<(Option<i32>, Option<i32>)> = OnceLock::new();

pub(crate) fn out_of_band_status() -> Option<(Option<i32>, Option<i32>)> {
    OUT_OF_BAND_STATUS.get().copied()
}

pub(crate) fn out_of_band_accepted() -> bool {
    tag_accepted(out_of_band_status())
}

fn tag_accepted(status: Option<(Option<i32>, Option<i32>)>) -> bool {
    status
        .is_some_and(|(render_present, fallback)| render_present == Some(0) || fallback == Some(0))
}

fn out_of_band_asked(value: Option<&str>) -> bool {
    value.is_some_and(|this_value| this_value.trim() == "1")
}

fn out_of_band_wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| {
        let desired = out_of_band_asked(env::var("VELO_PRESENT_QUEUE_OOB").ok().as_deref());
        if !desired {
            tracing::info!("presents: PresentQueue stays in-band for Reflex; VELO_PRESENT_QUEUE_OOB=1 tags it out-of-band");
        }
        desired
    })
}

fn tag_out_of_band(queue: &ID3D12CommandQueue) {
    use crate::nvapi::{OutOfBandQueue, notify_out_of_band_queue};
    let render_present = notify_out_of_band_queue(queue, OutOfBandQueue::RenderPresent);
    let fallback = render_present_fallback(render_present)
        .and_then(|fallback| notify_out_of_band_queue(queue, fallback));
    if OUT_OF_BAND_STATUS.set((render_present, fallback)).is_ok() {
        tracing::info!(
            render_present = ?render_present,
            present_fallback = ?fallback,
            "presents: PresentQueue registered with NvAPI_D3D12_NotifyOutOfBandCommandQueue (RenderPresent=3; Present=1 only if 3 was refused)"
        );
    }
}

fn create_queue_objects(device: &ID3D12Device) -> windows::core::Result<PresentQueue> {
    // SAFETY: plain D3D12 object and Win32 event creation.
    unsafe {
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
            ..Default::default()
        })?;
        if out_of_band_wanted() && !slfg::reflex_ready() {
            tag_out_of_band(&queue);
        }
        let behind: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let later: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let idle: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        Ok(PresentQueue {
            queue,
            behind,
            behind_sent: Signals::default(),
            after: later,
            after_sent: Presents::default(),
            idle,
            idle_sent: AtomicU64::new(0),
            event: event.0 as usize,
            quarantined: AtomicBool::new(false),
            plain: Mutex::new(Plain::default()),
        })
    }
}

/// Creates a dedicated queue for an enabled native swap chain. A caller can
/// use its graphics queue when the dedicated queue is disabled or unavailable.
pub(crate) fn create(
    device: &ID3D12Device,
    dedicated: u64,
    frame_generation: bool,
    frame_warp: bool,
) -> Option<Arc<PresentQueue>> {
    static LOGGED: OnceLock<()> = OnceLock::new();
    let value = env::var("VELO_PRESENT_QUEUE").ok();
    if !wanted(value.as_deref(), dedicated, frame_generation, frame_warp) {
        LOGGED.get_or_init(|| {
            tracing::info!(
                dedicated_mib = dedicated >> 20,
                frame_generation,
                frame_warp,
                requested = value.as_deref().unwrap_or("auto"),
                "presents: on the graphics queue"
            );
        });
        return None;
    }
    match create_queue_objects(device) {
        Ok(created) => {
            LOGGED.get_or_init(|| {
                tracing::info!(
                    "presents: dedicated high-priority PresentQueue active (VELO_PRESENT_QUEUE)"
                );
            });
            Some(Arc::new(created))
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "presents: dedicated PresentQueue unavailable; falling back to graphics-owned swap chain"
            );
            None
        }
    }
}

impl PresentQueue {
    pub(crate) fn queue(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    pub(crate) fn is_quarantined(&self) -> bool {
        self.quarantined.load(Acquire)
    }

    fn behind(&self, graphics: &ID3D12CommandQueue) -> bool {
        let waited = self
            .behind_sent
            // SAFETY: live queue and fence.
            .signal(|value| unsafe { graphics.Signal(&self.behind, value) })
            // SAFETY: our queue and fence; signal was sent above.
            .and_then(|value| unsafe { self.queue.Wait(&self.behind, value) });
        if let Err(e) = &waited {
            crate::pacing::unpaced!(warn, error = %e, "presents: PresentQueue wait behind graphics queue failed");
        }
        waited.is_ok()
    }

    pub(crate) fn present(&self) -> Present<'_> {
        Present {
            queue: self,
            turn: self.after_sent.turn(),
        }
    }

    /// Orders `graphics` after the last completed staging read on `PresentQueue`.
    /// Returns `false` if quarantined (unproven prior copy) or if `Wait` fails;
    /// callers MUST NOT overwrite `staging` when this returns `false`.
    pub(crate) fn before_copy(&self, graphics: &ID3D12CommandQueue) -> bool {
        if self.is_quarantined() {
            return false;
        }
        // SAFETY: our fence.
        if unsafe { self.after.GetCompletedValue() } == u64::MAX {
            return false;
        }
        let value = self.after_sent.sent();
        if value != 0 {
            // SAFETY: live queue and our fence; signal was sent.
            if let Err(e) = unsafe { graphics.Wait(&self.after, value) } {
                crate::pacing::unpaced!(warn, error = %e, "presents: graphics queue wait for prior present failed");
                return false;
            }
        }
        true
    }

    pub(crate) fn staging(
        &self,
        device: &ID3D12Device,
        buffer: &ID3D12Resource,
    ) -> Option<ID3D12Resource> {
        if self.is_quarantined() {
            return None;
        }
        // SAFETY: live swap chain back buffer.
        let descriptor = unsafe { buffer.GetDesc() };
        let lookup_key = (descriptor.Width, descriptor.Height, descriptor.Format.0);
        let mut plain = self
            .plain
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        if let Some((staging, made_for)) = &plain.staging
            && *made_for == lookup_key
        {
            return Some(staging.clone());
        }
        let descriptor = D3D12_RESOURCE_DESC {
            Alignment: 0,
            Flags: descriptor.Flags | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..descriptor
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain texture creation on DEFAULT heap.
        let created = unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                D3D12_RESOURCE_STATE_PRESENT,
                None,
                &mut made,
            )
        };
        match (created, made) {
            (Ok(()), Some(made)) => {
                hostmem::committed(Pool::Textures, &heap, &made);
                if let Some((earlier, _)) = plain.staging.replace((made.clone(), lookup_key)) {
                    plain.old.push(earlier);
                }
                Some(made)
            }
            (created, _) => {
                crate::pacing::unpaced!(
                    warn,
                    error = ?created.err(),
                    "presents: could not create plain-present staging texture"
                );
                None
            }
        }
    }

    /// Drains all prior submissions on `PresentQueue` and returns an explicit
    /// [`DrainOutcome`]. Retains `old` and quarantined resources on timeout.
    pub(crate) fn idle(&self) -> DrainOutcome {
        // SAFETY: our fence; check for device removal before signalling.
        if unsafe { self.idle.GetCompletedValue() } == u64::MAX {
            return DrainOutcome::DeviceRemoved;
        }
        let value = self.idle_sent.fetch_add(1, Relaxed) + 1;
        let event = HANDLE(self.event as *mut c_void);
        // SAFETY: our queue, fence, and auto-reset event with a bounded wait.
        let (signalled, completed) = unsafe {
            let signalled = self.queue.Signal(&self.idle, value).is_ok();
            if signalled {
                let current = self.idle.GetCompletedValue();
                if current != u64::MAX
                    && current < value
                    && self.idle.SetEventOnCompletion(value, event).is_ok()
                {
                    WaitForSingleObject(event, 2000);
                }
            }
            (signalled, self.idle.GetCompletedValue())
        };
        let outcome = classify_drain(signalled, completed, value);
        match outcome {
            DrainOutcome::Drained => {
                let mut plain = self.plain.lock().unwrap_or_else(|error| error.into_inner());
                plain.old.clear();
                plain.quarantined_lists.clear();
                plain.quarantined_staging.clear();
                self.quarantined.store(false, Release);
            }
            DrainOutcome::TimedOut => {
                crate::pacing::unpaced!(
                    warn,
                    signalled,
                    completed,
                    value,
                    "presents: PresentQueue idle timed out; retaining prior staging and quarantined resources"
                );
            }
            DrainOutcome::DeviceRemoved => {
                crate::pacing::unpaced!(
                    warn,
                    signalled,
                    value,
                    "presents: PresentQueue observed D3D12 device removal (GetCompletedValue == u64::MAX)"
                );
            }
        }
        outcome
    }

    fn quarantine_untracked_present(&self, attempted_value: u64) {
        self.quarantined.store(true, Release);
        let mut plain = self.plain.lock().unwrap_or_else(|error| error.into_inner());
        let mut i = 0;
        while i < plain.lists.len() {
            if plain.lists[i].2 >= attempted_value {
                let (allocation, list, _) = plain.lists.swap_remove(i);
                plain.quarantined_lists.push((allocation, list));
            } else {
                i += 1;
            }
        }
        if let Some((staging, _)) = plain.staging.take() {
            plain.quarantined_staging.push(staging);
        }
    }
}

pub(crate) struct Present<'a> {
    queue: &'a PresentQueue,
    turn: PresentTurn<'a>,
}

impl Present<'_> {
    pub(crate) fn copy_to_back(
        &self,
        device: &ID3D12Device,
        graphics: &ID3D12CommandQueue,
        buffer: &ID3D12Resource,
        staging: &ID3D12Resource,
    ) -> bool {
        self.copy_to_back_for(
            reflex::active_present_frame(),
            device,
            graphics,
            buffer,
            staging,
        )
    }

    #[inline(never)]
    pub(crate) fn copy_to_back_for(
        &self,
        frame_id: u64,
        device: &ID3D12Device,
        graphics: &ID3D12CommandQueue,
        buffer: &ID3D12Resource,
        staging: &ID3D12Resource,
    ) -> bool {
        if self.queue.is_quarantined() {
            return false;
        }
        // SAFETY: our fence.
        let finished = unsafe { self.queue.after.GetCompletedValue() };
        if finished == u64::MAX {
            return false;
        }
        if !self.queue.behind(graphics) {
            return false;
        }
        let value = self.turn.value();
        let mut plain = self
            .queue
            .plain
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        let updated = || {
            // SAFETY: plain allocator/list creation.
            let created = unsafe {
                (|| -> windows::core::Result<(
                    ID3D12CommandAllocator,
                    ID3D12GraphicsCommandList,
                    u64,
                )> {
                    let allocator: ID3D12CommandAllocator =
                        device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                    let list: ID3D12GraphicsCommandList = device.CreateCommandList(
                        0,
                        D3D12_COMMAND_LIST_TYPE_DIRECT,
                        &allocator,
                        None,
                    )?;
                    list.Close()?;
                    Ok((allocator, list, 0))
                })()
            };
            created.inspect_err(|e| crate::pacing::unpaced!(warn, error = %e, "presents: copy list creation failed"))
                .ok()
        };
        let Some(index) = free_or_new(&mut plain.lists, finished, |l| &mut l.2, updated) else {
            return false;
        };
        let (allocator, list, _) = &mut plain.lists[index];
        // SAFETY: list is idle; staging and buffer rest in PRESENT state.
        // Cast `list` to `ID3D12CommandList` BEFORE `ExecuteCommandLists` so any
        // error returned here is guaranteed to happen before submission.
        let prepared: windows::core::Result<ID3D12CommandList> = unsafe {
            (|| {
                allocator.Reset()?;
                list.Reset(&*allocator, None)?;
                list.ResourceBarrier(&[
                    host::transition(
                        staging,
                        D3D12_RESOURCE_STATE_PRESENT,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    ),
                    host::transition(
                        buffer,
                        D3D12_RESOURCE_STATE_PRESENT,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    ),
                ]);
                list.CopyResource(buffer, staging);
                list.ResourceBarrier(&[
                    host::transition(
                        staging,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_PRESENT,
                    ),
                    host::transition(
                        buffer,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_PRESENT,
                    ),
                ]);
                list.Close()?;
                list.cast()
            })()
        };
        let tried = match prepared {
            Ok(command) => {
                if frame_id != 0 {
                    reflex::async_frame_marker(
                        &self.queue.queue,
                        frame_id,
                        AsyncKind::OutOfBandRenderSubmitStart,
                    );
                }
                // SAFETY: closed, validated command list submitted on the owning queue.
                unsafe { self.queue.queue.ExecuteCommandLists(&[Some(command)]) };
                if frame_id != 0 {
                    reflex::async_frame_marker(
                        &self.queue.queue,
                        frame_id,
                        AsyncKind::OutOfBandRenderSubmitEnd,
                    );
                }
                Tried::Sent(value)
            }
            Err(e) => {
                crate::pacing::unpaced!(warn, error = %e, "presents: staging->backbuffer copy failed before execute");
                Tried::Unsent
            }
        };
        settle(&mut plain.lists, index, tried, |l| &mut l.2);
        tried == Tried::Sent(value)
    }

    pub(crate) fn present_swap_chain<R>(&self, call: impl FnOnce() -> R) -> R {
        self.present_swap_chain_for(reflex::active_present_frame(), call)
    }

    pub(crate) fn present_swap_chain_for<R>(&self, frame_id: u64, call: impl FnOnce() -> R) -> R {
        if frame_id != 0 {
            reflex::async_frame_marker(
                &self.queue.queue,
                frame_id,
                AsyncKind::OutOfBandPresentStart,
            );
        }
        let output = call();
        if frame_id != 0 {
            reflex::async_frame_marker(&self.queue.queue, frame_id, AsyncKind::OutOfBandPresentEnd);
        }
        output
    }

    pub(crate) fn presented(self) {
        let Present { queue, turn } = self;
        let attempted = turn.value();
        // SAFETY: our queue and fence.
        if let Err(e) = turn.signal(|value| unsafe { queue.queue.Signal(&queue.after, value) }) {
            crate::pacing::unpaced!(
                warn,
                error = %e,
                attempted,
                "presents: post-present fence signal failed; quarantining staging and copy list until proven drain"
            );
            queue.quarantine_untracked_present(attempted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_present_queue_is_tagged_render_present_and_falls_back_to_present_on_older_drivers() {
        use crate::nvapi::OutOfBandQueue;
        assert_eq!(OutOfBandQueue::RenderPresent as u32, 3);
        assert_eq!(OutOfBandQueue::ExplicitCopy as u32, 4);
        assert_eq!(render_present_fallback(Some(0)), None);
        assert_eq!(render_present_fallback(None), None);
        assert_eq!(
            render_present_fallback(Some(-5)),
            Some(OutOfBandQueue::Present)
        );
    }

    #[test]
    fn the_present_queue_stays_in_band_unless_out_of_band_is_asked_for_explicitly() {
        for (value, requested) in [
            (None, false),
            (Some(""), false),
            (Some("0"), false),
            (Some("true"), false),
            (Some("1"), true),
            (Some(" 1 "), true),
        ] {
            assert_eq!(out_of_band_asked(value), requested, "{value:?}");
        }
    }

    #[test]
    fn async_markers_need_an_out_of_band_tag_the_driver_accepted() {
        assert!(!tag_accepted(None));
        assert!(!tag_accepted(Some((None, None))));
        assert!(!tag_accepted(Some((Some(-5), Some(-5)))));
        assert!(tag_accepted(Some((Some(0), None))));
        assert!(tag_accepted(Some((Some(-5), Some(0)))));
    }

    #[test]
    fn a_value_whose_signal_failed_is_never_waited_for() {
        use windows::Win32::Foundation::E_FAIL;
        let signals = Signals::default();
        assert_eq!(signals.signal(|_| Ok(())).ok(), Some(1));
        assert!(signals.signal(|_| Err(E_FAIL.into())).is_err());
        assert_eq!(signals.sent(), 1);
        assert_eq!(signals.signal(|_| Ok(())).ok(), Some(2));
    }

    #[test]
    fn presents_on_two_threads_signal_the_values_their_lists_were_given() {
        let presents = Presents::default();
        let given = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    for _ in 0..200 {
                        let turn = presents.turn();
                        let value = turn.value();
                        std::thread::sleep(std::time::Duration::from_micros(50));
                        let dispatched = turn.signal(|_| Ok(())).expect("sent");
                        given.lock().unwrap().push((value, dispatched));
                    }
                });
            }
        });
        let given = given.into_inner().unwrap();
        let wrong: Vec<_> = given
            .iter()
            .filter(|(value, dispatched)| value != dispatched)
            .collect();
        assert!(
            wrong.is_empty(),
            "{} of {} presents signalled another value than their list's, (list, signal): {:?}",
            wrong.len(),
            given.len(),
            &wrong[..wrong.len().min(4)]
        );
        let mut values: Vec<u64> = given.iter().map(|this_given| this_given.0).collect();
        values.sort_unstable();
        values.dedup();
        assert_eq!(values.len(), given.len(), "two lists were given one value");
        assert_eq!(presents.sent(), 400);
    }

    #[test]
    fn the_present_queue_defaults_to_native_fg_or_frame_warp_only() {
        for dedicated in [0, 6 << 30, (10 << 30) - 1, 10 << 30, 32 << 30] {
            for (fg, warp) in [(false, false), (true, false), (false, true), (true, true)] {
                assert_eq!(wanted(None, dedicated, fg, warp), fg || warp);
                assert_eq!(wanted(Some(" "), dedicated, fg, warp), fg || warp);
                for value in ["0", " 0 ", "off", "false", "no"] {
                    assert!(!wanted(Some(value), dedicated, fg, warp), "{value}");
                }
                for value in ["1", "on", "fallback"] {
                    assert!(wanted(Some(value), dedicated, fg, warp), "{value}");
                }
            }
        }
    }

    #[test]
    fn drain_classification_treats_u64_max_as_device_removed_never_drained() {
        assert_eq!(classify_drain(true, 6, 7), DrainOutcome::TimedOut);
        assert_eq!(classify_drain(true, 0, 1), DrainOutcome::TimedOut);
        assert_eq!(classify_drain(true, 7, 7), DrainOutcome::Drained);
        assert_eq!(classify_drain(true, 9, 7), DrainOutcome::Drained);
        assert_eq!(
            classify_drain(true, u64::MAX, 7),
            DrainOutcome::DeviceRemoved
        );
        assert_eq!(classify_drain(false, 7, 7), DrainOutcome::TimedOut);
        assert_eq!(
            classify_drain(false, u64::MAX, 7),
            DrainOutcome::DeviceRemoved
        );
        assert_eq!(
            DrainOutcome::Drained.combine(DrainOutcome::TimedOut),
            DrainOutcome::TimedOut
        );
        assert_eq!(
            DrainOutcome::TimedOut.combine(DrainOutcome::DeviceRemoved),
            DrainOutcome::DeviceRemoved
        );
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter with typed UAV stores"]
    fn d3d12_present_queue_direct_queue_fence_and_copy_on_hardware() {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
        };
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4,
        };

        // SAFETY: Create and retain all queues, descriptors, lists and resources
        // through the fenced submissions. The target is an ordinary offscreen
        // texture, so it can be read back from GRAPHICS after PresentQueue writes it.
        unsafe {
            let mut created: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut created).expect("D3D12 device");
            let device = created.expect("device");
            let factory: IDXGIFactory4 = CreateDXGIFactory1().expect("DXGI factory");
            let adapter: IDXGIAdapter1 = factory
                .EnumAdapterByLuid(device.GetAdapterLuid())
                .expect("device adapter");
            assert_eq!(
                adapter.GetDesc1().expect("adapter description").Flags
                    & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32,
                0
            );
            let format = DXGI_FORMAT_R8G8B8A8_UNORM;
            assert!(crate::framewarp::typed_store(&device, format));

            let queue_objects = create_queue_objects(&device).expect("PresentQueue");
            assert_eq!(
                queue_objects.queue().GetDesc().Type,
                D3D12_COMMAND_LIST_TYPE_DIRECT
            );
            let graphics: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("graphics queue");
            let gate: ID3D12Fence = device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .expect("graphics gate");
            let finish: ID3D12Fence = device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .expect("readback fence");
            const SIDE: u32 = 64;
            let descriptor = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(SIDE),
                Height: SIDE,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut target: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &descriptor,
                    D3D12_RESOURCE_STATE_PRESENT,
                    None,
                    &mut target,
                )
                .expect("UAV target");
            let target = target.expect("target texture");
            let staging = queue_objects
                .staging(&device, &target)
                .expect("PresentQueue staging texture");
            let rtv: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .expect("RTV heap");
            let rtv_at = rtv.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&staging, None, rtv_at);

            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total = 0;
            device.GetCopyableFootprints(
                &descriptor,
                0,
                1,
                0,
                Some(&mut footprint),
                None,
                None,
                Some(&mut total),
            );
            let mut readback: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_READBACK,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: total,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .expect("readback buffer");
            let readback = readback.expect("readback");
            let new_list = || {
                let allocation: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .expect("allocator");
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
                    .expect("graphics list");
                (allocation, list)
            };
            let (_paint_alloc, paint) = new_list();
            paint.ResourceBarrier(&[crate::host::transition(
                &staging,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            paint.ClearRenderTargetView(rtv_at, &[1.0, 0.0, 1.0, 1.0], None);
            paint.ResourceBarrier(&[crate::host::transition(
                &staging,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_PRESENT,
            )]);
            paint.Close().expect("close paint list");
            let (_read_alloc, read) = new_list();
            let origin = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&target),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let destination = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: footprint,
                },
            };
            read.ResourceBarrier(&[crate::host::transition(
                &target,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            read.CopyTextureRegion(&destination, 0, 0, 0, &origin, None);
            read.ResourceBarrier(&[crate::host::transition(
                &target,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_PRESENT,
            )]);
            read.Close().expect("close readback list");

            graphics
                .Wait(&gate, 1)
                .expect("hold graphics before painting");
            graphics.ExecuteCommandLists(&[Some(paint.cast().expect("paint command list"))]);
            let turn = queue_objects.present();
            let copied = turn.copy_to_back(&device, &graphics, &target, &staging);
            turn.presented();
            let graphics_waiting = queue_objects.before_copy(&graphics);
            graphics.ExecuteCommandLists(&[Some(read.cast().expect("readback command list"))]);
            let readback_sent = graphics.Signal(&finish, 1);
            let blocked = (
                queue_objects.behind.GetCompletedValue(),
                queue_objects.after.GetCompletedValue(),
                finish.GetCompletedValue(),
            );
            gate.Signal(1).expect("release graphics");
            assert!(copied, "staging-to-target copy");
            assert!(graphics_waiting, "graphics waits on the after fence");
            readback_sent.expect("signal readback");
            assert_eq!(
                blocked,
                (0, 0, 0),
                "copy and readback must wait for the paint"
            );
            assert_eq!(queue_objects.idle(), DrainOutcome::Drained);
            assert_eq!(queue_objects.behind.GetCompletedValue(), 1);
            assert_eq!(queue_objects.after.GetCompletedValue(), 1);
            let event = CreateEventW(None, false, false, None).expect("readback event");
            let waited = finish
                .SetEventOnCompletion(1, event)
                .map(|()| WaitForSingleObject(event, 10_000));
            let _ = CloseHandle(event);
            assert_eq!(waited.expect("readback completion event"), WAIT_OBJECT_0);
            assert_eq!(finish.GetCompletedValue(), 1);
            device.GetDeviceRemovedReason().expect("device health");

            let mut location = std::ptr::null_mut();
            readback
                .Map(0, None, Some(&mut location))
                .expect("map readback");
            let payload = location.cast::<u8>().add(footprint.Offset as usize);
            for index in 0..SIDE as usize {
                let table_row = std::slice::from_raw_parts(
                    payload.add(index * footprint.Footprint.RowPitch as usize),
                    SIDE as usize * 4,
                );
                assert!(
                    table_row
                        .chunks_exact(4)
                        .all(|texel| texel == [255, 0, 255, 255]),
                    "unexpected texels in row {index}"
                );
            }
            readback.Unmap(0, None);
        }
    }

    #[test]
    #[ignore = "requires real D3D12 hardware GPU"]
    fn d3d12_present_queue_and_framewarp_uav_swapchain_create() {
        use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
        };
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory1, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD,
            DXGI_USAGE_RENDER_TARGET_OUTPUT, DXGI_USAGE_UNORDERED_ACCESS, IDXGIFactory4,
            IDXGISwapChain3,
        };
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WINDOW_EX_STYLE,
            WNDCLASSW, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;

        unsafe extern "system" fn wnd_proc(
            window: HWND,
            notice: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(window, notice, wparam, lparam) }
        }

        let require_gpu = std::env::var("VELO_REQUIRE_GPU_TEST").as_deref() == Ok("1");
        let factory: IDXGIFactory4 = match unsafe { CreateDXGIFactory1() } {
            Ok(f) => f,
            Err(error) if !require_gpu => {
                eprintln!("skipping (no DXGI factory): {error}");
                return;
            }
            Err(error) => panic!("CreateDXGIFactory1 failed: {error}"),
        };
        let mut device: Option<ID3D12Device> = None;
        if let Err(error) = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
        {
            if !require_gpu {
                eprintln!("skipping (no D3D12 hardware device): {error}");
                return;
            }
            panic!("D3D12CreateDevice failed: {error}");
        }
        let device = device.expect("D3D12 device");
        assert!(
            crate::framewarp::typed_store(&device, DXGI_FORMAT_R8G8B8A8_UNORM),
            "Blackwell / modern D3D12 GPU must support typed UAV stores on R8G8B8A8_UNORM"
        );

        let queue_objects = create_queue_objects(&device).expect("PresentQueue creation");
        let graphics: ID3D12CommandQueue = unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
        }
        .expect("graphics queue");

        let hinstance: HMODULE = unsafe { GetModuleHandleW(None) }.expect("module handle");
        let class_name = w!("VeloPresentQueueUavTestWindow");
        let wndclassw = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassW(&wndclassw) };
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("velo-pq-test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                256,
                256,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        }
        .expect("test window");

        let descriptor = DXGI_SWAP_CHAIN_DESC1 {
            Width: 256,
            Height: 256,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT | DXGI_USAGE_UNORDERED_ACCESS,
            BufferCount: 3,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let swap_chain: IDXGISwapChain3 = unsafe {
            factory
                .CreateSwapChainForHwnd(queue_objects.queue(), window, &descriptor, None, None)
                .expect("UAV swap chain on PresentQueue")
                .cast()
                .expect("IDXGISwapChain3")
        };

        let back: ID3D12Resource = unsafe { swap_chain.GetBuffer(0) }.expect("back buffer 0");
        let back_descriptor = unsafe { back.GetDesc() };
        assert!(
            back_descriptor
                .Flags
                .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            "PresentQueue swap chain back buffer must retain ALLOW_UNORDERED_ACCESS for framewarp"
        );

        let staging = queue_objects
            .staging(&device, &back)
            .expect("PresentQueue staging texture");
        assert!(
            queue_objects.before_copy(&graphics),
            "before_copy must succeed"
        );
        let turn = queue_objects.present();
        assert!(
            turn.copy_to_back(&device, &graphics, &back, &staging),
            "copy_to_back must succeed on PresentQueue"
        );
        let status_code =
            unsafe { swap_chain.Present(0, windows::Win32::Graphics::Dxgi::DXGI_PRESENT(0)) };
        assert!(status_code.is_ok(), "Present failed: {status_code:?}");
        turn.presented();
        assert_eq!(queue_objects.idle(), DrainOutcome::Drained);

        let removed = unsafe { device.GetDeviceRemovedReason() };
        assert!(
            removed.is_ok(),
            "device removed after PresentQueue UAV present: {removed:?}"
        );

        drop(swap_chain);
        let _ = unsafe { DestroyWindow(window) };
    }
}
