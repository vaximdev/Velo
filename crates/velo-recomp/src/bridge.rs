//! One owner per title entry shared by a host detour and a recomp replacement:
//! recomp publishes into the host hook's slot instead of patching a claimed entry.

use std::ptr;
use std::sync::atomic::{
    AtomicPtr, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};

const HOST_SLOTS: usize = 8;
const OWNED_SLOTS: usize = 160;
const SAVED_MAX: usize = 24;

struct HostClaim {
    rva: AtomicUsize,
    body: AtomicPtr<AtomicUsize>,
    original: AtomicUsize,
}

impl HostClaim {
    #[allow(clippy::declare_interior_mutable_const)]
    const EMPTY: Self = Self {
        rva: AtomicUsize::new(0),
        body: AtomicPtr::new(ptr::null_mut()),
        original: AtomicUsize::new(0),
    };
}

struct Owned {
    rva: AtomicUsize,
    saved: [AtomicU64; SAVED_MAX / 8],
    saved_len: AtomicUsize,
    replacement: AtomicUsize,
    yielded: AtomicUsize,
}

impl Owned {
    #[allow(clippy::declare_interior_mutable_const)]
    const EMPTY: Self = Self {
        rva: AtomicUsize::new(0),
        saved: [const { AtomicU64::new(0) }; SAVED_MAX / 8],
        saved_len: AtomicUsize::new(0),
        replacement: AtomicUsize::new(0),
        yielded: AtomicUsize::new(0),
    };
}

static HOST: [HostClaim; HOST_SLOTS] = [HostClaim::EMPTY; HOST_SLOTS];
static OWNED: [Owned; OWNED_SLOTS] = [Owned::EMPTY; OWNED_SLOTS];
static PUBLISHED: [AtomicUsize; HOST_SLOTS] = [const { AtomicUsize::new(0) }; HOST_SLOTS];

fn host_claim(image_offset: usize) -> Option<(usize, &'static HostClaim)> {
    HOST.iter()
        .enumerate()
        .find(|(_, c)| image_offset != 0 && c.rva.load(Acquire) == image_offset)
}

fn owned(image_offset: usize) -> Option<&'static Owned> {
    OWNED
        .iter()
        .find(|this_owned| image_offset != 0 && this_owned.rva.load(Acquire) == image_offset)
}

/// Registers the host detour at `rva` as the single owner of that entry.
/// `body` is the slot the hook calls through; it must already hold the host
/// trampoline (the function as it was). If recomp yielded this entry earlier,
/// its replacement is published into `body` now. Returns `false` when the
/// claim table is full or `rva` is 0.
pub fn host_owns(image_offset: usize, content: &'static AtomicUsize) -> bool {
    if image_offset == 0 {
        return false;
    }
    let slot = match host_claim(image_offset) {
        Some((i, _)) => i,
        None => match HOST.iter().position(|host| {
            host.rva
                .compare_exchange(0, image_offset, AcqRel, Acquire)
                .is_ok()
        }) {
            Some(i) => i,
            None => return false,
        },
    };
    let claim = &HOST[slot];
    claim.original.store(content.load(Acquire), Release);
    claim
        .body
        .store(content as *const AtomicUsize as *mut AtomicUsize, Release);
    if let Some(o) = owned(image_offset).filter(|item| item.yielded.load(Acquire) != 0) {
        let replacement = o.replacement.load(Acquire);
        content.store(replacement, Release);
        PUBLISHED[slot].store(replacement, Release);
    }
    true
}

/// Whether a host detour owns the entry at `rva`.
pub fn host_claimed(image_offset: usize) -> bool {
    host_claim(image_offset).is_some_and(|(_, c)| !c.body.load(Acquire).is_null())
}

/// The function as it was behind the host detour at `rva` (its trampoline).
pub fn host_original(image_offset: usize) -> Option<usize> {
    host_claim(image_offset)
        .map(|(_, c)| c.original.load(Acquire))
        .filter(|&item| item != 0)
}

/// The recomp body published into the host slot at `rva`, if any.
pub fn published(image_offset: usize) -> Option<usize> {
    host_claim(image_offset)
        .map(|(i, _)| PUBLISHED[i].load(Acquire))
        .filter(|&item| item != 0)
}

/// Publishes `replacement` into the host-owned slot at `rva` and returns
/// `true`; returns `false` when no host detour owns `rva`.
pub(crate) fn publish(image_offset: usize, replacement: usize) -> bool {
    let Some((i, claim)) = host_claim(image_offset) else {
        return false;
    };
    let content = claim.body.load(Acquire);
    if content.is_null() {
        return false;
    }
    unsafe { &*content }.store(replacement, Release);
    PUBLISHED[i].store(replacement, Release);
    true
}

pub(crate) fn record_owned(image_offset: usize, stored: &[u8], replacement: usize) -> bool {
    if stored.len() > SAVED_MAX {
        return false;
    }
    let mut data_words = [0u8; SAVED_MAX];
    data_words[..stored.len()].copy_from_slice(stored);
    let slot = match owned(image_offset) {
        Some(o) => o,
        None => match OWNED.iter().find(|this_owned| {
            this_owned
                .rva
                .compare_exchange(0, image_offset, AcqRel, Acquire)
                .is_ok()
        }) {
            Some(this_owned) => this_owned,
            None => return false,
        },
    };
    for (cell, chunk) in slot.saved.iter().zip(data_words.chunks_exact(8)) {
        cell.store(
            u64::from_le_bytes(chunk.try_into().unwrap_or_default()),
            Relaxed,
        );
    }
    slot.saved_len.store(stored.len(), Relaxed);
    slot.replacement.store(replacement, Relaxed);
    slot.yielded.store(0, Release);
    true
}

