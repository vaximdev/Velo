//! `insertq` done natively: where it first faults, the instruction becomes a
//! call to a thunk of SSE2 code that does its work, so it no longer raises
//! an exception at every execution.
//!
//! The title runs `insertq` (SSE4a, the console's processor has it) in code
//! that runs every frame: on a host without SSE4a each execution was an
//! illegal-instruction exception, thousands a second, each microseconds
//! long. The immediate form is 6 or 7 bytes, so a 5-byte `call rel32` and a
//! NOP fit in its own bytes: no other instruction changes, and nothing can
//! jump into the middle of the replacement that could not before.
//!
//! A site is patched where it faults, never found by scanning: the fault's
//! address is an instruction the processor ran, where a scan would have to
//! trust bytes or unwind data to find instruction starts (the title's
//! `.pdata` does not cover all of its `insertq`s). The bytes change in one
//! compare-exchange of the aligned 8 or 16 bytes holding them, so another
//! thread running the code sees the old instruction or the call, never a
//! mix; a thread that faulted on the old one and then reads the call resumes
//! at the same address ([`resumes`]). A site whose bytes no compare-exchange
//! covers, or anything else that fails, stays emulated, as before.
//!
//! Each thunk is a function with unwind data ([`Layout`]), so a stack walk
//! (an exception, a profiler, a crash report) inside one finds the title's
//! frame. `VELO_PATCH_INSERTQ=0` emulates every execution instead.

/// The switch that turns the patch off.
const SWITCH: &str = "VELO_PATCH_INSERTQ";

/// Bytes of a thunk page one thunk, its constant and its unwind data take.
const SLOT: usize = 128;

/// Sites remembered (patched or refused); past this, sites stay emulated.
const SITES: usize = 64;

/// The prolog: `lea rsp, [rsp - 16]`, which moves the stack pointer
/// without touching the flags.
const PROLOG: [u8; 5] = [0x48, 0x8D, 0x64, 0x24, 0xF0];
/// `lea rsp, [rsp + 16]`.
const EPILOG: [u8; 5] = [0x48, 0x8D, 0x64, 0x24, 0x10];

/// Where a thunk's parts sit in its slot, from the slot's start (aligned to
/// 16, as the constant must be for `pand`). The slot ends with room for its
/// two RUNTIME_FUNCTION entries, written when it is placed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Layout {
    /// The slot's bytes: code, constant, unwind data.
    bytes: Vec<u8>,
    /// The `ret`, the last byte of code: the first function ends there, a
    /// second (no unwind codes: the return address is at the stack pointer
    /// again) covers it.
    ret: usize,
    /// The unwind data of the code before `ret` (16 bytes allocated by its
    /// 5-byte prolog), and of the `ret`.
    unwind: usize,
    unwind_ret: usize,
    /// The two 12-byte RUNTIME_FUNCTION entries.
    functions: usize,
}

