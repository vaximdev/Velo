//! Virtual drives over host folders: on the console, title storage is a
//! drive of its own, and titles build paths on that assumption.
//!
//! Every title import that takes a path is bound here. A path on a virtual
//! drive (`X:\..`, `X:/..`, `X:`, `\\?\X:\..`) is rewritten to the host
//! folder behind it and handed to the host's own function; any other path
//! goes to the host unchanged. A rewritten narrow path goes to the host's
//! wide twin, so host folders outside the ANSI code page work; never to our
//! wide wrapper, which would rewrite the host path a second time when its
//! drive letter is mounted too. Letters are chosen among those the host
//! does not use, so no host drive is hidden.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::{CStr, c_char, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path;
use std::path::Path;
use std::ptr;
use std::slice;
use std::sync::{Mutex, MutexGuard};

use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;

use crate::{HleExport, HleModule, hle_export};

mod opens;

/// The host's own function: what the import would have been bound to.
macro_rules! host {
    ($dll:literal, $name:literal: $ty:ty) => {{
        static ADDRESS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let address = *ADDRESS.get_or_init(|| {
            crate::host::function($dll, $name)
                .unwrap_or_else(|| panic!("the host lacks {}!{}", $dll, $name))
        });
        // SAFETY: the host exports this function with this signature.
        unsafe { std::mem::transmute::<usize, $ty>(address) }
    }};
}
pub(crate) use host;

/// Mounted drives: upper-case letter and host root (UTF-16, no trailing
/// separator, no NUL).
static DRIVES: Mutex<Vec<(u16, Vec<u16>)>> = Mutex::new(Vec::new());

fn drives() -> MutexGuard<'static, Vec<(u16, Vec<u16>)>> {
    DRIVES.lock().unwrap_or_else(|error| error.into_inner())
}

/// Gives the host folder `root` a drive letter (the same one if it already
/// has one): the highest letter neither the host nor another mount uses.
pub fn mount(root: &Path) -> Option<char> {
    let wide = root_wide(root);
    let mut drives = drives();
    if let Some(&(letter, _)) = drives.iter().find(|(_, r)| *r == wide) {
        return char::from_u32(letter.into());
    }
    // SAFETY: no arguments.
    let host = unsafe { GetLogicalDrives() };
    let letter = (b'D'..=b'Z').rev().find(|&index| {
        host >> (index - b'A') & 1 == 0 && !drives.iter().any(|(m, _)| *m == u16::from(index))
    })?;
    tracing::debug!(drive = %char::from(letter), root = %root.display(), "virtual drive: mounted");
    drives.push((letter.into(), wide));
    Some(letter.into())
}

/// Gives the host folder `root` a drive letter the console fixes (titles
/// open their package as `G:\..` and temporary files as `T:\..`). A host
/// drive of that letter is hidden from the title.
pub fn mount_at(letter: char, root: &Path) {
    let letter = letter.to_ascii_uppercase();
    let Some(index) = u32::from(letter)
        .checked_sub(u32::from('A'))
        .filter(|item| *item < 26)
    else {
        return;
    };
    // SAFETY: no arguments.
    let hides_host_drive = unsafe { GetLogicalDrives() } >> index & 1 != 0;
    tracing::debug!(drive = %letter, root = %root.display(), hides_host_drive, "virtual drive: mounted");
    let mut drives = drives();
    drives.retain(|(l, _)| u32::from(*l) != u32::from(letter));
    drives.push((letter as u16, root_wide(root)));
}

/// `root` as UTF-16, absolute, without trailing separators (a drive root
/// keeps its own).
fn root_wide(root: &Path) -> Vec<u16> {
    let root = path::absolute(root).unwrap_or_else(|_| root.to_owned());
    let mut wide: Vec<u16> = root.as_os_str().encode_wide().collect();
    while wide.len() > 3 && wide.last().is_some_and(|value| SEPARATORS.contains(value)) {
        wide.pop();
    }
    wide
}

const SEPARATORS: [u16; 2] = [b'\\' as u16, b'/' as u16];
const VERBATIM: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];

/// Host paths from this length on take the `\\?\` form, which lifts the
/// host's MAX_PATH limit (248 characters for a directory, 260 for a file).
const LONG: usize = 248;

/// `root` and the title's `tail` as a `\\?\` path. That form turns off the
/// host's own clean-up, so `/` becomes `\` and `.` and `..` are resolved
/// here (`..` stops at the root).
fn verbatim(root: &[u16], tail: &[u16]) -> Vec<u16> {
    let backslash = u16::from(b'\\');
    let mut output = if root.starts_with(&VERBATIM) {
        root.to_vec()
    } else if let Some(unc) = root.strip_prefix(&[backslash; 2][..]) {
        let mut output = VERBATIM.to_vec();
        output.extend("UNC\\".encode_utf16());
        output.extend_from_slice(unc);
        output
    } else {
        [&VERBATIM[..], root].concat()
    };
    while output.last() == Some(&backslash) {
        output.pop();
    }
    push_tail(&mut output, tail);
    output
}

fn push_tail(output: &mut Vec<u16>, tail: &[u16]) {
    let backslash = u16::from(b'\\');
    let dot = u16::from(b'.');
    let mut pieces: Vec<&[u16]> = Vec::new();
    for piece in tail.split(|c| SEPARATORS.contains(c)) {
        match piece {
            [] => {}
            [d] if *d == dot => {}
            [d, e] if [*d, *e] == [dot; 2] => drop(pieces.pop()),
            _ => pieces.push(piece),
        }
    }
    for piece in pieces {
        output.push(backslash);
        output.extend_from_slice(piece);
    }
}

/// The host path, NUL-terminated, for `path` (without its NUL) if it is on
/// a virtual drive.
pub(crate) fn translate(file_path: &[u16]) -> Option<Vec<u16>> {
    let (prefix, remainder) = match file_path.strip_prefix(&VERBATIM[..]) {
        Some(remainder) => (&VERBATIM[..], remainder),
        None => (&[][..], file_path),
    };
    let &[letter, colon, ..] = remainder else {
        return None;
    };
    if colon != u16::from(b':') {
        return None;
    }
    let letter = u8::try_from(letter).ok().filter(u8::is_ascii_alphabetic)?;
    let letter = u16::from(letter.to_ascii_uppercase());
    let drives = drives();
    let (_, root) = drives.iter().find(|(l, _)| *l == letter)?;
    let tail = &remainder[2..];
    if prefix.is_empty() && root.len() + tail.len() >= LONG {
        let mut output = verbatim(root, tail);
        output.push(0);
        return Some(output);
    }
    let mut output = prefix.to_vec();
    output.extend_from_slice(root);
    push_tail(&mut output, tail);
    output.push(0);
    Some(output)
}

/// A title's wide path: the host path when it is on a virtual drive, else
/// the title's own pointer.
struct Wide(*const u16, Option<Vec<u16>>);

impl Wide {
    fn ptr(&self) -> *const u16 {
        self.1.as_ref().map_or(self.0, |value| value.as_ptr())
    }
}

fn wide(file_path: *const u16) -> Wide {
    if file_path.is_null() {
        return Wide(file_path, None);
    }
    const PATH_CAP: usize = 32_768;
    // SAFETY: the title passes a NUL-terminated path.
    let path_slice = unsafe {
        let length = (0..PATH_CAP)
            .take_while(|&index| *file_path.add(index) != 0)
            .count();
        if length == PATH_CAP {
            return Wide(file_path, None);
        }
        slice::from_raw_parts(file_path, length)
    };
    let host = translate(path_slice);
    trace(path_slice, host.as_deref());
    Wide(file_path, host)
}

/// Every title path at trace level, with the host path if rewritten.
fn trace(path: &[u16], host: Option<&[u16]>) {
    tracing::trace!(
        path = %String::from_utf16_lossy(path),
        host = host.map(|h| String::from_utf16_lossy(&h[..h.len() - 1])),
        "title path: passed to the host"
    );
}

/// A narrow path (ANSI code page, as the host decodes it) on a virtual
/// drive, as a wide host path.
fn narrow(path: *const c_char) -> Option<Vec<u16>> {
    if path.is_null() {
        return None;
    }
    // SAFETY: the title passes a NUL-terminated path.
    let bytes = unsafe { CStr::from_ptr(path) }.to_bytes();
    // The drive part is ASCII in every code page; decode only candidates.
    match bytes.strip_prefix(br"\\?\").unwrap_or(bytes) {
        [letter, b':', ..] if letter.is_ascii_alphabetic() => {}
        _ => {
            tracing::trace!(path = %String::from_utf8_lossy(bytes), "title path: passed to the host");
            return None;
        }
    }
    let length = i32::try_from(bytes.len()).ok()?;
    // SAFETY: sizing call, then a call with room for `n` units.
    let wide = unsafe {
        let n = MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), length, ptr::null_mut(), 0);
        let mut wide = vec![0u16; usize::try_from(n).ok()?];
        MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), length, wide.as_mut_ptr(), n);
        wide
    };
    let host = translate(&wide);
    trace(&wide, host.as_deref());
    host
}

