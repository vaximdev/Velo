//! The tick: the game's scripts run on worker threads of its job system, and nearly all of them call
//! `PLAYER_PED_ID` every frame. Its handler is detoured, and about 30 times a second one of those
//! calls runs [`crate::runtime::tick`] first, on a game script thread, where the script commands
//! may be called. Never two ticks at once.
//!
//! The handler opens with `cmp dword [rcx+10h], 0` and a `js` to its cold block, a relative branch
//! `velo_loader::detour` cannot move. So the entry is replaced for good
//! ([`velo_loader::replace`], which allows a branch in the bytes it covers), and what calls the
//! handler as it was is a copy of those two instructions in a page of ours, with the branch and the
//! way back as absolute jumps (no reach needed):
//!
//! ```text
//! original:  cmp dword [rcx+10h], 0     ; 83 79 10 00
//!            jns body                   ; 79 0E
//!            jmp [rip+0]; <cold block>  ; the js's target
//! body:      jmp [rip+0]; <entry + n>   ; the handler after the js
//! ```
//!
//! Two more entry shapes are taken, seen on players' machines:
//!
//! - the compare after a short prologue of pushes and `sub rsp, imm8` (`56 57 53 48 83 EC 30`, then
//!   `83 79 10`): the prologue holds no branch and nothing relative to where it runs, so the copy is
//!   the prologue as it is, then an absolute jump to the compare;
//! - a `jmp rel32` at the entry, put there by another mod's hook before ours (a trainer's script
//!   hook): the copy is an absolute jump to where that jump went, so both hooks run.
//!
//! Any other entry is refused and nothing is written.

use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
#[cfg(not(test))]
use windows_sys::Win32::System::SystemInformation::GetTickCount64 as uptime_ms;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::game::NativeCtx;
#[cfg(test)]
use crate::game::fake::uptime_ms;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static TICKING: AtomicBool = AtomicBool::new(false);
static LAST_TICK: AtomicU64 = AtomicU64::new(0);
static STOPPED: AtomicBool = AtomicBool::new(false);

/// Real ms between ticks.
const TICK_MS: u64 = 30;

/// `cmp dword [rcx+10h], 0`.
const CMP_ARGC: [u8; 4] = [0x83, 0x79, 0x10, 0x00];

/// Stops ticking for good (after a panic, say); the detour then only passes calls on.
pub fn stop(why: &str) {
    if !STOPPED.swap(true, Ordering::SeqCst) {
        tracing::warn!(
            "weather: varied weather stopped: {why}; the game carries on with its own weather"
        );
    }
}

unsafe extern "C" fn detour(context: *mut NativeCtx) {
    // SAFETY: the game passes its own context; a negative count is its id probe, left alone.
    let argc = unsafe { (*context).argc };
    if argc >= 0 && !STOPPED.load(Ordering::Relaxed) {
        // SAFETY: no arguments.
        let current_time = unsafe { uptime_ms() };
        if current_time.wrapping_sub(LAST_TICK.load(Ordering::Relaxed)) >= TICK_MS
            && TICKING
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        {
            LAST_TICK.store(current_time, Ordering::Relaxed);
            if catch_unwind(AssertUnwindSafe(crate::runtime::tick)).is_err() {
                stop("a panic in the tick");
            }
            TICKING.store(false, Ordering::Release);
        }
    }
    let initial = ORIGINAL.load(Ordering::Acquire);
    // SAFETY: the copy of the handler's first instructions made in `install`, which goes on into
    // the handler; same signature.
    let transmute_result: unsafe extern "C" fn(*mut NativeCtx) = unsafe { mem::transmute(initial) };
    unsafe { transmute_result(context) };
}

/// The handler's entry as [`install`] takes it: how many bytes the compare and the `js` take, and
/// where the `js` goes (from the entry). `None` for any other shape.
pub fn entry_shape(raw_bytes: &[u8]) -> Option<(usize, i64)> {
    if raw_bytes.len() < 10 || raw_bytes[..4] != CMP_ARGC {
        return None;
    }
    match raw_bytes[4] {
        0x78 => Some((6, 6 + raw_bytes[5] as i8 as i64)),
        0x0F if raw_bytes[5] == 0x88 => Some((
            10,
            10 + i32::from_le_bytes(raw_bytes[6..10].try_into().ok()?) as i64,
        )),
        _ => None,
    }
}

