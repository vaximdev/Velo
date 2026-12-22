//! Memory in pages of 2 MiB, which cost the processor far fewer address lookups than pages of
//! 4 KiB. `VELO_LARGE_PAGES` asks for them (`0`, `auto` or `1`; `0` is the default).
//!
//! What Windows demands of such memory shapes this module:
//!
//! - The account needs the right to lock pages ([`privilege`]). Few have it and Wine does not, so
//!   every allocation can fall back to small pages.
//! - It is reserved and committed in one call, in whole large pages, and cannot be write-watched,
//!   replace a placeholder or be given back in parts. [`can_use_large_pages_for_virtual_alloc`]
//!   refuses such uses. The title's watched arenas therefore stay on small pages.
//!
//! [`buffer`] is a buffer for the host, [`guest`] is about memory of the title.

mod buffer;
mod guest;
mod privilege;

use crate::switch;
use std::env;
use std::ffi::OsStr;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub use buffer::VirtualBuffer;
pub use guest::GuestPageFallback;
#[cfg(windows)]
pub use guest::{log_guest_startup, record_guest_commit, try_guest_slab};
pub use privilege::{PrivilegeProbe, classify_privilege_outcome, enable_lock_memory_privilege};

pub const ENV: &str = "VELO_LARGE_PAGES";

/// The name of the optimization in `VELO_OPT_ACTIVE`, which means `auto` where [`ENV`] is unset.
pub const OPT_ID: &str = "W7-MIMALLOC-LARGEPAGES";

/// The size of a large page on x86-64.
pub const DEFAULT_LARGE_PAGE_BYTES: usize = 2 << 20;
pub const NORMAL_PAGE_BYTES: usize = 4 << 10;

// The values Win32 gives these, for the platforms that lack it too.
pub const MEM_COMMIT_FLAG: u32 = 0x1000;
pub const MEM_RESERVE_FLAG: u32 = 0x2000;
pub const MEM_RESERVE_PLACEHOLDER_FLAG: u32 = 0x4_0000;
pub const MEM_WRITE_WATCH_FLAG: u32 = 0x20_0000;
pub const MEM_LARGE_PAGES_FLAG: u32 = 0x2000_0000;
/// The error of a token that lacks a right it was asked to turn on.
pub const ERROR_NOT_ALL_ASSIGNED_CODE: u32 = 1300;

const ON_WORDS: [&str; 4] = ["1", "on", "true", "yes"];

fn is_on(data_word: &str) -> bool {
    ON_WORDS
        .iter()
        .any(|on_word| on_word.eq_ignore_ascii_case(data_word))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LargePageMode {
    /// Large pages are not even asked for.
    #[default]
    Off,
    /// They are used if they can be had.
    Auto,
    /// The same, with a warning if they cannot.
    On,
}

/// Reads the value of [`ENV`]. Unset or blank, it is `auto` if the optimization is on. A word it
/// does not know is reported and turns large pages off.
pub fn parse_mode(value: Option<&OsStr>, optimization_on: bool) -> LargePageMode {
    const WORDS: [&str; 9] = ["0", "off", "false", "no", "auto", "1", "on", "true", "yes"];
    let blank = value.is_none_or(|value| value.to_string_lossy().trim().is_empty());
    if blank {
        return if optimization_on {
            LargePageMode::Auto
        } else {
            LargePageMode::Off
        };
    }
    match switch::word_in(ENV, value, &WORDS) {
        Some("auto") => LargePageMode::Auto,
        Some(data_word) if is_on(data_word) => LargePageMode::On,
        _ => LargePageMode::Off,
    }
}

/// Whether the list in `VELO_OPT_ACTIVE` has the optimization, alone or with a word that means on.
fn listed(contents: &str) -> bool {
    contents.split(',').any(|record| {
        let mut pieces = record.trim().splitn(2, '=');
        pieces.next() == Some(OPT_ID) && pieces.next().is_none_or(|value| is_on(value.trim()))
    })
}

fn is_large_page_size(raw_bytes: usize) -> bool {
    raw_bytes >= DEFAULT_LARGE_PAGE_BYTES && raw_bytes.is_power_of_two()
}

/// Rounds up to whole pages of `page` bytes. `None` for no bytes, a size no large page has, or a
/// result that does not fit.
#[inline]
pub const fn round_up_large_page(raw_bytes: usize, page: usize) -> Option<usize> {
    if raw_bytes == 0 || page < DEFAULT_LARGE_PAGE_BYTES || !page.is_power_of_two() {
        None
    } else {
        raw_bytes.checked_next_multiple_of(page)
    }
}

/// Whether memory allocated as `alloc_type` may use large pages. `partial_decommit` says that parts
/// of it will be given back, which large pages do not allow.
#[inline]
pub const fn can_use_large_pages_for_virtual_alloc(
    allocation_type: u32,
    partial_decommit: bool,
) -> bool {
    const REQUIRED: u32 = MEM_RESERVE_FLAG | MEM_COMMIT_FLAG;
    const FORBIDDEN: u32 = MEM_WRITE_WATCH_FLAG | MEM_RESERVE_PLACEHOLDER_FLAG;
    !partial_decommit && allocation_type & (REQUIRED | FORBIDDEN) == REQUIRED
}

/// What came of [`ENV`] in this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LargePagesStatus {
    pub mode: LargePageMode,
    pub large_page_min_bytes: usize,
    pub privilege_granted: bool,
    /// The Win32 error if the right was not granted.
    pub last_error: u32,
}