/// An ASCII mode string (`"rb"`, `"w, ccs=UTF-8"`) for a wide CRT call.
fn widen(chosen_mode: *const c_char) -> Vec<u16> {
    if chosen_mode.is_null() {
        return vec![0];
    }
    // SAFETY: a NUL-terminated mode string.
    let raw_bytes = unsafe { CStr::from_ptr(chosen_mode) }.to_bytes();
    raw_bytes
        .iter()
        .map(|&byte| u16::from(byte))
        .chain([0])
        .collect()
}

type Handle = *mut c_void;
type File = *mut c_void;

// kernel32 and its file API sets.

// The title's opens take their flags from `opens::flags_for`
// (`VELO_FILES_BUFFERED`); the `buffered` argument of the inner functions is
// that switch, kept apart so tests can open both ways in one process.

pub extern "system" fn CreateFileW(
    file_path: *const u16,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flag_bits: u32,
    template: Handle,
) -> Handle {
    create_file_w(
        file_path,
        access,
        share,
        security,
        disposition,
        flag_bits,
        template,
        opens::buffered(),
    )
}

fn create_file_w(
    file_path: *const u16,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flag_bits: u32,
    template: Handle,
    buffered: bool,
) -> Handle {
    let given = opens::flags_for(access, flag_bits, buffered);
    opens::note(access, flag_bits, given);
    let native = || {
        open_w_as_given(
            file_path,
            access,
            share,
            security,
            disposition,
            given,
            template,
        )
    };
    extents::open(
        native,
        access,
        share,
        disposition,
        given,
        security.is_null() && template.is_null(),
    )
}

/// `CreateFileW` with the flags as given, never rewritten: for our own
/// opens (DirectStorage's), which are not the title's to buffer.
pub(crate) fn open_w_as_given(
    file_path: *const u16,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flag_bits: u32,
    template: Handle,
) -> Handle {
    let wide_result = wide(file_path);
    host!("kernel32.dll", "CreateFileW": extern "system" fn(*const u16, u32, u32, *const c_void, u32, u32, Handle) -> Handle)(
        wide_result.ptr(),
        access,
        share,
        security,
        disposition,
        flag_bits,
        template,
    )
}

pub extern "system" fn CreateFileA(
    file_path: *const c_char,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flag_bits: u32,
    template: Handle,
) -> Handle {
    create_file_a(
        file_path,
        access,
        share,
        security,
        disposition,
        flag_bits,
        template,
        opens::buffered(),
    )
}

fn create_file_a(
    file_path: *const c_char,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flag_bits: u32,
    template: Handle,
    buffered: bool,
) -> Handle {
    let given = opens::flags_for(access, flag_bits, buffered);
    opens::note(access, flag_bits, given);
    let flag_bits = given;
    let native = || match narrow(file_path) {
        Some(p) => {
            host!("kernel32.dll", "CreateFileW": extern "system" fn(*const u16, u32, u32, *const c_void, u32, u32, Handle) -> Handle)(
                p.as_ptr(),
                access,
                share,
                security,
                disposition,
                flag_bits,
                template,
            )
        }
        None => {
            host!("kernel32.dll", "CreateFileA": extern "system" fn(*const c_char, u32, u32, *const c_void, u32, u32, Handle) -> Handle)(
                file_path,
                access,
                share,
                security,
                disposition,
                flag_bits,
                template,
            )
        }
    };
    extents::open(
        native,
        access,
        share,
        disposition,
        given,
        security.is_null() && template.is_null(),
    )
}

/// Used by Bink.
pub extern "system" fn CreateFile2(
    file_path: *const u16,
    access: u32,
    share: u32,
    disposition: u32,
    parameters: *const c_void,
) -> Handle {
    create_file2(
        file_path,
        access,
        share,
        disposition,
        parameters,
        opens::buffered(),
    )
}

/// The flags are the params' `dwFileFlags` (none without params). Other
/// flags go in a copy of the params; the title's are left as they were.
fn create_file2(
    file_path: *const u16,
    access: u32,
    share: u32,
    disposition: u32,
    parameters: *const c_void,
    buffered: bool,
) -> Handle {
    use windows_sys::Win32::Storage::FileSystem::CREATEFILE2_EXTENDED_PARAMETERS;
    const SIZE: usize = size_of::<CREATEFILE2_EXTENDED_PARAMETERS>();
    // SAFETY: the title's params begin with their size. Only params of the
    // size we know are copied (a copy of others would lose or invent bytes).
    let entire = !parameters.is_null()
        && unsafe { parameters.cast::<u32>().read_unaligned() } as usize == SIZE;
    let mut none = None;
    let mut ordinary = parameters.is_null();
    let mut effective = 0;
    if entire {
        // SAFETY: the title's params, a struct of this layout and size.
        let mut duplicate = unsafe {
            parameters
                .cast::<CREATEFILE2_EXTENDED_PARAMETERS>()
                .read_unaligned()
        };
        let flag_bits = duplicate.dwFileFlags;
        let given = opens::flags_for(access, flag_bits, buffered);
        opens::note(access, flag_bits, given);
        effective = given | duplicate.dwFileAttributes;
        ordinary = duplicate.lpSecurityAttributes.is_null()
            && duplicate.hTemplateFile.is_null()
            && duplicate.dwSecurityQosFlags == 0;
        if given != flag_bits {
            duplicate.dwFileFlags = given;
            none = Some(duplicate);
        }
    }
    let parameters = none
        .as_ref()
        .map_or(parameters, |this_none| ptr::from_ref(this_none).cast());
    let wide_result = wide(file_path);
    let native = || {
        host!("kernel32.dll", "CreateFile2": extern "system" fn(*const u16, u32, u32, u32, *const c_void) -> Handle)(
            wide_result.ptr(),
            access,
            share,
            disposition,
            parameters,
        )
    };
    extents::open(native, access, share, disposition, effective, ordinary)
}

pub extern "system" fn DeleteFileA(file_path: *const c_char) -> i32 {
    match narrow(file_path) {
        Some(p) => {
            host!("kernel32.dll", "DeleteFileW": extern "system" fn(*const u16) -> i32)(p.as_ptr())
        }
        None => host!("kernel32.dll", "DeleteFileA": extern "system" fn(*const c_char) -> i32)(
            file_path,
        ),
    }
}

pub extern "system" fn DeleteFileW(file_path: *const u16) -> i32 {
    let wide_result = wide(file_path);
    host!("kernel32.dll", "DeleteFileW": extern "system" fn(*const u16) -> i32)(wide_result.ptr())
}

pub extern "system" fn RemoveDirectoryW(file_path: *const u16) -> i32 {
    let wide_result = wide(file_path);
    host!("kernel32.dll", "RemoveDirectoryW": extern "system" fn(*const u16) -> i32)(
        wide_result.ptr(),
    )
}

pub extern "system" fn SetFileAttributesW(file_path: *const u16, attributes: u32) -> i32 {
    let wide_result = wide(file_path);
    host!("kernel32.dll", "SetFileAttributesW": extern "system" fn(*const u16, u32) -> i32)(
        wide_result.ptr(),
        attributes,
    )
}

pub extern "system" fn GetFileAttributesA(file_path: *const c_char) -> u32 {
    match narrow(file_path) {
        Some(p) => {
            host!("kernel32.dll", "GetFileAttributesW": extern "system" fn(*const u16) -> u32)(
                p.as_ptr(),
            )
        }
        None => {
            host!("kernel32.dll", "GetFileAttributesA": extern "system" fn(*const c_char) -> u32)(
                file_path,
            )
        }
    }
}

pub extern "system" fn CreateDirectoryW(file_path: *const u16, security: *const c_void) -> i32 {
    let wide_result = wide(file_path);
    host!("kernel32.dll", "CreateDirectoryW": extern "system" fn(*const u16, *const c_void) -> i32)(
        wide_result.ptr(),
        security,
    )
}

pub extern "system" fn GetFileAttributesExW(
    file_path: *const u16,
    level: i32,
    details: *mut c_void,
) -> i32 {
    let wide_result = wide(file_path);
    host!("kernel32.dll", "GetFileAttributesExW": extern "system" fn(*const u16, i32, *mut c_void) -> i32)(
        wide_result.ptr(),
        level,
        details,
    )
}

pub extern "system" fn GetFileAttributesW(file_path: *const u16) -> u32 {
    let wide_result = wide(file_path);
    host!("kernel32.dll", "GetFileAttributesW": extern "system" fn(*const u16) -> u32)(
        wide_result.ptr(),
    )
}

pub extern "system" fn GetDiskFreeSpaceExW(
    file_path: *const u16,
    available: *mut u64,
    total: *mut u64,
    free: *mut u64,
) -> i32 {
    let wide_result = wide(file_path);
    host!("kernel32.dll", "GetDiskFreeSpaceExW": extern "system" fn(*const u16, *mut u64, *mut u64, *mut u64) -> i32)(
        wide_result.ptr(),
        available,
        total,
        free,
    )
}

/// Wants a volume root: a virtual drive answers for the host volume its
/// folder is on.
pub extern "system" fn GetDiskFreeSpaceW(
    root: *const u16,
    sectors_per_cluster: *mut u32,
    bytes_per_sector: *mut u32,
    free_clusters: *mut u32,
    clusters: *mut u32,
) -> i32 {
    let mut wide_result = wide(root);
    if let Some(host) = &mut wide_result.1
        && let [letter, colon, sep, ..] = host[..]
        && colon == u16::from(b':')
        && SEPARATORS.contains(&sep)
    {
        *host = vec![letter, colon, sep, 0];
    }
    host!("kernel32.dll", "GetDiskFreeSpaceW": extern "system" fn(*const u16, *mut u32, *mut u32, *mut u32, *mut u32) -> i32)(
        wide_result.ptr(),
        sectors_per_cluster,
        bytes_per_sector,
        free_clusters,
        clusters,
    )
}

