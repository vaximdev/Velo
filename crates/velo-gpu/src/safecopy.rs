//! Reads of title memory in place, without a call into the system (x86_64
//! builds), where we know the pages are readable before touching them.
//!
//! A refresh reads title memory through the kernel
//! (`crate::host::copy_mapped`, `ReadProcessMemory` of our own process) so
//! that a page that is not there (the runtime remapping it, a streamed
//! texture's missing mips) makes the read fail instead of faulting. That is
//! a system call per range: 19,592 a frame in the refresh phase of one run,
//! 75.9 ms with their bytes, and under Wine each one also takes the lock
//! over the process's memory map.
//!
//! Here the bytes are copied by one `rep movsb`, only where the source is
//! known readable from our own notes, decided before the copy
//! (`crate::watch::read_only_why`): every 64 KiB block of the range is
//! view memory we made read-only ourselves and the runtime has not remapped
//! since, and the copy runs while the runtime cannot remap it
//! (`crate::watch::title_memory_reading_now`). Only into memory of ours
//! (`crate::host::read_to`). Anything else (write-watched heaps, whose
//! protection is the title's; blocks open for writing; memory that is no
//! title memory, such as the thread stack beside title memory that one run
//! read through its guard page) goes through the kernel, as before.
//!
//! Two kinds of memory are read in place with the guards not asked:
//! - a range that lies whole in one of the title's heaps committed at their
//!   reservation, the write-combined heap and the coherent heaps
//!   (`crate::regions::in_committed_heap`), with nothing asked at all: the
//!   title makes each with one call that reserves and commits it readable
//!   and writable, the runtime answers the call with plain committed memory
//!   and maps no view into it (`velo_hle`, `XMemVirtualAlloc`), the
//!   title has no call that changes a protection, and it frees them only as
//!   it ends. Buffer objects' and taken buffers' bytes are read from them
//!   at every close of a lock;
//! - a range that views the runtime mapped show whole
//!   (`crate::titleviews::shown`), asked while the mapping holds still, for
//!   every reader ([`read`] says why such a view is readable).
//!
//! A vectored handler stays as a backstop: an access violation or in-page
//! error at the routine's one copy instruction sends the thread to the
//! failure return, and the kernel then reads the range. The reads above
//! expect none; one reader relies on it ([`copy_known`] of memory that
//! may be gone). Guard pages and stack overflows are not taken.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".section .text,\"xr\"",
    ".p2align 4",
    ".globl velo_read_in_place",
    ".def velo_read_in_place; .scl 2; .type 32; .endef",
    ".seh_proc velo_read_in_place",
    "velo_read_in_place:",
    "push rdi",
    ".seh_pushreg rdi",
    "push rsi",
    ".seh_pushreg rsi",
    ".seh_endprologue",
    "mov rdi, rcx",
    "mov rsi, rdx",
    "mov rcx, r8",
    "shr rcx, 3",
    ".globl velo_read_in_place_at",
    "velo_read_in_place_at:",
    "rep movsq",
    "mov rcx, r8",
    "and rcx, 7",
    "rep movsb",
    ".globl velo_read_in_place_end",
    "velo_read_in_place_end:",
    "xor eax, eax",
    "pop rsi",
    "pop rdi",
    "ret",
    ".globl velo_read_in_place_fault",
    "velo_read_in_place_fault:",
    "mov eax, 1",
    "pop rsi",
    "pop rdi",
    "ret",
    ".seh_endproc",
    ".p2align 4",
    ".globl velo_read_in_place_avx2",
    ".def velo_read_in_place_avx2; .scl 2; .type 32; .endef",
    ".seh_proc velo_read_in_place_avx2",
    "velo_read_in_place_avx2:",
    "push rdi",
    ".seh_pushreg rdi",
    "push rsi",
    ".seh_pushreg rsi",
    ".seh_endprologue",
    "mov rdi, rcx",
    "mov rsi, rdx",
    "mov rcx, r8",
    ".globl velo_read_in_place_avx2_at",
    "velo_read_in_place_avx2_at:",
    "cmp rcx, 128",
    "jb 10f",
    "11:",
    "vmovdqu ymm0, ymmword ptr [rsi]",
    "vmovdqu ymm1, ymmword ptr [rsi + 32]",
    "vmovdqu ymm2, ymmword ptr [rsi + 64]",
    "vmovdqu ymm3, ymmword ptr [rsi + 96]",
    "vmovdqu ymmword ptr [rdi], ymm0",
    "vmovdqu ymmword ptr [rdi + 32], ymm1",
    "vmovdqu ymmword ptr [rdi + 64], ymm2",
    "vmovdqu ymmword ptr [rdi + 96], ymm3",
    "add rsi, 128",
    "add rdi, 128",
    "sub rcx, 128",
    "cmp rcx, 128",
    "jae 11b",
    "10:",
    "shr rcx, 5",
    "jz 2f",
    "1:",
    "vmovdqu ymm0, ymmword ptr [rsi]",
    "vmovdqu ymmword ptr [rdi], ymm0",
    "add rsi, 32",
    "add rdi, 32",
    "dec rcx",
    "jnz 1b",
    "2:",
    "vzeroupper",
    "mov rcx, r8",
    "and rcx, 31",
    "shr rcx, 3",
    "rep movsq",
    "mov rcx, r8",
    "and rcx, 7",
    "rep movsb",
    ".globl velo_read_in_place_avx2_end",
    "velo_read_in_place_avx2_end:",
    "xor eax, eax",
    "pop rsi",
    "pop rdi",
    "ret",
    ".globl velo_read_in_place_avx2_fault",
    "velo_read_in_place_avx2_fault:",
    "vzeroupper",
    "mov eax, 1",
    "pop rsi",
    "pop rdi",
    "ret",
    ".seh_endproc",
    ".p2align 4",
    ".globl velo_read_in_place_fast",
    ".def velo_read_in_place_fast; .scl 2; .type 32; .endef",
    ".seh_proc velo_read_in_place_fast",
    "velo_read_in_place_fast:",
    ".seh_endprologue",
    "mov rax, r8",
    ".globl velo_read_in_place_fast_at",
    "velo_read_in_place_fast_at:",
    "cmp rax, 256",
    "jb 30f",
    "mov r10, rcx",
    "neg r10",
    "and r10, 31",
    "jz 40f",
    "sub rax, r10",
    "test r10b, 1",
    "jz 22f",
    "movzx r9d, byte ptr [rdx]",
    "mov byte ptr [rcx], r9b",
    "add rdx, 1",
    "add rcx, 1",
    "22:",
    "test r10b, 2",
    "jz 23f",
    "movzx r9d, word ptr [rdx]",
    "mov word ptr [rcx], r9w",
    "add rdx, 2",
    "add rcx, 2",
    "23:",
    "test r10b, 4",
    "jz 24f",
    "mov r9d, dword ptr [rdx]",
    "mov dword ptr [rcx], r9d",
    "add rdx, 4",
    "add rcx, 4",
    "24:",
    "test r10b, 8",
    "jz 25f",
    "mov r9, qword ptr [rdx]",
    "mov qword ptr [rcx], r9",
    "add rdx, 8",
    "add rcx, 8",
    "25:",
    "test r10b, 16",
    "jz 40f",
    "vmovdqu xmm0, xmmword ptr [rdx]",
    "vmovdqu xmmword ptr [rcx], xmm0",
    "add rdx, 16",
    "add rcx, 16",
    "jmp 40f",
    "30:",
    "cmp rax, 128",
    "jb 50f",
    ".p2align 4",
    "40:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovdqu ymm2, ymmword ptr [rdx + 64]",
    "vmovdqu ymm3, ymmword ptr [rdx + 96]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "vmovdqu ymmword ptr [rcx + 32], ymm1",
    "vmovdqu ymmword ptr [rcx + 64], ymm2",
    "vmovdqu ymmword ptr [rcx + 96], ymm3",
    "add rdx, 128",
    "add rcx, 128",
    "sub rax, 128",
    "cmp rax, 128",
    "jae 40b",
    "50:",
    "test al, 64",
    "jz 52f",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "vmovdqu ymmword ptr [rcx + 32], ymm1",
    "add rdx, 64",
    "add rcx, 64",
    "52:",
    "test al, 32",
    "jz 53f",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "add rdx, 32",
    "add rcx, 32",
    "53:",
    "test al, 16",
    "jz 54f",
    "vmovdqu xmm0, xmmword ptr [rdx]",
    "vmovdqu xmmword ptr [rcx], xmm0",
    "add rdx, 16",
    "add rcx, 16",
    "54:",
    "test al, 8",
    "jz 55f",
    "mov r9, qword ptr [rdx]",
    "mov qword ptr [rcx], r9",
    "add rdx, 8",
    "add rcx, 8",
    "55:",
    "test al, 4",
    "jz 56f",
    "mov r9d, dword ptr [rdx]",
    "mov dword ptr [rcx], r9d",
    "add rdx, 4",
    "add rcx, 4",
    "56:",
    "test al, 2",
    "jz 57f",
    "movzx r9d, word ptr [rdx]",
    "mov word ptr [rcx], r9w",
    "add rdx, 2",
    "add rcx, 2",
    "57:",
    "test al, 1",
    "jz 58f",
    "movzx r9d, byte ptr [rdx]",
    "mov byte ptr [rcx], r9b",
    "58:",
    ".globl velo_read_in_place_fast_end",
    "velo_read_in_place_fast_end:",
    "vzeroupper",
    "xor eax, eax",
    "ret",
    ".globl velo_read_in_place_fast_fault",
    "velo_read_in_place_fast_fault:",
    "vzeroupper",
    "mov eax, 1",
    "ret",
    ".seh_endproc",
    ".p2align 4",
    ".globl velo_read_in_place_small",
    ".def velo_read_in_place_small; .scl 2; .type 32; .endef",
    ".seh_proc velo_read_in_place_small",
    "velo_read_in_place_small:",
    ".seh_endprologue",
    "test r8, r8",
    "jz 8f",
    ".globl velo_read_in_place_small_at",
    "velo_read_in_place_small_at:",
    "cmp r8, 16",
    "jae 4f",
    "cmp r8, 8",
    "jae 3f",
    "cmp r8, 4",
    "jae 2f",
    "mov r10, r8",
    "shr r10, 1",
    "movzx eax, byte ptr [rdx]",
    "movzx r9d, byte ptr [rdx + r10]",
    "movzx r11d, byte ptr [rdx + r8 - 1]",
    "mov byte ptr [rcx], al",
    "mov byte ptr [rcx + r10], r9b",
    "mov byte ptr [rcx + r8 - 1], r11b",
    "jmp 8f",
    "2:",
    "mov eax, dword ptr [rdx]",
    "mov r9d, dword ptr [rdx + r8 - 4]",
    "mov dword ptr [rcx], eax",
    "mov dword ptr [rcx + r8 - 4], r9d",
    "jmp 8f",
    "3:",
    "mov rax, qword ptr [rdx]",
    "mov r9, qword ptr [rdx + r8 - 8]",
    "mov qword ptr [rcx], rax",
    "mov qword ptr [rcx + r8 - 8], r9",
    "jmp 8f",
    "4:",
    "cmp r8, 32",
    "ja 5f",
    "vmovdqu xmm0, xmmword ptr [rdx]",
    "vmovdqu xmm1, xmmword ptr [rdx + r8 - 16]",
    "vmovdqu xmmword ptr [rcx], xmm0",
    "vmovdqu xmmword ptr [rcx + r8 - 16], xmm1",
    "jmp 8f",
    "5:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + r8 - 32]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "vmovdqu ymmword ptr [rcx + r8 - 32], ymm1",
    ".globl velo_read_in_place_small_end",
    "velo_read_in_place_small_end:",
    "vzeroupper",
    "8:",
    "xor eax, eax",
    "ret",
    ".globl velo_read_in_place_small_fault",
    "velo_read_in_place_small_fault:",
    "vzeroupper",
    "mov eax, 1",
    "ret",
    ".seh_endproc",
    ".p2align 4",
    ".globl velo_read_16_safe",
    ".def velo_read_16_safe; .scl 2; .type 32; .endef",
    ".seh_proc velo_read_16_safe",
    "velo_read_16_safe:",
    ".seh_endprologue",
    ".globl velo_read_16_safe_at",
    "velo_read_16_safe_at:",
    "movdqa xmm0, xmmword ptr [rdx]",
    "movdqa xmmword ptr [rcx], xmm0",
    ".globl velo_read_16_safe_end",
    "velo_read_16_safe_end:",
    "xor eax, eax",
    "ret",
    ".globl velo_read_16_safe_fault",
    "velo_read_16_safe_fault:",
    "mov eax, 1",
    "ret",
    ".seh_endproc",
);

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    /// Copies `len` bytes from `src` to `dst`; 0 if done, 1 if a page
    /// faulted (part of `dst` may be written). Callers must pass non-overlapping
    /// `[src, src + len)` and `[dst, dst + len)` ranges.
    fn velo_read_in_place(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn velo_read_in_place_avx2(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn velo_read_in_place_fast(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn velo_read_in_place_small(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn velo_read_16_safe(dst: *mut u8, src: *const u8) -> u32;
    /// The copy instruction range `[at, end)`, and where a fault in it goes on.
    static velo_read_in_place_at: u8;
    static velo_read_in_place_end: u8;
    static velo_read_in_place_fault: u8;
    static velo_read_in_place_avx2_at: u8;
    static velo_read_in_place_avx2_end: u8;
    static velo_read_in_place_avx2_fault: u8;
    static velo_read_in_place_fast_at: u8;
    static velo_read_in_place_fast_end: u8;
    static velo_read_in_place_fast_fault: u8;
    static velo_read_in_place_small_at: u8;
    static velo_read_in_place_small_end: u8;
    static velo_read_in_place_small_fault: u8;
    static velo_read_16_safe_at: u8;
    static velo_read_16_safe_end: u8;
    static velo_read_16_safe_fault: u8;
}

#[cfg(target_arch = "x86_64")]
const SMALL_COPY_BELOW: usize = 64;

#[cfg(target_arch = "x86_64")]
fn parse_vex128(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        let value = value.trim();
        ["1", "on", "true", "yes"]
            .iter()
            .any(|enabled| value.eq_ignore_ascii_case(enabled))
    })
}

#[cfg(all(test, target_arch = "x86_64"))]
static SMALL_COPIES: AtomicU64 = AtomicU64::new(0);

#[cfg(all(test, target_arch = "x86_64"))]
static VEX128_FORCED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_arch = "x86_64")]
fn vex128_small_copy() -> bool {
    #[cfg(test)]
    match VEX128_FORCED.load(Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_vex128(std::env::var("VELO_SAFECOPY_VEX128").ok().as_deref());
        tracing::info!(on, "VELO_SAFECOPY_VEX128 small in-place copies");
        on
    })
}

