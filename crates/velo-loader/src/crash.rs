//! Names the faulting code when title code crashes.
//!
//! A vectored handler sees every exception first, so it only prints the
//! kinds that end a process (access violations and the like, and
//! breakpoints: titles assert with `int3`, fatal without a debugger) as
//! first-chance, since a handler may still take them (ntdll's loader does
//! with its own probes). What nobody handles, of any kind (an uncaught C++
//! exception too), is reported from the unhandled-exception filter
//! (`report_unhandled`, which the runtime calls ahead of the title's own)
//! and appended to the crash log, with the title's last debug output, which
//! often states the reason. Panics of ours go to the crash log too.

use crate::console_insn;
use crate::fixup_miss;
use crate::stacks;
use crate::tls;
use std::collections::VecDeque;
use std::env;
use std::ffi;
use std::ffi::CStr;
use std::fs::OpenOptions;
use std::mem;
use std::panic;
use std::path::PathBuf;
use std::process;
use std::ptr;
use std::ptr::null_mut;
use std::slice;
use std::sync::Mutex;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
use velo_core::logging;
use windows_sys::Win32;
use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT, EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_PRIV_INSTRUCTION, EXCEPTION_STACK_OVERFLOW, HMODULE,
};

use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS, M128A, RtlLookupFunctionEntry,
    RtlVirtualUnwind, SetUnhandledExceptionFilter, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;
/// Frames listed per report.
pub(crate) const MAX_FRAMES: usize = 40;

/// The file crash reports are appended to, besides being printed.
static LOG: OnceLock<PathBuf> = OnceLock::new();

/// Also appends every unhandled-exception report and panic to `file`, so a
/// crash can be read after the console is gone.
pub fn log_crashes_to(file: PathBuf) {
    if LOG.set(file).is_ok() {
        let print = panic::take_hook();
        panic::set_hook(Box::new(move |details| {
            print(details);
            append_to_log(&format!(
                "velo: panic on thread {:?}: {details}\n{}",
                thread::current().name().unwrap_or("?"),
                title_output()
            ));
        }));
    }
}

/// Appends a failure that is not an exception (the host GPU's) to the crash
/// log, with the title's last debug output, and prints it.
pub fn log_crash(contents: &str) {
    let contents = format!(
        "{contents}
{}",
        title_output()
    );
    eprint!("{contents}");
    append_to_log(&contents);
}

fn append_to_log(contents: &str) {
    use std::io::Write;
    let Some(file) = LOG.get() else { return };
    let current_time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_secs());
    let opened = OpenOptions::new().create(true).append(true).open(file);
    if let Ok(mut this_opened) = opened {
        let _ = write!(
            this_opened,
            "unix time {current_time}, process {}\n{contents}\n",
            process::id()
        );
    }
}

/// The title's last lines of debug output, kept for crash reports.
static SAID: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
const SAID_LINES: usize = 8;

/// Keeps a line of the title's debug output for the next crash report.
pub fn note_title_output(text_line: &str) {
    if text_line.is_empty() {
        return;
    }
    let mut said = SAID.lock().unwrap_or_else(|error| error.into_inner());
    if said.len() == SAID_LINES {
        said.pop_front();
    }
    said.push_back(text_line.to_owned());
}

/// The kept lines, one per report line; nothing if another thread holds
/// them (it may be the one that faulted).
fn title_output() -> String {
    let Ok(said) = SAID.try_lock() else {
        return String::new();
    };
    said.iter()
        .map(|this_said| format!("  title said: {this_said}\n"))
        .collect()
}

/// Installs the handlers; call once before running title code.
pub fn report_crashes() {
    unsafe extern "system" fn filter(exception_pointers: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        unsafe { report_unhandled(exception_pointers) };
        logging::flush(Duration::from_secs(2));
        EXCEPTION_CONTINUE_SEARCH
    }
    console_insn::configure();
    // SAFETY: registers handlers that only read the exception they are
    // given; the title's own filter, once it sets one, takes the place of
    // ours and calls `report_unhandled` first.
    unsafe {
        AddVectoredExceptionHandler(0, Some(handler));
        SetUnhandledExceptionFilter(Some(filter));
    }
    #[cfg(feature = "diagnostics")]
    crate::tls_watch::install();
}

pub(crate) fn handle_console_insns_first() {
    static ADDED: Once = Once::new();
    ADDED.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(console_insn_handler));
    });
}