pub extern "system" fn FindFirstFileW(file_path: *const u16, payload: *mut c_void) -> Handle {
    let wide_result = wide(file_path);
    host!("kernel32.dll", "FindFirstFileW": extern "system" fn(*const u16, *mut c_void) -> Handle)(
        wide_result.ptr(),
        payload,
    )
}

pub extern "system" fn FindFirstFileExW(
    file_path: *const u16,
    level: i32,
    payload: *mut c_void,
    search: i32,
    filter: *mut c_void,
    flag_bits: u32,
) -> Handle {
    let wide_result = wide(file_path);
    host!("kernel32.dll", "FindFirstFileExW": extern "system" fn(*const u16, i32, *mut c_void, i32, *mut c_void, u32) -> Handle)(
        wide_result.ptr(),
        level,
        payload,
        search,
        filter,
        flag_bits,
    )
}

pub extern "system" fn MoveFileExW(
    origin: *const u16,
    destination: *const u16,
    flag_bits: u32,
) -> i32 {
    let (origin, destination) = (wide(origin), wide(destination));
    host!("kernel32.dll", "MoveFileExW": extern "system" fn(*const u16, *const u16, u32) -> i32)(
        origin.ptr(),
        destination.ptr(),
        flag_bits,
    )
}

pub extern "system" fn SetCurrentDirectoryA(file_path: *const c_char) -> i32 {
    match narrow(file_path) {
        Some(p) => {
            host!("kernel32.dll", "SetCurrentDirectoryW": extern "system" fn(*const u16) -> i32)(
                p.as_ptr(),
            )
        }
        None => {
            host!("kernel32.dll", "SetCurrentDirectoryA": extern "system" fn(*const c_char) -> i32)(
                file_path,
            )
        }
    }
}

// The C runtime (ucrtbase, which the title's CRT imports bind to).

pub extern "C" fn _wfopen(file_path: *const u16, chosen_mode: *const u16) -> File {
    let wide_result = wide(file_path);
    host!("ucrtbase.dll", "_wfopen": extern "C" fn(*const u16, *const u16) -> File)(
        wide_result.ptr(),
        chosen_mode,
    )
}

pub extern "C" fn _wfopen_s(
    file: *mut File,
    file_path: *const u16,
    chosen_mode: *const u16,
) -> i32 {
    let wide_result = wide(file_path);
    host!("ucrtbase.dll", "_wfopen_s": extern "C" fn(*mut File, *const u16, *const u16) -> i32)(
        file,
        wide_result.ptr(),
        chosen_mode,
    )
}

pub extern "C" fn _wfsopen(file_path: *const u16, chosen_mode: *const u16, share: i32) -> File {
    let wide_result = wide(file_path);
    host!("ucrtbase.dll", "_wfsopen": extern "C" fn(*const u16, *const u16, i32) -> File)(
        wide_result.ptr(),
        chosen_mode,
        share,
    )
}

