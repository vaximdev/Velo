use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

use velo_ui::primitives::{CLIP_BYTES_EACH, MAX_CLIPS, MAX_QUADS, QUAD_BYTES};

/// Signals after an irrevocable execute, retrying eight times before the caller must retire the device.
pub fn signal_after_execute<E>(
    mut signal: impl FnMut() -> bool,
    mut check: impl FnMut() -> Result<(), E>,
    lost: impl FnOnce() -> E,
) -> Result<(), E> {
    for attempt in 0..=8 {
        if signal() {
            return Ok(());
        }
        check()?;
        if attempt < 8 {
            thread::sleep(Duration::from_millis(5));
        }
    }
    Err(lost())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceOwnership {
    Owned,
    SharedEngine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exhausted {
    RemoveDevice,
    ReportLost,
}

impl DeviceOwnership {
    pub fn on_signal_exhausted(self) -> Exhausted {
        match self {
            DeviceOwnership::Owned => Exhausted::RemoveDevice,
            DeviceOwnership::SharedEngine => Exhausted::ReportLost,
        }
    }
}

pub const WAIT_SLICE: Duration = Duration::from_millis(25);
pub const WAIT_BUDGET: Duration = Duration::from_millis(3000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitError<E> {
    TimedOut { reached: u64, wanted: u64 },
    Lost(E),
}

pub fn wait_bounded<E>(
    desired: u64,
    allowance: Duration,
    mut completed: impl FnMut() -> Result<u64, E>,
    mut park: impl FnMut(Duration) -> Result<(), E>,
) -> Result<(), WaitError<E>> {
    let mut left = allowance;
    loop {
        let reached = completed().map_err(WaitError::Lost)?;
        if reached >= desired {
            return Ok(());
        }
        if left.is_zero() {
            return Err(WaitError::TimedOut {
                reached,
                wanted: desired,
            });
        }
        let slice = left.min(WAIT_SLICE);
        park(slice).map_err(WaitError::Lost)?;
        left -= slice;
    }
}

pub const SLOTS: usize = 3;
pub const ALIGN: usize = 256;
pub const SLOT_BYTES: usize = MAX_QUADS * QUAD_BYTES;
pub const CLIP_BYTES: usize = MAX_CLIPS * CLIP_BYTES_EACH;
pub const AUX_BYTES: usize = CLIP_BYTES.next_multiple_of(ALIGN);
pub const TOTAL_BYTES: usize = SLOTS * (SLOT_BYTES + AUX_BYTES);
pub const DEVICE_REMOVED_FENCE: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotState {
    Free,
    Writing,
    Ready,
    InFlight(u64),
    Retained,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingError {
    Busy,
    WrongState { slot: usize, state: SlotState },
    DeviceRemoved,
    FenceRegressed { last: u64, got: u64 },
    NotPinned { slot: usize },
}

#[derive(Debug)]
pub struct UploadRing {
    states: [SlotState; SLOTS],
    next: usize,
    completed: u64,
    pinned: Option<usize>,
}

impl Default for UploadRing {
    fn default() -> Self {
        Self::new()
    }
}

impl UploadRing {
    pub const fn new() -> Self {
        Self {
            states: [SlotState::Free; SLOTS],
            next: 0,
            completed: 0,
            pinned: None,
        }
    }

    pub fn state(&self, slot: usize) -> SlotState {
        self.states[slot]
    }

    pub fn pinned(&self) -> Option<usize> {
        self.pinned
    }

    pub fn completed(&self) -> u64 {
        self.completed
    }

    pub fn observe(&mut self, completed_fence: u64) -> Result<(), RingError> {
        if completed_fence == DEVICE_REMOVED_FENCE {
            return Err(RingError::DeviceRemoved);
        }
        if completed_fence < self.completed {
            return Err(RingError::FenceRegressed {
                last: self.completed,
                got: completed_fence,
            });
        }
        self.completed = completed_fence;
        for (slot, current_state) in self.states.iter_mut().enumerate() {
            if let SlotState::InFlight(in_flight) = *current_state
                && in_flight <= completed_fence
                && self.pinned != Some(slot)
            {
                *current_state = SlotState::Free;
            }
        }
        Ok(())
    }

    pub fn acquire(&mut self, completed_fence: u64) -> Result<usize, RingError> {
        self.observe(completed_fence)?;
        for index in 0..SLOTS {
            let slot = (self.next + index) % SLOTS;
            if self.states[slot] == SlotState::Free {
                self.states[slot] = SlotState::Writing;
                self.next = (slot + 1) % SLOTS;
                return Ok(slot);
            }
        }
        Err(RingError::Busy)
    }

    fn step(
        &mut self,
        slot: usize,
        slot_state: SlotState,
        destination: SlotState,
    ) -> Result<(), RingError> {
        let current_state = self.states[slot];
        if current_state != slot_state {
            return Err(RingError::WrongState {
                slot,
                state: current_state,
            });
        }
        self.states[slot] = destination;
        Ok(())
    }

    pub fn publish(&mut self, slot: usize) -> Result<(), RingError> {
        self.step(slot, SlotState::Writing, SlotState::Ready)
    }

    pub fn submit(&mut self, slot: usize, fence: u64) -> Result<(), RingError> {
        self.step(slot, SlotState::Ready, SlotState::InFlight(fence))
    }

    pub fn cancel(&mut self, slot: usize) -> Result<(), RingError> {
        match self.states[slot] {
            SlotState::Writing | SlotState::Ready => {
                self.states[slot] = SlotState::Free;
                Ok(())
            }
            current_state => Err(RingError::WrongState {
                slot,
                state: current_state,
            }),
        }
    }

    /// Keeps a slot whose submission has no trustworthy fence out of reuse
    /// until `release_retained` is called after the queue has gone idle.
    pub fn retain(&mut self, slot: usize) -> Result<(), RingError> {
        match self.states[slot] {
            SlotState::Ready | SlotState::InFlight(_) | SlotState::Retained => {
                self.states[slot] = SlotState::Retained;
                Ok(())
            }
            current_state => Err(RingError::WrongState {
                slot,
                state: current_state,
            }),
        }
    }

    pub fn release_retained(&mut self) {
        let completed = self.completed;
        for current_state in &mut self.states {
            if *current_state == SlotState::Retained {
                *current_state = SlotState::InFlight(completed);
            }
        }
    }

    pub fn pin(&mut self, slot: usize) -> Result<(), RingError> {
        match self.states[slot] {
            SlotState::InFlight(_) | SlotState::Retained => {
                self.pinned = Some(slot);
                Ok(())
            }
            current_state => Err(RingError::WrongState {
                slot,
                state: current_state,
            }),
        }
    }

    pub fn unpin(&mut self) {
        self.pinned = None;
    }

    pub fn extend(&mut self, slot: usize, fence: u64) -> Result<(), RingError> {
        if self.pinned != Some(slot) {
            return Err(RingError::NotPinned { slot });
        }
        match self.states[slot] {
            SlotState::InFlight(in_flight) => {
                self.states[slot] = SlotState::InFlight(in_flight.max(fence));
                Ok(())
            }
            SlotState::Retained => Ok(()),
            current_state => Err(RingError::WrongState {
                slot,
                state: current_state,
            }),
        }
    }

    pub fn oldest_fence(&self) -> Option<u64> {
        self.states
            .iter()
            .filter_map(|current_state| {
                if let SlotState::InFlight(in_flight) = current_state {
                    Some(*in_flight)
                } else {
                    None
                }
            })
            .min()
    }

    pub const fn quad_offset(slot: usize) -> usize {
        slot * SLOT_BYTES
    }

    pub const fn clip_offset(slot: usize) -> usize {
        SLOTS * SLOT_BYTES + slot * AUX_BYTES
    }
}

#[derive(Debug, Default)]
pub struct UiGate {
    mask: AtomicU32,
}

impl UiGate {
    pub const fn new() -> Self {
        Self {
            mask: AtomicU32::new(0),
        }
    }

    pub fn publish(&self, slot_mask: u32) {
        self.mask.store(slot_mask, Ordering::Release);
    }

    #[inline(always)]
    pub fn open(&self) -> u32 {
        self.mask.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_owned_device_is_removed_when_signals_run_out() {
        assert_eq!(
            DeviceOwnership::Owned.on_signal_exhausted(),
            Exhausted::RemoveDevice
        );
        assert_eq!(
            DeviceOwnership::SharedEngine.on_signal_exhausted(),
            Exhausted::ReportLost
        );
    }

    #[test]
    fn a_wait_that_reaches_its_value_returns_without_parking_again() {
        let fence = std::cell::Cell::new(3);
        let mut parked = Vec::new();
        let wait_bounded_result = wait_bounded(
            5,
            WAIT_BUDGET,
            || Ok::<_, ()>(fence.get()),
            |d| {
                parked.push(d);
                fence.set(fence.get() + 1);
                Ok(())
            },
        );
        assert_eq!(wait_bounded_result, Ok(()));
        assert_eq!(parked, [WAIT_SLICE, WAIT_SLICE]);
    }

    #[test]
    fn a_stalled_fence_times_out_after_the_budget() {
        let mut parked = Duration::ZERO;
        let mut checks = 0;
        let wait_bounded_result = wait_bounded(
            9,
            Duration::from_millis(60),
            || {
                checks += 1;
                Ok::<_, ()>(4)
            },
            |d| {
                parked += d;
                Ok(())
            },
        );
        assert_eq!(
            wait_bounded_result,
            Err(WaitError::TimedOut {
                reached: 4,
                wanted: 9
            })
        );
        assert_eq!(parked, Duration::from_millis(60));
        assert_eq!(checks, 4);
    }

    #[test]
    fn a_zero_budget_still_checks_once() {
        assert_eq!(
            wait_bounded(1, Duration::ZERO, || Ok::<_, ()>(1), |_| Ok(())),
            Ok(())
        );
        assert_eq!(
            wait_bounded(2, Duration::ZERO, || Ok::<_, ()>(1), |_| Err(())),
            Err(WaitError::TimedOut {
                reached: 1,
                wanted: 2
            })
        );
    }

    #[test]
    fn removal_while_waiting_stops_the_wait() {
        let mut n = 0;
        let wait_bounded_result = wait_bounded(
            5,
            WAIT_BUDGET,
            || {
                n += 1;
                if n == 3 { Err("removed") } else { Ok(1) }
            },
            |_| Ok(()),
        );
        assert_eq!(wait_bounded_result, Err(WaitError::Lost("removed")));
        assert_eq!(n, 3);
        assert_eq!(
            wait_bounded(5, WAIT_BUDGET, || Ok(1), |_| Err("hung")),
            Err(WaitError::Lost("hung"))
        );
    }

    #[test]
    fn persistent_failure_retires_device() {
        let mut attempts = 0;
        let result = signal_after_execute(
            || {
                attempts += 1;
                false
            },
            || Ok(()),
            || "lost",
        );
        assert_eq!(result, Err("lost"));
        assert_eq!(attempts, 9);
    }

    #[test]
    fn signal_failure_is_not_cancellation() {
        let mut n = 0;
        signal_after_execute(
            || {
                n += 1;
                n == 2
            },
            || Ok::<_, ()>(()),
            || (),
        )
        .unwrap();
        assert_eq!(n, 2);
        assert_eq!(
            signal_after_execute(|| false, || Err("removed"), || "lost"),
            Err("removed")
        );
    }

    fn cycle(upload_ring: &mut UploadRing, completed: u64, fence: u64) -> usize {
        let slot = upload_ring.acquire(completed).unwrap();
        upload_ring.publish(slot).unwrap();
        upload_ring.submit(slot, fence).unwrap();
        slot
    }

    #[test]
    fn layout_is_three_one_mib_slots_with_256_byte_alignment() {
        assert_eq!(SLOT_BYTES, 1 << 20);
        for slot in 0..SLOTS {
            assert_eq!(UploadRing::quad_offset(slot) % ALIGN, 0);
            assert_eq!(UploadRing::clip_offset(slot) % ALIGN, 0);
            assert!(UploadRing::quad_offset(slot) + SLOT_BYTES <= UploadRing::clip_offset(0));
        }
        assert_eq!(UploadRing::clip_offset(SLOTS - 1) + AUX_BYTES, TOTAL_BYTES);
    }

    #[test]
    fn slots_cycle_free_writing_ready_inflight_free() {
        let mut upload_ring = UploadRing::new();
        let acquire_result = upload_ring.acquire(0).unwrap();
        assert_eq!(upload_ring.state(acquire_result), SlotState::Writing);
        assert_eq!(
            upload_ring.submit(acquire_result, 1),
            Err(RingError::WrongState {
                slot: acquire_result,
                state: SlotState::Writing
            })
        );
        upload_ring.publish(acquire_result).unwrap();
        upload_ring.submit(acquire_result, 1).unwrap();
        assert_eq!(upload_ring.state(acquire_result), SlotState::InFlight(1));
        let cycle_result = cycle(&mut upload_ring, 0, 2);
        let result = cycle(&mut upload_ring, 0, 3);
        assert_eq!([acquire_result, cycle_result, result], [0, 1, 2]);
        assert_eq!(upload_ring.acquire(0), Err(RingError::Busy));
        assert_eq!(upload_ring.oldest_fence(), Some(1));
        assert_eq!(upload_ring.acquire(1), Ok(0));
        assert_eq!(upload_ring.state(1), SlotState::InFlight(2));
    }

    #[test]
    fn a_slot_in_flight_is_never_handed_out_before_its_fence() {
        let mut upload_ring = UploadRing::new();
        for fence in 1..=50u64 {
            let completed = fence.saturating_sub(3);
            cycle(&mut upload_ring, completed, fence);
            for index in 0..SLOTS {
                if let SlotState::InFlight(in_flight) = upload_ring.state(index) {
                    assert!(in_flight > completed);
                }
            }
        }
    }

    #[test]
    fn the_pinned_slot_survives_its_fence_until_unpinned() {
        let mut upload_ring = UploadRing::new();
        let displayed = cycle(&mut upload_ring, 0, 1);
        upload_ring.pin(displayed).unwrap();
        upload_ring.observe(10).unwrap();
        assert_eq!(upload_ring.state(displayed), SlotState::InFlight(1));
        let acquire_result = upload_ring.acquire(10).unwrap();
        let result = upload_ring.acquire(10).unwrap();
        assert!(acquire_result != displayed && result != displayed);
        assert_eq!(upload_ring.acquire(10), Err(RingError::Busy));
        upload_ring.unpin();
        upload_ring.observe(10).unwrap();
        assert_eq!(upload_ring.state(displayed), SlotState::Free);
    }

    #[test]
    fn extend_moves_the_pinned_fence_forward_only() {
        let mut upload_ring = UploadRing::new();
        let displayed = cycle(&mut upload_ring, 0, 5);
        assert_eq!(
            upload_ring.extend(displayed, 9),
            Err(RingError::NotPinned { slot: displayed })
        );
        upload_ring.pin(displayed).unwrap();
        upload_ring.extend(displayed, 9).unwrap();
        upload_ring.extend(displayed, 7).unwrap();
        assert_eq!(upload_ring.state(displayed), SlotState::InFlight(9));
        upload_ring.unpin();
        upload_ring.observe(8).unwrap();
        assert_eq!(upload_ring.state(displayed), SlotState::InFlight(9));
        upload_ring.observe(9).unwrap();
        assert_eq!(upload_ring.state(displayed), SlotState::Free);
    }

    #[test]
    fn a_retained_slot_survives_every_fence_until_released_after_idle() {
        let mut upload_ring = UploadRing::new();
        let acquire_result = upload_ring.acquire(0).unwrap();
        upload_ring.publish(acquire_result).unwrap();
        upload_ring.retain(acquire_result).unwrap();
        upload_ring.observe(1_000).unwrap();
        assert_eq!(upload_ring.state(acquire_result), SlotState::Retained);
        let result = upload_ring.acquire(1_000).unwrap();
        let outcome = upload_ring.acquire(1_000).unwrap();
        assert!(result != acquire_result && outcome != acquire_result);
        assert_eq!(upload_ring.acquire(1_000), Err(RingError::Busy));
        assert_eq!(
            upload_ring.cancel(acquire_result),
            Err(RingError::WrongState {
                slot: acquire_result,
                state: SlotState::Retained
            })
        );
        upload_ring.release_retained();
        upload_ring.observe(1_000).unwrap();
        assert_eq!(upload_ring.state(acquire_result), SlotState::Free);
    }

    #[test]
    fn a_retained_pinned_slot_ignores_extend_and_waits_for_unpin() {
        let mut upload_ring = UploadRing::new();
        let displayed = cycle(&mut upload_ring, 0, 3);
        upload_ring.pin(displayed).unwrap();
        upload_ring.retain(displayed).unwrap();
        upload_ring.extend(displayed, 9).unwrap();
        upload_ring.observe(50).unwrap();
        assert_eq!(upload_ring.state(displayed), SlotState::Retained);
        upload_ring.release_retained();
        upload_ring.observe(50).unwrap();
        assert_eq!(upload_ring.state(displayed), SlotState::InFlight(50));
        upload_ring.unpin();
        upload_ring.observe(50).unwrap();
        assert_eq!(upload_ring.state(displayed), SlotState::Free);
    }

    #[test]
    fn cancel_returns_unsubmitted_reservations_only() {
        let mut upload_ring = UploadRing::new();
        let acquire_result = upload_ring.acquire(0).unwrap();
        upload_ring.cancel(acquire_result).unwrap();
        assert_eq!(upload_ring.state(acquire_result), SlotState::Free);
        let result = upload_ring.acquire(0).unwrap();
        upload_ring.publish(result).unwrap();
        upload_ring.cancel(result).unwrap();
        assert_eq!(upload_ring.state(result), SlotState::Free);
        let cycle_result = cycle(&mut upload_ring, 0, 4);
        assert_eq!(
            upload_ring.cancel(cycle_result),
            Err(RingError::WrongState {
                slot: cycle_result,
                state: SlotState::InFlight(4)
            })
        );
    }

    #[test]
    fn device_removed_and_regressed_fences_are_errors() {
        let mut upload_ring = UploadRing::new();
        cycle(&mut upload_ring, 0, 1);
        assert_eq!(
            upload_ring.acquire(DEVICE_REMOVED_FENCE),
            Err(RingError::DeviceRemoved)
        );
        assert_eq!(upload_ring.state(0), SlotState::InFlight(1));
        upload_ring.observe(4).unwrap();
        assert_eq!(
            upload_ring.observe(3),
            Err(RingError::FenceRegressed { last: 4, got: 3 })
        );
    }

    #[test]
    fn gate_reads_back_the_published_mask() {
        let ui_gate = UiGate::new();
        assert_eq!(ui_gate.open(), 0);
        ui_gate.publish(5);
        assert_eq!(ui_gate.open(), 5);
    }
}