unsafe extern "system" fn console_insn_handler(exception_pointers: *mut EXCEPTION_POINTERS) -> i32 {
    if exception_pointers.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let pointers = unsafe { &*exception_pointers };
    if pointers.ExceptionRecord.is_null() || pointers.ContextRecord.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    if unsafe { (*pointers.ExceptionRecord).ExceptionCode } != EXCEPTION_ILLEGAL_INSTRUCTION {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    if unsafe { console_insn::emulate(&mut *pointers.ContextRecord) } != 0
        || unsafe { emulate_amd_only(exception_pointers) }
    {
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    EXCEPTION_CONTINUE_SEARCH
}

/// What the vectored handler reports as it happens.
const FATAL: [i32; 6] = [
    EXCEPTION_ACCESS_VIOLATION,
    EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_PRIV_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO,
    EXCEPTION_STACK_OVERFLOW,
    EXCEPTION_BREAKPOINT,
];

/// Console CPUs are Zen 2: titles use AMD-only instructions Intel CPUs
/// lack. Does their job instead: `clzero` (`0f 01 fc`) zeroes the 64-byte
/// line at `rax`; `monitorx`/`mwaitx` (`0f 01 fa`/`fb`) are wait hints, so
/// a spin loop around them works with mwaitx as a yield.
unsafe fn emulate_amd_only(exception_pointers: *mut EXCEPTION_POINTERS) -> bool {
    // SAFETY: the system passes valid exception pointers. The faulting
    // instruction's first byte was readable when the CPU fetched it, and
    // with it the rest of its page; that it still is rests on the title
    // not unmapping or protecting code another of its threads is running
    // (as `console_insn::emulate`, which reads it first, rests on it).
    unsafe {
        let record = &*(*exception_pointers).ExceptionRecord;
        let context = &mut *(*exception_pointers).ContextRecord;
        if record.ExceptionCode != EXCEPTION_ILLEGAL_INSTRUCTION {
            return false;
        }
        let code = context.Rip as *const u8;
        // Only bytes inside the faulting instruction's page are read, by
        // every form below: the next page may not be mapped, and an
        // instruction the CPU refused may be one byte long.
        let space_left = 0x1000 - (context.Rip as usize & 0xfff);
        let mut raw_bytes = [0u8; 32];
        let n = space_left.min(raw_bytes.len());
        ptr::copy_nonoverlapping(code, raw_bytes.as_mut_ptr(), n);
        match raw_bytes[..n] {
            [0x0f, 0x01, 0xfc, ..] => ((context.Rax & !63) as *mut u8).write_bytes(0, 64),
            [0x0f, 0x01, 0xfa, ..] => {}
            [0x0f, 0x01, 0xfb, ..] => thread::yield_now(),
            _ => {
                if let Some(pass) = clwb_loop(&raw_bytes[..n])
                    && let Some(finish) =
                        clwb_loop_end(*gpr(context, pass.base), *gpr(context, pass.limit))
                {
                    // A whole write-back loop in one exception (see `clwb_loop`).
                    let limit = *gpr(context, pass.limit);
                    *gpr(context, pass.base) = finish;
                    let flag_bits = cmp_flags(finish, limit);
                    context.EFlags = context.EFlags & !CMP_FLAGS | flag_bits;
                    context.Rip += pass.len as u64;
                    return true;
                }
                if let Some(length) = clwb_len(&raw_bytes[..n]) {
                    // A write-back hint: the PC's memory is coherent, so it has nothing to do.
                    context.Rip += length as u64;
                    return true;
                }
                let Some(length) =
                    sse4a(&raw_bytes[..n], &mut context.Anonymous.FltSave.XmmRegisters)
                else {
                    return false;
                };
                context.Rip += length as u64;
                return true;
            }
        }
        context.Rip += 3;
    }
    true
}

/// `clwb m8` (`66 [rex] 0f ae /6`, a memory operand), which Intel CPUs before
/// Ice Lake lack: its length, or `None` for any other instruction or one
/// that does not end inside `code` (the bytes read of the faulting page).
fn clwb_len(code: &[u8]) -> Option<usize> {
    let location = if *code.get(1)? & 0xf0 == 0x40 { 2 } else { 1 };
    if *code.first()? != 0x66 || code.get(location..location + 2)? != [0x0f, 0xae] {
        return None;
    }
    let modrm = *code.get(location + 2)?;
    let (chosen_mode, rm) = (modrm >> 6, modrm & 7);
    if chosen_mode == 3 || (modrm >> 3) & 7 != 6 {
        return None;
    }
    let mut length = location + 3;
    let mut base = rm;
    if rm == 4 {
        base = *code.get(length)? & 7;
        length += 1;
    }
    length += match chosen_mode {
        0 if rm == 5 || (rm == 4 && base == 5) => 4,
        1 => 1,
        2 => 4,
        _ => 0,
    };
    (length <= code.len()).then_some(length)
}

/// A `clwb` write-back loop as the title's compilers build it, one cache line a
/// pass (`base` and `limit` any registers):
///
/// ```text
/// top: clwb [base]
///      add  base, 0x40
///      cmp  base, limit
///      jbe  top
/// ```
///
/// An exception costs about a microsecond and the title writes back whole
/// buffers this way while it loads, so the loop is done in one: `clwb` has
/// nothing to do on the PC, `base` ends past `limit` as the last pass leaves it.
struct ClwbLoop {
    base: u8,
    limit: u8,
    /// Bytes from `clwb` to the instruction after `jbe`.
    len: usize,
}

/// The `base` a [`clwb_loop`] leaves when it ends without `add base, 0x40`
/// carrying past `u64::MAX`, or `None` if it would (the loop is then left to
/// the processor, its `clwb` done alone).
fn clwb_loop_end(base: u64, limit: u64) -> Option<u64> {
    let step = if base <= limit {
        ((limit - base) / 64 + 1).checked_mul(64)?
    } else {
        64
    };
    let finish = base.checked_add(step)?;
    (finish > limit).then_some(finish)
}

fn clwb_loop(code: &[u8]) -> Option<ClwbLoop> {
    // clwb [base]: 66 [40|41] 0f ae, ModRM mod 00, reg 6, no SIB or displacement.
    let (rex, location) = match code.get(1)? {
        0x40 | 0x41 => (code[1], 2),
        _ => (0, 1),
    };
    if *code.first()? != 0x66 || code.get(location..location + 2)? != [0x0f, 0xae] {
        return None;
    }
    let modrm = *code.get(location + 2)?;
    let rm = modrm & 7;
    if modrm >> 6 != 0 || (modrm >> 3) & 7 != 6 || rm == 4 || rm == 5 {
        return None;
    }
    let base = rm | (rex & 1) << 3;
    // add base, 0x40: REX.W(+B) 83 /0 ib.
    let add = location + 3;
    if *code.get(add..add + 4)? != [0x48 | base >> 3, 0x83, 0xc0 | (base & 7), 0x40] {
        return None;
    }
    // cmp base, limit: REX.W 39 /r with base in r/m.
    let cmp = add + 4;
    let &[cmp_rex @ 0x48..=0x4f, 0x39, cmp_modrm] = code.get(cmp..cmp + 3)? else {
        return None;
    };
    if cmp_modrm >> 6 != 3 || (cmp_modrm & 7 | (cmp_rex & 1) << 3) != base {
        return None;
    }
    let limit = (cmp_modrm >> 3) & 7 | (cmp_rex & 4) << 1;
    // jbe top.
    let jump = cmp + 3;
    let length = jump + 2;
    if *code.get(jump)? != 0x76 || i64::from(*code.get(jump + 1)? as i8) != -(length as i64) {
        return None;
    }
    (limit != base).then_some(ClwbLoop {
        base,
        limit,
        len: length,
    })
}

/// The general register numbered `n` as instructions encode it.
fn gpr(context: &mut CONTEXT, number: u8) -> &mut u64 {
    match number & 15 {
        0 => &mut context.Rax,
        1 => &mut context.Rcx,
        2 => &mut context.Rdx,
        3 => &mut context.Rbx,
        4 => &mut context.Rsp,
        5 => &mut context.Rbp,
        6 => &mut context.Rsi,
        7 => &mut context.Rdi,
        8 => &mut context.R8,
        9 => &mut context.R9,
        10 => &mut context.R10,
        11 => &mut context.R11,
        12 => &mut context.R12,
        13 => &mut context.R13,
        14 => &mut context.R14,
        _ => &mut context.R15,
    }
}

/// The status flags `cmp a, b` leaves (CF, PF, AF, ZF, SF, OF) as `EFLAGS` bits.
fn cmp_flags(number: u64, this_number: u64) -> u32 {
    let wrapping_sub_result = number.wrapping_sub(this_number);
    u32::from(number < this_number)
        | u32::from((wrapping_sub_result as u8).count_ones().is_multiple_of(2)) << 2
        | (((number ^ this_number ^ wrapping_sub_result) >> 4) as u32 & 1) << 4
        | u32::from(wrapping_sub_result == 0) << 6
        | ((wrapping_sub_result >> 63) as u32) << 7
        | ((((number ^ this_number) & (number ^ wrapping_sub_result)) >> 63) as u32) << 11
}
const CMP_FLAGS: u32 = 0x8d5;

/// SSE4a's `extrq`/`insertq` (register forms, the only ones there are) on
/// the saved XMM registers; returns the instruction's length, or `None`
/// for any other instruction or one that does not end inside `code` (the
/// bytes read of the faulting page).
fn sse4a(code: &[u8], xmm: &mut [M128A; 16]) -> Option<usize> {
    let b = |number: usize| code.get(number).copied();
    let prefix = b(0)?;
    if !matches!(prefix, 0x66 | 0xf2) {
        return None;
    }
    let (rex, at) = if b(1)? & 0xf0 == 0x40 {
        (b(1)?, 2)
    } else {
        (0, 1)
    };
    if b(at)? != 0x0f || !matches!(b(at + 1)?, 0x78 | 0x79) {
        return None;
    }
    let modrm = b(at + 2)?;
    if modrm >> 6 != 3 {
        return None;
    }
    let dst = usize::from((modrm >> 3) & 7 | (rex & 4) << 1);
    let source = usize::from(modrm & 7 | (rex & 1) << 3);
    let immediate = b(at + 1)? == 0x78;
    let (fields, length) = if immediate {
        ((b(at + 3)?, b(at + 4)?), at + 5)
    } else {
        // extrq reads its fields from src's low half, insertq from its high.
        let f = if prefix == 0x66 {
            xmm[source].Low
        } else {
            xmm[source].High as u64
        };
        ((f as u8, (f >> 8) as u8), at + 3)
    };
    let (n, at_bit) = (u32::from(fields.0 & 63), u32::from(fields.1 & 63));
    let bit_pattern = if n == 0 { 64 } else { n };
    let bit_mask = if bit_pattern == 64 {
        u64::MAX
    } else {
        (1u64 << bit_pattern) - 1
    };
    if prefix == 0x66 {
        // extrq: register form takes its fields from src, works on dst.
        if immediate && (modrm >> 3) & 7 != 0 {
            return None;
        }
        let target = if immediate { source } else { dst };
        xmm[target].Low = (xmm[target].Low >> at_bit) & bit_mask;
    } else {
        let value = (xmm[source].Low & bit_mask) << at_bit;
        xmm[dst].Low = xmm[dst].Low & !(bit_mask << at_bit) | value;
    }
    Some(length)
}

unsafe extern "system" fn handler(exception_pointers: *mut EXCEPTION_POINTERS) -> i32 {
    if exception_pointers.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: the system passes a valid EXCEPTION_POINTERS structure.
    let pointers = unsafe { &*exception_pointers };
    if pointers.ExceptionRecord.is_null() || pointers.ContextRecord.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    // an instruction of the console's CPU this one lacks: emulated, the title goes on
    // SAFETY: the system passed a non-null exception record above.
    if unsafe { (*pointers.ExceptionRecord).ExceptionCode } == EXCEPTION_ILLEGAL_INSTRUCTION {
        // SAFETY: the faulting thread's context, for the exception being dispatched.
        let emulate_result =
            unsafe { console_insn::emulate(&mut *(*exception_pointers).ContextRecord) };
        if emulate_result != 0 {
            return emulate_result;
        }
    }
    // SAFETY: the system passes valid exception pointers.
    if unsafe { emulate_amd_only(exception_pointers) } {
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    // SAFETY: as above.
    if FATAL.contains(&unsafe { (*(*exception_pointers).ExceptionRecord).ExceptionCode }) {
        unsafe {
            fixup_miss::report(
                &*(*exception_pointers).ExceptionRecord,
                &*(*exception_pointers).ContextRecord,
            )
        };
        // SAFETY: as above.
        unsafe { report("first-chance exception", exception_pointers, false) };
        // SAFETY: as above.
        if unsafe { kills(&*(*exception_pointers).ExceptionRecord) } && stacks_at_kill() {
            stacks::dump_stacks();
        }
        logging::flush(Duration::from_secs(2));
    }
    EXCEPTION_CONTINUE_SEARCH
}

/// A write to address 0: how the title kills itself on purpose. Its
/// watchdog (`hooks::HEARTBEAT`) writes there 30 s after the frame loop
/// stops (`+0x23cf683`).
fn writes_zero(record: &Win32::System::Diagnostics::Debug::EXCEPTION_RECORD) -> bool {
    record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
        && record.NumberParameters >= 2
        && record.ExceptionInformation[0] == 1
        && record.ExceptionInformation[1] == 0
}

fn kills(record: &Win32::System::Diagnostics::Debug::EXCEPTION_RECORD) -> bool {
    let sites = KILL_SITES
        .each_ref()
        .map(|item| item.load(Ordering::Relaxed));
    writes_zero(record) && at_kill_site(sites, record.ExceptionAddress as usize)
}

static KILL_SITES: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

pub(crate) fn kill_sites_at(sites: [usize; 2]) {
    for (known, site) in KILL_SITES.iter().zip(sites) {
        known.store(site, Ordering::Relaxed);
    }
}

fn at_kill_site(sites: [usize; 2], address: usize) -> bool {
    sites == [0, 0] || sites.contains(&address)
}

/// `VELO_STACKS_AT_KILL`: on the first such write, every other thread's
/// stack, to name what the frame loop was stuck in.
fn stacks_at_kill() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    static DONE: AtomicBool = AtomicBool::new(false);
    *ON.get_or_init(|| default_on(env::var("VELO_STACKS_AT_KILL").ok().as_deref()))
        && !DONE.swap(true, Ordering::Relaxed)
}

pub(crate) fn default_on(value: Option<&str>) -> bool {
    !value.is_some_and(|this_value| {
        ["0", "off", "false", "no"]
            .iter()
            .any(|off| this_value.trim().eq_ignore_ascii_case(off))
    })
}

/// For an unhandled-exception filter: reports the exception that is about
/// to end the process, and appends it to the crash log.
///
/// # Safety
/// `info` comes from the system, for an exception being dispatched.
pub unsafe fn report_unhandled(exception_pointers: *const EXCEPTION_POINTERS) {
    // SAFETY: forwarded from the caller.
    unsafe { report("unhandled exception", exception_pointers, true) };
}

/// The bytes at `at` as hex, as many as the longest x86 instruction (15),
/// but none past the end of `at`'s page: the next page may not be mapped.
/// For an instruction the CPU refused, they name it (`0f 01 fd` is
/// `rdpru`), which the address alone does not.
///
/// # Safety
/// `at`'s page is readable.
unsafe fn instruction_bytes(location: usize) -> String {
    let n = (0x1000 - (location & 0xfff)).min(15);
    // SAFETY: `n` bytes from `at` stay inside its page, which the caller
    // says is readable.
    let raw_bytes = unsafe { slice::from_raw_parts(location as *const u8, n) };
    let hex: Vec<_> = raw_bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    hex.join(" ")
}

/// MSVC's code for a C++ `throw`, and its magic first parameter.
const CPP_EXCEPTION: i32 = 0xE06D_7363_u32 as i32;
const CPP_MAGIC: usize = 0x1993_0520;

/// What a C++ throw threw: the decorated name of its type, then its value
/// where that names the cause (an integer, e.g. an HRESULT; a standard
/// exception's message).
///
/// # Safety
/// `p` are the parameters of a live MSVC throw (`p[0]` the magic).
unsafe fn thrown(p: &[usize]) -> Option<String> {
    if p.len() < 4 || p[0] != CPP_MAGIC || p[2] == 0 || p[3] == 0 {
        return None;
    }

    // A corrupted count must not make the crash handler walk an unbounded
    // array while the process is already failing.
    const MAX_CATCHABLE_TYPES: usize = 64;
    let image_offset = |location: usize| -> Option<usize> {
        if location == 0 {
            return None;
        }
        let value = unsafe { (location as *const u32).read_unaligned() } as usize;
        (value != 0).then_some(value)
    };

    // SAFETY: for a live MSVC throw, ThrowInfo + 12 holds the catchable-type
    // array RVA relative to the image base in p[3].
    let types = p[3].checked_add(image_offset(p[2].checked_add(12)?)?)?;
    let total = unsafe { (types as *const u32).read_unaligned() } as usize;
    if total == 0 || total > MAX_CATCHABLE_TYPES {
        return None;
    }

    let name = |number: usize| -> Option<String> {
        let record = types.checked_add(4usize.checked_add(number.checked_mul(4)?)?)?;
        let catchable = p[3].checked_add(image_offset(record)?)?;
        let descriptor = p[3].checked_add(image_offset(catchable.checked_add(4)?)?)?;
        let location = descriptor.checked_add(16)?;
        // SAFETY: a live catchable type points to its TypeDescriptor; the
        // decorated name begins after the two pointer-sized header fields.
        Some(unsafe {
            CStr::from_ptr(location as *const ffi::c_char)
                .to_string_lossy()
                .into_owned()
        })
    };

    // Do not read the first entry until the array's count has been checked.
    let first = name(0)?;
    let value = match first.as_str() {
        // int, unsigned, long (HRESULT), unsigned long
        ".H" | ".I" | ".J" | ".K" if p[1] != 0 => {
            let value = unsafe { (p[1] as *const u32).read_unaligned() };
            format!(" = {value:#010x}")
        }
        // std::exception keeps its message after the table pointer.
        _ if (0..total).any(|index| name(index).as_deref() == Some(".?AVexception@std@@")) => {
            if p[1] == 0 {
                String::new()
            } else {
                let location = p[1].checked_add(mem::size_of::<usize>())?;
                // SAFETY: the object is a live std::exception; its message
                // pointer follows the vtable pointer.
                let notice = unsafe { (location as *const *const ffi::c_char).read_unaligned() };
                if notice.is_null() {
                    String::new()
                } else {
                    format!(": {}", unsafe { CStr::from_ptr(notice).to_string_lossy() })
                }
            }
        }
        _ => String::new(),
    };
    Some(format!("{first}{value}"))
}

fn access_violation_detail(record: &Win32::System::Diagnostics::Debug::EXCEPTION_RECORD) -> String {
    if record.NumberParameters < 2 {
        return format!(
            " (access violation details unavailable: {} exception parameter(s))",
            record.NumberParameters
        );
    }

    let p = record.ExceptionInformation;
    let category = match p[0] {
        0 => "read",
        1 => "write",
        _ => "execute",
    };
    format!(" ({category} {:#x}: {})", p[1], memory_at(p[1]))
}

/// # Safety
/// See [`report_unhandled`].
unsafe fn report(subject: &str, exception_pointers: *const EXCEPTION_POINTERS, to_file: bool) {
    if exception_pointers.is_null() {
        let contents = format!("velo: {subject}: null exception pointers\n");
        eprint!("{contents}");
        if to_file {
            append_to_log(&contents);
        }
        return;
    }
    // SAFETY: the system passes a valid EXCEPTION_POINTERS structure.
    let pointers = unsafe { &*exception_pointers };
    if pointers.ExceptionRecord.is_null() || pointers.ContextRecord.is_null() {
        let contents = format!("velo: {subject}: exception record or context is null\n");
        eprint!("{contents}");
        if to_file {
            append_to_log(&contents);
        }
        return;
    }
    // SAFETY: both pointers were checked above and come from the system.
    let (record, context) = unsafe { (&*pointers.ExceptionRecord, &*pointers.ContextRecord) };
    let code = record.ExceptionCode;
    let location = record.ExceptionAddress as usize;
    let p = record.ExceptionInformation;
    let detail = if code == EXCEPTION_ACCESS_VIOLATION {
        access_violation_detail(record)
    } else if code == CPP_EXCEPTION && record.NumberParameters >= 4 && p[0] == CPP_MAGIC {
        // SAFETY: the exception record has the four parameters required for an MSVC throw.
        match unsafe { thrown(&p) } {
            Some(thrown) => format!(" (C++ {thrown} thrown)"),
            None => " (C++ exception metadata unavailable)".into(),
        }
    } else if code == EXCEPTION_ILLEGAL_INSTRUCTION || code == EXCEPTION_PRIV_INSTRUCTION {
        // SAFETY: the CPU refused the instruction at `at`, so it fetched it.
        format!(" (code {})", unsafe { instruction_bytes(location) })
    } else {
        String::new()
    };
    // Printed line by line (a fault while unwinding must not lose the
    // lines before it), and kept for the file.
    let mut contents = String::new();
    let mut text_line = |text: String| {
        eprintln!("{text}");
        contents.push_str(&text);
        contents.push('\n');
    };
    text_line(format!(
        "velo: {subject} {:#010x} at {}{detail}",
        code as u32,
        locate(location)
    ));
    text_line(format!(
        "  rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} rsp {:#x} rbp {:#x}",
        context.Rax,
        context.Rbx,
        context.Rcx,
        context.Rdx,
        context.Rsi,
        context.Rdi,
        context.Rsp,
        context.Rbp
    ));
    text_line(format!(
        "  r8 {:#x} r9 {:#x} r10 {:#x} r11 {:#x} r12 {:#x} r13 {:#x} r14 {:#x} r15 {:#x}",
        context.R8,
        context.R9,
        context.R10,
        context.R11,
        context.R12,
        context.R13,
        context.R14,
        context.R15
    ));
    for (this_index, pc) in unwind(*context).into_iter().enumerate() {
        text_line(format!("  #{this_index:<2} {}", locate(pc as usize)));
    }
    // A breakpoint is a title assertion. One of them fires on a pointer
    // read from the thread's static block (the texture-request job's lists
    // at +0x188 to +0x1C8): the words
    // there say how wide the write that spoiled it was.
    if code as u32 == 0x8000_0003 {
        if let Some(index) = tls::title_tls_index() {
            let array: usize;
            // SAFETY: the thread's TLS array pointer, a plain load.
            unsafe {
                std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags))
            };
            // SAFETY: the array has the title's slot; its block, if the
            // thread has one, is larger than the words read.
            let block = if array == 0 {
                0
            } else {
                unsafe { ((array + index as usize * 8) as *const usize).read() }
            };
            if block != 0 {
                // SAFETY: as above.
                let data_words: Vec<String> = (0x180..0x1D0)
                    .step_by(8)
                    .map(|location| {
                        format!("{:#x}", unsafe {
                            ((block + location) as *const u64).read()
                        })
                    })
                    .collect();
                text_line(format!(
                    "  the title's thread-local block at {block:#x}, +0x180 to +0x1c8: {}",
                    data_words.join(" ")
                ));
                #[cfg(feature = "diagnostics")]
                text_line(crate::tls_watch::at_assertion(block));
            }
        }
    }
    // An access violation nobody handled: the faulting instruction (which
    // register it read through, without the reporter's disassembler) and
    // the memory the registers point at. A field of ours that was written
    // over (#3345: a vector's pointer and length) is told from a wild
    // pointer by the words beside it, which also show how wide the write
    // was. After the frames: a fault here loses none of them.
    if to_file && code == EXCEPTION_ACCESS_VIOLATION {
        if readable(location, 1) {
            // SAFETY: the instruction's page is readable, checked above.
            text_line(format!("  code {}", unsafe { instruction_bytes(location) }));
        }
        let registers = [
            ("rax", context.Rax),
            ("rbx", context.Rbx),
            ("rcx", context.Rcx),
            ("rdx", context.Rdx),
            ("rsi", context.Rsi),
            ("rdi", context.Rdi),
            ("r8", context.R8),
            ("r9", context.R9),
            ("r10", context.R10),
            ("r11", context.R11),
            ("r12", context.R12),
            ("r13", context.R13),
            ("r14", context.R14),
            ("r15", context.R15),
        ];
        let mut displayed: Vec<usize> = Vec::new();
        for (name, value) in registers {
            let value = value as usize;
            // (Registers that hold the same pointer, or one a few fields
            // on, are shown once.)
            if displayed
                .iter()
                .any(|this_displayed| value.abs_diff(*this_displayed) < WORDS_BEFORE * 8)
            {
                continue;
            }
            if let Some(data_words) = words_near(value) {
                displayed.push(value);
                text_line(format!("  {name} -> {data_words}"));
            }
        }
    }
    if to_file {
        let said = title_output();
        eprint!("{said}");
        contents.push_str(&said);
        append_to_log(&contents);
    }
}

