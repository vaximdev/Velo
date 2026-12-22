//! `xmem.dll`: console memory, served from host memory. The GPU side works
//! from CPU addresses (unified memory), so memory types and bandwidth
//! classes change nothing here; what constrains addresses (alignment,
//! 2 MiB pages, address-bit limits) is honoured.
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::runtime;
use std::alloc::{Layout, alloc, dealloc};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::ffi::c_void;
use std::io;
use std::mem;
use std::ptr;
use std::ptr::NonNull;
use std::slice;
use std::sync::Once;
use std::sync::TryLockError;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use velo_core::large_pages;
use velo_gpu::MappingCall;
use velo_gpu::ViewShort;
use velo_gpu::console;
use velo_gpu::inplace;
use velo_gpu::regions;
use velo_gpu::wcdemand;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_COMMITMENT_LIMIT, ERROR_NOT_ENOUGH_MEMORY, ERROR_OUTOFMEMORY, GetLastError,
    HANDLE, INVALID_HANDLE_VALUE, SetLastError,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3,
    MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_READWRITE, SEC_COMMIT,
    SEC_RESERVE, UnmapViewOfFile2, VirtualAlloc, VirtualAlloc2, VirtualFree, VirtualQueryEx,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
    PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::core::BOOL;

use crate::{HleModule, hle_export};

const MIB: usize = 1 << 20;

/// Standard memory the title has handed to the system.
static TRANSFERRED: AtomicUsize = AtomicUsize::new(0);

// Console additions to the host's flags.
/// 2 MiB pages; the host reads this bit as large pages, which need a
/// privilege.
const PAGES_2M: u32 = 0x2000_0000;
/// With `PAGES_2M`: 64 KiB pages; the host reads it as AWE memory.
const PAGES_64K_BIT: u32 = 0x40_0000;
const PAGES_64K: u32 = PAGES_2M | PAGES_64K_BIT;
/// The host's protection constants and `PAGE_GUARD`. Above them the console
/// adds GPU access bits (0x800-0x40000). Write-combining and uncached are
/// dropped too: our GPU side reads this memory through the CPU.
const HOST_PROTECTION: u32 = 0x1ff;
/// XMem flags of memory both processors reach: all of ours.
const GRAPHICS: u64 = 3;
/// XMem flag bit of 32-bit graphics memory.
const ADDRESS_32BIT: u64 = 4;
/// The host's write watching (not in windows-sys' memory module).
const MEM_WRITE_WATCH: u32 = 0x20_0000;
/// With `MEM_RELEASE`: joins placeholders that lie side by side (not in
/// windows-sys' memory module).
const MEM_COALESCE_PLACEHOLDERS: u32 = 0x1;

/// Virtual address space reserved below 4 GiB before `D3D12CreateDevice` runs,
/// so AMD's `amdxc64.dll` cannot exhaust the low 4 GiB before the title's
/// `ADDRESS_32BIT` `XMemVirtualAlloc` (185 MiB descriptor heap) runs.
static LOW4G_CUSHION: Mutex<Option<usize>> = Mutex::new(None);
static LOW4G_WINDOW: OnceLock<(usize, usize)> = OnceLock::new();

/// The span first reserved below 4 GiB for 32-bit title allocations, as `(start, bytes)`; kept after a 32-bit
/// allocation takes it over.
pub fn low4g_window() -> Option<(usize, usize)> {
    LOW4G_WINDOW.get().copied()
}

/// Reserves a 512 MiB virtual-only (`MEM_RESERVE`, zero commit) cushion below
/// 4 GiB before the host D3D12 device is created. Released automatically if a
/// 32-bit `XMemVirtualAlloc` needs the space.
pub fn reserve_low4g_cushion() {
    let mut slot = LOW4G_CUSHION
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if slot.is_some() {
        return;
    }
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: ptr::null_mut(),
        HighestEndingAddress: u32::MAX as usize as *mut c_void,
        Alignment: 0,
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    for mb in [512usize, 384, 256] {
        // SAFETY: reserves virtual address space only (no commit).
        let at = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                ptr::null(),
                mb * MIB,
                MEM_RESERVE,
                PAGE_NOACCESS,
                &mut parameter,
                1,
            )
        };
        if !at.is_null() {
            *slot = Some(at as usize);
            let _ = LOW4G_WINDOW.set((at as usize, mb * MIB));
            tracing::info!(
                at = format_args!("{at:p}"),
                size_mb = mb,
                "xmem: reserved low-4GiB cushion for 32-bit title allocations"
            );
            return;
        }
    }
}

fn allocate_with_cushion(
    cushion: &Mutex<Option<usize>>,
    base: *mut c_void,
    flag_bits: u64,
    mut allocate: impl FnMut() -> Result<*mut c_void, u32>,
) -> Result<*mut c_void, u32> {
    if !base.is_null() || flag_bits & ADDRESS_32BIT == 0 {
        return allocate();
    }
    // Serialize low-address requests through the retry so another title
    // allocation cannot take the freed span before this request uses it.
    let mut retained = cushion
        .lock()
        .unwrap_or_else(|this_error| this_error.into_inner());
    if retained.is_none() {
        drop(retained);
        return allocate();
    }
    let first = allocate();
    let (Err(ERROR_NOT_ENOUGH_MEMORY | ERROR_OUTOFMEMORY), Some(location)) = (first, *retained)
    else {
        return first;
    };
    // SAFETY: only the base of our own private reservation is stored here.
    if unsafe { VirtualFree(location as *mut c_void, 0, MEM_RELEASE) } == 0 {
        // SAFETY: VirtualFree just failed on this thread.
        let error = unsafe { GetLastError() };
        tracing::warn!(error, "xmem: could not release low address space");
        return first;
    }
    *retained = None;
    let result = allocate();
    drop(retained);
    tracing::info!(
        recovered = result.is_ok(),
        "xmem: released low address space and retried 32-bit allocation"
    );
    result
}

/// The addresses XMem `flags` allow, first and last: the low 4 GiB for
/// 32-bit memory; else from 4 GiB (kept for 32-bit requests, which the
/// title's big pools would otherwise crowd out) up to 46 down to 40 bits
/// from the field at bit 12, or 40 bits without one: the console keeps
/// title memory there, and its ray-tracing structures must be (
/// the title's BVH builder refuses one above; the title asks for its GPU heap
/// with no field). Decision 0001.
fn address_range(flag_bits: u64) -> (usize, usize) {
    let bit_pattern = match (flag_bits & ADDRESS_32BIT, flag_bits >> 12 & 7) {
        (0, 0) => 40,
        (0, field) => 47 - field,
        _ => return (0, u32::MAX as usize),
    };
    (1 << 32, (1 << bit_pattern) - 1)
}

pub extern "system" fn XMemVirtualAlloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    let (asked_kind, asked_protect) = (kind, protect);
    let (lowest, highest) = address_range(flags);
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if kind & (PAGES_2M | PAGES_64K_BIT) == PAGES_2M {
            2 * MIB
        } else {
            0
        },
    };
    let mut protect = match protect & HOST_PROTECTION {
        0 => PAGE_NOACCESS,
        p => p,
    };
    // A reservation of 64 KiB pages takes physical pages later
    // (`XMemMapPhysicalPages`); on the host only a placeholder can.
    // shortcut: committing part of such a reservation later would fail
    // (the title's 23 calls never do); replace that part of the
    // placeholder then.
    let placeholder = kind & PAGES_64K == PAGES_64K && kind & MEM_COMMIT == 0;
    if placeholder {
        if kind & MEM_REPLACE_PLACEHOLDER != 0 {
            // Part of a placeholder the title split: it stays one.
            regions::reserved(base as usize, size, asked_kind, flags, asked_protect, true);
            return base;
        }
        protect = PAGE_NOACCESS;
    }
    let mut kind = kind & !(PAGES_2M | PAGES_64K_BIT);
    // The write-combined heap is committed as the title allocates from it
    // (`velo_gpu::wcdemand`), where its allocator's entries are hooked.
    let on_demand = base.is_null() && wcdemand::on_demand(asked_kind, flags, asked_protect);
    if on_demand {
        kind &= !MEM_COMMIT;
    }
    if placeholder {
        kind |= MEM_RESERVE | MEM_RESERVE_PLACEHOLDER;
    }
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    // Address requirements apply to reservations at an address of our choice.
    let constrained = base.is_null();
    if constrained {
        kind |= MEM_RESERVE;
        // The GPU side copies only the pages the title wrote since its last
        // copy (`velo_gpu`, decision 0007); placeholders cannot be
        // watched (their physical-page views are copied whole).
        if kind & MEM_RESERVE_PLACEHOLDER == 0 {
            kind |= MEM_WRITE_WATCH;
        }
    }
    let at = match allocate_with_cushion(&LOW4G_CUSHION, base, flags, || {
        // SAFETY: the title's own arguments, cleaned of console bits; the
        // parameter points at `requirements`, which outlives the call.
        let location = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                base,
                size,
                kind,
                protect,
                if constrained {
                    &mut parameter
                } else {
                    ptr::null_mut()
                },
                constrained.into(),
            )
        };
        if location.is_null() {
            // SAFETY: read this thread's error before any logging or cleanup.
            Err(unsafe { GetLastError() })
        } else {
            Ok(location)
        }
    }) {
        Ok(location) => location,
        Err(error) => {
            tracing::warn!(
                base = format_args!("{base:p}"),
                size,
                size_mb = size / MIB,
                asked_kind = format_args!("{asked_kind:#x}"),
                kind = format_args!("{kind:#x}"),
                flags = format_args!("{flags:#x}"),
                lowest = format_args!("{lowest:#x}"),
                highest = format_args!("{highest:#x}"),
                error,
                "XMemVirtualAlloc: failed"
            );
            if base.is_null() && flags & ADDRESS_32BIT != 0 {
                log_low4g_map();
            }
            // SAFETY: restore the allocation error for the title after logging.
            unsafe { SetLastError(error) };
            return ptr::null_mut();
        }
    };
    if base.is_null() {
        tracing::debug!(
            size,
            kind = format_args!("{kind:#x}"),
            flags = format_args!("{flags:#x}"),
            at = format_args!("{at:p}"),
            "XMemVirtualAlloc: placed by the host"
        );
    }
    if !at.is_null() {
        regions::reserved(
            at as usize,
            size,
            asked_kind,
            flags,
            asked_protect,
            !base.is_null(),
        );
        // Fixed coherent heaps still rely on write-watch. Existing reserves,
        // guards, placeholders and on-demand commits keep their original API.
        if constrained && kind & MEM_COMMIT != 0 {
            large_pages::record_guest_commit(size, 0, None);
        }
    }
    if on_demand && !at.is_null() {
        wcdemand::reserved(at as usize, size, protect);
    }
    // What physical pages are mapped into, for their places
    // (`Physical::wanted`).
    if kind & MEM_RESERVE_PLACEHOLDER != 0 && !at.is_null() {
        physical().insert_reservation(at as usize, size);
    }
    at
}