// A synchronous file object has one cursor. Keep an open generation private
// to its creator and serialize reads (including fallbacks) and seeks there.
// A duplicate escapes that protocol, so retire the cache before duplicating.
// ReadFileEx requires an asynchronous handle. WriteFile and SetEndOfFile
// require rights these opens do not have. All three stay host imports.
mod extents {
    use super::Handle;
    use std::cell::UnsafeCell;
    use std::collections::{HashMap, VecDeque};
    use std::env;
    use std::fs::File;
    use std::os::windows::fs::FileExt;
    use std::os::windows::io::OwnedHandle;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::ptr;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, LazyLock, Mutex, OnceLock};
    use windows_sys::Win32;
    use windows_sys::Win32::Foundation::{
        self as win, GENERIC_READ, GetLastError, INVALID_HANDLE_VALUE, SetLastError,
    };
    use windows_sys::Win32::Storage::FileSystem as fs;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    use windows_sys::Win32::System::{
        IO::{self, OVERLAPPED},
        Threading::WaitForSingleObject,
    };

    pub(super) fn enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED.get_or_init(|| {
            let stored = unsafe { GetLastError() };
            let value = env::var("VELO_READONLY_EXTENT_CACHE").ok();
            unsafe { SetLastError(stored) };
            parse_enabled(value.as_deref())
        })
    }

    fn parse_enabled(value: Option<&str>) -> bool {
        value.is_some_and(|value| {
            let value = value.trim();
            ["1", "on", "true", "yes"]
                .iter()
                .any(|enabled| value.eq_ignore_ascii_case(enabled))
        })
    }

    #[test]
    fn extent_cache_switch_requires_explicit_opt_in() {
        assert!(!parse_enabled(None));
        for value in ["", " ", "0", "  OfF ", "false", "no", "unexpected"] {
            assert!(!parse_enabled(Some(value)), "{value:?}");
        }
        for value in ["1", "on", "true", "yes", "  TrUe "] {
            assert!(parse_enabled(Some(value)), "{value:?}");
        }
    }

    pub(super) const BLOCK: usize = 128 * 1024;
    const SHARDS: usize = 16;
    const PER_SHARD: usize = (32 * 1024 * 1024) / BLOCK / SHARDS;

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Identity {
        volume: u32,
        index: u64,
        size: u64,
    }

    fn identify(raw_handle: Handle) -> Option<Identity> {
        let mut details = fs::BY_HANDLE_FILE_INFORMATION::default();
        let mut size = 0;
        // SAFETY: the output structures are local and fully sized.
        unsafe {
            if fs::GetFileType(raw_handle) != fs::FILE_TYPE_DISK
                || fs::GetFileSizeEx(raw_handle, &mut size) == 0
                || size <= 0
                || fs::GetFileInformationByHandle(raw_handle, &mut details) == 0
                || details.dwFileAttributes
                    & (fs::FILE_ATTRIBUTE_DIRECTORY
                        | fs::FILE_ATTRIBUTE_DEVICE
                        | fs::FILE_ATTRIBUTE_REPARSE_POINT
                        | fs::FILE_ATTRIBUTE_OFFLINE)
                    != 0
            {
                return None;
            }
        }
        let index = (u64::from(details.nFileIndexHigh) << 32) | u64::from(details.nFileIndexLow);
        (index != 0).then_some(Identity {
            volume: details.dwVolumeSerialNumber,
            index,
            size: size as u64,
        })
    }

    // Shared readers can take exclusive byte-range locks, even beyond EOF.
    // A lock/unlock probe would interfere with their own locking. Instead
    // require a level-2 oplock on a private open. It can't be granted over
    // a byte-range lock and breaks without acknowledgement on any lock.
    // The guest handle is always synchronous. Only the break notification
    // is asynchronous, and never touches guest storage.
    struct ReadLease {
        file: File,
        event: OwnedHandle,
        request: Box<UnsafeCell<OVERLAPPED>>,
    }

    // SAFETY: the request stays at a stable address, is only written by
    // the kernel, and is drained before the private handles are dropped.
    unsafe impl Send for ReadLease {}

    impl ReadLease {
        fn acquire(raw_handle: Handle, identity: Identity) -> Option<Self> {
            use windows_sys::Win32::System::{
                Ioctl::FSCTL_REQUEST_OPLOCK_LEVEL_2, Threading::CreateEventW,
            };
            unsafe {
                let another = fs::ReOpenFile(
                    raw_handle,
                    GENERIC_READ,
                    fs::FILE_SHARE_READ,
                    fs::FILE_FLAG_OVERLAPPED,
                );
                if another == INVALID_HANDLE_VALUE {
                    return None;
                }
                let file = File::from_raw_handle(another);
                if identify(another)? != identity {
                    return None;
                }
                let raw_value = CreateEventW(ptr::null(), 1, 0, ptr::null());
                if raw_value.is_null() {
                    return None;
                }
                let event = OwnedHandle::from_raw_handle(raw_value);
                let request = Box::new(UnsafeCell::new(OVERLAPPED {
                    hEvent: raw_value,
                    ..Default::default()
                }));
                if IO::DeviceIoControl(
                    another,
                    FSCTL_REQUEST_OPLOCK_LEVEL_2,
                    ptr::null(),
                    0,
                    null_mut(),
                    0,
                    null_mut(),
                    request.get(),
                ) != 0
                    || GetLastError() != win::ERROR_IO_PENDING
                {
                    return None;
                }
                Some(Self {
                    file,
                    event,
                    request,
                })
            }
        }

        fn valid(&self) -> bool {
            unsafe { WaitForSingleObject(self.event.as_raw_handle(), 0) == win::WAIT_TIMEOUT }
        }
    }

    impl Drop for ReadLease {
        fn drop(&mut self) {
            // A cancellation can race a normal break. Either completion
            // signals this private manual-reset event.
            unsafe {
                IO::CancelIoEx(self.file.as_raw_handle(), self.request.get());
                WaitForSingleObject(self.event.as_raw_handle(), u32::MAX);
            }
        }
    }

    struct Open {
        // A private duplicate keeps this particular file object alive for
        // CompareObjectHandles, even across a close outside our imports.
        pin: File,
        id: Identity,
        generation: u64,
        lease: Option<ReadLease>,
        #[cfg(test)]
        fills: std::cell::Cell<usize>,
        #[cfg(test)]
        served: std::cell::Cell<usize>,
    }

    struct Block {
        id: Identity,
        generation: u64,
        start: u64,
        bytes: Arc<Vec<u8>>,
    }

    static CACHE: [Mutex<VecDeque<Block>>; SHARDS] =
        [const { Mutex::new(VecDeque::new()) }; SHARDS];
    type Slot = Arc<Mutex<Option<Open>>>;
    static FILES: LazyLock<Mutex<HashMap<usize, Slot>>> = LazyLock::new(Default::default);

    fn slot(raw_handle: Handle) -> Option<Slot> {
        FILES
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&(raw_handle as usize))
            .cloned()
    }

    // Finish any cached operation before closing the last pinned handle
    // or handing a duplicate out that can use the cursor without our lock.
    fn retire(raw_handle: Handle) {
        if let Some(slot) = slot(raw_handle) {
            unlink(
                raw_handle,
                &slot,
                &mut slot.lock().unwrap_or_else(|error| error.into_inner()),
            );
        }
    }

    // The table lock never nests a cursor or shard lock.
    fn detach(raw_handle: Handle, slot: &Slot) {
        let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
        if files
            .get(&(raw_handle as usize))
            .is_some_and(|file| Arc::ptr_eq(file, slot))
        {
            files.remove(&(raw_handle as usize));
        }
    }

    fn unlink(raw_handle: Handle, slot: &Slot, current_state: &mut Option<Open>) {
        detach(raw_handle, slot);
        *current_state = None;
    }

    // A close outside the file imports can strand a private duplicate.
    // Only on a sharing violation, discard proven stale pins and retry
    // once. Neither the table nor other files wait on an active reader.
    fn clear_stale() -> bool {
        let slots: Vec<_> = FILES
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|(&h, s)| (h as Handle, s.clone()))
            .collect();
        let mut removed = false;
        for (h, slot) in slots {
            if let Ok(mut current_state) = slot.try_lock()
                && let Some(file) = current_state.as_ref()
                && unsafe { win::CompareObjectHandles(h, file.pin.as_raw_handle()) } == 0
            {
                unlink(h, &slot, &mut current_state);
                removed = true;
            }
        }
        removed
    }

    pub(super) fn open(
        native: impl Fn() -> Handle,
        access: u32,
        share: u32,
        disposition: u32,
        flag_bits: u32,
        ordinary: bool,
    ) -> Handle {
        if !enabled() {
            return native();
        }
        let earlier = unsafe { GetLastError() };
        let mut native_result = native();
        if native_result == INVALID_HANDLE_VALUE
            && unsafe { GetLastError() } == win::ERROR_SHARING_VIOLATION
        {
            if clear_stale() {
                unsafe { SetLastError(earlier) };
                native_result = native();
            } else {
                unsafe { SetLastError(win::ERROR_SHARING_VIOLATION) };
            }
        }
        if native_result == INVALID_HANDLE_VALUE || native_result.is_null() {
            return native_result;
        }
        let stored = unsafe { GetLastError() };
        // A successful open owns a new generation, even if Windows reused
        // the integer while an older read still holds its slot.
        if let Some(previous) = slot(native_result) {
            detach(native_result, &previous);
        }
        if ordinary
            && disposition == fs::OPEN_EXISTING
            && access & (GENERIC_READ | fs::FILE_READ_DATA) != 0
            && access & !(GENERIC_READ | fs::FILE_GENERIC_READ) == 0
            && share & !fs::FILE_SHARE_READ == 0
            && flag_bits
                & !(fs::FILE_FLAG_SEQUENTIAL_SCAN
                    | fs::FILE_FLAG_RANDOM_ACCESS
                    | fs::FILE_ATTRIBUTE_NORMAL)
                == 0
            && let Some(file) = Open::new(native_result, share)
        {
            let slot = Arc::new(Mutex::new(Some(file)));
            let previous = FILES
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(native_result as usize, slot);
            drop(previous);
        }
        unsafe { SetLastError(stored) };
        native_result
    }

    impl Open {
        fn new(raw_handle: Handle, share: u32) -> Option<Self> {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let identifier = identify(raw_handle)?;
            // SAFETY: a successful duplicate/reopen transfers one owned handle.
            unsafe {
                let p = GetCurrentProcess();
                let mut duplicate = null_mut();
                if win::DuplicateHandle(
                    p,
                    raw_handle,
                    p,
                    &mut duplicate,
                    0,
                    0,
                    win::DUPLICATE_SAME_ACCESS,
                ) == 0
                {
                    return None;
                }
                let pin = File::from_raw_handle(duplicate);
                let lease = if share == fs::FILE_SHARE_READ {
                    Some(ReadLease::acquire(raw_handle, identifier)?)
                } else {
                    None
                };
                Some(Self {
                    pin,
                    id: identifier,
                    generation: NEXT.fetch_add(1, Ordering::Relaxed),
                    lease,
                    #[cfg(test)]
                    fills: Default::default(),
                    #[cfg(test)]
                    served: Default::default(),
                })
            }
        }

        fn block(&self, begin: u64) -> Option<Arc<Vec<u8>>> {
            let shard = &CACHE[((self.id.index ^ (begin / BLOCK as u64)) as usize) % SHARDS];
            {
                let mut lru = shard.lock().unwrap_or_else(|error| error.into_inner());
                if let Some(i) = lru.iter().position(|this_lru| {
                    this_lru.generation == self.generation
                        && this_lru.id == self.id
                        && this_lru.start == begin
                }) {
                    let remove_result = lru.remove(i)?;
                    let raw_bytes = remove_result.bytes.clone();
                    lru.push_front(remove_result);
                    return Some(raw_bytes);
                }
            }
            // Same-open misses coalesce under the cursor lock. Never do disk
            // I/O or touch title memory while holding a shard.
            let total = (self.id.size - begin).min(BLOCK as u64) as usize;
            let mut raw_bytes = Vec::new();
            raw_bytes.try_reserve_exact(total).ok()?;
            raw_bytes.resize(total, 0);
            if self.pin.seek_read(&mut raw_bytes, begin).ok()? != total {
                return None;
            }
            #[cfg(test)]
            self.fills.set(self.fills.get() + 1);
            let raw_bytes = Arc::new(raw_bytes);
            let mut lru = shard.lock().unwrap_or_else(|error| error.into_inner());
            if lru.len() == PER_SHARD {
                lru.pop_back();
            }
            lru.push_front(Block {
                id: self.id,
                generation: self.generation,
                start: begin,
                bytes: raw_bytes.clone(),
            });
            Some(raw_bytes)
        }
    }

    #[cfg(test)]
    pub(super) fn stats(raw_handle: Handle) -> Option<(usize, usize)> {
        let slot = slot(raw_handle)?;
        let lock_guard = slot.lock().unwrap_or_else(|error| error.into_inner());
        let open = lock_guard.as_ref()?;
        Some((open.fills.get(), open.served.get()))
    }

    impl Drop for Open {
        fn drop(&mut self) {
            for shard in &CACHE {
                shard
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .retain(|this_shard| this_shard.generation != self.generation);
            }
        }
    }

    fn attempt(
        file: &Open,
        buffer: *mut u8,
        length: u32,
        read: *mut u32,
        overlapped: *mut OVERLAPPED,
    ) -> Option<()> {
        if !(1..=256 * 1024).contains(&length)
            || buffer.is_null()
            || (read.is_null() && overlapped.is_null())
        {
            return None;
        }
        let raw_handle = file.pin.as_raw_handle();
        let mut earlier = 0;
        if unsafe { fs::SetFilePointerEx(raw_handle, 0, &mut earlier, fs::FILE_CURRENT) } == 0 {
            return None;
        }
        let displacement = if overlapped.is_null() {
            earlier as u64
        } else {
            // Leave event reset/signaling, tagged handles and invalid events
            // entirely to ReadFile. The title supplies a live OVERLAPPED.
            unsafe {
                if !overlapped.is_aligned() || !(*overlapped).hEvent.is_null() {
                    return None;
                }
                let position = (*overlapped).Anonymous.Anonymous;
                (u64::from(position.OffsetHigh) << 32) | u64::from(position.Offset)
            }
        };
        // Keep host EOF errors, sentinel offsets and zero byte reads native.
        if displacement >= file.id.size {
            return None;
        }
        let total = (file.id.size - displacement).min(u64::from(length)) as usize;
        let finish = displacement + total as u64;
        let first = displacement / BLOCK as u64 * BLOCK as u64;
        let fill = || {
            let mut blocks = Vec::with_capacity(3);
            for begin in (first..finish).step_by(BLOCK) {
                blocks.push(file.block(begin)?);
            }
            if file.lease.as_ref().is_some_and(|lease| !lease.valid()) {
                return None;
            }
            // The surrounding watch lease covers the entire requested range.
            // Ask the kernel to copy, so a newly protected page fails the
            // operation instead of faulting in an ordinary user-mode memcpy.
            let mut copied = 0;
            for block in blocks {
                let skip = (displacement as usize + copied) % BLOCK;
                let n = (block.len() - skip).min(total - copied);
                if unsafe {
                    Win32::System::Diagnostics::Debug::ReadProcessMemory(
                        GetCurrentProcess(),
                        block[skip..].as_ptr().cast(),
                        buffer.wrapping_add(copied).cast(),
                        n,
                        null_mut(),
                    )
                } == 0
                {
                    return None;
                }
                copied += n;
            }
            if unsafe {
                fs::SetFilePointerEx(raw_handle, finish as i64, null_mut(), fs::FILE_BEGIN)
            } == 0
            {
                return None;
            }
            Some(())
        };
        if fill().is_none() {
            // Positioned fills can move the shared cursor. Undo that
            // before retrying the exact original call.
            unsafe {
                fs::SetFilePointerEx(raw_handle, earlier, null_mut(), fs::FILE_BEGIN);
            }
            return None;
        }
        // SAFETY: standard ReadFile output arguments, synchronous completion.
        unsafe {
            if !overlapped.is_null() {
                (*overlapped).InternalHigh = total;
                (*overlapped).Internal = 0;
            }
            if !read.is_null() {
                read.write_unaligned(total as u32);
            }
        }
        Some(())
    }

    pub(super) fn read_file(
        raw_handle: Handle,
        buffer: *mut u8,
        length: u32,
        read: *mut u32,
        overlapped: *mut OVERLAPPED,
        native: impl FnOnce() -> (i32, u32),
    ) -> (i32, u32) {
        let stored = unsafe { GetLastError() };
        if let Some(slot) = slot(raw_handle) {
            let mut current_state = slot.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(file) = current_state.as_ref() {
                if unsafe { win::CompareObjectHandles(raw_handle, file.pin.as_raw_handle()) } == 0
                    || file.lease.as_ref().is_some_and(|lease| !lease.valid())
                {
                    unlink(raw_handle, &slot, &mut current_state);
                } else if attempt(file, buffer, length, read, overlapped).is_some() {
                    #[cfg(test)]
                    file.served.set(file.served.get() + 1);
                    return (1, stored);
                }
                unsafe { SetLastError(stored) };
                return native();
            }
        }
        unsafe { SetLastError(stored) };
        native()
    }

    pub(super) extern "system" fn CloseHandle(raw_handle: Handle) -> i32 {
        let stored = unsafe { GetLastError() };
        retire(raw_handle);
        unsafe {
            SetLastError(stored);
            win::CloseHandle(raw_handle)
        }
    }

    pub(super) extern "system" fn DuplicateHandle(
        source: Handle,
        raw_handle: Handle,
        target: Handle,
        output: *mut Handle,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32 {
        // Includes DUPLICATE_CLOSE_SOURCE, even when duplication fails.
        let stored = unsafe { GetLastError() };
        retire(raw_handle);
        unsafe {
            SetLastError(stored);
            win::DuplicateHandle(source, raw_handle, target, output, access, inherit, options)
        }
    }

    fn seek<T>(raw_handle: Handle, callback: impl FnOnce() -> T) -> T {
        let stored = unsafe { GetLastError() };
        let slot = slot(raw_handle);
        let retained = slot.as_ref().map(|this_slot| {
            this_slot
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner())
        });
        unsafe { SetLastError(stored) };
        let result = callback();
        let error = unsafe { GetLastError() };
        drop(retained);
        drop(slot);
        unsafe { SetLastError(error) };
        result
    }

    pub(super) extern "system" fn SetFilePointer(
        raw_handle: Handle,
        low: i32,
        high: *mut i32,
        chosen_mode: u32,
    ) -> u32 {
        seek(raw_handle, || unsafe {
            fs::SetFilePointer(raw_handle, low, high, chosen_mode)
        })
    }
    pub(super) extern "system" fn SetFilePointerEx(
        raw_handle: Handle,
        by: i64,
        position: *mut i64,
        chosen_mode: u32,
    ) -> i32 {
        seek(raw_handle, || unsafe {
            fs::SetFilePointerEx(raw_handle, by, position, chosen_mode)
        })
    }
}