/// Words listed below and in all around a register's value ([`words_near`]).
const WORDS_BEFORE: usize = 4;
const WORDS_NEAR: usize = 16;

/// Whether `len` bytes at `address` are committed memory that reads do not
/// fault on (no guard page, some access), by the address space's
/// bookkeeping: nothing at `address` is read.
pub(crate) fn readable(address: usize, length: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    let Some(finish) = address.checked_add(length) else {
        return false;
    };
    let mut location = address;
    while location < finish {
        // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
        let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
        // SAFETY: reads the address space's bookkeeping, not `at` itself.
        let n = unsafe {
            VirtualQuery(
                location as *const _,
                &mut information,
                size_of_val(&information),
            )
        };
        if n == 0
            || information.State != MEM_COMMIT
            || information.Protect & (PAGE_GUARD | PAGE_NOACCESS) != 0
            || information.Protect & 0xff == 0
        {
            return false;
        }
        let following = (information.BaseAddress as usize).saturating_add(information.RegionSize);
        if following <= location {
            return false;
        }
        location = following;
    }
    true
}

/// The [`WORDS_NEAR`] 8-byte words around `address`, from [`WORDS_BEFORE`]
/// words below it (the address taken down to a word), as hex after the
/// address of the first: for a register of a crash report. None for a value
/// that is no pointer to data (a small number, memory that is not there or
/// not readable, an image's pages: code and constants say nothing here).
fn words_near(address: usize) -> Option<String> {
    let begin = (address & !7).checked_sub(WORDS_BEFORE * 8)?;
    if begin < 0x1_0000 || !readable(begin, WORDS_NEAR * 8) || module_of(address).is_some() {
        return None;
    }
    let mut data_words = Vec::with_capacity(WORDS_NEAR);
    for index in 0..WORDS_NEAR {
        // SAFETY: the words are readable memory, checked above.
        let data_word = unsafe { ((begin + index * 8) as *const u64).read_volatile() };
        data_words.push(format!("{data_word:x}"));
    }
    Some(format!("{begin:#x}: {}", data_words.join(" ")))
}