/// Logs the largest free gap and large occupied regions (>= 32 MiB) below 4 GiB
/// when a 32-bit `XMemVirtualAlloc` fails.
fn log_low4g_map() {
    use windows_sys::Win32::System::Memory::MEM_FREE;
    let mut address: usize = 0;
    let limit: usize = 1usize << 32;
    let mut max_free: usize = 0;
    let mut total_free: usize = 0;
    let mut busy = Vec::new();
    while address < limit {
        let mut memory_basic_information = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: querying our own process.
        let actual = unsafe {
            VirtualQueryEx(
                GetCurrentProcess(),
                address as *const c_void,
                &mut memory_basic_information,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if actual == 0 || memory_basic_information.RegionSize == 0 {
            break;
        }
        let finish = address
            .saturating_add(memory_basic_information.RegionSize)
            .min(limit);
        let span = finish.saturating_sub(address);
        if memory_basic_information.State == MEM_FREE {
            max_free = max_free.max(span);
            total_free += span;
        } else if span >= 32 * MIB {
            busy.push(format!(
                "{address:#x}..{finish:#x} ({} MiB, state={:#x}, type={:#x})",
                span / MIB,
                memory_basic_information.State,
                memory_basic_information.Type
            ));
        }
        address = finish;
    }
    tracing::warn!(
        max_free_mb = max_free / MIB,
        total_free_mb = total_free / MIB,
        large_regions = ?busy,
        "XMemVirtualAlloc: low 4 GiB address space map"
    );
}

/// `MEMORY_BASIC_INFORMATION` (the console's first 0x30 bytes are the
/// same), then the XMem flags and tag.
#[repr(C)]
pub struct BasicInformation {
    host: MEMORY_BASIC_INFORMATION,
    flags: u64,
    tag_code: u32,
    tag: [u8; 4],
}

// shortcut: every committed page reports graphics memory and no tag, since
// all of it is GPU-reachable here (the title's BVH builder, the
// only caller, wants graphics memory); remember the flags of
// `XMemVirtualAlloc` regions if a title tells CPU-only memory apart.
pub extern "system" fn XMemVirtualQuery(
    process: HANDLE,
    address: *const c_void,
    basic_information: *mut BasicInformation,
) -> BOOL {
    let size = size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: the title passes room for the whole structure; the host
    // fails on a null one.
    unsafe {
        if VirtualQueryEx(process, address, basic_information.cast(), size) == 0 {
            return 0;
        }
        let details = &mut *basic_information;
        details.flags = if details.host.State == MEM_COMMIT {
            GRAPHICS
        } else {
            0
        };
        details.tag_code = 0;
        details.tag = [0; 4];
    }
    1
}

// `XMemAlloc` attributes: alignment as log2 (5 bits at 24, 4 bytes and up
// from 2), then the memory type, then bit 33: a 32-bit address.
const ALIGNMENT_SHIFT: u64 = 24;
const ALLOC_32BIT: u64 = 1 << 33;
/// Our block header: the block's size and alignment, just below the
/// pointer handed out.
const HEADER: usize = 2 * size_of::<usize>();
// Keep slab bases out of the header-prefixed heap allocation path. Returning
// the base lets an exact 2 MiB multiple fit without pinning an extra page.
static GUEST_SLABS: LazyLock<Mutex<HashSet<usize>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn layout(size: usize, attributes: u64) -> Option<Layout> {
    // An alignment of at least 16 leaves room for the header.
    let alignment = 1usize << (attributes >> ALIGNMENT_SHIFT & 0x1f).max(4);
    Layout::from_size_align(size.checked_add(alignment)?, alignment).ok()
}

type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
type FreeRoutine = extern "system" fn(*mut c_void, u64);

/// The allocation and free routines the title's exe exports as
/// `__XMemAllocationHooks__` (the title does): `XMemAlloc` and
/// `XMemFree` call them, for the title's own calls and its middleware's;
/// the `…Default` exports do not.
fn hooks() -> [usize; 2] {
    static AT: OnceLock<usize> = OnceLock::new();
    let location = match AT.get() {
        Some(&location) => location,
        // Looked up once the title is mapped, which is before it runs.
        None => match runtime::main_image() {
            Some(base) => *AT.get_or_init(|| {
                use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
                // SAFETY: a mapped image and a NUL-terminated name.
                let at = unsafe {
                    GetProcAddress(base as _, c"__XMemAllocationHooks__".as_ptr().cast())
                }
                .map_or(0, |value| value as usize);
                tracing::debug!(found = at != 0, "xmem allocation hooks: looked up");
                at
            }),
            None => 0,
        },
    };
    if location == 0 {
        return [0; 2];
    }
    // SAFETY: the export is two routine pointers.
    unsafe { (location as *const [usize; 2]).read() }
}

/// The title's general allocator, for middleware too: its hook if it has
/// one, else [`XMemAllocDefault`].
pub extern "system" fn XMemAlloc(size: usize, attributes: u64) -> *mut c_void {
    match hooks()[0] {
        0 => XMemAllocDefault(size, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let allocation: AllocRoutine = unsafe { mem::transmute(hook) };
            allocation(size, attributes)
        }
    }
}

/// See [`XMemAlloc`].
pub extern "system" fn XMemFree(address: *mut c_void, attributes: u64) {
    match hooks()[1] {
        0 => XMemFreeDefault(address, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let free: FreeRoutine = unsafe { mem::transmute(hook) };
            free(address, attributes)
        }
    }
}

/// The system allocator behind [`XMemAlloc`].
pub extern "system" fn XMemAllocDefault(size: usize, attributes: u64) -> *mut c_void {
    if attributes & ALLOC_32BIT != 0 {
        return XMemVirtualAlloc(
            ptr::null_mut(),
            size,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | ADDRESS_32BIT,
            PAGE_READWRITE,
        );
    }
    let Some(layout) = layout(size, attributes) else {
        return ptr::null_mut();
    };
    alloc_guest_block(size, layout, large_pages::try_guest_slab)
}

fn alloc_guest_block(
    size: usize,
    layout: Layout,
    try_slab: impl FnOnce(
        usize,
    )
        -> Result<(NonNull<u8>, usize), velo_core::large_pages::GuestPageFallback>,
) -> *mut c_void {
    use velo_core::large_pages::{DEFAULT_LARGE_PAGE_BYTES, record_guest_commit};

    // These general-allocator blocks are independently backed and only
    // released whole by XMemFreeDefault. The VM API above serves allocations
    // whose addresses or page-level behavior the guest controls.
    let fallback = if size >= DEFAULT_LARGE_PAGE_BYTES && layout.align() <= DEFAULT_LARGE_PAGE_BYTES
    {
        match try_slab(size) {
            Ok((pointer, rounded)) => {
                GUEST_SLABS
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(pointer.as_ptr() as usize);
                record_guest_commit(0, rounded, None);
                return pointer.as_ptr().cast();
            }
            Err(reason) => Some(reason),
        }
    } else {
        None
    };

    // SAFETY: the layout has a non-zero size.
    let block = unsafe { alloc(layout) };
    if block.is_null() {
        return block.cast();
    }
    if fallback.is_some() {
        record_guest_commit(layout.size(), 0, fallback);
    }
    // SAFETY: the block holds the alignment (at least the header) and then
    // the payload.
    unsafe {
        let user = block.add(layout.align());
        user.sub(HEADER)
            .cast::<[usize; 2]>()
            .write([layout.size(), layout.align()]);
        user.cast()
    }
}

/// Frees what [`XMemAllocDefault`] returned, given the same attributes.
pub extern "system" fn XMemFreeDefault(address: *mut c_void, attributes: u64) {
    if address.is_null() {
        return;
    }
    // SAFETY: the address came from `XMemAlloc` with these attributes: a
    // whole reservation, a slab, or a header-prefixed block.
    unsafe {
        if attributes & ALLOC_32BIT != 0 {
            if VirtualFree(address, 0, MEM_RELEASE) != 0 {
                physical().remove_reservation(address as usize);
            }
            return;
        }
        if (address as usize).is_multiple_of(velo_core::large_pages::DEFAULT_LARGE_PAGE_BYTES)
            && GUEST_SLABS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&(address as usize))
        {
            large_pages::free_virtual_alloc_large(NonNull::new_unchecked(address.cast()));
            return;
        }
        let user = address.cast::<u8>();
        let [size, alignment] = user.sub(HEADER).cast::<[usize; 2]>().read();
        let base = user.sub(alignment);
        dealloc(base, Layout::from_size_align_unchecked(size, alignment));
    }
}

/// A retail console has no tools memory.
pub extern "system" fn XMemIsToolsMemAvailable() -> BOOL {
    0
}

// Physical pages: on the console, 64 KiB frames a title maps into its own
// reservations, at more than one address if it likes. Here each allocation
// is a pagefile-backed section, its pages are 64 KiB slices of it, and a
// mapping is a view of consecutive slices in place of a host placeholder.

const PAGE: usize = 64 << 10;

/// A section, and which of its pages are committed (a bit each, in order;
/// `commit`; all of them from the start in a section committed whole): once
/// committed through any view, a page is committed for all.
/// Then its bytes, which places hold a page, whether it was committed
/// whole, and whether it is the alias pool's ([`alias_pool_pages`]).
/// The alias pool's views stay reserved when mapped.
struct Section(HANDLE, Box<[AtomicU64]>, usize, Mutex<Places>, bool, bool);

/// The count of pages the title asks for its alias pool, 0 when not known
/// ([`alias_pool_pages`]).
static ALIAS_POOL_PAGES: AtomicUsize = AtomicUsize::new(0);
/// Pages of the alias pool committed for an access of title memory there.
static ALIAS_POOL_TOUCHED: AtomicU64 = AtomicU64::new(0);

/// The title's alias pool is the allocation of `count` physical pages (the
/// count the build's hooks gave the title in place of the console's). The
/// pool's targets and buffers live on the card only and neither the title
/// nor the layer reads or writes their bytes in title memory
/// (`velo_gpu::regions`), so its pages are a reserved section whose
/// views stay uncommitted: addresses for the title to place resources at,
/// and no memory. An access there all the same commits its page, with a
/// warning that counts them. Call before the title runs.
pub fn alias_pool_pages(total: usize) {
    ALIAS_POOL_PAGES.store(total, Ordering::Relaxed);
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn touched(exception_pointers: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*exception_pointers).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] > 1
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let at = r.ExceptionInformation[1];
        // Whether the page is the pool's is read from the host's own record
        // of it, with no lock: the mapping table is held across a whole
        // change of mapping, a wait for readers included, and a fault passed
        // on while it is held is one no later handler serves: the process
        // dies. A reserved page of a mapped view, outside a change of
        // mapping, is a page of the pool:
        // - only this module of the layer makes sections
        //   (`XMemAllocatePhysicalPages`), so a mapped view of ours is a
        //   view of physical pages (a reserved page of a mapped view made
        //   by another library in the process is committed as well, and
        //   warned of below as the pool's: the address it names tells);
        // - a section committed whole has no reserved page;
        // - an ordinary reserved section has every page of a view
        //   committed (`commit`) before the mapping change ends,
        //   or the view is taken away again;
        // - during a change, a fault inside it is waited out by
        //   `velo_gpu::title_memory_remapping`'s handler, which is registered
        //   after this one (at the first change; this one before the title
        //   runs) and so is called first.
        // The state test also keeps a committed page, whatever protection
        // another part of the layer set on it, from being committed again
        // read-write: its fault is not this handler's.
        use windows_sys::Win32::System::Memory::{MEM_MAPPED, VirtualQuery};
        let page = at & !0xFFF;
        // SAFETY: MEMORY_BASIC_INFORMATION is plain data.
        let mut information: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
        // SAFETY: queries the process's own address space into `info`.
        let known = unsafe {
            VirtualQuery(
                page as *const c_void,
                &mut information,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        } != 0;
        if !known || information.Type != MEM_MAPPED || information.State != MEM_RESERVE {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // SAFETY: a reserved page of a view of the pool's reserved section.
        // The pool's pages are never marked in `Section`'s committed bits
        // (`commit` returns at once for the pool), so none is left unset here
        // for a later `commit` to trust.
        if unsafe { VirtualAlloc(page as *const c_void, 0x1000, MEM_COMMIT, PAGE_READWRITE) }
            .is_null()
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let n = ALIAS_POOL_TOUCHED.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            tracing::warn!(
                n,
                at = format_args!("{at:#x}"),
                code = format_args!("{:#x}", r.ExceptionAddress as usize),
                write = r.ExceptionInformation[0] == 1,
                "alias pool: the title accessed its memory, the page committed"
            );
        }
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: Once = Once::new();
    // SAFETY: a handler that reads the record it is given and commits
    // memory of a view of ours.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(touched));
    });
}