// Kernel reads into title memory. The GPU side leaves blocks of title GPU
// buffers read-only to see the title's next write, and the kernel's writes
// fail there instead of faulting into its handler; the title's
// synchronous reads (title+0x313fc0) read straight into 4 KiB-aligned
// destinations and retry a failed `ReadFile` forever. So the destination
// is opened first. A block guarded again before the kernel writes it (the
// guard over all the views of a page protects other views from other
// threads) fails that `ReadFile`, and the title's retry opens it again;
// `fread` has no such retry and reads beside instead (see there).

pub extern "system" fn ReadFile(
    file: *mut c_void,
    buffer: *mut u8,
    len: u32,
    read: *mut u32,
    overlapped: *mut c_void,
) -> i32 {
    use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, GetLastError, SetLastError};
    // Opened before the read; the consumers of the bytes are told once they
    // are in, whether the read succeeded or failed (part may be written).
    velo_gpu::kernel_write_begins(buffer as usize, len as usize);
    let (finished, error) = {
        // The kernel's write into a page that is not mapped fails the read
        // with no fault a handler could wait out: no change of the runtime's
        // takes a view under these bytes away meanwhile (a view is taken
        // away whole and mapped again to change one page of it, `xmem.rs`).
        // A read that completes later (overlapped) is not held.
        let _held = velo_gpu::title_memory_reading(buffer as usize, len as usize);
        let native = host!("kernel32.dll", "ReadFile": extern "system" fn(*mut c_void, *mut u8, u32, *mut u32, *mut c_void) -> i32);
        let initial = || {
            let finished = native(file, buffer, len, read, overlapped);
            (finished, unsafe { GetLastError() })
        };
        if extents::enabled() {
            extents::read_file(file, buffer, len, read, overlapped.cast(), initial)
        } else {
            initial()
        }
    };
    // An overlapped read still under way gets its bytes later, and nothing
    // here sees it end: its consumers are told now, before the bytes are in.
    // The title's callers read synchronously, so any such read says that
    // premise is wrong (said with their count, at each power of two).
    if finished == 0 && error == ERROR_IO_PENDING {
        static PENDING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = PENDING.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::warn!(
                n,
                len,
                buffer = format_args!("{:#x}", buffer as usize),
                "ReadFile: an overlapped read into title memory completes later; its consumers are told before its bytes are in"
            );
        }
    }
    velo_gpu::kernel_wrote(buffer as usize, len as usize);
    // The title reads the read's own error, not one of the telling's.
    // SAFETY: plain call.
    unsafe { SetLastError(error) };
    finished
}

/// The host CRT reads large requests straight into the caller's buffer
/// through the kernel, whose write fails on a guarded block instead of
/// faulting into the guard. So the bytes are read beside, a chunk at a time
/// (a caller may ask for far more than the file holds), and copied in from
/// user mode, where a guarded block faults into the guard like the title's
/// own writes. Returns the items read, as the CRT does; the bytes of a
/// partial last item are copied too, as the CRT leaves them.
pub extern "C" fn fread(buffer: *mut u8, size: usize, count: usize, stream: File) -> usize {
    let read = host!("ucrtbase.dll", "fread": extern "C" fn(*mut u8, usize, usize, File) -> usize);
    let total = size.saturating_mul(count);
    if buffer.is_null() || total == 0 {
        // The CRT's own checks and answer (EINVAL, or nothing to read).
        return read(buffer, size, count, stream);
    }
    const CHUNK: usize = 1 << 20;
    thread_local! {
        static BESIDE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let limit = total.min(CHUNK);
    let read_into = |beside: &mut Vec<u8>| {
        if beside.len() < limit {
            if beside.capacity() < limit {
                let extra = limit - beside.len();
                beside.reserve_exact(extra);
            }
            beside.resize(limit, 0);
        }
        let mut finished = 0;
        while finished < total {
            let expected = (total - finished).min(CHUNK);
            let read_result = read(beside.as_mut_ptr(), 1, expected, stream);
            if read_result > 0 {
                // Opened before the copy; the consumers are told once the bytes
                // are in.
                velo_gpu::kernel_write_begins(buffer as usize + finished, read_result);
                // SAFETY: the caller's buffer holds `size * count` bytes, and
                // `done + n` is at most that.
                unsafe {
                    ptr::copy_nonoverlapping(beside.as_ptr(), buffer.add(finished), read_result)
                };
                velo_gpu::kernel_wrote(buffer as usize + finished, read_result);
                finished += read_result;
            }
            if read_result < expected {
                break;
            }
        }
        if beside.capacity() > CHUNK {
            beside.clear();
            beside.shrink_to(CHUNK);
        }
        finished / size
    };
    BESIDE
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut beside) => read_into(&mut beside),
            Err(_) => read_into(&mut vec![0u8; limit]),
        })
        .unwrap_or_else(|_| read_into(&mut vec![0u8; limit]))
}

pub extern "C" fn fopen(file_path: *const c_char, chosen_mode: *const c_char) -> File {
    match narrow(file_path) {
        Some(p) => host!("ucrtbase.dll", "_wfopen": extern "C" fn(*const u16, *const u16) -> File)(
            p.as_ptr(),
            widen(chosen_mode).as_ptr(),
        ),
        None => {
            host!("ucrtbase.dll", "fopen": extern "C" fn(*const c_char, *const c_char) -> File)(
                file_path,
                chosen_mode,
            )
        }
    }
}

