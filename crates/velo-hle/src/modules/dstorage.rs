//! The console's DirectStorage (`XCRDAPI.dll`): a factory that opens files
//! and creates request queues and status arrays the title polls. Its
//! interfaces have grown since 2020 (new interface ids, new slots); the
//! slots here are the ones the title calls, read from its call
//! sites. Slots nobody has needed yet log their offset.
//!
//! Submitted requests of every queue run on one pool of workers, as the
//! console's hardware runs them: in parallel, started in queue order,
//! queues served by weighted round robin over their priorities (about 10x
//! per level, counted in bytes), with at most the staging buffer's worth of
//! compressed source in flight. Each request reads its source (a file or
//! memory), inflates zlib data and/or unpacks BCPack data, and writes the
//! destination, an address (a request whose destination is physical pages
//! fails, [`execute`]). Completion is what stays
//! in order: a status entry is written once every request enqueued before
//! it on its queue has finished, with the first failure (in queue order)
//! since the previous status entry, or success.
//!
//! A BCPack request from a file is served from the decoded-result store
//! when it holds the same request's bytes, and its decoded bytes are kept
//! there when not ([`store`]); every other request is decoded.
//! Diagnostics builds count the requests and their time ([`stats`]).
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::files;
use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::TryReserveError;
use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::io::ErrorKind;
use std::mem;
use std::mem::MaybeUninit;
use std::ops;
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::PathBuf;
use std::ptr;
use std::slice;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::thread::Builder;
use velo_core::thread_policy;
use velo_deflate::Decompressor;
use velo_gpu::mips;
use velo_gpu::mips::Hold;
use velo_gpu::nvtex_store::FileIdentity;

use velo_formats::bcpack::{self, Tables};
use velo_gpu::mips::Destination;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_IO_PRIORITY_HINT_INFO, FileIoPriorityHintInfo, IoPriorityHintLow,
    SetFileInformationByHandle,
};

mod destinations;
mod inflate_cache;
mod stats;
mod store;

use stats::{Phase, Served, Stamp};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

/// The factory interface the title asks for.
const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_HANDLE_EOF)`: the source ends early.
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, output: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&interface_id) if interface_id == FACTORY => {
            put(output, ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

/// One of our objects with state: the runtime's object header (method
/// table first), a reference count, then `T`.
#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(object: Object, current_state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base: object,
            refs: AtomicU32::new(1),
            state: current_state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(instance: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*instance }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(instance: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*instance }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(instance) });
    }
    left
}

fn iid_text(interface_id: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { interface_id.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

/// `HRESULT_FROM_WIN32` of a host error.
fn from_win32(error: &io::Error) -> HRESULT {
    error.raw_os_error().map_or(E_INVALIDARG, |value| {
        (0x8007_0000 | (value as u32 & 0xffff)) as i32
    })
}

// The factory.

type Factory = *const Object;

/// Opens `path` for reading; the file object owns the handle.
extern "system" fn open_file(
    _: Factory,
    path: *const u16,
    iid: *const Guid,
    output: Out,
) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    // Goes through `files`, so paths on our virtual drives work too; flags are
    // passed through untouched (DirectStorage handles random worker reads).
    let raw_handle = files::open_w_as_given(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        ptr::null(),
        OPEN_EXISTING,
        0,
        ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let path_slice = unsafe {
        let length = (0..).take_while(|&index| *path.add(index) != 0).count();
        slice::from_raw_parts(path, length)
    };
    let name = String::from_utf16_lossy(path_slice);
    if raw_handle as isize == -1 {
        let error = io::Error::last_os_error();
        tracing::warn!(path = name, %error, "dstorage: opening a file failed");
        return from_win32(&error);
    }
    // SAFETY: a handle we just opened and nobody else owns.
    let file = unsafe { std::fs::File::from_raw_handle(raw_handle) };
    let seeks = seek_penalty(&file);
    tracing::debug!(path = name, iid = iid_text(iid), seek_penalty = ?seeks, "dstorage: file opened");
    let identifier = store::FileId::of(&name, &file);
    let nvtex = if velo_gpu::nvtex_store::is_active() {
        let host_path = files::translate(path_slice)
            .map(|item| {
                let finish = item
                    .iter()
                    .position(|&this_item| this_item == 0)
                    .unwrap_or(item.len());
                String::from_utf16_lossy(&item[..finish])
            })
            .unwrap_or_else(|| name.clone());
        FileIdentity::from_open_file(&host_path, &file)
    } else {
        None
    };
    let file = Instance::create(
        Object::new("dstorage file", &FILE_VTABLE),
        File::new(file, seeks, identifier).with_nvtex(nvtex),
    );
    put(output, file)
}

/// `(capacity, name, iid, out)`.
extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    output: Out,
) -> HRESULT {
    tracing::debug!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries },
    );
    put(output, array)
}

/// The queue's description: as in 2020 (source type, capacity, priority,
/// name), plus a field the title sets to 1.
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    output: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name);
    tracing::debug!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        unknown = desc.unknown,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let identifier = lanes.next_id;
    lanes.next_id += 1;
    let lane = Lane::new(desc.priority, desc.capacity);
    lanes.lanes.insert(identifier, lane);
    drop(lanes);
    put(
        output,
        Instance::create(
            Object::new("dstorage queue", &QUEUE_VTABLE),
            Queue { id: identifier },
        ),
    )
}

fn staging_override() -> Option<u64> {
    static BYTES: OnceLock<Option<u64>> = OnceLock::new();
    *BYTES.get_or_init(|| {
        env::var("VELO_DSTORAGE_STAGING_MB")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map(|megabytes| megabytes.clamp(16, 512) << 20)
    })
}

fn staging_floor(ram_gib: Option<u64>) -> u64 {
    match ram_gib {
        Some(20..) => 96 << 20,
        Some(14..) => 64 << 20,
        _ => STAGING,
    }
}

fn effective_staging(requested: u64, explicit: Option<u64>, ram_gib: Option<u64>) -> u64 {
    explicit.unwrap_or_else(|| requested.max(staging_floor(ram_gib)))
}

/// The title asks for 32 MiB and stops if this fails.
extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    let effective = effective_staging(u64::from(size), staging_override(), total_ram_gib());
    tracing::debug!(requested = size, effective, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = effective;
    }
    S_OK
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated name from the title.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),            // 0x18 (2020: queue creation)
    open_file as *const (),               // 0x20
    create_status_array as *const (),     // 0x28
    missing::<6> as *const (),            // 0x30 (2020: CPU affinity)
    missing::<7> as *const (),            // 0x38 (2020: debug flags)
    set_staging_buffer_size as *const (), // 0x40
    missing::<9> as *const (),
    create_queue as *const (), // 0x50
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

// Files.

fn on_wine() -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    static WINE: OnceLock<bool> = OnceLock::new();
    *WINE.get_or_init(|| {
        // SAFETY: plain lookups in ntdll, always loaded.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    })
}

fn low_io_priority(value: Option<&str>, wine: bool) -> bool {
    !wine
        && value.is_none_or(|this_value| {
            let trim_result = this_value.trim();
            trim_result != "0" && !trim_result.eq_ignore_ascii_case("off")
        })
}

fn low_io_priority_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        low_io_priority(
            env::var("VELO_DSTORAGE_LOW_IO_PRIO").ok().as_deref(),
            on_wine(),
        )
    })
}

// Provide an eight-byte-aligned address while passing only the four-byte payload.
#[repr(C, align(8))]
struct AlignedHint(FILE_IO_PRIORITY_HINT_INFO);

static LOW_IO_PRIO_ACCEPTED: AtomicU64 = AtomicU64::new(0);
static LOW_IO_PRIO_REJECTED: AtomicU64 = AtomicU64::new(0);

/// Totals for native pooled handles, sampled once when the title exits.
pub fn log_low_io_priority_summary() {
    let low_io_prio_accepted = LOW_IO_PRIO_ACCEPTED.load(Ordering::Relaxed);
    let low_io_prio_rejected = LOW_IO_PRIO_REJECTED.load(Ordering::Relaxed);
    tracing::info!(
        low_io_prio_accepted,
        low_io_prio_rejected,
        enabled = low_io_priority_enabled(),
        "dstorage: VELO_DSTORAGE_LOW_IO_PRIO session totals"
    );
}

/// Lower bulk reads relative to the title's synchronous reads. The original
/// handle keeps its default priority for serial reads and archive recovery.
fn hint_bulk_reader(reader: &std::fs::File) -> io::Result<()> {
    if !low_io_priority_enabled() {
        return Ok(());
    }
    let result = set_low_io_priority(reader);
    let accepted = result.is_ok();
    let total = if accepted {
        &LOW_IO_PRIO_ACCEPTED
    } else {
        &LOW_IO_PRIO_REJECTED
    };
    total.fetch_add(1, Ordering::Relaxed);
    static FIRST: Once = Once::new();
    FIRST.call_once(|| {
        tracing::info!(
            accepted,
            error = ?result.as_ref().err(),
            "dstorage: VELO_DSTORAGE_LOW_IO_PRIO first pooled handle"
        );
    });
    result
}

fn set_low_io_priority(reader: &std::fs::File) -> io::Result<()> {
    let hint = AlignedHint(FILE_IO_PRIORITY_HINT_INFO {
        PriorityHint: IoPriorityHintLow,
    });
    // SAFETY: the reader and aligned input live through this synchronous call.
    let succeeded = unsafe {
        SetFileInformationByHandle(
            reader.as_raw_handle(),
            FileIoPriorityHintInfo,
            (&raw const hint.0).cast(),
            size_of::<FILE_IO_PRIORITY_HINT_INFO>() as u32,
        )
    };
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct File {
    generation: u64,
    file: std::fs::File,
    /// Handles the workers read through, reopened from `file` and given
    /// back after each read. A synchronous handle runs one read at a time,
    /// so workers sharing `file` would wait for each other's reads.
    readers: Mutex<Vec<std::fs::File>>,
    /// No more handles are opened: `file` is on a drive that seeks (or one
    /// the host can't tell), or the host refused to reopen it. Reads that
    /// find `readers` empty go through `file`, one at a time as before.
    no_readers: AtomicBool,
    /// What the decoded-result store knows it by (`None`: its size and
    /// time could not be read; nothing of it is stored).
    id: Option<store::FileId>,
    /// Host path + BLAKE3 identity cached only when `VELO_NVTEX_STORE` or
    /// `VELO_NVTEX_RECORD` is active (strictly `None` when default-OFF).
    nvtex: Option<FileIdentity>,
    length: OnceLock<u64>,
}

impl File {
    /// `seeks`: whether the drive under `file` pays for seeks (`None`: the
    /// host can't tell). Reads go side by side only where it's known not to.
    fn new(file: std::fs::File, seeks: Option<bool>, file_id: Option<store::FileId>) -> Self {
        static NEXT_OPEN: AtomicU64 = AtomicU64::new(1);
        File {
            generation: NEXT_OPEN.fetch_add(1, Ordering::Relaxed),
            file,
            readers: Mutex::new(Vec::new()),
            no_readers: AtomicBool::new(seeks != Some(false)),
            id: file_id,
            nvtex: None,
            length: OnceLock::new(),
        }
    }

    fn with_nvtex(mut self, nvtex: Option<FileIdentity>) -> Self {
        self.nvtex = nvtex;
        self
    }

    fn length(&self) -> io::Result<u64> {
        if let Some(identifier) = &self.id {
            return Ok(identifier.size());
        }
        if let Some(length) = self.length.get() {
            return Ok(*length);
        }
        let length = self.file.metadata()?.len();
        Ok(*self.length.get_or_init(|| length))
    }

    /// A handle of its own for one read: a returned one, else `file`
    /// reopened (`None` if the host refuses; read through `file` then).
    fn reader(&self) -> Option<std::fs::File> {
        self.reader_with_hint(hint_bulk_reader)
    }

    fn reader_with_hint(
        &self,
        hint: impl FnOnce(&std::fs::File) -> io::Result<()>,
    ) -> Option<std::fs::File> {
        if let Some(reader) = self
            .readers
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner())
            .pop()
        {
            return Some(reader);
        }
        if self.no_readers.load(Ordering::Relaxed) {
            return None;
        }
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, ReOpenFile};
        const GENERIC_READ: u32 = 0x8000_0000;
        // SAFETY: `file` is an open handle; the new one is ours alone.
        let raw_handle =
            unsafe { ReOpenFile(self.file.as_raw_handle(), GENERIC_READ, FILE_SHARE_READ, 0) };
        if raw_handle.is_null() || raw_handle == INVALID_HANDLE_VALUE {
            if !self.no_readers.swap(true, Ordering::Relaxed) {
                tracing::debug!(error = %std::io::Error::last_os_error(), "dstorage: reopening a file failed");
            }
            return None;
        }
        // SAFETY: a handle we just opened and nobody else owns.
        let reader = unsafe { std::fs::File::from_raw_handle(raw_handle) };
        if let Err(error) = hint(&reader) {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!(%error, "dstorage: low I/O priority rejected, using default priority");
            }
        }
        Some(reader)
    }
}

impl Drop for File {
    fn drop(&mut self) {
        inflate_cache::purge_generation(self.generation);
    }
}

/// Whether the drive under `file` pays for seeks (a spinning disk), where
/// reads side by side could cost more seeks than they save. `None` if the
/// host can't tell.
fn seek_penalty(file: &std::fs::File) -> Option<bool> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, OPEN_EXISTING,
        VOLUME_NAME_GUID,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
    };
    // `\\?\Volume{...}\the\path`: the volume is the part before the 4th `\`.
    let mut file_path = vec![0u16; 512];
    loop {
        // SAFETY: `path` holds `path.len()` characters.
        let n = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                file_path.as_mut_ptr(),
                file_path.len() as u32,
                VOLUME_NAME_GUID,
            )
        } as usize;
        match n {
            0 => return None,
            n if n >= file_path.len() => file_path.resize(n + 1, 0),
            n => break file_path.truncate(n),
        }
    }
    let finish = file_path
        .iter()
        .enumerate()
        .filter(|&(_, &item)| item == u16::from(b'\\'))
        .nth(3)?
        .0;
    file_path.truncate(finish);
    file_path.push(0);
    // SAFETY: a NUL-terminated path; no access is asked, only queries.
    let raw_handle = unsafe {
        CreateFileW(
            file_path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    if raw_handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: a handle we just opened and nobody else owns; closed on drop.
    let volume = unsafe { std::fs::File::from_raw_handle(raw_handle) };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut size = 0u32;
    // SAFETY: both buffers are the sizes passed; the call is synchronous.
    let succeeded = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            size_of_val(&query) as u32,
            (&raw mut answer).cast(),
            size_of_val(&answer) as u32,
            &mut size,
            ptr::null_mut(),
        )
    };
    (succeeded != 0 && size as usize >= size_of_val(&answer)).then_some(answer.IncursSeekPenalty)
}

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

// Status arrays.

struct StatusArray {
    entries: Box<[AtomicI32]>,
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(array: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    let entries = &unsafe { &*array }.state.entries;
    entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |record| record.load(Ordering::Acquire))
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never
/// reads the result itself.
extern "system" fn is_complete(array: Array, index: u32) -> bool {
    status_result(array, index) != E_PENDING
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
]);

// Queues.

/// A queue object: its lane in the scheduler.
struct Queue {
    id: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

/// Every queue's requests, run by a pool of workers.
struct Scheduler {
    lanes: Mutex<Lanes>,
    active_destinations: Arc<AtomicUsize>,
    /// Requests to start, or staging space freed.
    work: Condvar,
    /// A request finished (for full queues and `close`).
    finished: Condvar,
}

/// Priority weights per class (low, normal, high and real-time), as the
/// console's: about 10x per level, counted against request sizes.
const PRIORITY_CLASSES: usize = 4;
const COST: [u64; PRIORITY_CLASSES] = [1000, 100, 10, 1];
/// The console's default staging buffer.
const STAGING: u64 = 32 << 20;
/// Maximum smaller requests that may bypass a blocked minimum-virtual-time
/// winner before `Lanes::start` pauses bypasses so in-flight staging drains.
const MAX_HOL_BYPASS: usize = 4;

#[derive(Clone, Copy)]
struct BlockedWinner {
    lane: u64,
    seq: u64,
    bypasses: usize,
}

struct Lanes {
    lanes: store::FastMap<u64, Lane>,
    destinations: destinations::Destinations,
    next_id: u64,
    /// Submission order over all queues.
    next_seq: u64,
    /// Bytes of staging held by running requests, and the limit.
    staged: u64,
    staging: u64,
    /// A start waited for staging space since the last finish.
    starved: bool,
    /// Blocked minimum-virtual-time winner and its bypass count for HoL fairness.
    blocked: Option<BlockedWinner>,
    /// Weighted round robin: each class's virtual time (bytes × cost), and
    /// the time of the last start; within a class, the lane clock of the
    /// last start.
    clock: [u64; PRIORITY_CLASSES],
    now: u64,
    lane_now: [u64; PRIORITY_CLASSES],
}

/// A queue's requests in the scheduler.
struct Lane {
    class: usize,
    capacity: usize,
    /// Bytes started, for round robin among the lanes of a class.
    clock: u64,
    /// Enqueued, not yet submitted.
    unsubmitted: Vec<Command>,
    /// Submitted, by sequence number: reads not started (with when they
    /// were submitted, and their destination: [`Command::Read`]), status
    /// entries not written, reads running, and failures not yet reported.
    reads: VecDeque<(u64, QueuedRequest, Stamp, Option<Destination>)>,
    statuses: VecDeque<(u64, Status)>,
    /// Reads running, each with its destination range if it names an
    /// address ([`Request::address_destination`]).
    running: BTreeMap<u64, Option<(usize, usize)>>,
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
}

// SAFETY: requests point into title memory and our own objects, which stay
// valid until the title has seen them complete; status arrays count their
// references atomically.
unsafe impl Send for Lane {}

/// A read a worker runs.
struct Job {
    lane: u64,
    #[cfg(windows)]
    class: usize,
    seq: u64,
    request: QueuedRequest,
    /// Its destination ([`Command::Read`]), taken when it has run.
    into: Option<Destination>,
    staging: u64,
    queued: Stamp,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

#[cfg(windows)]
fn total_ram_mib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut memory = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwLength` is initialized to the struct size and Windows fills the buffer.
    (unsafe { GlobalMemoryStatusEx(&mut memory) } != 0).then_some(memory.ullTotalPhys >> 20)
}