/// Return addresses of the faulting thread's frames, from the faulting
/// instruction up, by the unwind data of each image (the Windows loader
/// registered it for title images too). Code without unwind data (our
/// thunks, leaf functions) is taken to have its return address at `rsp`.
pub(crate) fn unwind(context: CONTEXT) -> Vec<u64> {
    let (mut low, mut high) = (0, 0);
    // SAFETY: writes the current thread's stack bounds.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    unwind_into(context, low, high, &mut frames);
    frames
}

/// A `CONTEXT` at the 16-byte alignment the unwind and capture functions need.
#[repr(C, align(16))]
pub(crate) struct Aligned16(pub(crate) CONTEXT);

/// [`unwind`] for any thread of the process, its stack being `low..high`;
/// pushes no more than `MAX_FRAMES`, so it does not allocate when `frames`
/// has that capacity (another thread may be suspended holding the heap).
pub(crate) fn unwind_into(context: CONTEXT, low: usize, high: usize, frames: &mut Vec<u64>) {
    // `RtlVirtualUnwind` writes the context with 16-byte aligned stores, and
    // windows-sys declares `CONTEXT` without that alignment: a by-value copy on
    // the stack can land 8 bytes off and fault (seen in a debug build).
    let mut aligned = Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    while frames.len() < MAX_FRAMES {
        // Stop where reading the stack would fault inside this handler.
        let rsp = context.Rsp as usize;
        if rsp < low || rsp + 8 > high {
            break;
        }
        let mut picture = 0;
        // SAFETY: looks up the function table entry covering `Rip`, if any.
        let record = unsafe { RtlLookupFunctionEntry(context.Rip, &mut picture, null_mut()) };
        if record.is_null() {
            // SAFETY: `rsp` is inside this thread's stack.
            context.Rip = unsafe { (rsp as *const u64).read() };
            context.Rsp += 8;
        } else {
            // A function that keeps a frame register is unwound through it:
            // RtlVirtualUnwind reads the stack at that register. Walking a
            // thread that was stopped anywhere (`stacks::dump_stacks`), the
            // register can hold anything, and the read faulted inside ntdll.
            // Stop where it does not point into this thread's stack.
            // SAFETY: `entry` is the table entry the lookup gave for `image`;
            // its unwind information lies in that image, the frame register
            // in the low four bits of its fourth byte.
            let frame_register = unsafe {
                let details = picture as usize + (*record).Anonymous.UnwindInfoAddress as usize;
                (details as *const u8).add(3).read() & 0x0F
            };
            if frame_register != 0 {
                let value = register(context, frame_register) as usize;
                if value < low || value >= high {
                    break;
                }
            }
            let (mut payload, mut frame) = (null_mut(), 0);
            // SAFETY: `entry` belongs to `image`; the context is our copy.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    picture,
                    context.Rip,
                    record,
                    context,
                    &mut payload,
                    &mut frame,
                    null_mut(),
                )
            };
        }
        if context.Rip == 0 {
            break;
        }
        frames.push(context.Rip);
    }
}