pub extern "C" fn fopen_s(
    file: *mut File,
    file_path: *const c_char,
    chosen_mode: *const c_char,
) -> i32 {
    match narrow(file_path) {
        Some(p) => {
            host!("ucrtbase.dll", "_wfopen_s": extern "C" fn(*mut File, *const u16, *const u16) -> i32)(
                file,
                p.as_ptr(),
                widen(chosen_mode).as_ptr(),
            )
        }
        None => {
            host!("ucrtbase.dll", "fopen_s": extern "C" fn(*mut File, *const c_char, *const c_char) -> i32)(
                file,
                file_path,
                chosen_mode,
            )
        }
    }
}

/// `_open(path, flags[, mode])` is variadic; on x64 the optional integer
/// travels in the same register either way, so it is passed on as is.
pub extern "C" fn _open(file_path: *const c_char, flag_bits: i32, chosen_mode: i32) -> i32 {
    match narrow(file_path) {
        Some(p) => host!("ucrtbase.dll", "_wopen": extern "C" fn(*const u16, i32, i32) -> i32)(
            p.as_ptr(),
            flag_bits,
            chosen_mode,
        ),
        None => host!("ucrtbase.dll", "_open": extern "C" fn(*const c_char, i32, i32) -> i32)(
            file_path,
            flag_bits,
            chosen_mode,
        ),
    }
}

/// See [`_open`]; used by libHttpClient.
pub extern "C" fn _wopen(file_path: *const u16, flag_bits: i32, chosen_mode: i32) -> i32 {
    let wide_result = wide(file_path);
    host!("ucrtbase.dll", "_wopen": extern "C" fn(*const u16, i32, i32) -> i32)(
        wide_result.ptr(),
        flag_bits,
        chosen_mode,
    )
}

pub extern "C" fn _wstat64(file_path: *const u16, stat: *mut c_void) -> i32 {
    let wide_result = wide(file_path);
    host!("ucrtbase.dll", "_wstat64": extern "C" fn(*const u16, *mut c_void) -> i32)(
        wide_result.ptr(),
        stat,
    )
}

pub extern "C" fn _stat64i32(file_path: *const c_char, stat: *mut c_void) -> i32 {
    match narrow(file_path) {
        Some(p) => {
            host!("ucrtbase.dll", "_wstat64i32": extern "C" fn(*const u16, *mut c_void) -> i32)(
                p.as_ptr(),
                stat,
            )
        }
        None => {
            host!("ucrtbase.dll", "_stat64i32": extern "C" fn(*const c_char, *mut c_void) -> i32)(
                file_path, stat,
            )
        }
    }
}

pub extern "C" fn remove(file_path: *const c_char) -> i32 {
    match narrow(file_path) {
        Some(p) => host!("ucrtbase.dll", "_wremove": extern "C" fn(*const u16) -> i32)(p.as_ptr()),
        None => host!("ucrtbase.dll", "remove": extern "C" fn(*const c_char) -> i32)(file_path),
    }
}

pub extern "C" fn _wchmod(file_path: *const u16, chosen_mode: i32) -> i32 {
    let wide_result = wide(file_path);
    host!("ucrtbase.dll", "_wchmod": extern "C" fn(*const u16, i32) -> i32)(
        wide_result.ptr(),
        chosen_mode,
    )
}

pub extern "C" fn _wutime64(file_path: *const u16, times: *mut c_void) -> i32 {
    let wide_result = wide(file_path);
    host!("ucrtbase.dll", "_wutime64": extern "C" fn(*const u16, *mut c_void) -> i32)(
        wide_result.ptr(),
        times,
    )
}

// The C++ library: `std::basic_filebuf::open` goes through `_Fiopen`.

const FIOPEN: &str = "?_Fiopen@std@@YAPEAU_iobuf@@PEBDHH@Z";
const FIOPEN_WIDE: &str = "?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z";

/// `_Fiopen(const wchar_t* path, ios_base::openmode, int protection)`.
extern "C" fn fiopen_wide(file_path: *const u16, chosen_mode: i32, protection: i32) -> File {
    let wide_result = wide(file_path);
    host!("msvcp140.dll", "?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z": extern "C" fn(*const u16, i32, i32) -> File)(
        wide_result.ptr(),
        chosen_mode,
        protection,
    )
}

/// `_Fiopen(const char* path, ios_base::openmode, int protection)`.
extern "C" fn fiopen(file_path: *const c_char, chosen_mode: i32, protection: i32) -> File {
    match narrow(file_path) {
        Some(p) => {
            host!("msvcp140.dll", "?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z": extern "C" fn(*const u16, i32, i32) -> File)(
                p.as_ptr(),
                chosen_mode,
                protection,
            )
        }
        None => {
            host!("msvcp140.dll", "?_Fiopen@std@@YAPEAU_iobuf@@PEBDHH@Z": extern "C" fn(*const c_char, i32, i32) -> File)(
                file_path,
                chosen_mode,
                protection,
            )
        }
    }
}

pub(crate) fn module() -> HleModule {
    let mut module = HleModule {
        name: "files",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-file-*",
            "api-ms-win-core-handle-*",
            "api-ms-win-core-processenvironment-*",
            "ucrtbase.dll",
            "api-ms-win-crt-stdio-*",
            "api-ms-win-crt-filesystem-*",
            "api-ms-win-crt-time-*",
            "msvcp140.dll",
        ],
        exports: vec![
            hle_export!(ReadFile),
            hle_export!(fread),
            hle_export!(CreateFileW),
            hle_export!(CreateFileA),
            hle_export!(CreateFile2),
            hle_export!(DeleteFileA),
            hle_export!(DeleteFileW),
            hle_export!(RemoveDirectoryW),
            hle_export!(SetFileAttributesW),
            hle_export!(GetFileAttributesA),
            hle_export!(CreateDirectoryW),
            hle_export!(GetFileAttributesW),
            hle_export!(GetFileAttributesExW),
            hle_export!(GetDiskFreeSpaceExW),
            hle_export!(GetDiskFreeSpaceW),
            hle_export!(FindFirstFileW),
            hle_export!(FindFirstFileExW),
            hle_export!(MoveFileExW),
            hle_export!(SetCurrentDirectoryA),
            hle_export!(_wfopen),
            hle_export!(_wfopen_s),
            hle_export!(_wfsopen),
            hle_export!(fopen),
            hle_export!(fopen_s),
            hle_export!(_open),
            hle_export!(_wopen),
            hle_export!(_wstat64),
            hle_export!(_stat64i32),
            hle_export!(remove),
            hle_export!(_wchmod),
            hle_export!(_wutime64),
            HleExport {
                name: FIOPEN,
                address: fiopen as *const () as usize,
            },
            HleExport {
                name: FIOPEN_WIDE,
                address: fiopen_wide as *const () as usize,
            },
        ],
    };
    if extents::enabled() {
        use extents::{CloseHandle, DuplicateHandle, SetFilePointer, SetFilePointerEx};
        module.exports.extend([
            hle_export!(CloseHandle),
            hle_export!(DuplicateHandle),
            hle_export!(SetFilePointer),
            hle_export!(SetFilePointerEx),
        ]);
    }
    module
}