/// Which places of a section (64 KiB each, in order) hold a page, a bit
/// each, and where the search for a free one starts.
#[derive(Default)]
struct Places {
    taken: Vec<u64>,
    next: usize,
}

impl Section {
    /// Takes a place for a page: `wanted` if it is in the section and
    /// free, else the first free one. There is one for every page of the
    /// allocation, and none is given back.
    fn take(&self, desired: Option<usize>) -> usize {
        let n = self.2 / PAGE;
        let mut places = self.3.lock().unwrap_or_else(|error| error.into_inner());
        if places.taken.is_empty() {
            places.taken = vec![0; n.div_ceil(64)];
        }
        let free =
            |places: &Places, number: usize| places.taken[number / 64] >> (number % 64) & 1 == 0;
        let location =
            match desired.filter(|&this_desired| this_desired < n && free(&places, this_desired)) {
                Some(this_desired) => this_desired,
                None => {
                    while places.next < n && !free(&places, places.next) {
                        places.next += 1;
                    }
                    places.next.min(n.saturating_sub(1))
                }
            };
        places.taken[location / 64] |= 1 << (location % 64);
        location
    }
}

// SAFETY: a section handle may be used from any thread.
unsafe impl Send for Section {}
// SAFETY: as above.
unsafe impl Sync for Section {}

impl Drop for Section {
    fn drop(&mut self) {
        // Retire any GPU in-place heap/placed buffers opened on this section before closing the handle.
        inplace::section_gone(self.0 as usize);
        // SAFETY: our handle; views keep the section alive on their own.
        unsafe { CloseHandle(self.0) };
    }
}

/// Where a page lives, or what a view starts with: a section and a page
/// index in it.
#[derive(Clone)]
struct Slice {
    section: Arc<Section>,
    index: usize,
}

/// A page the title holds: its section, and its place in it once it has
/// one ([`Physical::slice`]).
struct Page {
    section: Arc<Section>,
    place: Option<usize>,
}

#[derive(Default)]
struct Physical {
    next_page: usize,
    pages: HashMap<usize, Page>,
    /// The title's reservations that take physical pages, by base: their
    /// length ([`Physical::wanted`]).
    reservations: BTreeMap<usize, usize>,
    /// Mapped views by address: their length and what they show.
    views: BTreeMap<usize, (usize, Slice)>,
    /// The placeholders known to cover exactly a range (`map` needs no
    /// split there).
    placeholders: Placeholders,
}

/// Placeholders known to cover exactly `[start, start + len)`, by start:
/// what our own calls left behind. A view taken away with its placeholder
/// kept leaves one of exactly its range, and a split one of exactly the
/// range split out (and, if the placeholder split was known, one of exactly
/// each part left over on either side). The system never joins
/// placeholders on its own, and we never ask it to. A mapping, or anything
/// that makes a belief doubtful, forgets every placeholder it touches.
/// Belief is never trusted: a view mapped where a placeholder is believed
/// to be, and failing, is mapped again after the split the belief spared.
#[derive(Default)]
struct Placeholders(BTreeMap<usize, usize>);

impl Placeholders {
    /// Whether `[base, base + len)` is known to be exactly one placeholder.
    fn exact(&self, base: usize, length: usize) -> bool {
        self.0.get(&base) == Some(&length)
    }

    /// Whether a placeholder is known to start at `at`.
    fn starts(&self, location: usize) -> bool {
        self.0.contains_key(&location)
    }

    /// Whether a placeholder is known to end at `at`.
    fn ends(&self, location: usize) -> bool {
        self.0
            .range(..location)
            .next_back()
            .is_some_and(|(&begin, &length)| begin + length == location)
    }

    /// Forgets the placeholders known to meet `[base, base + len)`.
    fn forget(&mut self, base: usize, length: usize) {
        let finish = base + length;
        if let Some((&location, &size)) = self.0.range(..base).next_back()
            && location + size > base
        {
            self.0.remove(&location);
        }
        let inside: Vec<usize> = self
            .0
            .range(base..finish)
            .map(|(&location, _)| location)
            .collect();
        for location in inside {
            self.0.remove(&location);
        }
    }

    /// `[base, base + len)` is now exactly one placeholder: a view of it
    /// taken away with its placeholder kept.
    fn one(&mut self, base: usize, length: usize) {
        self.forget(base, length);
        self.0.insert(base, length);
    }

    /// `[base, base + len)` was split out of the placeholder holding it.
    fn split(&mut self, base: usize, length: usize) {
        let finish = base + length;
        let holder = self
            .0
            .range(..=base)
            .next_back()
            .map(|(&location, &size)| (location, location + size))
            .filter(|&(_, past)| past >= finish);
        self.one(base, length);
        if let Some((location, past)) = holder {
            if location < base {
                self.0.insert(location, base - location);
            }
            if past > finish {
                self.0.insert(finish, past - finish);
            }
        }
    }
}

impl Physical {
    /// Where `page` lives. A page gets its place in its section the first
    /// time it is asked for: `wanted` if that place is free, else the
    /// first free one. The title chooses which of an allocation's pages go
    /// where, and maps one allocation over a whole reservation in an order
    /// of its own (its graphics heap: the fourth region first); with the
    /// place taken from the address ([`Physical::wanted`]) the section
    /// follows the addresses, and memory that is consecutive for the
    /// title is consecutive in the section.
    fn slice(&mut self, page: usize, desired: Option<usize>) -> Option<Slice> {
        let this_page = self.pages.get_mut(&page)?;
        let index = match this_page.place {
            Some(index) => index,
            None => {
                let index = this_page.section.take(desired);
                this_page.place = Some(index);
                index
            }
        };
        Some(Slice {
            section: this_page.section.clone(),
            index,
        })
    }

    /// Where `page` lives, if it has a place yet.
    fn placed(&self, page: usize) -> Option<Slice> {
        let this_page = self.pages.get(&page)?;
        Some(Slice {
            section: this_page.section.clone(),
            index: this_page.place?,
        })
    }

