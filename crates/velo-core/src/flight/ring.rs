//! The last [`RING_LEN`] frames, written and read without a lock.

use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU32, AtomicU64, fence};

use super::record::FlightFrame;

pub const RING_LEN: usize = 64;

/// How often a reader tries a slot that is being written before it goes without.
const READ_ATTEMPTS: usize = 4;

pub struct LockFreeFlightRing {
    /// Frames pushed so far; the next one goes in the slot of this number.
    pushed: AtomicU64,
    slots: [Slot; RING_LEN],
}

impl LockFreeFlightRing {
    pub const fn new() -> Self {
        Self {
            pushed: AtomicU64::new(0),
            slots: [const { Slot::new() }; RING_LEN],
        }
    }

    fn slot(&self, number: u64) -> &Slot {
        &self.slots[number as usize % RING_LEN]
    }

    pub fn push(&self, frame: &FlightFrame) {
        let number = self.pushed.fetch_add(1, AcqRel);
        self.slot(number).write(frame);
    }

    /// Copies the frames to `out`, oldest first, and returns how many there are.
    pub fn snapshot(&self, flight_frames: &mut [FlightFrame; RING_LEN]) -> usize {
        let finish = self.pushed.load(Acquire);
        let frames = (finish.saturating_sub(RING_LEN as u64)..finish)
            .filter_map(|index| self.slot(index).read());
        let mut length = 0;
        for (place, frame) in flight_frames.iter_mut().zip(frames) {
            *place = frame;
            length += 1;
        }
        length
    }
}

impl Default for LockFreeFlightRing {
    fn default() -> Self {
        Self::new()
    }
}

/// Makes a slot with an atomic for every field of [`FlightFrame`]. A field that is missing here
/// does not compile, because `read` builds the whole frame.
macro_rules! slot {
    ($($field:ident: $atomic:ident,)*) => {
        /// A frame behind a sequence number, which is odd while the frame is written and 0 before
        /// it ever was.
        struct Slot {
            sequence: AtomicU64,
            $($field: $atomic,)*
        }

        impl Slot {
            const fn new() -> Self {
                Self {
                    sequence: AtomicU64::new(0),
                    $($field: $atomic::new(0),)*
                }
            }

            fn write(&self, frame: &FlightFrame) {
                let writing = self.sequence.load(Relaxed).wrapping_add(1) | 1;
                self.sequence.store(writing, Release);
                // Keeps the stores below from being seen before the odd number is.
                fence(Release);
                $(self.$field.store(frame.$field, Relaxed);)*
                self.sequence.store(writing.wrapping_add(1), Release);
            }

            /// The frame, if the number is the same, and even, on both sides of the copy.
            fn read(&self) -> Option<FlightFrame> {
                for _ in 0..READ_ATTEMPTS {
                    let before = self.sequence.load(Acquire);
                    if before == 0 || before % 2 == 1 {
                        continue;
                    }
                    let frame = FlightFrame {
                        $($field: self.$field.load(Relaxed),)*
                    };
                    fence(Acquire);
                    if self.sequence.load(Acquire) == before {
                        return Some(frame);
                    }
                }
                None
            }
        }
    };
}

slot! {
    present_id: AtomicU64,
    prev_present_end: AtomicU64,
    phases_begin: AtomicU64,
    first_subrender_task: AtomicU64,
    first_submit_begin: AtomicU64,
    last_submit_end: AtomicU64,
    present_call: AtomicU64,
    present_end: AtomicU64,
    pso_wait_us: AtomicU64,
    bink_us: AtomicU64,
    tex_drain_us: AtomicU64,
    rt_compact_count: AtomicU32,
    draws: AtomicU32,
    fg_state: AtomicU32,
    submits: AtomicU32,
    max_submit_us: AtomicU32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(identifier: u64) -> FlightFrame {
        FlightFrame {
            present_id: identifier,
            draws: identifier as u32 * 10,
            ..FlightFrame::default()
        }
    }

    #[test]
    fn a_snapshot_has_the_last_frames_in_order() {
        let ring = LockFreeFlightRing::new();
        let mut output = [FlightFrame::default(); RING_LEN];
        assert_eq!(ring.snapshot(&mut output), 0);
        ring.push(&frame(1));
        assert_eq!(ring.snapshot(&mut output), 1);
        assert_eq!(output[0], frame(1));
        (2..=100).for_each(|index| ring.push(&frame(index)));
        assert_eq!(ring.snapshot(&mut output), RING_LEN);
        assert!(output.iter().copied().eq((37..=100).map(frame)));
    }

    #[test]
    fn a_reader_never_sees_half_a_frame() {
        let slot = Slot::new();
        std::thread::scope(|scope| {
            scope.spawn(|| (1..20_000).for_each(|index| slot.write(&frame(index))));
            for _ in 0..20_000 {
                if let Some(visited) = slot.read() {
                    assert_eq!(visited, frame(visited.present_id));
                }
            }
        });
    }
}
