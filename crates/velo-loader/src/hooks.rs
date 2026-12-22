//! Per-build addresses in known title builds.
//!
//! Only per-build offsets live here (nothing of the title
//! itself). Every lookup checks the build's hash first.

use crate::crash;
use std::slice;
/// First 16 hex digits of the BLAKE3 of the Series X 1.0.2.1 executable.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

/// The watchdog's heartbeat (title+0x71b6338): a time three of the title's
/// functions store there as it advances. The watchdog thread looks at it
/// once a second and ends the process when it has not changed for 30 looks
/// in a row, or when a section the title marked as GPU work has been open
/// for 300 s (the loop's first form only). The handler it calls decodes
/// "GPU Loc Sig" and writes 0x4d8bd421 to address 0: the kill the crash
/// reports show. Only the watchdog reads the heartbeat, and only to see
/// whether it changed, so a value written to it from outside counts as
/// the title advancing.
const HEARTBEAT: usize = 0x71b6338;

/// The address of the title's watchdog heartbeat ([`HEARTBEAT`]) in the
/// image at `base` whose original BLAKE3 is `hash`; `None` for another build.
pub fn watchdog_heartbeat(base: usize, digest: &blake3::Hash) -> Option<usize> {
    digest
        .to_hex()
        .starts_with(BUILD_1_0_2_1)
        .then_some(base + HEARTBEAT)
}

/// The watchdog's quit flag (bit 0 of the byte at title+0x71b6340): set,
/// its thread leaves before it counts.
const WATCHDOG_QUIT: usize = 0x71b6340;

/// Where the watchdog kills the process (title+0x23cf683):
/// `mov dword ptr [0], 0x4d8bd421`.
const WATCHDOG_TRAP: usize = 0x23cf683;
const WATCHDOG_TRAP_BYTES: [u8; 11] = [
    0xc7, 0x04, 0x25, 0x00, 0x00, 0x00, 0x00, 0x21, 0xd4, 0x8b, 0x4d,
];

/// The address of the title's watchdog quit flag ([`WATCHDOG_QUIT`]) in the
/// image at `base` whose original BLAKE3 is `hash`, when the watchdog's trap
/// is where it was found; `None` for another build.
pub fn watchdog_quit_flag(base: usize, digest: &blake3::Hash) -> Option<usize> {
    if !digest.to_hex().starts_with(BUILD_1_0_2_1) {
        return None;
    }
    // SAFETY: inside the mapped image of the build the offsets were read
    // from; code is readable.
    let located = unsafe {
        slice::from_raw_parts(
            (base + WATCHDOG_TRAP) as *const u8,
            WATCHDOG_TRAP_BYTES.len(),
        )
    };
    (located == WATCHDOG_TRAP_BYTES).then_some(base + WATCHDOG_QUIT)
}