    /// Records a new placeholder reservation `[base, base + size)`, pruning any
    /// stale overlapping reservations from addresses the OS has since reused.
    fn insert_reservation(&mut self, base: usize, size: usize) {
        let finish = base.saturating_add(size);
        if let Some((&previous_base, &previous_length)) =
            self.reservations.range(..base).next_back()
            && previous_base.saturating_add(previous_length) > base
        {
            self.reservations.remove(&previous_base);
        }
        let overlapping: Vec<usize> = self
            .reservations
            .range(base..finish)
            .map(|(&location, _)| location)
            .collect();
        for location in overlapping {
            self.reservations.remove(&location);
        }
        self.reservations.insert(base, size);
    }

    /// Removes a placeholder reservation when its address range is released.
    fn remove_reservation(&mut self, base: usize) {
        self.reservations.remove(&base);
    }

    /// The place that keeps a page mapped at `address` in the order of
    /// the addresses: its distance in pages from the start of the
    /// reservation it is mapped into.
    fn wanted(&self, address: usize) -> Option<usize> {
        let (&base, &length) = self.reservations.range(..=address).next_back()?;
        (address < base + length).then(|| (address - base) / PAGE)
    }
}

static PHYSICAL: LazyLock<Mutex<Physical>> = LazyLock::new(|| {
    Mutex::new(Physical {
        // Page numbers are opaque to titles; 0 stays unused.
        next_page: 0x10_0000,
        ..Default::default()
    })
});

fn physical() -> MutexGuard<'static, Physical> {
    PHYSICAL.lock().unwrap_or_else(|error| error.into_inner())
}

fn lazy_commit_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !env::var("VELO_XMEM_LAZY_COMMIT").ok().is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
    })
}

fn reserve_section(pool: bool, lazy_commit: bool, inplace_needs_whole: bool) -> bool {
    pool || (lazy_commit && !inplace_needs_whole)
}

/// `count` is in and out (pages wanted, pages given); all or nothing here.
pub extern "system" fn XMemAllocatePhysicalPages(
    flags: u64,
    total: *mut usize,
    pages: *mut usize,
) -> BOOL {
    if total.is_null() || pages.is_null() {
        return 0;
    }
    // SAFETY: checked non-null.
    let n = unsafe { *total };
    let Some(size) = n.checked_mul(PAGE).filter(|&item| item > 0) else {
        return 0;
    };
    // A pagefile-backed section of `size` bytes. Ordinary reserved
    // sections commit as their views are mapped (`commit`). In-place GPU
    // access needs the whole section committed. Windows charges that at
    // creation, so fall back to committing views if the host denies it.
    let make = |category| {
        // SAFETY: plain section creation.
        unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE | category,
                (size as u64 >> 32) as u32,
                size as u32,
                ptr::null(),
            )
        }
    };
    let pool = n == ALIAS_POOL_PAGES.load(Ordering::Relaxed);
    let used_sec_commit = !reserve_section(pool, lazy_commit_on(), inplace::needs_whole_section());
    if !pool && !used_sec_commit {
        static LOG_POLICY: Once = Once::new();
        LOG_POLICY.call_once(|| {
            tracing::info!(
                "xmem: physical sections use lazy commit-on-map (VELO_XMEM_LAZY_COMMIT=1)"
            );
        });
    }
    let mut raw_handle = make(if used_sec_commit {
        SEC_COMMIT
    } else {
        SEC_RESERVE
    });
    let entire = !pool && used_sec_commit && !raw_handle.is_null();
    if used_sec_commit && raw_handle.is_null() {
        let error = io::Error::last_os_error();
        tracing::warn!(
            n,
            %error,
            "physical pages: a section could not be committed whole, made reserved with its pages committed as they are mapped"
        );
        raw_handle = make(SEC_RESERVE);
    }
    if raw_handle.is_null() {
        let error = io::Error::last_os_error();
        tracing::warn!(n, %error, "XMemAllocatePhysicalPages: failed");
        // SAFETY: checked non-null.
        unsafe { total.write(0) };
        return 0;
    }
    inplace::section_made(raw_handle as usize, size as u64, entire);
    tracing::debug!(
        n,
        flags = format_args!("{flags:#x}"),
        "XMemAllocatePhysicalPages: allocated"
    );
    // Every page of a section committed whole is committed.
    let committed = (0..n.div_ceil(64))
        .map(|_| AtomicU64::new(if entire { u64::MAX } else { 0 }))
        .collect();
    let section = Arc::new(Section(
        raw_handle,
        committed,
        size,
        Mutex::default(),
        entire,
        pool,
    ));
    let mut physical = physical();
    let first = physical.next_page;
    physical.next_page += n * FRAMES;
    for index in 0..n {
        let number = first + index * FRAMES;
        physical.pages.insert(
            number,
            Page {
                section: section.clone(),
                place: None,
            },
        );
        // SAFETY: the title passes room for `n` page numbers.
        unsafe { pages.add(index).write(number) };
    }
    1
}

/// Page numbers count 4 KiB frames, so a 64 KiB page's is a multiple of
/// 16: the title keeps them as 21-bit `number >> 4` and rebuilds
/// them with `<< 4` (128 GiB of pages at most).
const FRAMES: usize = PAGE >> 12;

/// Pages still mapped stay readable through their views until unmapped.
pub extern "system" fn XMemFreePhysicalPages(number: usize, pages: *const usize) -> BOOL {
    if pages.is_null() {
        return 0;
    }
    let mut physical = physical();
    for index in 0..number {
        // SAFETY: the title passes `n` page numbers.
        physical.pages.remove(&unsafe { *pages.add(index) });
    }
    1
}

fn empty_clear(physical: &Physical, base: usize, number: usize) -> bool {
    if number == 0 {
        return true;
    }
    let Some(finish) = number
        .checked_mul(PAGE)
        .and_then(|length| base.checked_add(length))
    else {
        return false;
    };
    if base == 0 || !base.is_multiple_of(PAGE) {
        return false;
    }
    physical
        .views
        .range(..finish)
        .next_back()
        .is_none_or(|(&location, &(size, _))| {
            size != 0
                && location.is_multiple_of(PAGE)
                && size.is_multiple_of(PAGE)
                && location
                    .checked_add(size)
                    .is_some_and(|destination| destination <= base)
        })
}

