//! Detours: our code in place of a title function, which stays callable.
//!
//! ```text
//! function:  jmp relay              ; E9 rel32, over its first instructions
//! relay:     jmp [rip+0]; <hook>    ; FF 25 00000000, imm64
//! original:  <the instructions the jump displaced>
//!            jmp [rip+0]; <function + their length>
//! ```
//!
//! The relay and the copy lie in a page of ours within reach of a 32-bit
//! jump of the function (as the TLS thunks do, `crate::tls`); the hook may
//! lie anywhere. Calling `original` runs the function as it was: no
//! register is touched on either way, and from the end of the displaced
//! instructions on the function's frame and unwind data are its own (a
//! stack walk from inside it passes through the hook's frame to the
//! title's caller). The copy itself has no unwind data: a walk of a thread
//! caught in those few instructions reads it as a leaf.
//!
//! shortcut: there is no instruction decoder here. The caller names the
//! displaced bytes (whole instructions, five bytes or more, from the
//! disassembly of the one build the hook is for), and they are compared
//! with the image before anything is written, so another build is refused
//! and not broken. A moved instruction needs one thing changed, a
//! RIP-relative displacement, and the caller says where those lie.
//! Relative branches and calls cannot be displaced, nor can instructions
//! another branch of the function jumps to.

use crate::tls;
use std::ptr;
use std::slice;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// `jmp [rip+0]`, followed by the address.
const JUMP: [u8; 6] = [0xFF, 0x25, 0, 0, 0, 0];
const JUMP_LEN: usize = JUMP.len() + 8;
/// The most bytes a detour displaces: a five-byte jump can end inside an
/// instruction of up to fifteen.
const MAX_DISPLACED: usize = 19;
/// One detour's room in a page: the relay, the copy and the jump back.
const SLOT: usize = (JUMP_LEN + MAX_DISPLACED + JUMP_LEN).next_multiple_of(16);
const PAGE: usize = 0x1000;
/// How far from a function a page of an earlier detour may lie to serve it
/// too. A new page lies within 1 GiB (`crate::tls::near`), and a 32-bit
/// displacement reaches 2 GiB: the rest is for what the displaced
/// instructions address, elsewhere in the function's image.
const REACH: usize = 0x6000_0000;

/// Our pages and how much of each is used.
static PAGES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

#[derive(Debug, thiserror::Error)]
pub enum DetourError {
    #[error(
        "a detour displaces 5 to {MAX_DISPLACED} bytes and a patch as many as it replaces, not {0}"
    )]
    Length(usize),
    #[error("a displacement at {0} is not inside the displaced bytes")]
    Displacement(usize),
    #[error("the code at {0:#x} is not the code the hook was written for")]
    OtherCode(usize),
    #[error("no free page near {0:#x}")]
    NoRoom(usize),
    #[error("{0:#x} is out of reach of a 32-bit displacement")]
    Reach(usize),
    #[error("the code at {0:#x} cannot be made writable")]
    Protect(usize),
}

/// Puts `hook` in place of the function at `target`, whose first bytes are
/// `displaced`, and stores in `original` what to call for the function as
/// it was (same signature), before the first call can reach the hook.
/// `rip_relative` holds the offsets in `displaced` of the 32-bit
/// displacements of RIP-relative operands. On an error the function is as
/// it was.
///
/// # Safety
/// `target` is the start of a function in mapped code whose first
/// `displaced.len()` bytes are whole instructions that no branch targets and
/// that hold no relative branch; `hook` has the function's signature and
/// lives as long as the process; no thread is executing those bytes (the
/// write over them is not atomic: detours go in before the title runs).
pub unsafe fn detour(
    target: usize,
    displaced: &[u8],
    rip_relative: &[usize],
    hook: usize,
    initial: &AtomicUsize,
) -> Result<(), DetourError> {
    // SAFETY: forwarded from `detour`'s safety contract.
    unsafe { detour_in(&PAGES, target, displaced, rip_relative, hook, initial) }
}

