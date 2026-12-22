//! Reverse VA pinning (`VELO_REVERSE_VA_PIN=1`, off by default): GPU memory first, then the CPU range at its
//! GPU virtual address, so a title pointer and the GPU address are one number (`K = 0`) with no host RAM behind GPU-only memory.

use crate::gut_uma;
use crate::uma_harvest;
use std::cell::Cell;
use std::env;
use std::error;
use std::ffi::c_void;
use std::fmt;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicIsize, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE_D3D12_OPTIONS16, D3D12_FEATURE_DATA_D3D12_OPTIONS16,
    D3D12_FEATURE_DATA_GPU_VIRTUAL_ADDRESS_SUPPORT, D3D12_FEATURE_GPU_VIRTUAL_ADDRESS_SUPPORT,
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER, D3D12_HEAP_FLAGS,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_GPU_UPLOAD,
    D3D12_HEAP_TYPE_UPLOAD, D3D12_RANGE, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_FLAGS, D3D12_RESOURCE_STATE_COMMON,
    D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12Device, ID3D12Device3,
    ID3D12GraphicsCommandList, ID3D12Heap, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::core::Interface;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_FREE, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_NOACCESS,
    PAGE_READWRITE, UnmapViewOfFile, VirtualFree, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The granule of every pin: the Windows allocation granularity and the D3D12 placement alignment.
pub const ALIGN: u64 = 0x1_0000;
/// The end of the range `ADDRESS_32BIT` memory (`0x1e86440`, six sites) and the 32-bit table handles must stay under.
pub const LOW_4GIB: u64 = 1 << 32;
/// The end of the 40-bit GPU address space of GB202 (`MaxGPUVirtualAddressBitsPerProcess = 40`) and of the RT root caches.
pub const RT_VA_LIMIT: u64 = 1 << 40;
/// The largest direct shader UAV write allowed into a pinned write-back range (counters, fences, status words).
pub const SMALL_UAV_WRITE: u64 = 64 << 10;
const USER_VA_END: u64 = 0x7FFF_FFFF_0000;
const ATTEMPTS: usize = 8;
const MEM_WRITE_WATCH: u32 = 0x0020_0000;
const HARVEST_TAG: u32 = 0x0A11_0000;

static ON: OnceLock<bool> = OnceLock::new();
static KEEP_OUT: RwLock<Vec<(u64, u64)>> = RwLock::new(Vec::new());

fn switch(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes"))
}

/// Whether `VELO_REVERSE_VA_PIN` asked for reverse VA pinning (read once).
pub fn on() -> bool {
    gut_uma::on() || *ON.get_or_init(|| switch(env::var("VELO_REVERSE_VA_PIN").ok().as_deref()))
}

/// The CPU access a title allocation asks for, as `velo_recomp::mem` passes it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CpuAccessClass {
    GpuOnly,
    CpuWriteOnly,
    CpuRead,
    CpuReadWrite,
}

impl CpuAccessClass {
    /// The class of a `cpu_access` value: its low two bits, 0 GPU-only, 1 CPU-write, 2 CPU-read, 3 CPU read-write.
    pub fn of(cpu_access: u8) -> Self {
        match cpu_access & 3 {
            0 => Self::GpuOnly,
            1 => Self::CpuWriteOnly,
            2 => Self::CpuRead,
            _ => Self::CpuReadWrite,
        }
    }
}

/// What backs a pinned range.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backing {
    ReservedPin,
    CommittedPin,
    PinnedFileMapping,
    GpuUpload,
    Upload,
}

/// What the device offers the policy.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Caps {
    pub gpu_upload_heap: bool,
    pub va_bits_per_process: u32,
}

impl Caps {
    /// The device's `OPTIONS16.GPUUploadHeapSupported` and GPU address width; a feature it does not answer reads as absent.
    pub fn query(device: &ID3D12Device) -> Self {
        let mut options16 = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
        let upload = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS16,
                (&raw mut options16).cast(),
                size_of_val(&options16) as u32,
            )
        }
        .is_ok_and(|()| options16.GPUUploadHeapSupported.as_bool());
        let mut va = D3D12_FEATURE_DATA_GPU_VIRTUAL_ADDRESS_SUPPORT::default();
        let bit_pattern = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_GPU_VIRTUAL_ADDRESS_SUPPORT,
                (&raw mut va).cast(),
                size_of_val(&va) as u32,
            )
        }
        .map_or(0, |()| va.MaxGPUVirtualAddressBitsPerProcess);
        Self {
            gpu_upload_heap: upload,
            va_bits_per_process: bit_pattern,
        }
    }
}

/// One allocation asked of the pinning allocator.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Request {
    pub class: CpuAccessClass,
    pub size: u64,
    pub address_32bit: bool,
    pub require_k0: bool,
    pub reserved: bool,
    pub limit_40_bit: bool,
    pub above_4gib: bool,
}

impl Request {
    /// A request of `size` bytes for `class`, anywhere, `K = 0` where the class allows it, committed GPU memory.
    pub fn new(class: CpuAccessClass, size: u64) -> Self {
        Self {
            class,
            size,
            address_32bit: false,
            require_k0: false,
            reserved: false,
            limit_40_bit: false,
            above_4gib: false,
        }
    }
}

/// How a request is served.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Plan {
    pub backing: Backing,
    pub size: u64,
    pub k0: bool,
    pub low_4gib: bool,
    pub limit_40_bit: bool,
    pub above_4gib: bool,
}

/// Why an allocation or a pin failed.
#[derive(Debug)]
pub enum Error {
    Empty,
    TooLarge(u64),
    Unavailable(&'static str),
    Misaligned {
        at: u64,
        size: u64,
    },
    OutsideUserVa {
        at: u64,
        size: u64,
    },
    Collision {
        at: u64,
        error: u32,
    },
    Moved {
        at: u64,
        got: u64,
    },
    NotLow4GiB {
        at: u64,
        size: u64,
    },
    Below4GiB {
        at: u64,
        size: u64,
    },
    KeptOut {
        at: u64,
        size: u64,
    },
    Past40Bit {
        at: u64,
        size: u64,
    },
    MissingCrossAdapter,
    BulkUavWrite {
        bytes: u64,
    },
    OutOfRange {
        offset: u64,
        bytes: u64,
        size: u64,
    },
    Exhausted {
        attempts: usize,
        first: Option<Box<Error>>,
    },
    Win32 {
        call: &'static str,
        error: u32,
    },
    D3d(windows::core::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(formatter, "an empty allocation"),
            Self::TooLarge(size) => {
                write!(formatter, "{size:#x} bytes cannot be aligned to {ALIGN:#x}")
            }
            Self::Unavailable(name) => {
                write!(formatter, "{name} is not exported by kernelbase.dll")
            }
            Self::Misaligned { at: location, size } => write!(
                formatter,
                "[{location:#x}, +{size:#x}) is not {ALIGN:#x} aligned"
            ),
            Self::OutsideUserVa { at: location, size } => write!(
                formatter,
                "[{location:#x}, +{size:#x}) is outside the user address space"
            ),
            Self::Collision {
                at: location,
                error,
            } => write!(
                formatter,
                "the CPU range at {location:#x} is taken (error {error})"
            ),
            Self::Moved {
                at: location,
                got: actual,
            } => write!(
                formatter,
                "asked for {location:#x}, the system placed {actual:#x}"
            ),
            Self::NotLow4GiB { at: location, size } => {
                write!(formatter, "[{location:#x}, +{size:#x}) ends above 4 GiB")
            }
            Self::Below4GiB { at: location, size } => {
                write!(formatter, "[{location:#x}, +{size:#x}) starts below 4 GiB")
            }
            Self::KeptOut { at: location, size } => write!(
                formatter,
                "[{location:#x}, +{size:#x}) meets address space kept for 32-bit title memory"
            ),
            Self::Past40Bit { at: location, size } => {
                write!(formatter, "[{location:#x}, +{size:#x}) reaches past 2^40")
            }
            Self::MissingCrossAdapter => {
                write!(
                    formatter,
                    "a placed buffer on a SHARED_CROSS_ADAPTER heap needs D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER"
                )
            }
            Self::BulkUavWrite { bytes: raw_bytes } => write!(
                formatter,
                "a {raw_bytes:#x}-byte shader UAV write into L0 write-back memory runs at 0.11 GB/s on GB202; \
                 write DEFAULT memory and copy it (copy_from_default_to_pinned)"
            ),
            Self::OutOfRange {
                offset: displacement,
                bytes: raw_bytes,
                size,
            } => write!(
                formatter,
                "[{displacement:#x}, +{raw_bytes:#x}) is outside {size:#x} bytes"
            ),
            Self::Exhausted {
                attempts,
                first: None,
            } => write!(
                formatter,
                "no GPU address of {attempts} pinned at its CPU address"
            ),
            Self::Exhausted {
                attempts,
                first: Some(first),
            } => {
                write!(
                    formatter,
                    "no GPU address of {attempts} pinned at its CPU address; the first refused: {first}"
                )
            }
            Self::Win32 { call, error } => write!(formatter, "{call} failed (error {error})"),
            Self::D3d(d3d) => write!(formatter, "D3D12: {d3d}"),
        }
    }
}

impl error::Error for Error {}

impl From<windows::core::Error> for Error {
    fn from(error: windows::core::Error) -> Self {
        Self::D3d(error)
    }
}

fn align_up(size: u64) -> Result<u64, Error> {
    if size == 0 {
        return Err(Error::Empty);
    }
    size.checked_add(ALIGN - 1)
        .map(|item| item & !(ALIGN - 1))
        .ok_or(Error::TooLarge(size))
}

/// The backing, aligned size and address promises for `request` on a device with `caps`.
pub fn plan(request: &Request, capabilities: Caps) -> Result<Plan, Error> {
    let size = align_up(request.size)?;
    if request.address_32bit && size > LOW_4GIB {
        return Err(Error::NotLow4GiB { at: 0, size });
    }
    let backing = match request.class {
        CpuAccessClass::GpuOnly if request.reserved => Backing::ReservedPin,
        CpuAccessClass::GpuOnly => Backing::CommittedPin,
        CpuAccessClass::CpuRead | CpuAccessClass::CpuReadWrite => Backing::PinnedFileMapping,
        CpuAccessClass::CpuWriteOnly if request.require_k0 || request.address_32bit => {
            Backing::PinnedFileMapping
        }
        CpuAccessClass::CpuWriteOnly if capabilities.gpu_upload_heap => Backing::GpuUpload,
        CpuAccessClass::CpuWriteOnly => Backing::Upload,
    };
    let k0 = !matches!(backing, Backing::GpuUpload | Backing::Upload);
    Ok(Plan {
        backing,
        size,
        k0,
        low_4gib: request.address_32bit,
        limit_40_bit: request.limit_40_bit,
        above_4gib: request.above_4gib && !request.address_32bit,
    })
}

/// Whether `[at, at + size)` lies wholly below 4 GiB; GB202 hands the first small allocations after device creation `0x0F400000`.
pub fn fits_low_4gib(location: u64, size: u64) -> bool {
    location
        .checked_add(size)
        .is_some_and(|finish| finish <= LOW_4GIB)
}

/// Keeps every pin but `ADDRESS_32BIT` memory out of `[at, at + len)`, address space promised to the title's 32-bit memory.
pub fn keep_out(location: u64, length: u64) {
    KEEP_OUT
        .write()
        .unwrap_or_else(|error| error.into_inner())
        .push((location, length));
}