#[cfg(not(windows))]
fn total_ram_mib() -> Option<u64> {
    None
}

fn total_ram_gib() -> Option<u64> {
    total_ram_mib().map(|mib| mib >> 10)
}

#[inline(never)]
fn dstorage_workers_for(
    ram_mib: Option<u64>,
    parallelism: usize,
    workers: Option<&str>,
    legacy_workers: Option<&str>,
) -> usize {
    let limit = if parallelism >= 16 && ram_mib.is_some_and(|mib| mib >= 24 * 1024) {
        6
    } else {
        4
    };
    workers
        .or(legacy_workers)
        .and_then(|value| value.trim().parse::<usize>().ok())
        .map_or_else(|| parallelism.clamp(1, limit), |value| value.clamp(1, 64))
}

/// The scheduler, with its workers started on first use; `None` if not
/// even one worker could start.
fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: Once = Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            let destinations = destinations::Destinations::default();
            Some(Scheduler {
                active_destinations: destinations.active.clone(),
                lanes: Mutex::new(Lanes {
                    lanes: store::FastMap::default(),
                    destinations,
                    next_id: 0,
                    next_seq: 0,
                    staged: 0,
                    staging: effective_staging(STAGING, staging_override(), total_ram_gib()),
                    starved: false,
                    blocked: None,
                    clock: [0; PRIORITY_CLASSES],
                    now: 0,
                    lane_now: [0; PRIORITY_CLASSES],
                }),
                work: Condvar::new(),
                finished: Condvar::new(),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        let parallelism = thread::available_parallelism().map_or(4, |value| value.get());
        let workers = env::var("VELO_DSTORAGE_WORKERS").ok();
        let workers = dstorage_workers_for(total_ram_mib(), parallelism, workers.as_deref(), None);
        let started = (0..workers)
            .filter(|index| {
                Builder::new()
                    .name(format!("dstorage {index}"))
                    .spawn(|| work(scheduler))
                    .is_ok()
            })
            .count();
        tracing::debug!(workers = started, "dstorage: workers");
        #[cfg(feature = "diagnostics")]
        velo_gpu::on_report(stats::report);
    });
    Some(scheduler)
}

fn enabled(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .is_none_or(|this_value| this_value != "0" && !this_value.eq_ignore_ascii_case("off"))
}

fn default_on(flag: &OnceLock<bool>, name: &str) -> bool {
    *flag.get_or_init(|| enabled(env::var(name).ok().as_deref()))
}

impl Scheduler {
    fn destination_in_flight(&self, location: usize, length: usize, fast: bool) -> bool {
        // Enqueue publishes under the lock before the address can be used.
        // A zero after the last removal also acquires the completed writes.
        if fast && self.active_destinations.load(Ordering::Acquire) == 0 {
            return false;
        }
        self.lock().destinations.meets(location, length)
    }

    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// Keeps BCPack requests' decoded bytes in `dir` (a folder of the cache)
/// across runs ([`store`]).
pub fn use_cache(folder: PathBuf) {
    store::open(folder);
}

/// Requests waiting for a worker and running, over every queue.
#[cfg(feature = "diagnostics")]
fn depth_now() -> (usize, usize) {
    let Some(scheduler) = scheduler() else {
        return (0, 0);
    };
    let lanes = scheduler.lock();
    lanes
        .lanes
        .values()
        .fold((0, 0), |(w, r), l| (w + l.reads.len(), r + l.running.len()))
}

#[cfg(windows)]
#[inline(never)]
fn set_worker_priority(foreground: bool) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    let priority = if foreground {
        THREAD_PRIORITY_NORMAL
    } else {
        THREAD_PRIORITY_BELOW_NORMAL
    };
    unsafe { SetThreadPriority(GetCurrentThread(), priority) };
}

/// A worker: runs the next read of the most deserving queue.
#[inline(never)]
fn work(scheduler: &'static Scheduler) {
    let _ = thread_policy::apply_ring_e_thread("DirectStorage decompression");
    Scratch::keep_as_worker();
    #[cfg(windows)]
    set_worker_priority(false);
    #[cfg(windows)]
    static MIP_NORMAL_PRIO: OnceLock<bool> = OnceLock::new();
    #[cfg(windows)]
    let mip_normal_prio = default_on(&MIP_NORMAL_PRIO, "VELO_DSTORAGE_MIP_NORMAL_PRIO");
    let mut lanes = scheduler.lock();
    loop {
        let Some(mut job) = lanes.start() else {
            lanes = scheduler
                .work
                .wait(lanes)
                .unwrap_or_else(|error| error.into_inner());
            continue;
        };
        drop(lanes);
        stats::started(job.queued);
        #[cfg(windows)]
        let foreground =
            mip_normal_prio && (job.class >= 2 || matches!(job.into, Some(Destination::Buffer(_))));
        #[cfg(windows)]
        if foreground {
            set_worker_priority(true);
        }
        let nvtex_served = if velo_gpu::nvtex_store::is_active()
            && let Some(Destination::Buffer(ref hold)) = job.into
        {
            try_nvtex_intercept(&job.request, hold)
        } else {
            false
        };
        let result = if nvtex_served {
            Ok(Served::Stored)
        } else {
            execute(&job.request, job.into.as_ref())
        };
        // Release source staging budget before synchronous mip landing so another
        // queued read can enter staging without waiting on GPU upload scheduling.
        if matches!(job.into, Some(Destination::Buffer(_))) && job.staging > 0 {
            let mut lanes = scheduler.lock();
            lanes.release_staging(&mut job);
            if mem::take(&mut lanes.starved) {
                scheduler.work.notify_all();
            }
        }
        // A read into a mip handle's transient buffer: its bytes are in
        // (or failed), and the buffer it completes is detiled and its copy
        // queued here, before the status entry after it is written
        // (`Lanes::finish`): a view the title writes after the status never
        // names a level whose copy is not queued. Its hold on the buffer's
        // memory goes with it.
        if let Some(into) = job.into.take()
            && !nvtex_served
        {
            mips::landed(into, result.is_ok());
        }
        #[cfg(windows)]
        if foreground {
            set_worker_priority(false);
        }
        stats::finished(&job.request, *result.as_ref().unwrap_or(&Served::Failed));
        // Release the file handle before taking the scheduler lock and before
        // `Lanes::finish` publishes status completion (velo #5461).
        job.request.release_file();
        lanes = scheduler.lock();
        lanes.finish(&job, result.map(drop));
        if mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
        scheduler.finished.notify_all();
    }
}

impl Lanes {
    /// Starts the next read of the class with the least virtual time, from
    /// its lane that has started the fewest bytes, if the staging buffer
    /// has room for it (or nothing else holds any). If the winning lane's
    /// front request exceeds remaining staging, allows up to `MAX_HOL_BYPASS`
    /// smaller front requests from other lanes to bypass, then pauses bypasses
    /// until in-flight staging drains enough for the blocked winner (or
    /// `staged == 0` for oversized requests).
    #[inline(never)]
    fn start(&mut self) -> Option<Job> {
        if let Some(blocked) = self.blocked {
            let still_front = self
                .lanes
                .get(&blocked.lane)
                .and_then(|this_lane| this_lane.reads.front())
                .is_some_and(|(sequence, ..)| *sequence == blocked.seq);
            if !still_front {
                self.blocked = None;
            }
        }

        let clock = self.clock;
        let staged = self.staged;
        let staging = self.staging;
        let lookup_key = |this_lane: &Lane, sequence: u64| {
            (
                clock[this_lane.class],
                this_lane.class,
                this_lane.clock,
                sequence,
            )
        };
        let fits = |raw_bytes: u64| staged == 0 || staged.saturating_add(raw_bytes) <= staging;

        let (_, winner_id, winner_sequence, winner_staging) = self
            .lanes
            .iter()
            .filter_map(|(&identifier, l)| {
                let (sequence, req, _, _) = l.reads.front()?;
                Some((
                    lookup_key(l, *sequence),
                    identifier,
                    *sequence,
                    staging_bytes(req),
                ))
            })
            .min_by_key(|&(item, _, _, _)| item)?;

        let identifier = if fits(winner_staging) {
            if self
                .blocked
                .is_some_and(|this_blocked| this_blocked.seq == winner_sequence)
            {
                self.blocked = None;
            }
            winner_id
        } else {
            // Preserve accumulated bypasses if another blocked leader takes
            // over while `staged > 0` so alternating leaders cannot starve.
            let bypasses = self.blocked.map_or(0, |this_blocked| this_blocked.bypasses);
            if self
                .blocked
                .is_none_or(|this_blocked| this_blocked.seq != winner_sequence)
            {
                self.blocked = Some(BlockedWinner {
                    lane: winner_id,
                    seq: winner_sequence,
                    bypasses,
                });
            }
            if bypasses >= MAX_HOL_BYPASS {
                self.starved = true;
                stats::refused();
                return None;
            }
            let Some(bypass_id) = self
                .lanes
                .iter()
                .filter_map(|(&identifier, l)| {
                    let (sequence, req, _, _) = l.reads.front()?;
                    fits(staging_bytes(req)).then_some((lookup_key(l, *sequence), identifier))
                })
                .min_by_key(|&(item, _)| item)
                .map(|(_, identifier)| identifier)
            else {
                self.starved = true;
                stats::refused();
                return None;
            };
            if let Some(blocked) = &mut self.blocked {
                blocked.bypasses += 1;
            }
            bypass_id
        };
        let lane = self.lanes.get_mut(&identifier)?;
        let class = lane.class;
        let (sequence, request, queued, into) = lane.reads.pop_front()?;
        let staging = staging_bytes(&request);
        lane.running.insert(sequence, request.address_destination());
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        Some(Job {
            lane: identifier,
            #[cfg(windows)]
            class,
            seq: sequence,
            request,
            into,
            staging,
            queued,
        })
    }

    fn release_staging(&mut self, task: &mut Job) {
        self.staged -= mem::take(&mut task.staging);
    }

    #[inline(never)]
    fn finish(&mut self, task: &Job, result: Result<(), HRESULT>) {
        self.staged -= task.staging;
        if let Some(lane) = self.lanes.get_mut(&task.lane) {
            if let Some(destination) = lane.running.remove(&task.seq) {
                self.destinations.remove(destination);
            }
            if let Err(error) = result {
                lane.failures.insert(task.seq, error);
            }
            lane.flush();
        }
    }

    /// Moves a queue's enqueued commands to the workers (on the title's
    /// Submit, or because the queue fills).
    fn submit(&mut self, identifier: u64) {
        let Some(class) = self.lanes.get(&identifier).map(|this_lane| this_lane.class) else {
            return;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|this_lane| this_lane.class == class && !this_lane.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&identifier) else {
            return;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        let current_time = Stamp::now();
        for command in mem::take(&mut lane.unsubmitted) {
            let sequence = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(request, into) => {
                    lane.reads
                        .push_back((sequence, request, current_time, into))
                }
                Command::Status(mut status) => {
                    status.submitted = current_time;
                    lane.statuses.push_back((sequence, status));
                }
            }
        }
        lane.flush();
        stats::depth(
            self.lanes
                .values()
                .map(|this_lane| this_lane.reads.len())
                .sum(),
        );
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 2).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            running: BTreeMap::new(),
            failures: BTreeMap::new(),
            closed: false,
        }
    }

    /// Requests and status entries held, submitted or not.
    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    /// Writes the status entries whose earlier reads have all finished.
    fn flush(&mut self) {
        while let Some(&(sequence, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|item| item.0);
            if waiting
                .into_iter()
                .chain(self.running.first_key_value().map(|item| *item.0))
                .any(|item| item < sequence)
            {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else {
                return;
            };
            let later = self.failures.split_off(&sequence);
            let first = mem::replace(&mut self.failures, later).into_values().next();
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
            stats::status_written(status.submitted);
        }
    }
}