/// Maps `n` pages at `address`, in place of what is mapped there; null
/// `pages` unmaps. Returns `address`, or null if a page or the host fails.
pub extern "system" fn XMemMapPhysicalPages(
    address: *mut c_void,
    number: usize,
    pages: *const usize,
) -> *mut c_void {
    let base = address as usize;
    #[cfg(feature = "diagnostics")]
    count_change(number, !pages.is_null());
    let mut physical = physical();
    if pages.is_null() && empty_clear(&physical, base, number) {
        return address;
    }
    // Pages already shown where the title maps them are left as they are.
    // Each change of mapping takes whole views away and maps them again,
    // and under Wine each of those holds the lock over the process's memory
    // map across wineserver requests, which every write-watch asking and
    // protection change of ours waits for. Pages that stay where they are
    // show the same bytes: nothing is told to the GPU side either.
    if !pages.is_null() && number > 0 {
        // SAFETY: the title passes `n` page numbers.
        let desired = unsafe { slice::from_raw_parts(pages, number) };
        if shown_already(&physical, base, desired) {
            velo_gpu::mapping_note(3, number as u64);
            return address;
        }
    }
    // Until the pages are mapped again: `unmap` takes whole views away and
    // maps what stays of them again, and a mapped view is a reservation
    // until it is committed. A read of title memory in place must not fall
    // into that gap (`velo_gpu::title_memory_remapping`); reads of other
    // bytes go on.
    //
    // The table is held across that wait, so a change that waits for a
    // reader in place stops every other mapping call (and `mapped_pages`
    // gives nothing) until the read ends. What that costs is the log's
    // "ms of them waiting for reads in place" on the line of changes of
    // title memory's mapping. No exception handler needs the table
    // (`alias_pool_pages`), so a fault never waits on it. When
    // that figure is no longer zero, the steps that lift it: under the table,
    // compute the range and whether it is shown already; let the table go;
    // wait for the readers holding nothing; take the table again and compute
    // the range again; go on if it lies inside the range waited for, else
    // wait again over the union of the two. The lock order is then the
    // spans' wait before the table, never the table and then the wait.
    let (origin, destination) = reach(&physical, base, number * PAGE);
    let (origin, destination) = if pages.is_null() {
        (origin, destination)
    } else {
        joins(&physical, origin, destination)
    };
    let _changing = velo_gpu::title_memory_remapping(origin, destination - origin);
    unmap(&mut physical, base, number * PAGE);
    if pages.is_null() {
        return address;
    }
    // SAFETY: the title passes `n` page numbers.
    let pages = unsafe { slice::from_raw_parts(pages, number) };
    // Pages mapped for the first time take their places by their
    // addresses (`Physical::slice`).
    let desired = physical.wanted(base);
    for (this_index, page) in pages.iter().enumerate() {
        physical.slice(*page, desired.map(|this_desired| this_desired + this_index));
    }
    let mut i = 0;
    while i < number {
        let Some(first) = physical.placed(pages[i]) else {
            tracing::warn!(page = pages[i], "XMemMapPhysicalPages: unknown page");
            return ptr::null_mut();
        };
        // One view per run of consecutive slices of one section.
        let run = 1 + pages[i + 1..]
            .iter()
            .zip(1..)
            .take_while(|&(page, this_index)| {
                physical.placed(*page).is_some_and(|value| {
                    Arc::ptr_eq(&value.section, &first.section)
                        && value.index == first.index + this_index
                })
            })
            .count();
        if let Some(following) = pages.get(i + run).and_then(|page| physical.placed(*page)) {
            let reason = if Arc::ptr_eq(&following.section, &first.section) {
                ViewShort::Place
            } else {
                ViewShort::Section
            };
            velo_gpu::title_memory_view_short(reason, 1);
        }
        if let Err(error) = map_joined(&mut physical, base + i * PAGE, run * PAGE, first) {
            drop(physical);
            drop(_changing);
            // SAFETY: restore the original mapping/commit failure for the title.
            unsafe { SetLastError(error) };
            return ptr::null_mut();
        }
        i += run;
    }
    address
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// Whether the thread is in `XMemMapPhysicalPagesScatter`.
    static IN_SCATTER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Diagnostics: an `XMemMapPhysicalPages` call of `n` pages, mapping them
/// (`map`) or clearing them, counted by who called: the scattered mapping,
/// or the title from where it returns to (taken from the stack; first frame
/// skipped is this function, the second `XMemMapPhysicalPages`).
#[cfg(feature = "diagnostics")]
#[inline(never)]
fn count_change(number: usize, mapping: bool) {
    let origin = if IN_SCATTER.get() {
        velo_gpu::MappingOrigin::Scatter
    } else {
        use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
        let mut frame = ptr::null_mut();
        // SAFETY: room for one frame.
        let located = unsafe { RtlCaptureStackBackTrace(2, 1, &mut frame, ptr::null_mut()) } == 1;
        velo_gpu::MappingOrigin::Title {
            at: if located { frame as usize } else { 0 },
            image: runtime::main_image().unwrap_or(0),
        }
    };
    velo_gpu::mapping_change(origin, mapping, number as u64);
}

/// For the alias pool's layout on the host and its diagnostics line
/// (`velo_gpu::regions::pool_pages`, `log_pool`): each 64 KiB page of `[from, to)` a view shows now, as its address and
/// the physical page it shows, named by its section and its place there
/// ([`Physical::slice`]: one place for each page, kept while the page
/// lives). The views are what is mapped, so nothing more is kept for it.
/// `false`, with nothing listed, while a mapping call holds the table: the
/// askers hold locks of `velo_gpu`'s and do not wait for one (a mapping
/// call waits for the title memory's readers under the table's lock).
fn mapped_pages(origin: usize, destination: usize, output: &mut Vec<(usize, [usize; 2])>) -> bool {
    let physical = match PHYSICAL.try_lock() {
        Ok(physical) => physical,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return false,
    };
    let first = physical
        .views
        .range(..=origin)
        .next_back()
        .filter(|(base, (length, _))| **base + length > origin)
        .map_or(origin, |(&base, _)| base);
    for (&base, (length, slice)) in physical.views.range(first..destination) {
        let section = Arc::as_ptr(&slice.section) as usize;
        let mut location = if base < origin {
            base + (origin - base).next_multiple_of(PAGE)
        } else {
            base
        };
        while location < (base + length).min(destination) {
            output.push((location, [section, slice.index + (location - base) / PAGE]));
            location += PAGE;
        }
    }
    true
}

/// Whether every page of `pages` is shown at `base` on, page after page, by
/// the views mapped now: mapping them there again changes nothing.
fn shown_already(physical: &Physical, base: usize, pages: &[usize]) -> bool {
    pages.iter().enumerate().all(|(this_index, page)| {
        let location = base + this_index * PAGE;
        let Some(expected) = physical.placed(*page) else {
            return false;
        };
        physical
            .views
            .range(..=location)
            .next_back()
            .filter(|(begin, (size, _))| location < *begin + size)
            .is_some_and(|(begin, (_, slice))| {
                Arc::ptr_eq(&slice.section, &expected.section)
                    && slice.index + (location - begin) / PAGE == expected.index
            })
    })
}

/// One page at each address; null `pages`, or a page number 0, unmaps
/// (the title passes 0 for addresses to clear).
pub extern "system" fn XMemMapPhysicalPagesScatter(
    addresses: *const *mut c_void,
    number: usize,
    pages: *const usize,
) -> BOOL {
    if addresses.is_null() {
        return 0;
    }
    // Addresses that follow one another and are all mapped or all cleared
    // go to `XMemMapPhysicalPages` as one run: one view for the pages that
    // also follow one another in their section, one call to take a run
    // away. A view per page made tens of thousands of views, and under
    // Wine every view mapped or taken away costs a walk of the server's
    // list of them all, under the lock over the process's memory map (0.3
    // to 0.4 ms each with the world loaded). Windows cannot cut
    // a mapped view, so a later change of one page of a run takes its view
    // away whole and maps the rest again; a title thread touching the rest
    // in that moment faults, waits and goes on
    // (`velo_gpu::title_memory_remapping`'s handler).
    #[cfg(feature = "diagnostics")]
    {
        // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
        let (addresses, pages) = unsafe {
            (
                slice::from_raw_parts(addresses, number),
                (!pages.is_null()).then(|| slice::from_raw_parts(pages, number)),
            )
        };
        let clear =
            |this_number: usize| pages.is_none_or(|this_pages| this_pages[this_number] == 0);
        let runs = (0..number)
            .filter(|&index| {
                index == 0
                    || addresses[index] as usize != addresses[index - 1] as usize + PAGE
                    || clear(index) != clear(index - 1)
            })
            .count();
        velo_gpu::mapping_note(0, 1);
        velo_gpu::mapping_note(1, number as u64);
        velo_gpu::mapping_note(2, runs as u64);
    }
    // The runs' calls below are counted as the scattered mapping's.
    #[cfg(feature = "diagnostics")]
    let _scattering = {
        struct Scattering;
        impl Drop for Scattering {
            fn drop(&mut self) {
                IN_SCATTER.set(false);
            }
        }
        IN_SCATTER.set(true);
        Scattering
    };
    // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
    let address = |this_number: usize| unsafe { *addresses.add(this_number) };
    // SAFETY: as above.
    let clear = |this_number: usize| pages.is_null() || unsafe { *pages.add(this_number) } == 0;
    // Pages shown already where the title maps them stay out of the runs
    // (a run with one of them inside would be taken away and mapped again
    // whole, a gap over a page that does not change).
    let displayed: Vec<bool> = {
        let physical = physical();
        (0..number)
            .map(|index| {
                // SAFETY: inside the title's `n` pages.
                !clear(index)
                    && shown_already(&physical, address(index) as usize, unsafe {
                        slice::from_raw_parts(pages.add(index), 1)
                    })
            })
            .collect()
    };
    let mut i = 0;
    while i < number {
        if displayed[i] {
            velo_gpu::mapping_note(3, 1);
            i += 1;
            continue;
        }
        let mut run = 1;
        while i + run < number
            && !displayed[i + run]
            && address(i + run) as usize == address(i) as usize + run * PAGE
            && clear(i + run) == clear(i)
        {
            run += 1;
        }
        // SAFETY: inside the title's `n` pages.
        let page = if clear(i) {
            ptr::null()
        } else {
            unsafe { pages.add(i) }
        };
        if XMemMapPhysicalPages(address(i), run, page).is_null() {
            return 0;
        }
        i += run;
    }
    1
}

/// The most a view grows to by joining its neighbours ([`map_joined`]). A
/// view is taken away and mapped again whole for every page that joins it
/// and for every page of it the title changes, and for that moment none of
/// it is mapped.
const VIEW_MOST: usize = 64 * PAGE;

/// [`map`], after joining the view to its neighbours: where the view that
/// ends at `base` shows the places just before `slice`'s in the same
/// section, or the view that starts at the range's end those just after,
/// that view is taken away and one view is mapped over both, up to
/// [`VIEW_MOST`]. So the views follow the places whatever the order the
/// title maps its pages in: its pool at start-up goes page by page, 47,380
/// calls, and one view a page left as many views for the system to keep,
/// which under Wine every later change of mapping walks (the server's list
/// of a process's views: 0.3 to 0.4 ms a call with 50,000 of them,
/// in two runs). The caller's change of mapping holds the neighbours
/// too ([`joins`]).
fn map_joined(
    physical: &mut Physical,
    mut base: usize,
    mut length: usize,
    mut slice: Slice,
) -> Result<(), u32> {
    let renewed = (base, base + length);
    let mut joined = 0;
    if let Some((&location, (size, s))) = physical.views.range(..base).next_back()
        && location + size == base
        && size + length <= VIEW_MOST
        && Arc::ptr_eq(&s.section, &slice.section)
        && s.index + size / PAGE == slice.index
    {
        let (size, s) = (*size, s.clone());
        lift(physical, location);
        (base, length, slice) = (location, length + size, s);
        joined += 1;
    }
    if let Some((size, s)) = physical.views.get(&(base + length))
        && size + length <= VIEW_MOST
        && Arc::ptr_eq(&s.section, &slice.section)
        && s.index == slice.index + length / PAGE
    {
        let size = *size;
        lift(physical, base + length);
        length += size;
        joined += 1;
    }
    if joined > 0 {
        velo_gpu::title_memory_view_short(ViewShort::Joined, joined);
        // One placeholder under the view to be: `map` then maps at once.
        join(physical, base, length);
    }
    map_lifted(physical, base, length, slice, renewed, map)
}

/// Restores any unmapped holes in lifted neighbour views outside `fresh` after a
/// failed joined mapping/commit, preserving the original Win32 error code.
fn map_lifted(
    physical: &mut Physical,
    base: usize,
    len: usize,
    slice: Slice,
    renewed: (usize, usize),
    mut place: impl FnMut(&mut Physical, usize, usize, Slice, (usize, usize)) -> Result<(), u32>,
) -> Result<(), u32> {
    let Err(original) = place(physical, base, len, slice.clone(), renewed) else {
        return Ok(());
    };
    for (mut at, finish) in [(base, renewed.0), (renewed.1, base + len)] {
        while at < finish {
            if let Some((&begin, &(size, _))) = physical.views.range(..=at).next_back()
                && begin + size > at
            {
                at = begin + size;
                continue;
            }
            let next = physical
                .views
                .range(at..finish)
                .next()
                .map_or(finish, |(&begin, _)| begin);
            let missing = Slice {
                section: slice.section.clone(),
                index: slice.index + (at - base) / PAGE,
            };
            if let Err(error) = place(physical, at, next - at, missing, (at, at)) {
                tracing::error!(
                    address = format_args!("{at:#x}"),
                    len = next - at,
                    error,
                    original,
                    "physical pages: could not fully restore lifted neighbour"
                );
            }
            at = next;
        }
    }
    Err(original)
}

/// The bytes a mapping of `[from, to)` changes with the neighbours
/// [`map_joined`] may join: the view ending at `from` and the one starting
/// at `to`, where they could still grow.
fn joins(physical: &Physical, origin: usize, destination: usize) -> (usize, usize) {
    let mut reach = (origin, destination);
    if let Some((&location, &(size, _))) = physical.views.range(..origin).next_back()
        && location + size == origin
        && size < VIEW_MOST
    {
        reach.0 = location;
    }
    if let Some(&(size, _)) = physical.views.get(&destination)
        && size < VIEW_MOST
    {
        reach.1 = destination + size;
    }
    reach
}

/// Takes the whole view at `at` away, to be mapped again at once as part
/// of a longer one: what it shows does not change, and the GPU side is
/// told so (`velo_gpu::title_memory_view_again`: as for what stays of a
/// view `unmap` cuts).
fn lift(physical: &mut Physical, location: usize) {
    let Some((size, _)) = physical.views.remove(&location) else {
        return;
    };
    velo_gpu::title_memory_view_again(location, size);
    // SAFETY: a view we mapped; it becomes a placeholder again.
    let unmapped = velo_gpu::mapping_call(true, || unsafe {
        UnmapViewOfFile2(
            GetCurrentProcess(),
            MEMORY_MAPPED_VIEW_ADDRESS {
                Value: location as *mut c_void,
            },
            MEM_PRESERVE_PLACEHOLDER,
        )
    });
    if unmapped != 0 {
        physical.placeholders.one(location, size);
    }
    velo_gpu::title_memory_view_call(false, size / PAGE, physical.views.len());
}

/// Joins the placeholders `[base, base + len)` lies over into one of
/// exactly that range: its first and last page are split out of the
/// placeholders that hold them unless already known placeholder ends, and
/// those between are joined. Falls back to splitting both ends if a spared
/// join fails.
fn join(physical: &mut Physical, base: usize, length: usize) -> bool {
    if physical.placeholders.exact(base, length) {
        return true;
    }
    let known = [
        physical.placeholders.starts(base),
        physical.placeholders.ends(base + length),
    ];
    join_split(physical, base, length, known)
        || (known != [false; 2] && join_split(physical, base, length, [false; 2]))
}

/// [`join`] with the range's first and last page split out, skipping ends
/// listed in `spared` (start, end).
fn join_split(physical: &mut Physical, base: usize, length: usize, spared: [bool; 2]) -> bool {
    for (edge, spared) in [base, base + length - PAGE].into_iter().zip(spared) {
        if spared {
            continue;
        }
        // SAFETY: splits a placeholder around one page (failing harmlessly
        // when the page is the whole placeholder); acts only on
        // placeholders.
        let split = velo_gpu::mapping_call_of(
            MappingCall::Split,
            || unsafe {
                VirtualFree(
                    edge as *mut c_void,
                    PAGE,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                ) != 0
            },
            |&split| split,
        );
        if split {
            physical.placeholders.split(edge, PAGE);
        }
    }
    // SAFETY: joins placeholders that lie side by side over exactly the
    // range; fails and changes nothing otherwise.
    let joined = velo_gpu::mapping_call_of(
        MappingCall::Split,
        || unsafe {
            VirtualFree(
                base as *mut c_void,
                length,
                MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS,
            ) != 0
        },
        |&joined| joined,
    );
    if joined {
        physical.placeholders.one(base, length);
    }
    joined
}

/// Maps `slice` and the slices after it over `[base, base + len)`, which
/// must lie in one placeholder. `fresh` (start, end) is the part of the
/// range that shows the title something new; the rest showed the same
/// pages a moment ago in a view taken away for this one (what stays of a
/// view cut, a neighbour joined), and the GPU side is told nothing of it
/// but the view.
fn map(
    physical: &mut Physical,
    base: usize,
    len: usize,
    slice: Slice,
    renewed: (usize, usize),
) -> Result<(), u32> {
    // SAFETY: maps the section in place of the placeholder that is exactly
    // the range; changes nothing where there is none.
    // (Timed with velo_gpu's memory-map calls in diagnostics builds.)
    let replace = || {
        velo_gpu::mapping_call(false, || unsafe {
            let resource_view = MapViewOfFile3(
                slice.section.0,
                GetCurrentProcess(),
                base as *const c_void,
                (slice.index * PAGE) as u64,
                len,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                ptr::null_mut(),
                0,
            );
            if resource_view.Value as usize == base {
                Ok(resource_view)
            } else {
                Err(GetLastError())
            }
        })
    };
    // Where the range is known to be exactly one placeholder (a page mapped
    // before and taken away since: every mapping of it after the first), a
    // split would fail and change nothing: the view is mapped without one.
    // If that fails the belief was wrong; it is forgotten and the mapping
    // goes on as it would have: split, map.
    let mut resource_view = Err(0);
    if physical.placeholders.exact(base, len) {
        velo_gpu::mapping_note(4, 1);
        resource_view = replace();
        if resource_view.is_err() {
            velo_gpu::mapping_note(5, 1);
            physical.placeholders.forget(base, len);
        }
    }
    if resource_view.is_err() {
        // SAFETY: splits the placeholder around the range (failing
        // harmlessly when the range is the whole placeholder or lies over
        // several); acts only on placeholders.
        let split = velo_gpu::mapping_call_of(
            MappingCall::Split,
            || unsafe {
                VirtualFree(
                    base as *mut c_void,
                    len,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                ) != 0
            },
            |&split| split,
        );
        if split {
            physical.placeholders.split(base, len);
        }
        resource_view = replace();
    }
    // A range of several pages may lie over several placeholders (pages
    // taken away one by one leave one each, and the split above only works
    // inside one): they are joined into one, which the view replaces.
    if resource_view.is_err() && len > PAGE && join(physical, base, len) {
        resource_view = replace();
    }
    // Still not: page by page, each inside the placeholder that holds it.
    if resource_view.is_err() && len > PAGE {
        velo_gpu::title_memory_view_short(ViewShort::Placeholders, len / PAGE);
        for this_index in 0..len / PAGE {
            let slice = Slice {
                index: slice.index + this_index,
                section: slice.section.clone(),
            };
            map(physical, base + this_index * PAGE, PAGE, slice, renewed)?;
        }
        return Ok(());
    }
    let resource_view = match resource_view {
        Ok(resource_view) => resource_view,
        Err(error) => {
            tracing::warn!(
                address = format_args!("{base:#x}"),
                len,
                error = %std::io::Error::from_raw_os_error(error as i32),
                "physical pages: mapping failed"
            );
            return Err(error);
        }
    };
    // A view now: no placeholder there.
    physical.placeholders.forget(base, len);
    if let Err(error) = commit(base, len, &slice) {
        // SAFETY: the view just mapped, back to a placeholder.
        if unsafe { UnmapViewOfFile2(GetCurrentProcess(), resource_view, MEM_PRESERVE_PLACEHOLDER) }
            != 0
        {
            physical.placeholders.one(base, len);
        }
        return Err(error);
    }
    // New contents, read-write: the GPU side's copies no longer guard it.
    let (origin, destination) = (
        renewed.0.clamp(base, base + len),
        renewed.1.clamp(base, base + len),
    );
    if origin < destination {
        velo_gpu::title_memory_remapped(origin, destination - origin);
    }
    // What the range shows now: what the GPU side reads in place, and the
    // addresses that show the same bytes (`velo_gpu` `titleviews`).
    velo_gpu::title_memory_view(
        base,
        len,
        slice.section.0 as usize,
        (slice.index * PAGE) as u64,
    );
    physical.views.insert(base, (len, slice));
    velo_gpu::title_memory_view_call(true, len / PAGE, physical.views.len());
    Ok(())
}

/// Commits the section pages a view shows, `slice` and those after it (once
/// per page, whichever view: a page committed through one view is committed
/// in the section, for all).
fn commit(base: usize, len: usize, slice: &Slice) -> Result<(), u32> {
    use std::sync::atomic::Ordering::{Acquire, Release};
    if slice.section.4 || slice.section.5 {
        return Ok(());
    }
    let pages = slice.index..slice.index + len.div_ceil(PAGE);
    let committed = &slice.section.1;
    if pages
        .clone()
        .all(|page| committed[page / 64].load(Acquire) >> (page % 64) & 1 != 0)
    {
        return Ok(());
    }
    // SAFETY: `[base, base + len)` is a view of a reserved section.
    if !unsafe { VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
        for page in pages {
            committed[page / 64].fetch_or(1 << (page % 64), Release);
        }
        return Ok(());
    }
    // SAFETY: VirtualAlloc just failed on this thread.
    let code = unsafe { GetLastError() };
    let error = io::Error::from_raw_os_error(code as i32);
    if code == ERROR_COMMITMENT_LIMIT {
        let mut performance_information = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        // SAFETY: the buffer and size describe a writable PERFORMANCE_INFORMATION.
        let queried = unsafe {
            K32GetPerformanceInfo(&mut performance_information, performance_information.cb)
        } != 0;
        velo_loader::log_crash(&commit_limit_message(
            len,
            &error,
            queried.then_some(&performance_information),
        ));
    } else {
        tracing::warn!(len, %error, "physical pages: committing failed");
    }
    Err(code)
}

fn commit_limit_message(
    length: usize,
    error: &io::Error,
    information: Option<&PERFORMANCE_INFORMATION>,
) -> String {
    let mut notice = format!(
        "velo: Windows commit limit reached while committing {length} bytes of physical pages: {error}.\n"
    );
    if let Some(details) = information {
        use std::fmt::Write;

        let committed = details.CommitTotal * details.PageSize / MIB;
        let limit = details.CommitLimit * details.PageSize / MIB;
        let _ = writeln!(
            notice,
            "System commit: {committed} MiB of {limit} MiB in use."
        );
    }
    notice.push_str(
        "Close other applications or increase the Windows paging file size, then retry.\n",
    );
    notice
}

/// Start and end of the bytes whose mapping `unmap(physical, base, len)`
/// and mapping `[base, base + len)` again change: the range, and the whole
/// of the views reaching out of it (`unmap` takes them away and maps what
/// stays of them again).
fn reach(physical: &Physical, base: usize, length: usize) -> (usize, usize) {
    let finish = base.saturating_add(length);
    if length == 0 {
        return (base, finish); // `unmap` changes nothing
    }
    let mut reach = (base, finish);
    // As `unmap` finds them: the view holding `base`, the last starting
    // inside (views do not overlap).
    if let Some((&location, &(size, _))) = physical.views.range(..=base).next_back()
        && location + size > base
    {
        reach = (location, finish.max(location + size));
    }
    if let Some((&location, &(size, _))) = physical.views.range(base + 1..finish).next_back() {
        reach.1 = reach.1.max(location + size);
    }
    reach
}

/// Returns `[base, base + len)` to placeholders; views reaching past it
/// are mapped again outside it.
fn unmap(physical: &mut Physical, base: usize, length: usize) {
    // No bytes: no view to return. The search below would still find the
    // view holding `base` and cut it in two there, and its range of views
    // starting inside would run backwards (which `BTreeMap` panics on).
    if length == 0 {
        return;
    }
    let finish = base + length;
    // Views do not overlap: the one holding `base`, then those starting
    // inside.
    let first = physical
        .views
        .range(..=base)
        .next_back()
        .filter(|(location, (size, _))| *location + size > base)
        .map(|(location, _)| *location);
    let hit: Vec<usize> = first
        .into_iter()
        .chain(
            physical
                .views
                .range(base + 1..finish)
                .map(|(location, _)| *location),
        )
        .collect();
    for location in hit {
        let Some((size, slice)) = physical.views.remove(&location) else {
            continue;
        };
        // The part that goes shows nothing from here on; the rest is mapped
        // again below at the same addresses and shows what it showed: the
        // GPU side gives up its guards there (the new views are read-write)
        // and is told nothing else, so that no page the title still uses
        // reads as gone for a moment (a placed texture looked at again).
        let (missing, gone_end) = (location.max(base), (location + size).min(finish));
        velo_gpu::title_memory_remapped(missing, gone_end - missing);
        if location < missing {
            velo_gpu::title_memory_view_again(location, missing - location);
        }
        if gone_end < location + size {
            velo_gpu::title_memory_view_again(gone_end, location + size - gone_end);
        }
        // SAFETY: a view we mapped; it becomes a placeholder again.
        let unmapped = velo_gpu::mapping_call(true, || unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: location as *mut c_void,
                },
                MEM_PRESERVE_PLACEHOLDER,
            )
        });
        // A placeholder of exactly the view's range (what is mapped again
        // of it below splits it).
        if unmapped != 0 {
            physical.placeholders.one(location, size);
        }
        velo_gpu::title_memory_view_call(false, size / PAGE, physical.views.len());
        let again = base.saturating_sub(location) + (location + size).saturating_sub(finish);
        if again > 0 {
            velo_gpu::title_memory_view_cut(again / PAGE);
        }
        if location < base {
            let _ = map(
                physical,
                location,
                base - location,
                slice.clone(),
                (location, location),
            );
        }
        if location + size > finish {
            let index = slice.index + (finish - location) / PAGE;
            let _ = map(
                physical,
                finish,
                location + size - finish,
                Slice { index, ..slice },
                (finish, finish),
            );
        }
    }
}