fn kept_out() -> Vec<(u64, u64)> {
    KEEP_OUT
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

fn meets(location: u64, size: u64, windows: &[(u64, u64)]) -> bool {
    windows.iter().any(|&(begin, length)| {
        location < begin.saturating_add(length) && begin < location.saturating_add(size)
    })
}

fn placement(at: u64, plan: &Plan, windows: &[(u64, u64)]) -> Result<(), Error> {
    pin_shape(at, plan.size)?;
    if plan.low_4gib && !fits_low_4gib(at, plan.size) {
        return Err(Error::NotLow4GiB {
            at,
            size: plan.size,
        });
    }
    if plan.above_4gib && at < LOW_4GIB {
        return Err(Error::Below4GiB {
            at,
            size: plan.size,
        });
    }
    if !plan.low_4gib && meets(at, plan.size, windows) {
        return Err(Error::KeptOut {
            at,
            size: plan.size,
        });
    }
    if at + plan.size > RT_VA_LIMIT {
        if plan.limit_40_bit {
            return Err(Error::Past40Bit {
                at,
                size: plan.size,
            });
        }
        tracing::warn!(
            "reverse va: [{at:#x}, +{:#x}) reaches past 2^40, beyond the 40-bit RT root caches",
            plan.size
        );
    }
    Ok(())
}

fn pin_shape(location: u64, size: u64) -> Result<(), Error> {
    if location == 0 || size == 0 || location % ALIGN != 0 || size % ALIGN != 0 {
        return Err(Error::Misaligned { at: location, size });
    }
    match location.checked_add(size) {
        Some(finish) if finish <= USER_VA_END => Ok(()),
        _ => Err(Error::OutsideUserVa { at: location, size }),
    }
}

/// The placed buffer description for a heap opened from a file mapping: a heap with `SHARED_CROSS_ADAPTER` (GB202 opens them
/// as `0x421`) takes only a resource with `ALLOW_CROSS_ADAPTER`, else `CreatePlacedResource` fails with `E_INVALIDARG`.
pub fn file_mapping_placed_desc(
    heap_flags: D3D12_HEAP_FLAGS,
    size: u64,
    flag_bits: D3D12_RESOURCE_FLAGS,
) -> Result<D3D12_RESOURCE_DESC, Error> {
    if shared_across_adapters(heap_flags)
        && flag_bits.0 & D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER.0 == 0
    {
        return Err(Error::MissingCrossAdapter);
    }
    Ok(buffer_desc(size, flag_bits))
}

fn shared_across_adapters(heap_flags: D3D12_HEAP_FLAGS) -> bool {
    heap_flags.0 & D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER.0 != 0
}

fn file_mapping_buffer_flags(heap_flags: D3D12_HEAP_FLAGS) -> D3D12_RESOURCE_FLAGS {
    let crossing = if shared_across_adapters(heap_flags) {
        D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER.0
    } else {
        0
    };
    D3D12_RESOURCE_FLAGS(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 | crossing)
}

fn buffer_desc(size: u64, flag_bits: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flag_bits,
    }
}

/// Whether a shader may write `bytes` straight into a pinned write-back range: only small status words; bulk output goes
/// through [`copy_from_default_to_pinned`].
pub fn direct_uav_write(raw_bytes: u64) -> Result<(), Error> {
    if raw_bytes > SMALL_UAV_WRITE {
        Err(Error::BulkUavWrite { bytes: raw_bytes })
    } else {
        Ok(())
    }
}

fn within(displacement: u64, raw_bytes: u64, size: u64) -> Result<(), Error> {
    match displacement.checked_add(raw_bytes) {
        Some(finish) if finish <= size => Ok(()),
        _ => Err(Error::OutOfRange {
            offset: displacement,
            bytes: raw_bytes,
            size,
        }),
    }
}

type VirtualAlloc2Fn = unsafe extern "system" fn(
    HANDLE,
    *const c_void,
    usize,
    u32,
    u32,
    *mut c_void,
    u32,
) -> *mut c_void;
type MapViewOfFile3Fn = unsafe extern "system" fn(
    HANDLE,
    HANDLE,
    *const c_void,
    u64,
    usize,
    u32,
    u32,
    *mut c_void,
    u32,
) -> *mut c_void;

#[derive(Clone, Copy)]
struct Kernelbase {
    virtual_alloc2: Option<VirtualAlloc2Fn>,
    map_view_of_file3: Option<MapViewOfFile3Fn>,
}

fn kernelbase() -> &'static Kernelbase {
    static K: OnceLock<Kernelbase> = OnceLock::new();
    K.get_or_init(|| {
        let name: Vec<u16> = "kernelbase.dll\0".encode_utf16().collect();
        let mut module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if module.is_null() {
            module = unsafe { LoadLibraryW(name.as_ptr()) };
        }
        if module.is_null() {
            return Kernelbase {
                virtual_alloc2: None,
                map_view_of_file3: None,
            };
        }
        let find = |symbol: &[u8]| unsafe { GetProcAddress(module, symbol.as_ptr()) };
        Kernelbase {
            virtual_alloc2: find(b"VirtualAlloc2\0").map(|item| unsafe {
                mem::transmute::<unsafe extern "system" fn() -> isize, VirtualAlloc2Fn>(item)
            }),
            map_view_of_file3: find(b"MapViewOfFile3\0").map(|item| unsafe {
                mem::transmute::<unsafe extern "system" fn() -> isize, MapViewOfFile3Fn>(item)
            }),
        }
    })
}

/// Which of the two placement calls this system exports (Windows 10 1803 and later, and Wine, export both).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Support {
    pub virtual_alloc2: bool,
    pub map_view_of_file3: bool,
}

/// What `kernelbase.dll` exports here (looked up once).
pub fn support() -> Support {
    let kernelbase_result = kernelbase();
    Support {
        virtual_alloc2: kernelbase_result.virtual_alloc2.is_some(),
        map_view_of_file3: kernelbase_result.map_view_of_file3.is_some(),
    }
}

const RESERVATIONS: usize = 0;
const SECTIONS: usize = 1;
const VIEWS: usize = 2;
static LIVE: [AtomicIsize; 3] = [const { AtomicIsize::new(0) }; 3];

/// Reservations, sections and views this module holds now.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Live {
    pub reservations: isize,
    pub sections: isize,
    pub views: isize,
}

/// What this module holds now; every one goes back on drop.
pub fn live() -> Live {
    Live {
        reservations: LIVE[RESERVATIONS].load(Relaxed),
        sections: LIVE[SECTIONS].load(Relaxed),
        views: LIVE[VIEWS].load(Relaxed),
    }
}

/// A teardown step, in the order the owners take them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    UnregisterHarvest,
    UnmapView,
    ReleaseReservation,
    ReleaseResource,
    ReleaseHeap,
    CloseSection,
}

#[cfg(test)]
thread_local! {
    static STEPS: std::cell::RefCell<Vec<Step>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn step(this_step: Step) {
    STEPS.with(|v| v.borrow_mut().push(this_step));
}

#[cfg(not(test))]
fn step(_: Step) {}

fn place(location: u64, size: u64, category: u32) -> Result<(), Error> {
    pin_shape(location, size)?;
    let allocation = kernelbase()
        .virtual_alloc2
        .ok_or(Error::Unavailable("VirtualAlloc2"))?;
    let actual = unsafe {
        allocation(
            GetCurrentProcess(),
            location as *const c_void,
            size as usize,
            category,
            PAGE_NOACCESS,
            ptr::null_mut(),
            0,
        )
    } as u64;
    if actual == location {
        LIVE[RESERVATIONS].fetch_add(1, Relaxed);
        return Ok(());
    }
    let error = unsafe { GetLastError() };
    if actual != 0 {
        unsafe { VirtualFree(actual as *mut c_void, 0, MEM_RELEASE) };
        return Err(Error::Moved {
            at: location,
            got: actual,
        });
    }
    Err(Error::Collision {
        at: location,
        error,
    })
}

fn release(location: u64) {
    if unsafe { VirtualFree(location as *mut c_void, 0, MEM_RELEASE) } != 0 {
        LIVE[RESERVATIONS].fetch_sub(1, Relaxed);
    }
}

/// `[at, at + size)` reserved `PAGE_NOACCESS` at exactly `at`, with no page committed.
#[derive(Debug)]
pub struct Reservation {
    at: u64,
    size: u64,
}

impl Reservation {
    /// Reserves `[at, at + size)` at exactly `at`; a range already taken is [`Error::Collision`].
    pub fn at(location: u64, size: u64) -> Result<Self, Error> {
        place(location, size, MEM_RESERVE)?;
        Ok(Self { at: location, size })
    }

    /// As [`Reservation::at`], write-watched: once the CPU commits and writes part of the range, [`crate::watch`] sees
    /// just the pages written.
    pub fn watched_at(location: u64, size: u64) -> Result<Self, Error> {
        place(location, size, MEM_RESERVE | MEM_WRITE_WATCH)?;
        Ok(Self { at: location, size })
    }

    /// The reserved range.
    pub fn range(&self) -> (u64, u64) {
        (self.at, self.size)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        release(self.at);
        step(Step::ReleaseReservation);
    }
}

/// An anonymous pagefile-backed section, the memory a pinned CPU-visible range shares with the GPU.
#[derive(Debug)]
pub struct Section {
    handle: HANDLE,
    size: u64,
}

unsafe impl Send for Section {}
unsafe impl Sync for Section {}

impl Section {
    /// A read-write section of `size` bytes.
    pub fn new(size: u64) -> Result<Self, Error> {
        Self::of_exactly(align_up(size)?)
    }

    fn of_exactly(size: u64) -> Result<Self, Error> {
        let raw_handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE,
                (size >> 32) as u32,
                size as u32,
                ptr::null(),
            )
        };
        if raw_handle.is_null() {
            return Err(Error::Win32 {
                call: "CreateFileMappingW",
                error: unsafe { GetLastError() },
            });
        }
        LIVE[SECTIONS].fetch_add(1, Relaxed);
        Ok(Self {
            handle: raw_handle,
            size,
        })
    }

    /// The section's handle, for `OpenExistingHeapFromFileMapping`.
    pub fn handle(&self) -> HANDLE {
        self.handle
    }

    /// Maps the whole section at exactly `at` (a placeholder reserved there, then replaced by the view).
    pub fn map_at(&self, location: u64) -> Result<View, Error> {
        let mapping = kernelbase()
            .map_view_of_file3
            .ok_or(Error::Unavailable("MapViewOfFile3"))?;
        place(location, self.size, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER)?;
        let actual = unsafe {
            mapping(
                self.handle,
                GetCurrentProcess(),
                location as *const c_void,
                0,
                self.size as usize,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                ptr::null_mut(),
                0,
            )
        } as u64;
        if actual != location {
            let error = unsafe { GetLastError() };
            if actual != 0 {
                unsafe {
                    UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                        Value: actual as *mut c_void,
                    })
                };
            }
            release(location);
            return Err(Error::Win32 {
                call: "MapViewOfFile3",
                error,
            });
        }
        LIVE[RESERVATIONS].fetch_sub(1, Relaxed);
        LIVE[VIEWS].fetch_add(1, Relaxed);
        Ok(View {
            at: location,
            size: self.size,
        })
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        if unsafe { CloseHandle(self.handle) } != 0 {
            LIVE[SECTIONS].fetch_sub(1, Relaxed);
        }
        step(Step::CloseSection);
    }
}

/// A section's view at a fixed address, cached write-back, read-write.
#[derive(Debug)]
pub struct View {
    at: u64,
    size: u64,
}

impl View {
    /// The mapped range.
    pub fn range(&self) -> (u64, u64) {
        (self.at, self.size)
    }
}

impl Drop for View {
    fn drop(&mut self) {
        if unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.at as *mut c_void,
            })
        } != 0
        {
            LIVE[VIEWS].fetch_sub(1, Relaxed);
        }
        step(Step::UnmapView);
    }
}

pub(crate) fn pin_with_retry<T, P>(
    attempts: usize,
    mut make: impl FnMut() -> Result<(u64, T), Error>,
    mut pin: impl FnMut(u64, &T) -> Result<P, Error>,
    mut skip: impl FnMut(u64, T) -> Option<T>,
) -> Result<(u64, T, P, usize), Error> {
    let mut collided = Vec::new();
    let mut first = None;
    for _ in 0..attempts {
        let (location, created) = make()?;
        match pin(location, &created) {
            Ok(pinned) => {
                let skipped = collided.len();
                drop(collided);
                return Ok((location, created, pinned, skipped));
            }
            Err(
                e @ (Error::Collision { .. }
                | Error::Moved { .. }
                | Error::KeptOut { .. }
                | Error::Below4GiB { .. }
                | Error::Misaligned { .. }),
            ) => {
                let claimed = matches!(e, Error::Collision { .. });
                first.get_or_insert(Box::new(e));
                collided.extend(if claimed {
                    skip(location, created)
                } else {
                    Some(created)
                });
            }
            Err(error) => return Err(error),
        }
    }
    Err(Error::Exhausted { attempts, first })
}

const LOW_BLOCKS: [u64; 7] = [
    1 << 30,
    256 << 20,
    64 << 20,
    16 << 20,
    4 << 20,
    1 << 20,
    ALIGN,
];
const MOST_LOW_BLOCKS: usize = 4096;
const MOST_HELD_BLOCKS: usize = 4 * MOST_LOW_BLOCKS;
const MOST_TAKEN_SPAN: u64 = 64 << 30;
const MOST_TAKEN_REGIONS: usize = 4096;
const MOST_SKIPPED_BYTES: u64 = 256 << 30;

fn fill_low_4gib<T>(reserve: impl FnMut(u64) -> Option<(u64, T)>) -> Vec<(u64, T)> {
    fill_span(0, LOW_4GIB, MOST_LOW_BLOCKS, reserve)
}