/// Staging bytes a request holds while it runs: what it buffers between
/// the file and the destination. Plain file reads have a bounce buffer too;
/// zlib before BCPack also holds the inflated source alongside the input.
fn staging_bytes(request: &Request) -> u64 {
    let file = request.options & MEMORY_SOURCE == 0;
    let two_stages = request.options & ZLIB != 0 && request.options & BCPACK != 0;
    u64::from(file) * u64::from(request.source_size)
        + u64::from(two_stages) * u64::from(request.intermediate_size)
}

/// Notifies `velo_gpu::mips` that an unrun read's transient mip buffer failed
/// so its buffer and open mip-change counter are released. Must be called
/// without holding the scheduler lock.
fn drop_unrun(command: Command) {
    if let Command::Read(_, Some(into)) = command {
        mips::landed(into, false);
    }
}

/// Ends a queue: what was not started is dropped, and this waits for the
/// reads already running (they write title memory).
fn close_lane(identifier: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut discarded = Vec::new();
    let mut dropped_requests = Vec::new();
    let mut lanes = scheduler.lock();
    let Lanes {
        lanes: queues,
        destinations,
        ..
    } = &mut *lanes;
    let Some(lane) = queues.get_mut(&identifier) else {
        return;
    };
    lane.closed = true;
    for command in lane.unsubmitted.drain(..) {
        if let Command::Read(r, into) = command {
            destinations.remove(r.address_destination());
            dropped_requests.push(r);
            if let Some(into) = into {
                discarded.push(into);
            }
        }
    }
    for (_, r, _, into) in lane.reads.drain(..) {
        destinations.remove(r.address_destination());
        dropped_requests.push(r);
        if let Some(into) = into {
            discarded.push(into);
        }
    }
    lane.statuses.clear(); // releases their arrays
    while lanes
        .lanes
        .get(&identifier)
        .is_some_and(|this_lane| !this_lane.running.is_empty())
    {
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|error| error.into_inner());
    }
    lanes.lanes.remove(&identifier);
    scheduler.finished.notify_all();
    drop(lanes);
    drop(dropped_requests);
    for into in discarded {
        mips::landed(into, false);
    }
}

/// A read request as the title builds it in guest memory (`DSTORAGE_REQUEST_X`, 0x48 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct RawRequest {
    options: u64,
    destination: *mut c_void,
    _page_offset: u64,
    destination_size: u32,
    source: *const c_void,
    offset: u64,
    source_size: u32,
    intermediate_size: u32,
    tag: u64,
    name: *const c_char,
}

const _: () = {
    assert!(mem::size_of::<RawRequest>() == 0x48);
    assert!(std::mem::offset_of!(RawRequest, options) == 0x00);
    assert!(std::mem::offset_of!(RawRequest, destination) == 0x08);
    assert!(std::mem::offset_of!(RawRequest, _page_offset) == 0x10);
    assert!(std::mem::offset_of!(RawRequest, destination_size) == 0x18);
    assert!(std::mem::offset_of!(RawRequest, source) == 0x20);
    assert!(std::mem::offset_of!(RawRequest, offset) == 0x28);
    assert!(std::mem::offset_of!(RawRequest, source_size) == 0x30);
    assert!(std::mem::offset_of!(RawRequest, intermediate_size) == 0x34);
    assert!(std::mem::offset_of!(RawRequest, tag) == 0x38);
    assert!(std::mem::offset_of!(RawRequest, name) == 0x40);
};

/// Internal packed representation of a DirectStorage read request (64 bytes, 1 cache line).
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers (such a request fails, [`execute`]).
    destination: *mut c_void,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
    destination_size: u32,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// With `PAGE_DESTINATION`, where in the first page the destination starts.
    _page_offset: u16,
}

const _: () = assert!(mem::size_of::<Request>() == 64);

impl From<RawRequest> for Request {
    #[inline]
    fn from(raw_request: RawRequest) -> Self {
        Self {
            options: raw_request.options,
            destination: raw_request.destination,
            _page_offset: raw_request._page_offset as u16,
            source: raw_request.source,
            offset: raw_request.offset,
            tag: raw_request.tag,
            name: raw_request.name,
            destination_size: raw_request.destination_size,
            source_size: raw_request.source_size,
            intermediate_size: raw_request.intermediate_size,
        }
    }
}

impl Request {
    /// The range of title memory the read writes, if it names it by address
    /// (not with `PAGE_DESTINATION`).
    fn address_destination(&self) -> Option<(usize, usize)> {
        (self.options & PAGE_DESTINATION == 0)
            .then_some((self.destination as usize, self.destination_size as usize))
    }

    /// Our file object for a file-backed request (`None` for memory sources,
    /// unsupported options that never dereference `source`, or null; velo #5461).
    fn file_source(&self) -> Option<*mut Instance<File>> {
        (self.options & !(ZLIB | BCPACK) == 0 && !self.source.is_null())
            .then(|| self.source.cast_mut().cast())
    }
}

/// A queued read request, holding a reference on its file source (if any) so
/// releasing an `IDStorageFile` after enqueueing cannot free it while the
/// request is still queued or running (velo #5461).
struct QueuedRequest {
    request: Request,
}

impl QueuedRequest {
    fn new(request: Request) -> Self {
        if let Some(file) = request.file_source() {
            add_ref_instance(file);
        }
        Self { request }
    }

    /// Releases the held file reference early (outside the scheduler lock and
    /// before status completion is published).
    fn release_file(&mut self) {
        if let Some(file) = self.request.file_source() {
            self.request.source = ptr::null();
            release(file);
        }
    }
}

impl Drop for QueuedRequest {
    fn drop(&mut self) {
        self.release_file();
    }
}

impl ops::Deref for QueuedRequest {
    type Target = Request;

    fn deref(&self) -> &Request {
        &self.request
    }
}

/// Whether a read the layer serves, enqueued and not finished or dropped,
/// writes title memory in `[at, at + len)` by address: the streaming
/// allocator's question before it hands a released block out again
/// (`velo_gpu::pager` `install`).
pub fn destination_in_flight(location: usize, length: usize) -> bool {
    let Some(scheduler) = scheduler() else {
        return false;
    };
    static FAST: OnceLock<bool> = OnceLock::new();
    scheduler.destination_in_flight(
        location,
        length,
        default_on(&FAST, "VELO_DSTORAGE_FAST_EMPTY_PROBE"),
    )
}

// Request options.
/// Inflate zlib (RFC 1950) data.
const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
/// The destination is physical pages: the title's streaming pager's pool
/// named its pages so, and it does not run (`velo_gpu::pager`), so every
/// read names its destination by address. A request with it fails, said
/// once ([`execute`]).
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// The title's packages need neither, so requests with them fail.

enum Command {
    /// A read, with where its address destination lies, asked at its
    /// enqueue (`velo_gpu::mips::destination`; none for page
    /// destinations): from then on the request names that memory, and one
    /// in a mip handle's transient buffer holds the buffer's memory until
    /// the request has run (`velo_gpu::mips::landed`) or is dropped
    /// unrun (a queue closed).
    Read(QueuedRequest, Option<Destination>),
    Status(Status),
}

/// A status entry to write, holding a reference on its array.
struct Status {
    array: Array,
    index: u32,
    /// When the title submitted it.
    submitted: Stamp,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }
}

extern "system" fn enqueue_request(queue_ref: QueueRef, request: *const RawRequest) {
    // SAFETY: the title passes its 0x48-byte `DSTORAGE_REQUEST_X` (null tolerated).
    let Some(&raw_value) = (unsafe { request.as_ref() }) else {
        return;
    };
    let request = Request::from(raw_value);
    let into = request
        .address_destination()
        .map(|(location, length)| mips::destination(location, length));
    queue(queue_ref, Command::Read(QueuedRequest::new(request), into));
}

extern "system" fn enqueue_status(queue_ref: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(entries) = (unsafe { array.as_ref() }).map(|this_array| &this_array.state.entries)
    else {
        return;
    };
    let Some(record) = entries.get(index as usize) else {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    };
    record.store(E_PENDING, Ordering::Release);
    add_ref_instance(array);
    queue(
        queue_ref,
        Command::Status(Status {
            array,
            index,
            submitted: Stamp::now(),
        }),
    );
}

/// Adds a command to the queue; blocks while the queue is full. A queue's
/// requests start at the title's Submit and not before.
///
/// The title fills a batch of up to 4,095 requests into a queue of 4,159
/// (`g_xmem_stream_batch_request_limit` 4095, set by sub_1428CB7D0; the
/// queue line in the log says its capacity) and only at its own Submit
/// (`xmem_pager_submit_vfn` 0x1400E88F0) makes their destinations: first
/// `xmem_pager_flush` 0x140F2C470 maps the batch's pages in its CPU window
/// (`XMemMapPhysicalPagesScatter`) and its GPU window (the page-mapping
/// copies) and writes each mapped page's physical frame into
/// `g_xmem_pager_page_frames` (`xmem_pager_set_page_frame` 0x1455AA6A0,
/// called only there), the array a page-destination request names; then
/// it enqueues the status entry and submits. A request started before
/// that reads the page array of the last mapping of those pages (no code
/// clears an entry when a page is unmapped: `xmem_pager_take_page_frame`
/// 0x14221BA60 leaves it) or zeros (`filled`), and an address destination
/// in the CPU window is written before its pages are mapped there: the
/// bytes go to the pages of the range's previous owner, and the pages the
/// title's resource gets keep what they held. The title sees the request
/// complete all the same and places the resource.
///
/// A queue submits on its own only when it is full and the title could
/// otherwise wait for room forever (never with the title's batches, which
/// fit).
fn queue(queue_ref: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let identifier = unsafe { &*queue_ref }.state.id;
    let Some(scheduler) = scheduler() else {
        drop_unrun(command);
        return;
    };
    let mut lanes = scheduler.lock();
    loop {
        let Some(lane) = lanes
            .lanes
            .get(&identifier)
            .filter(|this_lane| !this_lane.closed)
        else {
            drop(lanes);
            drop_unrun(command);
            return; // closed: dropped (a status releases its array; mip reads land failed)
        };
        // One slot stays free, as the console's count of empty slots says.
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        // Full with commands the title has not submitted: nothing would
        // ever make room. They go now.
        if !lane.unsubmitted.is_empty() {
            lanes.submit(identifier);
            scheduler.work.notify_all();
            continue;
        }
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|error| error.into_inner());
    }
    let Lanes {
        lanes: queues,
        destinations,
        ..
    } = &mut *lanes;
    let Some(lane) = queues.get_mut(&identifier) else {
        drop(lanes);
        drop_unrun(command);
        return;
    };
    if let Command::Read(r, _) = &command {
        destinations.add(r.address_destination());
    }
    lane.unsubmitted.push(command);
}

fn wake_on_submit(waiting: usize, skip_empty: bool) -> bool {
    waiting != 0 || !skip_empty
}

extern "system" fn submit(queue_ref: QueueRef) {
    let _zone = velo_tracy::zone!("dstorage: the title submits");
    // SAFETY: as above.
    let identifier = unsafe { &*queue_ref }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    static SKIP_EMPTY: OnceLock<bool> = OnceLock::new();
    let skip_empty = default_on(&SKIP_EMPTY, "VELO_DSTORAGE_SKIP_EMPTY_WAKE");
    let mut lanes = scheduler.lock();
    let pending = lanes
        .lanes
        .get(&identifier)
        .map_or(0, |lane| lane.unsubmitted.len());
    tracing::trace!(commands = pending, "dstorage: submit");
    lanes.submit(identifier);
    // Preserve flush, scheduling clocks and depth sampling even on empty
    // batches. Credit returns and worker finishes have their own wakes.
    if wake_on_submit(pending, skip_empty) {
        scheduler.work.notify_all();
    }
}

/// Ends the queue whatever its reference count: what was not started never
/// completes, and this returns once the reads already running have
/// finished. The title calls this, not `Release`.
extern "system" fn close(queue_ref: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*queue_ref }.state.id);
}

/// Says why a request failed; its result.
fn fail(request: &Request, hresult: HRESULT, reason: &str) -> HRESULT {
    fail_with_read(request, hresult, reason, None)
}

fn fail_with_read(request: &Request, hr: HRESULT, why: &str, read: Option<usize>) -> HRESULT {
    tracing::warn!(
        options = format_args!("{:#x}", request.options),
        offset = request.offset,
        source_size = request.source_size,
        ?read,
        archive = file_id(request).and_then(store::FileId::basename),
        destination_size = request.destination_size,
        intermediate_size = request.intermediate_size,
        tag = request.tag,
        name = text(request.name),
        hr = format_args!("{:#010x}", hr as u32),
        "dstorage: request failed: {why}"
    );
    hr
}

/// Reads, inflates and/or unpacks, and writes one request; how it was
/// served.
#[inline(never)]
fn execute(request: &Request, into: Option<&Destination>) -> Result<Served, HRESULT> {
    let _zone = velo_tracy::zone!("dstorage: request", "{} B", request.destination_size);
    let options = request.options;
    let fail = |hresult: HRESULT, reason: &str| fail(request, hresult, reason);
    if options & PAGE_DESTINATION != 0 {
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::error!(
                options = format_args!("{options:#x}"),
                destination_size = request.destination_size,
                name = text(request.name),
                "dstorage: requests that name their destination by physical pages are not supported: they fail \
                 with their destinations unwritten"
            );
        });
        return Err(E_NOTIMPL);
    }
    if options & !(ZLIB | BCPACK | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        if !matches!(into, Some(Destination::Title | Destination::Buffer(_))) {
            return Err(fail(E_INVALIDARG, "copying"));
        }
        // A file read into a title address is the kernel's write, and the
        // kernel does not fault into the GPU side's guard: a block guarded
        // again between `kernel_write_begins` and the read (the guard over all
        // the views of a page protects other views from other threads) made
        // the read fail with ERROR_INVALID_USER_BUFFER, and the title stops
        // at the failed request (runs amd-C and amd-C2, seconds after the
        // world's first frame). It is read beside and copied in: our copy
        // faults into the guard like the title's own writes.
        // Opening title pages before file I/O leaves them exposed throughout
        // the disk wait, and reports a write even if no bytes could be read.
        let raw_bytes = if options & MEMORY_SOURCE == 0 {
            Some(read_file_source(request)?)
        } else {
            None
        };
        return stats::timed(Phase::Write, || {
            into_destination(request, into, size, |output| {
                if let Some(payload) = &raw_bytes {
                    output.copy_from_slice(payload);
                } else {
                    read_into(request, output)?;
                }
                Ok(size)
            })
        })
        .map(|()| Served::Plain)
        .map_err(|status_code| fail(status_code, "copying"));
    }
    let miss = match inflate_cache::lookup(request) {
        inflate_cache::Lookup::Hit(hit) => {
            write_cached(request, into, &hit)?;
            return Ok(Served::Decoded);
        }
        inflate_cache::Lookup::Miss(miss) => Some(miss),
        inflate_cache::Lookup::Direct => None,
    };
    let tables = if bc != 0 {
        Some(bcpack_tables()?)
    } else {
        None
    };
    let desired = store::wanted(request, file_id(request));
    let stored = desired
        .as_ref()
        .and_then(|w| stats::timed(Phase::Store, || w.get()));
    if let (Some(desired), Some(stored)) = (&desired, stored) {
        let raw_bytes = stored.bytes();
        if store::check() {
            let mut decoded = vec![0; size];
            let and_then_result = unpacked_source(request, bc)
                .and_then(|source| unpack(request, bc, tables, &source, &mut decoded))
                .ok();
            desired.checked(
                request,
                raw_bytes,
                and_then_result.map(|item| &decoded[..item]),
            );
        }
        let n = raw_bytes.len().min(size);
        stats::timed(Phase::Write, || {
            into_destination(request, into, size, |output| {
                output[..n].copy_from_slice(&raw_bytes[..n]);
                Ok(n)
            })
        })?;
        if let Some(miss) = miss {
            miss.promote(&raw_bytes[..n]);
        }
        return Ok(Served::Stored);
    }
    if let Some(payload) = miss.and_then(|miss| miss.decode(request)) {
        write_cached(request, into, &payload)?;
        if let Some(desired) = desired
            && let Some(retained) = stats::timed(Phase::Store, || desired.keep(&payload))
        {
            desired.put(retained);
        }
        return Ok(Served::Decoded);
    }
    let source = unpacked_source(request, bc)?;
    let mut retained = None;
    stats::timed(Phase::Write, || {
        into_destination(request, into, size, |output| {
            let unpack_result = unpack(request, bc, tables, &source, output)?;
            if let Some(desired) = &desired {
                retained = stats::timed(Phase::Store, || desired.keep(&output[..unpack_result]));
            }
            Ok(unpack_result)
        })
    })?;
    if let (Some(desired), Some(retained)) = (desired, retained) {
        desired.put(retained);
    }
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(Served::Decoded)
}