/// The general register an unwind code numbers `n` (0 rax .. 15 r15).
fn register(context: &CONTEXT, number: u8) -> u64 {
    match number {
        1 => context.Rcx,
        2 => context.Rdx,
        3 => context.Rbx,
        4 => context.Rsp,
        5 => context.Rbp,
        6 => context.Rsi,
        7 => context.Rdi,
        8 => context.R8,
        9 => context.R9,
        10 => context.R10,
        11 => context.R11,
        12 => context.R12,
        13 => context.R13,
        14 => context.R14,
        15 => context.R15,
        _ => context.Rax,
    }
}

/// [`unwind_into`] over a copy of a thread's stack: `copy` holds the bytes
/// from `context.Rsp` up (`len` of them, then zeros), taken while the
/// thread was suspended. Every address the unwind data makes it read is
/// then in the copy, never in a live stack the thread may have grown or
/// left (walking live threads read reserved stack pages and faulted).
/// Registers that point into the copied range are moved into the copy; a
/// frame register that points elsewhere ends the walk.
pub(crate) fn unwind_copy(
    context: CONTEXT,
    duplicate: &[u8],
    length: usize,
    frames: &mut Vec<u64>,
) {
    let mut aligned = Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    let (real_low, buffer_low) = (context.Rsp as usize, duplicate.as_ptr() as usize);
    let (real_high, buffer_high) = (real_low + length, buffer_low + length);
    let moved = |x: u64| -> u64 {
        let x = x as usize;
        (if x >= real_low && x < real_high {
            x - real_low + buffer_low
        } else {
            x
        }) as u64
    };
    let move_all = |this_context: &mut CONTEXT| {
        for item in [
            &mut this_context.Rbx,
            &mut this_context.Rbp,
            &mut this_context.Rsi,
            &mut this_context.Rdi,
            &mut this_context.R12,
            &mut this_context.R13,
            &mut this_context.R14,
            &mut this_context.R15,
        ] {
            *item = moved(*item);
        }
    };
    context.Rsp = buffer_low as u64;
    move_all(context);
    while frames.len() < MAX_FRAMES {
        let rsp = context.Rsp as usize;
        if rsp < buffer_low || rsp + 8 > buffer_high {
            break;
        }
        let mut picture = 0;
        // SAFETY: looks up the function table entry covering `Rip`, if any.
        let record = unsafe { RtlLookupFunctionEntry(context.Rip, &mut picture, null_mut()) };
        if record.is_null() {
            // SAFETY: `rsp` is inside the copy.
            context.Rip = unsafe { (rsp as *const u64).read_unaligned() };
            context.Rsp += 8;
        } else {
            // SAFETY: as in `unwind_into`.
            let frame_register = unsafe {
                let details = picture as usize + (*record).Anonymous.UnwindInfoAddress as usize;
                (details as *const u8).add(3).read() & 0x0F
            };
            if frame_register != 0 {
                let register = match frame_register {
                    1 => &mut context.Rcx,
                    2 => &mut context.Rdx,
                    3 => &mut context.Rbx,
                    5 => &mut context.Rbp,
                    6 => &mut context.Rsi,
                    7 => &mut context.Rdi,
                    8 => &mut context.R8,
                    9 => &mut context.R9,
                    10 => &mut context.R10,
                    11 => &mut context.R11,
                    12 => &mut context.R12,
                    13 => &mut context.R13,
                    14 => &mut context.R14,
                    15 => &mut context.R15,
                    _ => break,
                };
                *register = moved(*register);
                let location = *register as usize;
                if location < buffer_low || location >= buffer_high {
                    break;
                }
            }
            let (mut payload, mut frame) = (null_mut(), 0);
            // SAFETY: `entry` belongs to `image`; the context is our copy and
            // its stack registers point into `copy`, whose zeros after `len`
            // take reads past the frames copied.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    picture,
                    context.Rip,
                    record,
                    context,
                    &mut payload,
                    &mut frame,
                    null_mut(),
                )
            };
            move_all(context);
        }
        if context.Rip == 0 {
            break;
        }
        frames.push(context.Rip);
    }
}