fn fill_span<T>(
    begin: u64,
    finish: u64,
    space_left: usize,
    mut reserve: impl FnMut(u64) -> Option<(u64, T)>,
) -> Vec<(u64, T)> {
    let mut retained = Vec::new();
    let mut below = Vec::new();
    for size in LOW_BLOCKS {
        while retained.len() + below.len() < space_left {
            let Some((location, created)) = reserve(size) else {
                break;
            };
            match location.checked_add(size) {
                Some(reach) if reach <= begin => below.push(created),
                Some(reach) if reach <= finish => retained.push((size, created)),
                _ => break,
            }
        }
    }
    drop(below);
    retained
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Taken {
    lo: u64,
    hi: u64,
    base: u64,
    state: u32,
    kind: u32,
    capped: bool,
}

fn region(location: u64) -> Option<MEMORY_BASIC_INFORMATION> {
    let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
    let actual = unsafe {
        VirtualQuery(
            location as *const c_void,
            &mut information,
            size_of_val(&information),
        )
    };
    (actual != 0).then_some(information)
}

fn region_end(information: &MEMORY_BASIC_INFORMATION) -> u64 {
    (information.BaseAddress as u64).saturating_add(information.RegionSize as u64)
}

fn taken_in(location: u64, size: u64) -> Option<Taken> {
    taken_by(location, size, region)
}

fn taken_by(
    location: u64,
    size: u64,
    mut region: impl FnMut(u64) -> Option<MEMORY_BASIC_INFORMATION>,
) -> Option<Taken> {
    let finish = location.checked_add(size)?;
    let (mut looked, mut details) = (1, region(location)?);
    while details.State == MEM_FREE {
        let following = region_end(&details);
        if following >= finish || looked == MOST_TAKEN_REGIONS {
            return None;
        }
        (looked, details) = (looked + 1, region(following)?);
    }
    let low = (details.BaseAddress as u64).max(location) / ALIGN * ALIGN;
    let limit = low.saturating_add(MOST_TAKEN_SPAN);
    let mut high = region_end(&details);
    while high < limit && looked < MOST_TAKEN_REGIONS {
        match region(high) {
            Some(following) if following.State != MEM_FREE && region_end(&following) > high => {
                (looked, high) = (looked + 1, region_end(&following))
            }
            _ => break,
        }
    }
    let capped = high >= limit || looked == MOST_TAKEN_REGIONS;
    let (base, current_state, category) =
        (details.AllocationBase as u64, details.State, details.Type);
    Some(Taken {
        lo: low,
        hi: high.min(limit).next_multiple_of(ALIGN),
        base,
        state: current_state,
        kind: category,
        capped,
    })
}

fn within_budget(claimed: Taken, skipped: u64) -> Option<Taken> {
    let space_left = MOST_SKIPPED_BYTES.saturating_sub(skipped) / ALIGN * ALIGN;
    let high = claimed.hi.min(claimed.lo.saturating_add(space_left));
    (high > claimed.lo).then_some(Taken {
        hi: high,
        capped: claimed.capped || high < claimed.hi,
        ..claimed
    })
}

struct Skips {
    count: AtomicU64,
    bytes: AtomicU64,
}

impl Skips {
    const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
        }
    }
}

static TAKEN_SKIPS: Skips = Skips::new();

fn step_over<T>(
    skips: &Skips,
    span: Taken,
    retained: usize,
    reserve: impl FnMut(u64) -> Option<(u64, T)>,
) -> (u64, Vec<(u64, T)>) {
    let space_left = MOST_LOW_BLOCKS.min(MOST_HELD_BLOCKS.saturating_sub(retained));
    let blocks = fill_span(span.lo, span.hi, space_left, reserve);
    skips
        .bytes
        .fetch_add(blocks.iter().map(|(size, _)| size).sum(), Relaxed);
    (skips.count.fetch_add(1, Relaxed), blocks)
}

/// The CPU ranges another allocation held at a GPU address the driver offered, stepped over with reserved buffers: how
/// many, and the bytes those buffers cover.
pub fn taken_skipped() -> (u64, u64) {
    (
        TAKEN_SKIPS.count.load(Relaxed),
        TAKEN_SKIPS.bytes.load(Relaxed),
    )
}

const NOTED_COLLISION: u8 = 1;
const NOTED_UNSKIPPED: u8 = 2;
const NOTED_CAPPED: u8 = 4;
static NOTED: AtomicU8 = AtomicU8::new(0);

fn noted_kind(claimed: Option<Taken>, skipped: Option<(usize, u64)>) -> u8 {
    NOTED_COLLISION
        | match (claimed, skipped) {
            (Some(t), Some(_)) if !t.capped => 0,
            (Some(_), Some(_)) => NOTED_CAPPED,
            _ => NOTED_UNSKIPPED,
        }
}

fn layout(location: u64, regions: usize) -> String {
    let mut output = String::new();
    let mut following = location;
    for _ in 0..regions {
        let Some(details) = region(following) else {
            output += &format!(" VirtualQuery({following:#x}) failed (error {});", unsafe {
                GetLastError()
            });
            break;
        };
        let finish = region_end(&details);
        output += &format!(
            " [{:#x}, {finish:#x}) state {:#x} type {:#x} allocation {:#x} protect {:#x};",
            details.BaseAddress as u64,
            details.State,
            details.Type,
            details.AllocationBase as u64,
            details.Protect
        );
        if finish <= following {
            break;
        }
        following = finish;
    }
    output
}

fn note_collision(at: u64, size: u64, taken: Option<Taken>, skipped: Option<(usize, u64)>) {
    let kind = noted_kind(taken, skipped);
    if NOTED.fetch_or(kind, Relaxed) & kind == kind {
        return;
    }
    let t = taken.unwrap_or_default();
    let (blocks, bytes) = skipped.unwrap_or_default();
    tracing::warn!(
        at = format_args!("{at:#x}"),
        size,
        found = taken.is_some(),
        lo = format_args!("{:#x}", t.lo),
        hi = format_args!("{:#x}", t.hi),
        span_mib = (t.hi - t.lo) >> 20,
        base = format_args!("{:#x}", t.base),
        state = format_args!("{:#x}", t.state),
        kind = format_args!("{:#x}", t.kind),
        capped = t.capped,
        skipped = skipped.is_some(),
        blocks,
        skipped_mib = bytes >> 20,
        layout = %layout(at, 4),
        "reverse va: first collision of its kind at a GPU address the driver offered"
    );
}

fn made_above_4gib<T>(
    desired: bool,
    mut make: impl FnMut() -> Result<(u64, T), Error>,
    block: impl FnOnce(),
) -> Result<(u64, T), Error> {
    let (location, created) = make()?;
    if !desired || location >= LOW_4GIB {
        return Ok((location, created));
    }
    drop(created);
    block();
    make()
}

/// GPU-only memory at `CPU_VA == GPU_VA`: the CPU range is reserved `PAGE_NOACCESS`, so a CPU touch faults and no
/// host RAM is committed.
pub struct GpuOnlyPin {
    backing: Backing,
    harvested: bool,
    reservation: Option<Reservation>,
    resource: Option<ID3D12Resource>,
    at: u64,
    size: u64,
}

impl Drop for GpuOnlyPin {
    fn drop(&mut self) {
        if self.harvested {
            uma_harvest::unregister_range(self.at as usize);
            step(Step::UnregisterHarvest);
        }
        drop(self.reservation.take());
        if self.resource.take().is_some() {
            step(Step::ReleaseResource);
        }
    }
}

/// CPU-visible memory at `CPU_VA == GPU_VA`: a section opened as a D3D12 heap, a buffer placed in it, and the section
/// mapped at the buffer's GPU address (cached write-back on the CPU, coherent PCIe reads and copies on the GPU).
pub struct PinnedMapping {
    view: Option<View>,
    resource: Option<ID3D12Resource>,
    heap: Option<ID3D12Heap>,
    section: Option<Section>,
    at: u64,
    size: u64,
}

impl PinnedMapping {
    /// The placed buffer, for copies and SRV reads.
    pub fn resource(&self) -> Option<&ID3D12Resource> {
        self.resource.as_ref()
    }

    /// The GPU address for a direct shader UAV write of `bytes` at `offset`, refused above [`SMALL_UAV_WRITE`].
    pub fn uav_target(&self, displacement: u64, raw_bytes: u64) -> Result<u64, Error> {
        direct_uav_write(raw_bytes)?;
        within(displacement, raw_bytes, self.size)?;
        Ok(self.at + displacement)
    }
}

impl Drop for PinnedMapping {
    fn drop(&mut self) {
        drop(self.view.take());
        if self.resource.take().is_some() {
            step(Step::ReleaseResource);
        }
        if self.heap.take().is_some() {
            step(Step::ReleaseHeap);
        }
        drop(self.section.take());
    }
}

/// An `UPLOAD` or `GPU_UPLOAD` buffer: its CPU pointer and GPU address differ (`K != 0`).
pub struct UploadBuffer {
    resource: ID3D12Resource,
    cpu: *mut u8,
    size: u64,
    gpu_upload: bool,
}

/// Memory the pinning allocator handed out.
pub enum Allocation {
    GpuOnly(GpuOnlyPin),
    Pinned(PinnedMapping),
    Upload(UploadBuffer),
}

impl Allocation {
    /// The buffer's GPU virtual address.
    pub fn gpu_va(&self) -> u64 {
        match self {
            Self::GpuOnly(gpu_only) => gpu_only.at,
            Self::Pinned(pinned) => pinned.at,
            Self::Upload(upload) => unsafe { upload.resource.GetGPUVirtualAddress() },
        }
    }

    /// The CPU address the title reads and writes, none for GPU-only memory.
    pub fn cpu(&self) -> Option<*mut u8> {
        match self {
            Self::GpuOnly(_) => None,
            Self::Pinned(pinned) => Some(pinned.at as *mut u8),
            Self::Upload(upload) => Some(upload.cpu),
        }
    }

    /// Whether the CPU range, reserved or mapped, sits at the GPU address.
    pub fn k0(&self) -> bool {
        match self {
            Self::GpuOnly(_) | Self::Pinned(_) => true,
            Self::Upload(upload) => upload.cpu as u64 == self.gpu_va(),
        }
    }

    /// The buffer.
    pub fn resource(&self) -> Option<&ID3D12Resource> {
        match self {
            Self::GpuOnly(gpu_only) => gpu_only.resource.as_ref(),
            Self::Pinned(pinned) => pinned.resource.as_ref(),
            Self::Upload(upload) => Some(&upload.resource),
        }
    }

    /// The aligned size in bytes.
    pub fn size(&self) -> u64 {
        match self {
            Self::GpuOnly(gpu_only) => gpu_only.size,
            Self::Pinned(pinned) => pinned.size,
            Self::Upload(upload) => upload.size,
        }
    }

    /// The backing that serves it.
    pub fn backing(&self) -> Backing {
        match self {
            Self::GpuOnly(gpu_only) => gpu_only.backing,
            Self::Pinned(_) => Backing::PinnedFileMapping,
            Self::Upload(upload) if upload.gpu_upload => Backing::GpuUpload,
            Self::Upload(_) => Backing::Upload,
        }
    }
}

/// Records the bulk GPU-to-CPU path into a pinned range: a copy-engine `CopyBufferRegion` from `DEFAULT` memory
/// (28 GB/s on GB202 over PCIe 5.0 x8), never a shader UAV write into the L0 write-back heap (0.11 GB/s there).
pub fn copy_from_default_to_pinned(
    list: &ID3D12GraphicsCommandList,
    pinned: &PinnedMapping,
    target_offset: u64,
    source: &ID3D12Resource,
    source_offset: u64,
    raw_bytes: u64,
) -> Result<(), Error> {
    within(target_offset, raw_bytes, pinned.size)?;
    let Some(target) = pinned.resource.as_ref() else {
        return Err(Error::Unavailable("a pinned buffer"));
    };
    unsafe { list.CopyBufferRegion(target, target_offset, source, source_offset, raw_bytes) };
    Ok(())
}

/// The pinning allocator on one device.
pub struct ReverseVa {
    device: ID3D12Device,
    caps: Caps,
    low_block: Mutex<Vec<(u64, ID3D12Resource)>>,
}

impl ReverseVa {
    /// The allocator, only when `VELO_REVERSE_VA_PIN` asked for it.
    pub fn new(device: &ID3D12Device) -> Option<Self> {
        on().then(|| Self::on_device(device))
    }