fn write_cached(
    request: &Request,
    into: Option<&Destination>,
    raw_bytes: &[u8],
) -> Result<(), HRESULT> {
    stats::timed(Phase::Write, || {
        into_destination(request, into, request.destination_size as usize, |output| {
            output[..raw_bytes.len()].copy_from_slice(raw_bytes);
            Ok(raw_bytes.len())
        })
    })
}

/// The store's name for a request's file (none for a memory source).
fn file_id(request: &Request) -> Option<&store::FileId> {
    let file = request.file_source()?;
    // SAFETY: a file object we created; the title keeps it open until the
    // request completes.
    unsafe { &*file }.state.id.as_ref()
}

/// Host path + BLAKE3 identity for a request's file when `nvtex_store` is active.
fn nvtex_file_identity(request: &Request) -> Option<&FileIdentity> {
    let file = request.file_source()?;
    // SAFETY: a file object we created; `QueuedRequest` holds a reference until completion.
    unsafe { &*file }.state.nvtex.as_ref()
}

/// Strictly default-OFF `NVTEX1` record (`VELO_NVTEX_RECORD`) and zero-decode /
/// zero-detile bypass (`VELO_NVTEX_STORE`) hook for streamed 2D textures.
fn try_nvtex_intercept(request: &Request, hold: &Hold) -> bool {
    use velo_gpu::nvtex_store::{self, InputEncoding, RequestLogRecord, TextureKey};

    let options = request.options;
    if options & (PAGE_DESTINATION | MEMORY_SOURCE) != 0 || options & !(ZLIB | BCPACK) != 0 {
        return false;
    }
    let Some(file_ident) = nvtex_file_identity(request) else {
        return false;
    };
    let Some(metadata) = mips::nvtex_buffer_meta(hold) else {
        return false;
    };
    let zlib = options & ZLIB != 0;
    let bc = ((options & BCPACK) >> 1) as u8;
    let Some(encoding) = InputEncoding::from_dstorage_options(zlib, bc) else {
        return false;
    };
    let size_matches = match encoding {
        InputEncoding::RawTiled => u64::from(request.destination_size) >= metadata.tiled_size,
        InputEncoding::ZlibTiled | InputEncoding::Bcpack | InputEncoding::ZlibBcpack => {
            u64::from(request.destination_size) == metadata.tiled_size
        }
    };
    if !size_matches {
        return false;
    }

    let lookup_key = TextureKey {
        file_identity_hash: file_ident.hash,
        offset: request.offset,
        raw_size: u64::from(request.source_size),
        format: metadata.format,
        width: metadata.width,
        height: metadata.height,
        mips: metadata.mips,
        swizzle_mode: metadata.swizzle_mode,
    };

    if nvtex_store::record_enabled() {
        let record = RequestLogRecord {
            file_path: &file_ident.path,
            file_identity_hash: file_ident.hash,
            offset: lookup_key.offset,
            raw_size: lookup_key.raw_size,
            format: lookup_key.format,
            width: lookup_key.width,
            height: lookup_key.height,
            mips: lookup_key.mips,
            swizzle_mode: lookup_key.swizzle_mode,
            encoding,
            bcpack_format: (bc != 0).then_some(bc),
            intermediate_size: (zlib && bc != 0).then_some(request.intermediate_size as usize),
        };
        nvtex_store::record_request(&lookup_key, &record);
    }

    if nvtex_store::store_enabled() && !metadata.cpu_read {
        return mips::try_land_from_nvtex(hold, &lookup_key, bc != 0);
    }
    false
}

/// A compressed request's source as the last stage takes it: read, and
/// with zlib before BCPack (the console's order) inflated.
fn unpacked_source(request: &Request, bc: u8) -> Result<Source, HRESULT> {
    if bc != 0 && request.options & ZLIB != 0 {
        let (source, mut packed) = with_intermediate(
            request.source_size as usize,
            request.intermediate_size as usize,
            || read_source(request),
            || fail(request, E_OUTOFMEMORY, "allocating intermediate scratch"),
        )?;
        let map_error_result =
            inflate(&source, &mut packed).map_err(|error| fail(request, error, "zlib"))?;
        packed.truncate(map_error_result);
        return Ok(Source::Read(packed));
    }
    read_source(request)
}

fn with_intermediate<S>(
    source_size: usize,
    intermediate_size: usize,
    read: impl FnOnce() -> Result<S, HRESULT>,
    out_of_memory: impl FnOnce() -> HRESULT,
) -> Result<(S, Scratch), HRESULT> {
    let reserved = if intermediate_size > source_size {
        Scratch::take_kept(intermediate_size)
    } else {
        None
    };
    let source = read()?;
    let intermediate = match reserved {
        Some(retained) => retained,
        None => Scratch::try_take(intermediate_size).map_err(|_| out_of_memory())?,
    };
    Ok((source, intermediate))
}

/// The last stage into `out` (the destination's size): BCPack with
/// `tables`, else zlib. Returns the bytes it produced.
fn unpack(
    request: &Request,
    bc: u8,
    tables: Option<&Tables>,
    source: &[u8],
    output: &mut [u8],
) -> Result<usize, HRESULT> {
    match tables {
        Some(tables) => stats::timed(Phase::Unpack, || bcpack::decode(bc, source, output, tables))
            .map(|()| output.len())
            .map_err(|error| fail(request, INVALID_DATA, &error.to_string())),
        None => inflate(source, output).or_else(|status_code| {
            if request.options == ZLIB {
                if let Some(file) = request.file_source() {
                    // SAFETY: the queued request keeps the original handle live.
                    let current_state = &unsafe { &*file }.state;
                    let archive = current_state.id.as_ref().and_then(store::FileId::basename);
                    match retry_archive(
                        source,
                        output,
                        archive,
                        request.offset,
                        current_state.length().ok(),
                        |raw_bytes, displacement| {
                            read_exact_at(&current_state.file, raw_bytes, displacement)
                        },
                    ) {
                        Ok(n) => return Ok(n),
                        Err(RetryError::Read { read, hr: retry_hr }) => {
                            fail_with_read(
                                request,
                                retry_hr,
                                "original-handle recovery read",
                                Some(read),
                            );
                        }
                        Err(RetryError::Decode) => {}
                    }
                }
            }
            Err(fail_with_read(
                request,
                status_code,
                "zlib",
                Some(source.len()),
            ))
        }),
    }
}

const ARCHIVE_RETRY_BYTES: usize = 4 << 20;

#[derive(Debug, PartialEq, Eq)]
enum RetryError {
    Read { read: usize, hr: HRESULT },
    Decode,
}

#[cold]
fn retry_archive(
    source: &[u8],
    raw_bytes: &mut [u8],
    archive: Option<&str>,
    offset: u64,
    length: Option<u64>,
    mut read: impl FnMut(&mut [u8], u64) -> Result<(), (usize, HRESULT)>,
) -> Result<usize, RetryError> {
    let len = source.len();
    if len == 0 || len > ARCHIVE_RETRY_BYTES || raw_bytes.len() > ARCHIVE_RETRY_BYTES {
        return Err(RetryError::Decode);
    }
    let finish = offset.checked_add(len as u64).ok_or(RetryError::Decode)?;
    // A 64 KiB chunk may need a short trailer its declared size leaves out.
    // Smaller pages can also be cut a few bytes short (a known body-mod case:
    // a 2400-byte page whose declared 418-byte stream needs 423): give such
    // reads a bounded window past the declared source, never past the file.
    let tail = if archive.is_some_and(|name| name.ends_with(".rpf")) {
        let expected = if raw_bytes.len() == 64 << 10 {
            4
        } else if raw_bytes.len() <= 1 << 20 {
            4096
        } else {
            0
        };
        length
            .unwrap_or(finish)
            .saturating_sub(finish)
            .min(expected) as usize
    } else {
        0
    };
    let tail = tail.min(ARCHIVE_RETRY_BYTES - len);
    let mut renewed = Scratch::try_take(len + tail).map_err(|_| RetryError::Decode)?;
    let mut decoded = Scratch::try_take(raw_bytes.len()).map_err(|_| RetryError::Decode)?;
    let io_error = |(read, status_code)| RetryError::Read {
        read,
        hr: status_code,
    };
    read(&mut renewed[..len], offset).map_err(io_error)?;
    let written = match inflate_zlib(&renewed[..len], &mut decoded) {
        Ok(n) => n,
        Err(_) if tail > 0 => {
            read(&mut renewed[len..], finish).map_err(io_error)?;
            inflate_zlib(&renewed, &mut decoded).map_err(|_| RetryError::Decode)?
        }
        Err(_) => return Err(RetryError::Decode),
    };
    // After a failed initial decode, publishing a short rerun would leave
    // bytes from the first failed attempt in the reported destination.
    if written != raw_bytes.len() {
        return Err(RetryError::Decode);
    }
    raw_bytes.copy_from_slice(&decoded);
    tracing::warn!(
        archive,
        offset,
        requested = len,
        written,
        "dstorage: recovered zlib using the original file handle"
    );
    Ok(written)
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream
/// that ends short of `out` passes: the title's chunks fill it exactly, and
/// nothing says that is required.
fn inflate(source: &[u8], raw_bytes: &mut [u8]) -> Result<usize, HRESULT> {
    let _zone = velo_tracy::zone!("dstorage: inflate");
    stats::timed(Phase::Inflate, || inflate_into(source, raw_bytes))
}

/// `VELO_INFLATE`: `libdeflate` / `1` / unset (default ON) uses libdeflate 1.27
/// whole-buffer SIMD inflate; `0` / `off` / `zlib` / `zlib_rs` uses `zlib_rs`;
/// `check` runs both and logs any byte mismatch.
fn inflate_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let m = match env::var("VELO_INFLATE")
            .ok()
            .as_deref()
            .map(|item| item.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("") | Some("1") | Some("on") | Some("libdeflate") => 1,
            Some("check") => 2,
            Some("0") | Some("off") | Some("zlib") | Some("zlib_rs") => 0,
            Some(other) => {
                tracing::warn!("dstorage: unknown VELO_INFLATE={other}; using libdeflate");
                1
            }
        };
        if m != 0 {
            tracing::info!(
                mode = if m == 1 { "libdeflate" } else { "check" },
                "dstorage: zlib streams inflated with libdeflate 1.27 (VELO_INFLATE)"
            );
        }
        m
    })
}

fn inflate_into(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    match inflate_mode() {
        0 => inflate_zlib(source, out),
        1 => inflate_libdeflate(source, out),
        _ => {
            let r = inflate_zlib(source, out);
            thread_local! {
                static OTHER: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
            }
            static DIFFS: AtomicU64 = AtomicU64::new(0);
            OTHER.with_borrow_mut(|another| {
                another.clear();
                another.resize(out.len(), 0);
                let s = inflate_libdeflate(source, another);
                let same = match (&r, &s) {
                    (Ok(n), Ok(m)) => n == m && out[..*n] == another[..*m],
                    (Err(_), Err(_)) => true,
                    _ => false,
                };
                if !same && DIFFS.fetch_add(1, Ordering::Relaxed) < 8 {
                    tracing::error!(
                        source = source.len(),
                        room = out.len(),
                        zlib_rs = ?r,
                        libdeflate = ?s,
                        "dstorage (VELO_INFLATE=check): libdeflate and zlib_rs differ"
                    );
                }
            });
            r
        }
    }
}

fn inflate_uninit(
    source: &[u8],
    maybe_uninits: &mut [MaybeUninit<u8>],
) -> Option<Result<usize, HRESULT>> {
    (inflate_mode() == 1).then(|| {
        let _zone = velo_tracy::zone!("dstorage: inflate");
        stats::timed(Phase::Inflate, || {
            with_libdeflate(|d| d.zlib_uninit(source, maybe_uninits))
        })
    })
}

fn inflate_libdeflate(source: &[u8], raw_bytes: &mut [u8]) -> Result<usize, HRESULT> {
    with_libdeflate(|d| d.zlib(source, raw_bytes))
}

fn with_libdeflate(
    run: impl FnOnce(&mut Decompressor) -> Result<usize, velo_deflate::Error>,
) -> Result<usize, HRESULT> {
    thread_local! {
        static D: std::cell::RefCell<Option<velo_deflate::Decompressor>> = const { std::cell::RefCell::new(None) };
    }
    D.with_borrow_mut(|d| {
        if d.is_none() {
            *d = Decompressor::new();
        }
        let Some(d) = d.as_mut() else {
            tracing::debug!("dstorage: libdeflate: no decompressor");
            return Err(INVALID_DATA);
        };
        run(d).map_err(|e| {
            tracing::debug!(result = e.0, "dstorage: zlib stream (libdeflate)");
            INVALID_DATA
        })
    })
}

fn inflate_zlib(source: &[u8], raw_bytes: &mut [u8]) -> Result<usize, HRESULT> {
    thread_local! {
        static INFLATE: std::cell::RefCell<zlib_rs::Inflate> =
            std::cell::RefCell::new(zlib_rs::Inflate::new(true, 15));
    }
    INFLATE.with_borrow_mut(|current_state| {
        current_state.reset(true);
        // `Inflate::decompress` cannot distinguish a valid empty stream from
        // an insufficient buffer when `avail_out == 0`, so use a 1-byte scratch
        // destination and verify `written <= out_len` afterward.
        let out_length = raw_bytes.len();
        let mut scratch = [0u8; 1];
        let destination = if out_length == 0 {
            &mut scratch[..]
        } else {
            raw_bytes
        };
        let (mut in_position, mut out_position) = (0usize, 0usize);
        let status = loop {
            match current_state.decompress(
                &source[in_position..],
                &mut destination[out_position..],
                zlib_rs::InflateFlush::NoFlush,
            ) {
                Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                Ok(zlib_rs::Status::Ok) => {
                    let next_in = current_state.total_in() as usize;
                    let next_out = current_state.total_out() as usize;
                    if next_in == in_position && next_out == out_position {
                        break Ok(zlib_rs::Status::BufError);
                    }
                    in_position = next_in;
                    out_position = next_out;
                }
                another => break another,
            }
        };
        let stored = current_state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if stored <= out_length => Ok(stored),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
        }
    })
}