impl LargePagesStatus {
    #[inline]
    pub const fn active(&self) -> bool {
        !matches!(self.mode, LargePageMode::Off)
            && self.privilege_granted
            && self.large_page_min_bytes >= DEFAULT_LARGE_PAGE_BYTES
    }
}

/// Finds out whether large pages can be used, and logs it. Call after the log is open.
pub fn init() -> LargePagesStatus {
    status()
}

pub fn status() -> LargePagesStatus {
    static STATUS: OnceLock<LargePagesStatus> = OnceLock::new();
    *STATUS.get_or_init(|| {
        let variable = |name| env::var(name).ok();
        let optimization_on = variable("VELO_OPT_ACTIVE").is_some_and(|list| listed(&list))
            || variable(OPT_ID).is_some_and(|value| is_on(value.trim()));
        let chosen_mode = parse_mode(env::var_os(ENV).as_deref(), optimization_on);
        let status = resolve(chosen_mode);
        report(&status);
        status
    })
}

fn resolve(chosen_mode: LargePageMode) -> LargePagesStatus {
    let probe = if chosen_mode == LargePageMode::Off {
        PrivilegeProbe::NONE
    } else {
        enable_lock_memory_privilege()
    };
    LargePagesStatus {
        mode: chosen_mode,
        large_page_min_bytes: probe.large_page_min_bytes,
        privilege_granted: probe.privilege_granted,
        last_error: probe.last_error,
    }
}

fn report(status: &LargePagesStatus) {
    let &LargePagesStatus {
        mode,
        large_page_min_bytes,
        last_error,
        ..
    } = status;
    match mode {
        LargePageMode::Off => tracing::info!(
            mode = "off",
            "large pages: disabled (VELO_LARGE_PAGES=0 default)"
        ),
        _ if status.active() => tracing::info!(
            ?mode,
            large_page_kib = large_page_min_bytes >> 10,
            "large pages: 2 MiB MEM_LARGE_PAGES active (SeLockMemoryPrivilege enabled)"
        ),
        LargePageMode::On => tracing::warn!(
            ?mode,
            large_page_min_bytes,
            last_error,
            "large pages: SeLockMemoryPrivilege or 2 MiB support unavailable; falling back cleanly to 4 KiB pages"
        ),
        LargePageMode::Auto => tracing::info!(
            ?mode,
            large_page_min_bytes,
            last_error,
            "large pages: auto probe found no SeLockMemoryPrivilege; using normal 4 KiB pages"
        ),
    }
}