    pub(crate) fn on_device(device: &ID3D12Device) -> Self {
        let caps = Caps::query(device);
        let s = support();
        tracing::info!(
            gpu_upload_heap = caps.gpu_upload_heap,
            va_bits = caps.va_bits_per_process,
            virtual_alloc2 = s.virtual_alloc2,
            map_view_of_file3 = s.map_view_of_file3,
            "reverse va: on"
        );
        Self {
            device: device.clone(),
            caps,
            low_block: Mutex::new(Vec::new()),
        }
    }

    /// What the device offers.
    pub fn caps(&self) -> Caps {
        self.caps
    }

    /// Serves `request` by its class: GPU-only memory first then its CPU range reserved at the GPU address; CPU-read
    /// memory as a section mapped there; CPU-write-only memory from `GPU_UPLOAD`, else `UPLOAD`, unless `K = 0` is required.
    pub fn allocate(&self, request: &Request) -> Result<Allocation, Error> {
        let chosen_plan = plan(request, self.caps)?;
        match chosen_plan.backing {
            Backing::ReservedPin | Backing::CommittedPin => {
                self.gpu_only(&chosen_plan).map(Allocation::GpuOnly)
            }
            Backing::PinnedFileMapping => self.pinned(&chosen_plan).map(Allocation::Pinned),
            Backing::GpuUpload => self
                .upload(&chosen_plan, D3D12_HEAP_TYPE_GPU_UPLOAD)
                .or_else(|_| self.upload(&chosen_plan, D3D12_HEAP_TYPE_UPLOAD))
                .map(Allocation::Upload),
            Backing::Upload => self
                .upload(&chosen_plan, D3D12_HEAP_TYPE_UPLOAD)
                .map(Allocation::Upload),
        }
    }

    /// A `K = 0` allocation wholly below 4 GiB, for `ADDRESS_32BIT` memory; make it early, before larger allocations.
    pub fn allocate_low_4gib(&self, class: CpuAccessClass, size: u64) -> Result<Allocation, Error> {
        self.allocate(&Request {
            address_32bit: true,
            require_k0: true,
            ..Request::new(class, size)
        })
    }

    /// Fills what the driver has left of the GPU address space below 4 GiB with reserved buffers, which commit no memory,
    /// so the allocations after it land above 4 GiB; held until this allocator drops. The reserved buffers held and the
    /// bytes they cover.
    pub fn block_low_4gib(&self) -> (usize, u64) {
        let mut retained = self
            .low_block
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        retained.extend(fill_low_4gib(|size| {
            let resource = self.reserved_buffer(size).ok()?;
            Some((unsafe { resource.GetGPUVirtualAddress() }, resource))
        }));
        (retained.len(), retained.iter().map(|(size, _)| size).sum())
    }

    fn skip_taken<T>(&self, at: u64, size: u64, created: T) -> Option<T> {
        let mut retained = self
            .low_block
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let taken = taken_in(at, size);
        let Some(span) =
            taken.and_then(|this_taken| within_budget(this_taken, TAKEN_SKIPS.bytes.load(Relaxed)))
        else {
            note_collision(at, size, taken, None);
            return Some(created);
        };
        drop(created);
        let (skips, blocks) = step_over(&TAKEN_SKIPS, span, retained.len(), |size| {
            let resource = self.reserved_buffer(size).ok()?;
            Some((unsafe { resource.GetGPUVirtualAddress() }, resource))
        });
        let bytes: u64 = blocks.iter().map(|(size, _)| size).sum();
        note_collision(at, size, Some(span), Some((blocks.len(), bytes)));
        if skips < 32 {
            tracing::info!(
                at = format_args!("{at:#x}"),
                taken = format_args!("[{:#x}, {:#x})", span.lo, span.hi),
                allocation = format_args!("{:#x}", span.base),
                kind = format_args!("{:#x}", span.kind),
                capped = span.capped,
                blocks = blocks.len(),
                mib = bytes >> 20,
                "reverse va: GPU address space over a taken CPU range held by reserved buffers, no memory committed"
            );
        }
        retained.extend(blocks);
        None
    }

    fn reserved_buffer(&self, size: u64) -> Result<ID3D12Resource, Error> {
        let descriptor = buffer_desc(size, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let mut resource: Option<ID3D12Resource> = None;
        unsafe {
            self.device.CreateReservedResource(
                &descriptor,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )
        }?;
        resource.ok_or(Error::Unavailable("a reserved buffer"))
    }

    fn above_4gib<T>(
        &self,
        chosen_plan: &Plan,
        make: impl FnMut() -> Result<(u64, T), Error>,
    ) -> Result<(u64, T), Error> {
        made_above_4gib(chosen_plan.above_4gib, make, || {
            self.block_low_4gib();
        })
    }

    fn gpu_buffer(&self, chosen_plan: &Plan) -> Result<ID3D12Resource, Error> {
        if chosen_plan.backing == Backing::ReservedPin {
            return self.reserved_buffer(chosen_plan.size);
        }
        let descriptor = buffer_desc(chosen_plan.size, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let mut resource: Option<ID3D12Resource> = None;
        let heap = heap_properties(D3D12_HEAP_TYPE_DEFAULT);
        unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )
        }?;
        resource.ok_or(Error::Unavailable("a GPU buffer"))
    }

    fn gpu_only(&self, chosen_plan: &Plan) -> Result<GpuOnlyPin, Error> {
        let windows = kept_out();
        let (location, resource, reservation, _) = pin_with_retry(
            ATTEMPTS,
            || {
                self.above_4gib(chosen_plan, || {
                    let resource = self.gpu_buffer(chosen_plan)?;
                    let location = unsafe { resource.GetGPUVirtualAddress() };
                    Ok((location, resource))
                })
            },
            |location, _| {
                placement(location, chosen_plan, &windows)?;
                Reservation::watched_at(location, chosen_plan.size)
            },
            |location, created| self.skip_taken(location, chosen_plan.size, created),
        )?;
        let harvested =
            uma_harvest::register_range(location as usize, chosen_plan.size as usize, HARVEST_TAG);
        Ok(GpuOnlyPin {
            backing: chosen_plan.backing,
            harvested,
            reservation: Some(reservation),
            resource: Some(resource),
            at: location,
            size: chosen_plan.size,
        })
    }

    fn pinned(&self, chosen_plan: &Plan) -> Result<PinnedMapping, Error> {
        struct Parts {
            resource: ID3D12Resource,
            heap: ID3D12Heap,
            section: Section,
            pad: Option<(ID3D12Heap, Section)>,
        }
        let device3: ID3D12Device3 = self.device.cast()?;
        let windows = kept_out();
        let gap = Cell::new(0);
        let (location, pieces, resource_view, _) = pin_with_retry(
            ATTEMPTS,
            || {
                self.above_4gib(chosen_plan, || {
                    let padding = match gap.replace(0) {
                        0 => None,
                        raw_bytes => {
                            let section = Section::of_exactly(raw_bytes)?;
                            Some((file_mapping_heap(&device3, &section)?, section))
                        }
                    };
                    let section = Section::new(chosen_plan.size)?;
                    let heap = file_mapping_heap(&device3, &section)?;
                    let heap_flags = unsafe { heap.GetDesc() }.Flags;
                    let descriptor = file_mapping_placed_desc(
                        heap_flags,
                        chosen_plan.size,
                        file_mapping_buffer_flags(heap_flags),
                    )?;
                    let mut resource: Option<ID3D12Resource> = None;
                    unsafe {
                        self.device.CreatePlacedResource(
                            &heap,
                            0,
                            &descriptor,
                            D3D12_RESOURCE_STATE_COMMON,
                            None,
                            &mut resource,
                        )
                    }?;
                    let resource = resource.ok_or(Error::Unavailable("a placed buffer"))?;
                    let location = unsafe { resource.GetGPUVirtualAddress() };
                    Ok((
                        location,
                        Parts {
                            resource,
                            heap,
                            section,
                            pad: padding,
                        },
                    ))
                })
            },
            |location, pieces| {
                gap.set(pad_to_align(location));
                placement(location, chosen_plan, &windows)?;
                pieces.section.map_at(location)
            },
            |location, created| self.skip_taken(location, chosen_plan.size, created),
        )?;
        let Parts {
            resource,
            heap,
            section,
            pad: padding,
        } = pieces;
        drop(padding);
        Ok(PinnedMapping {
            view: Some(resource_view),
            resource: Some(resource),
            heap: Some(heap),
            section: Some(section),
            at: location,
            size: chosen_plan.size,
        })
    }

    fn upload(&self, chosen_plan: &Plan, category: D3D12_HEAP_TYPE) -> Result<UploadBuffer, Error> {
        let heap = heap_properties(category);
        let descriptor = buffer_desc(chosen_plan.size, D3D12_RESOURCE_FLAG_NONE);
        let mut resource: Option<ID3D12Resource> = None;
        unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut resource,
            )
        }?;
        let resource = resource.ok_or(Error::Unavailable("an upload buffer"))?;
        let mut cpu: *mut c_void = ptr::null_mut();
        unsafe { resource.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut cpu)) }?;
        let location = unsafe { resource.GetGPUVirtualAddress() };
        if chosen_plan.low_4gib && !fits_low_4gib(location, chosen_plan.size) {
            return Err(Error::NotLow4GiB {
                at: location,
                size: chosen_plan.size,
            });
        }
        Ok(UploadBuffer {
            resource,
            cpu: cpu.cast(),
            size: chosen_plan.size,
            gpu_upload: category == D3D12_HEAP_TYPE_GPU_UPLOAD,
        })
    }
}

/// The bytes a heap opened just after one at `at` must take so the next lands on [`ALIGN`]: GB202 packs file-mapping heaps
/// under 1 MiB at 4 KiB steps, one after another.
fn pad_to_align(location: u64) -> u64 {
    (ALIGN - location % ALIGN) % ALIGN
}

fn file_mapping_heap(device3: &ID3D12Device3, section: &Section) -> Result<ID3D12Heap, Error> {
    Ok(unsafe {
        device3
            .OpenExistingHeapFromFileMapping(windows::Win32::Foundation::HANDLE(section.handle()))
    }?)
}

