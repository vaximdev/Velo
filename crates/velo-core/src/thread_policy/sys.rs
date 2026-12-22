//! What scheduling needs from Windows. `None` and `false` stand for calls that failed.

use std::ffi::c_void;
use std::mem;
use std::ptr::{null, null_mut};
use std::slice;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, ERROR_INSUFFICIENT_BUFFER, GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::SystemInformation::{
    GROUP_AFFINITY, GetLogicalProcessorInformationEx, LOGICAL_PROCESSOR_RELATIONSHIP,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessAffinityMask, GetThreadPriority,
    SetThreadPriority, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION,
    THREAD_SET_LIMITED_INFORMATION, THREAD_SYNCHRONIZE, WaitForSingleObject,
};

/// Functions not every version of Windows has, nor Wine. Each is looked up once.
macro_rules! optional {
    ($($name:ident = $symbol:literal: fn($($argument:ty),*);)*) => {$(
        fn $name() -> Option<unsafe extern "system" fn($($argument),*) -> i32> {
            type Function = unsafe extern "system" fn($($argument),*) -> i32;
            static FOUND: OnceLock<Option<Function>> = OnceLock::new();
            *FOUND.get_or_init(|| {
                // SAFETY: both names end in a zero. The function has the type Windows documents.
                unsafe {
                    let module = GetModuleHandleA(c"kernel32.dll".as_ptr().cast());
                    if module.is_null() {
                        return None;
                    }
                    let function = GetProcAddress(module, $symbol.as_ptr().cast())?;
                    Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, Function>(
                        function,
                    ))
                }
            })
        }
    )*};
}

optional! {
    set_thread_ids = c"SetThreadSelectedCpuSets": fn(HANDLE, *const u32, u32);
    get_thread_ids = c"GetThreadSelectedCpuSets": fn(HANDLE, *mut u32, u32, *mut u32);
    get_process_ids = c"GetProcessDefaultCpuSets": fn(HANDLE, *mut u32, u32, *mut u32);
    get_cpu_sets = c"GetSystemCpuSetInformation": fn(*mut c_void, u32, *mut u32, HANDLE, u32);
    get_process_groups = c"GetProcessGroupAffinity": fn(HANDLE, *mut u16, *mut u16);
    get_thread_affinity = c"GetThreadGroupAffinity": fn(HANDLE, *mut GROUP_AFFINITY);
}

pub(super) fn current_thread() -> HANDLE {
    // SAFETY: returns a constant that stands for the calling thread.
    unsafe { GetCurrentThread() }
}

fn current_process() -> HANDLE {
    // SAFETY: as above, for the process.
    unsafe { GetCurrentProcess() }
}

pub(super) fn is_wine() -> bool {
    // SAFETY: both names end in a zero.
    unsafe {
        let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
        !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
    }
}

/// A list of records from Windows, in words to align them.
pub(super) struct List {
    words: Vec<u64>,
    len: usize,
}

impl List {
    /// `get` fills a buffer of the size it is given and replaces the size with that of the list.
    fn read(get: impl Fn(*mut c_void, &mut u32) -> i32) -> Option<Self> {
        let mut size = 0;
        get(null_mut(), &mut size);
        if size == 0 {
            return None;
        }
        let mut data_words = vec![0; (size as usize).div_ceil(8)];
        let capacity = size;
        if get(data_words.as_mut_ptr().cast(), &mut size) == 0 || size == 0 || size > capacity {
            return None;
        }
        Some(Self {
            words: data_words,
            len: size as usize,
        })
    }

    pub(super) fn as_bytes(&self) -> &[u8] {
        // SAFETY: `read` made sure that the words have as many bytes.
        unsafe { slice::from_raw_parts(self.words.as_ptr().cast(), self.len) }
    }
}

pub(super) fn processors(category: LOGICAL_PROCESSOR_RELATIONSHIP) -> Option<List> {
    List::read(|buffer, size| {
        // SAFETY: `buffer` has `size` bytes, or is null with a size of 0.
        unsafe { GetLogicalProcessorInformationEx(category, buffer.cast(), size) }
    })
}

pub(super) fn cpu_sets() -> Option<List> {
    let get = get_cpu_sets()?;
    // SAFETY: as above.
    List::read(|buffer, size| unsafe { get(buffer, *size, size, current_process(), 0) })
}

pub(super) enum Group {
    One(u16),
    Several,
}

/// The processor group this process is in.
pub(super) fn process_group() -> Option<Group> {
    let Some(get) = get_process_groups() else {
        return Some(Group::One(0));
    };
    let mut groups = [0; 8];
    let mut total = groups.len() as u16;
    // SAFETY: `count` is the length of `groups`.
    if unsafe { get(current_process(), &mut total, groups.as_mut_ptr()) } != 0 {
        return Some(if total == 1 {
            Group::One(groups[0])
        } else {
            Group::Several
        });
    }
    // SAFETY: reads a value of this thread.
    (unsafe { GetLastError() } == ERROR_INSUFFICIENT_BUFFER).then_some(Group::Several)
}