#[inline]
pub fn is_active() -> bool {
    status().active()
}

/// Allocations for the host since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LargePageStats {
    pub large_alloc_ok: u64,
    pub large_alloc_bytes: u64,
    /// Buffers that asked for large pages and got small ones.
    pub fallback_4k_count: u64,
}

static ALLOCATED: AtomicU64 = AtomicU64::new(0);
static ALLOCATED_BYTES: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);

pub fn stats() -> LargePageStats {
    LargePageStats {
        large_alloc_ok: ALLOCATED.load(Relaxed),
        large_alloc_bytes: ALLOCATED_BYTES.load(Relaxed),
        fallback_4k_count: FELL_BACK.load(Relaxed),
    }
}

/// At least `min_bytes` in large pages, with the size it got, if they are active and `min_bytes`
/// fills one. Give it back with [`free_virtual_alloc_large`].
pub fn try_virtual_alloc_large(minimum_bytes: usize) -> Option<(NonNull<u8>, usize)> {
    let status = status();
    if !status.active() || minimum_bytes < status.large_page_min_bytes {
        return None;
    }
    allocate_counted(minimum_bytes, status.large_page_min_bytes)
}

fn allocate_counted(raw_bytes: usize, page: usize) -> Option<(NonNull<u8>, usize)> {
    let raw_bytes = round_up_large_page(raw_bytes, page)?;
    let memory = sys::allocate(raw_bytes, true)?;
    ALLOCATED.fetch_add(1, Relaxed);
    ALLOCATED_BYTES.fetch_add(raw_bytes as u64, Relaxed);
    Some((memory, raw_bytes))
}

/// Gives back memory in large pages.
///
/// # Safety
/// `memory` must come from [`try_virtual_alloc_large`] or [`try_guest_slab`] and is not used again.
pub unsafe fn free_virtual_alloc_large(memory: NonNull<u8>) {
    // SAFETY: by the contract above. The size matters only where there are no large pages, and there
    // neither function returns memory.
    unsafe { sys::release(memory, 0) }
}

#[cfg(windows)]
mod sys {
    use std::ptr::{NonNull, null};

    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_LARGE_PAGES, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
        VirtualFree,
    };

    /// Zeroed memory of whole pages.
    pub fn allocate(raw_bytes: usize, large: bool) -> Option<NonNull<u8>> {
        let pages = if large { MEM_LARGE_PAGES } else { 0 };
        // SAFETY: a new allocation at an address Windows picks. It fails with null.
        let memory = unsafe {
            VirtualAlloc(
                null(),
                raw_bytes,
                MEM_RESERVE | MEM_COMMIT | pages,
                PAGE_READWRITE,
            )
        };
        NonNull::new(memory.cast())
    }

    /// # Safety
    /// `memory` must come from [`allocate`] and is not used again.
    pub unsafe fn release(memory: NonNull<u8>, _bytes: usize) {
        // SAFETY: by the contract above. A release of the whole takes no size.
        unsafe { VirtualFree(memory.as_ptr().cast(), 0, MEM_RELEASE) };
    }
}

#[cfg(not(windows))]
mod sys {
    use std::alloc::{Layout, alloc_zeroed, dealloc};
    use std::ptr::NonNull;

    fn layout(raw_bytes: usize) -> Option<Layout> {
        Layout::from_size_align(raw_bytes, super::NORMAL_PAGE_BYTES).ok()
    }

    /// Zeroed memory of whole pages. There are no large ones here.
    pub fn allocate(raw_bytes: usize, large: bool) -> Option<NonNull<u8>> {
        let layout = layout(raw_bytes).filter(|layout| !large && layout.size() > 0)?;
        // SAFETY: the size is not zero.
        NonNull::new(unsafe { alloc_zeroed(layout) })
    }