fn heap_properties(category: D3D12_HEAP_TYPE) -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES {
        Type: category,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::cell::RefCell;
    use std::mem;
    use std::ptr;
    use std::rc::Rc;
    use std::sync::Mutex;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_FREE, MEMORY_BASIC_INFORMATION, VirtualAlloc, VirtualQuery,
    };

    static VA: Mutex<()> = Mutex::new(());

    fn state(location: u64) -> (u32, u32) {
        let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
        let n = unsafe {
            VirtualQuery(
                location as *const c_void,
                &mut information,
                size_of_val(&information),
            )
        };
        assert_ne!(n, 0);
        (information.State, information.AllocationProtect)
    }

    fn free_range(size: u64) -> u64 {
        let location =
            unsafe { VirtualAlloc(ptr::null(), size as usize, MEM_RESERVE, PAGE_NOACCESS) } as u64;
        assert_ne!(location, 0);
        assert_ne!(
            unsafe { VirtualFree(location as *mut c_void, 0, MEM_RELEASE) },
            0
        );
        location
    }

    fn support_line() -> Support {
        let support_result = support();
        eprintln!(
            "reverse va support under this system: VirtualAlloc2={} MapViewOfFile3={}",
            support_result.virtual_alloc2, support_result.map_view_of_file3
        );
        support_result
    }

    #[test]
    fn the_switch_is_off_unless_asked_for() {
        assert!(!switch(None));
        assert!(!switch(Some("0")));
        assert!(!switch(Some("")));
        assert!(switch(Some("1")));
        assert!(switch(Some(" on ")));
        if std::env::var_os("VELO_REVERSE_VA_PIN").is_none()
            && std::env::var_os("VELO_GUT_UMA").is_none()
        {
            assert!(!on());
        }
    }

    #[test]
    fn the_class_matrix_follows_the_gb202_rules() {
        use Backing::*;
        use CpuAccessClass::*;
        assert_eq!(
            [0, 1, 2, 3, 4, 7].map(CpuAccessClass::of),
            [
                GpuOnly,
                CpuWriteOnly,
                CpuRead,
                CpuReadWrite,
                GpuOnly,
                CpuReadWrite
            ]
        );
        let rebar = Caps {
            gpu_upload_heap: true,
            va_bits_per_process: 40,
        };
        let no_rebar = Caps {
            gpu_upload_heap: false,
            va_bits_per_process: 40,
        };
        let cases = [
            (GpuOnly, false, false, false, no_rebar, CommittedPin, true),
            (GpuOnly, false, false, true, no_rebar, ReservedPin, true),
            (GpuOnly, true, false, false, rebar, CommittedPin, true),
            (CpuRead, false, false, false, rebar, PinnedFileMapping, true),
            (
                CpuReadWrite,
                false,
                false,
                false,
                no_rebar,
                PinnedFileMapping,
                true,
            ),
            (
                CpuReadWrite,
                true,
                false,
                false,
                rebar,
                PinnedFileMapping,
                true,
            ),
            (CpuWriteOnly, false, false, false, rebar, GpuUpload, false),
            (CpuWriteOnly, false, false, false, no_rebar, Upload, false),
            (
                CpuWriteOnly,
                false,
                true,
                false,
                rebar,
                PinnedFileMapping,
                true,
            ),
            (
                CpuWriteOnly,
                false,
                true,
                false,
                no_rebar,
                PinnedFileMapping,
                true,
            ),
            (
                CpuWriteOnly,
                true,
                false,
                false,
                rebar,
                PinnedFileMapping,
                true,
            ),
        ];
        for (class, address_32bit, require_k0, reserved, capabilities, backing, k0) in cases {
            let request = Request {
                class,
                size: 1000,
                address_32bit,
                require_k0,
                reserved,
                limit_40_bit: false,
                above_4gib: false,
            };
            let plan_result = plan(&request, capabilities).unwrap();
            assert_eq!(
                (
                    plan_result.backing,
                    plan_result.k0,
                    plan_result.low_4gib,
                    plan_result.size
                ),
                (backing, k0, address_32bit, ALIGN),
                "{request:?} {capabilities:?}"
            );
        }
        assert!(matches!(
            plan(&Request::new(GpuOnly, 0), rebar),
            Err(Error::Empty)
        ));
        assert!(matches!(
            plan(&Request::new(GpuOnly, u64::MAX), rebar),
            Err(Error::TooLarge(_))
        ));
        let too_big = Request {
            address_32bit: true,
            ..Request::new(GpuOnly, LOW_4GIB + 1)
        };
        assert!(matches!(
            plan(&too_big, rebar),
            Err(Error::NotLow4GiB { .. })
        ));
        assert_eq!(
            plan(&Request::new(GpuOnly, ALIGN + 1), rebar).unwrap().size,
            2 * ALIGN
        );
    }

    #[test]
    fn a_file_mapping_heap_rejects_a_placed_buffer_without_allow_cross_adapter() {
        let opened = D3D12_HEAP_FLAGS(0x421);
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let crossing = D3D12_RESOURCE_FLAGS(uav.0 | D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER.0);
        assert!(matches!(
            file_mapping_placed_desc(opened, ALIGN, uav),
            Err(Error::MissingCrossAdapter)
        ));
        assert!(matches!(
            file_mapping_placed_desc(opened, ALIGN, D3D12_RESOURCE_FLAG_NONE),
            Err(Error::MissingCrossAdapter)
        ));
        let descriptor = file_mapping_placed_desc(opened, 16 << 20, crossing).unwrap();
        assert_eq!(
            (
                descriptor.Width,
                descriptor.Flags,
                descriptor.Dimension,
                descriptor.Layout
            ),
            (
                16 << 20,
                crossing,
                D3D12_RESOURCE_DIMENSION_BUFFER,
                D3D12_TEXTURE_LAYOUT_ROW_MAJOR
            )
        );
        assert!(file_mapping_placed_desc(D3D12_HEAP_FLAGS(0x400), ALIGN, uav).is_ok());
    }

    #[test]
    fn a_file_mapping_buffer_asks_for_cross_adapter_only_on_a_heap_shared_across_adapters() {
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let crossing = D3D12_RESOURCE_FLAGS(uav.0 | D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER.0);
        for (heap, desired) in [(0x421, crossing), (0x400, uav), (0x0, uav)] {
            let heap = D3D12_HEAP_FLAGS(heap);
            let flag_bits = file_mapping_buffer_flags(heap);
            assert_eq!(flag_bits, desired, "{heap:?}");
            assert_eq!(
                file_mapping_placed_desc(heap, ALIGN, flag_bits)
                    .unwrap()
                    .Flags,
                desired,
                "{heap:?}"
            );
        }
    }

    #[test]
    fn placement_keeps_the_low_4gib_user_va_and_alignment_promises() {
        assert!(fits_low_4gib(0x0F40_0000, 256 << 20));
        assert!(fits_low_4gib(0xFFFF_0000, ALIGN));
        assert!(!fits_low_4gib(0xFFFF_0000, 2 * ALIGN));
        assert!(!fits_low_4gib(u64::MAX - 1, 4));
        let low = Plan {
            backing: Backing::CommittedPin,
            size: 256 << 20,
            k0: true,
            low_4gib: true,
            limit_40_bit: false,
            above_4gib: false,
        };
        assert!(placement(0x0F40_0000, &low, &[]).is_ok());
        assert!(matches!(
            placement(0x2_E060_0000, &low, &[]),
            Err(Error::NotLow4GiB { .. })
        ));
        let any = Plan {
            low_4gib: false,
            ..low
        };
        assert!(placement(0x2_E060_0000, &any, &[]).is_ok());
        assert!(
            placement(
                RT_VA_LIMIT - ALIGN,
                &Plan {
                    size: 2 * ALIGN,
                    ..any
                },
                &[]
            )
            .is_ok()
        );
        assert!(matches!(
            placement(0x0F40_1000, &any, &[]),
            Err(Error::Misaligned { .. })
        ));
        assert!(matches!(
            placement(0, &any, &[]),
            Err(Error::Misaligned { .. })
        ));
        assert!(matches!(
            placement(
                USER_VA_END - ALIGN,
                &Plan {
                    size: 2 * ALIGN,
                    ..any
                },
                &[]
            ),
            Err(Error::OutsideUserVa { .. })
        ));
        let routed = Plan {
            size: 2 * ALIGN,
            limit_40_bit: true,
            ..any
        };
        assert!(placement(RT_VA_LIMIT - 2 * ALIGN, &routed, &[]).is_ok());
        assert!(matches!(
            placement(RT_VA_LIMIT - ALIGN, &routed, &[]),
            Err(Error::Past40Bit { .. })
        ));
        let above = Plan {
            above_4gib: true,
            ..routed
        };
        for at in [
            0x0F40_0000,
            0x1144_0000,
            LOW_4GIB - 2 * ALIGN,
            LOW_4GIB - ALIGN,
        ] {
            assert!(
                matches!(placement(at, &above, &[]), Err(Error::Below4GiB { .. })),
                "{at:#x}"
            );
        }
        assert!(placement(LOW_4GIB, &above, &[]).is_ok());
        assert!(placement(0x2_E060_0000, &above, &[]).is_ok());
    }

    #[test]
    fn above_4gib_is_asked_of_the_plan_and_address_32bit_memory_keeps_its_low_promise() {
        let request = Request {
            above_4gib: true,
            require_k0: true,
            ..Request::new(CpuAccessClass::GpuOnly, ALIGN)
        };
        let capabilities = Caps {
            gpu_upload_heap: false,
            va_bits_per_process: 40,
        };
        assert!(plan(&request, capabilities).unwrap().above_4gib);
        assert!(
            !plan(&Request::new(CpuAccessClass::GpuOnly, ALIGN), capabilities)
                .unwrap()
                .above_4gib
        );
        let low = plan(
            &Request {
                address_32bit: true,
                ..request
            },
            capabilities,
        )
        .unwrap();
        assert!(low.low_4gib && !low.above_4gib);
    }

    #[test]
    fn the_low_4gib_is_filled_largest_first_and_nothing_that_lands_above_it_is_kept() {
        let (begin, finish) = (0x1144_0000u64, 0x2000_0000u64);
        let alive = Rc::new(Cell::new(0));
        let mut following = begin;
        let mut requested = Vec::new();
        let retained = fill_low_4gib(|size| {
            requested.push(size);
            alive.set(alive.get() + 1);
            let location = if following + size <= finish {
                following += size;
                following - size
            } else {
                0x2_E060_0000
            };
            Some((location, Probe(alive.clone())))
        });
        assert_eq!(following, finish);
        assert_eq!(
            retained.iter().map(|(size, _)| size).sum::<u64>(),
            finish - begin
        );
        assert_eq!(alive.get(), retained.len());
        let sizes: Vec<u64> = retained.iter().map(|&(size, _)| size).collect();
        assert!(
            sizes.windows(2).all(|pair| pair[0] >= pair[1]),
            "{sizes:x?}"
        );
        assert_eq!(requested.iter().filter(|&&size| size == 1 << 30).count(), 1);
        assert_eq!(requested.last(), Some(&ALIGN));
        drop(retained);
        assert_eq!(alive.get(), 0);

        assert!(fill_low_4gib(|_| None::<(u64, ())>).is_empty());
        let straddling = fill_low_4gib(|size| Some((LOW_4GIB - ALIGN, size)));
        assert_eq!(
            straddling.iter().map(|&(size, _)| size).collect::<Vec<_>>(),
            vec![ALIGN; MOST_LOW_BLOCKS]
        );
    }

    #[test]
    fn a_gpu_address_below_4gib_is_let_go_before_the_low_space_is_blocked_and_made_once_more() {
        let alive = Rc::new(Cell::new(0));
        let mut offered = [0x1144_0000u64, 0x2_E060_0000].into_iter();
        let make = || {
            alive.set(alive.get() + 1);
            Ok((offered.next().unwrap(), Probe(alive.clone())))
        };
        let blocked = Cell::new(None);
        let (location, created) =
            made_above_4gib(true, make, || blocked.set(Some(alive.get()))).unwrap();
        assert_eq!(
            (location, blocked.get(), alive.get()),
            (0x2_E060_0000, Some(0), 1)
        );
        drop(created);

        let mut offered = [0x1144_0000u64].into_iter();
        let make = || Ok((offered.next().unwrap(), ()));
        let (location, ()) =
            made_above_4gib(false, make, || panic!("blocked without asking")).unwrap();
        assert_eq!(location, 0x1144_0000);
        let mut offered = [LOW_4GIB].into_iter();
        let make = || Ok((offered.next().unwrap(), ()));
        assert_eq!(
            made_above_4gib(true, make, || panic!("blocked above 4 GiB"))
                .unwrap()
                .0,
            LOW_4GIB
        );
        let mut offered = [0x1144_0000u64, 0x1154_0000].into_iter();
        let make = || Ok((offered.next().unwrap(), ()));
        assert_eq!(made_above_4gib(true, make, || ()).unwrap().0, 0x1154_0000);
    }

    #[test]
    fn the_32bit_window_is_kept_out_of_every_pin_but_address_32bit_memory_and_the_rest_of_the_low_4gib_pins()
     {
        let cushion = [(0x0F40_0000, 512 << 20)];
        let finish = 0x0F40_0000 + (512 << 20);
        let routed = Plan {
            backing: Backing::PinnedFileMapping,
            size: 2 * ALIGN,
            k0: true,
            low_4gib: false,
            limit_40_bit: true,
            above_4gib: false,
        };
        for at in [
            0x0F40_0000,
            0x0F40_0000 - ALIGN,
            finish - ALIGN,
            finish - 2 * ALIGN,
        ] {
            assert!(
                matches!(placement(at, &routed, &cushion), Err(Error::KeptOut { .. })),
                "{at:#x}"
            );
        }
        for location in [
            0x0DA0_0000,
            0x0F40_0000 - 2 * ALIGN,
            finish,
            0xFFFE_0000,
            LOW_4GIB,
        ] {
            assert!(
                placement(location, &routed, &cushion).is_ok(),
                "{location:#x}"
            );
        }
        let address_32bit = Plan {
            low_4gib: true,
            ..routed
        };
        assert!(placement(0x0F40_0000, &address_32bit, &cushion).is_ok());
        assert!(matches!(
            placement(0x0F40_0000, &routed, &[(0, LOW_4GIB)]),
            Err(Error::KeptOut { .. })
        ));
        assert!(placement(LOW_4GIB, &routed, &[(0, LOW_4GIB)]).is_ok());
    }

    #[test]
    fn a_kept_out_or_misaligned_gpu_address_is_held_and_retried_and_one_past_2_40_is_refused() {
        let cushion = [(0x0F40_0000, 512 << 20)];
        let finish = 0x0F40_0000 + (512 << 20);
        let routed = Plan {
            backing: Backing::CommittedPin,
            size: ALIGN,
            k0: true,
            low_4gib: false,
            limit_40_bit: true,
            above_4gib: false,
        };
        let mut offered = [0x0F40_0000, finish - ALIGN, 0x0518_1000, finish].into_iter();
        let (at, _, _, skipped) = pin_with_retry(
            ATTEMPTS,
            || Ok((offered.next().unwrap(), ())),
            |location, _| placement(location, &routed, &cushion),
            held,
        )
        .unwrap();
        assert_eq!((at, skipped), (finish, 3));
        let mut offered = [RT_VA_LIMIT, 0x2_0000_0000].into_iter();
        assert!(matches!(
            pin_with_retry(
                ATTEMPTS,
                || Ok((offered.next().unwrap(), ())),
                |at, _| placement(at, &routed, &cushion),
                held
            ),
            Err(Error::Past40Bit { .. })
        ));
    }

    #[test]
    fn a_heap_after_a_misaligned_one_is_padded_by_exactly_the_gap() {
        assert_eq!(pad_to_align(0x0518_1000), 0xF000);
        assert_eq!(pad_to_align(0x2_0057_8000), 0x8000);
        let after_first = 0x0518_1000 + 0x2_0000;
        assert_eq!(after_first + pad_to_align(after_first), 0x051B_0000);
        assert_eq!(pad_to_align(0x051B_0000), 0);
        assert_eq!(pad_to_align(0x0DA0_0000), 0);
    }

    #[test]
    fn bulk_uav_writes_into_a_pinned_range_are_refused_and_copies_stay_in_range() {
        assert!(direct_uav_write(8).is_ok());
        assert!(direct_uav_write(SMALL_UAV_WRITE).is_ok());
        assert!(
            matches!(direct_uav_write(SMALL_UAV_WRITE + 1), Err(Error::BulkUavWrite { bytes }) if bytes == SMALL_UAV_WRITE + 1)
        );
        assert!(matches!(
            direct_uav_write(16 << 20),
            Err(Error::BulkUavWrite { .. })
        ));
        assert!(within(0, ALIGN, ALIGN).is_ok());
        assert!(matches!(
            within(8, ALIGN, ALIGN),
            Err(Error::OutOfRange { .. })
        ));
        assert!(matches!(
            within(u64::MAX, 2, ALIGN),
            Err(Error::OutOfRange { .. })
        ));
    }

    fn held<T>(_: u64, created: T) -> Option<T> {
        Some(created)
    }

    struct Probe(Rc<Cell<usize>>);

    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.set(self.0.get() - 1);
        }
    }

    #[test]
    fn the_retry_holds_collided_gpu_memory_until_one_pins_then_lets_it_all_go() {
        let alive = Rc::new(Cell::new(0));
        let addresses = [0x10_0000u64, 0x20_0000, 0x30_0000, 0x40_0000];
        let mut following = addresses.iter();
        let make = || {
            alive.set(alive.get() + 1);
            Ok((*following.next().unwrap(), Probe(alive.clone())))
        };
        let mut visited = Vec::new();
        let (at, created, pinned, skipped) = pin_with_retry(
            4,
            make,
            |location, _: &Probe| {
                visited.push((location, alive.get()));
                if location < 0x30_0000 {
                    Err(Error::Collision {
                        at: location,
                        error: 487,
                    })
                } else {
                    Ok(location + 1)
                }
            },
            held,
        )
        .unwrap();
        assert_eq!((at, pinned, skipped), (0x30_0000, 0x30_0001, 2));
        assert_eq!(visited, [(0x10_0000, 1), (0x20_0000, 2), (0x30_0000, 3)]);
        assert_eq!(alive.get(), 1);
        drop(created);
        assert_eq!(alive.get(), 0);

        let mut tries = 0;
        let exhausted = pin_with_retry(
            3,
            || {
                alive.set(alive.get() + 1);
                Ok((ALIGN, Probe(alive.clone())))
            },
            |location, _| {
                tries += 1;
                Err::<(), _>(Error::Moved {
                    at: location,
                    got: location + ALIGN,
                })
            },
            |_, _| unreachable!("only a taken CPU range is skipped"),
        );
        let Err(Error::Exhausted {
            attempts: 3,
            first: Some(first),
        }) = exhausted
        else {
            panic!("not exhausted")
        };
        assert!(matches!(*first, Error::Moved { at: ALIGN, got } if got == 2 * ALIGN));
        assert_eq!((tries, alive.get()), (3, 0));
        let said = Error::Exhausted {
            attempts: 3,
            first: Some(first),
        }
        .to_string();
        assert!(
            said.ends_with("the first refused: asked for 0x10000, the system placed 0x20000"),
            "{said}"
        );

        let mut offered = [0x1144_0000u64, 0x1154_0000, LOW_4GIB].into_iter();
        let above = Plan {
            backing: Backing::CommittedPin,
            size: ALIGN,
            k0: true,
            low_4gib: false,
            limit_40_bit: true,
            above_4gib: true,
        };
        let (location, _, _, skipped) = pin_with_retry(
            ATTEMPTS,
            || Ok((offered.next().unwrap(), ())),
            |location, _| placement(location, &above, &[]),
            held,
        )
        .unwrap();
        assert_eq!((location, skipped), (LOW_4GIB, 2));
        let mut offered = [0x1144_0000u64, 0x1154_0000].into_iter();
        let low = pin_with_retry(
            2,
            || Ok((offered.next().unwrap(), ())),
            |location, _| placement(location, &above, &[]),
            held,
        );
        let said = low.err().unwrap().to_string();
        assert!(
            said.ends_with("the first refused: [0x11440000, +0x10000) starts below 4 GiB"),
            "{said}"
        );

        let mut tries = 0;
        let fatal = pin_with_retry(
            5,
            || {
                alive.set(alive.get() + 1);
                Ok((ALIGN, Probe(alive.clone())))
            },
            |_, _| {
                tries += 1;
                Err::<(), _>(Error::Unavailable("VirtualAlloc2"))
            },
            held,
        );
        assert!(matches!(fatal, Err(Error::Unavailable(_))));
        assert_eq!((tries, alive.get()), (1, 0));
    }

    #[test]
    fn a_gpu_only_reservation_is_write_watched_so_a_promoted_range_shows_only_the_pages_written() {
        let _va = VA.lock().unwrap_or_else(|error| error.into_inner());
        if !support_line().virtual_alloc2 {
            eprintln!("SKIP: VirtualAlloc2 is not exported here");
            return;
        }
        let size = 4 * ALIGN;
        for watched in [true, false] {
            let base = free_range(size);
            let reservation = if watched {
                Reservation::watched_at(base, size)
            } else {
                Reservation::at(base, size)
            }
            .unwrap();
            assert_eq!(state(base), (MEM_RESERVE, PAGE_NOACCESS));
            assert!(
                !unsafe {
                    VirtualAlloc(
                        base as *const c_void,
                        size as usize,
                        MEM_COMMIT,
                        PAGE_READWRITE,
                    )
                }
                .is_null()
            );
            let baseline = crate::watch::dirty_4k_spans(base as usize, size as usize, 0);
            assert_eq!(baseline.is_some(), watched);
            unsafe { ptr::write_volatile((base + ALIGN + 8) as *mut u32, 0xD00D) };
            if let Some((since, _)) = baseline {
                let (_, spans) =
                    crate::watch::dirty_4k_spans(base as usize, size as usize, since).unwrap();
                let stored = (ALIGN as usize + 8, ALIGN as usize + 12);
                assert!(
                    spans
                        .iter()
                        .any(|&(left, right)| left <= stored.0 && stored.1 <= right),
                    "{spans:x?}"
                );
                assert!(
                    spans
                        .iter()
                        .map(|&(left, right)| right - left)
                        .sum::<usize>()
                        <= ALIGN as usize,
                    "{spans:x?}"
                );
            }
            drop(reservation);
        }
    }

    #[test]
    fn virtual_alloc2_pins_at_the_exact_address_and_a_taken_range_collides_and_is_skipped() {
        let _va = VA.lock().unwrap_or_else(|error| error.into_inner());
        if !support_line().virtual_alloc2 {
            eprintln!("SKIP: VirtualAlloc2 is not exported here");
            return;
        }
        let earlier = live();
        let base = free_range(4 * ALIGN);
        let first = Reservation::at(base, ALIGN).unwrap();
        assert_eq!(first.range(), (base, ALIGN));
        assert_eq!(state(base), (MEM_RESERVE, PAGE_NOACCESS));
        assert_eq!(live().reservations, earlier.reservations + 1);
        assert!(
            matches!(Reservation::at(base, ALIGN), Err(Error::Collision { at, .. }) if at == base)
        );
        assert!(matches!(
            Reservation::at(base + 1, ALIGN),
            Err(Error::Misaligned { .. })
        ));

        let mut offered = [base, base + 2 * ALIGN].into_iter();
        let (location, (), pin, skipped) = pin_with_retry(
            4,
            || Ok((offered.next().unwrap(), ())),
            |location, ()| Reservation::at(location, 2 * ALIGN),
            held,
        )
        .unwrap();
        assert_eq!(
            (location, skipped, pin.range()),
            (base + 2 * ALIGN, 1, (base + 2 * ALIGN, 2 * ALIGN))
        );
        assert_eq!(state(base + 3 * ALIGN), (MEM_RESERVE, PAGE_NOACCESS));
        assert_eq!(live().reservations, earlier.reservations + 2);
        drop(pin);
        drop(first);
        assert_eq!(state(base).0, MEM_FREE);
        assert_eq!(state(base + 2 * ALIGN).0, MEM_FREE);
        assert_eq!(live(), earlier);
    }

    #[test]
    fn a_pinned_section_maps_at_its_address_and_tears_down_in_reverse_order_without_leaks() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::{D3D12_HEAP_DESC, D3D12CreateDevice};
        use windows_sys::Win32::System::Memory::{FILE_MAP_ALL_ACCESS, MapViewOfFile};
        let _va = VA.lock().unwrap_or_else(|error| error.into_inner());
        let support_line_result = support_line();
        if !(support_line_result.virtual_alloc2 && support_line_result.map_view_of_file3) {
            eprintln!("SKIP: VirtualAlloc2 or MapViewOfFile3 is not exported here");
            return;
        }
        let earlier = live();
        let size = 2 * ALIGN;
        let section = Section::new(size).unwrap();
        let at = free_range(size);
        let resource_view = section.map_at(at).unwrap();
        assert_eq!(resource_view.range(), (at, size));
        assert_eq!(
            live(),
            Live {
                sections: earlier.sections + 1,
                views: earlier.views + 1,
                ..earlier
            }
        );
        assert!(matches!(section.map_at(at), Err(Error::Collision { .. })));
        assert_eq!(
            live(),
            Live {
                sections: earlier.sections + 1,
                views: earlier.views + 1,
                ..earlier
            }
        );

        unsafe { ptr::write_volatile((at + ALIGN + 8) as *mut u32, 0xA5A5_5A5A) };
        let another =
            unsafe { MapViewOfFile(section.handle(), FILE_MAP_ALL_ACCESS, 0, 0, size as usize) };
        assert!(!another.Value.is_null());
        assert_eq!(
            unsafe {
                ptr::read_volatile((another.Value as usize + ALIGN as usize + 8) as *const u32)
            },
            0xA5A5_5A5A
        );
        unsafe { UnmapViewOfFile(another) };

        let mut device: Option<ID3D12Device> = None;
        let pieces = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }
            .ok()
            .and(device)
            .and_then(|device| {
                let descriptor = D3D12_HEAP_DESC {
                    SizeInBytes: ALIGN,
                    Properties: heap_properties(D3D12_HEAP_TYPE_DEFAULT),
                    ..Default::default()
                };
                let mut heap: Option<ID3D12Heap> = None;
                unsafe { device.CreateHeap(&descriptor, &mut heap) }.ok()?;
                let heap = heap?;
                let mut resource: Option<ID3D12Resource> = None;
                unsafe {
                    device.CreatePlacedResource(
                        &heap,
                        0,
                        &buffer_desc(ALIGN, D3D12_RESOURCE_FLAG_NONE),
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut resource,
                    )
                }
                .ok()?;
                Some((resource?, heap))
            });
        eprintln!(
            "reverse va teardown test: D3D12 heap and placed buffer {}",
            if pieces.is_some() {
                "made"
            } else {
                "unavailable, CPU parts only"
            }
        );
        let d3d = pieces.is_some();
        let (resource, heap) = pieces.unzip();
        let pinned = PinnedMapping {
            view: Some(resource_view),
            resource,
            heap,
            section: Some(section),
            at,
            size,
        };
        assert!(matches!(
            pinned.uav_target(0, SMALL_UAV_WRITE + 1),
            Err(Error::BulkUavWrite { .. })
        ));
        assert_eq!(pinned.uav_target(16, 8).unwrap(), at + 16);
        STEPS.with(|v| v.borrow_mut().clear());
        drop(pinned);
        let steps = STEPS.with(|v| mem::take(&mut *v.borrow_mut()));
        if d3d {
            assert_eq!(
                steps,
                [
                    Step::UnmapView,
                    Step::ReleaseResource,
                    Step::ReleaseHeap,
                    Step::CloseSection
                ]
            );
        } else {
            assert_eq!(steps, [Step::UnmapView, Step::CloseSection]);
        }
        assert_eq!(state(at).0, MEM_FREE);
        assert_eq!(live(), earlier);
    }

    #[test]
    fn a_gpu_only_pin_lets_go_of_its_harvest_range_then_its_reservation_then_its_buffer() {
        let _va = VA.lock().unwrap_or_else(|error| error.into_inner());
        if !support_line().virtual_alloc2 {
            eprintln!("SKIP: VirtualAlloc2 is not exported here");
            return;
        }
        let earlier = live();
        let location = free_range(ALIGN);
        let pin = GpuOnlyPin {
            backing: Backing::ReservedPin,
            harvested: true,
            reservation: Some(Reservation::at(location, ALIGN).unwrap()),
            resource: None,
            at: location,
            size: ALIGN,
        };
        assert_eq!(state(location), (MEM_RESERVE, PAGE_NOACCESS));
        STEPS.with(|v| v.borrow_mut().clear());
        drop(pin);
        assert_eq!(
            STEPS.with(|v| mem::take(&mut *v.borrow_mut())),
            [Step::UnregisterHarvest, Step::ReleaseReservation]
        );
        assert_eq!(state(location).0, MEM_FREE);
        assert_eq!(live(), earlier);
    }

    #[test]
    fn every_class_served_on_the_wine_device_keeps_its_k0_promise_and_gives_everything_back() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::D3D12CreateDevice;
        let _va = VA.lock().unwrap_or_else(|error| error.into_inner());
        let support_line_result = support_line();
        let mut device: Option<ID3D12Device> = None;
        let Some(device) = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }
            .ok()
            .and(device)
        else {
            eprintln!("SKIP: no D3D12 device here");
            return;
        };
        let va = ReverseVa::on_device(&device);
        eprintln!("reverse va wine caps {:?}", va.caps());
        let earlier = live();
        let upload = va
            .allocate(&Request::new(CpuAccessClass::CpuWriteOnly, 1000))
            .expect("an UPLOAD buffer on any device");
        assert_eq!(
            (upload.size(), upload.backing()),
            (
                ALIGN,
                if va.caps().gpu_upload_heap {
                    Backing::GpuUpload
                } else {
                    Backing::Upload
                }
            )
        );
        assert!(upload.cpu().is_some_and(|value| !value.is_null()) && upload.gpu_va() != 0);
        let requests = [
            Request::new(CpuAccessClass::GpuOnly, ALIGN),
            Request {
                reserved: true,
                ..Request::new(CpuAccessClass::GpuOnly, 4 * ALIGN)
            },
            Request::new(CpuAccessClass::CpuRead, ALIGN),
            Request::new(CpuAccessClass::CpuReadWrite, 2 * ALIGN),
            Request {
                require_k0: true,
                ..Request::new(CpuAccessClass::CpuWriteOnly, ALIGN)
            },
        ];
        let mut served = Vec::new();
        for request in requests {
            match va.allocate(&request) {
                Ok(a) => {
                    eprintln!(
                        "reverse va wine {:?} {:#x}: {:?} at {:#x}",
                        request.class,
                        request.size,
                        a.backing(),
                        a.gpu_va()
                    );
                    assert!(a.k0(), "{request:?}");
                    assert_eq!(a.size(), request.size);
                    match a.cpu() {
                        None => assert_eq!(state(a.gpu_va()), (MEM_RESERVE, PAGE_NOACCESS)),
                        Some(cpu) => {
                            assert_eq!(cpu as u64, a.gpu_va());
                            unsafe { ptr::write_volatile(cpu.cast::<u64>(), 0x5EED) };
                            assert_eq!(unsafe { ptr::read_volatile(cpu.cast::<u64>()) }, 0x5EED);
                        }
                    }
                    served.push(a.gpu_va());
                    drop(a);
                    assert_eq!(state(*served.last().unwrap()).0, MEM_FREE);
                }
                Err(error) => eprintln!(
                    "reverse va wine {:?} {:#x}: not served here: {error}",
                    request.class, request.size
                ),
            }
            assert_eq!(live(), earlier);
        }
        eprintln!(
            "reverse va wine: {} of {} K = 0 classes served (VirtualAlloc2={} MapViewOfFile3={})",
            served.len(),
            requests.len(),
            support_line_result.virtual_alloc2,
            support_line_result.map_view_of_file3
        );
        drop(upload);
        assert_eq!(live(), earlier);
    }

    #[test]
    #[ignore = "requires native D3D12 hardware (GB202 hardware); run in isolation"]
    fn reverse_va_gb202_hardware_smoke() {
        use windows::Win32::Foundation::HANDLE as EventHandle;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_FENCE_FLAG_NONE,
            D3D12CreateDevice, ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue,
            ID3D12Fence,
        };
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
        };
        let private = || {
            let mut zeroed_result: PROCESS_MEMORY_COUNTERS_EX = unsafe { mem::zeroed() };
            zeroed_result.cb = size_of_val(&zeroed_result) as u32;
            assert_ne!(
                unsafe {
                    K32GetProcessMemoryInfo(
                        GetCurrentProcess(),
                        (&raw mut zeroed_result).cast(),
                        zeroed_result.cb,
                    )
                },
                0
            );
            zeroed_result.PrivateUsage
        };
        let support_line_result = support_line();
        assert!(support_line_result.virtual_alloc2 && support_line_result.map_view_of_file3);
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("a D3D12 device");
        let device = device.unwrap();
        let va = ReverseVa::on_device(&device);
        eprintln!("caps {:?}", va.caps());
        let earlier = live();

        let low = va
            .allocate(&Request {
                reserved: true,
                address_32bit: true,
                require_k0: true,
                ..Request::new(CpuAccessClass::GpuOnly, 256 << 20)
            })
            .expect("an early low-4-GiB reserved GPU-only pin (0x0F400000 in report 03)");
        eprintln!("low 4 GiB GPU-only at {:#x}", low.gpu_va());
        assert!(low.k0() && fits_low_4gib(low.gpu_va(), 256 << 20) && low.cpu().is_none());
        assert_eq!(state(low.gpu_va()), (MEM_RESERVE, PAGE_NOACCESS));

        let committed_before = private();
        let arena = va
            .allocate(&Request {
                reserved: true,
                ..Request::new(CpuAccessClass::GpuOnly, 4 << 30)
            })
            .expect("a 4 GiB reserved pin");
        eprintln!(
            "4 GiB reserved GPU-only at {:#x}, private usage delta {}",
            arena.gpu_va(),
            private() as i64 - committed_before as i64
        );
        assert!(
            arena.k0()
                && arena.backing() == Backing::ReservedPin
                && arena.gpu_va() + arena.size() <= RT_VA_LIMIT
        );
        assert!(
            private() < committed_before + (64 << 20),
            "a reserve-only pin commits no host RAM"
        );

        let size = 16u64 << 20;
        let source = va
            .allocate(&Request::new(CpuAccessClass::CpuReadWrite, size))
            .expect("a pinned read-write mapping");
        let target = va
            .allocate(&Request::new(CpuAccessClass::CpuRead, size))
            .expect("a pinned read mapping");
        for item in [&source, &target] {
            assert!(
                item.k0() && item.cpu() == Some(item.gpu_va() as *mut u8),
                "K = 0 at {:#x}",
                item.gpu_va()
            );
        }
        let data_words = (size / 4) as usize;
        let src = unsafe {
            std::slice::from_raw_parts_mut(source.cpu().unwrap().cast::<u32>(), data_words)
        };
        for (index, w) in src.iter_mut().enumerate() {
            *w = (index as u32).wrapping_mul(0x9E37_79B9) ^ 0x1234_5678;
        }
        let vram = va
            .allocate(&Request::new(CpuAccessClass::GpuOnly, size))
            .expect("a DEFAULT buffer");

        let queue: ID3D12CommandQueue = unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
        }
        .unwrap();
        let allocator: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.unwrap();
        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        let run = |number: u64, record: &dyn Fn(&ID3D12GraphicsCommandList)| {
            unsafe { allocator.Reset() }.unwrap();
            let list: ID3D12GraphicsCommandList = unsafe {
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
            }
            .unwrap();
            record(&list);
            unsafe { list.Close() }.unwrap();
            unsafe {
                queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())])
            };
            unsafe { queue.Signal(&fence, number) }.unwrap();
            unsafe { fence.SetEventOnCompletion(number, EventHandle::default()) }.unwrap();
        };
        run(1, &|list| unsafe {
            list.CopyBufferRegion(
                vram.resource().unwrap(),
                0,
                source.resource().unwrap(),
                0,
                size,
            )
        });
        let Allocation::Pinned(pinned) = &target else {
            panic!("a pinned mapping")
        };
        run(2, &|list| {
            copy_from_default_to_pinned(list, pinned, 0, vram.resource().unwrap(), 0, size).unwrap()
        });
        let dst =
            unsafe { std::slice::from_raw_parts(target.cpu().unwrap().cast::<u32>(), data_words) };
        let mismatches = src
            .iter()
            .zip(dst)
            .filter(|(left, right)| left != right)
            .count();
        assert_eq!(mismatches, 0, "pinned -> DEFAULT -> pinned round trip");
        assert!(matches!(
            pinned.uav_target(0, size),
            Err(Error::BulkUavWrite { .. })
        ));

        let write_only = va
            .allocate(&Request::new(CpuAccessClass::CpuWriteOnly, 64 << 20))
            .expect("a write-only buffer");
        eprintln!(
            "write-only backing {:?}, K = 0: {}",
            write_only.backing(),
            write_only.k0()
        );
        assert_eq!(
            write_only.backing(),
            if va.caps().gpu_upload_heap {
                Backing::GpuUpload
            } else {
                Backing::Upload
            }
        );
        let strict = va
            .allocate(&Request {
                require_k0: true,
                ..Request::new(CpuAccessClass::CpuWriteOnly, size)
            })
            .expect("a K = 0 write-only mapping");
        assert!(strict.k0() && strict.backing() == Backing::PinnedFileMapping);

        drop((low, arena, source, target, vram, write_only, strict));
        assert_eq!(live(), earlier);
    }

    #[test]
    fn a_taken_cpu_range_is_handed_to_the_skip_which_lets_the_refused_memory_go_before_blocking() {
        let alive = Rc::new(Cell::new(0));
        let blocked = Cell::new(false);
        let make = || {
            alive.set(alive.get() + 1);
            Ok((
                if blocked.get() {
                    0x50_0000u64
                } else {
                    0x10_0000
                },
                Probe(alive.clone()),
            ))
        };
        let mut skips = Vec::new();
        let (location, created, pinned, retained) = pin_with_retry(
            3,
            make,
            |location, _: &Probe| {
                if location == 0x10_0000 {
                    Err(Error::Collision {
                        at: location,
                        error: 487,
                    })
                } else {
                    Ok(location)
                }
            },
            |location, created| {
                let earlier = alive.get();
                drop(created);
                skips.push((location, earlier, alive.get()));
                blocked.set(true);
                None
            },
        )
        .unwrap();
        assert_eq!((location, pinned, retained), (0x50_0000, 0x50_0000, 0));
        assert_eq!(skips, [(0x10_0000, 1, 0)]);
        assert_eq!(alive.get(), 1);
        drop(created);

        let mut requested = 0;
        let unskipped = pin_with_retry(
            3,
            || {
                alive.set(alive.get() + 1);
                Ok((0x10_0000u64, Probe(alive.clone())))
            },
            |location, _| {
                Err::<(), _>(Error::Collision {
                    at: location,
                    error: 487,
                })
            },
            |_, created| {
                requested += 1;
                Some(created)
            },
        );
        assert!(matches!(
            unskipped,
            Err(Error::Exhausted { attempts: 3, .. })
        ));
        assert_eq!((requested, alive.get()), (3, 0));
    }

    struct FirstFit(Rc<RefCell<Vec<(u64, u64)>>>, u64);

    impl Drop for FirstFit {
        fn drop(&mut self) {
            self.0
                .borrow_mut()
                .retain(|&(location, _)| location != self.1);
        }
    }

    fn first_fit(consumed: &Rc<RefCell<Vec<(u64, u64)>>>, size: u64) -> (u64, FirstFit) {
        let mut claimed = consumed.borrow_mut();
        claimed.sort_unstable();
        let mut location = 0;
        for &(item, this_item) in claimed.iter() {
            if location + size <= item {
                break;
            }
            location = location.max(this_item);
        }
        claimed.push((location, location + size));
        (location, FirstFit(consumed.clone(), location))
    }

    #[test]
    fn a_taken_span_is_filled_from_its_start_to_its_end_and_the_space_below_it_is_given_back() {
        let consumed = Rc::new(RefCell::new(vec![
            (0, 0x1000_0000u64),
            (0x1002_0000, 0x1004_0000),
        ]));
        let (begin, finish) = (0x1004_0000u64, 0x1448_0000u64);
        let retained = fill_span(begin, finish, MOST_LOW_BLOCKS, |size| {
            Some(first_fit(&consumed, size))
        });
        assert!(
            retained
                .iter()
                .all(|(size, created)| created.1 >= begin && created.1 + size <= finish),
            "{:x?}",
            consumed.borrow()
        );
        assert_eq!(
            retained.iter().map(|(size, _)| size).sum::<u64>(),
            finish - begin
        );
        assert_eq!(consumed.borrow().len(), retained.len() + 2);
        assert_eq!(first_fit(&consumed, ALIGN).0, 0x1000_0000);
        assert_eq!(first_fit(&consumed, 1 << 20).0, finish);
        drop(retained);
        assert_eq!(first_fit(&consumed, 1 << 20).0, begin);

        let consumed = Rc::new(RefCell::new(vec![(0, 0x1004_0000u64)]));
        assert!(fill_span(begin, finish, 2, |size| Some(first_fit(&consumed, size))).len() <= 2);
        assert!(fill_span(begin, finish, MOST_LOW_BLOCKS, |_| None::<(u64, ())>).is_empty());
    }

    #[test]
    fn a_taken_span_runs_from_the_first_taken_page_through_every_taken_region_after_it() {
        let _va = VA.lock().unwrap_or_else(|error| error.into_inner());
        let base = free_range(8 * ALIGN);
        let reserve = |location: u64, size: u64| {
            let actual = unsafe {
                VirtualAlloc(
                    location as *const c_void,
                    size as usize,
                    MEM_RESERVE,
                    PAGE_NOACCESS,
                )
            } as u64;
            assert_eq!(actual, location);
        };
        reserve(base + 2 * ALIGN, 2 * ALIGN);
        reserve(base + 4 * ALIGN, ALIGN);
        let span =
            |location: u64, size: u64| taken_in(location, size).map(|item| (item.lo, item.hi));
        assert_eq!(
            span(base, 8 * ALIGN),
            Some((base + 2 * ALIGN, base + 5 * ALIGN))
        );
        assert_eq!(
            span(base + 3 * ALIGN, ALIGN),
            Some((base + 3 * ALIGN, base + 5 * ALIGN))
        );
        assert_eq!(span(base, 2 * ALIGN), None);
        assert_eq!(span(base + 5 * ALIGN, 3 * ALIGN), None);
        let claimed = taken_in(base, 8 * ALIGN).unwrap();
        assert_eq!((claimed.base, claimed.kind), (base + 2 * ALIGN, 0x2_0000));
        for location in [base + 2 * ALIGN, base + 4 * ALIGN] {
            assert_ne!(
                unsafe { VirtualFree(location as *mut c_void, 0, MEM_RELEASE) },
                0
            );
        }
        assert_eq!(span(base, 8 * ALIGN), None);
    }

    fn info(base: u64, size: u64, current_state: u32) -> MEMORY_BASIC_INFORMATION {
        MEMORY_BASIC_INFORMATION {
            BaseAddress: base as *mut c_void,
            AllocationBase: base as *mut c_void,
            RegionSize: size as usize,
            State: current_state,
            Type: if current_state == MEM_FREE {
                0
            } else {
                0x2_0000
            },
            ..unsafe { mem::zeroed() }
        }
    }

    fn walker(claimed: &[(u64, u64)]) -> impl FnMut(u64) -> Option<MEMORY_BASIC_INFORMATION> + '_ {
        move |location| match claimed
            .iter()
            .find(|&&(base, size)| (base..base + size).contains(&location))
        {
            Some(&(base, size)) => Some(info(base, size, MEM_RESERVE)),
            None => {
                let following = claimed
                    .iter()
                    .map(|&(base, _)| base)
                    .filter(|&base| base > location)
                    .min()
                    .unwrap_or(USER_VA_END);
                Some(info(location, following - location, MEM_FREE))
            }
        }
    }

    const TAKEN_AT: u64 = 0x16_0000_0000;

    #[test]
    fn a_taken_span_past_16_gib_is_kept_and_stepped_over_by_reserved_buffers_within_the_block_budget()
     {
        let claimed = [(TAKEN_AT, 12 << 30), (TAKEN_AT + (12 << 30), 8 << 30)];
        let span = taken_by(TAKEN_AT, 1 << 20, walker(&claimed)).expect("a 20 GiB taken span");
        assert_eq!(
            span,
            Taken {
                lo: TAKEN_AT,
                hi: TAKEN_AT + (20 << 30),
                base: TAKEN_AT,
                state: MEM_RESERVE,
                kind: 0x2_0000,
                capped: false
            }
        );
        let span = within_budget(span, 0).unwrap();

        let consumed = Rc::new(RefCell::new(vec![(0, TAKEN_AT)]));
        let skips = Skips::new();
        let (first, retained) = step_over(&skips, span, 0, |size| Some(first_fit(&consumed, size)));
        assert_eq!(first, 0);
        assert!(
            retained
                .iter()
                .all(|(size, created)| created.1 >= span.lo && created.1 + size <= span.hi)
        );
        assert_eq!(retained.len(), 20);
        assert_eq!(
            (skips.count.load(Relaxed), skips.bytes.load(Relaxed)),
            (1, 20 << 30)
        );
        assert_eq!(first_fit(&consumed, 1 << 20).0, TAKEN_AT + (20 << 30));
    }

    #[test]
    fn a_huge_taken_span_is_stepped_over_in_bounded_chunks_that_stop_at_the_byte_and_block_budgets()
    {
        let looked = Cell::new(0);
        let gib_regions = |location: u64| {
            looked.set(looked.get() + 1);
            let base = location & !((1 << 30) - 1);
            Some(info(
                base,
                if base < TAKEN_AT + (1 << 40) {
                    1 << 30
                } else {
                    1 << 20
                },
                if base < TAKEN_AT + (1 << 40) {
                    MEM_RESERVE
                } else {
                    MEM_FREE
                },
            ))
        };
        let span = taken_by(TAKEN_AT, 1 << 20, gib_regions).unwrap();
        assert_eq!(
            (span.lo, span.hi, span.capped),
            (TAKEN_AT, TAKEN_AT + MOST_TAKEN_SPAN, true)
        );
        assert_eq!(looked.get(), (MOST_TAKEN_SPAN >> 30) as usize);

        looked.set(0);
        let page_regions = |location: u64| {
            looked.set(looked.get() + 1);
            Some(info(location / ALIGN * ALIGN, ALIGN, MEM_RESERVE))
        };
        let span = taken_by(TAKEN_AT, 1 << 20, page_regions).unwrap();
        assert_eq!(
            (span.hi - span.lo, span.capped, looked.get()),
            (MOST_TAKEN_REGIONS as u64 * ALIGN, true, MOST_TAKEN_REGIONS)
        );
        looked.set(0);
        assert_eq!(
            taken_by(TAKEN_AT, 1 << 40, |location| {
                looked.set(looked.get() + 1);
                Some(info(location, 0, MEM_FREE))
            }),
            None
        );
        assert_eq!(looked.get(), MOST_TAKEN_REGIONS);

        let consumed = Rc::new(RefCell::new(vec![(0, TAKEN_AT)]));
        let skips = Skips::new();
        let mut retained = Vec::new();
        let mut taken_at = TAKEN_AT;
        let mut retries = 0;
        while let Some(span) = taken_by(taken_at, 1 << 20, gib_regions)
            .and_then(|value| within_budget(value, skips.bytes.load(Relaxed)))
        {
            retries += 1;
            assert!(retries <= ATTEMPTS, "stepping never stopped");
            let (_, blocks) = step_over(&skips, span, retained.len(), |size| {
                Some(first_fit(&consumed, size))
            });
            retained.extend(blocks);
            taken_at = first_fit(&consumed, ALIGN).0;
        }
        assert_eq!(retries as u64, MOST_SKIPPED_BYTES / MOST_TAKEN_SPAN);
        assert_eq!(
            (skips.count.load(Relaxed), skips.bytes.load(Relaxed)),
            (retries as u64, MOST_SKIPPED_BYTES)
        );
        assert!(retained.len() <= MOST_HELD_BLOCKS);

        let consumed = Rc::new(RefCell::new(vec![(0, TAKEN_AT)]));
        let skips = Skips::new();
        let span = Taken {
            lo: TAKEN_AT,
            hi: TAKEN_AT + MOST_TAKEN_SPAN,
            ..Taken::default()
        };
        let (_, near_full) = step_over(&skips, span, MOST_HELD_BLOCKS - 3, |size| {
            Some(first_fit(&consumed, size))
        });
        assert_eq!(near_full.len(), 3);
        let (_, full) = step_over(&skips, span, MOST_HELD_BLOCKS, |size| {
            Some(first_fit(&consumed, size))
        });
        assert!(full.is_empty());
    }

    #[test]
    fn each_kind_of_collision_is_noted_once_whether_it_was_skipped_capped_or_left() {
        let located = Taken {
            lo: TAKEN_AT,
            hi: TAKEN_AT + ALIGN,
            ..Taken::default()
        };
        let capped = Taken {
            capped: true,
            ..located
        };
        assert_eq!(noted_kind(Some(located), Some((1, ALIGN))), NOTED_COLLISION);
        assert_eq!(
            noted_kind(Some(capped), Some((1, ALIGN))),
            NOTED_COLLISION | NOTED_CAPPED
        );
        assert_eq!(noted_kind(None, None), NOTED_COLLISION | NOTED_UNSKIPPED);
        assert_eq!(
            noted_kind(Some(located), None),
            NOTED_COLLISION | NOTED_UNSKIPPED
        );
        assert_eq!(within_budget(located, MOST_SKIPPED_BYTES), None);
        assert_eq!(
            within_budget(
                Taken {
                    hi: TAKEN_AT + (2 << 30),
                    ..located
                },
                MOST_SKIPPED_BYTES - (1 << 30)
            ),
            Some(Taken {
                hi: TAKEN_AT + (1 << 30),
                capped: true,
                ..located
            })
        );
    }

    #[test]
    #[ignore = "requires native D3D12 hardware (GB202 hardware); run in isolation"]
    fn a_taken_cpu_range_at_the_next_gpu_address_is_stepped_over_with_no_memory_committed_on_gb202()
    {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::D3D12CreateDevice;
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
            IDXGIAdapter3, IDXGIFactory4,
        };
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("a D3D12 device");
        let device = device.unwrap();
        let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1() }.unwrap();
        let adapter: IDXGIAdapter3 =
            unsafe { factory.EnumAdapterByLuid(device.GetAdapterLuid()) }.unwrap();
        let local = || {
            let mut details = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            unsafe {
                adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut details)
            }
            .unwrap();
            details.CurrentUsage as i64
        };
        let va = ReverseVa::on_device(&device);
        va.block_low_4gib();
        let request = Request {
            reserved: true,
            require_k0: true,
            above_4gib: true,
            ..Request::new(CpuAccessClass::GpuOnly, 1 << 20)
        };
        for claimed in [ALIGN, 64 << 20, 1 << 30] {
            let probe = va.reserved_buffer(1 << 20).unwrap();
            let following = unsafe { probe.GetGPUVirtualAddress() };
            drop(probe);
            let squatter =
                Reservation::at(following, claimed).expect("the CPU range at the next GPU address");
            let (skips, earlier) = (taken_skipped().0, local());
            let pinned = va
                .allocate(&request)
                .expect("a GPU-only pin past the taken CPU range");
            let grew = local() - earlier;
            eprintln!(
                "taken {claimed:#x} at {following:#x}: pinned at {:#x}, skips {}, local usage {grew:+} bytes",
                pinned.gpu_va(),
                taken_skipped().0 - skips
            );
            assert!(
                taken_skipped().0 > skips,
                "the driver did not offer {following:#x} again"
            );
            assert!(pinned.k0() && pinned.gpu_va() >= following + claimed);
            assert!(
                grew <= 2 << 20,
                "stepping over a taken range committed {grew} bytes of video memory"
            );
            drop((pinned, squatter));
        }
    }
}