#[cfg(test)]
mod extent_tests {
    use super::extents::{self, BLOCK, CloseHandle, DuplicateHandle};
    use super::{CreateFileW, ReadFile};
    use std::env;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::process;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::AtomicU32;
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Storage::FileSystem as fs;
    use windows_sys::Win32::System::IO::OVERLAPPED;
    use windows_sys::Win32::System::Threading::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new(raw_bytes: &[u8]) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let add = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let file_path = env::temp_dir().join(format!("extent-{}-{add}.bin", process::id()));
            std::fs::write(&file_path, raw_bytes).unwrap();
            Self(file_path)
        }
        fn wide(&self) -> Vec<u16> {
            self.0.as_os_str().encode_wide().chain([0]).collect()
        }
        fn open(&self, access: u32, share: u32, flag_bits: u32) -> HANDLE {
            let h = CreateFileW(
                self.wide().as_ptr(),
                access,
                share,
                null(),
                fs::OPEN_EXISTING,
                flag_bits,
                null_mut(),
            );
            assert_ne!(h, INVALID_HANDLE_VALUE);
            h
        }
        fn reader(&self) -> HANDLE {
            self.open(GENERIC_READ, 0, fs::FILE_ATTRIBUTE_NORMAL)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn cursor(raw_handle: HANDLE) -> i64 {
        let mut position = -1;
        assert_ne!(
            unsafe { fs::SetFilePointerEx(raw_handle, 0, &mut position, fs::FILE_CURRENT) },
            0
        );
        position
    }

    fn close(raw_handle: HANDLE) {
        assert_ne!(CloseHandle(raw_handle), 0);
    }

    fn positioned(raw_handle: HANDLE, displacement: u64, target: &mut [u8]) -> usize {
        let mut overlapped = OVERLAPPED {
            Internal: 0x103,
            InternalHigh: usize::MAX,
            ..Default::default()
        };
        overlapped.Anonymous.Anonymous.Offset = displacement as u32;
        overlapped.Anonymous.Anonymous.OffsetHigh = (displacement >> 32) as u32;
        let mut maximum = u32::MAX;
        assert_ne!(
            ReadFile(
                raw_handle,
                target.as_mut_ptr(),
                target.len() as u32,
                &mut maximum,
                (&raw mut overlapped).cast()
            ),
            0
        );
        assert_eq!(
            (overlapped.Internal, overlapped.InternalHigh),
            (0, maximum as usize)
        );
        assert_eq!(cursor(raw_handle), (displacement + maximum as u64) as i64);
        maximum as usize
    }

    fn plain(raw_handle: HANDLE, target: &mut [u8]) -> usize {
        let mut maximum = u32::MAX;
        assert_ne!(
            ReadFile(
                raw_handle,
                target.as_mut_ptr(),
                target.len() as u32,
                &mut maximum,
                null_mut()
            ),
            0
        );
        maximum as usize
    }

    #[test]
    fn synchronous_positioned_then_plain_and_native() {
        let scratch = Temp::new(b"0123456789ABCDEF");
        for share in [fs::FILE_SHARE_READ, 0] {
            let open_result = scratch.open(GENERIC_READ, share, 0);
            let cached = extents::stats(open_result).is_some();
            if share == 0 {
                assert_eq!(cached, extents::enabled());
            }
            eprintln!("share={share}, cached={cached}");
            let mut buffer = [0; 3];
            assert_eq!(positioned(open_result, 2, &mut buffer), 3);
            assert_eq!(&buffer, b"234");
            assert_eq!(plain(open_result, &mut buffer), 3);
            assert_eq!(&buffer, b"567");
            assert_eq!(cursor(open_result), 8);
            if cached {
                assert_eq!(extents::stats(open_result), Some((1, 2)));
            }
            let mut n = 0;
            assert_ne!(
                unsafe { fs::ReadFile(open_result, buffer.as_mut_ptr(), 3, &mut n, null_mut()) },
                0
            );
            assert_eq!(&buffer, b"89A");
            assert_eq!(
                extents::SetFilePointer(open_result, -6, null_mut(), fs::FILE_CURRENT),
                5
            );
            let mut p = 0;
            assert_ne!(
                extents::SetFilePointerEx(open_result, 5, &mut p, fs::FILE_CURRENT),
                0
            );
            assert_eq!(p, 10);
            assert_eq!(plain(open_result, &mut buffer), 3);
            assert_eq!(&buffer, b"ABC");
            close(open_result);
        }
    }

    #[test]
    fn unaligned_scratch_body_tail_and_short_reads() {
        let payload: Vec<_> = (0..3 * BLOCK + 19)
            .map(|index| ((index * 31 + index / 251) % 256) as u8)
            .collect();
        let scratch = Temp::new(&payload);
        let reader_result = scratch.reader();
        for (begin, length) in [
            (BLOCK - 33, 4096),
            (BLOCK, 65536),
            (BLOCK + 123, 2 * BLOCK),
            (3 * BLOCK - 47, 4096),
            (3 * BLOCK, 4096),
        ] {
            let mut buffer = vec![0xed; length];
            let expected = (payload.len() - begin).min(length);
            assert_eq!(
                positioned(reader_result, begin as u64, &mut buffer),
                expected
            );
            assert_eq!(&buffer[..expected], &payload[begin..begin + expected]);
            assert!(buffer[expected..].iter().all(|item| *item == 0xed));
        }
        if extents::enabled() {
            assert_eq!(extents::stats(reader_result), Some((4, 5)));
        }
        assert_eq!(plain(reader_result, &mut [1; 10]), 0);
        assert_eq!(cursor(reader_result), payload.len() as i64);
        extents::SetFilePointerEx(reader_result, 0, null_mut(), fs::FILE_BEGIN);
        let mut large = vec![0; 2 * BLOCK + 1];
        assert_eq!(plain(reader_result, &mut large), large.len());
        assert_eq!(&payload[..large.len()], large);
        if extents::enabled() {
            assert_eq!(extents::stats(reader_result), Some((4, 5)));
        }
        close(reader_result);
    }

    #[test]
    fn event_and_eof_match_the_host() {
        let scratch = Temp::new(b"abcdef");
        let reader_result = scratch.reader();
        let control = Temp::new(b"abcdef");
        let reference = control.reader();
        unsafe {
            let event = CreateEventW(null(), 1, 0, null());
            assert!(!event.is_null());
            for begin in [1, 4, 6, 17] {
                for ev in [event, null_mut()] {
                    let run = |file, hle| {
                        ResetEvent(event);
                        let mut overlapped = OVERLAPPED {
                            hEvent: ev,
                            ..Default::default()
                        };
                        overlapped.Anonymous.Anonymous.Offset = begin;
                        let mut maximum = u32::MAX;
                        let mut buffer = [0xab; 4];
                        SetLastError(0);
                        let succeeded = if hle {
                            ReadFile(
                                file,
                                buffer.as_mut_ptr(),
                                4,
                                &mut maximum,
                                (&raw mut overlapped).cast(),
                            )
                        } else {
                            fs::ReadFile(
                                file,
                                buffer.as_mut_ptr(),
                                4,
                                &mut maximum,
                                &mut overlapped,
                            )
                        };
                        let error = if succeeded == 0 { GetLastError() } else { 0 };
                        (
                            succeeded,
                            error,
                            maximum,
                            buffer,
                            overlapped.Internal,
                            overlapped.InternalHigh,
                            overlapped.Anonymous.Anonymous.Offset,
                            cursor(file),
                            WaitForSingleObject(event, 0),
                        )
                    };
                    assert_eq!(run(reader_result, true), run(reference, false));
                }
            }
            close(event);
        }
        close(reference);
        close(reader_result);
    }

    #[test]
    fn only_ordinary_immutable_synchronous_reads() {
        let scratch = Temp::new(b"data");
        for (access, share, flag_bits) in [
            (GENERIC_READ, fs::FILE_SHARE_WRITE, 0),
            (GENERIC_READ, fs::FILE_SHARE_DELETE, 0),
            (GENERIC_READ | GENERIC_WRITE, 0, 0),
            (GENERIC_READ | fs::FILE_APPEND_DATA, 0, 0),
            (GENERIC_READ, 0, fs::FILE_FLAG_OVERLAPPED),
            (GENERIC_READ, 0, fs::FILE_FLAG_BACKUP_SEMANTICS),
        ] {
            let open_result = scratch.open(access, share, flag_bits);
            assert_eq!(extents::stats(open_result), None);
            close(open_result);
        }
        let empty = Temp::new(b"");
        let reader_result = empty.reader();
        assert_eq!(extents::stats(reader_result), None);
        close(reader_result);
    }

    #[test]
    fn duplicate_retires_both_sides_of_shared_cursor() {
        let scratch = Temp::new(b"12345");
        let reader_result = scratch.reader();
        assert_eq!(plain(reader_result, &mut [0; 2]), 2);
        let mut alias = null_mut();
        let p = unsafe { GetCurrentProcess() };
        assert_ne!(
            DuplicateHandle(p, reader_result, p, &mut alias, 0, 0, DUPLICATE_SAME_ACCESS),
            0
        );
        assert_eq!(extents::stats(reader_result), None);
        assert_eq!(extents::stats(alias), None);
        let mut b = [0; 1];
        assert_eq!(plain(alias, &mut b), 1);
        assert_eq!(&b, b"3");
        assert_eq!(cursor(reader_result), 3);
        close(alias);
        close(reader_result);
    }

    #[test]
    fn recycled_handle_cannot_reuse_data() {
        let temporary = Temp::new(b"old!");
        let this_temporary = Temp::new(b"new!");
        let mut buffer = [0; 4];
        let previous = temporary.reader();
        assert_eq!(plain(previous, &mut buffer), 4);
        assert_eq!(&buffer, b"old!");
        close(previous);
        let updated = this_temporary.reader();
        assert_eq!(plain(updated, &mut buffer), 4);
        assert_eq!(&buffer, b"new!");
        close(updated);

        // Bypass both hooks. Windows may delay reuse of the integer,
        // so also exercise sharing-violation recovery when it does.
        let file_path = this_temporary.wide();
        let previous = temporary.reader();
        assert_eq!(plain(previous, &mut buffer), 4);
        assert_ne!(
            unsafe { windows_sys::Win32::Foundation::CloseHandle(previous) },
            0
        );
        let updated = unsafe {
            fs::CreateFileW(
                file_path.as_ptr(),
                GENERIC_READ,
                0,
                null(),
                fs::OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        assert_ne!(updated, INVALID_HANDLE_VALUE);
        eprintln!("raw handle reused={}", previous == updated);
        assert_eq!(plain(updated, &mut buffer), 4);
        assert_eq!(&buffer, b"new!");
        if previous == updated {
            assert_eq!(extents::stats(updated), None);
        }
        close(updated);
        let reopened = temporary.reader();
        close(reopened);
    }

    #[test]
    fn switch_controls_registration_and_lifetime_hooks() {
        let expected = matches!(
            std::env::var("VELO_READONLY_EXTENT_CACHE")
                .unwrap_or_default()
                .trim()
                .to_lowercase()
                .as_str(),
            "1" | "on" | "true" | "yes"
        );
        assert_eq!(extents::enabled(), expected);
        let module = super::module();
        for name in [
            "CloseHandle",
            "DuplicateHandle",
            "SetFilePointer",
            "SetFilePointerEx",
        ] {
            assert_eq!(
                module.exports.iter().any(|export| export.name == name),
                expected
            );
        }
        let scratch = Temp::new(b"abcde");
        let reader_result = scratch.reader();
        assert_eq!(extents::stats(reader_result).is_some(), expected);
        let mut buffer = [0; 2];
        assert_eq!(positioned(reader_result, 1, &mut buffer), 2);
        assert_eq!(&buffer, b"bc");
        assert_eq!(plain(reader_result, &mut buffer), 2);
        assert_eq!(&buffer, b"de");
        assert_eq!(extents::stats(reader_result), expected.then_some((1, 2)));
        close(reader_result);
    }

    #[test]
    fn positioned_without_count_pointer() {
        let scratch = Temp::new(b"012abc");
        let reader_result = scratch.reader();
        let mut overlapped = OVERLAPPED::default();
        overlapped.Anonymous.Anonymous.Offset = 3;
        let mut raw_bytes = [0; 3];
        assert_ne!(
            ReadFile(
                reader_result,
                raw_bytes.as_mut_ptr(),
                3,
                null_mut(),
                (&raw mut overlapped).cast()
            ),
            0
        );
        assert_eq!(&raw_bytes, b"abc");
        assert_eq!((overlapped.Internal, overlapped.InternalHigh), (0, 3));
        assert_eq!(cursor(reader_result), 6);
        close(reader_result);
    }

    #[test]
    fn shared_cursor_advances_once_per_thread() {
        let scratch = Temp::new(&(0..64).collect::<Vec<u8>>());
        let h = scratch.reader() as usize;
        let mut results = std::thread::scope(|s| {
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    s.spawn(move || {
                        let mut raw_bytes = [0; 16];
                        for byte in &mut raw_bytes {
                            assert_eq!(plain(h as HANDLE, std::slice::from_mut(byte)), 1);
                        }
                        raw_bytes
                    })
                })
                .collect();
            threads
                .into_iter()
                .flat_map(|this_thread| this_thread.join().unwrap())
                .collect::<Vec<_>>()
        });
        results.sort_unstable();
        assert_eq!(results, (0..64).collect::<Vec<_>>());
        assert_eq!(cursor(h as HANDLE), 64);
        if extents::enabled() {
            assert_eq!(extents::stats(h as HANDLE), Some((1, 64)));
        }
        close(h as HANDLE);
    }

    #[test]
    fn ansi_and_extended_opens_use_effective_flags() {
        let scratch = Temp::new(b"abcdefgh");
        if let Some(file_path) = scratch.0.to_str().filter(|contents| contents.is_ascii()) {
            let c_string = std::ffi::CString::new(file_path).unwrap();
            let h = super::CreateFileA(
                c_string.as_ptr(),
                GENERIC_READ,
                0,
                null(),
                fs::OPEN_EXISTING,
                fs::FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            );
            assert_ne!(h, INVALID_HANDLE_VALUE);
            assert_eq!(extents::stats(h).is_some(), extents::enabled());
            close(h);
        }
        let h = super::CreateFile2(
            scratch.wide().as_ptr(),
            GENERIC_READ,
            0,
            fs::OPEN_EXISTING,
            null(),
        );
        assert_ne!(h, INVALID_HANDLE_VALUE);
        assert_eq!(extents::stats(h).is_some(), extents::enabled());
        close(h);
        for flag_bits in [fs::FILE_FLAG_RANDOM_ACCESS, fs::FILE_FLAG_OVERLAPPED] {
            let parameters = fs::CREATEFILE2_EXTENDED_PARAMETERS {
                dwSize: size_of::<fs::CREATEFILE2_EXTENDED_PARAMETERS>() as u32,
                dwFileAttributes: fs::FILE_ATTRIBUTE_NORMAL,
                dwFileFlags: flag_bits,
                ..Default::default()
            };
            let h = super::CreateFile2(
                scratch.wide().as_ptr(),
                GENERIC_READ,
                0,
                fs::OPEN_EXISTING,
                (&raw const parameters).cast(),
            );
            assert_ne!(h, INVALID_HANDLE_VALUE);
            assert_eq!(
                extents::stats(h).is_some(),
                extents::enabled() && flag_bits != fs::FILE_FLAG_OVERLAPPED
            );
            close(h);
        }
    }

    #[test]
    fn fallback_preserves_cursor_if_guarded_copy_fails() {
        use windows_sys::Win32::System::Memory::*;
        let scratch = Temp::new(b"12345678");
        let reader_result = scratch.reader();
        assert_ne!(
            extents::SetFilePointerEx(reader_result, 2, null_mut(), fs::FILE_BEGIN),
            0
        );
        let target = unsafe { VirtualAlloc(null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READONLY) };
        assert!(!target.is_null());
        let mut n = 0;
        // Observe the exact cursor at entry to the native fallback.
        let result =
            extents::read_file(reader_result, target.cast(), 3, &mut n, null_mut(), || {
                assert_eq!(cursor(reader_result), 2);
                (0, ERROR_NOACCESS)
            });
        unsafe {
            VirtualFree(target, 0, MEM_RELEASE);
        }
        assert_eq!(result, (0, ERROR_NOACCESS));
        assert_eq!(cursor(reader_result), 2);
        close(reader_result);
    }

    #[test]
    fn shared_byte_range_locks_always_defer_to_native() {
        let scratch = Temp::new(b"12345678");
        let open_result = scratch.open(GENERIC_READ, fs::FILE_SHARE_READ, 0);
        let locker = scratch.open(GENERIC_READ, fs::FILE_SHARE_READ, 0);
        let reference = scratch.open(GENERIC_READ, fs::FILE_SHARE_READ, 0);
        let mut warm = [0; 4];
        assert_eq!(plain(open_result, &mut warm), 4);
        for location in [5, 9] {
            unsafe {
                let mut span = OVERLAPPED::default();
                span.Anonymous.Anonymous.Offset = location;
                assert_ne!(
                    fs::LockFileEx(
                        locker,
                        fs::LOCKFILE_EXCLUSIVE_LOCK | fs::LOCKFILE_FAIL_IMMEDIATELY,
                        0,
                        1,
                        0,
                        &mut span
                    ),
                    0
                );
                let run = |raw_handle, hle| {
                    fs::SetFilePointerEx(raw_handle, 4, null_mut(), fs::FILE_BEGIN);
                    let mut raw_bytes = [0x55; 8];
                    let mut n = 999;
                    let succeeded = if hle {
                        ReadFile(raw_handle, raw_bytes.as_mut_ptr(), 8, &mut n, null_mut())
                    } else {
                        fs::ReadFile(raw_handle, raw_bytes.as_mut_ptr(), 8, &mut n, null_mut())
                    };
                    let error = if succeeded == 0 { GetLastError() } else { 0 };
                    (succeeded, error, n, raw_bytes, cursor(raw_handle))
                };
                assert_eq!(run(open_result, true), run(reference, false));
                assert_eq!(extents::stats(open_result), None);
                assert_ne!(fs::UnlockFileEx(locker, 0, 1, 0, &mut span), 0);
            }
        }
        close(reference);
        close(locker);
        close(open_result);
    }

    #[test]
    fn seek_and_read_keep_the_native_last_error() {
        let scratch = Temp::new(b"abc");
        let reader_result = scratch.reader();
        let run = |hle: bool| unsafe {
            SetLastError(123);
            let position = if hle {
                extents::SetFilePointer(reader_result, 1, null_mut(), fs::FILE_BEGIN)
            } else {
                fs::SetFilePointer(reader_result, 1, null_mut(), fs::FILE_BEGIN)
            };
            let seek_error = GetLastError();
            let mut n = 0;
            let mut b = 0u8;
            SetLastError(123);
            let succeeded = if hle {
                ReadFile(reader_result, &mut b, 1, &mut n, null_mut())
            } else {
                fs::ReadFile(reader_result, &mut b, 1, &mut n, null_mut())
            };
            (position, seek_error, succeeded, GetLastError(), n, b)
        };
        assert_eq!(run(true), run(false));
        close(reader_result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(contents: &str) -> Vec<u16> {
        contents.encode_utf16().collect()
    }

    fn host(file_path: &str) -> String {
        let mut output = translate(&wide(file_path)).expect("translates");
        assert_eq!(output.pop(), Some(0), "NUL-terminated");
        String::from_utf16(&output).expect("UTF-16")
    }

    #[test]
    fn a_tail_never_climbs_above_the_mount_root() {
        let letter = b'X';
        let root = root_wide(Path::new("C:\\mount\\root"));
        let root_text = String::from_utf16(&root).expect("UTF-16");
        drives().push((u16::from(letter), root.clone()));
        assert_eq!(host("X:\\a\\b"), format!("{root_text}\\a\\b"));
        assert_eq!(host("X:\\a\\..\\..\\..\\b"), format!("{root_text}\\b"));
        assert_eq!(host("X:..\\..\\b"), format!("{root_text}\\b"));
        assert_eq!(host("X:\\..\\.."), root_text);
        assert_eq!(host("X:\\a\\..\\"), root_text);
        assert_eq!(host("X:/a/./b"), format!("{root_text}\\a\\b"));
        assert_eq!(host("X:"), root_text, "bare X: is the root");
        let long = format!("X:\\{}", vec!["d"; 200].join("\\"));
        assert!(host(&long).ends_with("\\d"));
        drives().retain(|(l, _)| *l != u16::from(letter));
    }
}