/// The copy that runs the handler as it was: the compare, the branch to `cold` and the jump back
/// to `resume`, all absolute.
pub fn original_code(cold: u64, resume: u64) -> Vec<u8> {
    let mut code = Vec::with_capacity(34);
    code.extend_from_slice(&CMP_ARGC);
    code.extend_from_slice(&[0x79, 0x0E]); // jns over the next jump (14 bytes)
    code.extend_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
    code.extend_from_slice(&cold.to_le_bytes());
    code.extend_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
    code.extend_from_slice(&resume.to_le_bytes());
    code
}

/// The prologue before the compare, as [`moved_entry`] takes it: pushes of general registers and a
/// `sub rsp, imm8`, five bytes or more, followed by `cmp dword [rcx+10h], imm8`. Its length.
pub fn prologue_len(bytes: &[u8]) -> Option<usize> {
    let mut at = 0;
    let mut sub = false;
    while at < bytes.len() && !sub {
        match bytes[at] {
            0x50..=0x57 => at += 1,
            0x41 if matches!(bytes.get(at + 1), Some(0x50..=0x57)) => at += 2,
            0x48 if bytes.get(at + 1..at + 3) == Some(&[0x83, 0xEC]) && at + 4 <= bytes.len() => {
                at += 4;
                sub = true;
            }
            _ => break,
        }
    }
    // The jump takes five; the copy and the check of what follows must fit the bytes read.
    (at >= 5 && at <= 12 && bytes.get(at..at + 3) == Some(&CMP_ARGC[..3])).then_some(at)
}

/// What [`install`] writes for an entry it takes: how many entry bytes the jump covers, and the
/// copy that runs the handler as it was. `None` for an entry it refuses.
pub fn moved_entry(record: &[u8], target: u64) -> Option<(usize, Vec<u8>, &'static str)> {
    if let Some((length, cold)) = entry_shape(record) {
        return Some((
            length,
            original_code(target.wrapping_add_signed(cold), target + length as u64),
            "compare and branch",
        ));
    }
    if let Some(length) = prologue_len(record) {
        let mut code = record[..length].to_vec();
        code.extend_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
        code.extend_from_slice(&(target + length as u64).to_le_bytes());
        return Some((length, code, "prologue"));
    }
    if record.len() >= 5 && record[0] == 0xE9 {
        let destination = target
            .wrapping_add_signed(5 + i32::from_le_bytes(record[1..5].try_into().ok()?) as i64);
        let mut code = vec![0xFF, 0x25, 0, 0, 0, 0];
        code.extend_from_slice(&destination.to_le_bytes());
        return Some((5, code, "another mod's hook"));
    }
    None
}