/// `module+rva`, or the bare address.
pub fn locate(address: usize) -> String {
    module_of(address).unwrap_or_else(|| format!("{address:#x}"))
}

fn module_of(address: usize) -> Option<String> {
    let mut module: HMODULE = ptr::null_mut();
    // SAFETY: looks up the module containing `address`; no reference taken.
    let located = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    };
    if located == 0 {
        return None;
    }
    let mut file_path = [0u16; 260];
    // SAFETY: `module` is a loaded module; the buffer length is passed.
    let length =
        unsafe { GetModuleFileNameW(module, file_path.as_mut_ptr(), file_path.len() as u32) };
    let file_path = String::from_utf16_lossy(&file_path[..length as usize]);
    let name = file_path.rsplit('\\').next().unwrap_or(&file_path);
    Some(format!("{name}+{:#x}", address - module as usize))
}

/// What is at `address`, for an access violation there: nothing, memory
/// reserved but never committed, a guard page, or the protection the access
/// broke (with the module, for an image's pages). Each points at a different
/// cause: a wild pointer, an allocation whose commit failed, a stack
/// overrun, a write to code or constants.
fn memory_at(address: usize) -> String {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_IMAGE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE,
        PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD,
        PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
    };
    // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
    let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
    // SAFETY: reads the address space's bookkeeping, not `address` itself.
    let n = unsafe {
        VirtualQuery(
            address as *const _,
            &mut information,
            size_of_val(&information),
        )
    };
    if n == 0 {
        // Above the process's address space: Windows reports a
        // non-canonical address as all ones.
        return "outside the address space".into();
    }
    let protect = match information.State {
        MEM_FREE => return "nothing mapped there".into(),
        MEM_RESERVE => return "reserved, never committed".into(),
        _ if information.Protect & PAGE_GUARD != 0 => return "a guard page".into(),
        _ => match information.Protect & 0xff {
            PAGE_NOACCESS => "no access".into(),
            PAGE_READONLY => "read-only".into(),
            PAGE_READWRITE => "read-write".into(),
            PAGE_WRITECOPY => "copy-on-write".into(),
            PAGE_EXECUTE => "execute-only".into(),
            PAGE_EXECUTE_READ => "read-execute".into(),
            PAGE_EXECUTE_READWRITE => "read-write-execute".into(),
            PAGE_EXECUTE_WRITECOPY => "copy-on-write, executable".into(),
            _ => format!("protection {:#x}", information.Protect),
        },
    };
    match module_of(address) {
        Some(module) if information.Type == MEM_IMAGE => format!("{protect}, in {module}"),
        _ => protect,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C, align(8))]
    struct ThrowStorage([u8; 128]);

    fn put_u32(storage: &mut ThrowStorage, displacement: usize, value: u32) {
        // SAFETY: callers use offsets within the 128-byte test buffer.
        unsafe {
            storage
                .0
                .as_mut_ptr()
                .add(displacement)
                .cast::<u32>()
                .write_unaligned(value);
        }
    }

    #[test]
    fn words_near_lists_the_words_around_a_pointer_and_nothing_for_a_number() {
        let data_words: Vec<u64> = (0..32).map(|index| 0xA000 + index).collect();
        let location = data_words.as_ptr() as usize + 8 * 8;
        // From four words below, sixteen words; an address inside a word
        // is taken down to it.
        let texts: Vec<String> = data_words[4..20]
            .iter()
            .map(|data_word| format!("{data_word:x}"))
            .collect();
        let expected = format!("{:#x}: {}", location - 32, texts.join(" "));
        assert_eq!(words_near(location).as_deref(), Some(expected.as_str()));
        assert_eq!(words_near(location + 3).as_deref(), Some(expected.as_str()));
        // A vector's pointer and length written over, as in #3345: the
        // zero and the all-ones stand beside their neighbours.
        let spoiled = [
            7u64,
            0x40,
            0,
            u64::MAX,
            9,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        let listed = words_near(spoiled.as_ptr() as usize + 4 * 8).unwrap();
        assert!(
            listed.contains(": 7 40 0 ffffffffffffffff 9 0 "),
            "{listed}"
        );
        // Not pointers to data: small numbers, an address with nothing
        // mapped, the top of the address space, code.
        for number in [0usize, 4, 0x5f, 0x17ed, usize::MAX - 3, usize::MAX] {
            assert_eq!(words_near(number), None, "{number:#x}");
        }
        assert_eq!(
            words_near(words_near as fn(usize) -> Option<String> as usize),
            None
        );
    }

    #[test]
    fn stacks_and_reports_default_on_and_only_an_off_word_turns_them_off() {
        for enabled in [
            None,
            Some(""),
            Some("1"),
            Some(" 1 "),
            Some("on"),
            Some("yes"),
            Some("2"),
        ] {
            assert!(default_on(enabled), "{enabled:?}");
        }
        for off in [
            Some("0"),
            Some("0 "),
            Some("OFF"),
            Some("false"),
            Some(" no"),
        ] {
            assert!(!default_on(off), "{off:?}");
        }
    }

    #[test]
    fn the_stacks_follow_the_watchdog_kill_sites_once_known_and_any_write_to_zero_before() {
        assert!(at_kill_site([0, 0], 0x1_4123_4567));
        let sites = [0x1_423c_f683, 0x1_4221_5c35];
        assert!(at_kill_site(sites, 0x1_423c_f683));
        assert!(at_kill_site(sites, 0x1_4221_5c35));
        assert!(!at_kill_site(sites, 0x1_4123_4567));
    }

    #[test]
    fn readable_is_false_for_memory_that_is_not_there() {
        let data_word = 5u64;
        assert!(readable(std::ptr::from_ref(&data_word) as usize, 8));
        assert!(!readable(0, 1));
        assert!(!readable(usize::MAX - 7, 16));
        // SAFETY: reserves (does not commit) a page, released below.
        let reserved = unsafe {
            windows_sys::Win32::System::Memory::VirtualAlloc(
                std::ptr::null(),
                0x1000,
                windows_sys::Win32::System::Memory::MEM_RESERVE,
                windows_sys::Win32::System::Memory::PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(reserved, 0);
        assert!(!readable(reserved, 8));
        assert_eq!(words_near(reserved + 0x100), None);
        // SAFETY: the reservation made above.
        unsafe {
            windows_sys::Win32::System::Memory::VirtualFree(
                reserved as *mut _,
                0,
                windows_sys::Win32::System::Memory::MEM_RELEASE,
            )
        };
    }

    #[test]
    fn access_violation_without_two_parameters_has_no_memory_detail() {
        let mut record: windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD =
            // SAFETY: EXCEPTION_RECORD is a C record; zero is a valid empty value.
            unsafe { std::mem::zeroed() };
        for total in [0, 1] {
            record.NumberParameters = total;
            assert_eq!(
                access_violation_detail(&record),
                format!(" (access violation details unavailable: {total} exception parameter(s))")
            );
        }
    }

    #[test]
    fn thrown_rejects_null_throw_metadata() {
        let parameters = [CPP_MAGIC, 0, 0, 0];
        assert_eq!(unsafe { thrown(&parameters) }, None);
    }

    #[test]
    fn thrown_rejects_empty_catchable_type_array() {
        let mut storage = ThrowStorage([0; 128]);
        let base = storage.0.as_mut_ptr() as usize;
        put_u32(&mut storage, 12, 32); // ThrowInfo::pCatchableTypeArray RVA.
        put_u32(&mut storage, 32, 0); // Empty catchable type array.
        let parameters = [CPP_MAGIC, 0, base, base];

        assert_eq!(unsafe { thrown(&parameters) }, None);
    }

    #[test]
    fn thrown_handles_null_std_exception_object() {
        let mut storage = ThrowStorage([0; 128]);
        let base = storage.0.as_mut_ptr() as usize;
        put_u32(&mut storage, 12, 32); // ThrowInfo::pCatchableTypeArray RVA.
        put_u32(&mut storage, 32, 1); // One catchable type.
        put_u32(&mut storage, 36, 48); // CatchableType RVA.
        put_u32(&mut storage, 52, 64); // TypeDescriptor RVA.
        let name = b".?AVexception@std@@\0";
        // SAFETY: the name and its NUL terminator fit in the test buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                storage.0.as_mut_ptr().add(80),
                name.len(),
            );
        }
        let parameters = [CPP_MAGIC, 0, base, base];

        assert_eq!(
            unsafe { thrown(&parameters) },
            Some(".?AVexception@std@@".into())
        );
    }
}