/// The slot of the thunk for `insertq xmm<dst>, xmm<src>, len, index`:
/// called in place of it, it leaves `dst` as [`super::insertq`] and the
/// emulator do (the field replaced, the high quadword zeroed) and every
/// other register and the flags as they were. Its scratch XMM register is
/// kept in the 16 bytes its prolog takes off the stack. None for a field
/// that runs past bit 63 (the emulator drops its high bits; such sites stay
/// emulated).
fn layout(target: usize, source: usize, length: u8, index: u8) -> Option<Layout> {
    let length = match length & 63 {
        0 => 64u32,
        n => u32::from(n),
    };
    let index = u32::from(index & 63);
    if target > 15 || source > 15 || length + index > 64 {
        return None;
    }
    let scratch = (0..16u8).find(|&this_index| {
        usize::from(this_index) != target && usize::from(this_index) != source
    })?;
    let (d, s, origin) = (target as u8, scratch, source as u8);
    // `prefix [REX] 0F op ModRM`, with `reg` in ModRM.reg and `rm` in ModRM.rm.
    let sse =
        |code: &mut Vec<u8>, prefix: u8, operation: u8, register: u8, rm: u8, chosen_mode: u8| {
            code.push(prefix);
            let rex = 0x40 | (register >> 3) << 2 | rm >> 3;
            if rex != 0x40 {
                code.push(rex);
            }
            code.extend_from_slice(&[
                0x0F,
                operation,
                chosen_mode | (register & 7) << 3 | (rm & 7),
            ]);
        };
    let mut code = Vec::with_capacity(SLOT);
    code.extend_from_slice(&PROLOG);
    // movdqu [rsp], xmm<s>
    sse(&mut code, 0xF3, 0x7F, s, 4, 0x00);
    code.push(0x24);
    // xmm<s> = src's low `len` bits at `index`, nothing else:
    // movdqa xmm<s>, xmm<src>; psllq xmm<s>, 64 - len; psrlq xmm<s>, 64 - len - index; movq xmm<s>, xmm<s>
    sse(&mut code, 0x66, 0x6F, s, origin, 0xC0);
    sse(&mut code, 0x66, 0x73, 6, s, 0xC0);
    code.push((64 - length) as u8);
    sse(&mut code, 0x66, 0x73, 2, s, 0xC0);
    code.push((64 - length - index) as u8);
    sse(&mut code, 0xF3, 0x7E, s, s, 0xC0);
    // pand xmm<dst>, [rip + keep]; por xmm<dst>, xmm<s>
    sse(&mut code, 0x66, 0xDB, d, 5, 0x00);
    let keep_disp = code.len();
    code.extend_from_slice(&[0; 4]);
    sse(&mut code, 0x66, 0xEB, d, s, 0xC0);
    // movdqu xmm<s>, [rsp]
    sse(&mut code, 0xF3, 0x6F, s, 4, 0x00);
    code.push(0x24);
    code.extend_from_slice(&EPILOG);
    let result = code.len();
    code.push(0xC3);
    // keep: the bits of dst outside the field; its high quadword is cleared.
    code.resize(code.len().next_multiple_of(16), 0xCC);
    let keep = code.len();
    let field = if length == 64 {
        u64::MAX
    } else {
        ((1u64 << length) - 1) << index
    };
    code.extend_from_slice(&(!field).to_le_bytes());
    code.extend_from_slice(&0u64.to_le_bytes());
    let disp = (keep - (keep_disp + 4)) as i32;
    code[keep_disp..keep_disp + 4].copy_from_slice(&disp.to_le_bytes());
    // UNWIND_INFO, version 1: the prolog allocates 16 bytes (UWOP_ALLOC_SMALL,
    // (16 - 8) / 8 = 1, at the prolog's end); the codes are padded to an even count.
    let unwind = code.len();
    code.extend_from_slice(&[
        0x01,
        PROLOG.len() as u8,
        1,
        0,
        PROLOG.len() as u8,
        0x12,
        0,
        0,
    ]);
    // The ret's: nothing to undo.
    let unwind_result = code.len();
    code.extend_from_slice(&[0x01, 0, 0, 0]);
    let functions = code.len();
    (functions + 2 * 12 <= SLOT).then_some(Layout {
        bytes: code,
        ret: result,
        unwind,
        unwind_ret: unwind_result,
        functions,
    })
}

/// The bytes a site of `n` bytes becomes: `call rel32` to the thunk, then a
/// NOP over the rest, where the thunk returns.
fn site_bytes(relative: i32, number: usize) -> Option<[u8; 8]> {
    let mut updated = [0u8; 8];
    updated[0] = 0xE8;
    updated[1..5].copy_from_slice(&relative.to_le_bytes());
    match number {
        6 => updated[5] = 0x90,
        7 => updated[5..7].copy_from_slice(&[0x66, 0x90]),
        _ => return None,
    }
    Some(updated)
}

/// The naturally aligned 8 or 16 bytes holding `n` bytes at `at`: `(start,
/// width)`. None when they cross a 16-byte boundary.
fn span(location: u64, number: usize) -> Option<(u64, usize)> {
    [8usize, 16].into_iter().find_map(|width| {
        let begin = location & !(width as u64 - 1);
        (location + number as u64 <= begin + width as u64).then_some((begin, width))
    })
}

#[cfg(windows)]
pub(super) use host::{configure, patch, resumes};