/// The BCPack format's constant tables, parsed once for the process. If
/// they do not parse every BCPack request fails: one warning, then debug.
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: BCPack requests fail: {why}");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::trace!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// The tables velo ships with.
fn load_bcpack_tables() -> Result<Tables, String> {
    Tables::builtin().map_err(|error| format!("the built-in BCPack tables: {error}"))
}

/// A compressed request's source: borrowed from memory, or read from the
/// file.
fn read_source(request: &Request) -> Result<Source, HRESULT> {
    let _zone = velo_tracy::zone!("dstorage: read the source");
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `size` bytes until completion.
        let raw_bytes = unsafe { slice::from_raw_parts(request.source.cast(), size) };
        return Ok(Source::Title(raw_bytes));
    }
    read_file_source(request).map(Source::Read)
}

enum Source {
    Title(&'static [u8]),
    Read(Scratch),
}

impl ops::Deref for Source {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Source::Title(raw_bytes) => raw_bytes,
            Source::Read(scratch) => scratch,
        }
    }
}

const SCRATCH_MOST: usize = 8 << 20;
const SCRATCH_SPARE_MOST: usize = 1 << 20;
const SCRATCH_KEPT: usize = 2;

thread_local! {
    static SCRATCH: std::cell::RefCell<Vec<Vec<u8>>> = const { std::cell::RefCell::new(Vec::new()) };
    static SCRATCH_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn scratch_fit(retained: &[Vec<u8>], length: usize) -> Option<usize> {
    retained
        .iter()
        .enumerate()
        .filter(|(_, buffer)| buffer.capacity() >= length)
        .min_by_key(|(_, buffer)| buffer.capacity())
        .map(|(location, _)| location)
}

fn scratch_pick(retained: &[Vec<u8>], length: usize) -> Option<usize> {
    let largest = || {
        retained
            .iter()
            .enumerate()
            .max_by_key(|(_, buffer)| buffer.capacity())
            .map(|(location, _)| location)
    };
    scratch_fit(retained, length).or_else(largest)
}

fn scratch_keep(retained: &mut Vec<Vec<u8>>, buffer: Vec<u8>, worker_thread: bool) {
    let (first_most, space_left) = if worker_thread {
        (SCRATCH_MOST, SCRATCH_KEPT)
    } else {
        (SCRATCH_SPARE_MOST, 1)
    };
    retained.push(buffer);
    retained.sort_unstable_by_key(|buffer| Reverse(buffer.capacity()));
    let mut most = first_most;
    retained.retain(|buffer| {
        let keep = buffer.capacity() <= most;
        if keep {
            most = SCRATCH_SPARE_MOST;
        }
        keep
    });
    retained.truncate(space_left);
}

struct Scratch {
    buf: Vec<u8>,
    len: usize,
}

impl Scratch {
    #[cfg(test)]
    fn take(length: usize) -> Self {
        Self::try_take(length).expect("dstorage scratch allocation")
    }

    fn keep_as_worker() {
        SCRATCH_WORKER.with(|worker_thread| worker_thread.set(true));
    }

    fn take_kept(length: usize) -> Option<Self> {
        let mut buffer = SCRATCH.with(|s| {
            let mut retained = s.borrow_mut();
            scratch_fit(&retained, length).map(|location| retained.swap_remove(location))
        })?;
        buffer.resize(length, 0);
        Some(Scratch {
            buf: buffer,
            len: length,
        })
    }

    fn try_take(length: usize) -> Result<Self, TryReserveError> {
        let retained = if length <= SCRATCH_MOST {
            SCRATCH.with(|s| {
                let mut retained = s.borrow_mut();
                scratch_pick(&retained, length).map(|location| retained.swap_remove(location))
            })
        } else {
            None
        };
        let mut buffer = retained.unwrap_or_default();
        if buffer.len() < length {
            buffer.try_reserve_exact(length - buffer.len())?;
            buffer.resize(length, 0);
        }
        Ok(Scratch {
            buf: buffer,
            len: length,
        })
    }

    fn truncate(&mut self, length: usize) {
        self.len = self.len.min(length);
    }
}

impl ops::Deref for Scratch {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl ops::DerefMut for Scratch {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.buf[..self.len]
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.buf.capacity() > SCRATCH_MOST {
            return;
        }
        let buffer = mem::take(&mut self.buf);
        let worker_thread = SCRATCH_WORKER.try_with(Cell::get).unwrap_or(false);
        let _ = SCRATCH.try_with(|s| scratch_keep(&mut s.borrow_mut(), buffer, worker_thread));
    }
}

#[cfg(test)]
mod scratch_tests {
    use super::*;

    #[test]
    fn scratch_is_reused_on_its_thread_up_to_the_cap() {
        SCRATCH.with(|s| s.borrow_mut().clear());
        Scratch::keep_as_worker();
        let first = Scratch::take(1000);
        assert_eq!(first.len(), 1000);
        let pointer = first.buf.as_ptr();
        drop(first);
        let mut again = Scratch::take(300);
        assert_eq!(again.len(), 300);
        assert_eq!(again.buf.as_ptr(), pointer);
        again.copy_from_slice(&[7; 300]);
        again.truncate(10);
        assert_eq!(&*again, &[7; 10]);
        let another = Scratch::take(50);
        assert_ne!(another.buf.as_ptr(), pointer);
        drop((again, another));
        assert_eq!(SCRATCH.with(|s| s.borrow().len()), 2);
        drop(Scratch::take(16));
        assert_eq!(SCRATCH.with(|s| s.borrow().len()), 2);
        let big = Scratch::take(SCRATCH_MOST + 1);
        assert_eq!(big.len(), SCRATCH_MOST + 1);
        drop(big);
        assert!(SCRATCH.with(|s| s.borrow().iter().all(|item| item.len() <= SCRATCH_MOST)));
    }

    #[test]
    fn growing_requests_near_the_cap_never_keep_more_than_it() {
        SCRATCH.with(|s| s.borrow_mut().clear());
        Scratch::keep_as_worker();
        for length in [
            SCRATCH_MOST / 2,
            SCRATCH_MOST * 3 / 4,
            SCRATCH_MOST - 1,
            SCRATCH_MOST,
        ] {
            drop(Scratch::take(length));
            assert!(
                SCRATCH.with(|s| s
                    .borrow()
                    .iter()
                    .all(|item| item.capacity() <= SCRATCH_MOST)),
                "{length}"
            );
        }
        assert_eq!(SCRATCH.with(|s| s.borrow().len()), 1);
    }

    fn kept_capacities() -> Vec<usize> {
        SCRATCH.with(|s| s.borrow().iter().map(Vec::capacity).collect())
    }

    fn kept_addresses() -> Vec<usize> {
        let mut location: Vec<usize> = SCRATCH.with(|s| {
            s.borrow()
                .iter()
                .map(|item| item.as_ptr() as usize)
                .collect()
        });
        location.sort_unstable();
        location
    }

    #[test]
    fn a_worker_keeps_one_large_buffer_and_one_small_spare() {
        std::thread::spawn(|| {
            Scratch::keep_as_worker();
            let spike = (Scratch::take(SCRATCH_MOST), Scratch::take(SCRATCH_MOST / 2));
            drop(spike);
            assert_eq!(kept_capacities(), [SCRATCH_MOST]);

            let burst = (Scratch::take(512 << 10), Scratch::take(700 << 10));
            drop(burst);
            let capabilities = kept_capacities();
            assert_eq!(capabilities.len(), 2);
            assert_eq!(capabilities[0], SCRATCH_MOST);
            assert!(capabilities[1] <= SCRATCH_SPARE_MOST);
            let settled = kept_addresses();
            for _ in 0..16 {
                let burst = (
                    Scratch::take(700 << 10),
                    Scratch::take(SCRATCH_SPARE_MOST / 2),
                );
                let mut consumed =
                    vec![burst.0.buf.as_ptr() as usize, burst.1.buf.as_ptr() as usize];
                consumed.sort_unstable();
                assert_eq!(consumed, settled);
                drop(burst);
                assert_eq!(kept_addresses(), settled);
            }

            let spike = (
                Scratch::take(SCRATCH_MOST),
                Scratch::take(SCRATCH_MOST),
                Scratch::take(3 << 20),
            );
            drop(spike);
            assert_eq!(kept_capacities(), [SCRATCH_MOST]);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_large_intermediate_keeps_the_large_buffer_and_a_small_source_settles_in_the_spare() {
        std::thread::spawn(|| {
            Scratch::keep_as_worker();
            drop(Scratch::take(4 << 20));
            let large = kept_addresses();
            assert_eq!(large.len(), 1);
            let mut small = None;
            for _ in 0..8 {
                let (source, intermediate) = with_intermediate(
                    512 << 10,
                    4 << 20,
                    || Ok(Scratch::take(512 << 10)),
                    || E_OUTOFMEMORY,
                )
                .unwrap();
                assert_eq!(intermediate.buf.as_ptr() as usize, large[0]);
                let location = source.buf.as_ptr() as usize;
                assert_eq!(*small.get_or_insert(location), location);
                drop((source, intermediate));
                assert_eq!(kept_capacities(), [4 << 20, 512 << 10]);
            }
        })
        .join()
        .unwrap();
    }

    fn truncated_read(size: usize) -> Result<Scratch, HRESULT> {
        check_file_range(0, size, size as u64 - 1).map(|()| Scratch::take(size))
    }

    #[test]
    fn a_truncated_source_with_a_cold_pool_fails_eof_before_any_intermediate_allocation() {
        std::thread::spawn(|| {
            Scratch::keep_as_worker();
            let truncated = with_intermediate(
                512 << 10,
                4 << 20,
                || truncated_read(512 << 10),
                || E_OUTOFMEMORY,
            );
            assert_eq!(truncated.err(), Some(END_OF_FILE));
            assert!(kept_capacities().is_empty());
            let unaddressable = with_intermediate(
                512 << 10,
                usize::MAX,
                || truncated_read(512 << 10),
                || E_OUTOFMEMORY,
            );
            assert_eq!(unaddressable.err(), Some(END_OF_FILE));
            assert!(kept_capacities().is_empty());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn an_intermediate_refused_after_a_good_read_reports_out_of_memory() {
        std::thread::spawn(|| {
            Scratch::keep_as_worker();
            drop(Scratch::take(4 << 20));
            let rejected = with_intermediate(
                512 << 10,
                usize::MAX,
                || Ok(Scratch::take(512 << 10)),
                || E_OUTOFMEMORY,
            );
            assert_eq!(rejected.err(), Some(E_OUTOFMEMORY));
            assert_eq!(kept_capacities(), [4 << 20]);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn another_thread_keeps_at_most_one_small_buffer() {
        std::thread::spawn(|| {
            drop((Scratch::take(512 << 10), Scratch::take(256 << 10)));
            assert_eq!(kept_capacities(), [512 << 10]);
            drop(Scratch::take(2 << 20));
            assert!(kept_capacities().is_empty());
            drop(Scratch::take(SCRATCH_MOST));
            assert!(kept_capacities().is_empty());
            drop(Scratch::take(100));
            let small = kept_addresses();
            assert_eq!(kept_capacities(), [100]);
            let again = Scratch::take(64);
            assert_eq!(again.buf.as_ptr() as usize, small[0]);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn file_range_and_short_reads_report_eof_before_publishing_source() {
        let file_path =
            std::env::temp_dir().join(format!("velo-dstorage-range-{}", std::process::id()));
        std::fs::write(&file_path, b"012345").unwrap();
        let raw_handle = std::fs::File::open(&file_path).unwrap();
        let mut short = [0xa5; 6];
        assert_eq!(
            read_exact_at(&raw_handle, &mut short, 3),
            Err((3, END_OF_FILE))
        );
        assert_eq!(&short, b"345\xa5\xa5\xa5");
        assert_eq!(
            read_exact_at(&raw_handle, &mut short, u64::MAX),
            Err((0, END_OF_FILE))
        );
        assert_eq!(
            read_exact_at(&raw_handle, &mut short, 6),
            Err((0, END_OF_FILE))
        );
        let file = Instance::create(
            Object::new("dstorage file", &FILE_VTABLE),
            File::new(raw_handle, None, None),
        );
        let mut request = Request {
            options: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: u32::MAX,
            source: file.cast_const(),
            offset: u64::MAX - 1,
            source_size: u32::MAX,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(matches!(read_file_source(&request), Err(END_OF_FILE)));
        request.offset = 0;
        assert!(matches!(read_file_source(&request), Err(END_OF_FILE)));
        request.offset = 2;
        request.source_size = 4;
        assert_eq!(&*read_file_source(&request).unwrap(), b"2345");
        request.offset = u64::MAX;
        request.source_size = 0;
        assert!(read_file_source(&request).unwrap().is_empty());
        release::<File>(file.cast());
        std::fs::remove_file(file_path).unwrap();
    }

    #[test]
    fn original_handle_recovers_only_a_valid_exact_64k_rpf_trailer() {
        let raw_bytes = vec![0x33; 64 << 10];
        let mut compressed = vec![0; zlib_rs::compress_bound(raw_bytes.len())];
        let (encoded, current_state) =
            zlib_rs::compress_slice(&mut compressed, &raw_bytes, Default::default());
        assert_eq!(current_state, zlib_rs::ReturnCode::Ok);
        let mut payload = encoded.to_vec();
        let n = payload.len();
        let lost = &encoded[..n - 3];
        let try_retry = |archive: &str, disk: &[u8], output: &mut [u8]| {
            retry_archive(
                lost,
                output,
                Some(archive),
                40,
                Some(40 + disk.len() as u64),
                |destination, location| {
                    let begin = (location - 40) as usize;
                    let origin = disk
                        .get(begin..begin + destination.len())
                        .ok_or((0, END_OF_FILE))?;
                    destination.copy_from_slice(origin);
                    Ok(())
                },
            )
        };
        let mut output = vec![0xa5; raw_bytes.len()];
        assert!(inflate_zlib(lost, &mut output).is_err());
        assert_eq!(
            try_retry("world.rpf", &payload, &mut output),
            Ok(raw_bytes.len())
        );
        assert_eq!(output, raw_bytes);
        assert_eq!(
            try_retry("other.bin", &payload, &mut output),
            Err(RetryError::Decode)
        );
        payload[n - 1] ^= 0x20;
        output.fill(0xa5);
        assert_eq!(
            try_retry("world.rpf", &payload, &mut output),
            Err(RetryError::Decode)
        );
        assert!(output.iter().all(|&value| value == 0xa5));
        assert_eq!(
            retry_archive(
                lost,
                &mut output,
                Some("world.rpf"),
                0,
                Some(n as u64),
                |_, _| Err((3, END_OF_FILE))
            ),
            Err(RetryError::Read {
                read: 3,
                hr: END_OF_FILE
            }),
        );
        assert!(output.iter().all(|&value| value == 0xa5));
        assert_eq!(
            retry_archive(
                lost,
                &mut vec![0; ARCHIVE_RETRY_BYTES + 1],
                Some("world.rpf"),
                0,
                None,
                |_, _| panic!("retry exceeded cap")
            ),
            Err(RetryError::Decode),
        );
    }

    #[test]
    fn original_handle_recovers_a_short_stream_in_a_small_rpf_page() {
        // 2400 bytes of mixed data compressed to a stream whose declared length
        // is five bytes shorter than the stream actually needs: the body-mod
        // physics page case that used to fail with INVALID_DATA.
        let mut raw_bytes = vec![0u8; 2400];
        for (index, byte) in raw_bytes.iter_mut().enumerate() {
            *byte = ((index as u32).wrapping_mul(2654435761) >> 13) as u8;
        }
        let mut compressed = vec![0; zlib_rs::compress_bound(raw_bytes.len())];
        let (encoded, current_state) =
            zlib_rs::compress_slice(&mut compressed, &raw_bytes, Default::default());
        assert_eq!(current_state, zlib_rs::ReturnCode::Ok);
        let declared = encoded.len() - 5;
        let lost = &encoded[..declared];
        let disk = encoded.to_vec();
        let mut output = vec![0xa5; raw_bytes.len()];
        assert!(inflate_zlib(lost, &mut output).is_err());
        let actual = retry_archive(
            lost,
            &mut output,
            Some("packs.rpf"),
            40,
            Some(40 + disk.len() as u64),
            |destination, location| {
                let begin = (location - 40) as usize;
                let origin = disk
                    .get(begin..begin + destination.len())
                    .ok_or((0, END_OF_FILE))?;
                destination.copy_from_slice(origin);
                Ok(())
            },
        );
        assert_eq!(actual, Ok(raw_bytes.len()));
        assert_eq!(output, raw_bytes);
        // Non-rpf files keep the old behaviour: the declared window is read
        // once and no speculative tail read follows it.
        let mut another = vec![0xa5; raw_bytes.len()];
        let mut reads = 0;
        assert_eq!(
            retry_archive(
                lost,
                &mut another,
                Some("other.bin"),
                40,
                Some(40 + disk.len() as u64),
                |destination, location| {
                    reads += 1;
                    let begin = (location - 40) as usize;
                    let origin = disk
                        .get(begin..begin + destination.len())
                        .ok_or((0, END_OF_FILE))?;
                    destination.copy_from_slice(origin);
                    Ok(())
                }
            ),
            Err(RetryError::Decode)
        );
        assert_eq!(reads, 1);
        assert!(another.iter().all(|&this_other| this_other == 0xa5));
    }

    #[test]
    fn a_source_reads_through_to_its_bytes() {
        let title: &'static [u8] = &[1, 2, 3];
        assert_eq!(&*Source::Title(title), &[1, 2, 3]);
        let mut read = Scratch::take(4);
        read.copy_from_slice(&[9, 8, 7, 6]);
        read.truncate(2);
        assert_eq!(&*Source::Read(read), &[9, 8]);
    }
}

fn check_file_range(displacement: u64, size: usize, length: u64) -> Result<(), HRESULT> {
    if size == 0
        || displacement
            .checked_add(size as u64)
            .is_some_and(|finish| finish <= length)
    {
        Ok(())
    } else {
        Err(END_OF_FILE)
    }
}

fn read_file_source(request: &Request) -> Result<Scratch, HRESULT> {
    let size = request.source_size as usize;
    let file = request.file_source().ok_or(E_INVALIDARG)?;
    // SAFETY: a file object held by this request.
    let current_state = &unsafe { &*file }.state;
    if size != 0 {
        let length = current_state.length().map_err(|error| {
            fail_with_read(request, from_win32(&error), "querying file length", Some(0))
        })?;
        check_file_range(request.offset, size, length).map_err(|status_code| {
            fail_with_read(request, status_code, "source range past EOF", Some(0))
        })?;
    }
    let mut payload = Scratch::try_take(size).map_err(|_| {
        fail_with_read(request, E_OUTOFMEMORY, "allocating source scratch", Some(0))
    })?;
    read_into(request, &mut payload)?;
    Ok(payload)
}

/// Fills `out` (the source size) from the request's file or memory.
fn read_into(request: &Request, raw_bytes: &mut [u8]) -> Result<(), HRESULT> {
    let _zone = velo_tracy::zone!("dstorage: read");
    stats::timed(Phase::Read, || read_from(request, raw_bytes))
}

fn read_from(request: &Request, raw_bytes: &mut [u8]) -> Result<(), HRESULT> {
    if raw_bytes.is_empty() {
        return Ok(());
    }
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `out.len()` bytes until completion.
        raw_bytes.copy_from_slice(unsafe {
            slice::from_raw_parts(request.source.cast(), raw_bytes.len())
        });
        return Ok(());
    }
    let file = request.file_source().ok_or(E_INVALIDARG)?;
    // SAFETY: a file object held by this request.
    let current_state = &unsafe { &*file }.state;
    let reader = current_state.reader();
    let read = read_exact_at(
        reader.as_ref().unwrap_or(&current_state.file),
        raw_bytes,
        request.offset,
    );
    if let Some(reader) = reader {
        current_state
            .readers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(reader);
    }
    read.map_err(|(finished, status_code)| {
        fail_with_read(request, status_code, "reading file source", Some(finished))
    })
}

fn read_exact_at(
    file: &std::fs::File,
    raw_bytes: &mut [u8],
    displacement: u64,
) -> Result<(), (usize, HRESULT)> {
    read_exact_with(
        raw_bytes,
        displacement,
        |buffer, location| file.seek_read(buffer, location),
        release_decoded_under_pressure,
    )
}

const ERROR_NO_SYSTEM_RESOURCES: i32 = 1450;

#[cold]
fn release_decoded_under_pressure() {
    let freed = inflate_cache::purge_inflate_cache();
    tracing::warn!(
        freed,
        "dstorage: archive read hit ERROR_NO_SYSTEM_RESOURCES; released decoded zlib cache"
    );
}

fn read_exact_with(
    raw_bytes: &mut [u8],
    displacement: u64,
    mut read: impl FnMut(&mut [u8], u64) -> io::Result<usize>,
    release: impl FnOnce(),
) -> Result<(), (usize, HRESULT)> {
    if displacement.checked_add(raw_bytes.len() as u64).is_none() {
        return Err((0, END_OF_FILE));
    }
    let mut finished = 0;
    let mut reclaim = Some(release);
    while finished < raw_bytes.len() {
        match read(&mut raw_bytes[finished..], displacement + finished as u64) {
            Ok(0) => return Err((finished, END_OF_FILE)),
            Ok(n) => finished += n,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.raw_os_error() == Some(ERROR_NO_SYSTEM_RESOURCES) => {
                let Some(release) = reclaim.take() else {
                    return Err((finished, from_win32(&error)));
                };
                release();
            }
            Err(error) => return Err((finished, from_win32(&error))),
        }
    }
    Ok(())
}

/// Runs `fill` on the destination's first `len` bytes; `fill` returns how
/// many it produced. GPU-visible destinations are host memory like the
/// rest (GPU address = CPU address), so the address is written in place.
/// `into` is where the destination lies, asked at the request's enqueue
/// ([`Command::Read`]). One inside a mip handle's transient buffer
/// (`velo_gpu::mips::read_into`) is the layer's own memory: written
/// there, with nothing announced. One that is a handle, or that runs past
/// such a buffer, is no memory to write: the request fails.
fn into_destination(
    request: &Request,
    into: Option<&Destination>,
    length: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    let _zone = velo_tracy::zone!("dstorage: into the destination");
    match into {
        Some(Destination::Title) => {}
        Some(Destination::Buffer(_)) => {
            // SAFETY: the buffer holds the request's `destination_size`
            // bytes, at least `len`, and the request's hold keeps them until
            // it has run.
            let entire = request.destination_size as usize;
            let output =
                unsafe { slice::from_raw_parts_mut(request.destination.cast::<u8>(), entire) };
            let stored = fill(&mut output[..length])?;
            // Every byte of the destination is written: those the request
            // does not bring are zeros. Pooled mip buffers (`velo_gpu::mips`)
            // hold an earlier read's bytes, and detiling reads every byte.
            zero_rest(output, stored);
            return Ok(());
        }
        // (None: a page destination, which `execute` fails before.)
        Some(Destination::Refused) | None => return Err(E_INVALIDARG),
    }
    // Opens the guarded blocks. `fill` writes from user mode (a file read is
    // read beside first, see `execute`), so a block guarded again meanwhile
    // faults into the guard instead of failing the write.
    velo_gpu::kernel_write_begins(request.destination as usize, length);
    // SAFETY: the title's destination holds `destination_size` bytes, at
    // least `len`, and nothing else writes it until completion.
    let output = unsafe { slice::from_raw_parts_mut(request.destination.cast::<u8>(), length) };
    let finished = fill(output);
    // The GPU side is told the bytes changed once they are in: `fill` reads
    // the file and decodes, and told before it a submission or a texture
    // drain that began meanwhile took the destination half written, with
    // nothing to tell it again. (After a failure too: part may be written.)
    velo_gpu::storage_wrote(request.destination as usize, length);
    finished.map(drop)
}

/// Zeroes `out` from `written` on (nothing when the bytes written fill it).
fn zero_rest(raw_bytes: &mut [u8], stored: usize) {
    if let Some(remainder) = raw_bytes.get_mut(stored..) {
        remainder.fill(0);
    }
}

/// Slots by the 2020 order, which the argument shapes at
/// the title's call sites match (0x18, 0x20, 0x30 and 0x40 are called).
/// Spare slots follow, as on the factory: a method a newer interface adds
/// logs its offset instead of jumping into whatever lies past the table.
static QUEUE_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (), // 0x18
    enqueue_status as *const (),  // 0x20
    missing::<5> as *const (),    // 0x28 (2020: fence signal)
    submit as *const (),          // 0x30
    missing::<7> as *const (),    // 0x38 (2020: cancel by tag)
    close as *const (),           // 0x40
    missing::<9> as *const (),    // 0x48 (2020: error event)
    missing::<10> as *const (),   // 0x50 (2020: error record)
    missing::<11> as *const (),   // 0x58 (2020: queue info)
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    use std::ptr;
    use velo_gpu::mips;
    use velo_gpu::mips::Kind;
    use velo_gpu::mips::Range;

    #[test]
    fn staging_floor_follows_installed_ram_tiers() {
        assert_eq!(staging_floor(None), STAGING);
        assert_eq!(staging_floor(Some(8)), STAGING);
        assert_eq!(staging_floor(Some(13)), STAGING);
        assert_eq!(staging_floor(Some(14)), 64 << 20);
        assert_eq!(staging_floor(Some(15)), 64 << 20);
        assert_eq!(staging_floor(Some(16)), 64 << 20);
        assert_eq!(staging_floor(Some(19)), 64 << 20);
        assert_eq!(staging_floor(Some(20)), 96 << 20);
        assert_eq!(staging_floor(Some(31)), 96 << 20);
        assert_eq!(staging_floor(Some(32)), 96 << 20);
        assert_eq!(staging_floor(Some(128)), 96 << 20);
    }

    #[test]
    fn effective_staging_raises_the_title_request_to_the_ram_floor() {
        let title = STAGING;
        assert_eq!(effective_staging(title, None, None), 32 << 20);
        assert_eq!(effective_staging(title, None, Some(8)), 32 << 20);
        assert_eq!(effective_staging(title, None, Some(15)), 64 << 20);
        assert_eq!(effective_staging(title, None, Some(16)), 64 << 20);
        assert_eq!(effective_staging(title, None, Some(31)), 96 << 20);
        assert_eq!(effective_staging(title, None, Some(32)), 96 << 20);
        assert_eq!(effective_staging(256 << 20, None, Some(32)), 256 << 20);
        assert_eq!(effective_staging(8 << 20, None, Some(8)), STAGING);
    }

    #[test]
    fn archive_pressure_reclaims_once_and_resumes_at_the_unread_suffix() {
        let released = std::cell::Cell::new(0);
        let mut output = [0; 4];
        let mut calls = 0;
        let result = read_exact_with(
            &mut output,
            17,
            |buffer, location| {
                calls += 1;
                match calls {
                    1 => {
                        assert_eq!(location, 17);
                        buffer[..2].copy_from_slice(b"ab");
                        Ok(2)
                    }
                    2 => Err(std::io::Error::from_raw_os_error(ERROR_NO_SYSTEM_RESOURCES)),
                    3 => {
                        assert_eq!(released.get(), 1);
                        assert_eq!(location, 19);
                        buffer.copy_from_slice(b"cd");
                        Ok(2)
                    }
                    _ => unreachable!(),
                }
            },
            || released.set(released.get() + 1),
        );
        assert_eq!(result, Ok(()));
        assert_eq!(&output, b"abcd");
        assert_eq!((calls, released.get()), (3, 1));
    }

    #[test]
    fn archive_pressure_is_bounded_and_other_errors_pass_through() {
        let pressure = 0x8007_05aa_u32 as i32;
        let denied = 0x8007_0005_u32 as i32;
        for (first, latest, expected, finished, reclaims) in [
            (5, Ok(0), denied, 2, 0),
            (1450, Err(1450), pressure, 3, 1),
            (1450, Err(5), denied, 3, 1),
            (1450, Ok(0), END_OF_FILE, 3, 1),
        ] {
            let mut output = [0; 4];
            let mut steps = [Ok(2), Err(first), Ok(1), latest].into_iter();
            let mut releases = 0;
            let result = read_exact_with(
                &mut output,
                17,
                |buffer, location| {
                    assert_eq!(location + buffer.len() as u64, 21);
                    match steps.next().unwrap() {
                        Ok(step) => {
                            buffer[..step].fill(1);
                            Ok(step)
                        }
                        Err(code) => Err(std::io::Error::from_raw_os_error(code)),
                    }
                },
                || releases += 1,
            );
            assert_eq!(result, Err((finished, expected)));
            assert_eq!(releases, reclaims);
            assert_eq!(
                output,
                if finished == 2 {
                    [1, 1, 0, 0]
                } else {
                    [1, 1, 1, 0]
                }
            );
        }
    }

    #[test]
    fn archive_reads_keep_retrying_interrupts_without_spending_the_reclaim() {
        let mut output = [0; 3];
        let mut steps = [
            Err(std::io::ErrorKind::Interrupted.into()),
            Ok(1),
            Err(std::io::Error::from_raw_os_error(ERROR_NO_SYSTEM_RESOURCES)),
            Err(std::io::ErrorKind::Interrupted.into()),
            Ok(2),
        ]
        .into_iter();
        let mut releases = 0;
        let result = read_exact_with(
            &mut output,
            0,
            |buffer, _| {
                let step: std::io::Result<usize> = steps.next().unwrap();
                step.inspect(|&this_step| buffer[..this_step].fill(4))
            },
            || releases += 1,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(output, [4, 4, 4]);
        assert_eq!(releases, 1);
        assert_eq!(
            read_exact_with(
                &mut output,
                u64::MAX,
                |_, _| unreachable!(),
                || unreachable!()
            ),
            Err((0, END_OF_FILE))
        );
    }

    #[test]
    fn explicit_staging_override_wins_over_the_ram_floor() {
        for ram in [None, Some(8), Some(16), Some(32)] {
            assert_eq!(effective_staging(STAGING, Some(16 << 20), ram), 16 << 20);
            assert_eq!(effective_staging(STAGING, Some(48 << 20), ram), 48 << 20);
            assert_eq!(effective_staging(STAGING, Some(512 << 20), ram), 512 << 20);
        }
    }

    /// A mip buffer's destination is written whole: what the request does
    /// not bring is zeros, whatever the buffer held before.
    #[test]
    fn the_rest_of_a_buffer_destination_is_zeroed() {
        let mut output = [0xA5u8; 16];
        zero_rest(&mut output, 10);
        assert_eq!(output[..10], [0xA5; 10]);
        assert_eq!(output[10..], [0; 6]);
        let mut full = [0xA5u8; 4];
        zero_rest(&mut full, 4);
        assert_eq!(full, [0xA5; 4]);
        zero_rest(&mut full, 9);
        assert_eq!(full, [0xA5; 4]);
    }

    /// The queue's table has spare slots past the 2020 ones, each its own
    /// logging stub, so a newer method never jumps past the table.
    #[test]
    fn the_queue_table_has_room_after_its_last_method() {
        let table = &QUEUE_VTABLE.0;
        assert!(table.len() >= 16, "{} slots", table.len());
        let spares = &table[12..];
        assert!(spares.iter().all(|this_spare| !this_spare.is_null()));
        for (index, this_spare) in spares.iter().enumerate() {
            assert!(
                !spares[..index].contains(this_spare),
                "spare slot {} repeats",
                12 + index
            );
        }
    }

    #[test]
    fn the_staging_gate_charges_plain_files_and_the_overlapping_decode_buffers() {
        let request = Request {
            options: 0,
            destination: ptr::null_mut(),
            _page_offset: 0,
            destination_size: 64 << 20,
            source: ptr::null(),
            offset: 0,
            source_size: 8 << 20,
            intermediate_size: 24 << 20,
            tag: 0,
            name: ptr::null(),
        };
        let size = |options| staging_bytes(&Request { options, ..request });
        assert_eq!(size(0) * 4, STAGING);
        assert_eq!(size(MEMORY_SOURCE), 0);
        assert_eq!(size(ZLIB), 8 << 20);
        assert_eq!(size(ZLIB | 2), STAGING);
        assert_eq!(size(MEMORY_SOURCE | ZLIB | 2), 24 << 20);
    }

    #[test]
    fn bulk_priority_hint_has_an_aligned_four_byte_payload() {
        let hint = AlignedHint(FILE_IO_PRIORITY_HINT_INFO {
            PriorityHint: IoPriorityHintLow,
        });
        assert_eq!(align_of::<AlignedHint>(), 8);
        assert_eq!(size_of::<AlignedHint>(), 8);
        assert_eq!((&raw const hint.0).addr() % 8, 0);
        assert_eq!(size_of::<FILE_IO_PRIORITY_HINT_INFO>(), 4);
    }

    #[test]
    fn bulk_priority_defaults_on_only_on_native_windows() {
        assert!(low_io_priority(None, false));
        assert!(low_io_priority(Some("1"), false));
        for off in ["0", "off", " OFF "] {
            assert!(!low_io_priority(Some(off), false));
        }
        assert!(!low_io_priority(None, true));
        assert!(!low_io_priority(Some("1"), true));
    }

    #[test]
    #[ignore = "run only under Wine"]
    fn wine_disables_bulk_priority() {
        assert!(on_wine());
        assert!(!low_io_priority_enabled());
    }

    #[test]
    fn native_windows_accepts_the_bulk_priority_hint() {
        if !low_io_priority_enabled() {
            return; // Wine or explicit opt-out
        }
        let file_path =
            std::env::temp_dir().join(format!("velo-dstorage-native-{}", std::process::id()));
        std::fs::write(&file_path, b"abcdef").unwrap();
        let current_state = File::new(std::fs::File::open(&file_path).unwrap(), Some(false), None);
        let reader = current_state
            .reader_with_hint(|file| {
                // Production tolerates rejection. Exercise the real ABI here.
                set_low_io_priority(file).unwrap();
                Ok(())
            })
            .unwrap();
        let mut raw_bytes = [0; 3];
        assert_eq!(read_exact_at(&reader, &mut raw_bytes, 2), Ok(()));
        assert_eq!(&raw_bytes, b"cde");
        drop(reader);
        drop(current_state);
        std::fs::remove_file(file_path).unwrap();
    }

    #[test]
    fn rejected_priority_still_pools_a_readable_handle() {
        let file_path =
            std::env::temp_dir().join(format!("velo-dstorage-priority-{}", std::process::id()));
        std::fs::write(&file_path, b"abcdef").unwrap();
        let current_state = File::new(std::fs::File::open(&file_path).unwrap(), Some(false), None);
        let mut hinted = None;
        let reader = current_state
            .reader_with_hint(|file| {
                hinted = Some(file.as_raw_handle());
                Err(std::io::Error::from_raw_os_error(87)) // ERROR_INVALID_PARAMETER
            })
            .unwrap();
        assert_eq!(hinted, Some(reader.as_raw_handle()));
        assert_ne!(reader.as_raw_handle(), current_state.file.as_raw_handle());
        current_state.readers.lock().unwrap().push(reader);
        let reused = current_state
            .reader_with_hint(|_| panic!("hinted a pooled reader twice"))
            .unwrap();
        assert_eq!(hinted, Some(reused.as_raw_handle()));
        let mut raw_bytes = [0; 3];
        assert_eq!(read_exact_at(&reused, &mut raw_bytes, 2), Ok(()));
        assert_eq!(&raw_bytes, b"cde");
        assert_eq!(
            read_exact_at(&current_state.file, &mut raw_bytes, 1),
            Ok(())
        );
        assert_eq!(&raw_bytes, b"bcd");
        drop(reused);
        drop(current_state);
        std::fs::remove_file(file_path).unwrap();
    }

    /// Workers reading one file at once each read through a handle of
    /// their own, which is kept for the next read.
    #[test]
    fn concurrent_reads_of_a_file_take_handles_of_their_own() {
        let file_path =
            std::env::temp_dir().join(format!("velo-dstorage-readers-{}", std::process::id()));
        let raw_bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&file_path, &raw_bytes).unwrap();
        let current_state = File {
            generation: 0,
            file: std::fs::File::open(&file_path).unwrap(),
            readers: Mutex::new(Vec::new()),
            no_readers: AtomicBool::new(false),
            id: None,
            nvtex: None,
            length: OnceLock::new(),
        };
        let (mut left, mut right) = (
            current_state.reader().unwrap(),
            current_state.reader().unwrap(),
        );
        let handles = [
            current_state.file.as_raw_handle(),
            left.as_raw_handle(),
            right.as_raw_handle(),
        ];
        assert!(handles[0] != handles[1] && handles[0] != handles[2] && handles[1] != handles[2]);
        // Each its own file object (a duplicated handle would share one, and
        // its reads would still wait for each other): positions are apart.
        use std::io::Seek;
        left.seek(std::io::SeekFrom::Start(9)).unwrap();
        assert_eq!(right.stream_position().unwrap(), 0);
        current_state.readers.lock().unwrap().extend([left, right]);

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), current_state);
        let request = Request {
            options: 0,
            destination: ptr::null_mut(),
            _page_offset: 0,
            destination_size: 16,
            source: file.cast_const(),
            offset: 40,
            source_size: 16,
            intermediate_size: 0,
            tag: 0,
            name: ptr::null(),
        };
        let mut output = [0u8; 16];
        assert_eq!(read_from(&request, &mut output), Ok(()));
        assert_eq!(output[..], raw_bytes[40..56]);
        let mut past = [0u8; 32];
        assert_eq!(read_from(&request, &mut past), Err(END_OF_FILE));
        // SAFETY: created above and not shared.
        assert_eq!(
            unsafe { &*file.cast::<Instance<File>>() }
                .state
                .readers
                .lock()
                .unwrap()
                .len(),
            2
        );
        release::<File>(file.cast());
        std::fs::remove_file(&file_path).unwrap();
    }

    /// Only a drive known not to seek reads side by side: one that seeks,
    /// or one the host can't tell, keeps reading through its one handle.
    #[test]
    fn only_a_drive_known_not_to_seek_reads_side_by_side() {
        let file_path =
            std::env::temp_dir().join(format!("velo-dstorage-seeks-{}", std::process::id()));
        let raw_bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&file_path, &raw_bytes).unwrap();
        for (seeks, side_by_side) in [(Some(false), true), (Some(true), false), (None, false)] {
            let current_state = File::new(std::fs::File::open(&file_path).unwrap(), seeks, None);
            assert_eq!(current_state.reader().is_some(), side_by_side, "{seeks:?}");
            let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), current_state);
            let request = Request {
                options: 0,
                destination: ptr::null_mut(),
                _page_offset: 0,
                destination_size: 16,
                source: file.cast_const(),
                offset: 8,
                source_size: 16,
                intermediate_size: 0,
                tag: 0,
                name: ptr::null(),
            };
            let mut output = [0u8; 16];
            assert_eq!(read_from(&request, &mut output), Ok(()));
            assert_eq!(output[..], raw_bytes[8..24]);
            // A reopened handle is kept for the next read; none is opened otherwise.
            // SAFETY: created above and not shared.
            let retained = unsafe { &*file.cast::<Instance<File>>() }
                .state
                .readers
                .lock()
                .unwrap()
                .len();
            assert_eq!(retained, usize::from(side_by_side), "{seeks:?}");
            release::<File>(file.cast());
        }

        // The real query, through `open_file`: the file starts the way
        // `File::new` says for whatever this drive answers.
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = file_path.as_os_str().encode_wide().chain([0]).collect();
        let mut raw_value = ptr::null_mut();
        assert_eq!(
            open_file(ptr::null(), wide.as_ptr(), ptr::null(), &mut raw_value),
            0
        );
        // SAFETY: just created and not shared.
        let current_state = &unsafe { &*raw_value.cast::<Instance<File>>() }.state;
        assert_eq!(
            current_state.no_readers.load(Ordering::Relaxed),
            seek_penalty(&current_state.file) != Some(false)
        );
        release::<File>(raw_value.cast());
        std::fs::remove_file(&file_path).unwrap();
    }

    /// A file the host refuses to reopen (here: held without sharing)
    /// stops trying and reads through its own handle, to the end and past.
    #[test]
    fn a_file_that_cannot_be_reopened_reads_through_its_own_handle() {
        use std::os::windows::fs::OpenOptionsExt;
        let file_path =
            std::env::temp_dir().join(format!("velo-dstorage-unshared-{}", std::process::id()));
        let raw_bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&file_path, &raw_bytes).unwrap();
        let current_state = File {
            generation: 0,
            file: std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&file_path)
                .unwrap(),
            readers: Mutex::new(Vec::new()),
            no_readers: AtomicBool::new(false),
            id: None,
            nvtex: None,
            length: OnceLock::new(),
        };
        assert!(current_state.reader().is_none());
        assert!(current_state.no_readers.load(Ordering::Relaxed));

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), current_state);
        let request = |displacement| Request {
            options: 0,
            destination: ptr::null_mut(),
            _page_offset: 0,
            destination_size: 16,
            source: file.cast_const(),
            offset: displacement,
            source_size: 16,
            intermediate_size: 0,
            tag: 0,
            name: ptr::null(),
        };
        for _ in 0..2 {
            let mut output = [0u8; 16];
            assert_eq!(read_from(&request(48), &mut output), Ok(()));
            assert_eq!(output[..], raw_bytes[48..64]);
            assert_eq!(read_from(&request(56), &mut output), Err(END_OF_FILE));
        }
        // SAFETY: created above and not shared.
        assert!(
            unsafe { &*file.cast::<Instance<File>>() }
                .state
                .readers
                .lock()
                .unwrap()
                .is_empty()
        );
        release::<File>(file.cast());
        std::fs::remove_file(&file_path).unwrap();
    }

    fn queue_for_test() -> *mut Instance<Queue> {
        let descriptor = QueueDesc {
            source_type: 0,
            capacity: 8,
            priority: 0,
            name: ptr::null(),
            unknown: 1,
        };
        let mut raw_value = ptr::null_mut();
        assert_eq!(
            create_queue(ptr::null(), &descriptor, ptr::null(), &mut raw_value),
            S_OK
        );
        raw_value.cast()
    }

    #[test]
    fn empty_submit_wakes_only_with_the_optimization_disabled() {
        for (value, on) in [
            (None, true),
            (Some("1"), true),
            (Some("0"), false),
            (Some(" OFF "), false),
        ] {
            assert_eq!(enabled(value), on);
            assert_eq!(wake_on_submit(0, on), !on);
            assert!(wake_on_submit(1, on));
        }
    }

    #[test]
    fn empty_probe_bypasses_lanes_only_after_the_last_destination_leaves() {
        let lanes = test_lanes(STAGING);
        let scheduler = Scheduler {
            active_destinations: lanes.destinations.active.clone(),
            lanes: Mutex::new(lanes),
            work: Condvar::new(),
            finished: Condvar::new(),
        };
        let destination = Some((0x1000, 32));
        let probe = || scheduler.destination_in_flight(0x101f, 1, true);
        {
            let mut lanes = scheduler.lock();
            lanes.destinations.add(None);
            assert!(!probe()); // would deadlock if the empty path locked lanes
            lanes.destinations.add(destination);
            lanes.destinations.add(destination);
        }
        std::thread::scope(|s| {
            s.spawn(|| {
                assert!(probe());
                assert!(!scheduler.destination_in_flight(0x1020, 1, true));
                scheduler.lock().destinations.remove(destination);
            });
        });
        assert!(probe());
        assert!(scheduler.destination_in_flight(0x101f, 1, false));
        let mut lanes = scheduler.lock();
        lanes.destinations.remove(destination);
        assert!(!probe());
    }

    #[test]
    fn cancelling_a_queue_leaves_an_overlapping_running_read_protected() {
        let (left, right) = (queue_for_test(), queue_for_test());
        let mut raw_bytes = [0u8; 96];
        let source = [1u8; 32];
        let location = raw_bytes.as_ptr() as usize;
        let raw_request = RawRequest {
            options: MEMORY_SOURCE,
            destination: raw_bytes.as_mut_ptr().cast(),
            _page_offset: 0,
            destination_size: 32,
            source: source.as_ptr().cast(),
            offset: 0,
            source_size: 32,
            intermediate_size: 0,
            tag: 0,
            name: ptr::null(),
        };
        enqueue_request(left, &raw_request);
        enqueue_request(right, &raw_request);
        enqueue_request(
            right,
            &RawRequest {
                destination: raw_bytes[64..].as_mut_ptr().cast(),
                ..raw_request
            },
        );
        assert!(destination_in_flight(location + 64, 32));

        let scheduler = scheduler().unwrap();
        let task = {
            let mut lanes = scheduler.lock();
            // SAFETY: the test holds its newly created queue until `release`.
            let identifier = unsafe { (*left).state.id };
            lanes.submit(identifier);
            assert!(lanes.destinations.meets(location, 32));
            let task = lanes.start().expect("the submitted read");
            assert_eq!(task.lane, identifier);
            task
        };
        close(right);
        assert!(!destination_in_flight(location + 64, 32));
        assert!(destination_in_flight(location + 31, 1));
        scheduler.lock().finish(&task, Err(E_INVALIDARG));
        assert!(!destination_in_flight(location, 32));
        release(left);
        release(right);
    }

    #[test]
    #[inline(never)]
    fn dstorage_default_workers_require_both_cpu_and_ram_headroom() {
        assert_eq!(dstorage_workers_for(Some(24 * 1024), 16, None, None), 6);
        assert_eq!(dstorage_workers_for(Some(64 * 1024), 32, None, None), 6);
        assert_eq!(dstorage_workers_for(Some(24 * 1024), 15, None, None), 4);
        assert_eq!(dstorage_workers_for(Some(24 * 1024 - 1), 16, None, None), 4);
        assert_eq!(dstorage_workers_for(None, 32, None, None), 4);
        assert_eq!(dstorage_workers_for(Some(16 * 1024), 2, None, None), 2);
        assert_eq!(dstorage_workers_for(Some(16 * 1024), 0, None, None), 1);
    }

    #[test]
    #[inline(never)]
    fn dstorage_retained_scratch_is_bounded_at_both_default_worker_counts() {
        const MIB: usize = 1 << 20;
        let per_worker = SCRATCH_MOST + SCRATCH_SPARE_MOST * (SCRATCH_KEPT - 1);
        for (ram, processors, expected_workers, expected_mib) in [
            (24 * 1024 - 1, 16, 4, 36),
            (24 * 1024, 15, 4, 36),
            (24 * 1024, 16, 6, 54),
            (32 * 1024, 32, 6, 54),
        ] {
            let workers = dstorage_workers_for(Some(ram), processors, None, None);
            assert_eq!(workers, expected_workers);
            assert_eq!(workers * per_worker, expected_mib * MIB);
            assert!(workers * per_worker <= workers * 16 * MIB);
        }
    }

    #[test]
    #[inline(never)]
    fn dstorage_worker_override_keeps_precedence_and_clamping() {
        assert_eq!(
            dstorage_workers_for(Some(16 * 1024), 4, Some(" 12 "), Some("8")),
            12
        );
        assert_eq!(dstorage_workers_for(Some(16 * 1024), 4, None, Some("8")), 8);
        assert_eq!(
            dstorage_workers_for(Some(24 * 1024), 16, Some("bad"), Some("8")),
            6
        );
        assert_eq!(dstorage_workers_for(None, 1, Some("0"), None), 1);
        assert_eq!(dstorage_workers_for(None, 1, Some("256"), None), 64);
    }

    #[test]
    #[inline(never)]
    fn dstorage_mip_normal_priority_defaults_on_and_can_be_disabled() {
        assert!(enabled(None));
        assert!(enabled(Some("1")));
        assert!(!enabled(Some("0")));
        assert!(!enabled(Some(" OFF ")));
    }

    fn test_lanes(staging: u64) -> Lanes {
        Lanes {
            lanes: store::FastMap::default(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            blocked: None,
            clock: [0; PRIORITY_CLASSES],
            now: 0,
            lane_now: [0; PRIORITY_CLASSES],
        }
    }

    fn test_req(source_size: u32, options: u64) -> Request {
        Request {
            options,
            destination: ptr::null_mut(),
            _page_offset: 0,
            destination_size: source_size,
            source: ptr::null(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: ptr::null(),
        }
    }

    fn push_read(lanes: &mut Lanes, identifier: u64, source_size: u32) {
        lanes
            .lanes
            .get_mut(&identifier)
            .unwrap()
            .unsubmitted
            .push(Command::Read(
                QueuedRequest::new(test_req(source_size, 0)),
                None,
            ));
        lanes.submit(identifier);
    }

    #[test]
    fn queue_priority_preserves_all_four_console_classes() {
        let classes = [-1, 0, 1, 2].map(|priority| Lane::new(priority, 8).class);
        assert_eq!(classes, [0, 1, 2, 3]);
        assert_eq!(Lane::new(i8::MIN, 8).class, 0);
        assert_eq!(Lane::new(i8::MAX, 8).class, 3);
    }

    #[test]
    fn realtime_lane_has_its_own_virtual_clock_after_high_starts() {
        let mut lanes = test_lanes(32 << 20);
        lanes.lanes.insert(1, Lane::new(1, 8));
        lanes.lanes.insert(2, Lane::new(1, 8));
        lanes.lanes.insert(3, Lane::new(2, 8));
        push_read(&mut lanes, 1, 1 << 20);
        push_read(&mut lanes, 2, 1 << 20);
        push_read(&mut lanes, 3, 1 << 20);

        let high = lanes.start().expect("high-priority request starts");
        assert_eq!(high.lane, 1);
        lanes.finish(&high, Ok(()));

        let realtime = lanes.start().expect("real-time request starts next");
        assert_eq!(realtime.lane, 3);
        lanes.finish(&realtime, Ok(()));
    }

    #[test]
    fn start_bypasses_head_of_line_blocking_across_lanes_and_allows_first_large_request() {
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 8));
        lanes.lanes.insert(2, Lane::new(0, 8));

        // First large request (> staging) is still allowed when staged == 0.
        push_read(&mut lanes, 1, 20 << 20);
        let mut large = lanes.start().expect("first large request allowed");
        assert_eq!(large.lane, 1);
        assert_eq!(lanes.staged, 20 << 20);
        lanes.release_staging(&mut large);
        assert_eq!(lanes.staged, 0);
        assert_eq!(large.staging, 0);
        lanes.finish(&large, Ok(()));
        assert_eq!(lanes.staged, 0);

        // Hold 10 MiB in flight; high-priority lane 1 wants 12 MiB (doesn't fit),
        // normal-priority lane 2 wants 4 MiB (fits) -> lane 2 starts instead of HoL blocking.
        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB request fits");
        assert_eq!(lanes.staged, 10 << 20);

        push_read(&mut lanes, 1, 12 << 20);
        push_read(&mut lanes, 2, 4 << 20);

        let small = lanes.start().expect("smaller lane 2 request bypasses HoL");
        assert_eq!(small.lane, 2);
        assert_eq!(lanes.staged, 14 << 20);
        assert!(!lanes.starved);

        // Now only lane 1's 12 MiB remains and doesn't fit -> starved.
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&hold, Ok(()));
        lanes.finish(&small, Ok(()));
        assert_eq!(lanes.staged, 0);
        let now_fits = lanes.start().expect("lane 1 fits once staging freed");
        assert_eq!(now_fits.lane, 1);
        lanes.finish(&now_fits, Ok(()));
    }

    #[test]
    fn start_prevents_hol_starvation_under_sustained_small_requests() {
        // 1. Sustained stream of small requests while a holding job keeps staging > 0.
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB hold starts");
        assert_eq!(lanes.staged, 10 << 20);

        push_read(&mut lanes, 1, 12 << 20);
        for _ in 0..8 {
            push_read(&mut lanes, 2, 2 << 20);
        }

        let mut bypasses = 0usize;
        for _ in 0..(MAX_HOL_BYPASS + 4) {
            if let Some(task) = lanes.start() {
                assert_eq!(task.lane, 2, "only small fitting requests may bypass hold");
                bypasses += 1;
                lanes.finish(&task, Ok(()));
                push_read(&mut lanes, 2, 2 << 20);
            } else {
                assert!(lanes.starved);
                break;
            }
        }
        assert_eq!(bypasses, MAX_HOL_BYPASS);

        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 0);
        let large = lanes
            .start()
            .expect("blocked large winner starts immediately after drain");
        assert_eq!(large.lane, 1);
        assert_eq!(large.staging, 12 << 20);
        lanes.finish(&large, Ok(()));

        // 2. Partial drain where hold finishes while a 6 MiB bypass stays in flight:
        //    subsequent 6 MiB requests cannot keep staged >= 6 MiB forever.
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 8 << 20);
        let hold = lanes.start().expect("8 MiB hold starts");
        push_read(&mut lanes, 1, 12 << 20);
        push_read(&mut lanes, 2, 6 << 20);
        push_read(&mut lanes, 2, 6 << 20);

        let mut in_flight = lanes.start().expect("first 6 MiB bypasses hold");
        assert_eq!(in_flight.lane, 2);
        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 6 << 20);

        let mut total_bypasses = 1usize;
        for _ in 0..MAX_HOL_BYPASS {
            push_read(&mut lanes, 2, 6 << 20);
            if let Some(following) = lanes.start() {
                assert_eq!(following.lane, 2);
                total_bypasses += 1;
                lanes.finish(&in_flight, Ok(()));
                in_flight = following;
            } else {
                assert!(lanes.starved);
                break;
            }
        }
        assert_eq!(total_bypasses, MAX_HOL_BYPASS);
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&in_flight, Ok(()));
        assert_eq!(lanes.staged, 0);
        let large = lanes
            .start()
            .expect("12 MiB winner starts once remaining bypass drains");
        assert_eq!(large.lane, 1);
        lanes.finish(&large, Ok(()));

        // 3. Oversized winner (> staging) still starts at staged == 0 even with small stream.
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB hold starts");
        push_read(&mut lanes, 1, 20 << 20);
        for _ in 0..8 {
            push_read(&mut lanes, 2, 2 << 20);
        }

        for _ in 0..MAX_HOL_BYPASS {
            let task = lanes.start().expect("bypass within budget");
            assert_eq!(task.lane, 2);
            lanes.finish(&task, Ok(()));
            push_read(&mut lanes, 2, 2 << 20);
        }
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 0);
        let oversized = lanes
            .start()
            .expect("oversized request starts when staged == 0");
        assert_eq!(oversized.lane, 1);
        assert_eq!(lanes.staged, 20 << 20);
        lanes.finish(&oversized, Ok(()));

        let resumed = lanes
            .start()
            .expect("small stream resumes once oversized finishes");
        assert_eq!(resumed.lane, 2);
        lanes.finish(&resumed, Ok(()));
    }

    fn mip_handle_with_buffer(len: u64) -> (u64, *mut u8) {
        let raw_handle = mips::hand_out(&Range {
            kind: Kind::Whole,
            texinfo: 0x1000,
            class: 0,
            desc: [0; 14],
            first: 0,
            size: len,
            cpu_read: true,
            shifted: false,
            content: None,
        });
        let ptr = mips::read_into(raw_handle, 0, len);
        mips::issued(raw_handle);
        assert!(mips::reads_pending(raw_handle));
        assert!(matches!(
            velo_gpu::mips::destination(ptr as usize, len as usize),
            Destination::Buffer(_)
        ));
        (raw_handle, ptr)
    }

    #[test]
    fn close_lane_releases_unsubmitted_mip_destinations() {
        let queue_for_test_result = queue_for_test();
        let (raw_handle, ptr) = mip_handle_with_buffer(64);
        let request = RawRequest {
            options: MEMORY_SOURCE,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: ptr::null(),
            offset: 0,
            source_size: 64,
            intermediate_size: 0,
            tag: 0,
            name: ptr::null(),
        };
        enqueue_request(queue_for_test_result, &request);
        close(queue_for_test_result);

        assert!(
            !mips::reads_pending(raw_handle),
            "closing a queue with an unsubmitted mip read must land it failed"
        );
        assert!(
            matches!(
                velo_gpu::mips::destination(ptr as usize, 64),
                Destination::Title
            ),
            "transient mip buffer must be removed after unsubmitted read is dropped"
        );
        mips::release(raw_handle);
        release(queue_for_test_result);
    }

    #[test]
    fn close_lane_releases_submitted_unstarted_mip_destinations() {
        let queue_for_test_result = queue_for_test();
        let (raw_handle, ptr) = mip_handle_with_buffer(64);
        let scheduler = scheduler().unwrap();

        // Reserve 1 byte of staging while submitting a read whose staging size
        // equals `lanes.staging`, so workers cannot start it before `close(q)`
        // drains `lane.reads` (without blocking other tests' 0-staging reads).
        let source_size = {
            let mut lanes = scheduler.lock();
            lanes.staged += 1;
            u32::try_from(lanes.staging.max(1)).unwrap_or(u32::MAX)
        };

        let request = RawRequest {
            options: 0,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: ptr::null(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: ptr::null(),
        };
        enqueue_request(queue_for_test_result, &request);
        {
            let mut lanes = scheduler.lock();
            // SAFETY: test holds `q` until `release(q)`.
            let q_id = unsafe { (*queue_for_test_result).state.id };
            lanes.submit(q_id);
            assert_eq!(lanes.lanes[&q_id].reads.len(), 1);
        }

        close(queue_for_test_result);
        {
            let mut lanes = scheduler.lock();
            lanes.staged -= 1;
            scheduler.work.notify_all();
        }

        assert!(
            !mips::reads_pending(raw_handle),
            "closing a queue with a submitted unstarted mip read must land it failed"
        );
        assert!(
            matches!(
                velo_gpu::mips::destination(ptr as usize, 64),
                Destination::Title
            ),
            "transient mip buffer must be removed after queued read is dropped"
        );
        mips::release(raw_handle);
        release(queue_for_test_result);
    }

    #[test]
    fn enqueue_on_closed_queue_releases_mip_destination() {
        let queue_for_test_result = queue_for_test();
        close(queue_for_test_result);

        let (raw_handle, ptr) = mip_handle_with_buffer(64);
        let request = RawRequest {
            options: MEMORY_SOURCE,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: ptr::null(),
            offset: 0,
            source_size: 64,
            intermediate_size: 0,
            tag: 0,
            name: ptr::null(),
        };
        enqueue_request(queue_for_test_result, &request);

        assert!(
            !mips::reads_pending(raw_handle),
            "enqueueing onto an already-closed queue must land the mip destination failed"
        );
        assert!(
            matches!(
                velo_gpu::mips::destination(ptr as usize, 64),
                Destination::Title
            ),
            "transient mip buffer must be removed when enqueue drops a read on a closed queue"
        );
        mips::release(raw_handle);
        release(queue_for_test_result);
    }

    #[test]
    fn nvtex_intercept_default_off_and_dstorage_encoding_mapping() {
        use velo_gpu::nvtex_store::InputEncoding;

        assert!(!velo_gpu::nvtex_store::is_active());
        assert_eq!(
            InputEncoding::from_dstorage_options(false, 0),
            Some(InputEncoding::RawTiled)
        );
        assert_eq!(
            InputEncoding::from_dstorage_options(true, 0),
            Some(InputEncoding::ZlibTiled)
        );
        assert_eq!(
            InputEncoding::from_dstorage_options(false, 4),
            Some(InputEncoding::Bcpack)
        );
        assert_eq!(
            InputEncoding::from_dstorage_options(true, 7),
            Some(InputEncoding::ZlibBcpack)
        );
        assert_eq!(InputEncoding::from_dstorage_options(false, 8), None);

        let (raw_handle, pointer) = mip_handle_with_buffer(64);
        let Destination::Buffer(hold) = mips::destination(pointer as usize, 64) else {
            panic!("expected Destination::Buffer");
        };
        let request = Request {
            options: MEMORY_SOURCE,
            destination: pointer.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: ptr::null(),
            offset: 0,
            source_size: 64,
            intermediate_size: 0,
            tag: 0,
            name: ptr::null(),
        };
        assert!(!try_nvtex_intercept(&request, &hold));
        mips::landed(Destination::Buffer(hold), false);
        mips::release(raw_handle);
    }
}