/// The oldest layout we know; newer titles pass other flag values (Minecraft
/// 0x20000001) and read the same leading fields.
#[repr(C)]
#[derive(Debug, Default)]
pub struct WorkingSet {
    pub title_limit: usize,
    pub title_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub physical_pages: u32,
    pub gpu_optimal_limit: usize,
    pub gpu_optimal_used: usize,
    pub tools_gpu_optimal_limit: usize,
    pub tools_gpu_optimal_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
}

/// The title's budget and our process's commit as what it uses. No tools
/// memory: a retail console.
// shortcut: all fields are filled whatever the flags ask for, and use is
// not split by bandwidth class (GPU-optimal use reads 0); track
// allocations per class if a title budgets from that field.
pub extern "system" fn XMemGetWorkingSetStatistics(
    _which: u32,
    working_set: *mut WorkingSet,
) -> BOOL {
    if working_set.is_null() {
        return 0;
    }
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    let (gpu_optimal, standard) = console::current().title_memory();
    let stats = WorkingSet {
        title_limit: gpu_optimal + standard - TRANSFERRED.load(Ordering::Relaxed),
        title_used: counters.PagefileUsage,
        gpu_optimal_limit: gpu_optimal,
        ..Default::default()
    };
    // What the title is told, logged at the first asking and at every
    // 1,024th: "used" is all the process has committed, the layer's own
    // memory and the card's included (27 GB in one run's gameplay against a
    // limit of 13.5 GB). A title that budgets its streaming from these two
    // figures believes it is far over its limit.
    // shortcut: the figure is not yet the title's own memory alone (its
    // heaps and the pages it mapped); count those if this line shows the
    // title asking.
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let asked = ASKED.fetch_add(1, Ordering::Relaxed);
    if asked.is_multiple_of(1024) {
        tracing::debug!(
            asked = asked + 1,
            which = _which,
            limit_mb = stats.title_limit >> 20,
            used_mb = stats.title_used >> 20,
            "title memory: the title asked how much it uses"
        );
    }
    // SAFETY: checked non-null; the title passes room for the structure.
    unsafe { working_set.write(stats) };
    1
}

