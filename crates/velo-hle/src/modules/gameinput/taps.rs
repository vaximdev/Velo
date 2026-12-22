//! Keep a sampled digital KB/M tap visible to one current-reading request
//! for this pad. With an 8 ms poll, a short press and release can both
//! precede the next title frame. Never replay taps on a later device or
//! after a long stall; analog stick motion follows its own rules.
use super::PadState;
use std::mem;

#[derive(Default)]
pub(super) struct Taps {
    previous: u16,
    pending: u16,
    expires: [u64; 16],
}

fn bits(padding_state: PadState) -> u16 {
    (padding_state.buttons & 0x3fff) as u16
        | (u16::from(padding_state.left_trigger >= 1.0) << 14)
        | (u16::from(padding_state.right_trigger >= 1.0) << 15)
}

fn partial_triggers(padding_state: PadState) -> u16 {
    let partial = |level: f32| level > 0.0 && level < 1.0;
    (u16::from(partial(padding_state.left_trigger)) << 14)
        | (u16::from(partial(padding_state.right_trigger)) << 15)
}

impl Taps {
    pub(super) fn poll(&mut self, mut keys: PadState, active: bool, current_time: u64) -> PadState {
        if !active {
            self.previous = 0;
            self.pending = 0;
            return keys;
        }
        let down = bits(keys);
        let rising = down & !mem::replace(&mut self.previous, down);
        self.pending |= rising;
        let mut check = self.pending;
        while check != 0 {
            let i = check.trailing_zeros() as usize;
            let bit = 1u16 << i;
            check &= !bit;
            if rising & bit != 0 {
                self.expires[i] = current_time.saturating_add(100_000);
            } else if current_time >= self.expires[i] {
                self.pending &= !bit;
            }
        }
        self.pending &= !partial_triggers(keys);
        keys.buttons |= u32::from(self.pending & 0x3fff);
        if self.pending & (1 << 14) != 0 {
            keys.left_trigger = 1.0;
        }
        if self.pending & (1 << 15) != 0 {
            keys.right_trigger = 1.0;
        }
        keys
    }

    pub(super) fn read(&mut self, padding: PadState) {
        self.pending &= !bits(padding);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::gameinput::A;

    #[test]
    fn a_16ms_press_reaches_a_30fps_reader_once_on_its_own_device() {
        let neutral = PadState::default();
        let retained = PadState {
            buttons: A,
            right_trigger: 1.,
            ..neutral
        };
        let mut slots: [Taps; 2] = Default::default();
        for slot in &mut slots {
            slot.poll(retained, true, 8_000);
            assert_eq!(slot.poll(neutral, true, 24_000), retained);
        }
        slots[1].read(retained);
        assert_eq!(slots[1].poll(neutral, true, 32_000), neutral);
        let read = slots[0].poll(neutral, true, 32_000);
        assert_eq!(read, retained);
        slots[0].read(read);
        assert_eq!(slots[0].poll(neutral, true, 40_000), neutral);
    }

    #[test]
    fn unread_edges_expire_independently_and_capture_changes_discard_them() {
        let mut taps = Taps::default();
        let padding_state = PadState::default();
        taps.poll(
            PadState {
                left_trigger: 1.,
                right_x: 0.8,
                ..padding_state
            },
            true,
            5,
        );
        let second = PadState {
            buttons: A,
            ..padding_state
        };
        taps.poll(second, true, 80_005);
        assert_eq!(taps.poll(padding_state, true, 100_005), second);
        assert_eq!(taps.poll(padding_state, false, 105_005), padding_state);
        assert_eq!(taps.poll(padding_state, true, 115_005), padding_state);
    }

    #[test]
    fn a_partial_trigger_is_kept_at_its_level_and_outranks_an_unread_full_tap() {
        let mut taps = Taps::default();
        let padding_state = PadState::default();
        let partial = PadState {
            left_trigger: 0.6,
            right_trigger: 0.5,
            ..padding_state
        };
        assert_eq!(taps.poll(partial, true, 8_000), partial);
        assert_eq!(taps.poll(partial, true, 16_000), partial);

        taps.poll(
            PadState {
                right_trigger: 1.0,
                ..padding_state
            },
            true,
            24_000,
        );
        let eased = PadState {
            right_trigger: 0.6,
            ..padding_state
        };
        assert_eq!(taps.poll(eased, true, 32_000), eased);
        assert_eq!(taps.poll(padding_state, true, 40_000), padding_state);

        taps.poll(
            PadState {
                left_trigger: 1.0,
                ..padding_state
            },
            true,
            48_000,
        );
        assert_eq!(
            taps.poll(padding_state, true, 56_000),
            PadState {
                left_trigger: 1.0,
                ..padding_state
            }
        );
    }
}