#[cfg(test)]
mod handler_tests {
    use super::*;

    #[test]
    fn handler_ignores_null_exception_pointers() {
        assert_eq!(
            unsafe { handler(std::ptr::null_mut()) },
            EXCEPTION_CONTINUE_SEARCH
        );
    }
}

#[cfg(test)]
mod handler_record_tests {
    use super::*;

    #[test]
    fn handler_ignores_missing_record_or_context() {
        let mut record: windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD =
            // SAFETY: EXCEPTION_RECORD is a C record; zero is a valid empty value.
            unsafe { std::mem::zeroed() };
        let mut context: CONTEXT =
            // SAFETY: CONTEXT is a C record; zero is a valid empty value.
            unsafe { std::mem::zeroed() };

        let mut pointers = EXCEPTION_POINTERS {
            ExceptionRecord: &mut record,
            ContextRecord: std::ptr::null_mut(),
        };
        assert_eq!(unsafe { handler(&mut pointers) }, EXCEPTION_CONTINUE_SEARCH);

        pointers.ExceptionRecord = std::ptr::null_mut();
        pointers.ContextRecord = &mut context;
        assert_eq!(unsafe { handler(&mut pointers) }, EXCEPTION_CONTINUE_SEARCH);
    }
}

#[cfg(test)]
mod clwb_loop_tests {
    use super::*;
    use std::mem;
    use std::ptr;
    use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD;

    #[repr(align(32))]
    struct AlignedCode([u8; 32]);

    #[repr(align(16))]
    struct AlignedContext(CONTEXT);

    /// `base` and `limit` through one exception at the loop: the bytes
    /// stepped over and `base` after.
    fn run_loop(base: u64, limit: u64) -> (u64, u64) {
        // clwb [rax]; add rax, 0x40; cmp rax, rdx; jbe -13
        let mut code = AlignedCode([0xcc; 32]);
        let loop_bytes = [
            0x66, 0x0f, 0xae, 0x30, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xd0, 0x76, 0xf3,
        ];
        code.0[..loop_bytes.len()].copy_from_slice(&loop_bytes);

        let mut record: EXCEPTION_RECORD = unsafe { mem::zeroed() };
        record.ExceptionCode = EXCEPTION_ILLEGAL_INSTRUCTION;

        let mut context = AlignedContext(unsafe { mem::zeroed() });
        context.0.Rip = code.0.as_ptr() as u64;
        context.0.Rax = base;
        context.0.Rdx = limit;

        let mut pointers = EXCEPTION_POINTERS {
            ExceptionRecord: &mut record,
            ContextRecord: &mut context.0,
        };

        assert!(unsafe { emulate_amd_only(&mut pointers) });
        (context.0.Rip - code.0.as_ptr() as u64, context.0.Rax)
    }

    /// A loop whose last `add` would carry past `u64::MAX` is not done in
    /// one (the processor would go round again from a small `base`): its
    /// `clwb` alone is stepped over and the processor runs the rest.
    #[test]
    fn clwb_loop_does_not_overflow_near_u64_max() {
        assert_eq!(run_loop(0x1000, 0x1080), (13, 0x10c0));
        assert_eq!(run_loop(0x10c0, 0x1080), (13, 0x1100));
        assert_eq!(run_loop(0, u64::MAX - 63), (4, 0));
        assert_eq!(run_loop(0, u64::MAX - 10), (4, 0));
        assert_eq!(run_loop(u64::MAX - 16, 0x100), (4, u64::MAX - 16));
    }

    /// One exception at the last `code.len()` bytes of a page whose next
    /// page is reserved and not committed: whether it was emulated, and the
    /// bytes stepped over. A read past the page would fault here.
    fn at_page_end(code: &[u8]) -> (bool, u64) {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc,
            VirtualFree,
        };
        // SAFETY: two pages reserved, the first committed; released below.
        let pages =
            unsafe { VirtualAlloc(ptr::null(), 0x2000, MEM_RESERVE, PAGE_NOACCESS) } as *mut u8;
        assert!(!pages.is_null());
        // SAFETY: the first page of the reservation.
        assert!(
            !unsafe { VirtualAlloc(pages.cast(), 0x1000, MEM_COMMIT, PAGE_READWRITE) }.is_null()
        );
        // SAFETY: inside the committed page.
        let begin = unsafe { pages.add(0x1000 - code.len()) };
        // SAFETY: as above, `code.len()` bytes to the page's end.
        unsafe { ptr::copy_nonoverlapping(code.as_ptr(), begin, code.len()) };