/// Hands title memory (standard, in 2 MiB pages) to the system. The other
/// transfers involve tools memory, which a retail console has none of.
pub extern "system" fn XMemTransferMemory(kind: u32, size: usize) -> BOOL {
    const TITLE_TO_SYSTEM: u32 = 0;
    tracing::debug!(kind, size, "XMemTransferMemory: called");
    if size == 0 {
        return 1;
    }
    let Some(size) = size.checked_next_multiple_of(2 * MIB) else {
        return 0;
    };
    let standard = console::current().title_memory().1;
    let moved = kind == TITLE_TO_SYSTEM
        && TRANSFERRED
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |t| {
                t.checked_add(size).filter(|&item| item <= standard)
            })
            .is_ok();
    moved.into()
}

pub(crate) fn module() -> HleModule {
    regions::mapped_pages_from(mapped_pages);
    HleModule {
        name: "xmem",
        dlls: &["xmem.dll"],
        exports: vec![
            hle_export!(XMemAlloc),
            hle_export!(XMemFree),
            hle_export!(XMemAllocDefault),
            hle_export!(XMemFreeDefault),
            hle_export!(XMemIsToolsMemAvailable),
            hle_export!(XMemAllocatePhysicalPages),
            hle_export!(XMemFreePhysicalPages),
            hle_export!(XMemMapPhysicalPages),
            hle_export!(XMemMapPhysicalPagesScatter),
            hle_export!(XMemVirtualAlloc),
            hle_export!(XMemVirtualQuery),
            hle_export!(XMemGetWorkingSetStatistics),
            hle_export!(XMemTransferMemory),
        ],
    }
}

#[cfg(test)]
mod guest_page_tests {
    use super::*;
    use velo_core::large_pages::{DEFAULT_LARGE_PAGE_BYTES, GuestPageFallback};

    #[test]
    fn guest_large_pages_live_probe_and_release() {
        let size = DEFAULT_LARGE_PAGE_BYTES;
        let block = XMemAllocDefault(size, 0);
        assert!(!block.is_null());
        // SAFETY: the allocation holds the entire requested payload.
        unsafe {
            let user = block.cast::<u8>();
            user.add(size - 1).write(0xa5);
            assert_eq!(user.add(size - 1).read(), 0xa5);
        }
        let large = GUEST_SLABS.lock().unwrap().contains(&(block as usize));
        println!(
            "guest slab: {}",
            if large {
                "2 MiB pages"
            } else {
                "standard fallback"
            }
        );
        if large {
            assert!((block as usize).is_multiple_of(DEFAULT_LARGE_PAGE_BYTES));
        }
        XMemFreeDefault(block, 0);
        assert!(!GUEST_SLABS.lock().unwrap().contains(&(block as usize)));
        if std::env::var("VELO_GUEST_LARGE_PAGES").as_deref() == Ok("0") {
            assert!(!large);
        }
    }

    #[test]
    fn guest_large_pages_fall_back_to_the_regular_allocator() {
        let size = DEFAULT_LARGE_PAGE_BYTES;
        let layout = layout(size, 0).unwrap();
        let block = alloc_guest_block(size, layout, |raw_bytes| {
            assert_eq!(raw_bytes, size);
            Err(GuestPageFallback::AllocationFailed(
                windows_sys::Win32::Foundation::ERROR_NO_SYSTEM_RESOURCES,
            ))
        });
        assert!(!block.is_null());
        assert!((block as usize).is_multiple_of(layout.align()));
        // SAFETY: the block owns size bytes and the header directly before it.
        unsafe {
            let user = block.cast::<u8>();
            assert_eq!(user.sub(HEADER).cast::<usize>().read(), layout.size());
            user.write(0xa5);
            user.add(size - 1).write(0x5a);
            assert_eq!(user.read(), 0xa5);
            assert_eq!(user.add(size - 1).read(), 0x5a);
        }
        XMemFreeDefault(block, 0);
    }