#[cfg(all(test, target_arch = "x86_64"))]
pub(crate) fn set_vex128_small_copy(enabled: bool) -> bool {
    let was = vex128_small_copy();
    VEX128_FORCED.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
    was
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn read_in_place(target: *mut u8, source: *const u8, length: usize) -> u32 {
    static HAS_AVX2: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let avx2 = *HAS_AVX2.get_or_init(|| std::arch::is_x86_feature_detected!("avx2"));
    let fast = avx2 && crate::w4::guest_read_fast();
    crate::w4::guest_read(length, fast);
    if avx2 && length < SMALL_COPY_BELOW && vex128_small_copy() {
        #[cfg(test)]
        SMALL_COPIES.fetch_add(1, Ordering::Relaxed);
        return unsafe { velo_read_in_place_small(target, source, length) };
    }
    if fast {
        return unsafe { velo_read_in_place_fast(target, source, length) };
    }
    // SAFETY: caller guarantees `dst` is writable for `len` bytes and VEH handler is installed.
    if avx2 && length >= 64 {
        unsafe { velo_read_in_place_avx2(target, source, length) }
    } else {
        unsafe { velo_read_in_place(target, source, length) }
    }
}

#[cfg(target_arch = "x86_64")]
fn install() {
    use windows_sys::Win32::Foundation::{
        EXCEPTION_ACCESS_VIOLATION, EXCEPTION_GUARD_PAGE, EXCEPTION_IN_PAGE_ERROR, NTSTATUS,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_fault(exception_pointers: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched and the
        // faulting thread's context.
        unsafe {
            let r = &*(*exception_pointers).ExceptionRecord;
            let code = r.ExceptionCode;
            let context = &mut *(*exception_pointers).ContextRecord;
            let rip = context.Rip as usize;
            let r16_at = std::ptr::addr_of!(velo_read_16_safe_at) as usize;
            let r16_end = std::ptr::addr_of!(velo_read_16_safe_end) as usize;
            if rip >= r16_at && rip < r16_end {
                if code == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
                    || code == EXCEPTION_IN_PAGE_ERROR as NTSTATUS
                    || code == EXCEPTION_GUARD_PAGE as NTSTATUS
                {
                    context.Rip = std::ptr::addr_of!(velo_read_16_safe_fault) as u64;
                    return EXCEPTION_CONTINUE_EXECUTION;
                }
                return EXCEPTION_CONTINUE_SEARCH;
            }
            if code != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
                && code != EXCEPTION_IN_PAGE_ERROR as NTSTATUS
            {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let location = std::ptr::addr_of!(velo_read_in_place_at) as usize;
            let finish = std::ptr::addr_of!(velo_read_in_place_end) as usize;
            let avx2_at = std::ptr::addr_of!(velo_read_in_place_avx2_at) as usize;
            let avx2_end = std::ptr::addr_of!(velo_read_in_place_avx2_end) as usize;
            if rip >= location && rip < finish {
                context.Rip = std::ptr::addr_of!(velo_read_in_place_fault) as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            if rip >= avx2_at && rip < avx2_end {
                context.Rip = std::ptr::addr_of!(velo_read_in_place_avx2_fault) as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            let fast_at = std::ptr::addr_of!(velo_read_in_place_fast_at) as usize;
            let fast_end = std::ptr::addr_of!(velo_read_in_place_fast_end) as usize;
            if rip >= fast_at && rip < fast_end {
                context.Rip = std::ptr::addr_of!(velo_read_in_place_fast_fault) as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            let small_at = std::ptr::addr_of!(velo_read_in_place_small_at) as usize;
            let small_end = std::ptr::addr_of!(velo_read_in_place_small_end) as usize;
            if rip >= small_at && rip < small_end {
                context.Rip = std::ptr::addr_of!(velo_read_in_place_small_fault) as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler reads the exception and moves only a thread that
    // faulted on our copy instruction to that routine's failure return.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_fault));
    });
}

/// Ensures the `velo_read_in_place` / `velo_read_in_place_avx2` vectored
/// exception handler is installed. Must be called outside `watch::GUARDS`
/// (never install a VEH while holding `GUARDS`).
#[inline]
pub(crate) fn ensure_installed() {
    #[cfg(target_arch = "x86_64")]
    install();
}

/// Whether `rip` lies inside either copy routine (`velo_read_in_place` or
/// `velo_read_in_place_avx2`). Used by `watch`'s VEH handlers (`on_write`,
/// `on_gap`) to pass faults directly to `safecopy::on_fault` without taking
/// `GUARDS` or `SPANS` (preventing self-deadlock when `write_in_place` runs
/// under `GUARDS`).
#[inline]
pub(crate) fn is_in_place_rip(rip: u64) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        let r = rip as usize;
        let location = std::ptr::addr_of!(velo_read_in_place_at) as usize;
        let finish = std::ptr::addr_of!(velo_read_in_place_end) as usize;
        let avx2_at = std::ptr::addr_of!(velo_read_in_place_avx2_at) as usize;
        let avx2_end = std::ptr::addr_of!(velo_read_in_place_avx2_end) as usize;
        let fast_at = std::ptr::addr_of!(velo_read_in_place_fast_at) as usize;
        let fast_end = std::ptr::addr_of!(velo_read_in_place_fast_end) as usize;
        let small_at = std::ptr::addr_of!(velo_read_in_place_small_at) as usize;
        let small_end = std::ptr::addr_of!(velo_read_in_place_small_end) as usize;
        (r >= location && r < finish)
            || (r >= avx2_at && r < avx2_end)
            || (r >= fast_at && r < fast_end)
            || (r >= small_at && r < small_end)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = rip;
        false
    }
}

/// Copies `len` bytes from `src` to `dst` in userspace with VEH fault recovery.
/// Caller must have called [`ensure_installed`] outside `watch::GUARDS`, opened
/// any write guards covering `[dst, dst + len)`, and blocked concurrent view
/// remaps (`watch::title_memory_reading_now`). Returns `false` if any page
/// faulted so the caller can fall back to `host::write_mapped`.
#[inline]
pub(crate) fn write_in_place(target: *mut u8, source: *const u8, length: usize) -> bool {
    if length == 0 {
        return true;
    }
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: `src` is a readable host slice of `len` bytes; `dst` is title
        // memory whose write guards were opened and whose remaps are held off;
        // any unexpected unmapped/read-only page faults inside
        // `[velo_read_in_place_at, end)` or `[velo_read_in_place_avx2_at, end)`
        // and returns `1` via `on_fault`.
        unsafe { read_in_place(target, source, length) == 0 }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (target, source, length);
        false
    }
}

/// Since the last frame-rate line, reads of title memory that went through
/// the kernel, by why, as (reads, bytes): 0 into title memory (a title
/// buffer copy), 1 unused, 2 the runtime was changing the
/// range's mapping, 3 the guards' lock was held, 4 view memory the guards
/// know but do not hold read-only now, 5 memory the guards do not keep.
pub(crate) static NOT_IN_PLACE: [[AtomicU64; 2]; 6] =
    [const { [const { AtomicU64::new(0) }; 2] }; 6];

/// Counts a read the kernel does, `why` as in [`NOT_IN_PLACE`].
pub(crate) fn not_in_place(reason: usize, length: usize) {
    NOT_IN_PLACE[reason][0].fetch_add(1, Ordering::Relaxed);
    NOT_IN_PLACE[reason][1].fetch_add(length as u64, Ordering::Relaxed);
}

/// How a copy or fill step's first read of title memory went
/// ([`step`]); the index of a row of [`STEPS`].
pub(crate) mod how {
    /// In place: views the runtime mapped show every byte ([`super::read`]).
    pub(crate) const VIEWS: u8 = 0;
    /// In place by the guards' rule (blocks read-only by our hand).
    pub(crate) const GUARDS: u8 = 1;
    /// Done on the card (`host::copy_late`, `host::fill_late`): no
    /// read on the CPU.
    #[cfg(feature = "diagnostics")]
    pub(crate) const CARD: u8 = 2;
    /// Through the kernel: the destination is title memory (a title buffer
    /// copy on the CPU), which is only written through it.
    pub(crate) const TITLE_DST: u8 = 3;
    /// Through the kernel: views do not show every byte and the guards'
    /// rule says no.
    pub(crate) const NOT_SHOWN: u8 = 4;
    /// Through the kernel: the runtime was changing the range's mapping.
    pub(crate) const CHANGING: u8 = 5;
    /// Through the kernel: the copy in place faulted (expected never).
    pub(crate) const FAULTED: u8 = 6;
    /// In place: the source lies whole in a heap of the title's committed
    /// at its reservation, for the run ([`super::read`]).
    pub(crate) const HEAPS: u8 = 7;
    /// No read of title memory (nothing to copy, or a diagnostics copy
    /// mode).
    pub(crate) const NONE: u8 = 8;
    #[cfg(feature = "diagnostics")]
    pub(crate) const N: usize = 9;
}

/// Outside a step.
const NOT_STEP: u8 = u8::MAX;

thread_local! {
    /// In a copy or fill step: [`how::NONE`] until its first read says how
    /// it went; [`NOT_STEP`] outside one.
    static STEP: std::cell::Cell<u8> = const { std::cell::Cell::new(NOT_STEP) };
}

/// While it lives, reads of title memory on this thread are a copy or
/// fill step's ([`step`]).
pub(crate) struct Step(());

impl Step {
    /// How the step's first read went ([`how`]).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn how(&self) -> u8 {
        STEP.with(|s| s.get())
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        STEP.with(|s| s.set(NOT_STEP));
    }
}

/// Reads of title memory on this thread are a copy or fill step's until
/// what it returns is dropped.
pub(crate) fn step() -> Step {
    STEP.with(|s| s.set(how::NONE));
    Step(())
}

/// Notes how a read went, if it is a step's first.
pub(crate) fn step_read(how: u8) {
    STEP.with(|s| {
        if s.get() == how::NONE {
            s.set(how);
        }
    });
}

/// Diagnostics: copy and fill steps since the last line, by producer
/// (`crate::host::StepFrom`) and [`how`] their first read went, as
/// (steps, bytes).
#[cfg(feature = "diagnostics")]
static STEPS: [[[AtomicU64; 2]; how::N]; crate::host::StepFrom::N] =
    [const { [const { [const { AtomicU64::new(0) }; 2] }; how::N] }; crate::host::StepFrom::N];

/// Diagnostics: counts a step of `from` of `len` bytes that went `how`.
#[cfg(feature = "diagnostics")]
pub(crate) fn count_step(step_from: crate::host::StepFrom, how: u8, length: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let table_row = &STEPS[step_from as usize][usize::from(how).min(how::N - 1)];
    table_row[0].fetch_add(1, Relaxed);
    table_row[1].fetch_add(length as u64, Relaxed);
}

/// Diagnostics: the steps' lines, one per producer that made steps, per
/// frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn steps_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    for from in crate::host::StepFrom::ALL {
        let r: Vec<[f64; 2]> = STEPS[from as usize]
            .iter()
            .map(|step| {
                [
                    step[0].swap(0, Relaxed) as f64 / frames,
                    step[1].swap(0, Relaxed) as f64 / 1e6 / frames,
                ]
            })
            .collect();
        let (steps, mb) = r
            .iter()
            .fold((0.0, 0.0), |(n, second), r| (n + r[0], second + r[1]));
        if steps == 0.0 {
            continue;
        }
        let kernel: f64 = [how::TITLE_DST, how::NOT_SHOWN, how::CHANGING, how::FAULTED]
            .iter()
            .map(|&item| r[usize::from(item)][0])
            .sum();
        let f = |number: u8| {
            let r = r[usize::from(number)];
            format!("{:.0} ({:.2} MB)", r[0], r[1])
        };
        tracing::debug!(
            "  copy and fill steps per frame, {}: {steps:.0} steps, {mb:.2} MB; in place by the runtime's views {}, \
             by the guards' rule {}, in a heap committed at its reservation {}; on the card {}; through the kernel {kernel:.0}: the destination title memory {}, \
             views not showing every byte {}, the runtime changing the mapping {}, the copy in place faulted {}; \
             no read {}",
            from.name(),
            f(how::VIEWS),
            f(how::GUARDS),
            f(how::HEAPS),
            f(how::CARD),
            f(how::TITLE_DST),
            f(how::NOT_SHOWN),
            f(how::CHANGING),
            f(how::FAULTED),
            f(how::NONE),
        );
    }
}

/// Copies `len` bytes of title memory at `src` to `dst` with the routine's
/// one instruction and nothing asked first: for a source the caller knows
/// committed (the fed heap's memory, `crate::heapfeed`, shown whole by the
/// runtime's views when its card buffer was made, and reserved for the
/// run), or for one that may be gone, where a failed read is the answer
/// (a piece's system copy in the streaming allocator's arena, read by the
/// rectangle expansion at submission: `crate::draw`). False if a page
/// faulted (the vectored handler's backstop; part of `dst` may be
/// written): the caller then reads through the kernel or gives up. `dst`
/// is mapped writable memory of ours of `len` bytes.
#[repr(align(16))]
pub(crate) struct Aligned16(pub(crate) [u8; 16]);

/// Reads 16 bytes from 16-byte aligned `src` into 16-byte aligned `dst` with a single aligned
/// `movdqa` load under the VEH backstop (Intel SDM §11.1.1 16-byte atomic load guarantee).
/// When `own_memory` is `false` (a placed heap not owned by our `Memory::zeroed`), requires the
/// range to satisfy the same committed / non-`PAGE_GUARD` readability contract as [`read`]
/// (`in_committed_heap` or `titleviews::shown`/`watch::read_only_why` under
/// `title_memory_reading_now`) before touching `src`, preventing `STATUS_GUARD_PAGE_VIOLATION`.
#[cfg(target_arch = "x86_64")]
fn is_committed_readable_non_guard(source: usize, length: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
        PAGE_WRITECOPY, VirtualQuery,
    };
    let Some(finish) = source.checked_add(length) else {
        return false;
    };
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: `mbi` is owned stack storage; `VirtualQuery` does not dereference `src`.
    let actual = unsafe {
        VirtualQuery(
            source as *const _,
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if actual < std::mem::size_of::<MEMORY_BASIC_INFORMATION>() || mbi.State != MEM_COMMIT {
        return false;
    }
    if (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) != 0 {
        return false;
    }
    const READABLE: u32 = PAGE_READONLY
        | PAGE_READWRITE
        | PAGE_WRITECOPY
        | PAGE_EXECUTE_READ
        | PAGE_EXECUTE_READWRITE
        | PAGE_EXECUTE_WRITECOPY;
    if (mbi.Protect & READABLE) == 0 {
        return false;
    }
    let region_base = mbi.BaseAddress as usize;
    let Some(region_end) = region_base.checked_add(mbi.RegionSize) else {
        return false;
    };
    source >= region_base && finish <= region_end
}

pub(crate) fn read_16_aligned_safe(
    source: *const u8,
    target: &mut Aligned16,
    own_memory: bool,
) -> bool {
    if source.is_null() || !(source as usize).is_multiple_of(16) {
        return false;
    }
    #[cfg(target_arch = "x86_64")]
    {
        install();
        if !own_memory && !is_committed_readable_non_guard(source as usize, 16) {
            return false;
        }
        // SAFETY: both `src` and `dst` are 16-byte aligned; `own_memory` is our own committed
        // `Memory::zeroed` heap and placed heaps passed `VirtualQuery` (`MEM_COMMIT`, readable,
        // non-`PAGE_GUARD`, full 16 B in region); VEH backstop handles any concurrent unmap.
        unsafe { velo_read_16_safe(target.0.as_mut_ptr(), source) == 0 }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = own_memory;
        crate::host::read_into(source, &mut target.0)
    }
}

/// Software-prefetches the leading cache lines of `[src, src + len)` into L1d
/// (`_MM_HINT_T0`) so batch copy loops overlap DDR5/L3 load latency across items.
///
/// On x86-64, `PREFETCHT0` is a fault-free architectural hint that never traps,
/// faults, or consumes `PAGE_GUARD` on unmapped or protected pages.
#[inline(always)]
pub(crate) fn prefetch_range(source: *const u8, length: usize) {
    if length == 0 {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        // SAFETY: `_mm_prefetch` emits `prefetcht0`, a read hint that never faults on any
        // virtual address and never sets PTE Dirty bits (a TLB walk on mapped pages may set
        // PTE Accessed bits only); `wrapping_add` avoids pointer-in-bounds preconditions.
        unsafe {
            _mm_prefetch(source.cast::<i8>(), _MM_HINT_T0);
            if length <= 64 {
                _mm_prefetch(source.wrapping_add(length - 1).cast::<i8>(), _MM_HINT_T0);
            } else if length <= 128 {
                _mm_prefetch(source.wrapping_add(64).cast::<i8>(), _MM_HINT_T0);
                _mm_prefetch(source.wrapping_add(length - 1).cast::<i8>(), _MM_HINT_T0);
            } else {
                _mm_prefetch(source.wrapping_add(64).cast::<i8>(), _MM_HINT_T0);
                _mm_prefetch(source.wrapping_add(128).cast::<i8>(), _MM_HINT_T0);
                _mm_prefetch(
                    source.wrapping_add((length - 1).min(192)).cast::<i8>(),
                    _MM_HINT_T0,
                );
                // Hardware stream prefetchers stop at 4 KiB virtual page boundaries;
                // pre-trigger the next 4 KiB page's dTLB walk + DRAM activate when straddling.
                let page_off = (source as usize) & 4095;
                if length > 4096 - page_off {
                    _mm_prefetch(
                        source.wrapping_add(4096 - page_off).cast::<i8>(),
                        _MM_HINT_T0,
                    );
                }
            }
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = source;
    }
}

pub(crate) fn copy_known(source: *const u8, target: *mut u8, length: usize) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        install();
        // SAFETY: `dst` is the caller's mapped writable memory of `len`
        // bytes; a fault reading the source goes to the failure return.
        unsafe { read_in_place(target, source, length) == 0 }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (source, target, length);
        false
    }
}

/// Copies `len` bytes of title memory at `src` to `dst` in place; false if
/// it did not (the source is not known readable, the runtime is changing
/// the range's mapping, or reads in place are off): the caller then reads
/// through the kernel. `dst` is mapped writable memory of ours of `len`
/// bytes.
///
/// A source that views the runtime mapped show whole is read in place,
/// whoever reads it. The guards' rule
/// ([`crate::watch::read_only_why`]) knows readable only what they made
/// read-only themselves; memory nothing guards would go to the kernel. A
/// view the runtime mapped and told of (`crate::titleviews::title_memory_view`) is
/// committed (`xmem` commits a reserved section's pages before it tells;
/// under Wine the section is committed whole) and read-write, or read-only
/// by the guards' hand; it stays so until the runtime changes the mapping,
/// which it does only under [`crate::watch::title_memory_remapping`] and
/// after taking the view out of the table
/// ([`crate::watch::title_memory_remapped`]). The read holds
/// [`crate::watch::title_memory_reading_now`] across the question and the
/// copy, so a view found there stays mapped until the bytes are read.
///
/// What it assumes, as the guards do: the title changes view memory's
/// mapping and protection only through the runtime. If not, the copy
/// faults, the vectored handler sends it to the failure return, and the
/// kernel reads the range (counted as "the copy faulted").
pub(crate) fn read(source: *const u8, target: *mut u8, length: usize) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        install();
        // A heap the title committed at its reservation: no view of the
        // runtime's, so nothing there is remapped or guarded and neither is
        // asked.
        if crate::regions::in_committed_heap(source as usize, length) {
            // SAFETY: `dst` is the caller's mapped writable memory of `len`
            // bytes; the source is committed readable memory of the
            // title's for the run (a fault goes to the failure return).
            let finished = crate::vmcalls::timed(
                || unsafe { read_in_place(target, source, length) } == 0,
                |_| crate::vmcalls::Vm::ReadInPlace,
            );
            step_read(if finished { how::HEAPS } else { how::FAULTED });
            return finished;
        }
        // While the runtime cannot change what the range shows; if it is
        // changing it now, the kernel reads it (and waits for it there).
        let Some(_held) = crate::watch::title_memory_reading_now(source as usize, length) else {
            not_in_place(2, length);
            step_read(how::CHANGING);
            return false;
        };
        // A source that views the runtime mapped show whole, asked while
        // the mapping holds still: a step's or any other reader's.
        let displayed = crate::titleviews::shown(source as usize, length);
        let claimed = if displayed {
            how::VIEWS
        } else {
            // Known readable, asked while the mapping holds still.
            let reason = crate::watch::read_only_why(source as usize, length);
            if reason != 0 {
                not_in_place(2 + usize::from(reason), length);
                step_read(how::NOT_SHOWN);
                return false;
            }
            how::GUARDS
        };
        // SAFETY: `dst` is the caller's mapped writable memory of `len`
        // bytes; the source's pages are committed and read-only by our
        // hand, or shown by views the runtime mapped committed, and stay
        // committed while `_held` is held.
        let finished = crate::vmcalls::timed(
            || unsafe { read_in_place(target, source, length) } == 0,
            |_| crate::vmcalls::Vm::ReadInPlace,
        );
        step_read(if finished { claimed } else { how::FAULTED });
        finished
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (source, target, length);
        false
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use std::ptr;
    use std::slice;
    use std::sync::Mutex;

    /// Verifies that BOTH the scalar (`< 64 B`, `velo_read_in_place`) and AVX2
    /// (`>= 64 B`, `velo_read_in_place_avx2`) paths cleanly recover via VEH
    /// without deadlocking when `write_in_place` faults on `PAGE_NOACCESS`
    /// while `watch::our_write` holds `watch::GUARDS`.
    static DISPATCH_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn write_in_place_faults_cleanly_under_our_write_both_scalar_and_avx2() {
        let _guard = DISPATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc,
            VirtualFree,
        };
        ensure_installed();
        // SAFETY: allocates a private 64 KiB `PAGE_NOACCESS` region and frees it at end of test.
        let noaccess = unsafe {
            VirtualAlloc(
                ptr::null(),
                64 << 10,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_NOACCESS,
            )
        } as *mut u8;
        assert!(!noaccess.is_null(), "VirtualAlloc PAGE_NOACCESS failed");
        let rw = unsafe {
            VirtualAlloc(
                ptr::null(),
                64 << 10,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        } as *mut u8;
        assert!(!rw.is_null(), "VirtualAlloc PAGE_READWRITE failed");

        // Trigger watch VEH installation outside our_write so both on_write and on_gap can fire.
        let _remap = crate::watch::title_memory_remapping(noaccess as usize, 64 << 10);
        drop(_remap);

        let small_source = [0xA5u8; 32];
        let large_source = [0x5Au8; 256];

        // Writing into PAGE_NOACCESS while `our_write` holds `GUARDS` MUST return false
        // (handled by `safecopy::on_fault`, skipped by `watch::on_write`/`on_gap`) and never deadlock.
        let (small_ok, large_ok) = crate::watch::our_write(noaccess as usize, 64 << 10, || {
            let write_in_place_result =
                write_in_place(noaccess, small_source.as_ptr(), small_source.len());
            let result = write_in_place(noaccess, large_source.as_ptr(), large_source.len());
            (write_in_place_result, result)
        });
        assert!(
            !small_ok,
            "scalar (<64B) write_in_place into PAGE_NOACCESS must fault cleanly"
        );
        assert!(
            !large_ok,
            "AVX2 (>=64B) write_in_place into PAGE_NOACCESS must fault cleanly"
        );

        // Writing into writable memory succeeds on both scalar and AVX2 paths.
        let (rw_small, rw_large) = crate::watch::our_write(rw as usize, 64 << 10, || {
            let write_in_place_result =
                write_in_place(rw, small_source.as_ptr(), small_source.len());
            let result = write_in_place(
                unsafe { rw.add(64) },
                large_source.as_ptr(),
                large_source.len(),
            );
            (write_in_place_result, result)
        });
        assert!(rw_small);
        assert!(rw_large);
        unsafe {
            assert_eq!(slice::from_raw_parts(rw, 32), &small_source);
            assert_eq!(slice::from_raw_parts(rw.add(64), 256), &large_source);
            VirtualFree(noaccess.cast(), 0, MEM_RELEASE);
            VirtualFree(rw.cast(), 0, MEM_RELEASE);
        }
    }

    const PAGE: usize = 4096;

    struct Fenced {
        base: *mut u8,
        pages: usize,
    }

    impl Fenced {
        fn new(pages: usize) -> Self {
            use windows_sys::Win32::System::Memory::{
                MEM_COMMIT, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc,
                VirtualProtect,
            };
            let everything = (pages + 1) * PAGE;
            let base = unsafe {
                VirtualAlloc(
                    ptr::null(),
                    everything,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_READWRITE,
                )
            } as *mut u8;
            assert!(!base.is_null());
            let mut previous = 0;
            assert!(
                unsafe {
                    VirtualProtect(
                        base.add(pages * PAGE).cast(),
                        PAGE,
                        PAGE_NOACCESS,
                        &mut previous,
                    )
                } != 0
            );
            Self { base, pages }
        }

        fn ending(&self, length: usize) -> *mut u8 {
            unsafe { self.base.add(self.pages * PAGE - length) }
        }

        fn open(&mut self) -> &mut [u8] {
            unsafe { slice::from_raw_parts_mut(self.base, self.pages * PAGE) }
        }
    }

    impl Drop for Fenced {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            unsafe { VirtualFree(self.base.cast(), 0, MEM_RELEASE) };
        }
    }

    fn pattern(number: usize) -> Vec<u8> {
        (0..number)
            .map(|index| (index.wrapping_mul(131) >> 3) as u8 ^ 0x5C)
            .collect()
    }

    fn has_avx2() -> bool {
        std::arch::is_x86_feature_detected!("avx2")
    }

    #[test]
    fn the_fast_copy_writes_each_byte_asked_and_no_other() {
        if !has_avx2() {
            return;
        }
        let source = pattern(8192);
        let lens = (0..=700).chain([1023, 1024, 1025, 4095, 4096, 4097, 6000]);
        for length in lens {
            for target_at in (0..40).step_by(if length > 700 { 7 } else { 1 }) {
                let source_at = (target_at * 5 + length) % 37;
                let mut actual = vec![0xEEu8; length + 96];
                let mut expected = actual.clone();
                expected[target_at..target_at + length]
                    .copy_from_slice(&source[source_at..source_at + length]);
                let failed = unsafe {
                    velo_read_in_place_fast(
                        actual.as_mut_ptr().add(target_at),
                        source.as_ptr().add(source_at),
                        length,
                    )
                };
                assert_eq!(failed, 0);
                assert!(
                    actual == expected,
                    "len {length} dst {target_at} src {source_at}"
                );
            }
        }
    }

    #[test]
    fn the_fast_copy_touches_nothing_past_its_ranges_and_fails_cleanly_past_them() {
        if !has_avx2() {
            return;
        }
        ensure_installed();
        let mut fenced = Fenced::new(2);
        let mut to = Fenced::new(2);
        let raw_bytes = pattern(2 * PAGE);
        fenced.open().copy_from_slice(&raw_bytes);
        let mut ours = vec![0u8; 2 * PAGE + 64];
        for length in (1..=600).chain([1024, 4096, 4097, 8000]) {
            let src = fenced.ending(length);
            ours.fill(0xEE);
            assert_eq!(
                unsafe { velo_read_in_place_fast(ours.as_mut_ptr().add(3), src, length) },
                0,
                "len {length}"
            );
            assert!(
                ours[3..3 + length] == raw_bytes[2 * PAGE - length..],
                "len {length}"
            );
            assert!(
                ours[..3]
                    .iter()
                    .chain(&ours[3 + length..])
                    .all(|&item| item == 0xEE),
                "len {length}"
            );
            to.open().fill(0xEE);
            let target = to.ending(length);
            assert_eq!(
                unsafe { velo_read_in_place_fast(target, raw_bytes.as_ptr().add(1), length) },
                0,
                "len {length}"
            );
            let stored = to.open();
            assert!(
                stored[2 * PAGE - length..] == raw_bytes[1..1 + length],
                "len {length}"
            );
            assert!(
                stored[..2 * PAGE - length].iter().all(|&item| item == 0xEE),
                "len {length}"
            );
            for over in [1, 9, 40] {
                let read_over = unsafe {
                    velo_read_in_place_fast(
                        ours.as_mut_ptr(),
                        fenced.ending(length).add(over),
                        length,
                    )
                };
                assert_eq!(read_over, 1, "a read {over} past the source, len {length}");
                let write_over = unsafe {
                    velo_read_in_place_fast(to.ending(length).add(over), raw_bytes.as_ptr(), length)
                };
                assert_eq!(
                    write_over, 1,
                    "a write {over} past the destination, len {length}"
                );
            }
        }
    }

    #[test]
    fn vex128_small_copy_defaults_off_and_parses_on_spellings() {
        assert!(!parse_vex128(None));
        for value in ["1", " on ", "TRUE", "\tYes\n"] {
            assert!(parse_vex128(Some(value)), "{value:?}");
        }
        for value in ["", "0", "off", "false", "no", "2", "enabled"] {
            assert!(!parse_vex128(Some(value)), "{value:?}");
        }
    }

    #[test]
    fn the_small_copy_writes_each_byte_asked_and_no_other() {
        if !has_avx2() {
            return;
        }
        let source = pattern(256);
        for length in 0..SMALL_COPY_BELOW {
            for target_at in 0..40 {
                let source_at = (target_at * 5 + length) % 37;
                let mut actual = vec![0xEEu8; length + 96];
                let mut expected = actual.clone();
                expected[target_at..target_at + length]
                    .copy_from_slice(&source[source_at..source_at + length]);
                let failed = unsafe {
                    velo_read_in_place_small(
                        actual.as_mut_ptr().add(target_at),
                        source.as_ptr().add(source_at),
                        length,
                    )
                };
                assert_eq!(failed, 0);
                assert!(
                    actual == expected,
                    "len {length} dst {target_at} src {source_at}"
                );
            }
        }
    }

    #[test]
    fn the_small_copy_touches_nothing_past_its_ranges_and_fails_cleanly_past_them() {
        if !has_avx2() {
            return;
        }
        ensure_installed();
        let mut fenced = Fenced::new(1);
        let mut to = Fenced::new(1);
        let raw_bytes = pattern(PAGE);
        fenced.open().copy_from_slice(&raw_bytes);
        let mut ours = vec![0u8; 256];
        for length in 1..SMALL_COPY_BELOW {
            ours.fill(0xEE);
            assert_eq!(
                unsafe {
                    velo_read_in_place_small(
                        ours.as_mut_ptr().add(3),
                        fenced.ending(length),
                        length,
                    )
                },
                0,
                "len {length}"
            );
            assert!(
                ours[3..3 + length] == raw_bytes[PAGE - length..],
                "len {length}"
            );
            assert!(
                ours[..3]
                    .iter()
                    .chain(&ours[3 + length..])
                    .all(|&item| item == 0xEE),
                "len {length}"
            );
            to.open().fill(0xEE);
            assert_eq!(
                unsafe {
                    velo_read_in_place_small(to.ending(length), raw_bytes.as_ptr().add(1), length)
                },
                0,
                "len {length}"
            );
            let stored = to.open();
            assert!(
                stored[PAGE - length..] == raw_bytes[1..1 + length],
                "len {length}"
            );
            assert!(
                stored[..PAGE - length].iter().all(|&item| item == 0xEE),
                "len {length}"
            );
            for over in [1, length.div_ceil(2), length, 40] {
                ours.fill(0xEE);
                let read_over = unsafe {
                    velo_read_in_place_small(
                        ours.as_mut_ptr(),
                        fenced.ending(length).add(over),
                        length,
                    )
                };
                assert_eq!(read_over, 1, "a read {over} past the source, len {length}");
                assert!(
                    ours.iter().all(|&our| our == 0xEE),
                    "a faulting read wrote, len {length} over {over}"
                );
                let write_over = unsafe {
                    velo_read_in_place_small(
                        to.ending(length).add(over),
                        raw_bytes.as_ptr(),
                        length,
                    )
                };
                assert_eq!(
                    write_over, 1,
                    "a write {over} past the destination, len {length}"
                );
            }
        }
    }

    #[test]
    fn read_in_place_copies_every_length_to_128_with_the_small_copy_on_and_off() {
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _guard = DISPATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        ensure_installed();
        let source = pattern(512);
        let was = set_vex128_small_copy(false);
        for enabled in [false, true] {
            set_vex128_small_copy(enabled);
            let earlier = SMALL_COPIES.load(std::sync::atomic::Ordering::Relaxed);
            for length in 0..=128 {
                for target_at in [0, 1, 7, 16, 31] {
                    let source_at = (target_at * 3 + length) % 29;
                    let mut actual = vec![0xEEu8; length + 64];
                    let mut expected = actual.clone();
                    expected[target_at..target_at + length]
                        .copy_from_slice(&source[source_at..source_at + length]);
                    let failed = unsafe {
                        read_in_place(
                            actual.as_mut_ptr().add(target_at),
                            source.as_ptr().add(source_at),
                            length,
                        )
                    };
                    assert_eq!(failed, 0, "on {enabled} len {length}");
                    assert!(
                        actual == expected,
                        "on {enabled} len {length} dst {target_at} src {source_at}"
                    );
                }
            }
            let small = SMALL_COPIES.load(std::sync::atomic::Ordering::Relaxed) - earlier;
            match (enabled, has_avx2()) {
                (true, true) => assert!(small >= 5 * SMALL_COPY_BELOW as u64, "{small}"),
                _ => assert_eq!(small, 0),
            }
        }
        set_vex128_small_copy(was);
    }

    #[test]
    fn the_small_copy_is_the_readers_copy_when_on_and_faults_cleanly_under_our_write() {
        if !has_avx2() {
            return;
        }
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _guard = DISPATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        ensure_installed();
        let mut fenced = Fenced::new(1);
        let mut destination = Fenced::new(1);
        let raw_bytes = pattern(PAGE);
        fenced.open().copy_from_slice(&raw_bytes);
        let _remap = crate::watch::title_memory_remapping(destination.base as usize, 2 * PAGE);
        drop(_remap);
        let was = set_vex128_small_copy(true);
        let small_at = std::ptr::addr_of!(velo_read_in_place_small_at) as u64;
        let small_end = std::ptr::addr_of!(velo_read_in_place_small_end) as u64;
        assert!(
            small_at < small_end && is_in_place_rip(small_at) && is_in_place_rip(small_end - 1)
        );
        assert!(!is_in_place_rip(small_end));
        let mut ours = vec![0u8; PAGE];
        for length in [1, 2, 3, 4, 7, 8, 15, 16, 17, 31, 32, 33, 48, 63] {
            assert!(
                copy_known(fenced.ending(length), ours.as_mut_ptr(), length),
                "len {length}"
            );
            assert!(ours[..length] == raw_bytes[PAGE - length..], "len {length}");
            assert!(
                !copy_known(
                    fenced.ending(length).wrapping_add(1),
                    ours.as_mut_ptr(),
                    length
                ),
                "len {length}"
            );
            let location = destination.ending(length);
            let (over, inside) =
                crate::watch::our_write(destination.base as usize, 2 * PAGE, || {
                    (
                        write_in_place(location.wrapping_add(1), raw_bytes.as_ptr(), length),
                        write_in_place(location, raw_bytes.as_ptr(), length),
                    )
                });
            assert!(inside && !over, "len {length}");
            assert!(
                destination.open()[PAGE - length..] == raw_bytes[..length],
                "len {length}"
            );
        }
        set_vex128_small_copy(was);
    }

    #[test]
    fn the_fast_copy_is_the_readers_copy_when_asked_and_faults_cleanly_under_our_write() {
        if !has_avx2() {
            return;
        }
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _guard = DISPATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let was_statistics = crate::w4::set_stats(true);
        ensure_installed();
        let mut fenced = Fenced::new(1);
        let mut destination = Fenced::new(1);
        let raw_bytes = pattern(PAGE);
        fenced.open().copy_from_slice(&raw_bytes);
        let _remap = crate::watch::title_memory_remapping(destination.base as usize, 2 * PAGE);
        drop(_remap);
        let (reads, fast) = (
            crate::w4::Count::GuestReads,
            crate::w4::Count::GuestReadsFast,
        );
        for enabled in [false, true] {
            let was = crate::w4::set_guest_read_fast(enabled);
            let earlier = [crate::w4::counted(reads), crate::w4::counted(fast)];
            let mut ours = vec![0u8; PAGE];
            for length in [1, 24, 63, 64, 200, 256, 300, 1000] {
                assert!(copy_known(fenced.ending(length), ours.as_mut_ptr(), length));
                assert!(ours[..length] == raw_bytes[PAGE - length..]);
                assert!(
                    !copy_known(
                        fenced.ending(length).wrapping_add(1),
                        ours.as_mut_ptr(),
                        length
                    ),
                    "len {length}"
                );
                let location = destination.ending(length);
                let (over, inside) =
                    crate::watch::our_write(destination.base as usize, 2 * PAGE, || {
                        (
                            write_in_place(location.wrapping_add(1), raw_bytes.as_ptr(), length),
                            write_in_place(location, raw_bytes.as_ptr(), length),
                        )
                    });
                assert!(inside && !over, "len {length}");
                assert!(destination.open()[PAGE - length..] == raw_bytes[..length]);
            }
            let counted = [
                crate::w4::counted(reads) - earlier[0],
                crate::w4::counted(fast) - earlier[1],
            ];
            crate::w4::set_guest_read_fast(was);
            assert_eq!(counted, [32, if enabled { 32 } else { 0 }]);
        }
        crate::w4::set_stats(was_statistics);
    }

    #[test]
    fn stage2_rrhit_cbv_guide_dims_under_guest_read_fast_and_guard_page_tail() {
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _guard = DISPATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        ensure_installed();

        struct GateRestore {
            was_stats: bool,
            was_fast: bool,
        }
        impl Drop for GateRestore {
            fn drop(&mut self) {
                crate::w4::set_guest_read_fast(self.was_fast);
                crate::w4::set_stats(self.was_stats);
            }
        }
        let _gate_restore = GateRestore {
            was_stats: crate::w4::set_stats(true),
            was_fast: crate::w4::set_guest_read_fast(false),
        };

        let mut fenced = Fenced::new(1);
        let base = fenced.base as usize;
        // Register the readable page in `titleviews` so `host::read_into` -> `safecopy::read`
        // takes the in-place fast copy path (`velo_read_in_place_fast` when `GUEST_READ_FAST=1`).
        struct ViewCleanup(usize, usize);
        impl Drop for ViewCleanup {
            fn drop(&mut self) {
                crate::titleviews::views_gone(self.0, self.1);
            }
        }
        crate::titleviews::title_memory_view(base, PAGE, 0x57A6_E200, 0);
        let _view_cleanup = ViewCleanup(base, PAGE);

        #[repr(align(32))]
        struct CbvSlots([[u32; 8]; 4]);
        let mut cbv_slots = CbvSlots([[0; 8]; 4]);
        let cb_handle = (&raw mut cbv_slots.0[0]) as u64;

        let bind_cbv = |address: u64, size: u32| {
            let desc = [address as u32, (address >> 32) as u32, size, 0];
            crate::descriptor::create_cbv(ptr::null_mut(), &desc, cb_handle);
            let crate::descriptor::View::Constant(got_address, got_size) =
                crate::descriptor::view_safe(cb_handle, true).expect("CBV recorded")
            else {
                panic!("expected View::Constant");
            };
            (got_address, got_size)
        };

        let cases: &[([u32; 2], [f32; 2], [u32; 2])] = &[
            ([2688, 1560], [2688.0, 1560.0], [2688, 1560]),
            ([3840, 2160], [3840.0, 2160.0], [3840, 2160]),
            ([1920, 1080], [960.0, 540.0], [960, 540]),
        ];

        let (reads, fast) = (
            crate::w4::Count::GuestReads,
            crate::w4::Count::GuestReadsFast,
        );
        for fast_on in [false, true] {
            crate::w4::set_guest_read_fast(fast_on);

            for &(source_size, dimensions, expected_active) in cases {
                let mut pair = [0u8; 8];
                pair[0..4].copy_from_slice(&dimensions[0].to_le_bytes());
                pair[4..8].copy_from_slice(&dimensions[1].to_le_bytes());

                // 1) Interior aligned CBV address: verify per-call fast-path delta directly.
                fenced.open()[64..72].copy_from_slice(&pair);
                let (address, sz) = bind_cbv((base + 64) as u64, 256);
                let b0 = [crate::w4::counted(reads), crate::w4::counted(fast)];
                let cbv_refl_size = crate::rrhit::read_cbv_refl_size(address, sz);
                let d0 = [
                    crate::w4::counted(reads) - b0[0],
                    crate::w4::counted(fast) - b0[1],
                ];
                assert_eq!(
                    cbv_refl_size,
                    Some(dimensions),
                    "interior CBV read failed (fast={fast_on})"
                );
                if has_avx2() {
                    assert_eq!(
                        d0,
                        [1, u64::from(fast_on)],
                        "interior CBV read-path delta mismatch (fast={fast_on})"
                    );
                }
                assert_eq!(
                    crate::rrhit::resolve_active_size(
                        source_size,
                        cbv_refl_size,
                        Some(source_size)
                    ),
                    Some(expected_active),
                );

                // 2) Exact guard-page tail boundary (`page_end - 8`): 8 readable bytes flush against PAGE_NOACCESS.
                fenced.open()[PAGE - 8..PAGE].copy_from_slice(&pair);
                let tail_address = fenced.ending(8) as u64;
                let (address, sz) = bind_cbv(tail_address, 8);
                let b1 = [crate::w4::counted(reads), crate::w4::counted(fast)];
                let cbv_refl_size = crate::rrhit::read_cbv_refl_size(address, sz);
                let d1 = [
                    crate::w4::counted(reads) - b1[0],
                    crate::w4::counted(fast) - b1[1],
                ];
                assert_eq!(
                    cbv_refl_size,
                    Some(dimensions),
                    "guard-page tail CBV read failed (fast={fast_on})"
                );
                if has_avx2() {
                    assert_eq!(
                        d1,
                        [1, u64::from(fast_on)],
                        "guard-page tail CBV read-path delta mismatch (fast={fast_on})"
                    );
                }
                assert_eq!(
                    crate::rrhit::resolve_active_size(
                        source_size,
                        cbv_refl_size,
                        Some(source_size)
                    ),
                    Some(expected_active),
                );
            }

            // 3) Straddling / past guard-page boundary must fault cleanly and feed its actual `None`
            //    result into `resolve_active_size` to suppress ambiguous full-res guides.
            for over in [1usize, 4, 7, 8] {
                let bad_address = fenced.ending(8).wrapping_add(over) as u64;
                let (address, sz) = bind_cbv(bad_address, 256);
                let cbv_refl_size = crate::rrhit::read_cbv_refl_size(address, sz);
                assert_eq!(
                    cbv_refl_size, None,
                    "straddling guard-page CBV read +{over} must fail cleanly (fast={fast_on})"
                );
                assert_eq!(
                    crate::rrhit::resolve_active_size(
                        [2688, 1560],
                        cbv_refl_size,
                        Some([2688, 1560])
                    ),
                    None,
                );
                // Also verify direct `copy_known` across the guard boundary under `GUEST_READ_FAST`.
                let mut scratch = [0u8; 8];
                assert!(
                    !copy_known(bad_address as *const u8, scratch.as_mut_ptr(), 8),
                    "copy_known +{over} must fault cleanly (fast={fast_on})"
                );
            }

            // 4) Null / undersized CBV guard rails.
            assert_eq!(crate::rrhit::read_cbv_refl_size(0, 256), None);
            assert_eq!(
                crate::rrhit::read_cbv_refl_size((base + 64) as u64, 7),
                None
            );
        }
    }

    #[test]
    fn prefetch_range_and_fast_copy_preserve_guard_pages_and_recover_on_fault() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_GUARD,
            PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect, VirtualQuery,
        };
        ensure_installed();

        // 3 pages: pages 0..2 RW, page 2 protected with PAGE_READWRITE | PAGE_GUARD.
        let allocation = unsafe {
            VirtualAlloc(
                ptr::null(),
                3 * PAGE,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        } as *mut u8;
        assert!(!allocation.is_null());
        struct GuardFree(*mut u8);
        impl Drop for GuardFree {
            fn drop(&mut self) {
                unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
            }
        }
        let _free = GuardFree(allocation);

        let raw_bytes = pattern(2 * PAGE);
        unsafe { slice::from_raw_parts_mut(allocation, 2 * PAGE).copy_from_slice(&raw_bytes) };
        let guard_page = unsafe { allocation.add(2 * PAGE) };
        let mut previous = 0u32;
        assert!(
            unsafe {
                VirtualProtect(
                    guard_page.cast(),
                    PAGE,
                    PAGE_READWRITE | PAGE_GUARD,
                    &mut previous,
                )
            } != 0
        );

        // 1) `prefetch_range` on null, freed (`MEM_FREE`), and directly on a `PAGE_GUARD` page
        //    must neither fault nor consume the one-shot `PAGE_GUARD` bit (runs even without AVX2).
        prefetch_range(ptr::null(), 0);
        prefetch_range(ptr::null(), 4096);
        let temporary =
            unsafe { VirtualAlloc(ptr::null(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }
                as *mut u8;
        assert!(!temporary.is_null());
        unsafe { VirtualFree(temporary.cast(), 0, MEM_RELEASE) };
        prefetch_range(temporary, 96);
        prefetch_range(temporary, 4096);

        prefetch_range(guard_page, 64);
        prefetch_range(guard_page, 96);
        prefetch_range(guard_page, 512);

        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        let mbi_size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
        let actual = unsafe { VirtualQuery(guard_page.cast(), &mut mbi, mbi_size) };
        assert_eq!(actual, mbi_size);
        assert_ne!(
            mbi.Protect & PAGE_GUARD,
            0,
            "prefetch_range must not consume PAGE_GUARD"
        );

        if !has_avx2() {
            let succeeded =
                unsafe { VirtualProtect(guard_page.cast(), PAGE, PAGE_NOACCESS, &mut previous) };
            assert_ne!(succeeded, 0);
            prefetch_range(guard_page, 96);
            return;
        }

        // 2) `prefetch_range` + fast copies (1..=8192 B, including 65..=128 and 129..=192)
        //    ending right at the PAGE_GUARD boundary must copy exact bytes and keep PAGE_GUARD.
        let mut target = vec![0xCCu8; 2 * PAGE + 64];
        for length in [
            1usize, 64, 96, 128, 129, 160, 192, 256, 511, 512, 1024, 4096, 8192,
        ] {
            for target_off in [0usize, 7, 19, 31] {
                target.fill(0xCC);
                let source_end = unsafe { allocation.add(2 * PAGE - length) };
                prefetch_range(source_end, length);
                let target_pointer = unsafe { target.as_mut_ptr().add(target_off) };
                let rc = unsafe { velo_read_in_place_fast(target_pointer, source_end, length) };
                assert_eq!(rc, 0, "len={length} dst_off={target_off}");
                assert_eq!(
                    &target[target_off..target_off + length],
                    &raw_bytes[2 * PAGE - length..]
                );
                let actual = unsafe { VirtualQuery(guard_page.cast(), &mut mbi, mbi_size) };
                assert_eq!(actual, mbi_size);
                assert_ne!(
                    mbi.Protect & PAGE_GUARD,
                    0,
                    "prefetch_range + fast copy len={length} dst={target_off} touched PAGE_GUARD"
                );
            }
        }

        // 3) Switch tail fence to PAGE_NOACCESS and verify `prefetch_range` fault-freedom
        //    on `PAGE_NOACCESS` plus partial-fault recovery in `velo_read_in_place_fast`.
        assert!(
            unsafe { VirtualProtect(guard_page.cast(), PAGE, PAGE_NOACCESS, &mut previous) } != 0
        );
        prefetch_range(guard_page, 64);
        prefetch_range(guard_page, 96);
        prefetch_range(guard_page, 512);
        for length in [512usize, 1024, 4096] {
            for over in [1usize, 64, 384] {
                let bad_source = unsafe { allocation.add(2 * PAGE - length + over) };
                let rc =
                    unsafe { velo_read_in_place_fast(target.as_mut_ptr(), bad_source, length) };
                assert_eq!(
                    rc, 1,
                    "VEH fault recovery failed (len={length}, over={over})"
                );
            }
        }
    }

    #[test]
    fn read_16_safe_catches_guard_page_toctou_without_terminating() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_GUARD, PAGE_READWRITE, VirtualAlloc,
            VirtualFree, VirtualProtect,
        };
        ensure_installed();
        let page =
            unsafe { VirtualAlloc(ptr::null(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!page.is_null());
        let mut previous = 0u32;
        assert!(
            unsafe { VirtualProtect(page, PAGE, PAGE_READWRITE | PAGE_GUARD, &mut previous) } != 0
        );
        // Simulate a concurrent VirtualProtect(PAGE_GUARD) landing after VirtualQuery:
        // calling `velo_read_16_safe` directly must catch EXCEPTION_GUARD_PAGE and return 1.
        let mut target = Aligned16([0u8; 16]);
        let rc = unsafe { velo_read_16_safe(target.0.as_mut_ptr(), page.cast()) };
        assert_eq!(
            rc, 1,
            "velo_read_16_safe must catch EXCEPTION_GUARD_PAGE cleanly"
        );
        unsafe { VirtualFree(page, 0, MEM_RELEASE) };
    }

    #[test]
    #[ignore = "timing"]
    fn guest_read_cost() {
        assert!(has_avx2());
        let source = pattern(1 << 16);
        let mut ours = vec![0u8; (1 << 16) + 64];
        let sizes = [
            8usize, 24, 48, 64, 96, 128, 200, 256, 384, 512, 1024, 2048, 4096, 16384,
        ];
        let ns = |fast: bool, size: usize, target_at: usize, ours: &mut [u8]| {
            let rounds = (64 << 20) / size.max(64);
            let mut samples: Vec<f64> = (0..5)
                .map(|_| {
                    let started = std::time::Instant::now();
                    for round in 0..rounds {
                        let src = unsafe { source.as_ptr().add(round & 7) };
                        let target = unsafe { ours.as_mut_ptr().add(target_at) };
                        let failed = unsafe {
                            if fast {
                                velo_read_in_place_fast(target, src, size)
                            } else if size >= 64 {
                                velo_read_in_place_avx2(target, src, size)
                            } else {
                                velo_read_in_place(target, src, size)
                            }
                        };
                        assert_eq!(std::hint::black_box(failed), 0);
                    }
                    started.elapsed().as_nanos() as f64 / rounds as f64
                })
                .collect();
            samples.sort_by(f64::total_cmp);
            samples[2]
        };
        let mut sums = [0.0; 2];
        for size in sizes {
            for target_at in [0, 13] {
                let (base, fast) = (
                    ns(false, size, target_at, &mut ours),
                    ns(true, size, target_at, &mut ours),
                );
                sums[0] += base;
                sums[1] += fast;
                println!(
                    "W4_GUEST_READ size={size} dst_at={target_at} base_ns={base:.2} fast_ns={fast:.2}"
                );
            }
        }
        println!(
            "W4_GUEST_READ_SUM base_ns={:.2} fast_ns={:.2}",
            sums[0], sums[1]
        );
    }

    #[test]
    #[ignore = "timing"]
    fn cold_dram_and_hot_cache_scatter_bench() {
        assert!(has_avx2(), "AVX2 required for safecopy benchmark");
        let _w4_guard = crate::w4::TEST_GATE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _guard = DISPATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        ensure_installed();

        assert!(
            crate::w4::guest_read_fast(),
            "shipping default must enable guest_read_fast"
        );
        const ARENA_BYTES: usize = 256 << 20; // 256 MiB (> 96 MiB V-Cache & > 64 MiB L3)
        const EVICT_BYTES: usize = 192 << 20; // 192 MiB eviction buffer (2x 96 MiB V-Cache)
        const SCRATCH_RING: usize = 32 << 10; // 32 KiB hot destination scratch ring
        const PREFETCH_AHEAD: usize = 6;
        const SAMPLES: usize = 7;

        // Allocate 256 MiB arena via VirtualAlloc (64 KiB aligned for `titleviews`).
        // Does not touch `crate::regions` or override shipping `VELO_W4_GUEST_READ_FAST` default.
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let arena_pointer = unsafe {
            VirtualAlloc(
                ptr::null(),
                ARENA_BYTES,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        } as *mut u8;
        assert!(!arena_pointer.is_null(), "VirtualAlloc 256 MiB failed");
        struct ArenaFree(*mut u8);
        impl Drop for ArenaFree {
            fn drop(&mut self) {
                unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
            }
        }
        let _arena_free = ArenaFree(arena_pointer);

        let data_words =
            unsafe { slice::from_raw_parts_mut(arena_pointer.cast::<u64>(), ARENA_BYTES / 8) };
        let mut random = 0x9E37_79B9_7F4A_7C15u64;
        for data_word in data_words.iter_mut() {
            random ^= random >> 12;
            random ^= random << 25;
            random ^= random >> 27;
            *data_word = random.wrapping_mul(0x2545_F491_4F6C_DD1D);
        }

        let arena_base = arena_pointer as usize;
        crate::titleviews::title_memory_view(arena_base, ARENA_BYTES, 0x57A6_E299, 0);
        struct BenchViewCleanup(usize, usize);
        impl Drop for BenchViewCleanup {
            fn drop(&mut self) {
                crate::titleviews::views_gone(self.0, self.1);
            }
        }
        let _view_cleanup = BenchViewCleanup(arena_base, ARENA_BYTES);

        let mut evict = vec![0x5Au64; EVICT_BYTES / 8];
        let mut flush_caches = |round: u64| {
            let mut running_sum = round;
            let mut i = 0usize;
            while i < evict.len() {
                let volatile = unsafe { ptr::read_volatile(evict.as_ptr().add(i)) };
                running_sum = running_sum.wrapping_add(volatile);
                unsafe { ptr::write_volatile(evict.as_mut_ptr().add(i), volatile.wrapping_add(1)) };
                i += 8;
            }
            std::hint::black_box(running_sum);
        };

        let mut target_buffer = vec![0u8; SCRATCH_RING + (64 << 10)];
        {
            let was = crate::w4::set_stats(true);
            let earlier = crate::w4::counted(crate::w4::Count::GuestReadsFast);
            let _step = step();
            crate::host::copy_mapped(
                target_buffer.as_mut_ptr(),
                arena_pointer.cast_const(),
                64,
                false,
            );
            let delta = crate::w4::counted(crate::w4::Count::GuestReadsFast) - earlier;
            crate::w4::set_stats(was);
            assert_eq!(delta, 1, "copy_mapped must take velo_read_in_place_fast_at");
        }

        let make_offsets = |maximum_length: usize, total: usize, random_seed: u64| -> Vec<usize> {
            let total_pages = (ARENA_BYTES - maximum_length - 4096) / 4096;
            let mut pages: Vec<usize> = (0..total_pages).collect();
            let mut s = random_seed | 1;
            for index in (1..pages.len()).rev() {
                s ^= s >> 12;
                s ^= s << 25;
                s ^= s >> 27;
                let j = (s.wrapping_mul(0x2545_F491_4F6C_DD1D) as usize) % (index + 1);
                pages.swap(index, j);
            }
            pages
                .into_iter()
                .take(total)
                .enumerate()
                .map(|(index, page)| page * 4096 + 192 + ((index * 37) & 63))
                .collect()
        };

        let median = |mut v: Vec<f64>| -> f64 {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };

        // 1) Cold-DRAM deferred `Step::Fill` submission batch A/B (`host::copy_mapped` ->
        //    `safecopy::read` -> `velo_read_in_place_fast_at`): no prefetch vs lookahead 6.
        for &(size, total) in &[
            (64usize, 8192usize),
            (256, 8192),
            (1024, 8192),
            (4096, 4096),
            (16384, 2048),
        ] {
            let offsets = make_offsets(size, total, 0xBA7C_0000 ^ (size as u64));
            let mut base_samples = Vec::with_capacity(SAMPLES);
            let mut pref_samples = Vec::with_capacity(SAMPLES);
            for index in 0..SAMPLES {
                flush_caches(100 + index as u64);
                let started = std::time::Instant::now();
                for (this_index, &off) in offsets.iter().enumerate() {
                    let target_off = (this_index * 256) & (SCRATCH_RING - 1);
                    let _step = step();
                    crate::host::copy_mapped(
                        unsafe { target_buffer.as_mut_ptr().add(target_off) },
                        unsafe { arena_pointer.add(off) },
                        size,
                        false,
                    );
                }
                base_samples.push(started.elapsed().as_nanos() as f64 / total as f64);
                std::hint::black_box(&target_buffer);

                flush_caches(200 + index as u64);
                let started = std::time::Instant::now();
                for &off in offsets.iter().take(PREFETCH_AHEAD) {
                    prefetch_range(unsafe { arena_pointer.add(off) }, size);
                }
                for (this_index, &off) in offsets.iter().enumerate() {
                    if let Some(&next_off) = offsets.get(this_index + PREFETCH_AHEAD) {
                        prefetch_range(unsafe { arena_pointer.add(next_off) }, size);
                    }
                    let target_off = (this_index * 256) & (SCRATCH_RING - 1);
                    let _step = step();
                    crate::host::copy_mapped(
                        unsafe { target_buffer.as_mut_ptr().add(target_off) },
                        unsafe { arena_pointer.add(off) },
                        size,
                        false,
                    );
                }
                pref_samples.push(started.elapsed().as_nanos() as f64 / total as f64);
                std::hint::black_box(&target_buffer);
            }
            let base_ns = median(base_samples);
            let pref_ns = median(pref_samples);
            let base_gbps = (size as f64) / base_ns;
            let pref_gbps = (size as f64) / pref_ns;
            let speedup_pct = (base_ns / pref_ns - 1.0) * 100.0;
            println!(
                "BENCH_AB suite=COLD_BATCH_COPY_MAPPED size={size} count={total} \
                 base_ns={base_ns:.2} base_gbps={base_gbps:.3} \
                 pref_ns={pref_ns:.2} pref_gbps={pref_gbps:.3} speedup_pct={speedup_pct:+.1}"
            );
        }

        // 2) Mixed copy-size distribution (50% 64B, 25% 256B, 12.5% 1KiB, 8.5% 4KiB, 4% 16KiB).
        {
            let total = 8192usize;
            let offsets = make_offsets(16384, total, 0xABCD_1234);
            let sizes: Vec<usize> = (0..total)
                .map(|index| match index % 200 {
                    0..=99 => 64,
                    100..=149 => 256,
                    150..=174 => 1024,
                    175..=191 => 4096,
                    _ => 16384,
                })
                .collect();
            let average_bytes = sizes.iter().sum::<usize>() as f64 / total as f64;
            let mut base_samples = Vec::with_capacity(SAMPLES);
            let mut pref_samples = Vec::with_capacity(SAMPLES);
            for index in 0..SAMPLES {
                flush_caches(300 + index as u64);
                let started = std::time::Instant::now();
                for this_index in 0..total {
                    let target_off = (this_index * 256) & (SCRATCH_RING - 1);
                    let _step = step();
                    crate::host::copy_mapped(
                        unsafe { target_buffer.as_mut_ptr().add(target_off) },
                        unsafe { arena_pointer.add(offsets[this_index]) },
                        sizes[this_index],
                        false,
                    );
                }
                base_samples.push(started.elapsed().as_nanos() as f64 / total as f64);

                flush_caches(400 + index as u64);
                let started = std::time::Instant::now();
                for this_index in 0..PREFETCH_AHEAD.min(total) {
                    prefetch_range(
                        unsafe { arena_pointer.add(offsets[this_index]) },
                        sizes[this_index],
                    );
                }
                for this_index in 0..total {
                    if this_index + PREFETCH_AHEAD < total {
                        let next_source =
                            unsafe { arena_pointer.add(offsets[this_index + PREFETCH_AHEAD]) };
                        prefetch_range(next_source, sizes[this_index + PREFETCH_AHEAD]);
                    }
                    let target_off = (this_index * 256) & (SCRATCH_RING - 1);
                    let _step = step();
                    crate::host::copy_mapped(
                        unsafe { target_buffer.as_mut_ptr().add(target_off) },
                        unsafe { arena_pointer.add(offsets[this_index]) },
                        sizes[this_index],
                        false,
                    );
                }
                pref_samples.push(started.elapsed().as_nanos() as f64 / total as f64);
            }
            let base_ns = median(base_samples);
            let pref_ns = median(pref_samples);
            let base_gbps = average_bytes / base_ns;
            let pref_gbps = average_bytes / pref_ns;
            let speedup_pct = (base_ns / pref_ns - 1.0) * 100.0;
            println!(
                "BENCH_AB suite=COLD_BATCH_COPY_MAPPED size=MIXED count={total} \
                 base_ns={base_ns:.2} base_gbps={base_gbps:.3} \
                 pref_ns={pref_ns:.2} pref_gbps={pref_gbps:.3} speedup_pct={speedup_pct:+.1}"
            );
        }

        // 3) Hot-L1 (16 KiB) & Hot-L2 (256 KiB) A/B measuring actual `prefetch_range` overhead
        //    on warm cache hits (interleaved A-B-B-A across `copy_known` and `safecopy::read`).
        for &(suite, ws_bytes) in &[
            ("HOT_L1_BATCH_AB", 16 << 10),
            ("HOT_L2_BATCH_AB", 256 << 10),
        ] {
            let bit_mask = (ws_bytes / 2) - 1;
            for &size in &[64usize, 96, 256, 1024, 4096] {
                let iters = if size <= 1024 {
                    131_072usize
                } else {
                    32_768usize
                };
                for index in 0..1024 {
                    let off = (index * 64) & bit_mask;
                    assert!(read(
                        unsafe { arena_pointer.add(off) },
                        target_buffer.as_mut_ptr(),
                        size
                    ));
                }
                let mut base_samples = Vec::with_capacity(SAMPLES);
                let mut pref_samples = Vec::with_capacity(SAMPLES);
                for index in 0..SAMPLES {
                    let run_base = |target_buffer: &mut [u8]| {
                        let started = std::time::Instant::now();
                        for this_index in 0..iters {
                            let off = (this_index * 64) & bit_mask;
                            let target_off = (this_index * 128) & 4095;
                            let succeeded = read(
                                unsafe { arena_pointer.add(off) },
                                unsafe { target_buffer.as_mut_ptr().add(target_off) },
                                size,
                            );
                            std::hint::black_box(succeeded);
                        }
                        started.elapsed().as_nanos() as f64 / iters as f64
                    };
                    let run_pref = |target_buffer: &mut [u8]| {
                        let started = std::time::Instant::now();
                        for this_index in 0..PREFETCH_AHEAD {
                            let off = (this_index * 64) & bit_mask;
                            prefetch_range(unsafe { arena_pointer.add(off) }, size);
                        }
                        for this_index in 0..iters {
                            let next_off = ((this_index + PREFETCH_AHEAD) * 64) & bit_mask;
                            prefetch_range(unsafe { arena_pointer.add(next_off) }, size);
                            let off = (this_index * 64) & bit_mask;
                            let target_off = (this_index * 128) & 4095;
                            let succeeded = read(
                                unsafe { arena_pointer.add(off) },
                                unsafe { target_buffer.as_mut_ptr().add(target_off) },
                                size,
                            );
                            std::hint::black_box(succeeded);
                        }
                        started.elapsed().as_nanos() as f64 / iters as f64
                    };
                    if index % 2 == 0 {
                        base_samples.push(run_base(&mut target_buffer));
                        pref_samples.push(run_pref(&mut target_buffer));
                    } else {
                        pref_samples.push(run_pref(&mut target_buffer));
                        base_samples.push(run_base(&mut target_buffer));
                    }
                }
                let base_ns = median(base_samples);
                let pref_ns = median(pref_samples);
                let base_gbps = (size as f64) / base_ns;
                let pref_gbps = (size as f64) / pref_ns;
                let delta_pct = (base_ns / pref_ns - 1.0) * 100.0;
                println!(
                    "BENCH_AB suite={suite} size={size} count={iters} \
                     base_ns={base_ns:.2} base_gbps={base_gbps:.3} \
                     pref_ns={pref_ns:.2} pref_gbps={pref_gbps:.3} speedup_pct={delta_pct:+.1}"
                );
            }
        }
    }
}
