//! The gamepad that the keyboard stands in for: which key is which control.
//!
//! The input code reads keys by this table and the prompts name keys from it, so the two cannot
//! disagree. Devices and readings are not its business.

pub const VK_BACK: u8 = 0x08;
pub const VK_TAB: u8 = 0x09;
pub const VK_RETURN: u8 = 0x0D;
pub const VK_ESCAPE: u8 = 0x1B;
pub const VK_LEFT: u8 = 0x25;
pub const VK_UP: u8 = 0x26;
pub const VK_RIGHT: u8 = 0x27;
pub const VK_DOWN: u8 = 0x28;

/// Makes [`PadControl`], its list and its keys out of one table, so no control can lack a key.
macro_rules! pad {
    ($($control:ident = $key:expr;)*) => {
        /// A control of a gamepad.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum PadControl {
            $($control),*
        }

        impl PadControl {
            /// All of them, in the order of the table.
            pub const ALL: &[Self] = &[$(Self::$control),*];
        }

        /// The Windows virtual key that stands in for `control`. The README lists them.
        #[must_use]
        pub const fn fallback_key(control: PadControl) -> u8 {
            match control {
                $(PadControl::$control => $key),*
            }
        }
    };
}

pad! {
    Menu = VK_ESCAPE;
    View = VK_TAB;

    A = VK_RETURN;
    B = VK_BACK;
    X = b'X';
    Y = b'Y';

    Up = VK_UP;
    Down = VK_DOWN;
    Left = VK_LEFT;
    Right = VK_RIGHT;

    LeftShoulder = b'Q';
    RightShoulder = b'E';
    LeftStick = b'F';
    RightStick = b'H';
    LeftTrigger = b'Z';
    RightTrigger = b'C';

    LeftStickUp = b'W';
    LeftStickDown = b'S';
    LeftStickLeft = b'A';
    LeftStickRight = b'D';

    RightStickUp = b'I';
    RightStickDown = b'K';
    RightStickLeft = b'J';
    RightStickRight = b'L';
}

/// The letters found by where they are and not by what is printed there: set 1 scan code, and the
/// letter of a US layout. This keeps the same keys under the fingers on every layout, such as
/// Z/Q/S/D on AZERTY. A letter that is not listed is found by its print.
pub const LETTER_POSITIONS: [(u32, u8); 17] = [
    // Upper row.
    (0x10, b'Q'),
    (0x11, b'W'),
    (0x12, b'E'),
    (0x13, b'R'),
    (0x15, b'Y'),
    (0x17, b'I'),
    // Home row.
    (0x1E, b'A'),
    (0x1F, b'S'),
    (0x20, b'D'),
    (0x21, b'F'),
    (0x23, b'H'),
    (0x24, b'J'),
    (0x25, b'K'),
    (0x26, b'L'),
    // Lower row.
    (0x2C, b'Z'),
    (0x2D, b'X'),
    (0x2E, b'C'),
];

/// The scan code of a letter in [`LETTER_POSITIONS`].
#[must_use]
pub fn letter_position(vk: u8) -> Option<u32> {
    LETTER_POSITIONS
        .iter()
        .find_map(|&(scan, letter)| (letter == vk).then_some(scan))
}

/// What the player's layout prints on the key that a US layout calls `letter`. `scan_to_vk` maps
/// that layout's scan codes to virtual keys (`MapVirtualKeyExW`). Gives `letter` back if it is not
/// one of [`LETTER_POSITIONS`], or if the layout has no letter there.
#[must_use]
pub fn letter_in_layout(letter: u8, scan_to_vk: impl Fn(u32) -> u32) -> u8 {
    letter_position(letter)
        .and_then(|scan| u8::try_from(scan_to_vk(scan)).ok())
        .filter(u8::is_ascii_uppercase)
        .unwrap_or(letter)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn controls_do_not_share_keys() {
        let keys: HashSet<u8> = PadControl::ALL.iter().copied().map(fallback_key).collect();
        assert_eq!(PadControl::ALL.len(), 24);
        assert_eq!(keys.len(), 24);
    }

    #[test]
    fn letters_take_the_name_the_layout_prints_at_their_place() {
        // A and Q, and W and Z, trade places on AZERTY; its key at the US M is a comma.
        let azerty = |scan| match scan {
            0x10 => u32::from(b'A'),
            0x11 => u32::from(b'Z'),
            0x12 => u32::from(b'E'),
            0x1E => u32::from(b'Q'),
            0x1F => u32::from(b'S'),
            0x20 => u32::from(b'D'),
            0x2C => u32::from(b'W'),
            0x32 => 0xBC,
            _ => 0,
        };
        assert_eq!(
            b"WASDQZ".map(|letter| letter_in_layout(letter, azerty)),
            *b"ZQSDAW"
        );
        assert_eq!(letter_in_layout(b'M', azerty), b'M', "found by its print");
        assert_eq!(letter_in_layout(b'E', |_| 0), b'E', "no key there");
        assert_eq!(letter_in_layout(b'E', |_| 0x141), b'E', "not a letter");
    }

    #[test]
    fn a_us_layout_renames_nothing() {
        for (place, letter) in LETTER_POSITIONS {
            let micros = |scan| if scan == place { u32::from(letter) } else { 0 };
            assert_eq!(letter_in_layout(letter, micros), letter);
        }
    }
}