const WATCHDOG_BACKUP_KILL: usize = 0x2215c35;
const WATCHDOG_BACKUP_KILL_BYTES: [u8; 11] = [
    0xc7, 0x04, 0x25, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// Narrows the stack dump at the title's watchdog kill to the watchdog's own two kill sites when the image at `base`
/// is 1.0.2.1 and both are where they were found; any other build keeps it on every write to address 0.
pub fn know_watchdog_kills(base: usize, digest: &blake3::Hash) {
    if !digest.to_hex().starts_with(BUILD_1_0_2_1) {
        return;
    }
    let (primary, backup) = unsafe {
        (
            slice::from_raw_parts(
                (base + WATCHDOG_TRAP) as *const u8,
                WATCHDOG_TRAP_BYTES.len(),
            ),
            slice::from_raw_parts(
                (base + WATCHDOG_BACKUP_KILL) as *const u8,
                WATCHDOG_BACKUP_KILL_BYTES.len(),
            ),
        )
    };
    if let Some(sites) = watchdog_kills_from(base, primary, backup) {
        crash::kill_sites_at(sites);
    }
}

fn watchdog_kills_from(base: usize, primary: &[u8], backup: &[u8]) -> Option<[usize; 2]> {
    (primary == WATCHDOG_TRAP_BYTES && backup == WATCHDOG_BACKUP_KILL_BYTES)
        .then_some([base + WATCHDOG_TRAP, base + WATCHDOG_BACKUP_KILL])
}

const FIXUP_MISS_TRAP: usize = 0x4da6315;
const FIXUP_MISS_TRAP_BYTES: [u8; 4] = [0xcc, 0x31, 0xc0, 0xc3];
const FIXUP_CALLER: usize = 0x4da62a0;
const FIXUP_CALLER_BYTES: [u8; 25] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x3a, 0x48, 0x85, 0xff, 0x74, 0x11, 0x48, 0x89,
    0xd6, 0x48, 0x89, 0xfa, 0xe8, 0x17, 0x00, 0x00, 0x00,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FixupSite {
    Found { trap: usize, caller_return: usize },
    OtherBuild,
    Moved,
}

pub(crate) fn fixup_miss_site(base: usize, digest: &blake3::Hash) -> FixupSite {
    if !digest.to_hex().starts_with(BUILD_1_0_2_1) {
        return FixupSite::OtherBuild;
    }
    let (trap, caller) = unsafe {
        (
            slice::from_raw_parts(
                (base + FIXUP_MISS_TRAP) as *const u8,
                FIXUP_MISS_TRAP_BYTES.len(),
            ),
            slice::from_raw_parts((base + FIXUP_CALLER) as *const u8, FIXUP_CALLER_BYTES.len()),
        )
    };
    fixup_site_from(base, trap, caller)
}

fn fixup_site_from(base: usize, trap: &[u8], caller: &[u8]) -> FixupSite {
    if trap == FIXUP_MISS_TRAP_BYTES && caller == FIXUP_CALLER_BYTES {
        FixupSite::Found {
            trap: base + FIXUP_MISS_TRAP,
            caller_return: base + FIXUP_CALLER + FIXUP_CALLER_BYTES.len(),
        }
    } else {
        FixupSite::Moved
    }
}

#[cfg(test)]
mod fixup_site_tests {
    use super::*;

    #[test]
    fn the_fixup_trap_is_armed_only_where_both_known_byte_runs_are_found() {
        let base = 0x1_4000_0000;
        assert_eq!(
            fixup_site_from(base, &FIXUP_MISS_TRAP_BYTES, &FIXUP_CALLER_BYTES),
            FixupSite::Found {
                trap: base + 0x4da6315,
                caller_return: base + 0x4da62b9
            }
        );
        let mut trap = FIXUP_MISS_TRAP_BYTES;
        trap[3] = 0xc2;
        assert_eq!(
            fixup_site_from(base, &trap, &FIXUP_CALLER_BYTES),
            FixupSite::Moved
        );
        let mut caller = FIXUP_CALLER_BYTES;
        caller[21] = 0x18;
        assert_eq!(
            fixup_site_from(base, &FIXUP_MISS_TRAP_BYTES, &caller),
            FixupSite::Moved
        );
        assert_eq!(
            fixup_site_from(base, &FIXUP_MISS_TRAP_BYTES[..3], &FIXUP_CALLER_BYTES),
            FixupSite::Moved
        );
    }

    #[test]
    fn another_build_is_never_read() {
        let another = blake3::hash(b"another build");
        assert_eq!(fixup_miss_site(0, &another), FixupSite::OtherBuild);
        know_watchdog_kills(0, &another);
    }

    #[test]
    fn the_watchdog_kill_sites_are_known_only_where_both_kill_writes_are_found() {
        let base = 0x1_4000_0000;
        assert_eq!(
            watchdog_kills_from(base, &WATCHDOG_TRAP_BYTES, &WATCHDOG_BACKUP_KILL_BYTES),
            Some([base + 0x23cf683, base + 0x2215c35])
        );
        let mut backup = WATCHDOG_BACKUP_KILL_BYTES;
        backup[10] = 0x01;
        assert_eq!(
            watchdog_kills_from(base, &WATCHDOG_TRAP_BYTES, &backup),
            None
        );
        let mut primary = WATCHDOG_TRAP_BYTES;
        primary[0] = 0x90;
        assert_eq!(
            watchdog_kills_from(base, &primary, &WATCHDOG_BACKUP_KILL_BYTES),
            None
        );
    }
}