    /// # Safety
    /// `memory` must come from [`allocate`] with the same size and is not used again.
    pub unsafe fn release(memory: NonNull<u8>, raw_bytes: usize) {
        if let Some(layout) = layout(raw_bytes).filter(|layout| layout.size() > 0) {
            // SAFETY: by the contract above.
            unsafe { dealloc(memory.as_ptr(), layout) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: usize = DEFAULT_LARGE_PAGE_BYTES;

    #[test]
    fn the_variable_decides_and_the_optimization_stands_in_for_it() {
        let parse = |value: &str, enabled| parse_mode(Some(OsStr::new(value)), enabled);
        assert_eq!(parse_mode(None, false), LargePageMode::Off);
        assert_eq!(parse_mode(None, true), LargePageMode::Auto);
        assert_eq!(parse("   ", true), LargePageMode::Auto);
        for off in ["0", "off", "OFF", "false", "No", " 0\r"] {
            assert_eq!(parse(off, true), LargePageMode::Off, "{off:?}");
        }
        for auto in ["auto", "AUTO", " Auto "] {
            assert_eq!(parse(auto, false), LargePageMode::Auto, "{auto:?}");
        }
        for enabled in ["1", "on", "TRUE", "yes", " 1 "] {
            assert_eq!(parse(enabled, false), LargePageMode::On, "{enabled:?}");
        }
        for unknown in ["2", "huge", "disabled", "1g"] {
            assert_eq!(parse(unknown, true), LargePageMode::Off, "{unknown:?}");
        }
    }

    #[test]
    fn the_optimization_is_found_in_its_list() {
        for enabled in [
            "W7-MIMALLOC-LARGEPAGES",
            "W5-LOCK-SHARD=1, W7-MIMALLOC-LARGEPAGES=1",
            "W7-MIMALLOC-LARGEPAGES= Yes ",
        ] {
            assert!(listed(enabled), "{enabled:?}");
        }
        for off in [
            "",
            "W5-LOCK-SHARD=1,W7-MIMALLOC-LARGEPAGES=0",
            "W7-MIMALLOC-LARGEPAGES2",
            "W7-MIMALLOC-LARGEPAGES=",
        ] {
            assert!(!listed(off), "{off:?}");
        }
    }

    #[test]
    fn sizes_round_up_to_whole_pages() {
        for (raw_bytes, page, rounded) in [
            (0, PAGE, None),
            (1, PAGE, Some(PAGE)),
            (PAGE, PAGE, Some(PAGE)),
            (PAGE + 1, PAGE, Some(2 * PAGE)),
            (63 << 20, PAGE, Some(64 << 20)),
            (1, 4096, None),
            (1, 3 << 20, None),
            (usize::MAX, PAGE, None),
        ] {
            assert_eq!(
                round_up_large_page(raw_bytes, page),
                rounded,
                "{raw_bytes} {page}"
            );
        }
    }

    #[test]
    fn only_whole_plain_allocations_may_use_large_pages() {
        const WHOLE: u32 = MEM_RESERVE_FLAG | MEM_COMMIT_FLAG;
        assert!(can_use_large_pages_for_virtual_alloc(WHOLE, false));
        assert!(!can_use_large_pages_for_virtual_alloc(WHOLE, true));
        for rejected in [
            WHOLE | MEM_WRITE_WATCH_FLAG,
            WHOLE | MEM_RESERVE_PLACEHOLDER_FLAG,
            MEM_RESERVE_FLAG | MEM_WRITE_WATCH_FLAG,
            MEM_RESERVE_FLAG,
            MEM_COMMIT_FLAG,
        ] {
            assert!(!can_use_large_pages_for_virtual_alloc(rejected, false));
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_flags_are_those_of_windows() {
        use windows_sys::Win32::System::Memory as win;
        assert_eq!(MEM_COMMIT_FLAG, win::MEM_COMMIT);
        assert_eq!(MEM_RESERVE_FLAG, win::MEM_RESERVE);
        assert_eq!(MEM_RESERVE_PLACEHOLDER_FLAG, win::MEM_RESERVE_PLACEHOLDER);
        assert_eq!(MEM_LARGE_PAGES_FLAG, win::MEM_LARGE_PAGES);
    }
}