/// Detours the handler at `target` (mapped title code that no thread runs yet).
#[cfg(windows)]
pub fn install(target: usize) -> Result<(), String> {
    // SAFETY: `target` is a bound handler inside the mapped image; sixteen bytes of a function that
    // is at least 0x10 long (the scan's minimum).
    let entry: [u8; 16] = unsafe { std::ptr::read_unaligned(target as *const [u8; 16]) };
    let Some((length, code, shape)) = moved_entry(&entry, target as u64) else {
        return Err(format!(
            "its entry is not one this hook moves ({:02x?})",
            &entry[..10]
        ));
    };
    tracing::info!("weather: PLAYER_PED_ID entry taken as: {shape}");
    // SAFETY: a fresh page of ours: written, then made executable and read-only. Never freed.
    let duplicate = unsafe {
        let page = VirtualAlloc(
            std::ptr::null(),
            0x1000,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if page.is_null() {
            return Err("no page for the handler's copy".into());
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
        let mut previous = 0u32;
        if VirtualProtect(page, 0x1000, PAGE_EXECUTE_READ, &mut previous) == 0 {
            return Err("the handler's copy cannot be made executable".into());
        }
        FlushInstructionCache(GetCurrentProcess(), page, code.len());
        page as usize
    };
    ORIGINAL.store(duplicate, Ordering::Release);
    // SAFETY: `entry[..len]` is whole instructions (one of the shapes checked above); no title
    // thread runs yet; the detour has the handler's signature and runs its copy.
    unsafe { velo_loader::replace(target, &entry[..length], detour as *const () as usize) }
        .map_err(|error| error.to_string())
}

/// Only a Windows target runs the title: nothing to detour here.
#[cfg(not(windows))]
pub fn install(_target: usize) -> Result<(), String> {
    Err("the title runs on Windows only".into())
}

#[cfg(all(test, any(windows, not(feature = "diagnostics"))))]
pub(crate) mod testing {
    use std::ptr;
    use std::sync::{Mutex, MutexGuard};

    use super::*;
    use crate::game::fake;
    use crate::runtime::{self, Runtime};

    pub(crate) const PED: u64 = 0x5EED;
    const MS_BETWEEN_PED_CALLS: u64 = 1_000;

    static ONE_HOOK: Mutex<()> = Mutex::new(());
    static FORWARDED: AtomicU64 = AtomicU64::new(0);

    unsafe extern "C" fn original(context: *mut NativeCtx) {
        FORWARDED.fetch_add(1, Ordering::SeqCst);
        unsafe { *(*context).ret = PED };
    }

    pub(crate) struct Hooked {
        _one_hook: MutexGuard<'static, ()>,
    }

    impl Hooked {
        pub(crate) fn over(rt: Runtime) -> Hooked {
            let one_hook = ONE_HOOK.lock().unwrap_or_else(|error| error.into_inner());
            STOPPED.store(false, Ordering::SeqCst);
            TICKING.store(false, Ordering::SeqCst);
            LAST_TICK.store(0, Ordering::SeqCst);
            FORWARDED.store(0, Ordering::SeqCst);
            ORIGINAL.store(original as *const () as usize, Ordering::SeqCst);
            runtime::install(rt);
            Hooked {
                _one_hook: one_hook,
            }
        }

        pub(crate) fn ped_call(&self) -> u64 {
            fake::with(|game| game.now_ms += MS_BETWEEN_PED_CALLS);
            let mut result = [0u64; 4];
            let mut context = NativeCtx {
                args: ptr::null_mut(),
                ret: result.as_mut_ptr(),
                argc: 0,
                retc: 4,
            };
            unsafe { detour(&mut context) };
            result[0]
        }

        pub(crate) fn stopped(&self) -> bool {
            STOPPED.load(Ordering::SeqCst)
        }

        pub(crate) fn forwarded(&self) -> u64 {
            FORWARDED.load(Ordering::SeqCst)
        }
    }

    impl Drop for Hooked {
        fn drop(&mut self) {
            runtime::uninstall();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_branch_forms_are_taken_and_nothing_else() {
        assert_eq!(
            entry_shape(&[0x83, 0x79, 0x10, 0x00, 0x78, 0x20, 0, 0, 0, 0]),
            Some((6, 6 + 0x20))
        );
        assert_eq!(
            entry_shape(&[0x83, 0x79, 0x10, 0x00, 0x78, 0xF0, 0, 0, 0, 0]),
            Some((6, 6 - 0x10))
        );
        assert_eq!(
            entry_shape(&[0x83, 0x79, 0x10, 0x00, 0x0F, 0x88, 0x00, 0x01, 0x00, 0x00]),
            Some((10, 10 + 0x100))
        );
        assert_eq!(
            entry_shape(&[0x83, 0x79, 0x10, 0x00, 0x0F, 0x88, 0xFC, 0xFF, 0xFF, 0xFF]),
            Some((10, 10 - 4))
        );
        // Something before the compare, another branch, another compare.
        assert_eq!(
            entry_shape(&[0x56, 0x83, 0x79, 0x10, 0x00, 0x78, 0x20, 0, 0, 0]),
            None
        );
        assert_eq!(
            entry_shape(&[0x83, 0x79, 0x10, 0x00, 0x74, 0x20, 0, 0, 0, 0]),
            None
        );
        assert_eq!(
            entry_shape(&[0x83, 0x79, 0x18, 0x00, 0x78, 0x20, 0, 0, 0, 0]),
            None
        );
        assert_eq!(entry_shape(&[0x83, 0x79, 0x10, 0x00, 0x78]), None);
    }

    #[test]
    fn a_prologue_before_the_compare_is_moved_whole() {
        // As seen on a player's machine: push rsi; push rdi; push rbx; sub rsp, 30h; cmp [rcx+10h].
        let record = [
            0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x83, 0x79, 0x10, 0x00, 0x78, 0x20, 0, 0, 0,
        ];
        assert_eq!(prologue_len(&record), Some(7));
        let (length, code, _) = moved_entry(&record, 0x1000).unwrap();
        assert_eq!(length, 7);
        assert_eq!(&code[..7], &record[..7]);
        assert_eq!(&code[7..13], &[0xFF, 0x25, 0, 0, 0, 0]);
        assert_eq!(u64::from_le_bytes(code[13..21].try_into().unwrap()), 0x1007);
        // REX pushes count; too short, no compare after, or a branch in it: refused.
        assert_eq!(
            prologue_len(&[
                0x41, 0x56, 0x48, 0x83, 0xEC, 0x20, 0x83, 0x79, 0x10, 0, 0, 0
            ]),
            Some(6)
        );
        assert_eq!(prologue_len(&[0x56, 0x83, 0x79, 0x10, 0, 0, 0, 0]), None);
        assert_eq!(
            prologue_len(&[
                0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x8B, 0x41, 0x10, 0, 0
            ]),
            None
        );
        assert_eq!(
            prologue_len(&[0x56, 0x57, 0xEB, 0x10, 0x83, 0x79, 0x10, 0, 0, 0, 0, 0]),
            None
        );
    }

    #[test]
    fn another_mods_jump_is_chained() {
        // A jump of +0x100 at 0x1000 goes to 0x1105; the copy goes there absolutely.
        let record = [
            0xE9, 0x00, 0x01, 0x00, 0x00, 0xEC, 0x30, 0x83, 0x79, 0x10, 0, 0, 0, 0, 0, 0,
        ];
        let (length, code, _) = moved_entry(&record, 0x1000).unwrap();
        assert_eq!(length, 5);
        assert_eq!(&code[..6], &[0xFF, 0x25, 0, 0, 0, 0]);
        assert_eq!(u64::from_le_bytes(code[6..14].try_into().unwrap()), 0x1105);
        // A backwards jump.
        let back = [0xE9, 0x50, 0xCB, 0xAD, 0xFB, 0, 0, 0, 0, 0];
        let (_, code, _) = moved_entry(&back, 0x7ff9_9ab7_0000).unwrap();
        let destination = 0x7ff9_9ab7_0000u64
            .wrapping_add_signed(5 + i32::from_le_bytes([0x50, 0xCB, 0xAD, 0xFB]) as i64);
        assert_eq!(
            u64::from_le_bytes(code[6..14].try_into().unwrap()),
            destination
        );
        // The original shape is still taken as before.
        let (length, _, shape) =
            moved_entry(&[0x83, 0x79, 0x10, 0x00, 0x78, 0x20, 0, 0, 0, 0], 0x1000).unwrap();
        assert_eq!((length, shape), (6, "compare and branch"));
        assert!(moved_entry(&[0x90; 16], 0x1000).is_none());
    }

    #[test]
    fn the_copy_branches_and_returns_absolutely() {
        let code = original_code(0x1122_3344_5566_7788, 0x0102_0304_0506_0708);
        assert_eq!(code.len(), 34);
        assert_eq!(&code[..6], &[0x83, 0x79, 0x10, 0x00, 0x79, 0x0E]);
        // The jns skips exactly the jump to the cold block.
        assert_eq!(6 + 0x0E, 20);
        assert_eq!(&code[6..12], &[0xFF, 0x25, 0, 0, 0, 0]);
        assert_eq!(
            u64::from_le_bytes(code[12..20].try_into().unwrap()),
            0x1122_3344_5566_7788
        );
        assert_eq!(&code[20..26], &[0xFF, 0x25, 0, 0, 0, 0]);
        assert_eq!(
            u64::from_le_bytes(code[26..34].try_into().unwrap()),
            0x0102_0304_0506_0708
        );
    }
}