unsafe fn detour_in(
    pages_pool: &Mutex<Vec<(usize, usize)>>,
    target: usize,
    displaced: &[u8],
    rip_relative: &[usize],
    hook: usize,
    initial: &AtomicUsize,
) -> Result<(), DetourError> {
    let length = displaced.len();
    if !(5..=MAX_DISPLACED).contains(&length) {
        return Err(DetourError::Length(length));
    }
    if let Some(&location) = rip_relative.iter().find(|&&location| location + 4 > length) {
        return Err(DetourError::Displacement(location));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { slice::from_raw_parts(target as *const u8, length) } != displaced {
        return Err(DetourError::OtherCode(target));
    }
    let mut pages = pages_pool.lock().unwrap_or_else(|error| error.into_inner());
    let serves = |&(page, consumed): &(usize, usize)| {
        page.abs_diff(target) <= REACH && consumed + SLOT <= PAGE
    };
    let index = match pages.iter().position(serves) {
        Some(index) => index,
        None => {
            let page = tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
            pages.push((page as usize, 0));
            pages.len() - 1
        }
    };
    let (page, consumed) = pages[index];
    let relay = page + consumed;
    let duplicate = relay + JUMP_LEN;

    let mut code = Vec::with_capacity(SLOT);
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&(hook as u64).to_le_bytes());
    code.extend_from_slice(displaced);
    for &location in rip_relative {
        // The operand is where it was; the instruction is not.
        let field = JUMP_LEN + location;
        let previous = i32::from_le_bytes(code[field..field + 4].try_into().expect("four bytes"));
        let aimed = (target + location + 4).wrapping_add_signed(previous as isize);
        let updated = i32::try_from(aimed as i64 - (duplicate + location + 4) as i64)
            .map_err(|_| DetourError::Reach(aimed))?;
        code[field..field + 4].copy_from_slice(&updated.to_le_bytes());
    }
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&((target + length) as u64).to_le_bytes());
    let jump =
        i32::try_from(relay as i64 - (target + 5) as i64).map_err(|_| DetourError::Reach(relay))?;

    // SAFETY: our page, executable whenever a detour in it can run (other
    // slots of it may be running now); then the function's first bytes, by
    // contract, made writable for the jump and given their protection back.
    unsafe {
        let mut target_old = 0u32;
        if VirtualProtect(
            target as *const _,
            length,
            PAGE_EXECUTE_READWRITE,
            &mut target_old,
        ) == 0
        {
            return Err(DetourError::Protect(target));
        }
        let mut page_old = 0u32;
        if VirtualProtect(
            page as *const _,
            PAGE,
            PAGE_EXECUTE_READWRITE,
            &mut page_old,
        ) == 0
        {
            VirtualProtect(target as *const _, length, target_old, &mut target_old);
            return Err(DetourError::Protect(page));
        }
        ptr::copy_nonoverlapping(code.as_ptr(), relay as *mut u8, code.len());
        VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut page_old);
        FlushInstructionCache(GetCurrentProcess(), relay as *const _, code.len());

        // Commit the relay slot and publish `original` only after both
        // `VirtualProtect` calls succeed, and before patching `target`.
        pages[index].1 = consumed + SLOT;
        initial.store(duplicate, Ordering::Release);

        let record = slice::from_raw_parts_mut(target as *mut u8, length);
        // The jump, and traps over what is left of the last instruction.
        record[0] = 0xE9;
        record[1..5].copy_from_slice(&jump.to_le_bytes());
        record[5..].fill(0xCC);
        VirtualProtect(target as *const _, length, target_old, &mut target_old);
        FlushInstructionCache(GetCurrentProcess(), target as *const _, length);
    }
    tracing::trace!(
        target = format_args!("{target:#x}"),
        relay = format_args!("{relay:#x}"),
        hook = format_args!("{hook:#x}"),
        "detour: placed"
    );
    Ok(())
}