/// The processors this process may use.
pub(super) fn process_affinity() -> Option<u64> {
    let (mut allowed, mut present) = (0, 0);
    // SAFETY: two valid places for the masks.
    let succeeded =
        unsafe { GetProcessAffinityMask(current_process(), &mut allowed, &mut present) };
    (succeeded != 0 && allowed != 0).then_some(allowed as u64)
}

/// The processors a thread may use, and their group.
pub(super) fn thread_affinity(thread: HANDLE) -> Option<(u16, u64)> {
    let get = get_thread_affinity()?;
    // SAFETY: only numbers, for which zero is valid.
    let mut affinity: GROUP_AFFINITY = unsafe { mem::zeroed() };
    // SAFETY: a valid place for the result. A bad handle is an error.
    let succeeded = unsafe { get(thread, &mut affinity) };
    (succeeded != 0 && affinity.Mask != 0).then_some((affinity.Group, affinity.Mask as u64))
}

/// Reads a list of CPU set IDs with a call that says how many there are if they do not fit.
fn ids(get: impl Fn(*mut u32, u32, *mut u32) -> i32) -> Option<Vec<u32>> {
    let mut ids = vec![0; 64];
    for _ in 0..2 {
        let mut total = 0;
        if get(ids.as_mut_ptr(), ids.len() as u32, &mut total) != 0 {
            ids.truncate(total as usize);
            return Some(ids);
        }
        // SAFETY: reads a value of this thread.
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || total == 0 {
            return None;
        }
        ids.resize(total as usize, 0);
    }
    None
}

/// The CPU sets selected for a thread. Empty if it uses those of the process.
pub(super) fn thread_ids(thread: HANDLE) -> Option<Vec<u32>> {
    let get = get_thread_ids()?;
    // SAFETY: `ids` passes a buffer with its length. A bad handle is an error.
    ids(|buffer, length, total| unsafe { get(thread, buffer, length, total) })
}

/// The CPU sets threads of this process use by default. Empty if there is no limit.
pub(super) fn process_ids() -> Option<Vec<u32>> {
    let get = get_process_ids()?;
    // SAFETY: as above.
    ids(|buffer, length, total| unsafe { get(current_process(), buffer, length, total) })
}

pub(super) fn can_select() -> bool {
    set_thread_ids().is_some()
}

/// Selects CPU sets for a thread, or none if `ids` is empty.
pub(super) fn select(thread: HANDLE, ids: &[u32]) -> bool {
    let list = if ids.is_empty() { null() } else { ids.as_ptr() };
    // SAFETY: `list` has as many IDs. A bad handle is an error.
    set_thread_ids().is_some_and(|set| unsafe { set(thread, list, ids.len() as u32) } != 0)
}

/// Raises the priority of a thread to `priority` unless it has that or a higher one. Returns the
/// one it had if it changed.
pub(super) fn raise_priority(thread: HANDLE, priority: i32) -> Option<i32> {
    // SAFETY: a bad handle is an error.
    let earlier = unsafe { GetThreadPriority(thread) };
    // An error is the highest number there is.
    (earlier < priority && set_priority(thread, priority)).then_some(earlier)
}

/// Sets the priority of a thread back to `before` if it still has the one it was raised to.
pub(super) fn lower_priority(thread: HANDLE, raised: i32, earlier: i32) -> bool {
    // SAFETY: a bad handle is an error.
    let current_time = unsafe { GetThreadPriority(thread) };
    current_time != raised || set_priority(thread, earlier)
}

pub(super) fn set_priority(thread: HANDLE, priority: i32) -> bool {
    // SAFETY: a bad handle is an error.
    unsafe { SetThreadPriority(thread, priority) != 0 }
}

/// A thread that can still be changed from others, and be asked whether it has ended.
pub(super) struct Thread(HANDLE);

// SAFETY: a handle is valid in the whole process.
unsafe impl Send for Thread {}

impl Thread {
    pub(super) fn current() -> Option<Self> {
        let access = THREAD_QUERY_LIMITED_INFORMATION
            | THREAD_SET_INFORMATION
            | THREAD_SET_LIMITED_INFORMATION
            | THREAD_SYNCHRONIZE;
        let process = current_process();
        let mut thread = null_mut();
        // SAFETY: the constants for this process and this thread, and a valid place for the handle.
        let succeeded = unsafe {
            DuplicateHandle(
                process,
                current_thread(),
                process,
                &mut thread,
                access,
                0,
                0,
            )
        };
        (succeeded != 0 && !thread.is_null()).then_some(Self(thread))
    }

    pub(super) fn handle(&self) -> HANDLE {
        self.0
    }

    pub(super) fn has_ended(&self) -> bool {
        // SAFETY: the handle is open. This does not wait.
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        // SAFETY: opened by `current`, and closed only here.
        unsafe { CloseHandle(self.0) };
    }
}
