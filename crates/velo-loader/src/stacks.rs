//! Where every thread is: `VELO_STACKS=<seconds>[,<seconds>...]` prints
//! each thread's unwound stack as `module+rva` that many seconds after
//! [`dump_stacks_on_schedule`], to find what a title waits on.

use std::env;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::slice;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadBasicInformation, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, ReadProcessMemory,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, OpenThread,
    ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION,
    THREAD_SUSPEND_RESUME,
};

use crate::crash::{MAX_FRAMES, locate, unwind_copy};

/// The most of a stack copied for a walk ([`frames_of`]), and the zeros after.
const COPY_BYTES: usize = 512 << 10;
const COPY_SLACK: usize = 64 << 10;

thread_local! {
    /// A walking thread's copy of the stack it walks, made before any suspend.
    static COPY: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; COPY_BYTES + COPY_SLACK]);
}

/// Reads `VELO_STACKS` and, if set, starts a thread that prints every
/// thread's stack at each listed time (seconds from now).
pub fn dump_stacks_on_schedule() {
    let Ok(list) = env::var("VELO_STACKS") else {
        return;
    };
    let mut times: Vec<f64> = list
        .split(',')
        .filter_map(|item| item.trim().parse().ok())
        .collect();
    times.sort_by(f64::total_cmp);
    let begin = Instant::now();
    thread::spawn(move || {
        for this_time in times {
            let location = Duration::from_secs_f64(this_time.max(0.0));
            thread::sleep(location.saturating_sub(begin.elapsed()));
            dump_stacks();
        }
    });
}

/// `THREAD_BASIC_INFORMATION` (ntddk).
#[repr(C)]
struct BasicInfo {
    exit_status: i32,
    teb: *const usize,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// Prints every other thread's stack to stderr. Each thread is suspended
/// only while its context is read and unwound into a buffer allocated
/// beforehand (it may hold the heap lock).
pub fn dump_stacks() {
    // SAFETY: plain queries and a snapshot of this process's threads.
    let (me, process, snapshot) = unsafe {
        (
            GetCurrentThreadId(),
            GetCurrentProcessId(),
            CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
        )
    };
    if snapshot == INVALID_HANDLE_VALUE {
        return;
    }
    let mut ids = Vec::new();
    // SAFETY: zeroed is a valid THREADENTRY32; its size is set before use.
    let mut record: THREADENTRY32 = unsafe { mem::zeroed() };
    record.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: `snapshot` is open; `entry` is sized.
    let mut more = unsafe { Thread32First(snapshot, &mut record) } != 0;
    while more {
        if record.th32OwnerProcessID == process && record.th32ThreadID != me {
            ids.push(record.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut record) } != 0;
    }
    // SAFETY: we opened it.
    unsafe { CloseHandle(snapshot) };
    eprintln!("velo: stacks of {} threads", ids.len());
    for identifier in ids {
        // SAFETY: opens a thread of our own process.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                identifier,
            )
        };
        if thread.is_null() {
            continue;
        }
        let (frames, (priority, base)) = frames_of(thread);
        eprintln!(
            "  thread {identifier} \"{}\" start {} priority {priority} (base {base})",
            name_of(thread),
            locate(start_of(thread))
        );
        for (index, frame) in frames.into_iter().enumerate() {
            eprintln!("    #{index:<2} {}", locate(frame as usize));
        }
        // SAFETY: we opened it.
        unsafe { CloseHandle(thread) };
    }
}

/// The thread's frames and its current and base scheduling priority (0-31).
fn frames_of(thread: HANDLE) -> (Vec<u64>, (i32, i32)) {
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    // The copy's buffer is made now, before the suspend below (a suspended
    // thread may hold the heap's lock).
    COPY.with(|_| ());
    let mut basic_details: BasicInfo = BasicInfo {
        exit_status: 0,
        teb: ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    // SAFETY: writes `info`, whose layout and size are the system's.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut basic_details).cast(),
            size_of::<BasicInfo>() as u32,
            ptr::null_mut(),
        )
    };
    if status != 0 || basic_details.teb.is_null() {
        return (frames, (0, 0));
    }
    // SAFETY: the TEB of a live thread of this process: its NT_TIB holds
    // the stack base at +8 and the stack limit at +0x10.
    let (high, low) = unsafe {
        (
            basic_details.teb.add(1).read(),
            basic_details.teb.add(2).read(),
        )
    };
    // SAFETY: zeroed is a valid CONTEXT.
    let mut context = Aligned(unsafe { mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    // The stack is copied while the thread is suspended and unwound after
    // the resume, in the copy (`unwind_copy`): unwinding the live stack can
    // read pages the thread never committed and fault. The read goes through
    // the kernel, which fails where memory is missing instead of faulting;
    // the buffer was made before the suspend.
    COPY.with(|duplicate| {
        let mut duplicate = duplicate.borrow_mut();
        let mut none = None;
        // SAFETY: suspends, reads and resumes a thread that is not this one;
        // nothing between suspend and resume allocates or takes a lock the
        // thread could hold.
        unsafe {
            if SuspendThread(thread) == u32::MAX {
                return;
            }
            if GetThreadContext(thread, &mut context.0) != 0 {
                let rsp = context.0.Rsp as usize;
                let expected = high.saturating_sub(rsp).min(COPY_BYTES);
                let mut read = 0usize;
                let succeeded = rsp >= low
                    && expected > 0
                    && ReadProcessMemory(
                        GetCurrentProcess(),
                        rsp as *const c_void,
                        duplicate.as_mut_ptr().cast(),
                        expected,
                        &mut read,
                    ) != 0;
                none = Some(if succeeded { expected } else { read });
            }
            ResumeThread(thread);
        }
        if let Some(length) = none {
            duplicate[length..].fill(0);
            unwind_copy(context.0, &duplicate, length, &mut frames);
        }
    });
    (
        frames,
        (basic_details.priority, basic_details.base_priority),
    )
}

fn start_of(thread: HANDLE) -> usize {
    let mut begin = 0usize;
    // SAFETY: writes one pointer-sized start address.
    unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut begin).cast(),
            size_of::<usize>() as u32,
            ptr::null_mut(),
        )
    };
    begin
}

fn name_of(thread: HANDLE) -> String {
    let mut name = ptr::null_mut();
    // SAFETY: the system allocates the string; we free it with LocalFree.
    unsafe {
        if GetThreadDescription(thread, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let length = (0..).take_while(|&index| *name.add(index) != 0).count();
        let contents = String::from_utf16_lossy(slice::from_raw_parts(name, length));
        LocalFree(name.cast::<c_void>());
        contents
    }
}