/// The 32-bit displacement that takes a five-byte jump or call at `target`
/// to `hook`: to the hook itself where it is in reach, else to a relay
/// (`jmp [rip+0]; <hook>`) in a page of ours near `target`.
fn reach(target: usize, hook: usize) -> Result<i32, DetourError> {
    let aim = |destination: usize| i32::try_from(destination as i64 - (target + 5) as i64).ok();
    if let Some(jump) = aim(hook) {
        return Ok(jump);
    }
    let mut pages = PAGES.lock().unwrap_or_else(|error| error.into_inner());
    let serves = |&(page, consumed): &(usize, usize)| {
        page.abs_diff(target) <= REACH && consumed + SLOT <= PAGE
    };
    let index = match pages.iter().position(serves) {
        Some(index) => index,
        None => {
            let page = tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
            pages.push((page as usize, 0));
            pages.len() - 1
        }
    };
    let (page, consumed) = pages[index];
    let relay = page + consumed;
    let jump = aim(relay).ok_or(DetourError::Reach(relay))?;
    let mut code = Vec::with_capacity(JUMP_LEN);
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&(hook as u64).to_le_bytes());
    // SAFETY: our page, executable whenever a detour in it can run.
    unsafe {
        let mut previous = 0u32;
        if VirtualProtect(
            page as *const _,
            PAGE,
            PAGE_EXECUTE_READWRITE,
            &mut previous,
        ) == 0
        {
            return Err(DetourError::Protect(page));
        }
        ptr::copy_nonoverlapping(code.as_ptr(), relay as *mut u8, code.len());
        VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut previous);
        FlushInstructionCache(GetCurrentProcess(), relay as *const _, code.len());
    }
    pages[index].1 = consumed + SLOT;
    Ok(jump)
}

