pub(crate) const EVENT_SLOT: u32 = 0x062f_1010;
pub(crate) const ENTER_RVA: u32 = 0x027d_d320;
pub(crate) const ENTER_PROLOGUE: [u8; 11] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x38, 0x48, 0x8d, 0x7c, 0x24, 0x20,
];
pub(crate) const HASH_AT: usize = 0x20;

// The open callback passes component+0x80 in RCX and the platform comparison
// in DL. The dedicated setter adds 12 and jumps to the stock notifying bool setter.
pub(super) const EXIT_ARGUMENT: u32 = 0x0235_6cc2;
pub(super) const EXIT_SETTER: u32 = 0x023a_d380;
pub(super) const EXIT_SETTER_BYTES: [u8; 15] = [
    0x48, 0x83, 0xc1, 0x0c, 0x41, 0xb8, 0xd2, 0x6a, 0xc4, 0x01, 0xe9, 0xb1, 0xfe, 0xff, 0xff,
];
pub(super) const EXIT_CALL: [u8; 8] = [0x44, 0x89, 0xf2, 0xe8, 0xb6, 0x66, 0x05, 0x00];
// mov dl,1; nop. Keep the same call, notification, and every other provider member.
pub(super) const ALWAYS_SHOW_EXIT: [u8; 8] = [0xb2, 0x01, 0x90, 0xe8, 0xb6, 0x66, 0x05, 0x00];

pub(crate) const EXIT_GAME: u32 = 0xf352_993a;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_open_always_sets_exit_even_when_save_is_unavailable() {
        assert_eq!(&ALWAYS_SHOW_EXIT[..3], &[0xb2, 1, 0x90]);
        assert_eq!(&ALWAYS_SHOW_EXIT[3..], &EXIT_CALL[3..]);
        assert_eq!(EXIT_CALL[3], 0xe8);
        let target = EXIT_ARGUMENT + 8 + u32::from_le_bytes(EXIT_CALL[4..].try_into().unwrap());
        assert_eq!(target, EXIT_SETTER);
        assert_eq!(&EXIT_SETTER_BYTES[..4], &[0x48, 0x83, 0xc1, 12]);
        let notify = i32::from_le_bytes(EXIT_SETTER_BYTES[11..].try_into().unwrap());
        assert_eq!((EXIT_SETTER + 15).wrapping_add_signed(notify), 0x023a_d240);
    }

    fn joaat_lower(contents: &str) -> u32 {
        let mut number: u32 = 0;
        for byte in contents.bytes() {
            number = number.wrapping_add(u32::from(byte.to_ascii_lowercase()));
            number = number.wrapping_add(number << 10);
            number ^= number >> 6;
        }
        number = number.wrapping_add(number << 3);
        number ^= number >> 11;
        number.wrapping_add(number << 15)
    }

    #[test]
    fn exit_and_pause_hashes_match_their_resource_text() {
        assert_eq!(joaat_lower("EXIT_GAME"), EXIT_GAME);
        assert_eq!(joaat_lower("pause_menu"), 0x01c4_6ad2);
    }
}