/// Whether recomp currently owns the entry at `rva`, either by its own patch
/// or through a host slot it published into.
pub fn recomp_owns(image_offset: usize) -> bool {
    owned(image_offset).is_some_and(|value| value.yielded.load(Acquire) == 0)
        || published(image_offset).is_some()
}

fn yield_saved(image_offset: usize) -> Option<Vec<u8>> {
    let owned_result = owned(image_offset).filter(|item| item.yielded.load(Acquire) == 0)?;
    let mut stored: Vec<u8> = owned_result
        .saved
        .iter()
        .flat_map(|this_saved| this_saved.load(Relaxed).to_le_bytes())
        .collect();
    stored.truncate(owned_result.saved_len.load(Relaxed));
    Some(stored)
}

/// Restores the title bytes recomp overwrote at `base + rva` so a host
/// detour can be placed there; [`host_owns`] then hands the host slot the
/// replacement. Returns `false` when recomp does not own `rva`.
///
/// # Safety
/// `base + rva` is the mapped entry recomp patched and no thread runs it.
#[cfg(windows)]
pub unsafe fn yield_to_host(base: usize, image_offset: usize) -> bool {
    let Some(stored) = yield_saved(image_offset) else {
        return false;
    };
    if unsafe { super::write_code_bytes(base + image_offset, &stored) }.is_err() {
        return false;
    }
    mark_yielded(image_offset);
    true
}

/// Test-only twin of [`yield_to_host`] for plain writable memory.
///
/// # Safety
/// `at` is writable for the bytes recomp saved.
pub unsafe fn yield_into(location: usize, image_offset: usize) -> bool {
    let Some(stored) = yield_saved(image_offset) else {
        return false;
    };
    unsafe { ptr::copy_nonoverlapping(stored.as_ptr(), location as *mut u8, stored.len()) };
    mark_yielded(image_offset);
    true
}

fn mark_yielded(image_offset: usize) {
    if let Some(o) = owned(image_offset) {
        o.yielded.store(1, Release);
    }
}

/// Every entry recomp owns, by patch or by host slot, in registration order.
pub fn owned_rvas() -> Vec<usize> {
    let mut output: Vec<usize> = OWNED
        .iter()
        .filter(|owned| owned.yielded.load(Acquire) == 0)
        .map(|owned| owned.rva.load(Acquire))
        .filter(|&item| item != 0)
        .collect();
    output.extend(
        HOST.iter()
            .enumerate()
            .filter(|(index, _)| PUBLISHED[*index].load(Acquire) != 0)
            .map(|(_, c)| c.rva.load(Acquire)),
    );
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    static BODY_A: AtomicUsize = AtomicUsize::new(0);
    static BODY_B: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn host_first_then_recomp_publishes_into_the_host_slot() {
        let image_offset = 0x7f00_0010;
        BODY_A.store(0xAAAA, Release);
        assert!(host_owns(image_offset, &BODY_A));
        assert!(host_claimed(image_offset));
        assert_eq!(host_original(image_offset), Some(0xAAAA));
        assert!(!recomp_owns(image_offset));
        assert!(publish(image_offset, 0xBBBB));
        assert_eq!(BODY_A.load(Acquire), 0xBBBB);
        assert_eq!(host_original(image_offset), Some(0xAAAA));
        assert!(recomp_owns(image_offset));
        assert_eq!(
            HOST.iter()
                .filter(|host| host.rva.load(Acquire) == image_offset)
                .count(),
            1
        );
    }

    #[test]
    fn recomp_first_yields_its_bytes_and_the_host_gets_the_replacement() {
        let image_offset = 0x7f00_0020;
        let mut code = [0xe9u8, 1, 2, 3, 4, 0x90, 0x90];
        assert!(record_owned(
            image_offset,
            &[0x41, 0x57, 0x41, 0x56, 0x41],
            0xCCCC
        ));
        assert!(recomp_owns(image_offset));
        assert!(!publish(image_offset, 0xDDDD));
        assert!(unsafe { yield_into(code.as_mut_ptr() as usize, image_offset) });
        assert_eq!(code[..5], [0x41, 0x57, 0x41, 0x56, 0x41]);
        assert!(!recomp_owns(image_offset));
        BODY_B.store(0x1111, Release);
        assert!(host_owns(image_offset, &BODY_B));
        assert_eq!(BODY_B.load(Acquire), 0xCCCC);
        assert_eq!(host_original(image_offset), Some(0x1111));
        assert!(recomp_owns(image_offset));
        assert!(!unsafe { yield_into(code.as_mut_ptr() as usize, image_offset) });
    }

    #[test]
    fn unclaimed_entries_are_neither_published_nor_yielded() {
        assert!(!publish(0x7f00_0030, 1));
        assert!(!host_claimed(0x7f00_0030));
        assert!(!host_owns(0, &BODY_A));
        let mut code = [0u8; 5];
        assert!(!unsafe { yield_into(code.as_mut_ptr() as usize, 0x7f00_0030) });
        assert_eq!(code, [0; 5]);
    }

    #[test]
    fn a_longer_patch_gives_back_every_byte_it_overwrote() {
        let image_offset = 0x7f00_0040;
        let title: Vec<u8> = (0x40..0x51).collect();
        let mut code = [0xccu8; 20];
        assert!(record_owned(image_offset, &title, 0xEEEE));
        assert!(!record_owned(0x7f00_0050, &[0u8; 25], 0xEEEE));
        assert!(unsafe { yield_into(code.as_mut_ptr() as usize, image_offset) });
        assert_eq!(code[..title.len()], title[..]);
        assert_eq!(code[title.len()..], [0xcc; 3]);
    }
}