#[cfg(windows)]
mod host {
    use super::super::REPLACING;
    use super::{Layout, SITES, SLOT, SWITCH, layout, site_bytes, span};
    use crate::tls;
    use std::arch::x86_64;
    use std::env;
    use std::mem;
    use std::ptr;
    use std::sync::atomic::{
        AtomicBool, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    };
    use velo_core::switch;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        FlushInstructionCache, IMAGE_RUNTIME_FUNCTION_ENTRY, IMAGE_RUNTIME_FUNCTION_ENTRY_0,
        RtlAddFunctionTable,
    };
    use windows_sys::Win32::System::Memory::{
        MEM_IMAGE, MEM_RELEASE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
        PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, VirtualFree, VirtualProtect, VirtualQuery,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// Current thunk page and the bytes taken from it (mutated only while
    /// `REPLACING` is held).
    pub(super) struct Pool {
        pub(super) page: AtomicU64,
        pub(super) used: AtomicU64,
    }

    impl Pool {
        pub(super) const fn new() -> Self {
            Self {
                page: AtomicU64::new(0),
                used: AtomicU64::new(0),
            }
        }

        /// Writes `slot` into a thunk page within `rel32` reach of `at`, and
        /// registers its two functions' unwind data. Returns the thunk's address.
        ///
        /// # Safety
        /// The caller serializes mutations to this pool (e.g. holds `REPLACING`).
        pub(super) unsafe fn place(
            &self,
            location: u64,
            slot: &Layout,
        ) -> Result<u64, &'static str> {
            let reach = |page: u64| page.abs_diff(location) < (1u64 << 31) - 4096;
            let mut page = self.page.load(Relaxed);
            let mut consumed = self.used.load(Relaxed) as usize;
            let fresh_page = page == 0 || !reach(page) || consumed + SLOT > 4096;
            if fresh_page {
                let renewed = tls::near_block(location as usize & !0xFFFF, 0x1_0000, 4096)
                    .map_err(|_| "no free page near it")?;
                page = renewed as u64;
                consumed = 0;
            }
            let thunk = page + consumed as u64;
            let image_offset = |displacement: usize| (thunk - page) as u32 + displacement as u32;
            let record =
                |begin: usize, finish: usize, unwind: usize| IMAGE_RUNTIME_FUNCTION_ENTRY {
                    BeginAddress: image_offset(begin),
                    EndAddress: image_offset(finish),
                    Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 {
                        UnwindInfoAddress: image_offset(unwind),
                    },
                };
            let table = [
                record(0, slot.ret, slot.unwind),
                record(slot.ret, slot.ret + 1, slot.unwind_ret),
            ];
            // The entries live in the slot, as long as the code they describe
            // (the page is never freed: the title calls into it to the end).
            let functions = (thunk + slot.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY;
            let mut was = 0;
            // SAFETY: our page; the slot from `used` on is unused, and
            // `functions` is 4-aligned within it. Existing pages already hold
            // live thunks that other threads may be executing, so keep execute
            // permission while writing (`PAGE_EXECUTE_READWRITE`); fresh pages
            // from `near_block` are already `PAGE_READWRITE` and unreachable.
            unsafe {
                if !fresh_page
                    && VirtualProtect(page as _, 4096, PAGE_EXECUTE_READWRITE, &mut was) == 0
                {
                    return Err("its thunk page cannot be written");
                }
                ptr::copy_nonoverlapping(slot.bytes.as_ptr(), thunk as *mut u8, slot.bytes.len());
                ptr::copy_nonoverlapping(table.as_ptr(), functions, 2);
                if VirtualProtect(page as _, 4096, PAGE_EXECUTE_READ, &mut was) == 0 && fresh_page {
                    VirtualFree(page as _, 0, MEM_RELEASE);
                    return Err("its thunk page cannot be made executable");
                }
                FlushInstructionCache(GetCurrentProcess(), thunk as _, SLOT);
            }
            if fresh_page {
                self.page.store(page, Relaxed);
            }
            self.used.store((consumed + SLOT) as u64, Relaxed);
            // SAFETY: the entries stay in the page, which holds their code.
            if !unsafe { RtlAddFunctionTable(functions, 2, page) } {
                return Err("its unwind data was refused");
            }
            Ok(thunk)
        }
    }

    pub(super) struct State<'a> {
        pub(super) pool: &'a Pool,
        pub(super) tried: &'a [AtomicU64],
    }

    /// Whether sites are patched (read once, before the title runs).
    static ON: AtomicBool = AtomicBool::new(false);
    /// Sites tried: the address shifted left by one, the low bit set when
    /// its bytes are (being) replaced by the call; 0 when free.
    static TRIED: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
    /// The thunk page in use, and the bytes of it taken (only the thread
    /// holding `REPLACING` touches them).
    static POOL: Pool = Pool::new();

    /// Reads [`SWITCH`] once: on unless it says off.
    pub(in super::super) fn configure() {
        let enabled = env::var_os(SWITCH).is_none() || switch::on(SWITCH);
        ON.store(enabled, Relaxed);
    }

    pub(super) fn tried_in(table: &[AtomicU64], location: u64) -> Option<bool> {
        if location == 0 {
            return None;
        }
        table
            .iter()
            .map(|this_table| this_table.load(Acquire))
            .find(|&item| item != 0 && item >> 1 == location)
            .map(|item| item & 1 == 1)
    }

    pub(super) fn has_free_slot_in(table: &[AtomicU64]) -> bool {
        table.iter().any(|this_table| this_table.load(Acquire) == 0)
    }

    /// Records `at`'s outcome, updating an existing entry in place so a
    /// rolled-back site never claims a second slot. Caller holds `REPLACING`.
    pub(super) fn remember_in(table: &[AtomicU64], location: u64, patched: bool) -> bool {
        if location == 0 {
            return false;
        }
        let value = location << 1 | u64::from(patched);
        let mut free: Option<&AtomicU64> = None;
        for slot in table {
            let current = slot.load(Acquire);
            if current == 0 {
                if free.is_none() {
                    free = Some(slot);
                }
            } else if current >> 1 == location {
                slot.store(value, Release);
                return true;
            }
        }
        let Some(slot) = free else {
            return false;
        };
        slot.store(value, Release);
        true
    }

    pub(super) fn forget_patch_in(table: &[AtomicU64], location: u64) {
        if location == 0 {
            return;
        }
        for item in table {
            let _ = item.compare_exchange(location << 1 | 1, location << 1, Release, Relaxed);
        }
    }

    /// Whether the undecodable instruction at `at` is a site this module
    /// patched: a thread that faulted on its `insertq` and read the bytes
    /// after they changed runs the call by resuming there.
    pub(in super::super) fn resumes(location: u64) -> bool {
        ON.load(Relaxed) && tried_in(&TRIED, location) == Some(true)
    }

    /// Replaces the `insertq xmm<dst>, xmm<src>, len, index` at `at`, ending
    /// at `next`, with a call to its thunk ([`layout`]). Tried once per site.
    ///
    /// # Safety
    /// `at` is the address of an instruction the processor ran, `next` the
    /// address after it.
    pub(in super::super) unsafe fn patch(
        at: u64,
        following: u64,
        target: usize,
        source: usize,
        length: u8,
        index: u8,
    ) {
        if !ON.load(Relaxed) || tried_in(&TRIED, at).is_some() || !has_free_slot_in(&TRIED) {
            return;
        }
        if REPLACING.swap(true, Acquire) {
            return;
        }
        if tried_in(&TRIED, at).is_none() && has_free_slot_in(&TRIED) {
            let current_state = State {
                pool: &POOL,
                tried: &TRIED,
            };
            // SAFETY: forwarded from the caller; this thread holds `REPLACING`.
            match unsafe {
                replace_with(&current_state, at, following, target, source, length, index)
            } {
                Ok(()) => tracing::debug!(
                    at = format_args!("{at:#x}"),
                    "console instruction: insertq calls a native thunk"
                ),
                Err(why) => {
                    remember_in(&TRIED, at, false);
                    tracing::debug!(
                        at = format_args!("{at:#x}"),
                        "console instruction: insertq left to emulation: {why}"
                    );
                }
            }
        }
        REPLACING.store(false, Release);
    }

    /// [`patch`]'s work against explicit pool/table state, `REPLACING` held.
    pub(super) unsafe fn replace_with(
        current_state: &State<'_>,
        location: u64,
        following: u64,
        target: usize,
        source: usize,
        length: u8,
        index: u8,
    ) -> Result<(), &'static str> {
        let n = following.wrapping_sub(location) as usize;
        if !matches!(n, 6 | 7) {
            return Err("not 6 or 7 bytes");
        }
        let (begin, width) = span(location, n).ok_or("its bytes cross a 16-byte boundary")?;
        if width == 16 && !std::arch::is_x86_feature_detected!("cmpxchg16b") {
            return Err("no 16-byte compare-exchange");
        }
        if !in_image_code(location) {
            return Err("not code of a mapped image");
        }
        let slot = layout(target, source, length, index).ok_or("a field past bit 63")?;
        if !has_free_slot_in(current_state.tried) {
            return Err("no slot left to remember it");
        }
        // SAFETY: this thread holds `REPLACING`.
        let thunk = unsafe { current_state.pool.place(location, &slot) }?;
        let relative = i32::try_from(thunk as i64 - (location as i64 + 5))
            .map_err(|_| "its thunk out of reach")?;
        let updated = site_bytes(relative, n).ok_or("not 6 or 7 bytes")?;
        let mut previous = [0u8; 8];
        // SAFETY: the instruction's bytes, which the processor fetched.
        unsafe { ptr::copy_nonoverlapping(location as *const u8, previous.as_mut_ptr(), n) };
        // Remembered before the bytes change, so that a thread reading them
        // after resumes ([`resumes`]).
        if !remember_in(current_state.tried, location, true) {
            return Err("no slot left to remember it");
        }
        // SAFETY: `start..start + width` holds the site, in an image's code.
        let stored = unsafe {
            exchange(
                begin,
                width,
                (location - begin) as usize,
                &previous[..n],
                &updated[..n],
            )
        };
        if stored.is_err() {
            forget_patch_in(current_state.tried, location);
        }
        stored
    }

    fn in_image_code(location: u64) -> bool {
        // SAFETY: MEMORY_BASIC_INFORMATION is plain data.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
        // SAFETY: `info` is a writable MEMORY_BASIC_INFORMATION.
        let actual = unsafe {
            VirtualQuery(
                location as *const _,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        actual != 0
            && info.Type == MEM_IMAGE
            && matches!(
                info.Protect & 0xFF,
                PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
            )
    }

    /// Replaces `old` with `new` at `offset` in the aligned `width` bytes at
    /// `start`, in one compare-exchange.
    ///
    /// # Safety
    /// `start..start + width` is code of the process.
    unsafe fn exchange(
        begin: u64,
        width: usize,
        displacement: usize,
        previous: &[u8],
        updated: &[u8],
    ) -> Result<(), &'static str> {
        use std::sync::atomic::Ordering::SeqCst;
        let data_word = begin as *mut u8;
        let mut was = 0;
        // SAFETY: code of the process (whole pages are protected).
        if unsafe { VirtualProtect(data_word.cast(), width, PAGE_EXECUTE_READWRITE, &mut was) } == 0
        {
            return Err("its protection cannot be changed");
        }
        let swap = |current_time: u128, following: u128| -> u128 {
            if width == 8 {
                // SAFETY: aligned, mapped and now writable.
                let cell = unsafe { AtomicU64::from_ptr(data_word.cast()) };
                u128::from(
                    cell.compare_exchange(current_time as u64, following as u64, SeqCst, SeqCst)
                        .unwrap_or_else(|error| error),
                )
            } else {
                // SAFETY: as above, aligned to 16.
                unsafe {
                    x86_64::cmpxchg16b(data_word.cast(), current_time, following, SeqCst, SeqCst)
                }
            }
        };
        // Exchanging 0 for 0 reads the span whole.
        let current_time = swap(0, 0);
        let mut raw_bytes = current_time.to_le_bytes();
        let result = if raw_bytes[displacement..displacement + previous.len()] != *previous {
            Err("its bytes are not the instruction's")
        } else {
            raw_bytes[displacement..displacement + updated.len()].copy_from_slice(updated);
            if swap(current_time, u128::from_le_bytes(raw_bytes)) == current_time {
                Ok(())
            } else {
                Err("its bytes changed meanwhile")
            }
        };
        // SAFETY: restoring the protection found; flushing what changed.
        unsafe {
            VirtualProtect(data_word.cast(), width, was, &mut was);
            FlushInstructionCache(GetCurrentProcess(), data_word.cast(), width);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{EPILOG, PROLOG, SLOT, layout, site_bytes, span};

    #[test]
    fn a_site_becomes_a_call_and_a_nop_of_its_length() {
        assert_eq!(
            site_bytes(0x1234, 6),
            Some([0xE8, 0x34, 0x12, 0, 0, 0x90, 0, 0])
        );
        assert_eq!(
            site_bytes(-5, 7),
            Some([0xE8, 0xFB, 0xFF, 0xFF, 0xFF, 0x66, 0x90, 0])
        );
        assert_eq!(site_bytes(0, 5), None);
        assert_eq!(site_bytes(0, 8), None);
    }

    #[test]
    fn a_span_holds_the_site_or_there_is_none() {
        assert_eq!(span(0x1000, 7), Some((0x1000, 8)));
        assert_eq!(span(0x1003, 6), Some((0x1000, 16)));
        assert_eq!(span(0x1006, 6), Some((0x1000, 16)));
        assert_eq!(span(0x100A, 6), Some((0x1008, 8)));
        assert_eq!(span(0x100B, 6), None);
    }

    #[test]
    fn fields_past_bit_63_are_left_to_emulation() {
        assert!(layout(1, 2, 16, 56).is_none());
        assert!(layout(1, 2, 0, 1).is_none());
        assert!(layout(1, 2, 0, 0).is_some());
        assert!(layout(16, 2, 8, 0).is_none());
    }

    /// The unwind data says what the thunk does to the stack: 16 bytes
    /// allocated by a 5-byte prolog, nothing at the `ret`.
    #[test]
    fn the_unwind_data_matches_the_prolog() {
        for (target, source) in [(1, 2), (9, 14), (0, 0)] {
            let slot = layout(target, source, 8, 0).expect("a thunk");
            assert_eq!(slot.bytes[..5], PROLOG);
            assert_eq!(slot.bytes[slot.ret], 0xC3);
            assert_eq!(slot.bytes[slot.ret - 5..slot.ret], EPILOG);
            assert_eq!(
                slot.bytes[slot.unwind..slot.unwind + 8],
                [0x01, 5, 1, 0, 5, 0x12, 0, 0]
            );
            assert_eq!(
                slot.bytes[slot.unwind_ret..slot.unwind_ret + 4],
                [0x01, 0, 0, 0]
            );
            assert_eq!(
                (slot.unwind % 4, slot.unwind_ret % 4, slot.functions % 4),
                (0, 0, 0)
            );
            assert!(slot.functions + 24 <= SLOT);
        }
    }

    /// Runs each thunk natively, for the title's fields and the edges, with
    /// register pairs across xmm0..xmm15, against the emulator's `insertq`:
    /// every other XMM register, the flags and the stack pointer unchanged.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn thunks_do_what_the_emulator_does_and_keep_everything_else() {
        use std::arch::x86_64::__m128i;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // The title's fields (1.0.2.1), a whole quadword, and the edges.
        let fields = [
            (8u8, 0u8),
            (0x18, 0),
            (0x10, 0x10),
            (0x10, 0x30),
            (8, 8),
            (8, 0x10),
            (8, 0x18),
            (0, 0),
            (1, 63),
            (63, 1),
        ];
        // (dst, src): the title's, src == dst, and REX on either side.
        let pairs = [
            (1usize, 2usize),
            (0, 0),
            (9, 7),
            (14, 13),
            (0, 1),
            (8, 12),
            (5, 5),
            (15, 0),
        ];
        let (d0, s0) = (0x0123_4567_89AB_CDEFu64, 0xFEDC_BA98_7654_3210u64);
        // SAFETY: one RWX test page.
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as *mut u8;
        assert!(!page.is_null());
        let callback = |v: [u64; 2]| -> __m128i {
            // SAFETY: both are 16 bytes of plain data.
            unsafe { std::mem::transmute(v) }
        };
        let back = |v: __m128i| -> [u64; 2] {
            // SAFETY: as above.
            unsafe { std::mem::transmute(v) }
        };
        for &(length, index) in &fields {
            for &(target, source) in &pairs {
                let slot = layout(target, source, length, index).expect("a thunk");
                // SAFETY: the slot fits the page.
                unsafe {
                    std::ptr::copy_nonoverlapping(slot.bytes.as_ptr(), page, slot.bytes.len())
                };
                let mut registers = [[0u64; 2]; 16];
                for (this_index, register) in registers.iter_mut().enumerate() {
                    *register = [
                        0x0101_0101_0101_0101 * (this_index as u64 + 1),
                        !(this_index as u64),
                    ];
                }
                registers[source] = [s0, 0x7777];
                if target != source {
                    registers[target] = [d0, 0x5555];
                }
                let want = super::super::insertq(
                    registers[target][0],
                    registers[source][0],
                    length,
                    index,
                );
                let mut x = registers.map(callback);
                let (flags_in, flags_out, rsp_in, rsp_out): (u64, u64, u64, u64);
                // SAFETY: the thunk is called, uses 16 bytes of stack below
                // its return address, and returns.
                unsafe {
                    std::arch::asm!(
                        "stc",
                        "pushfq", "pop {fi}",
                        "mov {ri}, rsp",
                        "call {thunk}",
                        "mov {ro}, rsp",
                        "pushfq", "pop {fo}",
                        thunk = in(reg) page,
                        fi = out(reg) flags_in, fo = out(reg) flags_out,
                        ri = out(reg) rsp_in, ro = out(reg) rsp_out,
                        inout("xmm0") x[0], inout("xmm1") x[1], inout("xmm2") x[2], inout("xmm3") x[3],
                        inout("xmm4") x[4], inout("xmm5") x[5], inout("xmm6") x[6], inout("xmm7") x[7],
                        inout("xmm8") x[8], inout("xmm9") x[9], inout("xmm10") x[10], inout("xmm11") x[11],
                        inout("xmm12") x[12], inout("xmm13") x[13], inout("xmm14") x[14], inout("xmm15") x[15],
                    );
                }
                for (this_index, v) in x.into_iter().map(back).enumerate() {
                    let expected = if this_index == target {
                        [want, 0]
                    } else {
                        registers[this_index]
                    };
                    assert_eq!(
                        v, expected,
                        "xmm{this_index} after insertq xmm{target}, xmm{source}, {length}, {index}"
                    );
                }
                assert_eq!(flags_out, flags_in, "flags");
                assert_eq!(rsp_out, rsp_in, "stack pointer");
            }
        }
        // SAFETY: frees the test page.
        unsafe { VirtualFree(page as _, 0, MEM_RELEASE) };
    }

    #[cfg(windows)]
    #[test]
    fn tried_table_updates_in_place_and_stops_at_capacity() {
        use super::host::{forget_patch_in, has_free_slot_in, remember_in, tried_in};
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

        let table = [const { AtomicU64::new(0) }; 4];
        let count_used = || {
            table
                .iter()
                .filter(|this_table| this_table.load(Relaxed) != 0)
                .count()
        };

        // Address 0 must never collide with the empty-slot sentinel.
        assert_eq!(tried_in(&table, 0), None);
        assert!(!remember_in(&table, 0, true));
        assert_eq!(count_used(), 0);

        // Simulate `replace_with` recording `patched = true`, rolling back on
        // `exchange` error (`forget_patch_in`), and `patch` recording `false`:
        // must reuse the same slot instead of consuming a second one.
        let addr1 = 0x1_4000_1000u64;
        assert!(remember_in(&table, addr1, true));
        assert_eq!(tried_in(&table, addr1), Some(true));
        assert_eq!(count_used(), 1);

        forget_patch_in(&table, addr1);
        assert_eq!(tried_in(&table, addr1), Some(false));
        assert_eq!(count_used(), 1);

        assert!(remember_in(&table, addr1, false));
        assert_eq!(tried_in(&table, addr1), Some(false));
        assert_eq!(count_used(), 1);

        // Fill remaining slots to capacity; a fifth address is rejected cleanly.
        for address in [0x1_4000_2000u64, 0x1_4000_3000, 0x1_4000_4000] {
            assert!(has_free_slot_in(&table));
            assert!(remember_in(&table, address, true));
        }
        assert!(!has_free_slot_in(&table));
        assert_eq!(count_used(), 4);
        assert!(!remember_in(&table, 0x1_4000_5000, true));
        assert_eq!(tried_in(&table, 0x1_4000_5000), None);
        // Existing entries remain intact and updatable in place.
        assert!(remember_in(&table, 0x1_4000_2000, false));
        assert_eq!(tried_in(&table, 0x1_4000_2000), Some(false));
    }

    #[cfg(windows)]
    #[test]
    fn replace_rejects_full_table_and_bad_length_before_placing() {
        use super::host::{Pool, State, remember_in, replace_with};
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

        fn anchor() {}
        // 16-byte aligned address inside this image's executable `.text` page.
        let location = (anchor as *const () as usize as u64) & !0xF;

        // An 8-byte span fits `span(at, 8)` and passes `in_image_code` + `layout`,
        // but must fail length validation BEFORE allocating a thunk slot/page.
        let pool = Pool::new();
        let empty = [const { AtomicU64::new(0) }; 2];
        let current_state = State {
            pool: &pool,
            tried: &empty,
        };
        // SAFETY: `at` is inside this image's `.text`; fails before reading or writing it.
        let error = unsafe { replace_with(&current_state, location, location + 8, 1, 2, 8, 0) }
            .unwrap_err();
        assert_eq!(error, "not 6 or 7 bytes");
        assert_eq!(pool.page.load(Relaxed), 0);
        assert_eq!(pool.used.load(Relaxed), 0);

        // A full `tried` table must also bail BEFORE calling `place`, preventing
        // unbounded page and `RtlAddFunctionTable` leaks on sites past `SITES`.
        let full = [const { AtomicU64::new(0) }; 2];
        assert!(remember_in(&full, 0x1_4000_1000, true));
        assert!(remember_in(&full, 0x1_4000_2000, true));
        let full_state = State {
            pool: &pool,
            tried: &full,
        };
        // SAFETY: `at` is inside this image's `.text`; fails before placing or patching.
        let error =
            unsafe { replace_with(&full_state, location, location + 6, 1, 2, 8, 0) }.unwrap_err();
        assert_eq!(error, "no slot left to remember it");
        assert_eq!(pool.page.load(Relaxed), 0);
        assert_eq!(pool.used.load(Relaxed), 0);
    }

    /// Placing additional thunks into a live thunk page must never drop execute
    /// permission from earlier thunks that another thread is actively calling.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn placing_more_thunks_keeps_existing_thunks_executable_concurrently() {
        use super::host::Pool;
        use std::arch::x86_64::__m128i;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use windows_sys::Win32::System::Diagnostics::Debug::{
            IMAGE_RUNTIME_FUNCTION_ENTRY, RtlDeleteFunctionTable,
        };
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, VirtualFree, VirtualQuery,
        };

        let protect_of = |address: u64| -> u32 {
            // SAFETY: plain zeroed query struct.
            let mut information: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: querying our live thunk page.
            let actual = unsafe {
                VirtualQuery(
                    address as *const _,
                    &mut information,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            assert_ne!(actual, 0);
            information.Protect
        };

        let anchor = placing_more_thunks_keeps_existing_thunks_executable_concurrently as *const ()
            as usize as u64;
        let pool = Pool::new();
        let slot0 = layout(1, 2, 8, 0x18).expect("slot0");
        // SAFETY: serialized access to `pool`.
        let thunk0 = unsafe { pool.place(anchor, &slot0) }.expect("first thunk");
        let page0 = pool.page.load(Ordering::Relaxed);
        assert_eq!(thunk0, page0);
        assert_eq!(protect_of(page0), PAGE_EXECUTE_READ);

        let mut registered =
            vec![(thunk0 + slot0.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY];

        let stop = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicU64::new(0));
        let worker_stop = Arc::clone(&stop);
        let worker_calls = Arc::clone(&calls);

        let worker_thread = std::thread::spawn(move || {
            let d0 = 0x0123_4567_89AB_CDEFu64;
            let s0 = 0xFEDC_BA98_7654_3210u64;
            let expected = super::super::insertq(d0, s0, 8, 0x18);
            while !worker_stop.load(Ordering::Acquire) {
                // SAFETY: plain 16-byte values.
                let mut x1: __m128i = unsafe { std::mem::transmute([d0, 0x5555u64]) };
                let x2: __m128i = unsafe { std::mem::transmute([s0, 0x7777u64]) };
                // SAFETY: `thunk0` stays live and executable until `worker` joins.
                unsafe {
                    std::arch::asm!(
                        "call {thunk}",
                        thunk = in(reg) thunk0,
                        inout("xmm1") x1,
                        in("xmm2") x2,
                    );
                }
                // SAFETY: plain 16-byte value.
                let actual: [u64; 2] = unsafe { std::mem::transmute(x1) };
                assert_eq!(actual, [expected, 0]);
                worker_calls.fetch_add(1, Ordering::Relaxed);
            }
        });

        // Wait until the worker is actively hammering `thunk0` on `page0`.
        while calls.load(Ordering::Relaxed) < 1_000 {
            std::thread::yield_now();
        }

        // Fill the remaining 31 slots of `page0` while `worker` executes `thunk0`.
        for index in 1..(4096 / SLOT) {
            let earlier = calls.load(Ordering::Relaxed);
            let slot = layout(1, 2, 8, ((index % 7) * 8) as u8).expect("slot");
            // SAFETY: serialized access to `pool`.
            let thunk = unsafe { pool.place(anchor, &slot) }.expect("reuse thunk page");
            assert_eq!(thunk, page0 + (index * SLOT) as u64);
            assert_eq!(pool.page.load(Ordering::Relaxed), page0);
            assert_eq!(
                pool.used.load(Ordering::Relaxed),
                ((index + 1) * SLOT) as u64
            );
            assert_eq!(protect_of(page0), PAGE_EXECUTE_READ);
            registered.push((thunk + slot.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY);
            while calls.load(Ordering::Relaxed) == earlier {
                std::thread::yield_now();
            }
        }

        // The 33rd thunk rolls over cleanly to a second executable page.
        let slot_next = layout(1, 2, 16, 0).expect("rollover slot");
        // SAFETY: serialized access to `pool`.
        let thunk_next = unsafe { pool.place(anchor, &slot_next) }.expect("second thunk page");
        let page1 = pool.page.load(Ordering::Relaxed);
        assert_ne!(page1, page0);
        assert_eq!(thunk_next, page1);
        assert_eq!(pool.used.load(Ordering::Relaxed), SLOT as u64);
        assert_eq!(protect_of(page1), PAGE_EXECUTE_READ);
        registered
            .push((thunk_next + slot_next.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY);

        stop.store(true, Ordering::Release);
        worker_thread
            .join()
            .expect("worker executed thunk0 without fault");
        assert!(calls.load(Ordering::Relaxed) >= 1_000);

        // SAFETY: worker has joined; remove test function tables before freeing pages.
        unsafe {
            for table in registered {
                RtlDeleteFunctionTable(table);
            }
            VirtualFree(page0 as _, 0, MEM_RELEASE);
            VirtualFree(page1 as _, 0, MEM_RELEASE);
        }
    }

    /// What one `insertq` costs emulated (its `#UD` through a vectored
    /// handler into `console_insn::emulate`, as in the title) and as a call
    /// to its thunk, on this host. Only meaningful without SSE4a. Run with
    /// `cargo test -p velo-loader --release -- --ignored --nocapture insertq_cost`.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    #[ignore = "a measurement, not a check"]
    fn insertq_cost_emulated_and_as_a_thunk() {
        use std::time::Instant;
        use windows_sys::Win32::Foundation::EXCEPTION_ILLEGAL_INSTRUCTION;
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
        };
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        unsafe extern "system" fn handler(exception_pointers: *mut EXCEPTION_POINTERS) -> i32 {
            // SAFETY: the system passes the exception being dispatched.
            unsafe {
                if (*(*exception_pointers).ExceptionRecord).ExceptionCode
                    != EXCEPTION_ILLEGAL_INSTRUCTION
                {
                    return 0;
                }
                super::super::emulate(&mut *(*exception_pointers).ContextRecord)
            }
        }
        let sse4a = std::arch::x86_64::__cpuid(0x8000_0001).ecx & 1 << 6 != 0;
        if sse4a {
            eprintln!("insertq cost: this host has SSE4a, nothing faults");
            return;
        }
        // SAFETY: one RWX test page.
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as *mut u8;
        assert!(!page.is_null());
        // The title's `insertq xmm1, xmm2, 8, 0x18` (as at +0x55B1811, there xmm1, xmm1), then `ret`.
        let site: [u8; 7] = [0xF2, 0x0F, 0x78, 0xCA, 0x08, 0x18, 0xC3];
        let slot = layout(1, 2, 8, 0x18).expect("a thunk");
        // SAFETY: both fit the page: the site at 0, the thunk at 0x100.
        unsafe {
            std::ptr::copy_nonoverlapping(site.as_ptr(), page, site.len());
            std::ptr::copy_nonoverlapping(slot.bytes.as_ptr(), page.add(0x100), slot.bytes.len());
        }
        let run = |target: u64, number: u32| -> f64 {
            let begin = Instant::now();
            for _ in 0..number {
                // SAFETY: each target is a callable leaf ending in `ret`; xmm1 and xmm2 are declared clobbered.
                unsafe {
                    std::arch::asm!("call {t}", t = in(reg) target, out("xmm1") _, out("xmm2") _);
                }
            }
            begin.elapsed().as_secs_f64() * 1e9 / f64::from(number)
        };
        // SAFETY: first in the chain, removed below.
        let veh = unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
        assert!(!veh.is_null());
        let (emulated, thunk) = (page as u64, page as u64 + 0x100);
        run(emulated, 1_000);
        run(thunk, 100_000);
        for round in 1..=5 {
            let run_result = run(emulated, 20_000);
            let result = run(thunk, 2_000_000);
            eprintln!(
                "insertq cost round {round}: emulated {run_result:.0} ns, thunk {result:.2} ns, {:.0}x",
                run_result / result
            );
        }
        // SAFETY: the handler added above; the test page.
        unsafe {
            RemoveVectoredExceptionHandler(veh);
            VirtualFree(page as _, 0, MEM_RELEASE);
        }
    }
}