    #[test]
    fn allocate_with_cushion_skips_pinned_non32_and_non_oom_errors() {
        let cushion = Mutex::new(Some(0x1000usize));
        // Pinned base never touches the cushion.
        let error = allocate_with_cushion(&cushion, 0x2000 as *mut c_void, ADDRESS_32BIT, || {
            Err(ERROR_NOT_ENOUGH_MEMORY)
        });
        assert_eq!(error, Err(ERROR_NOT_ENOUGH_MEMORY));
        assert_eq!(*cushion.lock().unwrap(), Some(0x1000));

        // Non-32-bit allocation never touches the cushion.
        let error =
            allocate_with_cushion(&cushion, std::ptr::null_mut(), 0, || Err(ERROR_OUTOFMEMORY));
        assert_eq!(error, Err(ERROR_OUTOFMEMORY));
        assert_eq!(*cushion.lock().unwrap(), Some(0x1000));

        // Non-OOM error on 32-bit allocation leaves the cushion intact.
        let error =
            allocate_with_cushion(&cushion, std::ptr::null_mut(), ADDRESS_32BIT, || Err(87));
        assert_eq!(error, Err(87));
        assert_eq!(*cushion.lock().unwrap(), Some(0x1000));

        // Real reserved cushion is released and retried on ERROR_NOT_ENOUGH_MEMORY.
        // SAFETY: private 64 KiB MEM_RESERVE for testing release + retry.
        let reserved = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!reserved.is_null());
        let real_cushion = Mutex::new(Some(reserved as usize));
        let mut attempts = 0usize;
        let succeeded =
            allocate_with_cushion(&real_cushion, std::ptr::null_mut(), ADDRESS_32BIT, || {
                attempts += 1;
                if attempts == 1 {
                    Err(ERROR_NOT_ENOUGH_MEMORY)
                } else {
                    Ok(0x4000 as *mut c_void)
                }
            });
        assert_eq!(succeeded, Ok(0x4000 as *mut c_void));
        assert_eq!(attempts, 2);
        assert_eq!(*real_cushion.lock().unwrap(), None);
    }

    #[test]
    fn placeholders_track_known_starts_and_ends_and_map_lifted_restores_neighbours() {
        let mut placeholders = Placeholders::default();
        placeholders.one(0x10_0000, 2 * PAGE);
        assert!(placeholders.starts(0x10_0000));
        assert!(placeholders.ends(0x10_0000 + 2 * PAGE));
        assert!(!placeholders.starts(0x10_0000 + PAGE));
        assert!(!placeholders.ends(0x10_0000 + PAGE));

        // Build a synthetic Physical and Section to verify map_lifted restores lifted
        // left/right neighbours without remapping the failed `fresh` range.
        // SAFETY: anonymous reserved section handle for clean Drop in unit test.
        let raw_handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                PAGE as u32,
                std::ptr::null(),
            )
        };
        assert!(!raw_handle.is_null());
        let section = Arc::new(Section(
            raw_handle,
            Box::new([]),
            PAGE,
            Mutex::new(Places::default()),
            false,
            true,
        ));
        let mut phys = Physical::default();
        let base = 0x20_0000;
        let renewed = (base + 2 * PAGE, base + 3 * PAGE);
        let length = 5 * PAGE; // left: 2 pages, fresh: 1 page, right: 2 pages
        let mut calls = Vec::new();
        let resource = map_lifted(
            &mut phys,
            base,
            length,
            Slice {
                section: section.clone(),
                index: 10,
            },
            renewed,
            |p, location, size, sl, fr| {
                calls.push((location, size, sl.index, fr));
                if calls.len() == 1 {
                    // Simulate partial page fallback that restored the first left page
                    // before failing with ERROR_COMMITMENT_LIMIT.
                    p.views.insert(
                        base,
                        (
                            PAGE,
                            Slice {
                                section: sl.section.clone(),
                                index: 10,
                            },
                        ),
                    );
                    Err(ERROR_COMMITMENT_LIMIT)
                } else {
                    p.views.insert(location, (size, sl));
                    Ok(())
                }
            },
        );
        assert_eq!(resource, Err(ERROR_COMMITMENT_LIMIT));
        // Only the remaining unmapped neighbour holes outside `fresh` are restored.
        assert_eq!(
            calls,
            vec![
                (base, length, 10, renewed),
                (base + PAGE, PAGE, 11, (base + PAGE, base + PAGE)),
                (
                    base + 3 * PAGE,
                    2 * PAGE,
                    13,
                    (base + 3 * PAGE, base + 3 * PAGE)
                ),
            ]
        );
        assert!(phys.views.contains_key(&base));
        assert!(phys.views.contains_key(&(base + PAGE)));
        assert!(!phys.views.contains_key(&(base + 2 * PAGE)));
        assert!(phys.views.contains_key(&(base + 3 * PAGE)));
    }
}

#[cfg(test)]
mod physical_page_tests {
    use super::*;
    use std::ptr;

    fn test_section() -> Arc<Section> {
        let raw_handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                PAGE as u32,
                ptr::null(),
            )
        };
        assert!(!raw_handle.is_null());
        Arc::new(Section(
            raw_handle,
            Box::new([]),
            PAGE,
            Mutex::new(Places::default()),
            false,
            true,
        ))
    }

    #[test]
    fn empty_clears_exclude_adjacent_views_but_never_skip_an_intersection() {
        let section = test_section();
        let mut table = Physical::default();
        let slice = || Slice {
            section: section.clone(),
            index: 0,
        };
        table.views.insert(3 * PAGE, (3 * PAGE, slice()));
        table.views.insert(9 * PAGE, (PAGE, slice()));
        for base in 1..=12 {
            for total in 0..=10 {
                let overlaps = (base..base + total)
                    .any(|this_index| (3..6).contains(&this_index) || this_index == 9);
                assert_eq!(
                    empty_clear(&table, base * PAGE, total),
                    !overlaps,
                    "{base} {total}"
                );
            }
        }
        assert!(empty_clear(&table, usize::MAX, 0));
        assert!(!empty_clear(&table, PAGE, usize::MAX / PAGE + 1));
        let latest = usize::MAX - (PAGE - 1);
        assert!(!empty_clear(&table, latest, 1));
        assert!(!empty_clear(&table, PAGE + 1, 1));
        assert!(!empty_clear(&table, 0, 1));
        for size in [0, PAGE - 1, latest] {
            table.views.insert(12 * PAGE, (size, slice()));
            assert!(!empty_clear(&table, 14 * PAGE, 1));
        }
    }

    #[test]
    fn repeated_empty_clears_and_scattered_zero_pages_succeed() {
        let location = |page: usize| (page * PAGE) as *mut c_void;
        let addresses = [
            location(12),
            location(13),
            location(8),
            location(12),
            location(9),
        ];
        let zeros = [0usize; 5];
        for pages in [ptr::null(), zeros.as_ptr()] {
            assert_eq!(
                XMemMapPhysicalPages(location(12), 0, ptr::null()),
                location(12)
            );
            assert_eq!(
                XMemMapPhysicalPages(location(12), 2, ptr::null()),
                location(12)
            );
            assert_eq!(
                XMemMapPhysicalPagesScatter(addresses.as_ptr(), addresses.len(), pages),
                1
            );
        }
    }

    #[test]
    fn physical_section_commit_policy() {
        for (pool, lazy_commit, inplace_needs_whole, reserve) in [
            (false, false, false, false),
            (false, false, true, false),
            (false, true, false, true),
            (false, true, true, false),
            (true, false, false, true),
            (true, false, true, true),
            (true, true, false, true),
            (true, true, true, true),
        ] {
            assert_eq!(
                reserve_section(pool, lazy_commit, inplace_needs_whole),
                reserve
            );
        }
    }

    #[test]
    fn physical_pages_commit_on_map_and_survive_remapping() {
        let mut pages = [0; 2];
        let mut total = pages.len();
        assert_ne!(
            XMemAllocatePhysicalPages(0, &mut total, pages.as_mut_ptr()),
            0
        );
        assert_eq!(total, pages.len());
        let section = physical().pages[&pages[0]].section.clone();
        assert!(!section.5);
        if reserve_section(
            false,
            lazy_commit_on(),
            velo_gpu::inplace::needs_whole_section(),
        ) {
            assert!(!section.4);
        }
        let initial_bits = section.1[0].load(Ordering::Acquire);
        assert_eq!(initial_bits, if section.4 { u64::MAX } else { 0 });

        // SAFETY: reserve a new one-page placeholder for a physical view.
        let location = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                ptr::null(),
                PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                ptr::null_mut(),
                0,
            )
        };
        assert!(!location.is_null());
        assert_eq!(XMemMapPhysicalPages(location, 1, pages.as_ptr()), location);
        assert_eq!(section.1[0].load(Ordering::Acquire), initial_bits | 1);
        let mut memory_basic_information = MEMORY_BASIC_INFORMATION::default();
        // Check the mapping is accessible before the first read or write.
        // SAFETY: the query writes into the sized info structure.
        assert_ne!(
            unsafe {
                VirtualQueryEx(
                    GetCurrentProcess(),
                    location,
                    &mut memory_basic_information,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            },
            0
        );
        assert_eq!(memory_basic_information.State, MEM_COMMIT);
        // SAFETY: the view is committed read-write for a full page.
        unsafe { location.cast::<u32>().write(0x1234_abcd) };
        assert_eq!(XMemMapPhysicalPages(location, 1, ptr::null()), location);
        assert_eq!(XMemMapPhysicalPages(location, 1, pages.as_ptr()), location);
        // SAFETY: the mapped view of the same section page is committed.
        assert_eq!(unsafe { location.cast::<u32>().read() }, 0x1234_abcd);
        assert_eq!(XMemMapPhysicalPages(location, 1, ptr::null()), location);
        physical().placeholders.forget(location as usize, PAGE);
        // SAFETY: unmapping restored the placeholder; release it.
        assert_ne!(unsafe { VirtualFree(location, 0, MEM_RELEASE) }, 0);
        assert_ne!(XMemFreePhysicalPages(total, pages.as_ptr()), 0);
    }

    #[test]
    fn placeholder_reservations_prune_overlaps_and_remove_on_release() {
        let mut phys = Physical::default();
        phys.insert_reservation(0x10_0000, 4 * PAGE);
        assert_eq!(phys.wanted(0x10_0000 + 2 * PAGE), Some(2));
        // A new reservation overlapping the previous range prunes the stale entry.
        phys.insert_reservation(0x10_0000 + PAGE, 4 * PAGE);
        assert_eq!(phys.reservations.len(), 1);
        assert_eq!(phys.wanted(0x10_0000), None);
        assert_eq!(phys.wanted(0x10_0000 + 2 * PAGE), Some(1));
        phys.remove_reservation(0x10_0000 + PAGE);
        assert!(phys.reservations.is_empty());
        assert_eq!(phys.wanted(0x10_0000 + 2 * PAGE), None);
    }
}