        // SAFETY: plain data, for which all zeros is a value.
        let mut record: EXCEPTION_RECORD = unsafe { mem::zeroed() };
        record.ExceptionCode = EXCEPTION_ILLEGAL_INSTRUCTION;
        // SAFETY: as above.
        let mut context = AlignedContext(unsafe { mem::zeroed() });
        context.0.Rip = begin as u64;
        context.0.Rax = 0x1000;
        let mut pointers = EXCEPTION_POINTERS {
            ExceptionRecord: &mut record,
            ContextRecord: &mut context.0,
        };
        // SAFETY: valid exception pointers, and `Rip` at readable bytes
        // that run to the end of their page, which is what the handler is
        // given by the system.
        let finished = unsafe { emulate_amd_only(&mut pointers) };
        let stepped = context.0.Rip - begin as u64;
        // SAFETY: the reservation made above.
        unsafe { VirtualFree(pages.cast(), 0, MEM_RELEASE) };
        (finished, stepped)
    }

    /// A whole `clwb` in the last four bytes of a page is emulated: the
    /// bytes left in the page are what is read, not a fixed count.
    #[test]
    fn a_clwb_at_the_end_of_a_page_is_emulated() {
        assert_eq!(at_page_end(&[0x66, 0x0f, 0xae, 0x30]), (true, 4)); // clwb [rax]
        assert_eq!(at_page_end(&[0x66, 0x41, 0x0f, 0xae, 0x31]), (true, 5)); // clwb [r9]
    }

    /// An instruction the CPU refused in the last bytes of a page, with
    /// the next page not there, is read no further than the page: no fault
    /// of the handler's own, and nothing emulated.
    #[test]
    fn a_short_refused_instruction_at_the_end_of_a_page_is_not_read_past() {
        for code in [
            &[0x06][..],
            &[0x66],
            &[0x0f],
            &[0xf2],
            &[0x0f, 0x01],
            &[0x66, 0x0f],
            &[0x66, 0x41, 0x0f, 0x78],
        ] {
            assert_eq!(at_page_end(code), (false, 0), "{code:02x?}");
        }
    }

    #[test]
    fn clwb_loop_ends_are_checked() {
        assert_eq!(clwb_loop_end(0x1000, 0x1080), Some(0x10c0));
        assert_eq!(clwb_loop_end(0x10c0, 0x1080), Some(0x1100));
        assert_eq!(clwb_loop_end(0, u64::MAX - 10), None);
        assert_eq!(clwb_loop_end(u64::MAX - 16, 0x100), None);
        assert_eq!(clwb_loop_end(u64::MAX - 63, u64::MAX), None);
        assert_eq!(
            clwb_loop_end(u64::MAX - 127, u64::MAX - 64),
            Some(u64::MAX - 63)
        );
    }

    #[test]
    fn clwb_lengths_stay_inside_the_bytes_read() {
        assert_eq!(clwb_len(&[0x66, 0x41, 0x0f, 0xae, 0x31]), Some(5)); // clwb [r9]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x30]), Some(4)); // clwb [rax]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x70, 0x40]), Some(5)); // clwb [rax+0x40]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0xb0, 0, 1, 0, 0]), Some(8)); // [rax+disp32]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x34, 0x24]), Some(5)); // clwb [rsp]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x35, 0, 0, 0, 0]), Some(8)); // [rip+disp32]
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x38]), None); // clflushopt, /7
        assert_eq!(clwb_len(&[0x0f, 0xae, 0x30]), None); // xsaveopt, no 66
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0xf0]), None); // register form
        // Cut off by the end of the page: no length past the bytes read.
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0xb0, 0, 1]), None);
        assert_eq!(clwb_len(&[0x66, 0x0f, 0xae, 0x34]), None);
        assert_eq!(clwb_len(&[0x66, 0x41, 0x0f]), None);
        assert_eq!(clwb_len(&[]), None);
    }
}

#[cfg(test)]
mod console_insn_handler_tests {
    use super::*;
    use crate::console_insn;
    use std::mem;
    use windows_sys::Win32::Foundation::NTSTATUS;
    use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD;

    #[repr(align(64))]
    struct Code([u8; 64]);

    #[repr(align(16))]
    struct Context(CONTEXT);

    const EXTRQ_XMM9_LEN_8_INDEX_4: [u8; 7] = [0x66, 0x41, 0x0f, 0x78, 0xc1, 0x08, 0x04];
    const UD2: [u8; 2] = [0x0f, 0x0b];
    const XMM9: u128 = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210;
    const XMM2: u128 = 0x5555_aaaa_5555_aaaa_1111_2222_3333_4444;

    fn dispatch(code: NTSTATUS, raw_bytes: &[u8]) -> (i32, Box<Context>, Box<Code>) {
        let _globals = console_insn::test_globals();
        let mut contents = Box::new(Code([0x90; 64]));
        contents.0[..raw_bytes.len()].copy_from_slice(raw_bytes);
        let mut record: EXCEPTION_RECORD = unsafe { mem::zeroed() };
        record.ExceptionCode = code;
        let mut context = Box::new(Context(unsafe { mem::zeroed() }));
        context.0.Rip = contents.0.as_ptr() as u64;
        let xmm = unsafe { &mut context.0.Anonymous.FltSave.XmmRegisters };
        for (i, value) in [(9, XMM9), (2, XMM2)] {
            xmm[i] = M128A {
                Low: value as u64,
                High: (value >> 64) as i64,
            };
        }
        let mut pointers = EXCEPTION_POINTERS {
            ExceptionRecord: &mut record,
            ContextRecord: &mut context.0,
        };
        let verdict = unsafe { console_insn_handler(&mut pointers) };
        (verdict, context, contents)
    }

    fn xmm(context: &Context, number: usize) -> u128 {
        let r = unsafe { context.0.Anonymous.FltSave.XmmRegisters[number] };
        u128::from(r.Low) | u128::from(r.High as u64) << 64
    }

    #[test]
    fn other_exceptions_pass_through_untouched() {
        for code in [
            EXCEPTION_ACCESS_VIOLATION,
            EXCEPTION_BREAKPOINT,
            EXCEPTION_PRIV_INSTRUCTION,
        ] {
            let (verdict, context, contents) = dispatch(code, &EXTRQ_XMM9_LEN_8_INDEX_4);
            assert_eq!(verdict, EXCEPTION_CONTINUE_SEARCH, "{code:#x}");
            assert_eq!(context.0.Rip, contents.0.as_ptr() as u64);
            assert_eq!(xmm(&context, 9), XMM9);
        }
        assert_eq!(
            unsafe { console_insn_handler(std::ptr::null_mut()) },
            EXCEPTION_CONTINUE_SEARCH
        );
    }

    #[test]
    fn an_illegal_sse4a_instruction_is_done_and_execution_continues() {
        let (verdict, context, contents) =
            dispatch(EXCEPTION_ILLEGAL_INSTRUCTION, &EXTRQ_XMM9_LEN_8_INDEX_4);
        assert_eq!(verdict, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(
            context.0.Rip,
            contents.0.as_ptr() as u64 + EXTRQ_XMM9_LEN_8_INDEX_4.len() as u64
        );
        assert_eq!(xmm(&context, 9), u128::from((XMM9 as u64 >> 4) & 0xff));
        assert_eq!(xmm(&context, 2), XMM2);
    }

    #[test]
    fn an_illegal_instruction_of_nobody_is_left_to_the_other_handlers() {
        let (verdict, context, contents) = dispatch(EXCEPTION_ILLEGAL_INSTRUCTION, &UD2);
        assert_eq!(verdict, EXCEPTION_CONTINUE_SEARCH);
        assert_eq!(context.0.Rip, contents.0.as_ptr() as u64);
        assert_eq!(xmm(&context, 9), XMM9);
    }

    #[test]
    fn a_write_back_hint_is_skipped() {
        let clwb_rax = [0x66, 0x0f, 0xae, 0x30];
        let (verdict, context, contents) = dispatch(EXCEPTION_ILLEGAL_INSTRUCTION, &clwb_rax);
        assert_eq!(verdict, EXCEPTION_CONTINUE_EXECUTION);
        assert_eq!(context.0.Rip, contents.0.as_ptr() as u64 + 4);
    }
}