/// Puts `hook` in place of the function at `target` for good: the
/// function's entry jumps to the hook (directly, or through a relay in a
/// page of ours when the hook is out of a 32-bit jump's reach) and nothing
/// that can run the function as it was is kept. `entry` names the
/// function's first bytes, compared with the image before anything is
/// written, so another build is refused and not broken. On an error the
/// function is as it was.
///
/// The bytes the jump covers are never run again, so unlike [`detour`]'s
/// they may hold a relative call or branch, or a RIP-relative operand. What
/// is still required: `entry` is whole instructions of five bytes or more
/// (the jump's five, with traps over the rest of the last), no thread is
/// inside them while they are written, and the function is at least as long
/// as the jump.
///
/// # Safety
/// `target` is the start of a function in mapped code, at least five bytes
/// long, whose first bytes are `entry`; `hook` has the function's signature
/// and does all the function did that its callers rely on, and lives as long
/// as the process; no thread is executing those bytes (replacements go in
/// before the title runs).
pub unsafe fn replace(target: usize, record: &[u8], hook: usize) -> Result<(), DetourError> {
    let length = record.len();
    if !(5..=MAX_DISPLACED).contains(&length) {
        return Err(DetourError::Length(length));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { slice::from_raw_parts(target as *const u8, length) } != record {
        return Err(DetourError::OtherCode(target));
    }
    let jump = reach(target, hook)?;
    // SAFETY: the function's first bytes, by contract, made writable for the
    // jump and given their protection back.
    unsafe {
        let mut previous = 0u32;
        if VirtualProtect(
            target as *const _,
            length,
            PAGE_EXECUTE_READWRITE,
            &mut previous,
        ) == 0
        {
            return Err(DetourError::Protect(target));
        }
        let raw_bytes = slice::from_raw_parts_mut(target as *mut u8, length);
        raw_bytes[0] = 0xE9;
        raw_bytes[1..5].copy_from_slice(&jump.to_le_bytes());
        raw_bytes[5..].fill(0xCC);
        VirtualProtect(target as *const _, length, previous, &mut previous);
        FlushInstructionCache(GetCurrentProcess(), target as *const _, length);
    }
    tracing::trace!(
        target = format_args!("{target:#x}"),
        hook = format_args!("{hook:#x}"),
        "replacement: placed"
    );
    Ok(())
}

/// `call rel32`.
const CALL_REL32: u8 = 0xE8;
/// `jmp rel32`.
const JMP_REL32: u8 = 0xE9;

/// Makes the call at `target` (the five bytes `old`: `E8` and a 32-bit
/// displacement) call `hook` in place of the function it named; the
/// arguments and the return are the instruction's own, so `hook` has the
/// signature of the function it stands in for at this one site. On an error
/// the code is as it was.
///
/// # Safety
/// `target` is a direct call in mapped code whose bytes are `old`; `hook`
/// may be called there and lives as long as the process; no thread is
/// executing those bytes (they go in before the title runs).
pub unsafe fn call_site(
    target: usize,
    raw_bytes: &[u8; 5],
    hook: usize,
) -> Result<(), DetourError> {
    // SAFETY: forwarded from `call_site`'s safety contract.
    unsafe { retarget(target, raw_bytes, CALL_REL32, hook) }
}

/// Makes the direct jump at `target` (the five bytes `old`: `E9` and a
/// 32-bit displacement) jump to `hook` in place of the code it named. It is
/// for a tail jump: the jumping function has already taken its frame down,
/// so `hook` is entered with that function's caller's return address on
/// the stack and with the registers the jump's destination expects. `hook`
/// therefore has the destination's signature and returns, as the
/// destination would, straight to that caller. As with [`call_site`] the
/// hook is reached directly when it is within a 32-bit jump's reach, else
/// through a relay in a page of ours near `target`. On an error the code is
/// as it was.
///
/// # Safety
/// `target` is a direct jump in mapped code whose bytes are `old`, and its
/// destination is a function entry reached as a tail jump (the stack holds
/// a return address into the jumping function's caller and nothing of the
/// jumping function's own); `hook` has the destination's signature and
/// calling convention, may run on every thread that takes the jump, and
/// lives as long as the process; no thread is executing those bytes (they
/// go in before the title runs).
pub unsafe fn jmp_site(target: usize, raw_bytes: &[u8; 5], hook: usize) -> Result<(), DetourError> {
    // SAFETY: forwarded from `jmp_site`'s safety contract.
    unsafe { retarget(target, raw_bytes, JMP_REL32, hook) }
}

/// Rewrites the five-byte direct branch `old` at `target`, whose first byte
/// must be `opcode`, to reach `hook`; the opcode stays. Nothing is written
/// (and no relay is taken) when `old` has another opcode or is not the code
/// at `target`.
///
/// # Safety
/// `target` is mapped code whose bytes are `old`, a whole `opcode rel32`
/// instruction; `hook` may be reached by it and lives as long as the
/// process; no thread is executing those bytes.
unsafe fn retarget(
    target: usize,
    raw_bytes: &[u8; 5],
    opcode: u8,
    hook: usize,
) -> Result<(), DetourError> {
    if raw_bytes[0] != opcode {
        return Err(DetourError::OtherCode(target));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { slice::from_raw_parts(target as *const u8, 5) } != raw_bytes {
        return Err(DetourError::OtherCode(target));
    }
    let destination = reach(target, hook)?;
    let mut updated = [opcode; 5];
    updated[1..].copy_from_slice(&destination.to_le_bytes());
    // SAFETY: as this function's contract.
    unsafe { patch(target, raw_bytes, &updated) }
}

/// `len` zeroed, writable bytes of ours that a 32-bit displacement in code
/// near `target` reaches, for a table of the title's moved out of its
/// image ([`patch`] then aims the instructions that address it). Never
/// freed.
pub fn near_data(target: usize, length: usize) -> Result<usize, DetourError> {
    tls::near_block(target, 0, length)
        .map(|item| item as usize)
        .map_err(|_| DetourError::NoRoom(target))
}

/// Writes `new` over the bytes `old` of title code at `target` (whole
/// instructions of the same length). On an error the code is as it was.
///
/// # Safety
/// `target` is mapped code whose bytes `old` are whole instructions, and
/// `new` is code that may stand there; no thread is executing those bytes
/// (patches go in before the title runs).
pub unsafe fn patch(target: usize, raw_bytes: &[u8], updated: &[u8]) -> Result<(), DetourError> {
    let length = raw_bytes.len();
    if length == 0 || updated.len() != length {
        return Err(DetourError::Length(updated.len()));
    }
    // SAFETY: mapped code, by contract; made writable for the write and
    // given its protection back.
    unsafe {
        if slice::from_raw_parts(target as *const u8, length) != raw_bytes {
            return Err(DetourError::OtherCode(target));
        }
        let mut earlier = 0u32;
        if VirtualProtect(
            target as *const _,
            length,
            PAGE_EXECUTE_READWRITE,
            &mut earlier,
        ) == 0
        {
            return Err(DetourError::Protect(target));
        }
        ptr::copy_nonoverlapping(updated.as_ptr(), target as *mut u8, length);
        VirtualProtect(target as *const _, length, earlier, &mut earlier);
        FlushInstructionCache(GetCurrentProcess(), target as *const _, length);
    }
    Ok(())
}

/// Puts `stub` (position-independent code that ends in `ret` and leaves
/// every register the title's code at `target` still needs) in a page of
/// ours near `target` and writes a call to it over the instructions `old`
/// there (whole instructions, five bytes or more; what is left of them
/// becomes no-ops). The stub does what `old` did, and more. On an error the
/// code is as it was.
///
/// # Safety
/// `target` is mapped code whose bytes `old` are whole instructions that no
/// branch enters but at their first; `stub` may run in their place; no
/// thread is executing those bytes (stubs go in before the title runs).
pub unsafe fn call_stub(target: usize, raw_bytes: &[u8], stub: &[u8]) -> Result<(), DetourError> {
    if !(5..=MAX_DISPLACED).contains(&raw_bytes.len()) {
        return Err(DetourError::Length(raw_bytes.len()));
    }
    if stub.len() > SLOT {
        return Err(DetourError::Length(stub.len()));
    }
    let location = {
        let mut pages = PAGES.lock().unwrap_or_else(|error| error.into_inner());
        let serves = |&(page, consumed): &(usize, usize)| {
            page.abs_diff(target) <= REACH && consumed + SLOT <= PAGE
        };
        let index = match pages.iter().position(serves) {
            Some(index) => index,
            None => {
                let page = tls::near(target, 0).map_err(|_| DetourError::NoRoom(target))?;
                pages.push((page as usize, 0));
                pages.len() - 1
            }
        };
        let (page, consumed) = pages[index];
        // SAFETY: our page, executable whenever code in it can run.
        unsafe {
            let mut was = 0u32;
            if VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READWRITE, &mut was) == 0 {
                return Err(DetourError::Protect(page));
            }
            ptr::copy_nonoverlapping(stub.as_ptr(), (page + consumed) as *mut u8, stub.len());
            VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut was);
            FlushInstructionCache(
                GetCurrentProcess(),
                (page + consumed) as *const _,
                stub.len(),
            );
        }
        pages[index].1 = consumed + SLOT;
        page + consumed
    };
    let destination = i32::try_from(location as i64 - (target + 5) as i64)
        .map_err(|_| DetourError::Reach(location))?;
    let mut updated = vec![0x90u8; raw_bytes.len()];
    updated[0] = 0xE8;
    updated[1..5].copy_from_slice(&destination.to_le_bytes());
    // SAFETY: as this function's contract.
    unsafe { patch(target, raw_bytes, &updated) }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
        MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile, VirtualAlloc, VirtualFree,
    };

    #[test]
    fn detour_failed_target_protect_leaves_original_and_pages_unchanged() {
        extern "system" fn dummy_hook() {}

        // Create a pagefile-backed section, write a 5-byte stub via a writable
        // view, then map a read-only view so reading `displaced` succeeds while
        // `VirtualProtect(..., PAGE_EXECUTE_READWRITE)` fails deterministically.
        let stub = [0x90u8; 5];
        // SAFETY: Win32 section creation, view mapping, and cleanup.
        unsafe {
            let mapping = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                PAGE as u32,
                std::ptr::null(),
            );
            assert!(!mapping.is_null());

            let rw = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, PAGE);
            assert!(!rw.Value.is_null());
            std::ptr::copy_nonoverlapping(stub.as_ptr(), rw.Value.cast::<u8>(), stub.len());
            assert_ne!(UnmapViewOfFile(rw), 0);

            let ro = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, PAGE);
            assert!(!ro.Value.is_null());

            let target = ro.Value as usize;
            let initial = AtomicUsize::new(0);
            // Use a test-local pool so parallel tests mutating global `PAGES`
            // can never race with our slot-usage assertions.
            let local_pages: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

            let err = detour_in(
                &local_pages,
                target,
                &stub,
                &[],
                dummy_hook as *const () as usize,
                &initial,
            )
            .expect_err("VirtualProtect(PAGE_EXECUTE_READWRITE) must fail on FILE_MAP_READ view");
            assert!(
                matches!(err, DetourError::Protect(addr) if addr == target),
                "unexpected error: {err:?}"
            );
            assert_eq!(
                initial.load(Ordering::Acquire),
                0,
                "original must not be mutated when VirtualProtect(target) fails"
            );
            let used_after: usize = local_pages
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner())
                .iter()
                .map(|&(_, consumed)| consumed)
                .sum();
            assert_eq!(
                used_after, 0,
                "relay slot must not be consumed when VirtualProtect(target) fails"
            );

            for (page, _) in local_pages
                .into_inner()
                .unwrap_or_else(|this_error| this_error.into_inner())
            {
                assert_ne!(VirtualFree(page as *mut _, 0, MEM_RELEASE), 0);
            }
            assert_ne!(UnmapViewOfFile(ro), 0);
            assert_ne!(CloseHandle(mapping), 0);
        }
    }

    #[test]
    fn detour_relocates_rip_relative_instruction_and_runs_original_trampoline() {
        static ORIG: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn hook(x: u32) -> u32 {
            // SAFETY: `ORIG` holds the trampoline matching `extern "system" fn(u32) -> u32`.
            let initial: extern "system" fn(u32) -> u32 =
                unsafe { std::mem::transmute(ORIG.load(Ordering::Acquire)) };
            initial(x) + 100
        }

        // Code layout in a freshly allocated executable page:
        //   0x00: 8b 05 0a 00 00 00   mov eax, dword ptr [rip + 10]  (targets 0x10)
        //   0x06: 01 c8               add eax, ecx
        //   0x08: c3                  ret
        //   0x10: 2a 00 00 00         u32 = 42
        let displaced = [0x8b, 0x05, 0x0a, 0x00, 0x00, 0x00];
        let mut page_bytes = [0u8; 20];
        page_bytes[0..6].copy_from_slice(&displaced);
        page_bytes[6..9].copy_from_slice(&[0x01, 0xc8, 0xc3]);
        page_bytes[16..20].copy_from_slice(&42u32.to_le_bytes());

        // SAFETY: allocate private executable page, verify baseline call, detour, and free.
        unsafe {
            let memory = VirtualAlloc(
                std::ptr::null(),
                PAGE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            assert!(!memory.is_null());
            std::ptr::copy_nonoverlapping(
                page_bytes.as_ptr(),
                memory.cast::<u8>(),
                page_bytes.len(),
            );
            let mut previous = 0u32;
            assert_ne!(
                VirtualProtect(memory, PAGE, PAGE_EXECUTE_READ, &mut previous),
                0
            );
            FlushInstructionCache(GetCurrentProcess(), memory, page_bytes.len());

            let function: extern "system" fn(u32) -> u32 = std::mem::transmute(memory);
            assert_eq!(function(5), 47);

            ORIG.store(0, Ordering::Release);
            detour(
                memory as usize,
                &displaced,
                &[2],
                hook as *const () as usize,
                &ORIG,
            )
            .expect("detour must succeed on executable page");
            assert_ne!(ORIG.load(Ordering::Acquire), 0);
            assert_eq!(function(5), 147);

            assert_ne!(VirtualFree(memory, 0, MEM_RELEASE), 0);
        }
    }
}
